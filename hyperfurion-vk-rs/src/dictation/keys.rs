//! Key names shared by the three platforms. The numbers are the OS codes
//! (evdev, Win32 virtual keys, macOS virtual keycodes). The names are what
//! the gesture machine matches.

pub fn linux_key_name(code: u16) -> Option<&'static str> {
    Some(match code {
        29 | 97 => "control",
        56 | 100 => "alt",
        42 | 54 => "shift",
        125 | 126 => "super",
        57 => "space",
        15 => "tab",
        14 => "backspace",
        1 => "escape",
        _ => return linux_symbol(code),
    })
}

fn linux_symbol(code: u16) -> Option<&'static str> {
    const LETTERS: &[(u16, &str)] = &[
        (16, "q"), (17, "w"), (18, "e"), (19, "r"), (20, "t"), (21, "y"),
        (22, "u"), (23, "i"), (24, "o"), (25, "p"), (30, "a"), (31, "s"),
        (32, "d"), (33, "f"), (34, "g"), (35, "h"), (36, "j"), (37, "k"),
        (38, "l"), (44, "z"), (45, "x"), (46, "c"), (47, "v"), (48, "b"),
        (49, "n"), (50, "m"),
    ];
    const DIGITS: &[(u16, &str)] = &[
        (2, "1"), (3, "2"), (4, "3"), (5, "4"), (6, "5"), (7, "6"), (8, "7"),
        (9, "8"), (10, "9"), (11, "0"),
    ];
    LETTERS
        .iter()
        .chain(DIGITS.iter())
        .find(|(code_known, _)| *code_known == code)
        .map(|(_, name)| *name)
}

pub fn windows_key_name(vk: u32) -> Option<&'static str> {
    Some(match vk {
        0x11 | 0xA2 | 0xA3 => "control",
        0x12 | 0xA4 | 0xA5 => "alt",
        0x10 | 0xA0 | 0xA1 => "shift",
        0x5B | 0x5C => "super",
        0x20 => "space",
        0x09 => "tab",
        0x08 => "backspace",
        0x1B => "escape",
        0x30..=0x39 => return digit_name(vk - 0x30),
        0x41..=0x5A => return letter_name((vk - 0x41) as u8),
        _ => return None,
    })
}

pub fn macos_key_name(code: u16) -> Option<&'static str> {
    Some(match code {
        59 | 62 => "control",
        58 | 61 => "alt",
        56 | 60 => "shift",
        55 | 54 => "super",
        49 => "space",
        48 => "tab",
        51 => "backspace",
        53 => "escape",
        _ => return macos_symbol(code),
    })
}

fn macos_symbol(code: u16) -> Option<&'static str> {
    // ANSI positions from Hyperfurion VK's macOS hotkey table.
    const MAP: &[(u16, &str)] = &[
        (0, "a"), (1, "s"), (2, "d"), (3, "f"), (4, "h"), (5, "g"), (6, "z"),
        (7, "x"), (8, "c"), (9, "v"), (11, "b"), (12, "q"), (13, "w"), (14, "e"),
        (15, "r"), (16, "y"), (17, "t"), (18, "1"), (19, "2"), (20, "3"), (21, "4"),
        (22, "6"), (23, "5"), (25, "9"), (26, "7"), (28, "8"), (29, "0"), (31, "o"),
        (32, "u"), (34, "i"), (35, "p"), (37, "l"), (38, "j"), (40, "k"), (45, "n"),
        (46, "m"),
    ];
    MAP.iter().find(|(known, _)| *known == code).map(|(_, name)| *name)
}

fn letter_name(offset: u8) -> Option<&'static str> {
    const LETTERS: [&str; 26] = [
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o",
        "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z",
    ];
    LETTERS.get(offset as usize).copied()
}

fn digit_name(digit: u32) -> Option<&'static str> {
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    DIGITS.get(digit as usize).copied()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinuxStroke {
    pub code: u16,
    pub shift: bool,
}

/// US-position keystrokes, matching Hyperfurion VK's Linux map.
/// Enter is never produced. Characters with no key are counted as skipped.
pub fn linux_strokes(text: &str) -> (Vec<LinuxStroke>, usize) {
    let mut strokes = Vec::new();
    let mut skipped = 0usize;
    for ch in text.chars() {
        if ch == '\n' || ch == '\r' {
            skipped += 1;
            continue;
        }
        match linux_char(ch) {
            Some(stroke) => strokes.push(stroke),
            None => skipped += 1,
        }
    }
    (strokes, skipped)
}

fn linux_char(ch: char) -> Option<LinuxStroke> {
    let (base, shift) = match ch {
        'a'..='z' => (ch, false),
        'A'..='Z' => (ch.to_ascii_lowercase(), true),
        ' ' => return Some(LinuxStroke { code: 57, shift: false }),
        '1'..='9' => return Some(LinuxStroke { code: 1 + (ch as u16 - '0' as u16), shift: false }),
        '0' => return Some(LinuxStroke { code: 11, shift: false }),
        '-' => return Some(LinuxStroke { code: 12, shift: false }),
        '=' => return Some(LinuxStroke { code: 13, shift: false }),
        '[' => return Some(LinuxStroke { code: 26, shift: false }),
        ']' => return Some(LinuxStroke { code: 27, shift: false }),
        ';' => return Some(LinuxStroke { code: 39, shift: false }),
        '\'' => return Some(LinuxStroke { code: 40, shift: false }),
        '`' => return Some(LinuxStroke { code: 41, shift: false }),
        '\\' => return Some(LinuxStroke { code: 43, shift: false }),
        ',' => return Some(LinuxStroke { code: 51, shift: false }),
        '.' => return Some(LinuxStroke { code: 52, shift: false }),
        '/' => return Some(LinuxStroke { code: 53, shift: false }),
        '!' => return Some(LinuxStroke { code: 2, shift: true }),
        '@' => return Some(LinuxStroke { code: 3, shift: true }),
        '#' => return Some(LinuxStroke { code: 4, shift: true }),
        '$' => return Some(LinuxStroke { code: 5, shift: true }),
        '%' => return Some(LinuxStroke { code: 6, shift: true }),
        '^' => return Some(LinuxStroke { code: 7, shift: true }),
        '&' => return Some(LinuxStroke { code: 8, shift: true }),
        '*' => return Some(LinuxStroke { code: 9, shift: true }),
        '(' => return Some(LinuxStroke { code: 10, shift: true }),
        ')' => return Some(LinuxStroke { code: 11, shift: true }),
        '_' => return Some(LinuxStroke { code: 12, shift: true }),
        '+' => return Some(LinuxStroke { code: 13, shift: true }),
        '{' => return Some(LinuxStroke { code: 26, shift: true }),
        '}' => return Some(LinuxStroke { code: 27, shift: true }),
        ':' => return Some(LinuxStroke { code: 39, shift: true }),
        '"' => return Some(LinuxStroke { code: 40, shift: true }),
        '~' => return Some(LinuxStroke { code: 41, shift: true }),
        '|' => return Some(LinuxStroke { code: 43, shift: true }),
        '<' => return Some(LinuxStroke { code: 51, shift: true }),
        '>' => return Some(LinuxStroke { code: 52, shift: true }),
        '?' => return Some(LinuxStroke { code: 53, shift: true }),
        _ => return None,
    };
    let code = match base {
        'a' => 30, 'b' => 48, 'c' => 46, 'd' => 32, 'e' => 18, 'f' => 33, 'g' => 34,
        'h' => 35, 'i' => 23, 'j' => 36, 'k' => 37, 'l' => 38, 'm' => 50, 'n' => 49,
        'o' => 24, 'p' => 25, 'q' => 16, 'r' => 19, 's' => 31, 't' => 20, 'u' => 22,
        'v' => 47, 'w' => 17, 'x' => 45, 'y' => 21, 'z' => 44,
        _ => return None,
    };
    Some(LinuxStroke { code, shift })
}

/// Device-dependent modifier bits from a macOS flagsChanged event.
/// Returns the keycodes that should be down after this event.
pub fn macos_modifiers_down(flags: u64, changed: u16) -> Vec<u16> {
    const FAMILIES: &[(u64, &[u16])] = &[
        (0x0004_0000, &[59, 62]),
        (0x0002_0000, &[56, 60]),
        (0x0008_0000, &[58, 61]),
        (0x0010_0000, &[55, 54]),
    ];
    const SIDE: &[(u16, u64)] = &[
        (59, 0x0001), (62, 0x2000), (56, 0x0002), (60, 0x0004), (55, 0x0008),
        (54, 0x0010), (58, 0x0020), (61, 0x0040),
    ];
    let mut down = Vec::new();
    for (family, codes) in FAMILIES {
        let sided: Vec<u16> = codes
            .iter()
            .copied()
            .filter(|code| {
                SIDE.iter().any(|(known, bit)| known == code && flags & bit != 0)
            })
            .collect();
        if !sided.is_empty() {
            down.extend(sided);
        } else if flags & family != 0 {
            let fallback = if codes.contains(&changed) { changed } else { codes[0] };
            down.push(fallback);
        }
    }
    down
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_chord_names_match_on_every_platform() {
        assert_eq!(linux_key_name(29), Some("control"));
        assert_eq!(linux_key_name(97), Some("control"));
        assert_eq!(linux_key_name(56), Some("alt"));
        assert_eq!(linux_key_name(47), Some("v"));
        assert_eq!(windows_key_name(0xA2), Some("control"));
        assert_eq!(windows_key_name(0xA4), Some("alt"));
        assert_eq!(windows_key_name(0x41), Some("a"));
        assert_eq!(windows_key_name(0x56), Some("v"));
        assert_eq!(windows_key_name(0x30), Some("0"));
        assert_eq!(windows_key_name(0x39), Some("9"));
        assert_eq!(macos_key_name(59), Some("control"));
        assert_eq!(macos_key_name(58), Some("alt"));
        assert_eq!(macos_key_name(9), Some("v"));
        assert_eq!(linux_key_name(0), None);
    }

    #[test]
    fn linux_typing_never_emits_enter() {
        let (strokes, skipped) = linux_strokes("Ab\n?");
        assert_eq!(skipped, 1);
        assert!(strokes.iter().all(|stroke| stroke.code != 28));
        assert_eq!(strokes[0], LinuxStroke { code: 30, shift: true });
        assert_eq!(strokes[1], LinuxStroke { code: 48, shift: false });
        assert_eq!(strokes[2], LinuxStroke { code: 53, shift: true });
        let (empty, skip_cafe) = linux_strokes("café");
        assert!(empty.len() < 4);
        assert!(skip_cafe >= 1);
    }

    #[test]
    fn macos_flag_bits_distinguish_sides() {
        let left_ctrl = 0x0004_0000 | 0x0001;
        assert_eq!(macos_modifiers_down(left_ctrl, 59), vec![59]);
        assert!(macos_modifiers_down(0, 59).is_empty());
        let both = 0x0004_0000 | 0x0001 | 0x2000;
        let down = macos_modifiers_down(both, 62);
        assert!(down.contains(&59) && down.contains(&62));
    }
}
