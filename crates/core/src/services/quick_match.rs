/// How well something fits the words that were typed: 0 is best, and `None` is not at all.
/// Everything must be in lower case.
pub fn rank(query: &str, name: &str, path: &str) -> Option<usize> {
    query.split_whitespace().map(|word| rank_word(word, name, path)).sum()
}

fn rank_word(word: &str, name: &str, path: &str) -> Option<usize> {
    let has_letters = |text: &str| {
        let mut letters = text.chars();
        word.chars().all(|wanted| letters.any(|letter| letter == wanted))
    };
    let tests: [&dyn Fn() -> bool; 6] = [
        &|| name == word,
        &|| name.starts_with(word),
        &|| name.contains(word),
        &|| path.contains(word),
        &|| has_letters(name),
        &|| has_letters(path),
    ];
    tests.iter().position(|test| test())
}
