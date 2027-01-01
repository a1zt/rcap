use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey, VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_F1, VK_HOME, VK_INSERT, VK_LEFT,
    VK_MULTIPLY, VK_NEXT, VK_NUMPAD0, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6,
    VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_SCROLL, VK_SNAPSHOT, VK_SPACE, VK_SUBTRACT, VK_TAB, VK_UP, VK_ADD,
    VK_DIVIDE,
};

use crate::config::HotkeysConfig;

pub const HOTKEY_ID_SAVE: i32 = 1;
pub const HOTKEY_ID_PAUSE: i32 = 2;
pub const HOTKEY_ID_MIC_MUTE: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: u32,
    pub vk: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    Save,
    PauseToggle,
    MicMuteToggle,
}

pub fn parse_hotkey(input: &str) -> Result<Option<HotkeySpec>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let mut modifiers = 0u32;
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let token = raw_part.trim();
        if token.is_empty() {
            return Err(format!("invalid empty token in hotkey '{input}'"));
        }
        let upper = token.to_ascii_uppercase();
        match upper.as_str() {
            "CTRL" | "CONTROL" => modifiers |= MOD_CONTROL.0,
            "ALT" => modifiers |= MOD_ALT.0,
            "SHIFT" => modifiers |= MOD_SHIFT.0,
            "WIN" | "SUPER" | "META" | "WINDOWS" => modifiers |= MOD_WIN.0,
            _ => {
                if vk.is_some() {
                    return Err(format!(
                        "hotkey '{input}' specifies multiple primary keys ('{token}')"
                    ));
                }
                vk = Some(parse_vk_name(&upper).ok_or_else(|| {
                    format!("unrecognized key '{token}' in hotkey '{input}'")
                })?);
            }
        }
    }

    let primary_vk = vk.ok_or_else(|| format!("hotkey '{input}' has modifiers without a key"))?;
    Ok(Some(HotkeySpec {
        modifiers,
        vk: primary_vk,
    }))
}

pub fn format_hotkey(spec: HotkeySpec) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(5);
    if (spec.modifiers & MOD_CONTROL.0) != 0 {
        parts.push("Ctrl".to_string());
    }
    if (spec.modifiers & MOD_ALT.0) != 0 {
        parts.push("Alt".to_string());
    }
    if (spec.modifiers & MOD_SHIFT.0) != 0 {
        parts.push("Shift".to_string());
    }
    if (spec.modifiers & MOD_WIN.0) != 0 {
        parts.push("Win".to_string());
    }
    parts.push(format_vk_name(spec.vk));
    parts.join("+")
}

fn parse_vk_name(upper: &str) -> Option<u32> {
    if let Some(rest) = upper.strip_prefix('F')
        && let Ok(n) = rest.parse::<u32>()
        && (1..=24).contains(&n)
    {
        return Some(VK_F1.0 as u32 + (n - 1));
    }

    if upper.len() == 1 {
        let b = upper.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(b as u32);
        }
    }

    if let Some(rest) = upper.strip_prefix("NUMPAD")
        && let Ok(n) = rest.parse::<u32>()
        && n <= 9
    {
        return Some(VK_NUMPAD0.0 as u32 + n);
    }

    let code = match upper {
        "INSERT" | "INS" => VK_INSERT.0 as u32,
        "DELETE" | "DEL" => VK_DELETE.0 as u32,
        "HOME" => VK_HOME.0 as u32,
        "END" => VK_END.0 as u32,
        "PAGEUP" | "PGUP" => VK_PRIOR.0 as u32,
        "PAGEDOWN" | "PGDN" => VK_NEXT.0 as u32,
        "SPACE" => VK_SPACE.0 as u32,
        "TAB" => VK_TAB.0 as u32,
        "ENTER" | "RETURN" => VK_RETURN.0 as u32,
        "BACKSPACE" | "BACK" => VK_BACK.0 as u32,
        "PAUSE" | "BREAK" => VK_PAUSE.0 as u32,
        "SCROLLLOCK" | "SCROLL" => VK_SCROLL.0 as u32,
        "PRINTSCREEN" | "PRTSC" | "SNAPSHOT" => VK_SNAPSHOT.0 as u32,
        "UP" => VK_UP.0 as u32,
        "DOWN" => VK_DOWN.0 as u32,
        "LEFT" => VK_LEFT.0 as u32,
        "RIGHT" => VK_RIGHT.0 as u32,
        "NUMPADADD" | "NUMPLUS" => VK_ADD.0 as u32,
        "NUMPADSUB" | "NUMMINUS" => VK_SUBTRACT.0 as u32,
        "NUMPADMUL" | "NUMSTAR" => VK_MULTIPLY.0 as u32,
        "NUMPADDIV" | "NUMSLASH" => VK_DIVIDE.0 as u32,
        "-" | "MINUS" => VK_OEM_MINUS.0 as u32,
        "=" | "EQUALS" | "PLUS" => VK_OEM_PLUS.0 as u32,
        "[" | "LBRACKET" => VK_OEM_4.0 as u32,
        "]" | "RBRACKET" => VK_OEM_6.0 as u32,
        "\\" | "BACKSLASH" => VK_OEM_5.0 as u32,
        ";" | "SEMICOLON" => VK_OEM_1.0 as u32,
        "'" | "QUOTE" => VK_OEM_7.0 as u32,
        "," | "COMMA" => VK_OEM_COMMA.0 as u32,
        "." | "PERIOD" => VK_OEM_PERIOD.0 as u32,
        "/" | "SLASH" => VK_OEM_2.0 as u32,
        "`" | "TILDE" | "BACKTICK" => VK_OEM_3.0 as u32,
        _ => return None,
    };
    Some(code)
}

pub fn format_vk_name(vk: u32) -> String {
    let f1 = VK_F1.0 as u32;
    if (f1..f1 + 24).contains(&vk) {
        return format!("F{}", vk - f1 + 1);
    }
    if (b'A' as u32..=b'Z' as u32).contains(&vk) || (b'0' as u32..=b'9' as u32).contains(&vk) {
        return (vk as u8 as char).to_string();
    }
    let np0 = VK_NUMPAD0.0 as u32;
    if (np0..=np0 + 9).contains(&vk) {
        return format!("Numpad{}", vk - np0);
    }
    match vk as u16 {
        x if x == VK_INSERT.0 => "Insert".to_string(),
        x if x == VK_DELETE.0 => "Delete".to_string(),
        x if x == VK_HOME.0 => "Home".to_string(),
        x if x == VK_END.0 => "End".to_string(),
        x if x == VK_PRIOR.0 => "PageUp".to_string(),
        x if x == VK_NEXT.0 => "PageDown".to_string(),
        x if x == VK_SPACE.0 => "Space".to_string(),
        x if x == VK_TAB.0 => "Tab".to_string(),
        x if x == VK_RETURN.0 => "Enter".to_string(),
        x if x == VK_BACK.0 => "Backspace".to_string(),
        x if x == VK_PAUSE.0 => "Pause".to_string(),
        x if x == VK_SCROLL.0 => "ScrollLock".to_string(),
        x if x == VK_SNAPSHOT.0 => "PrintScreen".to_string(),
        x if x == VK_UP.0 => "Up".to_string(),
        x if x == VK_DOWN.0 => "Down".to_string(),
        x if x == VK_LEFT.0 => "Left".to_string(),
        x if x == VK_RIGHT.0 => "Right".to_string(),
        x if x == VK_ADD.0 => "NumpadAdd".to_string(),
        x if x == VK_SUBTRACT.0 => "NumpadSub".to_string(),
        x if x == VK_MULTIPLY.0 => "NumpadMul".to_string(),
        x if x == VK_DIVIDE.0 => "NumpadDiv".to_string(),
        x if x == VK_OEM_MINUS.0 => "-".to_string(),
        x if x == VK_OEM_PLUS.0 => "=".to_string(),
        x if x == VK_OEM_4.0 => "[".to_string(),
        x if x == VK_OEM_6.0 => "]".to_string(),
        x if x == VK_OEM_5.0 => "\\".to_string(),
        x if x == VK_OEM_1.0 => ";".to_string(),
        x if x == VK_OEM_7.0 => "'".to_string(),
        x if x == VK_OEM_COMMA.0 => ",".to_string(),
        x if x == VK_OEM_PERIOD.0 => ".".to_string(),
        x if x == VK_OEM_2.0 => "/".to_string(),
        x if x == VK_OEM_3.0 => "`".to_string(),
        _ => format!("VK_{vk:02X}"),
    }
}

pub struct HotkeyManager {
    hwnd: HWND,
    registered_ids: Vec<i32>,
}

impl HotkeyManager {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            registered_ids: Vec::with_capacity(3),
        }
    }

    pub fn unregister_all(&mut self) {
        for id in self.registered_ids.drain(..) {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
            }
        }
    }

    pub fn apply_config(&mut self, cfg: &HotkeysConfig) -> Vec<String> {
        self.unregister_all();
        let mut warnings = Vec::new();

        let bindings = [
            (HOTKEY_ID_SAVE, "save", cfg.save.as_str()),
            (HOTKEY_ID_PAUSE, "pause_toggle", cfg.pause_toggle.as_str()),
            (HOTKEY_ID_MIC_MUTE, "mic_mute_toggle", cfg.mic_mute_toggle.as_str()),
        ];

        for (id, label, text) in bindings {
            match parse_hotkey(text) {
                Ok(None) => {}
                Ok(Some(spec)) => {
                    let mods = HOT_KEY_MODIFIERS(spec.modifiers | MOD_NOREPEAT.0);
                    let res = unsafe { RegisterHotKey(Some(self.hwnd), id, mods, spec.vk) };
                    match res {
                        Ok(()) => self.registered_ids.push(id),
                        Err(e) => warnings.push(format!(
                            "failed registering hotkey '{text}' for {label} (already in use?): {e}"
                        )),
                    }
                }
                Err(err) => warnings.push(format!("invalid {label} hotkey: {err}")),
            }
        }

        warnings
    }

    pub fn action_from_id(id: i32) -> Option<HotkeyAction> {
        match id {
            HOTKEY_ID_SAVE => Some(HotkeyAction::Save),
            HOTKEY_ID_PAUSE => Some(HotkeyAction::PauseToggle),
            HOTKEY_ID_MIC_MUTE => Some(HotkeyAction::MicMuteToggle),
            _ => None,
        }
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.unregister_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_common_hotkey_combinations() {
        assert_eq!(parse_hotkey("  ").unwrap(), None);

        let spec = parse_hotkey("alt + f10").unwrap().expect("some");
        assert_eq!(format_hotkey(spec), "Alt+F10");

        let spec2 = parse_hotkey("Shift+Ctrl+S").unwrap().expect("some");
        assert_eq!(format_hotkey(spec2), "Ctrl+Shift+S");

        let spec3 = parse_hotkey("Win+Alt+F12").unwrap().expect("some");
        assert_eq!(format_hotkey(spec3), "Alt+Win+F12");

        let bare_fn = parse_hotkey("F9").unwrap().expect("some");
        assert_eq!(format_hotkey(bare_fn), "F9");
    }

    #[test]
    fn rejects_invalid_or_modifier_only_hotkeys() {
        assert!(parse_hotkey("Ctrl+Alt").is_err());
        assert!(parse_hotkey("Alt+NonExistentKey").is_err());
        assert!(parse_hotkey("Alt+F9+F10").is_err());
    }
}
