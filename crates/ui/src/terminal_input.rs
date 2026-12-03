//! Keystroke-to-VT escape sequence encoder and clipboard helpers for [`crate::TerminalView`].

use gpui_kit::{Keystroke, Modifiers};

/// Return `true` when the keystroke matches the platform terminal Copy shortcut.
pub fn is_copy_shortcut(keystroke: &Keystroke) -> bool {
    #[cfg(target_os = "macos")]
    {
        keystroke.modifiers.platform
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && keystroke.key.eq_ignore_ascii_case("c")
    }
    #[cfg(not(target_os = "macos"))]
    {
        keystroke.modifiers.control
            && keystroke.modifiers.shift
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform
            && keystroke.key.eq_ignore_ascii_case("c")
    }
}

/// Return `true` when the keystroke matches the platform terminal Paste shortcut.
pub fn is_paste_shortcut(keystroke: &Keystroke) -> bool {
    #[cfg(target_os = "macos")]
    {
        keystroke.modifiers.platform
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && keystroke.key.eq_ignore_ascii_case("v")
    }
    #[cfg(not(target_os = "macos"))]
    {
        keystroke.modifiers.control
            && keystroke.modifiers.shift
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform
            && keystroke.key.eq_ignore_ascii_case("v")
    }
}

/// Encode a pasted clipboard string for PTY transmission (with optional bracketed-paste framing).
pub fn encode_paste(text: &str, bracketed_paste: bool) -> Vec<u8> {
    if bracketed_paste {
        let mut out = Vec::with_capacity(text.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(text.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// Encode a GPUI [`Keystroke`] into VT/xterm bytes to forward to the remote/local PTY.
pub fn encode_keystroke(keystroke: &Keystroke, app_cursor_mode: bool) -> Option<Vec<u8>> {
    let mods = keystroke.modifiers;
    // Do not swallow OS-level shortcuts (`Cmd+...` on macOS, `Win/Super+...` elsewhere) as raw input.
    if mods.platform {
        return None;
    }

    let key_lower = keystroke.key.to_ascii_lowercase();
    if let Some(seq) = encode_named_key(&key_lower, mods, app_cursor_mode) {
        return Some(seq);
    }

    if mods.control {
        return encode_control_chord(&key_lower, mods.alt);
    }

    if mods.alt {
        let ch = keystroke
            .key_char
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if keystroke.key.chars().count() == 1 {
                    Some(keystroke.key.as_str())
                } else {
                    None
                }
            })?;
        let mut out = Vec::with_capacity(1 + ch.len());
        out.push(0x1b);
        out.extend_from_slice(ch.as_bytes());
        return Some(out);
    }

    if let Some(ch) = keystroke.key_char.as_deref().filter(|s| !s.is_empty()) {
        return Some(ch.as_bytes().to_vec());
    }

    if key_lower == "space" {
        return Some(b" ".to_vec());
    }

    None
}

fn xterm_modifier(mods: Modifiers) -> Option<u8> {
    let mut code = 1u8;
    if mods.shift {
        code += 1;
    }
    if mods.alt {
        code += 2;
    }
    if mods.control {
        code += 4;
    }
    (code > 1).then_some(code)
}

fn encode_named_key(key: &str, mods: Modifiers, app_cursor_mode: bool) -> Option<Vec<u8>> {
    match key {
        "enter" => Some(if mods.alt {
            b"\x1b\r".to_vec()
        } else {
            b"\r".to_vec()
        }),
        "backspace" => Some(if mods.alt {
            b"\x1b\x7f".to_vec()
        } else {
            b"\x7f".to_vec()
        }),
        "tab" => Some(if mods.shift {
            b"\x1b[Z".to_vec()
        } else {
            b"\t".to_vec()
        }),
        "escape" => Some(b"\x1b".to_vec()),
        "up" | "down" | "right" | "left" => {
            let final_char = match key {
                "up" => 'A',
                "down" => 'B',
                "right" => 'C',
                "left" => 'D',
                _ => unreachable!(),
            };
            if let Some(m) = xterm_modifier(mods) {
                Some(format!("\x1b[1;{m}{final_char}").into_bytes())
            } else if app_cursor_mode {
                Some(format!("\x1bO{final_char}").into_bytes())
            } else {
                Some(format!("\x1b[{final_char}").into_bytes())
            }
        }
        "home" | "end" => {
            let final_char = if key == "home" { 'H' } else { 'F' };
            if let Some(m) = xterm_modifier(mods) {
                Some(format!("\x1b[1;{m}{final_char}").into_bytes())
            } else {
                Some(format!("\x1b[{final_char}").into_bytes())
            }
        }
        "insert" | "delete" | "pageup" | "pagedown" => {
            let code = match key {
                "insert" => 2,
                "delete" => 3,
                "pageup" => 5,
                "pagedown" => 6,
                _ => unreachable!(),
            };
            Some(tilde_sequence(code, mods))
        }
        "f1" => Some(ss3_or_csi_func('P', mods)),
        "f2" => Some(ss3_or_csi_func('Q', mods)),
        "f3" => Some(ss3_or_csi_func('R', mods)),
        "f4" => Some(ss3_or_csi_func('S', mods)),
        "f5" => Some(tilde_sequence(15, mods)),
        "f6" => Some(tilde_sequence(17, mods)),
        "f7" => Some(tilde_sequence(18, mods)),
        "f8" => Some(tilde_sequence(19, mods)),
        "f9" => Some(tilde_sequence(20, mods)),
        "f10" => Some(tilde_sequence(21, mods)),
        "f11" => Some(tilde_sequence(23, mods)),
        "f12" => Some(tilde_sequence(24, mods)),
        _ => None,
    }
}

fn tilde_sequence(code: u8, mods: Modifiers) -> Vec<u8> {
    if let Some(m) = xterm_modifier(mods) {
        format!("\x1b[{code};{m}~").into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    }
}

fn ss3_or_csi_func(letter: char, mods: Modifiers) -> Vec<u8> {
    if let Some(m) = xterm_modifier(mods) {
        format!("\x1b[1;{m}{letter}").into_bytes()
    } else {
        format!("\x1bO{letter}").into_bytes()
    }
}

fn encode_control_chord(key: &str, alt: bool) -> Option<Vec<u8>> {
    let byte = match key {
        "space" | "@" => 0x00,
        "[" => 0x1b,
        "\\" => 0x1c,
        "]" => 0x1d,
        "^" | "6" => 0x1e,
        "_" | "-" => 0x1f,
        _ => {
            let mut chars = key.chars();
            let ch = chars.next()?;
            if chars.next().is_some() || !ch.is_ascii_alphabetic() {
                return None;
            }
            (ch.to_ascii_lowercase() as u8) - b'a' + 1
        }
    };

    Some(if alt { vec![0x1b, byte] } else { vec![byte] })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ks(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.to_owned(),
            key_char: key_char.map(str::to_owned),
        }
    }

    #[test]
    fn encodes_control_and_special_keys() {
        let none = Modifiers::default();
        let ctrl = Modifiers {
            control: true,
            ..Default::default()
        };
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };

        assert_eq!(
            encode_keystroke(&ks("enter", None, none), false),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            encode_keystroke(&ks("backspace", None, none), false),
            Some(b"\x7f".to_vec())
        );
        assert_eq!(
            encode_keystroke(&ks("tab", None, none), false),
            Some(b"\t".to_vec())
        );
        assert_eq!(
            encode_keystroke(&ks("tab", None, shift), false),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            encode_keystroke(&ks("escape", None, none), false),
            Some(b"\x1b".to_vec())
        );
        assert_eq!(
            encode_keystroke(&ks("c", None, ctrl), false),
            Some(vec![0x03])
        );
        assert_eq!(
            encode_keystroke(&ks("a", None, ctrl), false),
            Some(vec![0x01])
        );
        assert_eq!(
            encode_keystroke(&ks("z", None, ctrl), false),
            Some(vec![0x1a])
        );
    }

    #[test]
    fn encodes_arrow_keys_with_modes_and_modifiers() {
        let none = Modifiers::default();
        let ctrl = Modifiers {
            control: true,
            ..Default::default()
        };
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };

        assert_eq!(
            encode_keystroke(&ks("up", None, none), false),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_keystroke(&ks("up", None, none), true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            encode_keystroke(&ks("right", None, ctrl), false),
            Some(b"\x1b[1;5C".to_vec())
        );
        assert_eq!(
            encode_keystroke(&ks("up", None, shift), true),
            Some(b"\x1b[1;2A".to_vec())
        );
    }

    #[test]
    fn encodes_printable_utf8_cjk_and_alt() {
        let none = Modifiers::default();
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        let platform = Modifiers {
            platform: true,
            ..Default::default()
        };

        assert_eq!(
            encode_keystroke(&ks("a", Some("a"), none), false),
            Some(b"a".to_vec())
        );
        assert_eq!(
            encode_keystroke(&ks("n", Some("你好"), none), false),
            Some("你好".as_bytes().to_vec())
        );
        assert_eq!(
            encode_keystroke(&ks("x", Some("x"), alt), false),
            Some(b"\x1bx".to_vec())
        );
        assert_eq!(encode_keystroke(&ks("c", None, platform), false), None);
    }

    #[test]
    fn encodes_paste_plain_and_bracketed() {
        assert_eq!(encode_paste("echo 1\r\nls\n", false), b"echo 1\rls\r");
        assert_eq!(
            encode_paste("echo 1\nls", true),
            b"\x1b[200~echo 1\nls\x1b[201~"
        );
    }
}
