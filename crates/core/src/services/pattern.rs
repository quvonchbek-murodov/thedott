use regex::{Regex, RegexBuilder};

/// What a pattern may keep in memory to be quick, on each thread that uses it.
const LARGEST_CACHE: usize = 256 * 1024;

/// Prepares a pattern that is a part of the app. In it, letters, digits, spaces and edges of words are only those of
/// ASCII, because those of all alphabets take up megabytes in every pattern. Where names can have others, `\p{L}` does.
pub fn built_in(pattern: &str) -> Regex {
    RegexBuilder::new(&with_ascii_classes(pattern))
        .dfa_size_limit(LARGEST_CACHE)
        .build()
        .expect("the built-in pattern is valid")
}

fn with_ascii_classes(pattern: &str) -> String {
    let mut result = String::with_capacity(pattern.len() * 2);
    let mut is_in_brackets = false;
    let mut characters = pattern.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            is_in_brackets = character == '[' || is_in_brackets && character != ']';
            result.push(character);
            continue;
        }
        match characters.next() {
            Some('b') if !is_in_brackets => result.push_str(r"(?-u:\b)"),
            Some('S') if !is_in_brackets => result.push_str("[^[:space:]]"),
            Some(class @ ('w' | 'd' | 's')) => {
                let name = match class {
                    'w' => "[:word:]",
                    'd' => "[:digit:]",
                    _ => "[:space:]",
                };
                let (start, end) = if is_in_brackets { ("", "") } else { ("[", "]") };
                result.extend([start, name, end]);
            }
            other => result.extend(['\\'].into_iter().chain(other)),
        }
    }
    result
}
