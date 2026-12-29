/// How well something fits the words that were typed: 0 is best, and `None` is not at all. The letters of a word may be
/// scattered, as in names of files. Everything must be in lower case.
pub fn rank(query: &str, name: &str, path: &str) -> Option<usize> {
    let has_letters = |text: &str, word: &str| {
        let mut letters = text.chars();
        word.chars().all(|wanted| letters.any(|letter| letter == wanted))
    };
    let rank = |word| {
        let scattered = || [name, path].iter().position(|text| has_letters(text, word)).map(|place| 4 + place);
        rank_word(word, name, path).or_else(scattered)
    };
    query.split_whitespace().map(rank).sum()
}

/// Like `rank`, but each word must be there in one piece. Letters that are scattered over a long text match almost
/// anything.
pub fn rank_text(query: &str, name: &str, path: &str) -> Option<usize> {
    query.split_whitespace().map(|word| rank_word(word, name, path)).sum()
}

fn rank_word(word: &str, name: &str, path: &str) -> Option<usize> {
    let ranks = [name == word, name.starts_with(word), name.contains(word), path.contains(word)];
    ranks.iter().position(|fits| *fits)
}
