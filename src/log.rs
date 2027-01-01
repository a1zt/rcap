use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::config::{LogLevel, app_data_dir};

static ACTIVE_LEVEL: AtomicU8 = AtomicU8::new(1); // default: Error
static LOG_FILE: OnceLock<Mutex<Option<File>>> = OnceLock::new();

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

pub fn log_file_path() -> PathBuf {
    app_data_dir().join("rcap.log")
}

pub fn init_logger(level: LogLevel) {
    set_log_level(level);
    let _ = LOG_FILE.get_or_init(|| Mutex::new(open_rotated_log().ok()));
}

pub fn set_log_level(level: LogLevel) {
    ACTIVE_LEVEL.store(level_to_u8(level), Ordering::Relaxed);
}

fn level_to_u8(level: LogLevel) -> u8 {
    match level {
        LogLevel::Off => 0,
        LogLevel::Error => 1,
        LogLevel::Warn => 2,
        LogLevel::Info => 3,
        LogLevel::Debug => 4,
    }
}

fn open_rotated_log() -> std::io::Result<File> {
    let dir = app_data_dir();
    fs::create_dir_all(&dir)?;
    let path = dir.join("rcap.log");
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() > MAX_LOG_BYTES
    {
        let backup = dir.join("rcap.log.old");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(&path, &backup);
    }
    OpenOptions::new().create(true).append(true).open(path)
}

pub fn write_log(level: LogLevel, target: &str, msg: &str) {
    let lvl = level_to_u8(level);
    if lvl == 0 || lvl > ACTIVE_LEVEL.load(Ordering::Relaxed) {
        return;
    }

    let st = unsafe { GetLocalTime() };
    let tag = match level {
        LogLevel::Off => return,
        LogLevel::Error => "ERROR",
        LogLevel::Warn => "WARN",
        LogLevel::Info => "INFO",
        LogLevel::Debug => "DEBUG",
    };

    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} [{tag}] [{target}] {msg}\n",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    );

    let mutex = LOG_FILE.get_or_init(|| Mutex::new(open_rotated_log().ok()));
    if let Ok(mut guard) = mutex.lock() {
        if guard.is_none() {
            *guard = open_rotated_log().ok();
        }
        if let Some(file) = guard.as_mut() {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::log::write_log($crate::config::LogLevel::Error, module_path!(), &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::log::write_log($crate::config::LogLevel::Warn, module_path!(), &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::log::write_log($crate::config::LogLevel::Info, module_path!(), &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        $crate::log::write_log($crate::config::LogLevel::Debug, module_path!(), &format!($($arg)*))
    };
}
