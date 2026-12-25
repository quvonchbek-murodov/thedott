const ESCAPE: u8 = 0x1b;
/// These two break off a sequence.
const CANCEL: [u8; 2] = [0x18, 0x1a];

/// The start of a character or a sequence at the end of `output`, whose rest hasn’t arrived yet.
pub fn unfinished(output: &[u8]) -> &[u8] {
    let mut rest = output;
    while let Some(start) = rest.iter().position(|byte| *byte == ESCAPE) {
        rest = &rest[start..];
        match sequence_length(rest) {
            Some(length) => rest = &rest[length..],
            None => return rest,
        }
    }
    let is_start = |byte: &u8| *byte >= 0xc0;
    let start = rest.iter().rposition(is_start).unwrap_or(rest.len());
    let character = &rest[start..];
    // Without a length, the error is that more is to come.
    let is_missing = std::str::from_utf8(character).is_err_and(|error| error.error_len().is_none());
    if is_missing { character } else { &[] }
}

/// `None` if the end is missing. `sequence` starts with an escape.
fn sequence_length(sequence: &[u8]) -> Option<usize> {
    let end = |from: usize, is_end: &dyn Fn(u8) -> bool| {
        let end = from + sequence.get(from..)?.iter().position(|byte| *byte == ESCAPE || is_end(*byte))?;
        // An escape begins the next sequence.
        Some(if sequence[end] == ESCAPE { end } else { end + 1 })
    };
    match sequence.get(1)? {
        b'[' => end(2, &|byte| matches!(byte, 0x40..=0x7e) || CANCEL.contains(&byte)),
        // Text, which ends with a bell or with an escape and a backslash.
        kind @ (b']' | b'P' | b'X' | b'^' | b'_') => {
            let end = end(2, &|byte| (byte == 0x07 && *kind == b']') || CANCEL.contains(&byte))?;
            // The backslash may still be missing.
            if sequence.ends_with(&[ESCAPE]) && end + 1 == sequence.len() { None } else { Some(end) }
        }
        b' '..=b'/' => end(2, &|byte| matches!(byte, 0x30..=0x7e) || CANCEL.contains(&byte)),
        &ESCAPE => Some(1),
        _ => Some(2),
    }
}
