/// Characters that would press keys, or that make a command look different from what it is.
pub fn is_hidden(character: char) -> bool {
    character.is_control() && !matches!(character, '\n' | '\t') || is_disguise(character)
}

fn is_disguise(character: char) -> bool {
    matches!(character, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}')
        || matches!(character, '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

/// Leaves out characters that can’t be seen or that turn the direction of the text around them, so that a
/// program can’t make its message look like something else.
pub fn without_disguises(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() && !is_disguise(*c)).collect()
}

/// The start of a text, with a sign that there is more.
pub(crate) fn cut(text: &str, length: usize) -> String {
    match text.char_indices().nth(length) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.into(),
    }
}

/// Text from elsewhere to show in one line of at most this many letters.
pub(crate) fn one_line(text: &str, length: usize) -> String {
    cut(&without_disguises(&text.split_whitespace().collect::<Vec<_>>().join(" ")), length)
}

/// Text as a part of an address.
pub(crate) fn percent_encoded(text: &str) -> String {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte);
    let encode = |byte: u8| if is_plain(byte) { char::from(byte).to_string() } else { format!("%{byte:02X}") };
    text.bytes().map(encode).collect()
}
