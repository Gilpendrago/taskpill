use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

use crate::win32;

pub const HOTKEY_ID_OVERLAY: i32 = 101;
pub const HOTKEY_ID_HUD: i32 = 102;
pub const DEFAULT_OVERLAY_HOTKEY: &str = "Alt+N";
pub const DEFAULT_HUD_HOTKEY: &str = "Alt+O";

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_NOREPEAT: u32 = 0x4000;

unsafe extern "system" {
    fn RegisterHotKey(hwnd: HWND, id: i32, fs_modifiers: u32, vk: u32) -> i32;
    fn UnregisterHotKey(hwnd: HWND, id: i32) -> i32;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeySpec {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub vk: u32,
    pub key_name: String,
}

impl HotkeySpec {
    pub fn win32_modifiers(&self) -> u32 {
        let mut m = MOD_NOREPEAT;
        if self.ctrl {
            m |= MOD_CONTROL;
        }
        if self.alt {
            m |= MOD_ALT;
        }
        if self.shift {
            m |= MOD_SHIFT;
        }
        m
    }

    pub fn has_modifier(&self) -> bool {
        self.ctrl || self.alt || self.shift
    }

    pub fn canonical(&self) -> String {
        let mut parts = Vec::with_capacity(4);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(self.key_name.as_str());
        parts.join("+")
    }

    pub fn display(&self) -> String {
        let mut parts = Vec::with_capacity(4);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(self.key_name.as_str());
        parts.join(" + ")
    }

    pub fn same_combo(&self, other: &HotkeySpec) -> bool {
        self.ctrl == other.ctrl
            && self.alt == other.alt
            && self.shift == other.shift
            && self.vk == other.vk
    }
}

pub enum CaptureResult {
    IgnoreModifier,
    Cancel,
    Rejected(&'static str),
    Accepted(HotkeySpec),
}

pub fn is_standalone_allowed_vk(vk: u32) -> bool {
    matches!(
        vk,
        0x70..=0x7B // F1..=F12
            | 0x2D  // Insert
            | 0x24  // Home
            | 0x23  // End
            | 0x21  // PageUp
            | 0x22  // PageDown
            | 0x13  // Pause
    )
}

fn vk_to_canonical_name(vk: u32) -> Option<String> {
    match vk {
        0x41..=0x5A => Some(((vk as u8) as char).to_string()),
        0x30..=0x39 => Some(((vk as u8) as char).to_string()),
        0x70..=0x7B => Some(format!("F{}", vk - 0x6F)),
        0x60..=0x69 => Some(format!("Num{}", vk - 0x60)),
        0xC0 => Some("`".to_string()),
        0xBD => Some("-".to_string()),
        0xBB => Some("=".to_string()),
        0xDB => Some("[".to_string()),
        0xDD => Some("]".to_string()),
        0xDC => Some("\\".to_string()),
        0xBA => Some(";".to_string()),
        0xDE => Some("'".to_string()),
        0xBC => Some(",".to_string()),
        0xBE => Some(".".to_string()),
        0xBF => Some("/".to_string()),
        0x09 => Some("Tab".to_string()),
        0x20 => Some("Space".to_string()),
        0x2D => Some("Insert".to_string()),
        0x2E => Some("Delete".to_string()),
        0x24 => Some("Home".to_string()),
        0x23 => Some("End".to_string()),
        0x21 => Some("PageUp".to_string()),
        0x22 => Some("PageDown".to_string()),
        0x13 => Some("Pause".to_string()),
        _ => None,
    }
}

fn key_name_to_vk(token: &str) -> Option<(u32, String)> {
    let t = token.trim();
    if t.is_empty() {
        return None;
    }
    if t.len() == 1 {
        let ch = t.chars().next()?;
        if ch.is_ascii_alphabetic() {
            let up = ch.to_ascii_uppercase();
            return Some((up as u32, up.to_string()));
        }
        if ch.is_ascii_digit() {
            return Some((ch as u32, ch.to_string()));
        }
        return match ch {
            '`' | '~' => Some((0xC0, "`".to_string())),
            '-' | '_' => Some((0xBD, "-".to_string())),
            '=' | '+' => Some((0xBB, "=".to_string())),
            '[' | '{' => Some((0xDB, "[".to_string())),
            ']' | '}' => Some((0xDD, "]".to_string())),
            '\\' | '|' => Some((0xDC, "\\".to_string())),
            ';' | ':' => Some((0xBA, ";".to_string())),
            '\'' | '"' => Some((0xDE, "'".to_string())),
            ',' | '<' => Some((0xBC, ",".to_string())),
            '.' | '>' => Some((0xBE, ".".to_string())),
            '/' | '?' => Some((0xBF, "/".to_string())),
            _ => None,
        };
    }

    let lower = t.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=12).contains(&n) {
                return Some((0x6F + n, format!("F{n}")));
            }
        }
    }
    if let Some(rest) = lower.strip_prefix("num") {
        let rest = rest.trim_start_matches("pad");
        if let Ok(n) = rest.parse::<u32>() {
            if n <= 9 {
                return Some((0x60 + n, format!("Num{n}")));
            }
        }
    }

    match lower.as_str() {
        "tab" => Some((0x09, "Tab".to_string())),
        "space" => Some((0x20, "Space".to_string())),
        "insert" | "ins" => Some((0x2D, "Insert".to_string())),
        "delete" | "del" => Some((0x2E, "Delete".to_string())),
        "home" => Some((0x24, "Home".to_string())),
        "end" => Some((0x23, "End".to_string())),
        "pageup" | "pgup" => Some((0x21, "PageUp".to_string())),
        "pagedown" | "pgdn" => Some((0x22, "PageDown".to_string())),
        "pause" | "break" => Some((0x13, "Pause".to_string())),
        "plus" => Some((0xBB, "=".to_string())),
        "minus" => Some((0xBD, "-".to_string())),
        _ => None,
    }
}

pub fn is_disabled_string(raw: &str) -> bool {
    let t = raw.trim();
    t.is_empty() || t.eq_ignore_ascii_case("off") || t.eq_ignore_ascii_case("not set")
}

pub fn parse_hotkey(raw: &str) -> Option<HotkeySpec> {
    if is_disabled_string(raw) {
        return None;
    }
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut key: Option<(u32, String)> = None;

    for part in raw.split('+') {
        let tok = part.trim();
        if tok.is_empty() {
            return None;
        }
        match tok.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "alt" | "menu" => alt = true,
            "shift" => shift = true,
            _ => {
                if key.is_some() {
                    return None;
                }
                key = Some(key_name_to_vk(tok)?);
            }
        }
    }

    let (vk, key_name) = key?;
    if !ctrl && !alt && !shift && !is_standalone_allowed_vk(vk) {
        return None;
    }
    Some(HotkeySpec {
        ctrl,
        alt,
        shift,
        vk,
        key_name,
    })
}

pub fn display_hotkey(raw: &str) -> String {
    match parse_hotkey(raw) {
        Some(spec) => spec.display(),
        None => "Not set".to_string(),
    }
}

fn key_is_down(vk: u32) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn is_modifier_codepoint(ch: char) -> bool {
    matches!(
        ch,
        '\u{0010}' // Shift (Slint Key.Shift)
            | '\u{0011}' // Control (Slint Key.Control)
            | '\u{0012}' // Alt (Slint Key.Alt)
            | '\u{F720}' // ShiftR (fallback)
            | '\u{F721}' // ControlR
            | '\u{F722}' // Meta
            | '\u{F723}' // AltGr
            | '\u{F724}'
            | '\u{F725}'
            | '\u{F726}'
            | '\u{0013}' // handled separately below if Pause
    )
}

fn slint_key_to_vk(text: &str) -> Option<(u32, bool)> {
    // Returns (vk, is_cancel_or_modifier) — actually handled by caller directly
    let ch = text.chars().next()?;
    let mut chars = text.chars();
    let _ = chars.next();
    if chars.next().is_some() {
        // Multi-char name fallback if ever emitted
        return key_name_to_vk(text).map(|(vk, _)| (vk, false));
    }

    // Slint Key.* Unicode Private Use Area codepoints (matching i-slint-core keys)
    let vk = match ch {
        '\u{0009}' => 0x09, // Tab
        '\u{0020}' => 0x20, // Space
        '\u{F704}'..='\u{F70F}' => 0x70 + (ch as u32 - 0xF704), // F1..=F12
        '\u{F727}' => 0x2D, // Insert
        '\u{007F}' => 0x2E, // Delete
        '\u{F728}' => 0x2E, // Delete (alt)
        '\u{F729}' => 0x24, // Home
        '\u{F72B}' => 0x23, // End
        '\u{F72C}' => 0x21, // PageUp
        '\u{F72D}' => 0x22, // PageDown
        '\u{F713}' => 0x13, // Pause
        // Ctrl+A..=Z can arrive as ASCII control chars 0x01..=0x1A
        '\u{0001}'..='\u{0008}' | '\u{000A}'..='\u{000C}' | '\u{000E}'..='\u{001A}' => {
            0x40 + (ch as u32)
        }
        c if c.is_ascii_alphabetic() => c.to_ascii_uppercase() as u32,
        c if c.is_ascii_digit() => {
            let num_idx = (c as u32) - ('0' as u32);
            let numpad_vk = 0x60 + num_idx;
            if key_is_down(numpad_vk) {
                numpad_vk
            } else {
                c as u32
            }
        }
        '`' | '~' => 0xC0,
        '-' | '_' => 0xBD,
        '=' | '+' => 0xBB,
        '[' | '{' => 0xDB,
        ']' | '}' => 0xDD,
        '\\' | '|' => 0xDC,
        ';' | ':' => 0xBA,
        '\'' | '"' => 0xDE,
        ',' | '<' => 0xBC,
        '.' | '>' => 0xBE,
        '/' | '?' => 0xBF,
        _ => return None,
    };
    Some((vk, false))
}

/// Validates a captured Slint `FocusScope.key-pressed` event against hotkey rules:
/// - `Esc` cancels recording.
/// - Standalone `Ctrl`, `Alt`, `Shift`, `Win` are ignored while waiting for the main key.
/// - Plain unmodified letters/digits/punctuation/Tab/Space are rejected with `"Add Ctrl, Alt, or Shift"`.
/// - Standalone `F1..=F12`, `Insert`, `Home`, `End`, `PageUp`, `PageDown`, `Pause` are allowed.
/// - Rejects matching `other_raw` with `"Already used by the other shortcut"`.
pub fn evaluate_captured_key(
    ctrl: bool,
    alt: bool,
    shift: bool,
    text: &str,
    other_raw: &str,
) -> CaptureResult {
    // Esc always cancels recording (without modifiers)
    if text == "\u{001B}" && !ctrl && !alt && !shift {
        return CaptureResult::Cancel;
    }

    // Check real-time modifier state in case winit lags a modifier bit on Ctrl+Alt combos
    let eff_ctrl = ctrl || key_is_down(0x11) || key_is_down(0xA2) || key_is_down(0xA3);
    let eff_alt = alt || key_is_down(0x12) || key_is_down(0xA4) || key_is_down(0xA5);
    let eff_shift = shift || key_is_down(0x10) || key_is_down(0xA0) || key_is_down(0xA1);

    // Ignore standalone modifier key presses (and Win/Meta keys)
    if text.is_empty() {
        // Fallback probe for Pause or Numpad 0-9 if Slint sent empty text
        if key_is_down(0x13) {
            return finalize_vk(eff_ctrl, eff_alt, eff_shift, 0x13, other_raw);
        }
        for n in 0..=9u32 {
            if key_is_down(0x60 + n) {
                return finalize_vk(eff_ctrl, eff_alt, eff_shift, 0x60 + n, other_raw);
            }
        }
        return CaptureResult::IgnoreModifier;
    }

    if let Some(ch) = text.chars().next() {
        if text.chars().count() == 1 {
            // Explicit check: Pause vs Ctrl+S (0x13!)
            if ch == '\u{0013}' {
                if key_is_down(0x13) {
                    return finalize_vk(eff_ctrl, eff_alt, eff_shift, 0x13, other_raw);
                }
                if eff_ctrl {
                    return finalize_vk(eff_ctrl, eff_alt, eff_shift, 0x53, other_raw); // Ctrl+S
                }
                return CaptureResult::IgnoreModifier;
            }
            // Explicit check: Ctrl+P (0x10) / Ctrl+Q (0x11) / Ctrl+R (0x12) vs Shift/Ctrl/Alt
            if matches!(ch, '\u{0010}' | '\u{0011}' | '\u{0012}') {
                let letter_vk = 0x40 + (ch as u32);
                if eff_ctrl && key_is_down(letter_vk) {
                    return finalize_vk(eff_ctrl, eff_alt, eff_shift, letter_vk, other_raw);
                }
                return CaptureResult::IgnoreModifier;
            }
            // Standalone Win/Meta or modifier PUA codes
            if matches!(
                ch,
                '\u{F720}'..='\u{F726}' | '\u{001B}' | '\u{0008}' | '\u{000D}'
            ) {
                if ch == '\u{001B}' {
                    return CaptureResult::Cancel;
                }
                if is_modifier_codepoint(ch) {
                    return CaptureResult::IgnoreModifier;
                }
                return CaptureResult::Rejected("Unsupported key — try A-Z, 0-9, or F1-F12");
            }
            if matches!(ch, '\u{F730}'..='\u{F73F}') {
                // Other non-mapped Slint function keys (CapsLock, NumLock, ScrollLock, ShiftR, etc.)
                return CaptureResult::IgnoreModifier;
            }
        }
    }

    // Also guard Win/Meta standalone presses that Slint emits via private-use codepoints
    if text == "\u{E000}" || text == "\u{E001}" || text == "\u{E002}" {
        return CaptureResult::IgnoreModifier;
    }

    // Slint Control/Alt/Shift/Meta strings if ever matched verbatim
    let lower = text.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "control" | "ctrl" | "alt" | "shift" | "meta" | "win" | "super"
    ) {
        return CaptureResult::IgnoreModifier;
    }

    // Probe real hardware key for Ctrl+I (0x09 overlaps Tab) and Ctrl+M (0x0D overlaps Enter)
    if text == "\u{0009}" && eff_ctrl && key_is_down(0x49) {
        return finalize_vk(eff_ctrl, eff_alt, eff_shift, 0x49, other_raw); // Ctrl+I
    }
    if text == "\u{000D}" && eff_ctrl && key_is_down(0x4D) {
        return finalize_vk(eff_ctrl, eff_alt, eff_shift, 0x4D, other_raw); // Ctrl+M
    }
    if text == "\u{0008}" && eff_ctrl && key_is_down(0x48) {
        return finalize_vk(eff_ctrl, eff_alt, eff_shift, 0x48, other_raw); // Ctrl+H
    }

    // Probe Numpad keys explicitly first (some layouts emit matching digits)
    for n in 0..=9u32 {
        if key_is_down(0x60 + n) {
            return finalize_vk(eff_ctrl, eff_alt, eff_shift, 0x60 + n, other_raw);
        }
    }

    // Probe Pause explicitly
    if key_is_down(0x13) {
        return finalize_vk(eff_ctrl, eff_alt, eff_shift, 0x13, other_raw);
    }

    // Probe F1..=F12 directly as fallback if Slint codepoint differed
    for vk in 0x70..=0x7Bu32 {
        if key_is_down(vk) {
            return finalize_vk(eff_ctrl, eff_alt, eff_shift, vk, other_raw);
        }
    }

    let Some((vk, _)) = slint_key_to_vk(text) else {
        // Standalone modifier presses sometimes emit unmapped PUA codepoints
        if key_is_down(0x5B)
            || key_is_down(0x5C)
            || key_is_down(0x10)
            || key_is_down(0x11)
            || key_is_down(0x12)
        {
            return CaptureResult::IgnoreModifier;
        }
        return CaptureResult::Rejected("Unsupported key — try A-Z, 0-9, or F1-F12");
    };

    finalize_vk(eff_ctrl, eff_alt, eff_shift, vk, other_raw)
}

fn finalize_vk(ctrl: bool, alt: bool, shift: bool, vk: u32, other_raw: &str) -> CaptureResult {
    let Some(key_name) = vk_to_canonical_name(vk) else {
        return CaptureResult::Rejected("Unsupported key — try A-Z, 0-9, or F1-F12");
    };
    let spec = HotkeySpec {
        ctrl,
        alt,
        shift,
        vk,
        key_name,
    };
    if !spec.has_modifier() && !is_standalone_allowed_vk(spec.vk) {
        return CaptureResult::Rejected("Add Ctrl, Alt, or Shift");
    }
    if let Some(other) = parse_hotkey(other_raw) {
        if spec.same_combo(&other) {
            return CaptureResult::Rejected("Already used by the other shortcut");
        }
    }
    CaptureResult::Accepted(spec)
}

#[derive(Default)]
pub struct HotkeyManager {
    overlay_registered: bool,
    hud_registered: bool,
    suspended: bool,
    pub overlay_error: Option<String>,
    pub hud_error: Option<String>,
}

impl HotkeyManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn unregister_all(&mut self) {
        let hwnd = win32::ensure_hotkey_helper_hwnd();
        if !hwnd.is_null() {
            if self.overlay_registered {
                unsafe {
                    let _ = UnregisterHotKey(hwnd, HOTKEY_ID_OVERLAY);
                }
                self.overlay_registered = false;
            }
            if self.hud_registered {
                unsafe {
                    let _ = UnregisterHotKey(hwnd, HOTKEY_ID_HUD);
                }
                self.hud_registered = false;
            }
        }
    }

    pub fn suspend(&mut self) {
        self.suspended = true;
        self.unregister_all();
    }

    pub fn resume(&mut self, overlay_raw: &str, hud_raw: &str) {
        self.suspended = false;
        self.apply(overlay_raw, hud_raw);
    }

    pub fn apply(&mut self, overlay_raw: &str, hud_raw: &str) {
        self.unregister_all();
        self.overlay_error = None;
        self.hud_error = None;

        if self.suspended {
            return;
        }

        let hwnd = win32::ensure_hotkey_helper_hwnd();
        if hwnd.is_null() {
            if !is_disabled_string(overlay_raw) {
                self.overlay_error = Some("Hotkey window unavailable".to_string());
            }
            if !is_disabled_string(hud_raw) {
                self.hud_error = Some("Hotkey window unavailable".to_string());
            }
            return;
        }

        let overlay_spec = parse_hotkey(overlay_raw);
        let hud_spec = parse_hotkey(hud_raw);

        if let Some(ref spec) = overlay_spec {
            let ok = unsafe { RegisterHotKey(hwnd, HOTKEY_ID_OVERLAY, spec.win32_modifiers(), spec.vk) };
            if ok != 0 {
                self.overlay_registered = true;
            } else {
                self.overlay_error = Some("In use by another app — pick another".to_string());
            }
        } else if !is_disabled_string(overlay_raw) {
            self.overlay_error = Some("Invalid shortcut — add Ctrl, Alt, or Shift".to_string());
        }

        if let Some(ref spec) = hud_spec {
            if overlay_spec.as_ref().is_some_and(|o| o.same_combo(spec)) {
                self.hud_error = Some("Already used by the other shortcut".to_string());
            } else {
                let ok =
                    unsafe { RegisterHotKey(hwnd, HOTKEY_ID_HUD, spec.win32_modifiers(), spec.vk) };
                if ok != 0 {
                    self.hud_registered = true;
                } else {
                    self.hud_error = Some("In use by another app — pick another".to_string());
                }
            }
        } else if !is_disabled_string(hud_raw) {
            self.hud_error = Some("Invalid shortcut — add Ctrl, Alt, or Shift".to_string());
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
    fn parses_defaults_and_modifiers() {
        let ov = parse_hotkey("Alt+N").expect("Alt+N valid");
        assert!(ov.alt && !ov.ctrl && !ov.shift);
        assert_eq!(ov.vk, 0x4E);
        assert_eq!(ov.win32_modifiers(), MOD_ALT | MOD_NOREPEAT);
        assert_eq!(ov.canonical(), "Alt+N");
        assert_eq!(ov.display(), "Alt + N");

        let hud = parse_hotkey("Ctrl+Shift+O").expect("Ctrl+Shift+O valid");
        assert!(hud.ctrl && hud.shift && !hud.alt);
        assert_eq!(hud.vk, 0x4F);
        assert_eq!(hud.win32_modifiers(), MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT);
        assert_eq!(hud.display(), "Ctrl + Shift + O");

        let f10 = parse_hotkey("F10").expect("standalone F10 valid");
        assert!(!f10.has_modifier());
        assert_eq!(f10.vk, 0x79);

        let num = parse_hotkey("Ctrl+Num5").expect("Ctrl+Num5 valid");
        assert_eq!(num.vk, 0x65);
        assert_eq!(num.canonical(), "Ctrl+Num5");
    }

    #[test]
    fn rejects_invalid_and_unmodified_keys() {
        assert!(parse_hotkey("").is_none());
        assert!(parse_hotkey("Off").is_none());
        assert!(parse_hotkey("Alt+").is_none());
        assert!(parse_hotkey("N").is_none());
        assert!(parse_hotkey("5").is_none());
        assert!(parse_hotkey("Space").is_none());
        assert!(parse_hotkey("Tab").is_none());
        assert!(parse_hotkey("`").is_none());
        assert!(parse_hotkey("Delete").is_none());
        assert!(parse_hotkey("Insert").is_some());
        assert!(parse_hotkey("Home").is_some());
        assert!(parse_hotkey("End").is_some());
        assert!(parse_hotkey("PageUp").is_some());
        assert!(parse_hotkey("PageDown").is_some());
        assert!(parse_hotkey("Pause").is_some());
    }
}
