pub mod audio;
pub mod video;

use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, MF_VERSION, MFCreateMediaType, MFSTARTUP_NOSOCKET, MFStartup,
};

/// Thread-safe wrapper around an immutable finalized Media Foundation `IMFMediaType`
/// (COM MTA Media Foundation media types are free-threaded once finalized).
#[derive(Clone)]
pub struct SendMediaType(pub IMFMediaType);

unsafe impl Send for SendMediaType {}
unsafe impl Sync for SendMediaType {}

pub fn ensure_mf_started() -> Result<(), String> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
        .map_err(|e| format!("MFStartup failed: {e}"))
}

pub fn clone_media_type(src: &IMFMediaType) -> Result<SendMediaType, String> {
    let dst = unsafe { MFCreateMediaType() }
        .map_err(|e| format!("MFCreateMediaType failed: {e}"))?;
    unsafe { src.CopyAllItems(&dst) }
        .map_err(|e| format!("IMFMediaType::CopyAllItems failed: {e}"))?;
    Ok(SendMediaType(dst))
}
