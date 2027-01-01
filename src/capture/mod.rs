pub mod audio;
pub mod d3d;
pub mod pacer;
pub mod video_dxgi;
pub mod video_wgc;

use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HWND, LPARAM, LUID, MAX_PATH, PROPERTYKEY, RECT, TRUE,
};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ERROR_NOT_FOUND, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR, MONITORINFO,
};
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ,
};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetShellWindow, GetWindowLongW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, GUID, PCWSTR, PWSTR, w};

use crate::capture::d3d::D3dContext;
use crate::capture::video_dxgi::DxgiCapturer;
use crate::capture::video_wgc::WgcCapturer;
use crate::config::{CaptureBackend, CaptureConfig, SourceKind};

// PKEY_Device_FriendlyName = {a45c254e-df1c-4efd-8020-67d146a850e0}, 14
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub device_name: String,
    pub friendly_name: String,
    pub adapter_index: u32,
    pub output_index: u32,
    pub adapter_luid: LUID,
    pub hmonitor: isize,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub is_primary: bool,
}

#[derive(Debug, Clone)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub exe_name: String,
    pub title: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFlow {
    Render,
    Capture,
}

#[derive(Debug, Clone)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug)]
pub enum CaptureError {
    DeviceLost(String),
    TargetClosed(String),
    Fatal(String),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::DeviceLost(s) => write!(f, "device lost: {s}"),
            CaptureError::TargetClosed(s) => write!(f, "target closed: {s}"),
            CaptureError::Fatal(s) => write!(f, "{s}"),
        }
    }
}

pub struct CapturedFrame {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
}

pub trait VideoCapturer: Send {
    fn backend_name(&self) -> &'static str;
    fn initial_size(&self) -> (u32, u32);
    fn poll_latest_frame(&mut self) -> Result<Option<CapturedFrame>, CaptureError>;
}

pub fn windows_build_number() -> u32 {
    let mut buf = [0u16; 64];
    let mut cb = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut cb),
        )
    };
    if status == ERROR_SUCCESS {
        let s = wide_nul_to_string(&buf);
        if let Ok(n) = s.trim().parse::<u32>() {
            return n;
        }
    }
    19045
}

pub fn choose_effective_backend(
    source_kind: SourceKind,
    requested: CaptureBackend,
    os_build: u32,
) -> CaptureBackend {
    if source_kind == SourceKind::Window {
        return CaptureBackend::Wgc;
    }
    match requested {
        CaptureBackend::Dxgi => CaptureBackend::Dxgi,
        CaptureBackend::Wgc => CaptureBackend::Wgc,
        CaptureBackend::Auto => {
            if os_build >= 22000 {
                CaptureBackend::Wgc
            } else {
                CaptureBackend::Dxgi
            }
        }
    }
}

pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>, String> {
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;

    let mut monitors = Vec::new();
    let mut adapter_idx = 0u32;

    loop {
        let adapter = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(format!("EnumAdapters1({adapter_idx}) failed: {e}")),
        };
        let adapter_desc = unsafe { adapter.GetDesc1() }
            .map_err(|e| format!("IDXGIAdapter1::GetDesc1 failed: {e}"))?;
        let gpu_name = wide_nul_to_string(&adapter_desc.Description);

        let mut output_idx = 0u32;
        loop {
            let output = match unsafe { adapter.EnumOutputs(output_idx) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => break,
            };
            if let Ok(desc) = unsafe { output.GetDesc() }
                && desc.AttachedToDesktop.as_bool()
            {
                let dev_name = wide_nul_to_string(&desc.DeviceName);
                let width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left).max(0) as u32;
                let height = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top).max(0) as u32;

                let mut mi = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let is_primary = unsafe { GetMonitorInfoW(desc.Monitor, &mut mi) }.as_bool()
                    && (mi.dwFlags & 1) != 0;

                let mut devmode = DEVMODEW {
                    dmSize: size_of::<DEVMODEW>() as u16,
                    ..Default::default()
                };
                let dev_wide: Vec<u16> = dev_name.encode_utf16().chain(std::iter::once(0)).collect();
                let refresh_hz = if unsafe {
                    EnumDisplaySettingsW(
                        PCWSTR(dev_wide.as_ptr()),
                        ENUM_CURRENT_SETTINGS,
                        &mut devmode,
                    )
                }
                .as_bool()
                {
                    devmode.dmDisplayFrequency.max(30)
                } else {
                    60
                };

                let num_label = monitors.len() + 1;
                let primary_tag = if is_primary { " [Primary]" } else { "" };
                let friendly_name = format!(
                    "Display {num_label}: {width}x{height} @{refresh_hz}Hz ({gpu_name}){primary_tag}"
                );

                monitors.push(MonitorInfo {
                    device_name: dev_name,
                    friendly_name,
                    adapter_index: adapter_idx,
                    output_index: output_idx,
                    adapter_luid: adapter_desc.AdapterLuid,
                    hmonitor: desc.Monitor.0 as isize,
                    width,
                    height,
                    refresh_hz,
                    is_primary,
                });
            }
            output_idx += 1;
        }
        adapter_idx += 1;
    }

    // Sort primary monitor first so monitors[0] is always primary by default
    monitors.sort_by_key(|m| (!m.is_primary, m.adapter_index, m.output_index));
    Ok(monitors)
}

pub fn enumerate_capture_windows() -> Vec<WindowInfo> {
    let mut list: Vec<WindowInfo> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_windows_proc), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = unsafe { &mut *(lparam.0 as *mut Vec<WindowInfo>) };
    let shell_hwnd = unsafe { GetShellWindow() };
    if hwnd == shell_hwnd || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return TRUE;
    }

    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0 {
        return TRUE;
    }

    let mut cloaked: u32 = 0;
    if unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        )
    }
    .is_ok()
        && cloaked != 0
    {
        return TRUE;
    }

    let title_len = unsafe { GetWindowTextLengthW(hwnd) };
    if title_len <= 0 {
        return TRUE;
    }
    let mut title_buf = vec![0u16; (title_len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
    if copied <= 0 {
        return TRUE;
    }
    let title = String::from_utf16_lossy(&title_buf[..copied as usize])
        .trim()
        .to_string();
    if title.is_empty() || title == "rcap — Settings" || title == "rcap_tray" {
        return TRUE;
    }

    let mut rect = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
    let width = (rect.right - rect.left).max(0) as u32;
    let height = (rect.bottom - rect.top).max(0) as u32;

    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == std::process::id() {
        return TRUE;
    }

    let exe_name = query_process_exe_name(pid).unwrap_or_else(|| format!("pid_{pid}"));

    out.push(WindowInfo {
        hwnd: hwnd.0 as isize,
        exe_name,
        title,
        width: width.max(64),
        height: height.max(64),
    });
    TRUE
}

fn query_process_exe_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; MAX_PATH as usize * 2];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(handle);
    }
    if !ok || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    Path::new(&full)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
}

pub fn find_target_window(exe: &str, title: &str) -> Option<WindowInfo> {
    let exe_q = exe.trim().to_ascii_lowercase();
    let title_q = title.trim().to_ascii_lowercase();
    if exe_q.is_empty() && title_q.is_empty() {
        return None;
    }

    let windows = enumerate_capture_windows();
    // 1. Both exe and title match (exact exe + substring title)
    if !exe_q.is_empty()
        && !title_q.is_empty()
        && let Some(w) = windows.iter().find(|w| {
            w.exe_name.to_ascii_lowercase() == exe_q
                && w.title.to_ascii_lowercase().contains(&title_q)
        })
    {
        return Some(w.clone());
    }
    // 2. Exe match alone (great when game changes title dynamically, e.g. map/FPS counter in title)
    if !exe_q.is_empty()
        && let Some(w) = windows
            .iter()
            .find(|w| w.exe_name.to_ascii_lowercase() == exe_q)
    {
        return Some(w.clone());
    }
    // 3. Title substring match
    if !title_q.is_empty()
        && let Some(w) = windows
            .iter()
            .find(|w| w.title.to_ascii_lowercase().contains(&title_q))
    {
        return Some(w.clone());
    }
    None
}

pub fn enumerate_audio_devices(flow: AudioFlow) -> Vec<AudioDeviceInfo> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let Ok(enumerator) = (unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }) else {
        return Vec::new();
    };

    let data_flow = match flow {
        AudioFlow::Render => eRender,
        AudioFlow::Capture => eCapture,
    };

    let default_id = unsafe { enumerator.GetDefaultAudioEndpoint(data_flow, eConsole) }
        .ok()
        .and_then(|dev| read_device_id(&dev));

    let Ok(collection) = (unsafe { enumerator.EnumAudioEndpoints(data_flow, DEVICE_STATE_ACTIVE) })
    else {
        return Vec::new();
    };

    let count = unsafe { collection.GetCount() }.unwrap_or(0);
    let mut devices = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let Ok(dev) = (unsafe { collection.Item(idx) }) else {
            continue;
        };
        let Some(id) = read_device_id(&dev) else {
            continue;
        };
        let name = read_device_friendly_name(&dev).unwrap_or_else(|| format!("Audio Device {}", idx + 1));
        let is_default = default_id.as_deref() == Some(id.as_str());
        devices.push(AudioDeviceInfo {
            id,
            name,
            is_default,
        });
    }
    devices
}

fn read_device_id(dev: &windows::Win32::Media::Audio::IMMDevice) -> Option<String> {
    let raw: PWSTR = unsafe { dev.GetId() }.ok()?;
    let s = unsafe { raw.to_string() }.ok();
    unsafe {
        CoTaskMemFree(Some(raw.0 as *const c_void));
    }
    s
}

fn read_device_friendly_name(dev: &windows::Win32::Media::Audio::IMMDevice) -> Option<String> {
    let store = unsafe { dev.OpenPropertyStore(STGM_READ) }.ok()?;
    let prop = unsafe { store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME) }.ok()?;
    let raw: PWSTR = unsafe { PropVariantToStringAlloc(&prop) }.ok()?;
    let s = unsafe { raw.to_string() }.ok();
    unsafe {
        CoTaskMemFree(Some(raw.0 as *const c_void));
    }
    s
}

pub fn open_video_capturer(
    cfg: &CaptureConfig,
) -> Result<(D3dContext, Box<dyn VideoCapturer>, String), CaptureError> {
    let os_build = windows_build_number();
    let backend = choose_effective_backend(cfg.source_kind, cfg.backend, os_build);

    match cfg.source_kind {
        SourceKind::Monitor => {
            let monitors = enumerate_monitors().map_err(CaptureError::Fatal)?;
            if monitors.is_empty() {
                return Err(CaptureError::Fatal("no active monitors detected".to_string()));
            }
            let mon = if cfg.monitor_id.trim().is_empty() {
                &monitors[0]
            } else {
                monitors
                    .iter()
                    .find(|m| m.device_name.eq_ignore_ascii_case(cfg.monitor_id.trim()))
                    .unwrap_or(&monitors[0])
            };

            let d3d = D3dContext::new(Some(mon.adapter_index)).map_err(CaptureError::Fatal)?;
            let label = mon
                .device_name
                .trim_start_matches(r"\\.\")
                .to_string();

            match backend {
                CaptureBackend::Dxgi => match DxgiCapturer::new(&d3d, mon.output_index, cfg.cursor) {
                    Ok(cap) => Ok((d3d, Box::new(cap), label)),
                    Err(_err) if cfg.backend == CaptureBackend::Auto => {
                        let wgc = WgcCapturer::for_monitor(
                            &d3d,
                            hmonitor_from_isize(mon.hmonitor),
                            cfg.cursor,
                        )?;
                        Ok((d3d, Box::new(wgc), label))
                    }
                    Err(err) => Err(err),
                },
                CaptureBackend::Wgc | CaptureBackend::Auto => {
                    match WgcCapturer::for_monitor(&d3d, hmonitor_from_isize(mon.hmonitor), cfg.cursor)
                    {
                        Ok(cap) => Ok((d3d, Box::new(cap), label)),
                        Err(_err) if cfg.backend == CaptureBackend::Auto => {
                            let dxgi = DxgiCapturer::new(&d3d, mon.output_index, cfg.cursor)?;
                            Ok((d3d, Box::new(dxgi), label))
                        }
                        Err(err) => Err(err),
                    }
                }
            }
        }
        SourceKind::Window => {
            let win = find_target_window(&cfg.window_exe, &cfg.window_title).ok_or_else(|| {
                CaptureError::TargetClosed(format!(
                    "target window not found (exe='{}', title='{}')",
                    cfg.window_exe, cfg.window_title
                ))
            })?;
            let d3d = D3dContext::new(None).map_err(CaptureError::Fatal)?;
            let label = win
                .exe_name
                .strip_suffix(".exe")
                .or_else(|| win.exe_name.strip_suffix(".EXE"))
                .unwrap_or(&win.exe_name)
                .to_string();
            let wgc = WgcCapturer::for_window(&d3d, hwnd_from_isize(win.hwnd), cfg.cursor)?;
            Ok((d3d, Box::new(wgc), label))
        }
    }
}

pub fn wide_nul_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub fn hmonitor_from_isize(raw: isize) -> HMONITOR {
    HMONITOR(raw as *mut c_void)
}

pub fn hwnd_from_isize(raw: isize) -> HWND {
    HWND(raw as *mut c_void)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_backend_picks_dxgi_for_win10_monitor_and_wgc_for_window() {
        assert_eq!(
            choose_effective_backend(SourceKind::Monitor, CaptureBackend::Auto, 19045),
            CaptureBackend::Dxgi
        );
        assert_eq!(
            choose_effective_backend(SourceKind::Monitor, CaptureBackend::Auto, 22631),
            CaptureBackend::Wgc
        );
        assert_eq!(
            choose_effective_backend(SourceKind::Window, CaptureBackend::Auto, 19045),
            CaptureBackend::Wgc
        );
        assert_eq!(
            choose_effective_backend(SourceKind::Window, CaptureBackend::Dxgi, 19045),
            CaptureBackend::Wgc
        );
    }

    #[test]
    fn enumerates_live_monitors_and_os_build() {
        let build = windows_build_number();
        assert!(build >= 19041, "expected Win10 2004+ build, got {build}");

        let monitors = enumerate_monitors().expect("enumerate_monitors");
        assert!(!monitors.is_empty(), "expected at least 1 connected monitor");
        assert!(monitors.iter().any(|m| m.is_primary));
        assert!(monitors[0].width >= 640 && monitors[0].height >= 480);

        let _windows = enumerate_capture_windows();
        let _render_devs = enumerate_audio_devices(AudioFlow::Render);
    }
}
