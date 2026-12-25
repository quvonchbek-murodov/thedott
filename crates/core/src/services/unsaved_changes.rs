use std::time::Duration;

use similar::TextDiff;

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
