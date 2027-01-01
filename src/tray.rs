use std::ffi::c_void;
use std::mem::size_of;
use std::sync::mpsc::Sender;

use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HGDIOBJ,
};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, GWLP_USERDATA, GetCursorPos, GetSystemMetrics,
    GetWindowLongPtrW, HICON, ICONINFO, MF_GRAYED, MF_SEPARATOR, MF_STRING, PostMessageW,
    PostQuitMessage, RegisterClassW, SM_CXSMICON, SetForegroundWindow, SetWindowLongPtrW,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_NULL,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

use crate::config::NotificationKind;
use crate::hotkey::{HotkeyAction, HotkeyManager};
use crate::icon_assets::{TrayTheme, TrayVisualState, render_tray_bgra};

pub const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
pub const WM_TRAY_REFRESH: u32 = WM_APP + 2;
pub const WM_TRAY_OPEN_SETTINGS: u32 = WM_APP + 3;
pub const WM_TRAY_QUIT: u32 = WM_APP + 4;

const TRAY_UID: u32 = 0x5243_4150;

const MENU_SAVE: usize = 1001;
const MENU_PAUSE_TOGGLE: usize = 1002;
const MENU_MIC_TOGGLE: usize = 1003;
const MENU_OPEN_FOLDER: usize = 1004;
const MENU_SETTINGS: usize = 1005;
const MENU_EXIT: usize = 1006;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    SaveClip,
    TogglePause,
    ToggleMicMute,
    OpenOutputFolder,
    OpenSettings,
    Exit,
    ThemeChanged,
}

#[derive(Debug, Clone)]
pub struct TrayMenuState {
    pub save_hotkey_label: String,
    pub paused: bool,
    pub mic_enabled: bool,
    pub mic_muted: bool,
    pub visual_state: TrayVisualState,
    pub tooltip: String,
}

impl Default for TrayMenuState {
    fn default() -> Self {
        Self {
            save_hotkey_label: "Alt+F10".to_string(),
            paused: false,
            mic_enabled: false,
            mic_muted: false,
            visual_state: TrayVisualState::Buffering,
            tooltip: "rcap — Instant Replay".to_string(),
        }
    }
}

pub fn detect_light_taskbar_theme() -> TrayTheme {
    let mut val: u32 = 0;
    let mut cb = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut c_void),
            Some(&mut cb),
        )
    };
    if status == ERROR_SUCCESS && val == 1 {
        TrayTheme::LightTaskbar
    } else {
        TrayTheme::DarkTaskbar
    }
}

pub fn create_hicon_from_bgra(size: u32, bgra: &[u8]) -> Result<HICON, String> {
    if bgra.len() != (size * size * 4) as usize {
        return Err("invalid BGRA buffer size for HICON".to_string());
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: bgra.len() as u32,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits: *mut c_void = std::ptr::null_mut();
    let hbm_color = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }
        .map_err(|e| format!("CreateDIBSection failed: {e}"))?;

    if bits.is_null() {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbm_color.0));
        }
        return Err("CreateDIBSection returned null pixel pointer".to_string());
    }

    unsafe {
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
    }

    let mask_stride = ((size + 15) / 16) * 2;
    let mask_bytes = vec![0u8; (mask_stride * size) as usize];
    let hbm_mask = unsafe {
        CreateBitmap(
            size as i32,
            size as i32,
            1,
            1,
            Some(mask_bytes.as_ptr() as *const c_void),
        )
    };

    let icon_info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };

    let hicon_res = unsafe { CreateIconIndirect(&icon_info) }
        .map_err(|e| format!("CreateIconIndirect failed: {e}"));

    unsafe {
        if !hbm_mask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(hbm_mask.0));
        }
        let _ = DeleteObject(HGDIOBJ(hbm_color.0));
    }

    hicon_res
}

struct WindowUserData {
    tx: Sender<TrayCommand>,
    menu_state: TrayMenuState,
}

pub struct TrayWindow {
    hwnd: HWND,
    hicon: HICON,
    theme: TrayTheme,
    user_data_ptr: *mut WindowUserData,
}

impl TrayWindow {
    pub fn new(tx: Sender<TrayCommand>, initial_state: TrayMenuState) -> Result<Self, String> {
        let hinstance = unsafe { GetModuleHandleW(None) }
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
        let class_name = w!("rcap_tray_hidden_wnd_v1");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }

        let user_data = Box::new(WindowUserData {
            tx,
            menu_state: initial_state.clone(),
        });
        let user_data_ptr = Box::into_raw(user_data);

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                w!("rcap_tray"),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        }
        .map_err(|e| {
            unsafe {
                drop(Box::from_raw(user_data_ptr));
            }
            format!("CreateWindowExW failed: {e}")
        })?;

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, user_data_ptr as isize);
        }

        let theme = detect_light_taskbar_theme();
        let icon_size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64) as u32;
        let bgra = render_tray_bgra(icon_size, theme, initial_state.visual_state);
        let hicon = create_hicon_from_bgra(icon_size, &bgra)?;

        let mut nid = base_nid(hwnd);
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        nid.hIcon = hicon;
        copy_wide_trunc(&mut nid.szTip, &initial_state.tooltip);

        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
        if !added.as_bool() {
            unsafe {
                let _ = DestroyIcon(hicon);
                let _ = DestroyWindow(hwnd);
                drop(Box::from_raw(user_data_ptr));
            }
            return Err("Shell_NotifyIconW(NIM_ADD) failed".to_string());
        }

        Ok(Self {
            hwnd,
            hicon,
            theme,
            user_data_ptr,
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn update_state(&mut self, state: TrayMenuState) {
        let new_theme = detect_light_taskbar_theme();
        let visual_changed = unsafe {
            let ud = &mut *self.user_data_ptr;
            let changed =
                ud.menu_state.visual_state != state.visual_state || self.theme != new_theme;
            ud.menu_state = state.clone();
            changed
        };
        self.theme = new_theme;

        let mut nid = base_nid(self.hwnd);
        nid.uFlags = NIF_TIP;
        copy_wide_trunc(&mut nid.szTip, &state.tooltip);

        if visual_changed {
            let icon_size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64) as u32;
            let bgra = render_tray_bgra(icon_size, self.theme, state.visual_state);
            if let Ok(new_icon) = create_hicon_from_bgra(icon_size, &bgra) {
                let old = self.hicon;
                self.hicon = new_icon;
                nid.uFlags |= NIF_ICON;
                nid.hIcon = self.hicon;
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                    let _ = DestroyIcon(old);
                }
                return;
            }
        }

        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn notify(&self, kind: NotificationKind, title: &str, body: &str, is_error: bool) {
        if matches!(kind, NotificationKind::Sound | NotificationKind::Both) {
            let alias = if is_error {
                w!("SystemHand")
            } else {
                w!("SystemAsterisk")
            };
            unsafe {
                let _ = PlaySoundW(alias, None, SND_ALIAS | SND_ASYNC | SND_NODEFAULT);
            }
        }
        if matches!(kind, NotificationKind::Toast | NotificationKind::Both) {
            let mut nid = base_nid(self.hwnd);
            nid.uFlags = NIF_INFO;
            nid.dwInfoFlags = if is_error { NIIF_ERROR } else { NIIF_INFO };
            copy_wide_trunc(&mut nid.szInfoTitle, title);
            copy_wide_trunc(&mut nid.szInfo, body);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
            }
        }
    }
}

impl Drop for TrayWindow {
    fn drop(&mut self) {
        unsafe {
            let nid = base_nid(self.hwnd);
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            if !self.hicon.is_invalid() {
                let _ = DestroyIcon(self.hicon);
            }
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            if !self.user_data_ptr.is_null() {
                drop(Box::from_raw(self.user_data_ptr));
            }
        }
    }
}

fn base_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        ..Default::default()
    }
}

fn copy_wide_trunc(dst: &mut [u16], text: &str) {
    dst.fill(0);
    if dst.is_empty() {
        return;
    }
    let cap = dst.len() - 1;
    for (slot, code) in dst.iter_mut().take(cap).zip(text.encode_utf16()) {
        *slot = code;
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowUserData;

    match msg {
        WM_HOTKEY => {
            if !ptr.is_null()
                && let Some(action) = HotkeyManager::action_from_id(wparam.0 as i32)
            {
                let ud = unsafe { &*ptr };
                let cmd = match action {
                    HotkeyAction::Save => TrayCommand::SaveClip,
                    HotkeyAction::PauseToggle => TrayCommand::TogglePause,
                    HotkeyAction::MicMuteToggle => TrayCommand::ToggleMicMute,
                };
                let _ = ud.tx.send(cmd);
            }
            LRESULT(0)
        }
        WM_TRAY_CALLBACK => {
            let event = (lparam.0 as u32) & 0xFFFF;
            if event == WM_LBUTTONDBLCLK && !ptr.is_null() {
                let ud = unsafe { &*ptr };
                let _ = ud.tx.send(TrayCommand::OpenSettings);
            } else if event == WM_RBUTTONUP && !ptr.is_null() {
                let ud = unsafe { &*ptr };
                show_context_menu(hwnd, ud);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if !ptr.is_null() {
                let ud = unsafe { &*ptr };
                let _ = ud.tx.send(TrayCommand::ThemeChanged);
            }
            LRESULT(0)
        }
        WM_TRAY_OPEN_SETTINGS => {
            if !ptr.is_null() {
                let ud = unsafe { &*ptr };
                let _ = ud.tx.send(TrayCommand::OpenSettings);
            }
            LRESULT(0)
        }
        WM_TRAY_QUIT => {
            if !ptr.is_null() {
                let ud = unsafe { &*ptr };
                let _ = ud.tx.send(TrayCommand::Exit);
            }
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn show_context_menu(hwnd: HWND, ud: &WindowUserData) {
    let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };

    let save_text = if ud.menu_state.save_hotkey_label.trim().is_empty() {
        "Save Replay".to_string()
    } else {
        format!("Save Replay ({})", ud.menu_state.save_hotkey_label)
    };
    let pause_text = if ud.menu_state.paused {
        "Resume Buffering"
    } else {
        "Pause Buffering"
    };
    let mic_text = if ud.menu_state.mic_muted {
        "Unmute Microphone"
    } else {
        "Mute Microphone"
    };

    let save_w = to_wide_null(&save_text);
    let pause_w = to_wide_null(pause_text);
    let mic_w = to_wide_null(mic_text);

    unsafe {
        let _ = AppendMenuW(hmenu, MF_STRING, MENU_SAVE, PCWSTR(save_w.as_ptr()));
        let _ = AppendMenuW(hmenu, MF_STRING, MENU_PAUSE_TOGGLE, PCWSTR(pause_w.as_ptr()));
        let mic_flags = if ud.menu_state.mic_enabled {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        let _ = AppendMenuW(hmenu, mic_flags, MENU_MIC_TOGGLE, PCWSTR(mic_w.as_ptr()));
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(hmenu, MF_STRING, MENU_OPEN_FOLDER, w!("Open Output Folder"));
        let _ = AppendMenuW(hmenu, MF_STRING, MENU_SETTINGS, w!("Settings..."));
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(hmenu, MF_STRING, MENU_EXIT, w!("Exit"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            hmenu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);

        let chosen = match cmd.0 as usize {
            MENU_SAVE => Some(TrayCommand::SaveClip),
            MENU_PAUSE_TOGGLE => Some(TrayCommand::TogglePause),
            MENU_MIC_TOGGLE => Some(TrayCommand::ToggleMicMute),
            MENU_OPEN_FOLDER => Some(TrayCommand::OpenOutputFolder),
            MENU_SETTINGS => Some(TrayCommand::OpenSettings),
            MENU_EXIT => Some(TrayCommand::Exit),
            _ => None,
        };
        if let Some(c) = chosen {
            let _ = ud.tx.send(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_and_destroys_win32_hicon_from_rendered_bgra() {
        let theme = detect_light_taskbar_theme();
        let bgra = render_tray_bgra(24, theme, TrayVisualState::Buffering);
        let hicon = create_hicon_from_bgra(24, &bgra).expect("create_hicon_from_bgra");
        assert!(!hicon.is_invalid());
        unsafe {
            DestroyIcon(hicon).expect("DestroyIcon");
        }
    }
}
