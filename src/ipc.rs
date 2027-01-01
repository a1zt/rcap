use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, FlushFileBuffers,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows::core::PCWSTR;

pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\rcap_ipc_v1";
pub const MAX_IPC_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonState {
    Buffering,
    Paused,
    TargetLost,
    Reinitializing,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub state: DaemonState,
    pub state_detail: String,
    pub active_backend: String,
    pub active_encoder: String,
    pub capture_target: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub buffered_seconds: f64,
    pub target_seconds: u32,
    pub buffered_bytes: usize,
    pub max_bytes: usize,
    pub gop_count: usize,
    pub mic_enabled: bool,
    pub mic_muted: bool,
    pub last_saved_path: String,
    pub last_saved_time: String,
    pub last_error: String,
}

impl Default for DaemonStatus {
    fn default() -> Self {
        Self {
            state: DaemonState::Reinitializing,
            state_detail: "Starting...".to_string(),
            active_backend: "Auto".to_string(),
            active_encoder: "Initializing".to_string(),
            capture_target: "Primary Monitor".to_string(),
            width: 1920,
            height: 1080,
            fps: 60,
            buffered_seconds: 0.0,
            target_seconds: 60,
            buffered_bytes: 0,
            max_bytes: 64 * 1024 * 1024,
            gop_count: 0,
            mic_enabled: false,
            mic_muted: false,
            last_saved_path: String::new(),
            last_saved_time: String::new(),
            last_error: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IpcRequest {
    GetStatus,
    ReloadConfig,
    SaveClip,
    SetPaused { paused: bool },
    SetMicMuted { muted: bool },
    OpenSettings,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IpcResponse {
    Ok,
    Status { status: Box<DaemonStatus> },
    ClipSaved { path: String },
    Error { message: String },
}

pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), String> {
    let payload = toml::to_string(msg).map_err(|e| format!("IPC serialize error: {e}"))?;
    let bytes = payload.as_bytes();
    if bytes.len() > MAX_IPC_FRAME_BYTES {
        return Err(format!(
            "IPC payload size {} exceeds limit {}",
            bytes.len(),
            MAX_IPC_FRAME_BYTES
        ));
    }
    let len_bytes = (bytes.len() as u32).to_le_bytes();
    writer
        .write_all(&len_bytes)
        .and_then(|_| writer.write_all(bytes))
        .and_then(|_| writer.flush())
        .map_err(|e| format!("IPC write error: {e}"))
}

pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, String> {
    let mut len_buf = [0u8; 4];
    reader
        .read_exact(&mut len_buf)
        .map_err(|e| format!("IPC read header error: {e}"))?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_IPC_FRAME_BYTES {
        return Err(format!(
            "IPC frame length {len} exceeds allowed 1..={MAX_IPC_FRAME_BYTES}"
        ));
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .map_err(|e| format!("IPC read body error: {e}"))?;
    let text = std::str::from_utf8(&buf).map_err(|e| format!("IPC invalid UTF-8: {e}"))?;
    toml::from_str(text).map_err(|e| format!("IPC TOML decode error: {e}"))
}

struct PipeStream {
    handle: HANDLE,
    is_server: bool,
}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut read = 0u32;
        let to_read = buf.len().min(u32::MAX as usize) as u32;
        let res = unsafe {
            ReadFile(
                self.handle,
                Some(&mut buf[..to_read as usize]),
                Some(&mut read),
                None,
            )
        };
        match res {
            Ok(()) => Ok(read as usize),
            Err(e) => Err(io::Error::other(format!("ReadFile failed: {e}"))),
        }
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut written = 0u32;
        let to_write = buf.len().min(u32::MAX as usize) as u32;
        let res = unsafe {
            WriteFile(
                self.handle,
                Some(&buf[..to_write as usize]),
                Some(&mut written),
                None,
            )
        };
        match res {
            Ok(()) => Ok(written as usize),
            Err(e) => Err(io::Error::other(format!("WriteFile failed: {e}"))),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for PipeStream {
    fn drop(&mut self) {
        unsafe {
            if self.is_server {
                let _ = FlushFileBuffers(self.handle);
                let _ = DisconnectNamedPipe(self.handle);
            }
            let _ = CloseHandle(self.handle);
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn send_ipc_request(req: &IpcRequest) -> Result<IpcResponse, String> {
    send_ipc_request_to(DEFAULT_PIPE_NAME, req, 1500)
}

pub fn send_ipc_request_to(
    pipe_name: &str,
    req: &IpcRequest,
    timeout_ms: u32,
) -> Result<IpcResponse, String> {
    let wide = to_wide_null(pipe_name);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);

    let handle = loop {
        let res = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        match res {
            Ok(h) if h != INVALID_HANDLE_VALUE => break h,
            Ok(_) => return Err("CreateFileW returned INVALID_HANDLE_VALUE".to_string()),
            Err(err) => {
                if Instant::now() >= deadline {
                    return Err(format!("could not connect to daemon pipe {pipe_name}: {err}"));
                }
                let code = WIN32_ERROR((err.code().0 as u32) & 0xFFFF);
                if code == ERROR_PIPE_BUSY {
                    unsafe {
                        let _ = WaitNamedPipeW(PCWSTR(wide.as_ptr()), 100);
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    };

    let mut stream = PipeStream {
        handle,
        is_server: false,
    };
    write_frame(&mut stream, req)?;
    read_frame(&mut stream)
}

pub fn spawn_ipc_server<F>(stop: Arc<AtomicBool>, handler: F) -> std::thread::JoinHandle<()>
where
    F: Fn(IpcRequest) -> IpcResponse + Send + Sync + 'static,
{
    spawn_ipc_server_on(DEFAULT_PIPE_NAME.to_string(), stop, handler)
}

pub fn spawn_ipc_server_on<F>(
    pipe_name: String,
    stop: Arc<AtomicBool>,
    handler: F,
) -> std::thread::JoinHandle<()>
where
    F: Fn(IpcRequest) -> IpcResponse + Send + Sync + 'static,
{
    let handler = Arc::new(handler);
    std::thread::Builder::new()
        .name("rcap-ipc".to_string())
        .spawn(move || {
            let wide = to_wide_null(&pipe_name);
            while !stop.load(Ordering::Relaxed) {
                let handle = unsafe {
                    CreateNamedPipeW(
                        PCWSTR(wide.as_ptr()),
                        FILE_FLAGS_AND_ATTRIBUTES(PIPE_ACCESS_DUPLEX.0),
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        PIPE_UNLIMITED_INSTANCES,
                        64 * 1024,
                        64 * 1024,
                        1000,
                        None,
                    )
                };
                if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }

                let connected = match unsafe { ConnectNamedPipe(handle, None) } {
                    Ok(()) => true,
                    Err(e) => WIN32_ERROR((e.code().0 as u32) & 0xFFFF) == ERROR_PIPE_CONNECTED,
                };

                if !connected {
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                    continue;
                }

                if stop.load(Ordering::Relaxed) {
                    let mut stream = PipeStream {
                        handle,
                        is_server: true,
                    };
                    if let Ok(req) = read_frame::<_, IpcRequest>(&mut stream) {
                        let resp = handler(req);
                        let _ = write_frame(&mut stream, &resp);
                    }
                    break;
                }

                // Handle connection rapidly (TOML request/response takes < 0.2ms)
                let mut stream = PipeStream {
                    handle,
                    is_server: true,
                };
                if let Ok(req) = read_frame::<_, IpcRequest>(&mut stream) {
                    let is_shutdown = matches!(req, IpcRequest::Shutdown);
                    let resp = handler(req);
                    let _ = write_frame(&mut stream, &resp);
                    if is_shutdown {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            }
        })
        .expect("failed spawning IPC server thread")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frame_codec_roundtrips_and_rejects_oversized_length_headers() {
        let mut wire = Vec::new();
        let req = IpcRequest::SetPaused { paused: true };
        write_frame(&mut wire, &req).expect("write_frame");

        let mut cur = Cursor::new(wire);
        let decoded: IpcRequest = read_frame(&mut cur).expect("read_frame");
        assert_eq!(decoded, req);

        let bogus_len = (100u32 * 1024 * 1024).to_le_bytes();
        let mut bogus_cur = Cursor::new(bogus_len.to_vec());
        let err = read_frame::<_, IpcRequest>(&mut bogus_cur).unwrap_err();
        assert!(err.contains("exceeds"), "unexpected error: {err}");
    }

    #[test]
    fn named_pipe_server_and_client_exchange_requests_cleanly() {
        let pipe_name = format!(r"\\.\pipe\rcap_test_{}", std::process::id());
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);

        let handle = spawn_ipc_server_on(pipe_name.clone(), stop_srv, |req| match req {
            IpcRequest::GetStatus => IpcResponse::Status {
                status: Box::new(DaemonStatus {
                    state: DaemonState::Buffering,
                    buffered_seconds: 42.5,
                    ..DaemonStatus::default()
                }),
            },
            IpcRequest::SaveClip => IpcResponse::ClipSaved {
                path: "C:\\Videos\\test.mp4".to_string(),
            },
            IpcRequest::Shutdown => IpcResponse::Ok,
            _ => IpcResponse::Ok,
        });

        std::thread::sleep(Duration::from_millis(40));

        let resp1 = send_ipc_request_to(&pipe_name, &IpcRequest::GetStatus, 1000).expect("GetStatus");
        match resp1 {
            IpcResponse::Status { status } => {
                assert_eq!(status.state, DaemonState::Buffering);
                assert!((status.buffered_seconds - 42.5).abs() < 1e-6);
            }
            other => panic!("unexpected response: {other:?}"),
        }

        let resp2 = send_ipc_request_to(&pipe_name, &IpcRequest::SaveClip, 1000).expect("SaveClip");
        assert_eq!(
            resp2,
            IpcResponse::ClipSaved {
                path: "C:\\Videos\\test.mp4".to_string()
            }
        );

        stop.store(true, Ordering::SeqCst);
        let _ = send_ipc_request_to(&pipe_name, &IpcRequest::Shutdown, 500);
        let _ = handle.join();
    }
}
