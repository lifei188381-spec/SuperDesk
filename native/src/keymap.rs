//! 网页控制端发来的按键名（按物理键位，与键盘布局无关）→ 本机原生键码
//! Mac：kVK_* 虚拟键码；Windows：VK_* 虚拟键码

#[cfg(target_os = "macos")]
pub fn code(name: &str) -> Option<u32> {
    let c = match name {
        "a" => 0x00, "s" => 0x01, "d" => 0x02, "f" => 0x03, "h" => 0x04, "g" => 0x05, "z" => 0x06,
        "x" => 0x07, "c" => 0x08, "v" => 0x09, "b" => 0x0B, "q" => 0x0C, "w" => 0x0D, "e" => 0x0E,
        "r" => 0x0F, "y" => 0x10, "t" => 0x11, "1" => 0x12, "2" => 0x13, "3" => 0x14, "4" => 0x15,
        "6" => 0x16, "5" => 0x17, "=" => 0x18, "9" => 0x19, "7" => 0x1A, "-" => 0x1B, "8" => 0x1C,
        "0" => 0x1D, "]" => 0x1E, "o" => 0x1F, "u" => 0x20, "[" => 0x21, "i" => 0x22, "p" => 0x23,
        "return" => 0x24, "l" => 0x25, "j" => 0x26, "'" => 0x27, "k" => 0x28, ";" => 0x29,
        "\\" => 0x2A, "," => 0x2B, "/" => 0x2C, "n" => 0x2D, "m" => 0x2E, "." => 0x2F,
        "tab" => 0x30, "space" => 0x31, "`" => 0x32, "backspace" => 0x33, "escape" => 0x35,
        "right_meta" => 0x36, "meta" => 0x37, "shift" => 0x38, "caps_lock" => 0x39, "alt" => 0x3A,
        "control" => 0x3B, "right_shift" => 0x3C, "right_alt" => 0x3D, "right_control" => 0x3E,
        "numpad_decimal" => 0x41, "multiply" => 0x43, "add" => 0x45, "num_lock" => 0x47,
        "divide" => 0x4B, "enter" => 0x4C, "subtract" => 0x4E, "numpad_equal" => 0x51,
        "numpad_0" => 0x52, "numpad_1" => 0x53, "numpad_2" => 0x54, "numpad_3" => 0x55,
        "numpad_4" => 0x56, "numpad_5" => 0x57, "numpad_6" => 0x58, "numpad_7" => 0x59,
        "numpad_8" => 0x5B, "numpad_9" => 0x5C,
        "f1" => 0x7A, "f2" => 0x78, "f3" => 0x63, "f4" => 0x76, "f5" => 0x60, "f6" => 0x61,
        "f7" => 0x62, "f8" => 0x64, "f9" => 0x65, "f10" => 0x6D, "f11" => 0x67, "f12" => 0x6F,
        "f13" => 0x69, "f14" => 0x6B, "f15" => 0x71, "f16" => 0x6A, "f17" => 0x40, "f18" => 0x4F,
        "f19" => 0x50, "f20" => 0x5A,
        "insert" => 0x72, "home" => 0x73, "pageup" => 0x74, "delete" => 0x75, "end" => 0x77,
        "pagedown" => 0x79, "left" => 0x7B, "right" => 0x7C, "down" => 0x7D, "up" => 0x7E,
        "audio_mute" => 0x4A, "audio_vol_down" => 0x49, "audio_vol_up" => 0x48,
        _ => return None,
    };
    Some(c)
}

#[cfg(windows)]
pub fn code(name: &str) -> Option<u32> {
    let b = name.as_bytes();
    if b.len() == 1 {
        let ch = b[0];
        if ch.is_ascii_lowercase() {
            return Some(ch.to_ascii_uppercase() as u32);
        }
        if ch.is_ascii_digit() {
            return Some(ch as u32);
        }
    }
    if let Some(n) = name.strip_prefix('f').and_then(|s| s.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some(0x6F + n);
        }
    }
    if let Some(n) = name.strip_prefix("numpad_").and_then(|s| s.parse::<u32>().ok()) {
        if n <= 9 {
            return Some(0x60 + n);
        }
    }
    let c = match name {
        "space" => 0x20, "escape" => 0x1B, "tab" => 0x09, "return" | "enter" => 0x0D,
        "backspace" => 0x08, "delete" => 0x2E, "insert" => 0x2D, "home" => 0x24, "end" => 0x23,
        "pageup" => 0x21, "pagedown" => 0x22, "left" => 0x25, "up" => 0x26, "right" => 0x27,
        "down" => 0x28, "shift" => 0xA0, "right_shift" => 0xA1, "control" => 0xA2,
        "right_control" => 0xA3, "alt" => 0xA4, "right_alt" => 0xA5, "meta" => 0x5B,
        "right_meta" => 0x5C, "menu" => 0x5D, "caps_lock" => 0x14, "num_lock" => 0x90,
        "scroll_lock" => 0x91, "printscreen" => 0x2C, "multiply" => 0x6A, "add" => 0x6B,
        "subtract" => 0x6D, "numpad_decimal" => 0x6E, "divide" => 0x6F, "`" => 0xC0, "-" => 0xBD,
        "=" => 0xBB, "[" => 0xDB, "]" => 0xDD, "\\" => 0xDC, ";" => 0xBA, "'" => 0xDE, "," => 0xBC,
        "." => 0xBE, "/" => 0xBF, "audio_mute" => 0xAD, "audio_vol_down" => 0xAE,
        "audio_vol_up" => 0xAF, "audio_next" => 0xB0, "audio_prev" => 0xB1, "audio_play" => 0xB3,
        _ => return None,
    };
    Some(c)
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn code(_name: &str) -> Option<u32> {
    None
}
