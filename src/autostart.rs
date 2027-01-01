use std::path::Path;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegGetValueW, RegSetValueExW,
};
use windows::core::PCWSTR;

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "rcap";

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn format_autostart_command(exe_path: &Path) -> String {
    format!("\"{}\"", exe_path.display())
}

pub fn is_autostart_enabled() -> bool {
    let subkey = to_wide_null(RUN_SUBKEY);
    let val = to_wide_null(VALUE_NAME);
    let mut byte_len = 0u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut byte_len),
        )
    };
    status == ERROR_SUCCESS && byte_len > 2
}

pub fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    let subkey = to_wide_null(RUN_SUBKEY);
    let val = to_wide_null(VALUE_NAME);

    if !enabled {
        let status = unsafe {
            RegDeleteKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                PCWSTR(val.as_ptr()),
            )
        };
        if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        return Err(format!("RegDeleteKeyValueW failed with Win32 error {}", status.0));
    }

    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let cmd_wide = to_wide_null(&format_autostart_command(&exe));
    let cmd_bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(cmd_wide.as_ptr() as *const u8, cmd_wide.len() * 2) };

    let mut hkey = HKEY::default();
    let open_status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if open_status != ERROR_SUCCESS {
        return Err(format!("RegCreateKeyExW failed with Win32 error {}", open_status.0));
    }

    let set_status = unsafe {
        RegSetValueExW(
            hkey,
            PCWSTR(val.as_ptr()),
            None,
            REG_SZ,
            Some(cmd_bytes),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if set_status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("RegSetValueExW failed with Win32 error {}", set_status.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_executable_path_for_windows_run_registry() {
        let p = Path::new(r"C:\Program Files\rcap\rcap.exe");
        assert_eq!(format_autostart_command(p), "\"C:\\Program Files\\rcap\\rcap.exe\"");
    }
}
