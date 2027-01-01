use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::Arc;

use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaType, IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Audio, MFT_CATEGORY_AUDIO_ENCODER,
    MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnumEx,
};
use windows::Win32::System::Com::CoTaskMemFree;

use crate::buffer::{EncodedPacket, StreamId};
use crate::capture::audio::{CANONICAL_CHANNELS, CANONICAL_SAMPLE_RATE};
use crate::clock::HNS_PER_SEC;
use crate::encode::{SendMediaType, clone_media_type, ensure_mf_started};

pub struct AacEncoder {
    mft: IMFTransform,
    stream_id: StreamId,
    mft_provides_samples: bool,
    output_sample_size: u32,
    output_type: SendMediaType,
}

unsafe impl Send for AacEncoder {}

impl AacEncoder {
    pub fn new(stream_id: StreamId, bitrate_kbps: u32) -> Result<Self, String> {
        ensure_mf_started()?;
        let avg_bytes_per_sec = match bitrate_kbps {
            96 => 12_000u32,
            128 => 16_000u32,
            192 => 24_000u32,
            _ => 20_000u32, // 160 kbps default
        };

        let in_reg = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Audio,
            guidSubtype: MFAudioFormat_PCM,
        };
        let out_reg = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Audio,
            guidSubtype: MFAudioFormat_AAC,
        };

        let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_AUDIO_ENCODER,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&in_reg),
                Some(&out_reg),
                &mut ptr,
                &mut count,
            )
        }
        .map_err(|e| format!("MFTEnumEx(AAC) failed: {e}"))?;

        if ptr.is_null() || count == 0 {
            if !ptr.is_null() {
                unsafe {
                    CoTaskMemFree(Some(ptr as *const c_void));
                }
            }
            return Err("no Media Foundation AAC encoder MFT found".to_string());
        }

        let activate = unsafe { (&*ptr).clone() };
        unsafe {
            CoTaskMemFree(Some(ptr as *const c_void));
        }
        let activate = activate.ok_or("AAC IMFActivate was null")?;
        let mft: IMFTransform = unsafe { activate.ActivateObject() }
            .map_err(|e| format!("AAC ActivateObject failed: {e}"))?;

        let in_mt = build_pcm_input_type()?;
        let out_mt = build_aac_output_type(avg_bytes_per_sec)?;

        unsafe {
            mft.SetInputType(0, &in_mt, 0)
                .map_err(|e| format!("AAC SetInputType failed: {e}"))?;
            mft.SetOutputType(0, &out_mt, 0)
                .map_err(|e| format!("AAC SetOutputType failed: {e}"))?;
        }

        let finalized_mt = unsafe { mft.GetOutputCurrentType(0) }
            .map_err(|e| format!("AAC GetOutputCurrentType failed: {e}"))?;
        let output_type = clone_media_type(&finalized_mt)?;

        let out_info = unsafe { mft.GetOutputStreamInfo(0) }
            .map_err(|e| format!("AAC GetOutputStreamInfo failed: {e}"))?;
        let provides_mask = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
            | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let mft_provides_samples = (out_info.dwFlags & provides_mask) != 0;
        let output_sample_size = out_info.cbSize.max(8192);

        unsafe {
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }

        Ok(Self {
            mft,
            stream_id,
            mft_provides_samples,
            output_sample_size,
            output_type,
        })
    }

    pub fn output_media_type(&self) -> SendMediaType {
        self.output_type.clone()
    }

    pub fn encode_pcm_i16(
        &mut self,
        interleaved_stereo_i16: &[i16],
        pts_hns: i64,
    ) -> Result<Vec<EncodedPacket>, String> {
        if interleaved_stereo_i16.is_empty() {
            return Ok(Vec::new());
        }
        let frames = interleaved_stereo_i16.len() / CANONICAL_CHANNELS;
        let duration_hns =
            ((frames as i128 * HNS_PER_SEC as i128) / CANONICAL_SAMPLE_RATE as i128) as i64;
        let byte_len = (interleaved_stereo_i16.len() * 2) as u32;

        let buf = unsafe { MFCreateMemoryBuffer(byte_len) }
            .map_err(|e| format!("MFCreateMemoryBuffer(PCM): {e}"))?;
        unsafe {
            let mut dst: *mut u8 = std::ptr::null_mut();
            buf.Lock(&mut dst, None, None)
                .map_err(|e| format!("Lock(PCM): {e}"))?;
            std::ptr::copy_nonoverlapping(
                interleaved_stereo_i16.as_ptr() as *const u8,
                dst,
                byte_len as usize,
            );
            let _ = buf.Unlock();
            buf.SetCurrentLength(byte_len)
                .map_err(|e| format!("SetCurrentLength(PCM): {e}"))?;
        }

        let sample = unsafe { MFCreateSample() }.map_err(|e| format!("MFCreateSample: {e}"))?;
        unsafe {
            sample
                .AddBuffer(&buf)
                .map_err(|e| format!("AddBuffer: {e}"))?;
            sample
                .SetSampleTime(pts_hns)
                .map_err(|e| format!("SetSampleTime: {e}"))?;
            sample
                .SetSampleDuration(duration_hns.max(1))
                .map_err(|e| format!("SetSampleDuration: {e}"))?;
            self.mft
                .ProcessInput(0, &sample, 0)
                .map_err(|e| format!("AAC ProcessInput: {e}"))?;
        }

        self.pull_outputs()
    }

    pub fn drain(&mut self) -> Result<Vec<EncodedPacket>, String> {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }
        self.pull_outputs()
    }

    fn pull_outputs(&mut self) -> Result<Vec<EncodedPacket>, String> {
        let mut packets = Vec::new();
        loop {
            let prealloc = if self.mft_provides_samples {
                None
            } else {
                let s = unsafe { MFCreateSample() }.map_err(|e| e.to_string())?;
                let b = unsafe { MFCreateMemoryBuffer(self.output_sample_size) }
                    .map_err(|e| e.to_string())?;
                unsafe { s.AddBuffer(&b) }.map_err(|e| e.to_string())?;
                Some(s)
            };

            let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(prealloc),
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
                    if let Some(sample) = out_sample {
                        let cb = unsafe { sample.ConvertToContiguousBuffer() }
                            .map_err(|e| format!("AAC ConvertToContiguousBuffer: {e}"))?;
                        let mut ptr: *mut u8 = std::ptr::null_mut();
                        let mut len = 0u32;
                        unsafe { cb.Lock(&mut ptr, None, Some(&mut len)) }
                            .map_err(|e| format!("AAC Lock: {e}"))?;
                        if len > 0 && !ptr.is_null() {
                            let data: Arc<[u8]> =
                                Arc::from(unsafe { std::slice::from_raw_parts(ptr, len as usize) });
                            unsafe {
                                let _ = cb.Unlock();
                            }
                            let pts_hns = unsafe { sample.GetSampleTime() }.unwrap_or(0);
                            let duration_hns =
                                unsafe { sample.GetSampleDuration() }.unwrap_or(213_333);
                            packets.push(EncodedPacket {
                                stream: self.stream_id,
                                pts_hns,
                                duration_hns,
                                is_keyframe: true,
                                data,
                            });
                        } else {
                            unsafe {
                                let _ = cb.Unlock();
                            }
                        }
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) => return Err(format!("AAC ProcessOutput failed: {e}")),
            }
        }
        Ok(packets)
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

fn build_pcm_input_type() -> Result<IMFMediaType, String> {
    let mt = unsafe { MFCreateMediaType() }.map_err(|e| e.to_string())?;
    let channels = CANONICAL_CHANNELS as u32;
    let bits = 16u32;
    let block_align = channels * (bits / 8);
    let avg_bytes = CANONICAL_SAMPLE_RATE * block_align;
    unsafe {
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
            .map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, CANONICAL_SAMPLE_RATE)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, bits)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, avg_bytes)
            .map_err(|e| e.to_string())?;
    }
    Ok(mt)
}

fn build_aac_output_type(avg_bytes_per_sec: u32) -> Result<IMFMediaType, String> {
    let mt = unsafe { MFCreateMediaType() }.map_err(|e| e.to_string())?;
    unsafe {
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
            .map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CANONICAL_CHANNELS as u32)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, CANONICAL_SAMPLE_RATE)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, avg_bytes_per_sec)
            .map_err(|e| e.to_string())?;
    }
    Ok(mt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::ReplayBuffer;
    use crate::capture::audio::{AAC_FRAME_SAMPLES, CANONICAL_SAMPLE_RATE};
    use crate::capture::d3d::{D3dContext, GpuVideoProcessor};
    use crate::clock::HNS_PER_SEC;
    use crate::config::VideoConfig;
    use crate::encode::video::VideoEncoder;
    use crate::mux::{MuxStreams, mux_snapshot_to_mp4};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Media::MediaFoundation::{
        MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MFCreateSourceReaderFromURL, MFAudioFormat_AAC,
        MFMediaType_Audio,
    };
    use windows::core::PCWSTR;

    #[test]
    fn encodes_aac_and_muxes_two_separate_audio_tracks_with_h264_into_mp4() {
        let d3d = D3dContext::new(None).unwrap();
        let width = 640u32;
        let height = 360u32;
        let mut vcfg = VideoConfig::default();
        vcfg.fps = 30;
        vcfg.bitrate_mbps = 3;
        vcfg.gop_seconds = 1;

        let mut vp = GpuVideoProcessor::new(&d3d, width, height, 6).unwrap();
        let mut venc = VideoEncoder::new(&d3d, &vcfg, width, height).unwrap();
        let mut aac1 = AacEncoder::new(StreamId::AudioPrimary, 160).expect("AacEncoder 1");
        let mut aac2 = AacEncoder::new(StreamId::AudioSecondary, 128).expect("AacEncoder 2");

        let mut rb = ReplayBuffer::new(3 * HNS_PER_SEC, 64 * 1024 * 1024);

        let pixels = vec![90u8; (width * height * 4) as usize];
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

        let v_dur = HNS_PER_SEC / 30;
        for i in 0..60i64 {
            let slot = vp
                .convert_bgra_to_nv12(&d3d, &bgra_tex, width, height)
                .unwrap();
            for pkt in venc.encode_nv12_slot(&d3d, &slot, i * v_dur, v_dur).unwrap() {
                rb.push(pkt);
            }
        }
        for pkt in venc.drain().unwrap() {
            rb.push(pkt);
        }

        let mut sample_cursor = 0u64;
        for block in 0..95u64 {
            let pts_hns = ((block * AAC_FRAME_SAMPLES as u64 * HNS_PER_SEC as u64)
                / CANONICAL_SAMPLE_RATE as u64) as i64;
            let mut pcm1 = Vec::with_capacity(AAC_FRAME_SAMPLES * 2);
            let mut pcm2 = Vec::with_capacity(AAC_FRAME_SAMPLES * 2);
            for _ in 0..AAC_FRAME_SAMPLES {
                let t = sample_cursor as f32 / CANONICAL_SAMPLE_RATE as f32;
                let s1 = ((t * 440.0 * std::f32::consts::TAU).sin() * 12_000.0) as i16;
                let s2 = ((t * 880.0 * std::f32::consts::TAU).sin() * 10_000.0) as i16;
                pcm1.extend_from_slice(&[s1, s1]);
                pcm2.extend_from_slice(&[s2, s2]);
                sample_cursor += 1;
            }
            for pkt in aac1.encode_pcm_i16(&pcm1, pts_hns).unwrap() {
                rb.push(pkt);
            }
            for pkt in aac2.encode_pcm_i16(&pcm2, pts_hns).unwrap() {
                rb.push(pkt);
            }
        }

        let snap = rb.snapshot().expect("snapshot");
        assert!(!snap.audio_primary_packets.is_empty());
        assert!(!snap.audio_secondary_packets.is_empty());

        let streams = MuxStreams {
            video_type: venc.output_media_type().unwrap(),
            audio_primary_type: Some(aac1.output_media_type()),
            audio_secondary_type: Some(aac2.output_media_type()),
        };

        let out_dir =
            std::env::temp_dir().join(format!("rcap_aac_mux_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out_dir);
        let mp4_path = out_dir.join("dual_audio.mp4");
        let size = mux_snapshot_to_mp4(&mp4_path, &snap, &streams).expect("mux 2-track mp4");
        assert!(size > 8192);

        let wide: Vec<u16> = mp4_path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), None) }.unwrap();
        let mut aac_stream_count = 0;
        for stream_idx in 0..8u32 {
            let Ok(mt) = (unsafe { reader.GetNativeMediaType(stream_idx, 0) }) else {
                break;
            };
            if unsafe { mt.GetGUID(&MF_MT_MAJOR_TYPE) }.ok() == Some(MFMediaType_Audio)
                && unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }.ok() == Some(MFAudioFormat_AAC)
            {
                aac_stream_count += 1;
            }
        }
        assert_eq!(
            aac_stream_count, 2,
            "expected 2 separate AAC audio streams in MP4"
        );

        drop(reader);
        let _ = std::fs::remove_dir_all(&out_dir);
    }
}
