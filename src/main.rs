#![cfg_attr(not(test), windows_subsystem = "windows")]

use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, WPARAM,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowW, GetMessageW, KillTimer, MSG, PostMessageW, SW_RESTORE,
    SetForegroundWindow, SetTimer, ShowWindow, TranslateMessage, WM_TIMER,
};
use windows::core::{PCWSTR, w};

use rcap::config::{Config, NotificationKind};
use rcap::hotkey::HotkeyManager;
use rcap::icon_assets::TrayVisualState;
use rcap::ipc::{
    DaemonState, IpcRequest, IpcResponse, send_ipc_request, spawn_ipc_server,
};
use rcap::log::init_logger;
use rcap::pipeline::{PipelineEvent, PipelineHandle};
use rcap::settings_ui::{SETTINGS_WINDOW_TITLE, run_settings_app};
use rcap::tray::{
    TrayCommand, TrayMenuState, TrayWindow, WM_TRAY_OPEN_SETTINGS, WM_TRAY_QUIT, WM_TRAY_REFRESH,
};
use rcap::{CliMode, log_error, log_info, log_warn, open_path_in_shell, parse_cli_args};

const DAEMON_MUTEX_NAME: PCWSTR = w!(r"Local\rcap_daemon_v1");
const SETTINGS_MUTEX_NAME: PCWSTR = w!(r"Local\rcap_settings_v1");
const TRAY_TIMER_ID: usize = 42;

struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn try_acquire_mutex(name: PCWSTR) -> Result<Option<SingleInstanceGuard>, String> {
    let handle = unsafe { CreateMutexW(None, false, name) }
        .map_err(|e| format!("CreateMutexW failed: {e}"))?;
    let last_err = unsafe { GetLastError() };
    if last_err == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Ok(None);
    }
    Ok(Some(SingleInstanceGuard(handle)))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_cli_args(&args) {
        CliMode::Settings => run_settings_mode(),
        CliMode::SaveClip => match send_ipc_request(&IpcRequest::SaveClip) {
            Ok(IpcResponse::ClipSaved { .. }) => ExitCode::SUCCESS,
            _ => ExitCode::FAILURE,
        },
        CliMode::Quit => match send_ipc_request(&IpcRequest::Shutdown) {
            Ok(_) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        },
        CliMode::Status { out_file } => match send_ipc_request(&IpcRequest::GetStatus) {
            Ok(IpcResponse::Status { status }) => {
                if let Ok(toml_text) = toml::to_string_pretty(&*status)
                    && let Some(path) = out_file
                {
                    let _ = std::fs::write(path, toml_text);
                }
                ExitCode::SUCCESS
            }
            _ => ExitCode::FAILURE,
        },
        CliMode::Daemon => run_daemon_mode(),
    }
}

fn run_settings_mode() -> ExitCode {
    match try_acquire_mutex(SETTINGS_MUTEX_NAME) {
        Ok(None) => {
            focus_existing_settings_window();
            return ExitCode::SUCCESS;
        }
        Err(_) => {}
        Ok(Some(_guard)) => {
            if run_settings_app().is_err() {
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
    }
    ExitCode::SUCCESS
}

fn focus_existing_settings_window() {
    let title: Vec<u16> = SETTINGS_WINDOW_TITLE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) }
        && !hwnd.is_invalid()
    {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

fn spawn_settings_subprocess() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe).arg("--settings").spawn();
    }
}

fn run_daemon_mode() -> ExitCode {
    let _instance_guard = match try_acquire_mutex(DAEMON_MUTEX_NAME) {
        Ok(Some(g)) => g,
        Ok(None) => {
            // Daemon is already running in tray -> open Settings UI for the user and exit 0
            if send_ipc_request(&IpcRequest::OpenSettings).is_err() {
                spawn_settings_subprocess();
            }
            return ExitCode::SUCCESS;
        }
        Err(_) => return ExitCode::FAILURE,
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let cfg = Config::load_or_default().unwrap_or_default();
    init_logger(cfg.system.log_level);
    log_info!("rcap daemon starting");

    let (tray_tx, tray_rx) = mpsc::channel::<TrayCommand>();
    let initial_menu = TrayMenuState {
        save_hotkey_label: cfg.hotkeys.save.clone(),
        paused: false,
        mic_enabled: cfg.audio.mic_enabled,
        mic_muted: false,
        visual_state: TrayVisualState::Buffering,
        tooltip: "rcap — Starting...".to_string(),
    };

    let mut tray = match TrayWindow::new(tray_tx, initial_menu) {
        Ok(t) => t,
        Err(e) => {
            log_error!("failed creating system tray icon: {e}");
            return ExitCode::FAILURE;
        }
    };
    let hwnd_raw = tray.hwnd().0 as isize;

    let mut hotkeys = HotkeyManager::new(tray.hwnd());
    for warn in hotkeys.apply_config(&cfg.hotkeys) {
        log_warn!("{warn}");
    }

    let (pipe_ev_tx, pipe_ev_rx) = mpsc::channel::<PipelineEvent>();
    let pipeline = Arc::new(PipelineHandle::start(cfg, move |ev| {
        let _ = pipe_ev_tx.send(ev);
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_TRAY_REFRESH, WPARAM(0), LPARAM(0));
        }
    }));

    let ipc_stop = Arc::new(AtomicBool::new(false));
    let pipeline_ipc = Arc::clone(&pipeline);
    let ipc_thread = spawn_ipc_server(Arc::clone(&ipc_stop), move |req| {
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        match req {
            IpcRequest::GetStatus => IpcResponse::Status {
                status: Box::new(pipeline_ipc.status()),
            },
            IpcRequest::ReloadConfig => match Config::load_or_default() {
                Ok(new_cfg) => {
                    pipeline_ipc.apply_new_config(new_cfg);
                    unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_TRAY_REFRESH, WPARAM(1), LPARAM(0));
                    }
                    IpcResponse::Ok
                }
                Err(message) => IpcResponse::Error { message },
            },
            IpcRequest::SaveClip => match pipeline_ipc.save_clip_blocking() {
                Ok(path) => IpcResponse::ClipSaved {
                    path: path.to_string_lossy().to_string(),
                },
                Err(message) => IpcResponse::Error { message },
            },
            IpcRequest::SetPaused { paused } => {
                pipeline_ipc.set_paused(paused);
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_TRAY_REFRESH, WPARAM(0), LPARAM(0));
                }
                IpcResponse::Ok
            }
            IpcRequest::SetMicMuted { muted } => {
                pipeline_ipc.set_mic_muted(muted);
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_TRAY_REFRESH, WPARAM(0), LPARAM(0));
                }
                IpcResponse::Ok
            }
            IpcRequest::OpenSettings => {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_TRAY_OPEN_SETTINGS, WPARAM(0), LPARAM(0));
                }
                IpcResponse::Ok
            }
            IpcRequest::Shutdown => {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_TRAY_QUIT, WPARAM(0), LPARAM(0));
                }
                IpcResponse::Ok
            }
        }
    });

    // Low-frequency 1-second timer solely to keep tray hover tooltip duration fresh; 0% idle CPU
    unsafe {
        let _ = SetTimer(Some(tray.hwnd()), TRAY_TIMER_ID, 1000, None);
    }

    let mut msg = MSG::default();
    loop {
        let gm = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if gm.0 <= 0 {
            break;
        }

        if msg.message == WM_TRAY_REFRESH && msg.wParam.0 == 1 {
            let latest_cfg = pipeline.config();
            for warn in hotkeys.apply_config(&latest_cfg.hotkeys) {
                log_warn!("{warn}");
            }
        }

        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let mut should_exit = false;
        while let Ok(cmd) = tray_rx.try_recv() {
            match cmd {
                TrayCommand::SaveClip => {
                    if let Err(e) = pipeline.trigger_save_async()
                        && e != "save debounced"
                    {
                        tray.notify(NotificationKind::Toast, "rcap", &e, true);
                    }
                }
                TrayCommand::TogglePause => {
                    pipeline.toggle_paused();
                }
                TrayCommand::ToggleMicMute => {
                    pipeline.toggle_mic_muted();
                }
                TrayCommand::OpenOutputFolder => {
                    let dir = pipeline.config().resolved_output_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    open_path_in_shell(&dir);
                }
                TrayCommand::OpenSettings => {
                    spawn_settings_subprocess();
                }
                TrayCommand::ThemeChanged => {}
                TrayCommand::Exit => {
                    should_exit = true;
                }
            }
        }

        while let Ok(pev) = pipe_ev_rx.try_recv() {
            let notif_kind = pipeline.config().output.notification;
            match pev {
                PipelineEvent::ClipSaved { path, bytes } => {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.to_string_lossy().to_string());
                    let body = format!(
                        "Saved {} ({:.1} MiB)",
                        name,
                        bytes as f64 / (1024.0 * 1024.0)
                    );
                    tray.notify(notif_kind, "Replay Saved", &body, false);
                }
                PipelineEvent::Error { message } => {
                    tray.notify(notif_kind, "rcap Error", &message, true);
                }
                PipelineEvent::StateChanged => {}
            }
        }

        if should_exit {
            break;
        }

        if msg.message == WM_TIMER || msg.message == WM_TRAY_REFRESH || !should_exit {
            sync_tray_menu(&mut tray, &pipeline);
        }
    }

    unsafe {
        let _ = KillTimer(Some(tray.hwnd()), TRAY_TIMER_ID);
    }
    ipc_stop.store(true, Ordering::SeqCst);
    drop(hotkeys);
    drop(tray);
    if let Ok(mut owned) = Arc::try_unwrap(pipeline) {
        owned.shutdown();
    } else {
        // Ensure background threads halt even if IPC closure still holds an Arc briefly
        let _ = send_ipc_request(&IpcRequest::Shutdown);
        let _ = ipc_thread.join();
    }
    log_info!("rcap daemon exited cleanly");
    ExitCode::SUCCESS
}

fn sync_tray_menu(tray: &mut TrayWindow, pipeline: &PipelineHandle) {
    let st = pipeline.status();
    let cfg = pipeline.config();

    let visual_state = match st.state {
        DaemonState::Buffering => TrayVisualState::Buffering,
        DaemonState::Paused | DaemonState::TargetLost | DaemonState::Reinitializing => {
            TrayVisualState::Paused
        }
        DaemonState::Error => TrayVisualState::Error,
    };

    let mb = st.buffered_bytes as f64 / (1024.0 * 1024.0);
    let tooltip = match st.state {
        DaemonState::Buffering => format!(
            "rcap — Buffering {:.0}/{}s ({:.0} MiB)",
            st.buffered_seconds, st.target_seconds, mb
        ),
        DaemonState::Paused => "rcap — Paused".to_string(),
        DaemonState::TargetLost => format!("rcap — {}", st.state_detail),
        DaemonState::Reinitializing => "rcap — Starting...".to_string(),
        DaemonState::Error => format!("rcap — {}", st.state_detail),
    };

    tray.update_state(TrayMenuState {
        save_hotkey_label: cfg.hotkeys.save,
        paused: st.state == DaemonState::Paused,
        mic_enabled: st.mic_enabled,
        mic_muted: st.mic_muted,
        visual_state,
        tooltip,
    });
}
