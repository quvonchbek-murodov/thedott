use std::ops::Range;
use std::time::Duration;

use similar::{DiffTag, TextDiff};

/// After this the changes are shown less exactly, since someone is waiting.
const PATIENCE: Duration = Duration::from_millis(200);

/// The lines that saving would change, with some around them, as `diff -u` writes them.
pub fn list(saved: &str, text: &str) -> String {
    between(saved, text, "Last saved", "Not saved yet")
}

/// The lines that differ between two texts, under the names of both.
pub fn between(old: &str, new: &str, old_name: &str, new_name: &str) -> String {
    let changes = TextDiff::configure().timeout(PATIENCE).diff_lines(old, new);
    changes.unified_diff().header(old_name, new_name).to_string()
}

/// The text with the changes of both, or `None` if some of them are in the same place or right beside each other.
pub fn merged(original: &str, mine: &str, theirs: &str) -> Option<String> {
    let mut changes = replacements(original, mine);
    changes.extend(replacements(original, theirs));
    changes.sort_by_key(|(lines, _)| (lines.start, lines.end));
    // Both may have made the same change.
    changes.dedup();
    if changes.windows(2).any(|pair| pair[1].0.start <= pair[0].0.end) {
        return None;
    }
    let lines: Vec<_> = original.split_inclusive('\n').collect();
    let (mut text, mut next) = (String::new(), 0);
    for (replaced, new) in changes {
        text.extend(lines[next..replaced.start].iter().copied());
        text += &new;
        next = replaced.end;
    }
    text.extend(lines[next..].iter().copied());
    Some(text)
}

/// The lines of `old` that `new` has something else for.
fn replacements(old: &str, new: &str) -> Vec<(Range<usize>, String)> {
    let (old, new): (Vec<_>, Vec<_>) = (old.split_inclusive('\n').collect(), new.split_inclusive('\n').collect());
    let changes = TextDiff::configure().timeout(PATIENCE).diff_slices(&old, &new);
    let changed = changes.ops().iter().filter(|change| change.tag() != DiffTag::Equal);
    changed.map(|change| (change.old_range(), new[change.new_range()].concat())).collect()
}
