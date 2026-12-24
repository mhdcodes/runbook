//! What the shell is sent for a key: xterm's encoding.

use alacritty_terminal::term::TermMode;
use gpui::Keystroke;

pub fn encode(stroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let modifiers = stroke.modifiers;
    if modifiers.platform || modifiers.function {
        return None;
    }
    let (ctrl, alt, shift) = (modifiers.control, modifiers.alt, modifiers.shift);
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let escape = |text: &str| {
        if alt {
            format!("\x1b{text}")
        } else {
            text.to_owned()
        }
    };
    // `ESC [ 1 ; 5 C` with modifiers, `ESC [ C` or `ESC O C` without.
    let cursor = |letter: char| {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{letter}")
        } else if mode.contains(TermMode::APP_CURSOR) {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[{letter}")
        }
    };
    let numbered = |number: u8| {
        if modifier > 1 {
            format!("\x1b[{number};{modifier}~")
        } else {
            format!("\x1b[{number}~")
        }
    };
    let function = |letter: char| {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{letter}")
        } else {
            format!("\x1bO{letter}")
        }
    };
    let sequence = match stroke.key.as_str() {
        "enter" => escape("\r"),
        "tab" if shift => "\x1b[Z".to_owned(),
        "tab" => escape("\t"),
        "backspace" => escape(if ctrl { "\x08" } else { "\x7f" }),
        "escape" => escape("\x1b"),
        "up" => cursor('A'),
        "down" => cursor('B'),
        "right" => cursor('C'),
        "left" => cursor('D'),
        "home" => cursor('H'),
        "end" => cursor('F'),
        "insert" if shift || ctrl => return None,
        "insert" => numbered(2),
        "delete" => numbered(3),
        "pageup" => numbered(5),
        "pagedown" => numbered(6),
        "f1" => function('P'),
        "f2" => function('Q'),
        "f3" => function('R'),
        "f4" => function('S'),
        "f5" => numbered(15),
        "f6" => numbered(17),
        "f7" => numbered(18),
        "f8" => numbered(19),
        "f9" => numbered(20),
        "f10" => numbered(21),
        "f11" => numbered(23),
        "f12" => numbered(24),
        "space" if ctrl => escape("\0"),
        "space" => escape(" "),
        key if ctrl => {
            let mut characters = key.chars();
            let (Some(key), None) = (characters.next(), characters.next()) else {
                return None;
            };
            let control = match key.to_ascii_lowercase() {
                letter @ 'a'..='z' => letter as u8 & 0x1f,
                '2' | '@' => 0,
                '3' | '[' => 27,
                '4' | '\\' => 28,
                '5' | ']' => 29,
                '6' | '^' => 30,
                '7' | '/' | '_' => 31,
                '8' | '?' => 127,
                _ => return None,
            };
            escape(&char::from(control).to_string())
        }
        key => {
            let typed = stroke
                .key_char
                .as_deref()
                .or((alt && key.chars().count() == 1).then_some(key))?;
            escape(typed)
        }
    };
    Some(sequence.into_bytes())
}

/// Pasted text: Return ends its lines, and a program that asks is told it is a paste.
pub fn encode_paste(text: &str, mode: TermMode) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if mode.contains(TermMode::BRACKETED_PASTE) {
        // Without escapes, so the text can't end the paste itself.
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
    } else {
        text.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(key: &'static str) -> String {
        let stroke = Keystroke::parse(key).unwrap();
        String::from_utf8(encode(&stroke, TermMode::default()).unwrap_or_default()).unwrap()
    }

    #[test]
    fn encodes_keys_as_xterm_does() {
        for (key, expected) in [
            ("enter", "\r"),
            ("backspace", "\x7f"),
            ("ctrl-backspace", "\x08"),
            ("tab", "\t"),
            ("shift-tab", "\x1b[Z"),
            ("ctrl-c", "\x03"),
            ("ctrl-d", "\x04"),
            ("alt-b", "\x1bb"),
            ("up", "\x1b[A"),
            ("ctrl-right", "\x1b[1;5C"),
            ("delete", "\x1b[3~"),
            ("f1", "\x1bOP"),
            ("f5", "\x1b[15~"),
        ] {
            assert_eq!(sent(key), expected, "{key}");
        }
    }

    #[test]
    fn follows_the_programs_modes() {
        let up = Keystroke::parse("up").unwrap();
        assert_eq!(encode(&up, TermMode::APP_CURSOR).unwrap(), b"\x1bOA");
        assert_eq!(encode_paste("a\nb", TermMode::NONE), b"a\rb");
        assert_eq!(
            encode_paste("a\x1b[201~b", TermMode::BRACKETED_PASTE),
            b"\x1b[200~a[201~b\x1b[201~"
        );
    }
}
