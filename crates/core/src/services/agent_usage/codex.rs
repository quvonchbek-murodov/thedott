use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde::Deserialize;

use super::{Answer, Answers, Kept, Source, Tokens, each_line};
use crate::services::agent_sessions;

/// Old conversations that Codex has compressed (`.jsonl.zst`) are left out.
pub(super) const SOURCE: Source = Source { agent: "Codex", kept: Kept::Files { folders, read } };

/// A line of a conversation: `RolloutLine` in `codex-rs/protocol/src/protocol.rs`.
#[derive(Deserialize)]
struct Line {
    timestamp: String,
    ordinal: Option<u64>,
    #[serde(flatten)]
    item: Item,
}

#[derive(Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
enum Item {
    SessionMeta { cwd: String, forked_from_ordinal_exclusive: Option<u64> },
    TurnContext { cwd: String, model: String },
    EventMsg { info: Option<Info> },
}

#[derive(Deserialize)]
struct Info {
    /// Of the whole conversation so far.
    total_token_usage: Counts,
    /// Of the last answer.
    last_token_usage: Counts,
}

#[derive(Deserialize)]
struct Counts {
    /// With what came from the cache and what was written there.
    input_tokens: u64,
    cached_input_tokens: u64,
    #[serde(default)]
    cache_write_input_tokens: u64,
    output_tokens: u64,
}

fn folders() -> Vec<std::path::PathBuf> {
    let folder = agent_sessions::codex::folder();
    vec![folder.join("sessions"), folder.join("archived_sessions")]
}

fn read(path: &Path, is_cancelled: &AtomicBool, answers: &mut Answers) {
    let (mut directory, mut model, mut inherited) = (String::new(), String::new(), 0);
    each_line(path, &["session_meta", "turn_context", "token_count"], is_cancelled, |line| {
        let Ok(Line { timestamp, ordinal, item }) = serde_json::from_slice(line) else { return };
        match item {
            Item::SessionMeta { cwd, forked_from_ordinal_exclusive } => {
                // The first one is about this conversation, and others about those it was forked from.
                if directory.is_empty() {
                    (directory, inherited) = (cwd, forked_from_ordinal_exclusive.unwrap_or(0));
                }
            }
            Item::TurnContext { cwd, model: new } => (directory, model) = (cwd, new),
            // A fork begins with a copy of the conversation, written at the time of the fork.
            Item::EventMsg { info: Some(Info { total_token_usage: total, last_token_usage: last }) }
                if ordinal.is_none_or(|ordinal| ordinal >= inherited) =>
            {
                let tokens = Tokens {
                    input: last.input_tokens.saturating_sub(last.cached_input_tokens + last.cache_write_input_tokens),
                    output: last.output_tokens,
                    cache_written: last.cache_write_input_tokens,
                    cache_read: last.cached_input_tokens,
                };
                // The same numbers are written again when only the limits have changed, and in copies.
                let key = format!("{} {} {}", total.input_tokens, total.cached_input_tokens, total.output_tokens);
                answers.add(key, Answer { timestamp, directory: directory.clone(), model: model.clone(), tokens });
            }
            Item::EventMsg { .. } => {}
        }
    });
}
