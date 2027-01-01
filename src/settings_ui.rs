use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_ADD, VK_BACK, VK_DELETE, VK_DIVIDE, VK_DOWN,
    VK_END, VK_F1, VK_HOME, VK_INSERT, VK_LEFT, VK_MULTIPLY, VK_NEXT, VK_NUMPAD0, VK_OEM_1,
    VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS,
    VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_SUBTRACT,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
};

use crate::autostart::{is_autostart_enabled, set_autostart_enabled};
use crate::capture::{
    AudioDeviceInfo, AudioFlow, MonitorInfo, WindowInfo, enumerate_audio_devices,
    enumerate_capture_windows, enumerate_monitors,
};
use crate::config::{
    AudioTrackMode, CaptureBackend, Config, DateTimeParts, LogLevel, NotificationKind, RateControl,
    ResolutionPreset, SourceKind, VideoCodec, default_config_path,
};
use crate::hotkey::{HotkeySpec, format_hotkey};
use crate::icon_assets::{TrayTheme, TrayVisualState, render_tray_bgra};
use crate::ipc::{DaemonState, DaemonStatus, IpcRequest, IpcResponse, send_ipc_request};
use crate::log::log_file_path;
use crate::open_path_in_shell;

pub const SETTINGS_WINDOW_TITLE: &str = "rcap — Settings";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Source,
    VideoBuffer,
    Audio,
    HotkeysOutput,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordingHotkey {
    Save,
    Pause,
    MicMute,
}

pub fn run_settings_app() -> Result<(), String> {
    let icon = build_window_icon();
    let viewport = egui::ViewportBuilder::default()
        .with_title(SETTINGS_WINDOW_TITLE)
        .with_inner_size([620.0, 690.0])
        .with_min_inner_size([540.0, 560.0])
        .with_icon(icon);

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        SETTINGS_WINDOW_TITLE,
        options,
        Box::new(|_cc| Ok(Box::new(SettingsApp::new()))),
    )
    .map_err(|e| format!("eframe::run_native failed: {e}"))
}

fn build_window_icon() -> Arc<egui::IconData> {
    let bgra = render_tray_bgra(32, TrayTheme::DarkTaskbar, TrayVisualState::Buffering);
    let mut rgba = Vec::with_capacity(bgra.len());
    for px in bgra.chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    Arc::new(egui::IconData {
        rgba,
        width: 32,
        height: 32,
    })
}

struct SettingsApp {
    cfg: Config,
    active_tab: Tab,
    monitors: Vec<MonitorInfo>,
    windows: Vec<WindowInfo>,
    render_devices: Vec<AudioDeviceInfo>,
    capture_devices: Vec<AudioDeviceInfo>,
    recording_hotkey: Option<RecordingHotkey>,
    banner: Option<(String, bool)>,
    live_status: Arc<Mutex<Option<DaemonStatus>>>,
    stop_poller: Arc<AtomicBool>,
}

impl SettingsApp {
    fn new() -> Self {
        let mut cfg = Config::load_or_default().unwrap_or_default();
        cfg.system.autostart = is_autostart_enabled();

        let monitors = enumerate_monitors().unwrap_or_default();
        let windows = enumerate_capture_windows();
        let render_devices = enumerate_audio_devices(AudioFlow::Render);
        let capture_devices = enumerate_audio_devices(AudioFlow::Capture);

        let live_status: Arc<Mutex<Option<DaemonStatus>>> = Arc::new(Mutex::new(None));
        let stop_poller = Arc::new(AtomicBool::new(false));
        let status_bg = Arc::clone(&live_status);
        let stop_bg = Arc::clone(&stop_poller);

        std::thread::Builder::new()
            .name("rcap-settings-poll".to_string())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    let fetched = match send_ipc_request(&IpcRequest::GetStatus) {
                        Ok(IpcResponse::Status { status }) => Some(*status),
                        _ => None,
                    };
                    if let Ok(mut g) = status_bg.lock() {
                        *g = fetched;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            })
            .ok();

        Self {
            cfg,
            active_tab: Tab::Source,
            monitors,
            windows,
            render_devices,
            capture_devices,
            recording_hotkey: None,
            banner: None,
            live_status,
            stop_poller,
        }
    }

    fn refresh_sources(&mut self) {
        self.monitors = enumerate_monitors().unwrap_or_default();
        self.windows = enumerate_capture_windows();
        self.render_devices = enumerate_audio_devices(AudioFlow::Render);
        self.capture_devices = enumerate_audio_devices(AudioFlow::Capture);
    }

    fn apply_and_save(&mut self) {
        if let Err(e) = self.cfg.validate() {
            self.banner = Some((format!("Validation error: {e}"), true));
            return;
        }
        let path = default_config_path();
        if let Err(e) = self.cfg.save_atomic(&path) {
            self.banner = Some((format!("Failed writing config.toml: {e}"), true));
            return;
        }
        if let Err(e) = set_autostart_enabled(self.cfg.system.autostart) {
            self.banner = Some((format!("Saved config, autostart warning: {e}"), true));
            return;
        }
        match send_ipc_request(&IpcRequest::ReloadConfig) {
            Ok(IpcResponse::Ok) => {
                self.banner = Some(("Settings saved and applied live to daemon.".to_string(), false));
            }
            Ok(IpcResponse::Error { message }) => {
                self.banner = Some((format!("Daemon reload error: {message}"), true));
            }
            _ => {
                self.banner = Some((
                    "Settings saved to config.toml (daemon is currently offline).".to_string(),
                    false,
                ));
            }
        }
    }

    fn capture_hotkey_input(&mut self, ui: &mut egui::Ui) {
        let Some(target) = self.recording_hotkey else {
            return;
        };

        let mut captured: Option<Option<String>> = None;
        ui.input(|input| {
            for ev in &input.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = ev
                {
                    if *key == egui::Key::Escape {
                        captured = Some(None);
                        break;
                    }
                    if let Some(vk) = egui_key_to_vk(*key) {
                        let mut mods = 0u32;
                        if modifiers.ctrl || modifiers.command {
                            mods |= MOD_CONTROL.0;
                        }
                        if modifiers.alt {
                            mods |= MOD_ALT.0;
                        }
                        if modifiers.shift {
                            mods |= MOD_SHIFT.0;
                        }
                        let formatted = format_hotkey(HotkeySpec {
                            modifiers: mods & !MOD_WIN.0,
                            vk,
                        });
                        captured = Some(Some(formatted));
                        break;
                    }
                }
            }
        });

        if let Some(outcome) = captured {
            if let Some(new_hk) = outcome {
                match target {
                    RecordingHotkey::Save => self.cfg.hotkeys.save = new_hk,
                    RecordingHotkey::Pause => self.cfg.hotkeys.pause_toggle = new_hk,
                    RecordingHotkey::MicMute => self.cfg.hotkeys.mic_mute_toggle = new_hk,
                }
            }
            self.recording_hotkey = None;
        }
    }

    fn render_header(&mut self, ui: &mut egui::Ui) {
        let st_opt = self.live_status.lock().ok().and_then(|g| g.clone());

        ui.horizontal(|ui| {
            if let Some(st) = &st_opt {
                let (badge_color, label) = match st.state {
                    DaemonState::Buffering => (egui::Color32::from_rgb(240, 78, 31), "● BUFFERING"),
                    DaemonState::Paused => (egui::Color32::from_rgb(138, 143, 152), "❚❚ PAUSED"),
                    DaemonState::TargetLost => (egui::Color32::from_rgb(235, 168, 35), "◌ WAITING"),
                    DaemonState::Reinitializing => {
                        (egui::Color32::from_rgb(100, 160, 240), "↻ STARTING")
                    }
                    DaemonState::Error => (egui::Color32::from_rgb(229, 57, 53), "⚠ ERROR"),
                };
                ui.colored_label(badge_color, egui::RichText::new(label).strong());
                ui.separator();
                ui.label(format!(
                    "{} • {} • {}x{} @ {}fps",
                    st.active_backend, st.active_encoder, st.width, st.height, st.fps
                ));
            } else {
                ui.colored_label(
                    egui::Color32::GRAY,
                    egui::RichText::new("○ DAEMON OFFLINE").strong(),
                );
            }
        });

        if let Some(st) = &st_opt {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let frac = if st.target_seconds > 0 {
                    (st.buffered_seconds as f32 / st.target_seconds as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let used_mb = st.buffered_bytes as f64 / (1024.0 * 1024.0);
                let cap_mb = st.max_bytes as f64 / (1024.0 * 1024.0);
                let bar_text = format!(
                    "{:.1} / {} s   ({:.1} / {:.0} MiB • {} GOPs)",
                    st.buffered_seconds, st.target_seconds, used_mb, cap_mb, st.gop_count
                );
                ui.add(
                    egui::ProgressBar::new(frac)
                        .desired_width(340.0)
                        .text(bar_text),
                );

                if ui.button("Save Replay Now").clicked() {
                    match send_ipc_request(&IpcRequest::SaveClip) {
                        Ok(IpcResponse::ClipSaved { path }) => {
                            self.banner = Some((format!("Saved clip: {path}"), false));
                        }
                        Ok(IpcResponse::Error { message }) | Err(message) => {
                            self.banner = Some((message, true));
                        }
                        _ => {}
                    }
                }

                let is_paused = st.state == DaemonState::Paused;
                let pause_btn = if is_paused { "Resume" } else { "Pause" };
                if ui.button(pause_btn).clicked() {
                    let _ = send_ipc_request(&IpcRequest::SetPaused { paused: !is_paused });
                }
            });
            if !st.last_error.is_empty() && st.state == DaemonState::Error {
                ui.colored_label(egui::Color32::from_rgb(229, 80, 75), &st.last_error);
            }
        }
    }

    fn render_source_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Capture Source");
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.radio_value(
                &mut self.cfg.capture.source_kind,
                SourceKind::Monitor,
                "Full Monitor",
            );
            ui.radio_value(
                &mut self.cfg.capture.source_kind,
                SourceKind::Window,
                "Specific Window / Game",
            );
            if ui.button("Refresh List").clicked() {
                self.refresh_sources();
            }
        });
        ui.add_space(8.0);

        match self.cfg.capture.source_kind {
            SourceKind::Monitor => {
                let current_label = if self.cfg.capture.monitor_id.is_empty() {
                    "Primary Monitor (Default)".to_string()
                } else {
                    self.monitors
                        .iter()
                        .find(|m| m.device_name == self.cfg.capture.monitor_id)
                        .map(|m| m.friendly_name.clone())
                        .unwrap_or_else(|| self.cfg.capture.monitor_id.clone())
                };

                egui::ComboBox::from_label("Monitor")
                    .width(420.0)
                    .selected_text(current_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.cfg.capture.monitor_id,
                            String::new(),
                            "Primary Monitor (Default)",
                        );
                        for m in &self.monitors {
                            ui.selectable_value(
                                &mut self.cfg.capture.monitor_id,
                                m.device_name.clone(),
                                &m.friendly_name,
                            );
                        }
                    });
            }
            SourceKind::Window => {
                let preview = if self.cfg.capture.window_exe.is_empty()
                    && self.cfg.capture.window_title.is_empty()
                {
                    "Select a running window...".to_string()
                } else {
                    format!(
                        "{} — {}",
                        self.cfg.capture.window_exe, self.cfg.capture.window_title
                    )
                };

                egui::ComboBox::from_label("Running Windows")
                    .width(420.0)
                    .selected_text(preview)
                    .show_ui(ui, |ui| {
                        for w in &self.windows {
                            let label =
                                format!("{} — {} ({}x{})", w.exe_name, w.title, w.width, w.height);
                            if ui.selectable_label(false, label).clicked() {
                                self.cfg.capture.window_exe = w.exe_name.clone();
                                self.cfg.capture.window_title = w.title.clone();
                            }
                        }
                    });

                ui.add_space(4.0);
                egui::Grid::new("win_match_grid")
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Executable name:");
                        ui.text_edit_singleline(&mut self.cfg.capture.window_exe);
                        ui.end_row();

                        ui.label("Window title filter:");
                        ui.text_edit_singleline(&mut self.cfg.capture.window_title);
                        ui.end_row();
                    });

                ui.add_space(4.0);
                ui.checkbox(
                    &mut self.cfg.capture.auto_reattach_window,
                    "Automatically re-attach when target window/game reopens (preserves replay buffer on close)",
                );
            }
        }

        ui.add_space(10.0);
        egui::ComboBox::from_label("Capture Backend")
            .selected_text(match self.cfg.capture.backend {
                CaptureBackend::Auto => "Auto (DXGI on Win10 monitors, WGC on windows/Win11)",
                CaptureBackend::Dxgi => "DXGI Desktop Duplication (Monitor only, no Win10 border)",
                CaptureBackend::Wgc => "Windows Graphics Capture (WGC)",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut self.cfg.capture.backend,
                    CaptureBackend::Auto,
                    "Auto (Recommended)",
                );
                ui.selectable_value(
                    &mut self.cfg.capture.backend,
                    CaptureBackend::Dxgi,
                    "DXGI Desktop Duplication",
                );
                ui.selectable_value(
                    &mut self.cfg.capture.backend,
                    CaptureBackend::Wgc,
                    "Windows Graphics Capture (WGC)",
                );
            });

        ui.add_space(6.0);
        ui.checkbox(&mut self.cfg.capture.cursor, "Include mouse cursor in video");
    }

    fn render_video_buffer_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Video Encoding & RAM Replay Buffer");
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.label("Replay Duration:");
            for preset_s in [15u32, 30, 60, 120, 300] {
                let label = if preset_s >= 60 && preset_s % 60 == 0 {
                    format!("{}m", preset_s / 60)
                } else {
                    format!("{preset_s}s")
                };
                if ui
                    .selectable_label(self.cfg.buffer.duration_seconds == preset_s, label)
                    .clicked()
                {
                    self.cfg.buffer.duration_seconds = preset_s;
                }
            }
            ui.add(
                egui::DragValue::new(&mut self.cfg.buffer.duration_seconds)
                    .range(5..=1800)
                    .suffix(" s"),
            );
        });

        ui.add_space(6.0);
        egui::Grid::new("video_grid")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label("Codec:");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.cfg.video.codec, VideoCodec::H264, "H.264 (AVC)");
                    ui.selectable_value(&mut self.cfg.video.codec, VideoCodec::Hevc, "HEVC (H.265)");
                });
                ui.end_row();

                ui.label("Frame Rate (FPS):");
                ui.horizontal(|ui| {
                    for f in [30u32, 60, 120] {
                        if ui
                            .selectable_label(self.cfg.video.fps == f, format!("{f}"))
                            .clicked()
                        {
                            self.cfg.video.fps = f;
                        }
                    }
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.video.fps)
                            .range(1..=240)
                            .suffix(" fps"),
                    );
                });
                ui.end_row();

                ui.label("Output Resolution:");
                egui::ComboBox::from_id_salt("res_preset")
                    .selected_text(match self.cfg.video.resolution_preset {
                        ResolutionPreset::Native => "Native (Source resolution)",
                        ResolutionPreset::P2160 => "2160p (3840×2160 4K)",
                        ResolutionPreset::P1440 => "1440p (2560×1440 QHD)",
                        ResolutionPreset::P1080 => "1080p (1920×1080 FHD)",
                        ResolutionPreset::P720 => "720p (1280×720 HD)",
                        ResolutionPreset::Custom => "Custom dimensions",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.cfg.video.resolution_preset,
                            ResolutionPreset::Native,
                            "Native",
                        );
                        ui.selectable_value(
                            &mut self.cfg.video.resolution_preset,
                            ResolutionPreset::P2160,
                            "2160p (4K)",
                        );
                        ui.selectable_value(
                            &mut self.cfg.video.resolution_preset,
                            ResolutionPreset::P1440,
                            "1440p (QHD)",
                        );
                        ui.selectable_value(
                            &mut self.cfg.video.resolution_preset,
                            ResolutionPreset::P1080,
                            "1080p (FHD)",
                        );
                        ui.selectable_value(
                            &mut self.cfg.video.resolution_preset,
                            ResolutionPreset::P720,
                            "720p (HD)",
                        );
                        ui.selectable_value(
                            &mut self.cfg.video.resolution_preset,
                            ResolutionPreset::Custom,
                            "Custom",
                        );
                    });
                ui.end_row();

                if self.cfg.video.resolution_preset == ResolutionPreset::Custom {
                    ui.label("Custom Size:");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut self.cfg.video.custom_width)
                                .range(64..=7680)
                                .suffix(" px"),
                        );
                        ui.label("×");
                        ui.add(
                            egui::DragValue::new(&mut self.cfg.video.custom_height)
                                .range(64..=4320)
                                .suffix(" px"),
                        );
                    });
                    ui.end_row();
                }

                ui.label("Rate Control:");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.cfg.video.rate_control, RateControl::Cbr, "CBR");
                    ui.selectable_value(&mut self.cfg.video.rate_control, RateControl::Vbr, "VBR");
                });
                ui.end_row();

                ui.label("Video Bitrate:");
                ui.add(
                    egui::Slider::new(&mut self.cfg.video.bitrate_mbps, 1..=100).suffix(" Mbps"),
                );
                ui.end_row();

                ui.label("Keyframe Interval (GOP):");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.cfg.video.gop_seconds, 1, "1 s (Exact cuts)");
                    ui.selectable_value(&mut self.cfg.video.gop_seconds, 2, "2 s");
                });
                ui.end_row();

                ui.label("Hard RAM Cap (0 = Auto):");
                ui.add(
                    egui::DragValue::new(&mut self.cfg.buffer.max_ram_mb)
                        .range(0..=16384)
                        .suffix(" MiB"),
                );
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.checkbox(
            &mut self.cfg.video.downscale_only,
            "Downscale only (never upscale windows smaller than preset)",
        );
        ui.checkbox(
            &mut self.cfg.video.allow_software_fallback,
            "Allow CPU software encoder fallback if GPU hardware MFT is unavailable",
        );

        ui.add_space(8.0);
        let nominal_mb = self.cfg.estimated_buffer_bytes() as f64 / (1024.0 * 1024.0);
        let ceiling_mb = self.cfg.effective_max_buffer_bytes() as f64 / (1024.0 * 1024.0);
        ui.group(|ui| {
            ui.label(
                egui::RichText::new(format!(
                    "Estimated Replay Buffer RAM: ~{nominal_mb:.1} MiB   (Hard Ceiling: {ceiling_mb:.0} MiB)"
                ))
                .strong(),
            );
            ui.small("0 B/s disk activity while buffering — RAM stores pre-compressed GPU packets.");
        });
    }

    fn render_audio_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Audio Capture & Tracks");
        ui.add_space(6.0);

        ui.group(|ui| {
            ui.checkbox(
                &mut self.cfg.audio.system_enabled,
                "Capture System / Desktop Audio (WASAPI Loopback)",
            );
            ui.add_enabled_ui(self.cfg.audio.system_enabled, |ui| {
                let sel_name = if self.cfg.audio.system_device_id.is_empty() {
                    "Default Windows Output Device".to_string()
                } else {
                    self.render_devices
                        .iter()
                        .find(|d| d.id == self.cfg.audio.system_device_id)
                        .map(|d| d.name.clone())
                        .unwrap_or_else(|| self.cfg.audio.system_device_id.clone())
                };
                egui::ComboBox::from_label("System Device")
                    .width(380.0)
                    .selected_text(sel_name)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.cfg.audio.system_device_id,
                            String::new(),
                            "Default Windows Output Device",
                        );
                        for d in &self.render_devices {
                            ui.selectable_value(
                                &mut self.cfg.audio.system_device_id,
                                d.id.clone(),
                                &d.name,
                            );
                        }
                    });

                let mut pct = (self.cfg.audio.system_volume * 100.0).round() as i32;
                if ui
                    .add(egui::Slider::new(&mut pct, 0..=200).text("System Volume").suffix("%"))
                    .changed()
                {
                    self.cfg.audio.system_volume = pct as f32 / 100.0;
                }
            });
        });

        ui.add_space(8.0);

        ui.group(|ui| {
            ui.checkbox(
                &mut self.cfg.audio.mic_enabled,
                "Capture Microphone (endpoint stays completely closed when unchecked)",
            );
            ui.add_enabled_ui(self.cfg.audio.mic_enabled, |ui| {
                let sel_name = if self.cfg.audio.mic_device_id.is_empty() {
                    "Default Windows Microphone".to_string()
                } else {
                    self.capture_devices
                        .iter()
                        .find(|d| d.id == self.cfg.audio.mic_device_id)
                        .map(|d| d.name.clone())
                        .unwrap_or_else(|| self.cfg.audio.mic_device_id.clone())
                };
                egui::ComboBox::from_label("Microphone")
                    .width(380.0)
                    .selected_text(sel_name)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.cfg.audio.mic_device_id,
                            String::new(),
                            "Default Windows Microphone",
                        );
                        for d in &self.capture_devices {
                            ui.selectable_value(
                                &mut self.cfg.audio.mic_device_id,
                                d.id.clone(),
                                &d.name,
                            );
                        }
                    });

                let mut pct = (self.cfg.audio.mic_volume * 100.0).round() as i32;
                if ui
                    .add(
                        egui::Slider::new(&mut pct, 0..=200)
                            .text("Microphone Volume")
                            .suffix("%"),
                    )
                    .changed()
                {
                    self.cfg.audio.mic_volume = pct as f32 / 100.0;
                }
            });
        });

        ui.add_space(8.0);
        ui.label("MP4 Audio Track Layout:");
        ui.radio_value(
            &mut self.cfg.audio.track_mode,
            AudioTrackMode::Merged,
            "1 Merged Stereo Track (Best for Discord, Telegram, Web players)",
        );
        ui.radio_value(
            &mut self.cfg.audio.track_mode,
            AudioTrackMode::Separate,
            "2 Separate Stereo Tracks — Track 1: System, Track 2: Mic (Best for Premiere/DaVinci)",
        );

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("AAC Bitrate (per track):");
            for kbps in [96u32, 128, 160, 192] {
                ui.selectable_value(
                    &mut self.cfg.audio.bitrate_kbps,
                    kbps,
                    format!("{kbps} kbps"),
                );
            }
        });
    }

    fn render_hotkeys_output_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Global Hotkeys");
        ui.add_space(4.0);

        egui::Grid::new("hk_grid")
            .num_columns(3)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                self.hotkey_row(ui, "Save Replay:", RecordingHotkey::Save);
                self.hotkey_row(ui, "Pause / Resume:", RecordingHotkey::Pause);
                self.hotkey_row(ui, "Toggle Mic Mute:", RecordingHotkey::MicMute);
            });

        ui.add_space(14.0);
        ui.heading("Output & Notifications");
        ui.add_space(4.0);

        let resolved_dir = self.cfg.resolved_output_dir();
        ui.label("Output Folder:");
        ui.horizontal(|ui| {
            let mut dir_display = if self.cfg.output.directory.is_empty() {
                resolved_dir.to_string_lossy().to_string()
            } else {
                self.cfg.output.directory.clone()
            };
            if ui
                .add(egui::TextEdit::singleline(&mut dir_display).desired_width(360.0))
                .changed()
            {
                self.cfg.output.directory = dir_display;
            }
            if ui.button("Browse...").clicked()
                && let Some(chosen) = pick_folder_dialog()
            {
                self.cfg.output.directory = chosen.to_string_lossy().to_string();
            }
            if ui.button("Open").clicked() {
                let _ = std::fs::create_dir_all(&resolved_dir);
                open_path_in_shell(&resolved_dir);
            }
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("Filename Pattern:");
            ui.add(
                egui::TextEdit::singleline(&mut self.cfg.output.filename_pattern)
                    .desired_width(280.0),
            );
        });
        let preview_stem = self
            .cfg
            .format_clip_stem(DateTimeParts::now_local(), "Display1");
        ui.small(format!(
            "Preview: {preview_stem}.mp4   (Tokens: %Y %m %d %H %M %S and {{source}})"
        ));

        ui.add_space(8.0);
        egui::ComboBox::from_label("On Clip Saved")
            .selected_text(match self.cfg.output.notification {
                NotificationKind::Sound => "Play subtle sound",
                NotificationKind::Toast => "Windows tray notification",
                NotificationKind::Both => "Both sound & notification",
                NotificationKind::None => "Silent (none)",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut self.cfg.output.notification,
                    NotificationKind::Sound,
                    "Play subtle sound",
                );
                ui.selectable_value(
                    &mut self.cfg.output.notification,
                    NotificationKind::Toast,
                    "Windows tray notification",
                );
                ui.selectable_value(
                    &mut self.cfg.output.notification,
                    NotificationKind::Both,
                    "Both sound & notification",
                );
                ui.selectable_value(
                    &mut self.cfg.output.notification,
                    NotificationKind::None,
                    "Silent (none)",
                );
            });
    }

    fn hotkey_row(&mut self, ui: &mut egui::Ui, label: &str, which: RecordingHotkey) {
        ui.label(label);
        let is_rec = self.recording_hotkey == Some(which);
        let current = match which {
            RecordingHotkey::Save => &self.cfg.hotkeys.save,
            RecordingHotkey::Pause => &self.cfg.hotkeys.pause_toggle,
            RecordingHotkey::MicMute => &self.cfg.hotkeys.mic_mute_toggle,
        };
        let btn_text = if is_rec {
            "Press key combo (Esc to cancel)...".to_string()
        } else if current.trim().is_empty() {
            "None (Click to bind)".to_string()
        } else {
            current.clone()
        };

        if ui
            .add_sized([230.0, 24.0], egui::Button::new(btn_text))
            .clicked()
        {
            self.recording_hotkey = if is_rec { None } else { Some(which) };
        }
        if ui.button("Clear").clicked() {
            match which {
                RecordingHotkey::Save => self.cfg.hotkeys.save.clear(),
                RecordingHotkey::Pause => self.cfg.hotkeys.pause_toggle.clear(),
                RecordingHotkey::MicMute => self.cfg.hotkeys.mic_mute_toggle.clear(),
            }
            if is_rec {
                self.recording_hotkey = None;
            }
        }
        ui.end_row();
    }

    fn render_system_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("System & Diagnostics");
        ui.add_space(6.0);

        ui.checkbox(
            &mut self.cfg.system.autostart,
            "Start rcap automatically in system tray when signing in to Windows",
        );

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            egui::ComboBox::from_label("Log Verbosity")
                .selected_text(format!("{:?}", self.cfg.system.log_level))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.cfg.system.log_level, LogLevel::Off, "Off");
                    ui.selectable_value(&mut self.cfg.system.log_level, LogLevel::Error, "Error");
                    ui.selectable_value(&mut self.cfg.system.log_level, LogLevel::Warn, "Warn");
                    ui.selectable_value(&mut self.cfg.system.log_level, LogLevel::Info, "Info");
                    ui.selectable_value(&mut self.cfg.system.log_level, LogLevel::Debug, "Debug");
                });

            if ui.button("Open Log File").clicked() {
                let p = log_file_path();
                if let Some(dir) = p.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if !p.exists() {
                    let _ = std::fs::write(&p, b"");
                }
                open_path_in_shell(&p);
            }
        });

        ui.add_space(14.0);
        ui.small(format!(
            "Config file: {}",
            default_config_path().display()
        ));
        ui.small(
            "Note: Closing this Settings window exits the UI subprocess completely — freeing 100% of GUI & OpenGL RAM.",
        );
    }
}

impl Drop for SettingsApp {
    fn drop(&mut self) {
        self.stop_poller.store(true, Ordering::SeqCst);
    }
}

impl eframe::App for SettingsApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        self.capture_hotkey_input(ui);

        egui::Panel::top("rcap_header").show(ui, |ui| {
            ui.add_space(4.0);
            self.render_header(ui);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.active_tab, Tab::Source, "Source");
                ui.selectable_value(&mut self.active_tab, Tab::VideoBuffer, "Video & Buffer");
                ui.selectable_value(&mut self.active_tab, Tab::Audio, "Audio");
                ui.selectable_value(&mut self.active_tab, Tab::HotkeysOutput, "Hotkeys & Output");
                ui.selectable_value(&mut self.active_tab, Tab::System, "System");
            });
            ui.add_space(2.0);
        });

        egui::Panel::bottom("rcap_footer").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("Apply & Save").clicked() {
                    self.apply_and_save();
                }
                if ui.button("Reset to Defaults").clicked() {
                    let autostart = self.cfg.system.autostart;
                    self.cfg = Config::default();
                    self.cfg.system.autostart = autostart;
                    self.banner = Some(("Loaded defaults — click Apply & Save to commit.".to_string(), false));
                }
                if let Some((msg, is_err)) = &self.banner {
                    let color = if *is_err {
                        egui::Color32::from_rgb(230, 80, 75)
                    } else {
                        egui::Color32::from_rgb(80, 195, 115)
                    };
                    ui.colored_label(color, msg);
                }
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match self.active_tab {
                Tab::Source => self.render_source_tab(ui),
                Tab::VideoBuffer => self.render_video_buffer_tab(ui),
                Tab::Audio => self.render_audio_tab(ui),
                Tab::HotkeysOutput => self.render_hotkeys_output_tab(ui),
                Tab::System => self.render_system_tab(ui),
            });
        });
    }
}

fn pick_folder_dialog() -> Option<PathBuf> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path_str = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const c_void));
        path_str.map(PathBuf::from)
    }
}

fn egui_key_to_vk(key: egui::Key) -> Option<u32> {
    use egui::Key;
    let vk = match key {
        Key::F1 => VK_F1.0 as u32,
        Key::F2 => VK_F1.0 as u32 + 1,
        Key::F3 => VK_F1.0 as u32 + 2,
        Key::F4 => VK_F1.0 as u32 + 3,
        Key::F5 => VK_F1.0 as u32 + 4,
        Key::F6 => VK_F1.0 as u32 + 5,
        Key::F7 => VK_F1.0 as u32 + 6,
        Key::F8 => VK_F1.0 as u32 + 7,
        Key::F9 => VK_F1.0 as u32 + 8,
        Key::F10 => VK_F1.0 as u32 + 9,
        Key::F11 => VK_F1.0 as u32 + 10,
        Key::F12 => VK_F1.0 as u32 + 11,
        Key::F13 => VK_F1.0 as u32 + 12,
        Key::F14 => VK_F1.0 as u32 + 13,
        Key::F15 => VK_F1.0 as u32 + 14,
        Key::F16 => VK_F1.0 as u32 + 15,
        Key::F17 => VK_F1.0 as u32 + 16,
        Key::F18 => VK_F1.0 as u32 + 17,
        Key::F19 => VK_F1.0 as u32 + 18,
        Key::F20 => VK_F1.0 as u32 + 19,
        Key::A => b'A' as u32,
        Key::B => b'B' as u32,
        Key::C => b'C' as u32,
        Key::D => b'D' as u32,
        Key::E => b'E' as u32,
        Key::F => b'F' as u32,
        Key::G => b'G' as u32,
        Key::H => b'H' as u32,
        Key::I => b'I' as u32,
        Key::J => b'J' as u32,
        Key::K => b'K' as u32,
        Key::L => b'L' as u32,
        Key::M => b'M' as u32,
        Key::N => b'N' as u32,
        Key::O => b'O' as u32,
        Key::P => b'P' as u32,
        Key::Q => b'Q' as u32,
        Key::R => b'R' as u32,
        Key::S => b'S' as u32,
        Key::T => b'T' as u32,
        Key::U => b'U' as u32,
        Key::V => b'V' as u32,
        Key::W => b'W' as u32,
        Key::X => b'X' as u32,
        Key::Y => b'Y' as u32,
        Key::Z => b'Z' as u32,
        Key::Num0 => b'0' as u32,
        Key::Num1 => b'1' as u32,
        Key::Num2 => b'2' as u32,
        Key::Num3 => b'3' as u32,
        Key::Num4 => b'4' as u32,
        Key::Num5 => b'5' as u32,
        Key::Num6 => b'6' as u32,
        Key::Num7 => b'7' as u32,
        Key::Num8 => b'8' as u32,
        Key::Num9 => b'9' as u32,
        Key::Insert => VK_INSERT.0 as u32,
        Key::Delete => VK_DELETE.0 as u32,
        Key::Home => VK_HOME.0 as u32,
        Key::End => VK_END.0 as u32,
        Key::PageUp => VK_PRIOR.0 as u32,
        Key::PageDown => VK_NEXT.0 as u32,
        Key::Space => VK_SPACE.0 as u32,
        Key::Tab => VK_TAB.0 as u32,
        Key::Enter => VK_RETURN.0 as u32,
        Key::Backspace => VK_BACK.0 as u32,
        Key::ArrowUp => VK_UP.0 as u32,
        Key::ArrowDown => VK_DOWN.0 as u32,
        Key::ArrowLeft => VK_LEFT.0 as u32,
        Key::ArrowRight => VK_RIGHT.0 as u32,
        Key::Minus => VK_OEM_MINUS.0 as u32,
        Key::Plus | Key::Equals => VK_OEM_PLUS.0 as u32,
        Key::OpenBracket => VK_OEM_4.0 as u32,
        Key::CloseBracket => VK_OEM_6.0 as u32,
        Key::Backslash => VK_OEM_5.0 as u32,
        Key::Semicolon => VK_OEM_1.0 as u32,
        Key::Quote => VK_OEM_7.0 as u32,
        Key::Comma => VK_OEM_COMMA.0 as u32,
        Key::Period => VK_OEM_PERIOD.0 as u32,
        Key::Slash => VK_OEM_2.0 as u32,
        Key::Backtick => VK_OEM_3.0 as u32,
        _ => {
            let _ = (VK_NUMPAD0, VK_PAUSE, VK_ADD, VK_SUBTRACT, VK_MULTIPLY, VK_DIVIDE);
            return None;
        }
    };
    Some(vk)
}
