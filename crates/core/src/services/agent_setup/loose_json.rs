use serde_json::Value;

/// Reads JSON that may have comments, and commas after the last entry, as people write in the settings of programs.
pub fn read(text: &str) -> Option<Value> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    serde_json::from_str(text).or_else(|_| serde_json::from_str(&strict(text))).ok()
}

fn strict(text: &str) -> String {
    let mut strict = String::with_capacity(text.len());
    // Where a comma is that may turn out to be too much.
    let mut comma = None;
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let length = match first {
            '"' => string_length(rest),
            '/' if rest.starts_with("//") => {
                rest = &rest[rest.find('\n').unwrap_or(rest.len())..];
                continue;
            }
            '/' if rest.starts_with("/*") => {
                rest = rest.split_once("*/").map_or("", |(_, rest)| rest);
                continue;
            }
            _ => first.len_utf8(),
        };
        match first {
            ',' => comma = Some(strict.len()),
            ']' | '}' => drop(comma.take().map(|comma| strict.remove(comma))),
            _ if first.is_whitespace() => {}
            _ => comma = None,
        }
        strict.push_str(&rest[..length]);
        rest = &rest[length..];
    }
    strict
}

/// With both quotes.
fn string_length(text: &str) -> usize {
    let mut is_escaped = false;
    let end = text.bytes().skip(1).position(|byte| {
        let ends = byte == b'"' && !is_escaped;
        is_escaped = byte == b'\\' && !is_escaped;
        ends
    });
    end.map_or(text.len(), |end| end + 2)
}
