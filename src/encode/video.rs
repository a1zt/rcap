use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::Arc;

use windows::Win32::Foundation::{E_NOTIMPL, LUID};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonLowLatency, CODECAPI_AVEncCommonMaxBitRate,
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, ICodecAPI, IMFActivate,
    IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, METransformDrainComplete, METransformHaveOutput,
    METransformNeedInput, MF_E_NO_EVENTS_AVAILABLE, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT, MF_EVENT_TYPE, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MAX_KEYFRAME_SPACING, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFSampleExtension_CleanPoint, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID,
    MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264,
    MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_UnconstrainedVBR,
    eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface, PWSTR};

use crate::buffer::{EncodedPacket, StreamId};
use crate::capture::d3d::{D3dContext, Nv12SampleSlot};
use crate::config::{RateControl, VideoCodec, VideoConfig};
use crate::encode::{SendMediaType, clone_media_type, ensure_mf_started};

#[derive(Debug, Clone)]
pub struct VideoEncoderInfo {
    pub name: String,
    pub is_hardware: bool,
    pub is_async: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

pub struct VideoEncoder {
    mft: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    in_stream_id: u32,
    out_stream_id: u32,
    mft_provides_output_samples: bool,
    output_sample_size: u32,
    accepts_d3d_surfaces: bool,
    cpu_staging_tex: Option<ID3D11Texture2D>,
    need_input_credits: usize,
    output_type: Option<SendMediaType>,
    has_seq_header: bool,
    info: VideoEncoderInfo,
}

unsafe impl Send for VideoEncoder {}

impl VideoEncoder {
    pub fn new(
        d3d: &D3dContext,
        cfg: &VideoConfig,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        ensure_mf_started()?;
        let width = (width & !1).max(64);
        let height = (height & !1).max(64);
        let fps = cfg.fps.clamp(1, 240);

        let subtype = match cfg.codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
        };

        let in_reg = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let out_reg = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };

        // 1. Try Hardware MFTs matching active GPU LUID first
        let mut candidates = enumerate_encoder_candidates(
            MFT_ENUM_FLAG_HARDWARE
                | MFT_ENUM_FLAG_ASYNCMFT
                | MFT_ENUM_FLAG_SYNCMFT
                | MFT_ENUM_FLAG_SORTANDFILTER,
            &in_reg,
            &out_reg,
            Some(d3d.adapter_luid),
            true,
        );

        // 2. Append software fallback MFTs if permitted
        if cfg.allow_software_fallback {
            let sw = enumerate_encoder_candidates(
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                &in_reg,
                &out_reg,
                None,
                false,
            );
            candidates.extend(sw);
        }

        if candidates.is_empty() {
            return Err(format!(
                "no Media Foundation {:?} encoder MFT available on this system",
                cfg.codec
            ));
        }

        let mut last_err = String::new();
        for cand in candidates {
            match Self::try_init_candidate(d3d, cfg, width, height, fps, subtype, cand) {
                Ok(enc) => return Ok(enc),
                Err(e) => last_err = e,
            }
        }

        Err(format!("failed initializing {:?} encoder: {last_err}", cfg.codec))
    }

    fn try_init_candidate(
        d3d: &D3dContext,
        cfg: &VideoConfig,
        width: u32,
        height: u32,
        fps: u32,
        subtype: GUID,
        cand: MftCandidate,
    ) -> Result<Self, String> {
        let mft: IMFTransform = unsafe { cand.activate.ActivateObject() }
            .map_err(|e| format!("ActivateObject({}) failed: {e}", cand.name))?;

        let mut is_async = false;
        if let Ok(attrs) = unsafe { mft.GetAttributes() } {
            if unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0 {
                let _ = unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) };
                is_async = true;
            }
        }

        let mut in_ids = [0u32; 1];
        let mut out_ids = [0u32; 1];
        if let Err(e) = unsafe { mft.GetStreamIDs(&mut in_ids, &mut out_ids) }
            && e.code() != E_NOTIMPL
        {
            in_ids[0] = 0;
            out_ids[0] = 0;
        }
        let in_stream_id = in_ids[0];
        let out_stream_id = out_ids[0];

        let accepts_d3d_surfaces = if cand.is_hardware {
            unsafe {
                mft.ProcessMessage(
                    MFT_MESSAGE_SET_D3D_MANAGER,
                    d3d.dxgi_manager.as_raw() as usize,
                )
            }
            .is_ok()
        } else {
            false
        };

        let bitrate_bps = cfg.bitrate_mbps.saturating_mul(1_000_000).max(500_000);
        let gop_frames = fps.saturating_mul(cfg.gop_seconds.max(1)).max(1);
        apply_codec_api(&mft, cfg.rate_control, bitrate_bps, gop_frames);

        // Configure Output Media Type first
        let out_type = build_compressed_output_type(subtype, width, height, fps, bitrate_bps, gop_frames, true)?;
        if unsafe { mft.SetOutputType(out_stream_id, &out_type, 0) }.is_err() {
            let fallback_out = build_compressed_output_type(
                subtype,
                width,
                height,
                fps,
                bitrate_bps,
                gop_frames,
                false,
            )?;
            unsafe { mft.SetOutputType(out_stream_id, &fallback_out, 0) }
                .map_err(|e| format!("SetOutputType({}) failed: {e}", cand.name))?;
        }

        // Configure Input Media Type (NV12)
        configure_nv12_input_type(&mft, in_stream_id, width, height, fps)
            .map_err(|e| format!("SetInputType({}) failed: {e}", cand.name))?;

        // Re-apply ICodecAPI properties after media types are locked in (some drivers honor GOP/B-frames here)
        apply_codec_api(&mft, cfg.rate_control, bitrate_bps, gop_frames);

        let out_info = unsafe { mft.GetOutputStreamInfo(out_stream_id) }
            .map_err(|e| format!("GetOutputStreamInfo failed: {e}"))?;
        let provides_mask = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
            | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let mft_provides_output_samples = (out_info.dwFlags & provides_mask) != 0;
        let output_sample_size = out_info.cbSize.max(512 * 1024);

        let event_gen = if is_async {
            Some(
                mft.cast::<IMFMediaEventGenerator>()
                    .map_err(|e| format!("IMFMediaEventGenerator cast failed: {e}"))?,
            )
        } else {
            None
        };

        let initial_out_mt = unsafe { mft.GetOutputCurrentType(out_stream_id) }
            .ok()
            .and_then(|mt| clone_media_type(&mt).ok());
        let has_seq_header = initial_out_mt
            .as_ref()
            .is_some_and(|mt| unsafe { mt.0.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) }.unwrap_or(0) > 0);

        unsafe {
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }

        Ok(Self {
            mft,
            event_gen,
            in_stream_id,
            out_stream_id,
            mft_provides_output_samples,
            output_sample_size,
            accepts_d3d_surfaces,
            cpu_staging_tex: None,
            need_input_credits: 0,
            output_type: initial_out_mt,
            has_seq_header,
            info: VideoEncoderInfo {
                name: cand.name,
                is_hardware: cand.is_hardware,
                is_async,
                width,
                height,
                fps,
            },
        })
    }

    pub fn info(&self) -> &VideoEncoderInfo {
        &self.info
    }

    pub fn output_media_type(&self) -> Option<SendMediaType> {
        self.output_type.clone()
    }

    pub fn encode_nv12_slot(
        &mut self,
        d3d: &D3dContext,
        slot: &Nv12SampleSlot,
        pts_hns: i64,
        duration_hns: i64,
    ) -> Result<Vec<EncodedPacket>, String> {
        let mut produced = Vec::new();

        let buffer: IMFMediaBuffer = if self.accepts_d3d_surfaces {
            slot.mf_buffer.clone()
        } else {
            self.copy_nv12_to_cpu_buffer(d3d, &slot.texture)?
        };

        let sample = unsafe { MFCreateSample() }.map_err(|e| format!("MFCreateSample: {e}"))?;
        unsafe {
            sample
                .AddBuffer(&buffer)
                .map_err(|e| format!("IMFSample::AddBuffer: {e}"))?;
            sample
                .SetSampleTime(pts_hns)
                .map_err(|e| format!("SetSampleTime: {e}"))?;
            sample
                .SetSampleDuration(duration_hns)
                .map_err(|e| format!("SetSampleDuration: {e}"))?;
        }

        if self.info.is_async {
            self.pump_async_events(false, &mut produced)?;
            while self.need_input_credits == 0 {
                self.pump_one_blocking_event(&mut produced)?;
            }
            self.need_input_credits -= 1;
            unsafe { self.mft.ProcessInput(self.in_stream_id, &sample, 0) }
                .map_err(|e| format!("Async MFT ProcessInput failed: {e}"))?;
            self.pump_async_events(false, &mut produced)?;
        } else {
            unsafe { self.mft.ProcessInput(self.in_stream_id, &sample, 0) }
                .map_err(|e| format!("Sync MFT ProcessInput failed: {e}"))?;
            self.pull_all_sync_outputs(&mut produced)?;
        }

        Ok(produced)
    }

    pub fn drain(&mut self) -> Result<Vec<EncodedPacket>, String> {
        let mut produced = Vec::new();
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, self.in_stream_id as usize);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }

        if self.info.is_async {
            let eg = self.event_gen.clone().ok_or("missing event_gen")?;
            loop {
                let ev = match unsafe { eg.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) } {
                    Ok(ev) => ev,
                    Err(_) => break,
                };
                let ev_type = MF_EVENT_TYPE(unsafe { ev.GetType() }.unwrap_or(0) as i32);
                if ev_type == METransformHaveOutput {
                    let _ = self.pull_single_output(&mut produced)?;
                } else if ev_type == METransformDrainComplete {
                    break;
                }
            }
        } else {
            self.pull_all_sync_outputs(&mut produced)?;
        }

        Ok(produced)
    }

    fn pump_async_events(
        &mut self,
        _blocking: bool,
        produced: &mut Vec<EncodedPacket>,
    ) -> Result<(), String> {
        let Some(eg) = self.event_gen.clone() else {
            return Ok(());
        };
        loop {
            match unsafe { eg.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(ev) => {
                    let ev_type = MF_EVENT_TYPE(unsafe { ev.GetType() }.unwrap_or(0) as i32);
                    if ev_type == METransformNeedInput {
                        self.need_input_credits += 1;
                    } else if ev_type == METransformHaveOutput {
                        let _ = self.pull_single_output(produced)?;
                    }
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                Err(e) => return Err(format!("IMFMediaEventGenerator::GetEvent failed: {e}")),
            }
        }
        Ok(())
    }

    fn pump_one_blocking_event(&mut self, produced: &mut Vec<EncodedPacket>) -> Result<(), String> {
        let eg = self.event_gen.clone().ok_or("missing event_gen")?;
        let ev = unsafe { eg.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) }
            .map_err(|e| format!("blocking GetEvent failed: {e}"))?;
        let ev_type = MF_EVENT_TYPE(unsafe { ev.GetType() }.unwrap_or(0) as i32);
        if ev_type == METransformNeedInput {
            self.need_input_credits += 1;
        } else if ev_type == METransformHaveOutput {
            let _ = self.pull_single_output(produced)?;
        }
        Ok(())
    }

    fn pull_all_sync_outputs(&mut self, produced: &mut Vec<EncodedPacket>) -> Result<(), String> {
        while self.pull_single_output(produced)? {}
        Ok(())
    }

    /// Returns `Ok(true)` if an output or stream-change occurred (worth polling again in sync mode),
    /// or `Ok(false)` on `MF_E_TRANSFORM_NEED_MORE_INPUT`.
    fn pull_single_output(&mut self, produced: &mut Vec<EncodedPacket>) -> Result<bool, String> {
        let prealloc_sample = if self.mft_provides_output_samples {
            None
        } else {
            let s = unsafe { MFCreateSample() }.map_err(|e| format!("MFCreateSample: {e}"))?;
            let b = unsafe { MFCreateMemoryBuffer(self.output_sample_size) }
                .map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;
            unsafe { s.AddBuffer(&b) }.map_err(|e| format!("AddBuffer: {e}"))?;
            Some(s)
        };

        let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: self.out_stream_id,
            pSample: ManuallyDrop::new(prealloc_sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;

        let res = unsafe { self.mft.ProcessOutput(0, &mut out_buf, &mut status) };
        let out_sample = ManuallyDrop::into_inner(std::mem::replace(
            &mut out_buf[0].pSample,
            ManuallyDrop::new(None),
        ));
        let _out_events = ManuallyDrop::into_inner(std::mem::replace(
            &mut out_buf[0].pEvents,
            ManuallyDrop::new(None),
        ));

        match res {
            Ok(()) => {
                if !self.has_seq_header {
                    self.refresh_cached_output_type();
                }
                if let Some(sample) = out_sample
                    && let Some(pkt) = extract_video_packet(&sample)?
                {
                    produced.push(pkt);
                }
                Ok(true)
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(false),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                if let Ok(new_mt) = unsafe { self.mft.GetOutputAvailableType(self.out_stream_id, 0) }
                {
                    let _ = unsafe { self.mft.SetOutputType(self.out_stream_id, &new_mt, 0) };
                }
                self.refresh_cached_output_type();
                Ok(true)
            }
            Err(e) => Err(format!("ProcessOutput({}) failed: {e}", self.info.name)),
        }
    }

    fn refresh_cached_output_type(&mut self) {
        if let Ok(cur) = unsafe { self.mft.GetOutputCurrentType(self.out_stream_id) }
            && let Ok(cloned) = clone_media_type(&cur)
        {
            self.has_seq_header =
                unsafe { cloned.0.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) }.unwrap_or(0) > 0;
            self.output_type = Some(cloned);
        }
    }

    fn copy_nv12_to_cpu_buffer(
        &mut self,
        d3d: &D3dContext,
        tex: &ID3D11Texture2D,
    ) -> Result<IMFMediaBuffer, String> {
        let w = self.info.width;
        let h = self.info.height;
        if self.cpu_staging_tex.is_none() {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut st: Option<ID3D11Texture2D> = None;
            unsafe { d3d.device.CreateTexture2D(&desc, None, Some(&mut st)) }
                .map_err(|e| format!("CreateTexture2D(NV12 staging) failed: {e}"))?;
            self.cpu_staging_tex = st;
        }
        let staging = self.cpu_staging_tex.as_ref().unwrap();
        let total_bytes = (w * h * 3 / 2) as u32;
        let mf_buf = unsafe { MFCreateMemoryBuffer(total_bytes) }
            .map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;

        unsafe {
            d3d.context.CopyResource(staging, tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            d3d.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map(NV12 staging) failed: {e}"))?;

            let mut dst_ptr: *mut u8 = std::ptr::null_mut();
            if let Err(e) = mf_buf.Lock(&mut dst_ptr, None, None) {
                d3d.context.Unmap(staging, 0);
                return Err(format!("IMFMediaBuffer::Lock failed: {e}"));
            }

            let src_base = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            let row_bytes = w as usize;
            let mut dst_off = 0usize;
            // Y plane (h rows) + interleaved UV plane (h / 2 rows), each `w` bytes wide
            for row in 0..(h as usize + h as usize / 2) {
                std::ptr::copy_nonoverlapping(
                    src_base.add(row * pitch),
                    dst_ptr.add(dst_off),
                    row_bytes,
                );
                dst_off += row_bytes;
            }

            let _ = mf_buf.Unlock();
            d3d.context.Unmap(staging, 0);
            let _ = mf_buf.SetCurrentLength(total_bytes);
        }
        Ok(mf_buf)
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

struct MftCandidate {
    activate: IMFActivate,
    name: String,
    is_hardware: bool,
}

fn enumerate_encoder_candidates(
    flags: MFT_ENUM_FLAG,
    in_reg: &MFT_REGISTER_TYPE_INFO,
    out_reg: &MFT_REGISTER_TYPE_INFO,
    preferred_luid: Option<LUID>,
    is_hardware: bool,
) -> Vec<MftCandidate> {
    let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    let ok = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(in_reg),
            Some(out_reg),
            &mut ptr,
            &mut count,
        )
    }
    .is_ok();

    if !ok || ptr.is_null() || count == 0 {
        if !ptr.is_null() {
            unsafe {
                CoTaskMemFree(Some(ptr as *const c_void));
            }
        }
        return Vec::new();
    }

    let slice = unsafe { std::slice::from_raw_parts(ptr, count as usize) };
    let mut matching = Vec::new();
    let mut other = Vec::new();

    for slot in slice {
        let Some(activate) = slot.clone() else {
            continue;
        };
        if let Some(luid) = preferred_luid {
            let packed = ((luid.HighPart as u64) << 32) | (luid.LowPart as u32 as u64);
            let _ = unsafe { activate.SetUINT64(&MFT_ENUM_ADAPTER_LUID, packed) };
        }
        let name = read_activate_name(&activate).unwrap_or_else(|| {
            if is_hardware {
                "Hardware Video MFT".to_string()
            } else {
                "Software Video MFT".to_string()
            }
        });

        let luid_matches = match preferred_luid {
            None => true,
            Some(target) => match unsafe { activate.GetUINT64(&MFT_ENUM_ADAPTER_LUID) } {
                Ok(v) => {
                    let hi = (v >> 32) as i32;
                    let lo = (v & 0xFFFF_FFFF) as u32;
                    hi == target.HighPart && lo == target.LowPart
                }
                Err(_) => true,
            },
        };

        let item = MftCandidate {
            activate,
            name,
            is_hardware,
        };
        if luid_matches {
            matching.push(item);
        } else {
            other.push(item);
        }
    }

    unsafe {
        CoTaskMemFree(Some(ptr as *const c_void));
    }

    matching.extend(other);
    matching
}

fn read_activate_name(act: &IMFActivate) -> Option<String> {
    let mut pwstr = PWSTR::null();
    let mut cch = 0u32;
    if unsafe { act.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut pwstr, &mut cch) }.is_ok()
        && !pwstr.is_null()
    {
        let s = unsafe { pwstr.to_string() }.ok();
        unsafe {
            CoTaskMemFree(Some(pwstr.0 as *const c_void));
        }
        return s;
    }
    None
}

fn apply_codec_api(mft: &IMFTransform, rc: RateControl, bitrate_bps: u32, gop_frames: u32) {
    let Ok(codec_api) = mft.cast::<ICodecAPI>() else {
        return;
    };
    let rc_mode = match rc {
        RateControl::Cbr => eAVEncCommonRateControlMode_CBR.0 as u32,
        RateControl::Vbr => eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32,
    };
    unsafe {
        let _ = codec_api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(rc_mode));
        let _ = codec_api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate_bps));
        if rc == RateControl::Vbr {
            let max_bps = bitrate_bps.saturating_mul(3) / 2;
            let _ = codec_api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(max_bps));
        }
        let _ = codec_api.SetValue(&CODECAPI_AVEncCommonLowLatency, &VARIANT::from(true));
        // Disable B-frames: ensures PTS == DTS, Pascal HEVC support, and clean keyframe cuts
        let _ = codec_api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
        let _ = codec_api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(gop_frames));
    }
}

fn build_compressed_output_type(
    subtype: GUID,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    gop_frames: u32,
    include_profile: bool,
) -> Result<IMFMediaType, String> {
    let mt = unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType: {e}"))?;
    let packed_size = ((width as u64) << 32) | (height as u64);
    let packed_fps = ((fps as u64) << 32) | 1u64;
    let packed_par = (1u64 << 32) | 1u64;

    unsafe {
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_SUBTYPE, &subtype)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, packed_size)
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, packed_fps)
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, packed_par)
            .map_err(|e| e.to_string())?;
        let _ = mt.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, gop_frames);
        if include_profile && subtype == MFVideoFormat_H264 {
            let _ = mt.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32);
        }
    }
    Ok(mt)
}

fn configure_nv12_input_type(
    mft: &IMFTransform,
    in_stream_id: u32,
    width: u32,
    height: u32,
    fps: u32,
) -> Result<(), String> {
    let packed_size = ((width as u64) << 32) | (height as u64);
    let packed_fps = ((fps as u64) << 32) | 1u64;
    let packed_par = (1u64 << 32) | 1u64;

    // Prefer cloning the MFT's advertised NV12 input media type if available
    for idx in 0..32u32 {
        let Ok(avail) = (unsafe { mft.GetInputAvailableType(in_stream_id, idx) }) else {
            break;
        };
        if unsafe { avail.GetGUID(&MF_MT_SUBTYPE) }.ok() == Some(MFVideoFormat_NV12) {
            unsafe {
                let _ = avail.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
                let _ = avail.SetUINT64(&MF_MT_FRAME_SIZE, packed_size);
                let _ = avail.SetUINT64(&MF_MT_FRAME_RATE, packed_fps);
                let _ = avail.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, packed_par);
                if mft.SetInputType(in_stream_id, &avail, 0).is_ok() {
                    return Ok(());
                }
            }
        }
    }

    let mt = unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType: {e}"))?;
    unsafe {
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, packed_size)
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, packed_fps)
            .map_err(|e| e.to_string())?;
        mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, packed_par)
            .map_err(|e| e.to_string())?;
        mft.SetInputType(in_stream_id, &mt, 0)
            .map_err(|e| e.to_string())
    }
}

fn extract_video_packet(sample: &IMFSample) -> Result<Option<EncodedPacket>, String> {
    let buf = unsafe { sample.ConvertToContiguousBuffer() }
        .map_err(|e| format!("ConvertToContiguousBuffer: {e}"))?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut cur_len = 0u32;
    unsafe { buf.Lock(&mut ptr, None, Some(&mut cur_len)) }
        .map_err(|e| format!("IMFMediaBuffer::Lock: {e}"))?;

    if cur_len == 0 || ptr.is_null() {
        unsafe {
            let _ = buf.Unlock();
        }
        return Ok(None);
    }

    let bytes: Arc<[u8]> =
        Arc::from(unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) });
    unsafe {
        let _ = buf.Unlock();
    }

    let pts_hns = unsafe { sample.GetSampleTime() }.unwrap_or(0);
    let duration_hns = unsafe { sample.GetSampleDuration() }.unwrap_or(0);
    let is_keyframe = unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) }.unwrap_or(0) != 0
        || annex_b_contains_idr(&bytes);

    Ok(Some(EncodedPacket {
        stream: StreamId::Video,
        pts_hns,
        duration_hns,
        is_keyframe,
        data: bytes,
    }))
}

fn annex_b_contains_idr(data: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 4 < data.len() {
        let sc_len = if data[i..i + 3] == [0, 0, 1] {
            3
        } else if data[i..i + 4] == [0, 0, 0, 1] {
            4
        } else {
            i += 1;
            continue;
        };
        let nal_byte = data[i + sc_len];
        let h264_type = nal_byte & 0x1F;
        let hevc_type = (nal_byte >> 1) & 0x3F;
        if h264_type == 5 || (16..=21).contains(&hevc_type) {
            return true;
        }
        i += sc_len + 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::d3d::GpuVideoProcessor;
    use crate::clock::HNS_PER_SEC;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
        D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

    #[test]
    fn encodes_gpu_nv12_frames_with_1s_gop_keyframes_and_sequence_header() {
        let d3d = D3dContext::new(None).expect("D3dContext");
        let width = 1280u32;
        let height = 720u32;
        let mut cfg = VideoConfig::default();
        cfg.fps = 30;
        cfg.bitrate_mbps = 6;
        cfg.gop_seconds = 1;

        let mut vp = GpuVideoProcessor::new(&d3d, width, height, 8).expect("GpuVideoProcessor");
        let mut enc = VideoEncoder::new(&d3d, &cfg, width, height).expect("VideoEncoder::new");

        let pixels = vec![120u8; (width * height * 4) as usize];
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const _,
            SysMemPitch: width * 4,
            SysMemSlicePitch: 0,
        };
        let mut bgra_tex: Option<ID3D11Texture2D> = None;
        unsafe {
            d3d.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut bgra_tex))
                .unwrap();
        }
        let bgra_tex = bgra_tex.unwrap();

        let dur_hns = HNS_PER_SEC / 30;
        let mut packets = Vec::new();
        for i in 0..75i64 {
            let slot = vp
                .convert_bgra_to_nv12(&d3d, &bgra_tex, width, height)
                .unwrap();
            let mut out = enc
                .encode_nv12_slot(&d3d, &slot, i * dur_hns, dur_hns)
                .expect("encode_nv12_slot");
            packets.append(&mut out);
        }
        packets.extend(enc.drain().expect("drain"));

        assert!(
            packets.len() >= 70,
            "expected >=70 packets, got {}",
            packets.len()
        );
        let keyframes = packets.iter().filter(|p| p.is_keyframe).count();
        assert!(
            keyframes >= 2,
            "expected >=2 keyframes over 2.5s @ 1s GOP, got {keyframes}"
        );

        let mt = enc.output_media_type().expect("output_media_type");
        let seq_len = unsafe { mt.0.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) }.unwrap_or(0);
        assert!(seq_len > 0, "expected non-empty MF_MT_MPEG_SEQUENCE_HEADER");
    }
}
