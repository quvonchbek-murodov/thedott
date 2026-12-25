use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde::Deserialize;

use super::{Answer, Answers, Kept, Source, Tokens, each_line};
use crate::services::agent_sessions;

pub(super) const SOURCE: Source =
    Source { agent: "Gemini CLI", kept: Kept::Files { folders: || vec![agent_sessions::gemini_folder()], read } };

/// An answer: `MessageRecord` in `packages/core/src/services/chatRecordingTypes.ts`.
#[derive(Deserialize)]
struct Line {
    id: String,
    timestamp: String,
    model: Option<String>,
    tokens: Counts,
}

#[derive(Deserialize)]
struct Counts {
    /// With what came from the cache.
    input: u64,
    output: u64,
    cached: u64,
    #[serde(default)]
    thoughts: u64,
    /// What tools of the service itself have added to the input.
    #[serde(default)]
    tool: u64,
}

fn read(path: &Path, is_cancelled: &AtomicBool, answers: &mut Answers) {
    // Each project has a folder that says where it is, and the conversations of subagents are further down.
    let root = path.ancestors().find_map(|folder| fs::read_to_string(folder.join(".project_root")).ok());
    let Some(directory) = root.map(|root| root.trim().to_string()) else { return };
    each_line(path, &["tokens"], is_cancelled, |line| {
        let Ok(Line { id, timestamp, model, tokens }) = serde_json::from_slice(line) else { return };
        let tokens = Tokens {
            input: tokens.input.saturating_sub(tokens.cached) + tokens.tool,
            output: tokens.output + tokens.thoughts,
            cache_written: 0,
            cache_read: tokens.cached,
        };
        let model = model.unwrap_or_else(|| "Unknown".into());
        answers.add(id, Answer { timestamp, directory: directory.clone(), model, tokens });
    });
}
