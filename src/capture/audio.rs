use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows::core::{GUID, PCWSTR};

use crate::buffer::{EncodedPacket, StreamId};
use crate::clock::{HNS_PER_SEC, SessionClock};
use crate::config::{AudioConfig, AudioTrackMode};
use crate::encode::SendMediaType;
use crate::encode::audio::AacEncoder;
use crate::log_warn;

pub const CANONICAL_SAMPLE_RATE: u32 = 48_000;
pub const CANONICAL_CHANNELS: usize = 2;
pub const AAC_FRAME_SAMPLES: usize = 1024;

// KSDATAFORMAT_SUBTYPE_PCM = {00000001-0000-0010-8000-00aa00389b71}
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT = {00000003-0000-0010-8000-00aa00389b71}
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleEncoding {
    Float32,
    Pcm16,
    Pcm24,
    Pcm32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub encoding: SampleEncoding,
    pub block_align: u16,
}

pub struct AudioNormalizerResampler {
    fmt: PcmFormat,
    step: f64,
    phase: f64,
    prev_frame: Option<[f32; 2]>,
    scratch_in: Vec<[f32; 2]>,
}

impl AudioNormalizerResampler {
    pub fn new(fmt: PcmFormat) -> Self {
        let step = fmt.sample_rate.max(1) as f64 / CANONICAL_SAMPLE_RATE as f64;
        Self {
            fmt,
            step,
            phase: 0.0,
            prev_frame: None,
            scratch_in: Vec::with_capacity(1024),
        }
    }

    pub fn process_silence(&mut self, frames: usize, out: &mut Vec<[f32; 2]>) {
        if frames == 0 {
            return;
        }
        self.scratch_in.clear();
        self.scratch_in.resize(frames, [0.0, 0.0]);
        self.resample_scratch(out);
    }

    pub fn process_bytes(&mut self, raw: &[u8], frames: usize, out: &mut Vec<[f32; 2]>) {
        let stride = self.fmt.block_align.max(1) as usize;
        let avail_frames = frames.min(raw.len() / stride);
        if avail_frames == 0 {
            return;
        }

        self.scratch_in.clear();
        self.scratch_in.reserve(avail_frames);

        let ch = self.fmt.channels.max(1) as usize;
        let bytes_per_sample = match self.fmt.encoding {
            SampleEncoding::Pcm16 => 2usize,
            SampleEncoding::Pcm24 => 3usize,
            SampleEncoding::Pcm32 | SampleEncoding::Float32 => 4usize,
        };

        for f_idx in 0..avail_frames {
            let frame_bytes = &raw[f_idx * stride..(f_idx + 1) * stride];
            let read_ch = |c: usize| -> f32 {
                let off = c * bytes_per_sample;
                if off + bytes_per_sample > frame_bytes.len() {
                    return 0.0;
                }
                decode_sample(&frame_bytes[off..off + bytes_per_sample], self.fmt.encoding)
            };

            let stereo = match ch {
                1 => {
                    let m = read_ch(0);
                    [m, m]
                }
                2 => [read_ch(0), read_ch(1)],
                n if n >= 6 => {
                    // ITU 5.1 / 7.1 surround downmix: FL, FR, FC, LFE, BL, BR, [SL, SR]
                    let fl = read_ch(0);
                    let fr = read_ch(1);
                    let fc = read_ch(2) * std::f32::consts::FRAC_1_SQRT_2;
                    let bl = read_ch(4) * std::f32::consts::FRAC_1_SQRT_2;
                    let br = read_ch(5) * std::f32::consts::FRAC_1_SQRT_2;
                    let (sl, sr) = if n >= 8 {
                        (
                            read_ch(6) * std::f32::consts::FRAC_1_SQRT_2,
                            read_ch(7) * std::f32::consts::FRAC_1_SQRT_2,
                        )
                    } else {
                        (0.0, 0.0)
                    };
                    [(fl + fc + bl + sl).clamp(-1.5, 1.5), (fr + fc + br + sr).clamp(-1.5, 1.5)]
                }
                _ => [read_ch(0), read_ch(1)],
            };
            self.scratch_in.push(stereo);
        }

        self.resample_scratch(out);
    }

    fn resample_scratch(&mut self, out: &mut Vec<[f32; 2]>) {
        if self.scratch_in.is_empty() {
            return;
        }
        if self.fmt.sample_rate == CANONICAL_SAMPLE_RATE {
            out.extend_from_slice(&self.scratch_in);
            self.prev_frame = self.scratch_in.last().copied();
            return;
        }

        let len = self.scratch_in.len();
        let prev = self.prev_frame.unwrap_or(self.scratch_in[0]);

        // phase is measured relative to scratch_in[0]:
        // phase in [-1.0, 0.0) interpolates between `prev` (at -1.0) and `scratch_in[0]` (at 0.0);
        // phase in [0.0, len - 1) interpolates inside `scratch_in`.
        let limit = (len as f64) - 1.0;
        while self.phase <= limit {
            let sample = if self.phase < 0.0 {
                let frac = (self.phase + 1.0).clamp(0.0, 1.0) as f32;
                let cur = self.scratch_in[0];
                [
                    prev[0] + (cur[0] - prev[0]) * frac,
                    prev[1] + (cur[1] - prev[1]) * frac,
                ]
            } else {
                let idx = self.phase.floor() as usize;
                let frac = (self.phase - idx as f64) as f32;
                let a = self.scratch_in[idx];
                let b = self.scratch_in[(idx + 1).min(len - 1)];
                [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac]
            };
            out.push(sample);
            self.phase += self.step;
        }

        self.phase -= len as f64;
        self.prev_frame = self.scratch_in.last().copied();
    }
}

#[inline]
fn decode_sample(bytes: &[u8], enc: SampleEncoding) -> f32 {
    match enc {
        SampleEncoding::Float32 => {
            let v = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if v.is_finite() { v } else { 0.0 }
        }
        SampleEncoding::Pcm16 => {
            let s = i16::from_le_bytes([bytes[0], bytes[1]]);
            s as f32 / 32768.0
        }
        SampleEncoding::Pcm24 => {
            let sign_ext = if (bytes[2] & 0x80) != 0 { 0xFFu8 } else { 0x00u8 };
            let s = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], sign_ext]);
            s as f32 / 8_388_608.0
        }
        SampleEncoding::Pcm32 => {
            let s = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            s as f32 / 2_147_483_648.0
        }
    }
}

#[inline]
fn f32_to_i16_clamped(v: f32) -> i16 {
    let clamped = v.clamp(-1.0, 1.0);
    (clamped * (i16::MAX as f32)).round() as i16
}

pub fn quantize_stereo_with_gain(src: &[[f32; 2]], gain: f32) -> Vec<i16> {
    let mut out = Vec::with_capacity(src.len() * 2);
    for &[l, r] in src {
        out.push(f32_to_i16_clamped(l * gain));
        out.push(f32_to_i16_clamped(r * gain));
    }
    out
}

pub fn mix_two_stereo_to_i16(
    sys: &[[f32; 2]],
    sys_gain: f32,
    mic: &[[f32; 2]],
    mic_gain: f32,
) -> Vec<i16> {
    let n = sys.len().min(mic.len());
    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        let l = sys[i][0] * sys_gain + mic[i][0] * mic_gain;
        let r = sys[i][1] * sys_gain + mic[i][1] * mic_gain;
        out.push(f32_to_i16_clamped(l));
        out.push(f32_to_i16_clamped(r));
    }
    out
}

pub fn atomic_f32_new(val: f32) -> Arc<AtomicU32> {
    Arc::new(AtomicU32::new(val.to_bits()))
}

#[inline]
pub fn atomic_f32_load(cell: &AtomicU32) -> f32 {
    f32::from_bits(cell.load(Ordering::Relaxed))
}

#[inline]
pub fn atomic_f32_store(cell: &AtomicU32, val: f32) {
    cell.store(val.to_bits(), Ordering::Relaxed);
}

pub struct LiveAudioControls {
    pub system_volume: Arc<AtomicU32>,
    pub mic_volume: Arc<AtomicU32>,
    pub mic_muted: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
}

pub struct RunningAudioPipeline {
    pub primary_media_type: Option<SendMediaType>,
    pub secondary_media_type: Option<SendMediaType>,
    pub thread: Option<JoinHandle<()>>,
}

struct WasapiCaptureEndpoint {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    resampler: AudioNormalizerResampler,
    fifo: VecDeque<[f32; 2]>,
    scratch: Vec<[f32; 2]>,
}

impl WasapiCaptureEndpoint {
    fn open(is_loopback: bool, device_id: &str) -> Result<Self, String> {
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .map_err(|e| format!("CoCreateInstance(MMDeviceEnumerator): {e}"))?;

        let flow = if is_loopback { eRender } else { eCapture };
        let device: IMMDevice = if device_id.trim().is_empty() {
            unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }
                .map_err(|e| format!("GetDefaultAudioEndpoint({is_loopback}): {e}"))?
        } else {
            let wide: Vec<u16> = device_id
                .trim()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) }
                .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) })
                .map_err(|e| format!("IMMDeviceEnumerator::GetDevice failed: {e}"))?
        };

        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|e| format!("IMMDevice::Activate(IAudioClient): {e}"))?;
        let mix_ptr =
            unsafe { client.GetMixFormat() }.map_err(|e| format!("GetMixFormat: {e}"))?;
        if mix_ptr.is_null() {
            return Err("IAudioClient::GetMixFormat returned null".to_string());
        }

        let pcm_fmt = unsafe { parse_waveformat(mix_ptr) };
        let flags = if is_loopback {
            AUDCLNT_STREAMFLAGS_LOOPBACK
        } else {
            0
        };
        // 50 ms shared-mode buffer
        let init_res = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                500_000,
                0,
                mix_ptr,
                None,
            )
        };
        unsafe {
            CoTaskMemFree(Some(mix_ptr as *const c_void));
        }
        let () = init_res.map_err(|e| format!("IAudioClient::Initialize: {e}"))?;
        let pcm_fmt = pcm_fmt?;

        let capture: IAudioCaptureClient = unsafe { client.GetService() }
            .map_err(|e| format!("IAudioClient::GetService(IAudioCaptureClient): {e}"))?;
        unsafe { client.Start() }.map_err(|e| format!("IAudioClient::Start: {e}"))?;

        Ok(Self {
            client,
            capture,
            resampler: AudioNormalizerResampler::new(pcm_fmt),
            fifo: VecDeque::with_capacity(CANONICAL_SAMPLE_RATE as usize / 2),
            scratch: Vec::with_capacity(2048),
        })
    }

    fn drain_available(&mut self) -> Result<(), String> {
        loop {
            let next_frames = unsafe { self.capture.GetNextPacketSize() }
                .map_err(|e| format!("GetNextPacketSize: {e}"))?;
            if next_frames == 0 {
                break;
            }
            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            let mut num_frames = 0u32;
            let mut flags = 0u32;
            unsafe {
                self.capture
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .map_err(|e| format!("IAudioCaptureClient::GetBuffer: {e}"))?;
            }

            self.scratch.clear();
            let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null();
            if is_silent {
                self.resampler
                    .process_silence(num_frames as usize, &mut self.scratch);
            } else {
                let byte_len =
                    (num_frames as usize) * (self.resampler.fmt.block_align as usize);
                let slice = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                self.resampler
                    .process_bytes(slice, num_frames as usize, &mut self.scratch);
            }

            unsafe {
                let _ = self.capture.ReleaseBuffer(num_frames);
            }

            self.fifo.extend(self.scratch.iter().copied());
            // Prevent unbounded drift accumulation (> ~120ms = 5760 frames @ 48 kHz)
            const MAX_DRIFT_FRAMES: usize = 5760;
            if self.fifo.len() > MAX_DRIFT_FRAMES {
                let drop_n = self.fifo.len() - 4096;
                self.fifo.drain(..drop_n);
            }
        }
        Ok(())
    }

    fn pop_or_pad_block(&mut self, dst: &mut Vec<[f32; 2]>, count: usize) {
        dst.clear();
        dst.reserve(count);
        let take = count.min(self.fifo.len());
        for _ in 0..take {
            dst.push(self.fifo.pop_front().unwrap());
        }
        if dst.len() < count {
            dst.resize(count, [0.0, 0.0]);
        }
    }
}

impl Drop for WasapiCaptureEndpoint {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

unsafe fn parse_waveformat(wf_ptr: *const WAVEFORMATEX) -> Result<PcmFormat, String> {
    let wf = unsafe { &*wf_ptr };
    let tag = wf.wFormatTag as u32;
    let channels = wf.nChannels;
    let sample_rate = wf.nSamplesPerSec;
    let bits = wf.wBitsPerSample;
    let block_align = wf.nBlockAlign;

    let encoding = if tag == WAVE_FORMAT_IEEE_FLOAT && bits == 32 {
        SampleEncoding::Float32
    } else if tag == WAVE_FORMAT_PCM {
        match bits {
            16 => SampleEncoding::Pcm16,
            24 => SampleEncoding::Pcm24,
            32 => SampleEncoding::Pcm32,
            other => return Err(format!("unsupported PCM bit depth: {other}")),
        }
    } else if tag == WAVE_FORMAT_EXTENSIBLE {
        let ext = unsafe { &*(wf_ptr as *const WAVEFORMATEXTENSIBLE) };
        let sub = unsafe { std::ptr::addr_of!(ext.SubFormat).read_unaligned() };
        if sub == SUBTYPE_IEEE_FLOAT && bits == 32 {
            SampleEncoding::Float32
        } else if sub == SUBTYPE_PCM {
            match bits {
                16 => SampleEncoding::Pcm16,
                24 => SampleEncoding::Pcm24,
                32 => SampleEncoding::Pcm32,
                other => return Err(format!("unsupported extensible PCM bit depth: {other}")),
            }
        } else {
            return Err(format!("unsupported WAVEFORMATEXTENSIBLE SubFormat: {sub:?}"));
        }
    } else {
        return Err(format!("unsupported WAVEFORMATEX tag: 0x{tag:04X}"));
    };

    Ok(PcmFormat {
        sample_rate,
        channels,
        encoding,
        block_align,
    })
}

pub fn spawn_audio_pipeline<F>(
    cfg: &AudioConfig,
    clock: SessionClock,
    controls: LiveAudioControls,
    stop: Arc<AtomicBool>,
    on_packet: F,
) -> Result<RunningAudioPipeline, String>
where
    F: Fn(EncodedPacket) + Send + 'static,
{
    // Strict privacy & resource guarantee: if neither source is enabled, spawn nothing
    // and never touch any WASAPI endpoint (especially microphone).
    if !cfg.system_enabled && !cfg.mic_enabled {
        return Ok(RunningAudioPipeline {
            primary_media_type: None,
            secondary_media_type: None,
            thread: None,
        });
    }

    let dual_separate =
        cfg.system_enabled && cfg.mic_enabled && cfg.track_mode == AudioTrackMode::Separate;

    let mut enc_primary = AacEncoder::new(StreamId::AudioPrimary, cfg.bitrate_kbps)?;
    let primary_mt = enc_primary.output_media_type();

    let (mut enc_secondary, secondary_mt) = if dual_separate {
        let enc2 = AacEncoder::new(StreamId::AudioSecondary, cfg.bitrate_kbps)?;
        let mt2 = enc2.output_media_type();
        (Some(enc2), Some(mt2))
    } else {
        (None, None)
    };

    let sys_enabled = cfg.system_enabled;
    let sys_dev_id = cfg.system_device_id.clone();
    let mic_enabled = cfg.mic_enabled;
    let mic_dev_id = cfg.mic_device_id.clone();

    let thread = std::thread::Builder::new()
        .name("rcap-audio".to_string())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }

            let mut sys_ep = if sys_enabled {
                match WasapiCaptureEndpoint::open(true, &sys_dev_id) {
                    Ok(ep) => Some(ep),
                    Err(e) => {
                        log_warn!("system audio loopback unavailable, synthesizing silence: {e}");
                        None
                    }
                }
            } else {
                None
            };

            // Privacy: ONLY open microphone endpoint when mic_enabled == true!
            let mut mic_ep = if mic_enabled {
                match WasapiCaptureEndpoint::open(false, &mic_dev_id) {
                    Ok(ep) => Some(ep),
                    Err(e) => {
                        log_warn!("microphone endpoint unavailable, synthesizing silence: {e}");
                        None
                    }
                }
            } else {
                None
            };

            let timer = unsafe {
                CreateWaitableTimerExW(
                    None,
                    PCWSTR::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                )
                .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))
            }
            .ok();

            let mut anchor_hns = clock.now_hns();
            let mut emitted_frames: u64 = 0;
            let mut sys_block = Vec::with_capacity(AAC_FRAME_SAMPLES);
            let mut mic_block = Vec::with_capacity(AAC_FRAME_SAMPLES);

            while !stop.load(Ordering::Relaxed) {
                // Sleep ~10 ms using high-resolution waitable timer
                if let Some(t) = timer {
                    let due = -100_000i64; // 10 ms in 100-ns units
                    unsafe {
                        if SetWaitableTimer(t, &due, 0, None, None, false).is_ok() {
                            let _ = WaitForSingleObject(t, 25);
                        }
                    }
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }

                if controls.paused.load(Ordering::Relaxed) {
                    // Drain and discard hardware buffers while paused; re-anchor clock cleanly
                    if let Some(ep) = sys_ep.as_mut() {
                        let _ = ep.drain_available();
                        ep.fifo.clear();
                    }
                    if let Some(ep) = mic_ep.as_mut() {
                        let _ = ep.drain_available();
                        ep.fifo.clear();
                    }
                    anchor_hns = clock.now_hns();
                    emitted_frames = 0;
                    continue;
                }

                if let Some(ep) = sys_ep.as_mut()
                    && let Err(e) = ep.drain_available()
                {
                    log_warn!("system audio endpoint lost ({e}); continuing with silence/reopen");
                    sys_ep = WasapiCaptureEndpoint::open(true, &sys_dev_id).ok();
                }
                if let Some(ep) = mic_ep.as_mut()
                    && let Err(e) = ep.drain_available()
                {
                    log_warn!("microphone endpoint lost ({e}); continuing with silence/reopen");
                    mic_ep = WasapiCaptureEndpoint::open(false, &mic_dev_id).ok();
                }

                let elapsed_hns = (clock.now_hns() - anchor_hns).max(0);
                let target_total_frames = ((elapsed_hns as i128
                    * CANONICAL_SAMPLE_RATE as i128)
                    / HNS_PER_SEC as i128) as u64;

                let sys_gain = atomic_f32_load(&controls.system_volume).clamp(0.0, 2.0);
                let mic_gain = if controls.mic_muted.load(Ordering::Relaxed) {
                    0.0
                } else {
                    atomic_f32_load(&controls.mic_volume).clamp(0.0, 2.0)
                };

                while emitted_frames + (AAC_FRAME_SAMPLES as u64) <= target_total_frames {
                    let block_pts_hns = anchor_hns
                        + ((emitted_frames as i128 * HNS_PER_SEC as i128)
                            / CANONICAL_SAMPLE_RATE as i128) as i64;

                    if sys_enabled {
                        if let Some(ep) = sys_ep.as_mut() {
                            ep.pop_or_pad_block(&mut sys_block, AAC_FRAME_SAMPLES);
                        } else {
                            sys_block.clear();
                            sys_block.resize(AAC_FRAME_SAMPLES, [0.0, 0.0]);
                        }
                    }
                    if mic_enabled {
                        if let Some(ep) = mic_ep.as_mut() {
                            ep.pop_or_pad_block(&mut mic_block, AAC_FRAME_SAMPLES);
                        } else {
                            mic_block.clear();
                            mic_block.resize(AAC_FRAME_SAMPLES, [0.0, 0.0]);
                        }
                    }

                    if let Some(enc2) = enc_secondary.as_mut() {
                        // 2 Separate tracks: Track 1 = System, Track 2 = Microphone
                        let pcm1 = quantize_stereo_with_gain(&sys_block, sys_gain);
                        let pcm2 = quantize_stereo_with_gain(&mic_block, mic_gain);
                        if let Ok(pkts) = enc_primary.encode_pcm_i16(&pcm1, block_pts_hns) {
                            for p in pkts {
                                on_packet(p);
                            }
                        }
                        if let Ok(pkts) = enc2.encode_pcm_i16(&pcm2, block_pts_hns) {
                            for p in pkts {
                                on_packet(p);
                            }
                        }
                    } else if sys_enabled && mic_enabled {
                        // 1 Merged track (system + mic)
                        let pcm =
                            mix_two_stereo_to_i16(&sys_block, sys_gain, &mic_block, mic_gain);
                        if let Ok(pkts) = enc_primary.encode_pcm_i16(&pcm, block_pts_hns) {
                            for p in pkts {
                                on_packet(p);
                            }
                        }
                    } else if sys_enabled {
                        let pcm = quantize_stereo_with_gain(&sys_block, sys_gain);
                        if let Ok(pkts) = enc_primary.encode_pcm_i16(&pcm, block_pts_hns) {
                            for p in pkts {
                                on_packet(p);
                            }
                        }
                    } else if mic_enabled {
                        let pcm = quantize_stereo_with_gain(&mic_block, mic_gain);
                        if let Ok(pkts) = enc_primary.encode_pcm_i16(&pcm, block_pts_hns) {
                            for p in pkts {
                                on_packet(p);
                            }
                        }
                    }

                    emitted_frames += AAC_FRAME_SAMPLES as u64;
                }
            }

            if let Some(t) = timer
                && !t.is_invalid()
            {
                unsafe {
                    let _ = CloseHandle(t);
                }
            }
        })
        .map_err(|e| format!("failed spawning rcap-audio thread: {e}"))?;

    Ok(RunningAudioPipeline {
        primary_media_type: Some(primary_mt),
        secondary_media_type: secondary_mt,
        thread: Some(thread),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_44100_mono_f32_and_96000_stereo_i16_to_48000_stereo() {
        let mut r44 = AudioNormalizerResampler::new(PcmFormat {
            sample_rate: 44_100,
            channels: 1,
            encoding: SampleEncoding::Float32,
            block_align: 4,
        });
        let mut raw44 = Vec::with_capacity(44_100 * 4);
        for i in 0..44_100 {
            let s = ((i as f32 * 440.0 * std::f32::consts::TAU) / 44_100.0).sin() * 0.5;
            raw44.extend_from_slice(&s.to_le_bytes());
        }
        let mut out44 = Vec::new();
        r44.process_bytes(&raw44, 44_100, &mut out44);
        assert!(
            (47_998..=48_002).contains(&out44.len()),
            "expected ~48000 stereo frames from 1s@44.1kHz, got {}",
            out44.len()
        );
        assert!((out44[500][0] - out44[500][1]).abs() < 1e-6);

        let mut r96 = AudioNormalizerResampler::new(PcmFormat {
            sample_rate: 96_000,
            channels: 2,
            encoding: SampleEncoding::Pcm16,
            block_align: 4,
        });
        let mut raw96 = Vec::with_capacity(960 * 4);
        for _ in 0..960 {
            raw96.extend_from_slice(&16384i16.to_le_bytes());
            raw96.extend_from_slice(&(-16384i16).to_le_bytes());
        }
        let mut out96 = Vec::new();
        r96.process_bytes(&raw96, 960, &mut out96);
        assert_eq!(out96.len(), 480);
        assert!((out96[10][0] - 0.5).abs() < 0.01);
        assert!((out96[10][1] + 0.5).abs() < 0.01);
    }

    #[test]
    fn downmixes_5_1_surround_and_24bit_pcm_and_clamps_gain() {
        let mut r51 = AudioNormalizerResampler::new(PcmFormat {
            sample_rate: 48_000,
            channels: 6,
            encoding: SampleEncoding::Float32,
            block_align: 24,
        });
        let mut raw51 = Vec::new();
        for _ in 0..100 {
            for ch in 0..6 {
                let v: f32 = if ch == 2 { 0.8 } else { 0.0 };
                raw51.extend_from_slice(&v.to_le_bytes());
            }
        }
        let mut out51 = Vec::new();
        r51.process_bytes(&raw51, 100, &mut out51);
        assert_eq!(out51.len(), 100);
        assert!((out51[0][0] - 0.8 * 0.7071).abs() < 0.01);
        assert!((out51[0][1] - 0.8 * 0.7071).abs() < 0.01);

        let mut r24 = AudioNormalizerResampler::new(PcmFormat {
            sample_rate: 48_000,
            channels: 2,
            encoding: SampleEncoding::Pcm24,
            block_align: 6,
        });
        let raw24 = [0x00, 0x00, 0x40, 0x00, 0x00, 0xC0];
        let mut out24 = Vec::new();
        r24.process_bytes(&raw24, 1, &mut out24);
        assert_eq!(out24.len(), 1);
        assert!((out24[0][0] - 0.5).abs() < 0.02);
        assert!((out24[0][1] + 0.5).abs() < 0.02);

        let mixed = mix_two_stereo_to_i16(&[[0.8, -0.8]], 2.0, &[[0.8, -0.8]], 1.0);
        assert_eq!(mixed, vec![i16::MAX, -i16::MAX]);
    }
}
