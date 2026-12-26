use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::limits::LONGEST_FILE;
use super::{inside, part};
use crate::services::{app_paths, timestamp};

/// After this, a note about a conversation is removed. Claude Code writes a new one with its next answer.
const NOTE_KEPT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The end of the cache is worth mentioning when there is this little time left, and so much would be read again.
const CACHE_WARNING: Duration = Duration::from_secs(10 * 60);
const WORTH_CACHING: u64 = 50_000;

/// How much a conversation takes up of what the model can keep in mind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextSize {
    pub tokens: u64,
    /// How many tokens fit in, if the agent has told.
    pub(super) window: Option<u64>,
    /// Until when the service remembers the conversation, so that the next message is quick and counts little.
    pub(super) cache_ends: Option<SystemTime>,
}

impl From<u64> for ContextSize {
    fn from(tokens: u64) -> Self {
        Self { tokens, window: None, cache_ends: None }
    }
}

impl ContextSize {
    pub fn percent(&self) -> Option<u16> {
        let window = self.window.filter(|window| *window > 0)?;
        // What the agent has just written counts too, and may not fit in anymore.
        Some((self.tokens.saturating_mul(100) / window).min(100) as u16)
    }

    /// Such as `128k of 1M tokens`.
    pub fn label(&self) -> String {
        let used = self.tokens.div_ceil(1000);
        match self.window {
            Some(window) if window >= 1_000_000 && window % 1_000_000 < 100_000 => {
                format!("{used}k of {}M tokens", window / 1_000_000)
            }
            Some(window) => format!("{used}k of {}k tokens", window / 1000),
            None => format!("{used}k tokens"),
        }
    }

    /// Until when an answer of the user saves time and usage, once that is soon.
    pub fn ending_cache(&self) -> Option<String> {
        let left = self.cache_ends?.duration_since(SystemTime::now()).ok()?;
        (left <= CACHE_WARNING && self.tokens >= WORTH_CACHING).then(|| timestamp::clock(self.cache_ends?)).flatten()
    }

    /// What the end of the cache means for the next message.
    pub fn cache_hint(&self) -> Option<String> {
        let ends = self.cache_ends?;
        if ends <= SystemTime::now() {
            return Some("The prompt cache has ended. The next message is slower and costs more.".into());
        }
        Some(format!(
            "The prompt cache lasts until {}. After that, the next message is slower and costs more.",
            timestamp::clock(ends)?
        ))
    }
}

/// Where the mod for Claude Code writes a note for each conversation.
fn claude_chats() -> PathBuf {
    app_paths::support().join("claude-chats")
}

/// Makes sure that the mod can write its notes, and removes old ones.
pub(super) fn prepare_claude_chats() -> Option<PathBuf> {
    let folder = claude_chats();
    fs::create_dir_all(&folder).ok()?;
    let is_old = |note: &PathBuf| {
        let changed = note.metadata().and_then(|metadata| metadata.modified()).ok();
        changed.and_then(|changed| changed.elapsed().ok()).is_some_and(|age| age > NOTE_KEPT)
    };
    for note in inside(&folder).filter(is_old) {
        // It does no harm, and the next terminal tries again.
        let _ = fs::remove_file(note);
    }
    Some(folder)
}

/// Adds what Claude Code has told the mod about this conversation.
pub(super) fn in_claude(conversation: &Path, tokens: u64) -> ContextSize {
    let read = || {
        let note = claude_chats().join(conversation.file_stem()?).with_extension("json");
        let contents = part(&mut File::open(note).ok()?, 0, LONGEST_FILE)?;
        serde_json::from_str::<Value>(&contents).ok()
    };
    let note = read().unwrap_or_default();
    let cache_ends = note["cacheEnds"].as_f64().filter(|end| *end > 0.0).map(|end| Duration::from_millis(end as u64));
    ContextSize {
        tokens,
        window: note["window"].as_u64(),
        cache_ends: cache_ends.and_then(|end| UNIX_EPOCH.checked_add(end)),
    }
}
