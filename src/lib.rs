pub mod autostart;
pub mod buffer;
pub mod capture;
pub mod clock;
pub mod config;
pub mod encode;
pub mod hotkey;
pub mod icon_assets;
pub mod ipc;
pub mod log;
pub mod mux;
pub mod pipeline;
pub mod settings_ui;
pub mod tray;

use std::path::Path;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliMode {
    Daemon,
    Settings,
    SaveClip,
    Status { out_file: Option<String> },
    Quit,
}

pub fn parse_cli_args(args: &[String]) -> CliMode {
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--settings" | "-s" => return CliMode::Settings,
            "--save" => return CliMode::SaveClip,
            "--quit" | "--shutdown" | "--exit" => return CliMode::Quit,
            "--status" => {
                let out_file = args
                    .get(i + 1)
                    .filter(|s| !s.starts_with('-'))
                    .cloned();
                return CliMode::Status { out_file };
            }
            _ => {}
        }
        i += 1;
    }
    CliMode::Daemon
}

pub fn open_path_in_shell(path: &Path) {
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_daemon_and_cli_control_flags() {
        assert_eq!(parse_cli_args(&[]), CliMode::Daemon);
        assert_eq!(
            parse_cli_args(&["--settings".to_string()]),
            CliMode::Settings
        );
        assert_eq!(parse_cli_args(&["--save".to_string()]), CliMode::SaveClip);
        assert_eq!(parse_cli_args(&["--quit".to_string()]), CliMode::Quit);
        assert_eq!(
            parse_cli_args(&["--status".to_string(), "out.toml".to_string()]),
            CliMode::Status {
                out_file: Some("out.toml".to_string())
            }
        );
    }
}
