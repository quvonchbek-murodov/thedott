use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

/// Anything shorter is typed as fast.
const SHORTEST: usize = 4;

/// What people copy from the output of commands. Of those that start at the same place, the first counts.
static PICKS: LazyLock<Regex> = LazyLock::new(|| {
    let parts = [
        // The names of files in changes, without what stands for the old and the new one.
        r"^(?:\+\+\+|---|diff --git a/\S+) [ab]/(\S+)",
        // Addresses.
        r#"\b(?:https?|ssh|git|ftp|s3|gs|file)://[^\s"'`<>()\[\]{}|\\^│]+"#,
        // What messages put in quotes.
        r#"["'`]([^\s"'`]+)["'`]"#,
        // Accounts on servers, and mail addresses.
        r"[\w.+-]+@[\w-]+(?:\.[\w-]+)+(?::[\w./-]+)?",
        r"\bsha256:[0-9a-f]{12,64}\b",
        // Paths and images, also with a line or a tag.
        r"(?:~|[\w.@+-]+)?(?:/[\w.@+%=~-]+)+/?(?::[\w.-]+)*",
        // Versions and addresses of computers.
        r"\bv?\d+(?:\.\d+){2,}(?:[-+][\w.-]+)?(?:[:/]\d+)?\b",
        // Files and hosts.
        r"\b[\w-]{2,}(?:\.[\w-]+)*\.[A-Za-z]\w{0,9}(?::\d+)*\b",
        // Pods, containers, branches and such.
        r"\b[A-Za-z0-9_]+(?:-[A-Za-z0-9_]+)+\b",
        // Commits, containers, processes and ports.
        r"\b[0-9a-f]{7,64}\b|\b\d{4,}\b",
    ];
    Regex::new(&format!("(?m){}", parts.join("|"))).expect("the built-in pattern is valid")
});

/// Finds the parts of a text that are worth copying, such as paths, commits and names of containers, in their order.
pub fn find(text: &str) -> Vec<Range<usize>> {
    let picks = PICKS.captures_iter(text).filter_map(|found| {
        // Without the signs around it.
        let pick = found.iter().skip(1).flatten().next().or(found.get(0))?;
        let shown = pick.as_str().trim_end_matches(['.', ',', ':', ';', '!', '?']);
        let is_date = shown.chars().all(|c| c.is_ascii_digit() || c == '-') && shown.contains('-');
        // Ordinary words, also with hyphens, only count in quotes.
        let is_quoted = found.get(0)?.as_str().starts_with(['"', '\'', '`']);
        let is_word = !is_quoted && shown.chars().all(|c| c.is_alphabetic() || c == '-');
        let is_wanted =
            shown.chars().count() >= SHORTEST && shown.contains(char::is_alphanumeric) && !is_date && !is_word;
        is_wanted.then(|| pick.start()..pick.start() + shown.len())
    });
    picks.collect()
}
