use alacritty_terminal::term::TermMode;
use gpui_kit::Keystroke;

/// What a terminal program expects to receive for a key, or `None` for keys that type ordinary text.
pub fn bytes(keystroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let modifiers = keystroke.modifiers;
    let key = keystroke.key.as_str();
    if modifiers.platform {
        // The Mac's own editing shortcuts, as the shell knows them.
        return match key {
            "left" => Some(vec![0x01]),
            "right" => Some(vec![0x05]),
            "backspace" => Some(vec![0x15]),
            _ => None,
        };
    }

    if types_symbol(keystroke) {
        return None;
    }

    if let Some(bytes) = extended_bytes(keystroke, mode) {
        return Some(bytes);
    }

    let (control, alt, shift) = (modifiers.control, modifiers.alt, modifiers.shift);
    // As in xterm: 1, plus 1 for Shift, 2 for Option and 4 for Control.
    let code = 1 + shift as u8 + 2 * alt as u8 + 4 * control as u8;
    let cursor = |letter: char| {
        if code > 1 {
            format!("\x1b[1;{code}{letter}")
        } else if mode.contains(TermMode::APP_CURSOR) {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[{letter}")
        }
    };
    let numbered = |number: u8| {
        if code > 1 { format!("\x1b[{number};{code}~") } else { format!("\x1b[{number}~") }
    };
    let function = |letter: char| if code > 1 { format!("\x1b[1;{code}{letter}") } else { format!("\x1bO{letter}") };
    let with_alt = |text: &str| if alt { format!("\x1b{text}") } else { text.into() };

    let text = match key {
        "enter" => with_alt("\r"),
        "tab" if shift => "\x1b[Z".into(),
        "tab" => with_alt("\t"),
        "escape" => with_alt("\x1b"),
        "backspace" if control => with_alt("\x08"),
        "backspace" => with_alt("\x7f"),
        "left" if alt && !control && !shift => "\x1bb".into(),
        "right" if alt && !control && !shift => "\x1bf".into(),
        "up" => cursor('A'),
        "down" => cursor('B'),
        "right" => cursor('C'),
        "left" => cursor('D'),
        "home" => cursor('H'),
        "end" => cursor('F'),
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
        _ if control => return control_byte(key).map(|byte| with_alt(&(byte as char).to_string()).into_bytes()),
        _ if alt => {
            let mut characters = key.chars();
            let character = if key == "space" { ' ' } else { characters.next()? };
            if characters.next().is_some() && key != "space" {
                return None;
            }
            let character = if shift { character.to_ascii_uppercase() } else { character };
            format!("\x1b{character}")
        }
        _ => return None,
    };
    Some(text.into_bytes())
}

/// Whether Option is only held to type a symbol such as `@` or `[`, which have no key of their own on many keyboards. On
/// an American one, Option never gives a plain character, so there it is always for the program.
fn types_symbol(keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    let typed = keystroke.key_char.as_deref().filter(|_| modifiers.alt && !modifiers.control);
    typed.is_some_and(|typed| {
        typed != keystroke.key && matches!(typed.as_bytes(), [symbol] if symbol.is_ascii_punctuation())
    })
}

/// The letters of a language that its keyboard only types with Option, each after its key. Without them, these languages
/// can't be written. Every other key stays with the program, so Option-B still moves by a word.
const OPTION_LETTERS: [(&str, &str); 3] =
    [("PolishPro", "aąsśzżxźcćeęoólłnń"), ("Latvian", "aāsšgģzžcčeēuūiīlļkķnņ"), ("Estonian", "sšzž")];

/// Whether Option is held to type a letter on this keyboard, such as `com.apple.keylayout.PolishPro`.
pub fn types_letter(keystroke: &Keystroke, layout: &str) -> bool {
    let modifiers = keystroke.modifiers;
    let typed = keystroke.key_char.as_deref().filter(|_| modifiers.alt && !modifiers.control && !modifiers.platform);
    let letters = OPTION_LETTERS.iter().find(|(name, _)| layout.strip_prefix("com.apple.keylayout.") == Some(*name));
    typed.zip(letters).is_some_and(|(typed, (_, letters))| {
        !typed.is_ascii() && letters.contains(&format!("{}{}", keystroke.key, typed.to_lowercase()))
    })
}

/// The kitty keyboard protocol, for programs that ask for it. It tells apart keys that otherwise send the same, such as
/// Return with and without Shift. `None` if the key is sent as usual.
fn extended_bytes(keystroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_ALL_KEYS_AS_ESC) {
        return None;
    }
    let modifiers = keystroke.modifiers;
    let (control, alt, shift) = (modifiers.control, modifiers.alt, modifiers.shift);
    let sends_all = mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
    let code = 1 + shift as u8 + 2 * alt as u8 + 4 * control as u8;
    let (number, is_text) = match keystroke.key.as_str() {
        "escape" => (27, false),
        "enter" => (13, true),
        "tab" => (9, true),
        "backspace" => (127, true),
        // Capitals are often followed by a space while Shift is still down.
        "space" if shift && !control && !alt && !sends_all => return None,
        "space" => (32, true),
        "left" if alt => return Some(format!("\x1b[1;{code}D").into_bytes()),
        "right" if alt => return Some(format!("\x1b[1;{code}C").into_bytes()),
        "f3" => return Some(if code > 1 { format!("\x1b[13;{code}~") } else { "\x1b[13~".into() }.into_bytes()),
        key => {
            let mut characters = key.chars();
            let character = characters.next().filter(|_| characters.next().is_none())?;
            // Shift alone types another character.
            if !sends_all && !control && !alt {
                return None;
            }
            // On a layout such as the Russian one, `key` is the Latin letter in the same place.
            let own = keystroke.key_char.as_ref().and_then(|text| text.chars().next());
            let own = own.filter(|own| !control && !alt && !own.is_ascii() && character.is_ascii_alphanumeric());
            (own.and_then(|own| own.to_lowercase().next()).unwrap_or(character) as u32, true)
        }
    };
    if is_text && code == 1 && !sends_all {
        return None;
    }
    let shifted = keystroke.key_char.as_ref().and_then(|text| text.chars().next()).filter(|_| shift && number > 32);
    let shifted = shifted.map(u32::from).or_else(|| {
        let letter = char::from_u32(number).filter(|letter| shift && letter.is_ascii_lowercase());
        letter.map(|letter| letter.to_ascii_uppercase() as u32)
    });
    let shifted = shifted.filter(|shifted| mode.contains(TermMode::REPORT_ALTERNATE_KEYS) && *shifted != number);
    let key = match shifted {
        Some(shifted) => format!("{number}:{shifted}"),
        None => number.to_string(),
    };
    Some(if code > 1 { format!("\x1b[{key};{code}u") } else { format!("\x1b[{key}u") }.into_bytes())
}

fn control_byte(key: &str) -> Option<u8> {
    match key {
        "space" | "@" | "2" => Some(0),
        "[" | "3" => Some(0x1b),
        "\\" | "4" => Some(0x1c),
        "]" | "5" => Some(0x1d),
        "^" | "6" => Some(0x1e),
        "/" | "_" | "-" | "7" => Some(0x1f),
        _ => match key.as_bytes() {
            [letter] if letter.is_ascii_alphabetic() => Some(letter.to_ascii_uppercase() & 0x1f),
            _ => None,
        },
    }
}
