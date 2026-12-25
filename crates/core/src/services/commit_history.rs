use std::borrow::Cow;
use std::time::SystemTime;

use crate::services::timestamp;

/// Lists commits, the latest first. Nothing if there are none yet.
pub(super) const LIST: &str = r#"
git rev-parse --git-dir > /dev/null || exit 1
git rev-parse -q --verify 'HEAD^{commit}' > /dev/null || exit 0
git -c log.showSignature=false log -z --no-color --decorate=short --encoding=UTF-8 --date=iso \
  --format='tformat:%H%x00%h%x00%an%x00%at%x00%ad%x00%D%x00%B' --max-count="$COUNT" HEAD --
"#;

/// Compares `COMMIT` with the one before it. For a merge, that is the one on the branch it was merged into.
pub(super) const SHOW: &str = r#"
root=$(git rev-parse --show-toplevel) || exit 1
before=$(git rev-parse -q --verify "$COMMIT^1^{commit}") || before=$(git hash-object -t tree /dev/null) || exit 1
printf '%s\0%s\0%s\0' "$root" "$COMMIT" "$COMMIT"
git diff-tree -r -z -M --raw "$before" "$COMMIT" || exit 1
printf '\0'
git diff-tree -r -z -M -p --no-ext-diff --no-textconv --no-color --src-prefix=a/ --dst-prefix=b/ "$before" "$COMMIT"
"#;

/// How many entries of the output belong to a commit.
const PARTS: usize = 7;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub name: String,
    pub short_name: String,
    pub author: String,
    pub time: SystemTime,
    /// The date and time where the author was.
    pub date: String,
    /// The branches and tags that are at this commit.
    pub labels: Vec<String>,
    /// The first line of the message.
    pub title: String,
    /// What follows it.
    pub details: String,
}

pub(super) fn parse(output: &[u8]) -> Vec<Commit> {
    let entries: Vec<_> = output.split(|byte| *byte == 0).map(String::from_utf8_lossy).collect();
    entries.as_chunks::<PARTS>().0.iter().map(commit).collect()
}

fn commit([name, short_name, author, seconds, date, labels, message]: &[Cow<str>; PARTS]) -> Commit {
    let (title, details) = message.trim().split_once('\n').unwrap_or((message.trim(), ""));
    let labels = labels.split(", ").map(|label| label.trim_start_matches("HEAD -> ").trim_start_matches("tag: "));
    Commit {
        name: name.to_string(),
        short_name: short_name.to_string(),
        author: author.to_string(),
        time: seconds.parse().ok().and_then(timestamp::system_time).unwrap_or(SystemTime::UNIX_EPOCH),
        // Without the seconds and the time zone.
        date: date.chars().take("2026-01-31 12:00".len()).collect(),
        labels: labels.filter(|label| !label.is_empty() && *label != "HEAD").map(String::from).collect(),
        title: title.trim().into(),
        details: details.trim().into(),
    }
}
