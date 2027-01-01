use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFSample, MF_SINK_WRITER_DISABLE_THROTTLING, MF_TRANSCODE_CONTAINERTYPE,
    MFCreateAttributes, MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL,
    MFSampleExtension_CleanPoint, MFTranscodeContainerType_MPEG4,
};
use windows::core::PCWSTR;

use crate::buffer::{BufferSnapshot, EncodedPacket};
use crate::encode::{SendMediaType, ensure_mf_started};

pub struct MuxStreams {
    pub video_type: SendMediaType,
    pub audio_primary_type: Option<SendMediaType>,
    pub audio_secondary_type: Option<SendMediaType>,
}

pub fn mux_snapshot_to_mp4(
    final_path: &Path,
    snapshot: &BufferSnapshot,
    streams: &MuxStreams,
) -> Result<u64, String> {
    if snapshot.video_packets.is_empty() {
        return Err("replay buffer has no video keyframes yet".to_string());
    }
    ensure_mf_started()?;

    if let Some(parent) = final_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating output directory {}: {e}", parent.display()))?;
    }

    let tmp_path = temp_path_for(final_path);
    let _ = fs::remove_file(&tmp_path);

    let write_res = write_mp4_to_temp(&tmp_path, snapshot, streams);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    fs::rename(&tmp_path, final_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!(
            "failed renaming {} -> {}: {e}",
            tmp_path.display(),
            final_path.display()
        )
    })?;

    let len = fs::metadata(final_path).map(|m| m.len()).unwrap_or(0);
    Ok(len)
}

fn temp_path_for(final_path: &Path) -> PathBuf {
    let mut os = final_path.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

fn write_mp4_to_temp(
    tmp_path: &Path,
    snapshot: &BufferSnapshot,
    streams: &MuxStreams,
) -> Result<(), String> {
    let mut attrs_opt: Option<IMFAttributes> = None;
    unsafe { MFCreateAttributes(&mut attrs_opt, 2) }
        .map_err(|e| format!("MFCreateAttributes: {e}"))?;
    let attrs = attrs_opt.ok_or("MFCreateAttributes returned null")?;
    unsafe {
        attrs
            .SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)
            .map_err(|e| format!("SetGUID(MPEG4): {e}"))?;
        let _ = attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);
    }

    let tmp_wide: Vec<u16> = tmp_path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let writer = unsafe { MFCreateSinkWriterFromURL(PCWSTR(tmp_wide.as_ptr()), None, &attrs) }
        .map_err(|e| format!("MFCreateSinkWriterFromURL({}): {e}", tmp_path.display()))?;

    let video_idx = unsafe { writer.AddStream(&streams.video_type.0) }
        .map_err(|e| format!("AddStream(video): {e}"))?;
    unsafe { writer.SetInputMediaType(video_idx, &streams.video_type.0, None) }
        .map_err(|e| format!("SetInputMediaType(video stream-copy): {e}"))?;

    let audio1_idx = if let Some(a1) = &streams.audio_primary_type
        && !snapshot.audio_primary_packets.is_empty()
    {
        let idx =
            unsafe { writer.AddStream(&a1.0) }.map_err(|e| format!("AddStream(audio1): {e}"))?;
        unsafe { writer.SetInputMediaType(idx, &a1.0, None) }
            .map_err(|e| format!("SetInputMediaType(audio1 stream-copy): {e}"))?;
        Some(idx)
    } else {
        None
    };

    let audio2_idx = if let Some(a2) = &streams.audio_secondary_type
        && !snapshot.audio_secondary_packets.is_empty()
    {
        let idx =
            unsafe { writer.AddStream(&a2.0) }.map_err(|e| format!("AddStream(audio2): {e}"))?;
        unsafe { writer.SetInputMediaType(idx, &a2.0, None) }
            .map_err(|e| format!("SetInputMediaType(audio2 stream-copy): {e}"))?;
        Some(idx)
    } else {
        None
    };

    unsafe { writer.BeginWriting() }.map_err(|e| format!("IMFSinkWriter::BeginWriting: {e}"))?;

    let base_pts = snapshot.base_pts_hns;

    struct QueuedSample<'a> {
        stream_idx: u32,
        rebased_pts: i64,
        order_tiebreak: u8,
        seq: usize,
        pkt: &'a EncodedPacket,
    }

    let total_cap = snapshot.video_packets.len()
        + snapshot.audio_primary_packets.len()
        + snapshot.audio_secondary_packets.len();
    let mut all: Vec<QueuedSample<'_>> = Vec::with_capacity(total_cap);

    for (seq, pkt) in snapshot.video_packets.iter().enumerate() {
        let rebased = pkt.pts_hns - base_pts;
        if rebased >= 0 {
            all.push(QueuedSample {
                stream_idx: video_idx,
                rebased_pts: rebased,
                order_tiebreak: 0,
                seq,
                pkt,
            });
        }
    }

    if let Some(idx) = audio1_idx {
        for (seq, pkt) in snapshot.audio_primary_packets.iter().enumerate() {
            let rebased = pkt.pts_hns - base_pts;
            if rebased >= 0 {
                all.push(QueuedSample {
                    stream_idx: idx,
                    rebased_pts: rebased,
                    order_tiebreak: 1,
                    seq,
                    pkt,
                });
            }
        }
    }

    if let Some(idx) = audio2_idx {
        for (seq, pkt) in snapshot.audio_secondary_packets.iter().enumerate() {
            let rebased = pkt.pts_hns - base_pts;
            if rebased >= 0 {
                all.push(QueuedSample {
                    stream_idx: idx,
                    rebased_pts: rebased,
                    order_tiebreak: 2,
                    seq,
                    pkt,
                });
            }
        }
    }

    all.sort_by_key(|item| (item.rebased_pts, item.order_tiebreak, item.seq));

    for item in all {
        let sample = build_mf_sample(item.pkt, item.rebased_pts)?;
        unsafe { writer.WriteSample(item.stream_idx, &sample) }
            .map_err(|e| format!("WriteSample(stream {}): {e}", item.stream_idx))?;
    }

    unsafe { writer.Finalize() }.map_err(|e| format!("IMFSinkWriter::Finalize: {e}"))?;
    Ok(())
}

fn build_mf_sample(pkt: &EncodedPacket, rebased_pts_hns: i64) -> Result<IMFSample, String> {
    let len = pkt.data.len() as u32;
    let buf = unsafe { MFCreateMemoryBuffer(len.max(1)) }
        .map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;

    unsafe {
        let mut dst: *mut u8 = std::ptr::null_mut();
        buf.Lock(&mut dst, None, None)
            .map_err(|e| format!("IMFMediaBuffer::Lock: {e}"))?;
        if len > 0 {
            std::ptr::copy_nonoverlapping(pkt.data.as_ptr(), dst, pkt.data.len());
        }
        let _ = buf.Unlock();
        buf.SetCurrentLength(len)
            .map_err(|e| format!("SetCurrentLength: {e}"))?;
    }

    let sample = unsafe { MFCreateSample() }.map_err(|e| format!("MFCreateSample: {e}"))?;
    unsafe {
        sample
            .AddBuffer(&buf)
            .map_err(|e| format!("AddBuffer: {e}"))?;
        sample
            .SetSampleTime(rebased_pts_hns)
            .map_err(|e| format!("SetSampleTime: {e}"))?;
        sample
            .SetSampleDuration(pkt.duration_hns.max(1))
            .map_err(|e| format!("SetSampleDuration: {e}"))?;
        if pkt.is_keyframe {
            let _ = sample.SetUINT32(&MFSampleExtension_CleanPoint, 1);
        }
    }
    Ok(sample)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::ReplayBuffer;
    use crate::capture::d3d::{D3dContext, GpuVideoProcessor};
    use crate::clock::HNS_PER_SEC;
    use crate::config::VideoConfig;
    use crate::encode::video::VideoEncoder;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Media::MediaFoundation::{
        MF_MT_FRAME_SIZE, MF_MT_SUBTYPE, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
        MFCreateSourceReaderFromURL, MFVideoFormat_H264,
    };

    #[test]
    fn muxes_hardware_encoded_replay_buffer_into_playable_mp4_atomically() {
        let d3d = D3dContext::new(None).expect("D3dContext");
        let width = 1280u32;
        let height = 720u32;
        let mut cfg = VideoConfig::default();
        cfg.fps = 30;
        cfg.bitrate_mbps = 5;
        cfg.gop_seconds = 1;

        let mut vp = GpuVideoProcessor::new(&d3d, width, height, 8).unwrap();
        let mut enc = VideoEncoder::new(&d3d, &cfg, width, height).unwrap();
        let mut rb = ReplayBuffer::new(2 * HNS_PER_SEC, 64 * 1024 * 1024);

        let mut pixels = vec![0u8; (width * height * 4) as usize];
        for (i, px) in pixels.chunks_exact_mut(4).enumerate() {
            px[0] = (i % 255) as u8;
            px[1] = 100;
            px[2] = 220;
            px[3] = 255;
        }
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
        for i in 0..90i64 {
            let slot = vp.convert_bgra_to_nv12(&d3d, &bgra_tex, width, height).unwrap();
            for pkt in enc.encode_nv12_slot(&d3d, &slot, i * dur_hns, dur_hns).unwrap() {
                rb.push(pkt);
            }
        }
        for pkt in enc.drain().unwrap() {
            rb.push(pkt);
        }

        let snap = rb.snapshot().expect("snapshot");
        let streams = MuxStreams {
            video_type: enc.output_media_type().expect("video_type"),
            audio_primary_type: None,
            audio_secondary_type: None,
        };

        let out_dir = std::env::temp_dir().join(format!("rcap_mux_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out_dir);
        let mp4_path = out_dir.join("clip.mp4");
        let tmp_path = out_dir.join("clip.mp4.tmp");

        let bytes = mux_snapshot_to_mp4(&mp4_path, &snap, &streams).expect("mux_snapshot_to_mp4");
        assert!(bytes > 4096, "expected non-trivial mp4 size, got {bytes}");
        assert!(mp4_path.exists());
        assert!(!tmp_path.exists(), "temporary .tmp file must be renamed away");

        let wide: Vec<u16> = mp4_path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), None) }
            .expect("MFCreateSourceReaderFromURL");
        let native_mt = unsafe {
            reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
        }
        .expect("GetNativeMediaType video");
        let subtype = unsafe { native_mt.GetGUID(&MF_MT_SUBTYPE) }.expect("MF_MT_SUBTYPE");
        assert_eq!(subtype, MFVideoFormat_H264);
        let packed_size = unsafe { native_mt.GetUINT64(&MF_MT_FRAME_SIZE) }.expect("FRAME_SIZE");
        assert_eq!((packed_size >> 32) as u32, width);
        assert_eq!((packed_size & 0xFFFF_FFFF) as u32, height);

        drop(reader);
        let _ = std::fs::remove_dir_all(&out_dir);
    }
}
