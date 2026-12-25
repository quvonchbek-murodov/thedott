use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde::Deserialize;

use super::{Answer, Answers, Kept, Source, Tokens, each_line};
use crate::services::agent_sessions;

pub(super) const SOURCE: Source = Source {
    agent: "Claude Code",
    kept: Kept::Files { folders: || vec![agent_sessions::claude_folder().join("projects")], read },
};

/// A line with something Claude answered. Claude Code doesn’t document these, so one that looks different is left out.
#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    timestamp: String,
    cwd: String,
    #[serde(rename = "requestId")]
    request: Option<String>,
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    id: String,
    model: String,
    usage: Counts,
}

#[derive(Deserialize)]
struct Counts {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
}

fn read(path: &Path, is_cancelled: &AtomicBool, answers: &mut Answers) {
    each_line(path, &["output_tokens"], is_cancelled, |line| {
        let Ok(Line { kind, timestamp, cwd, request, message }) = serde_json::from_slice(line) else { return };
        // Claude Code writes some answers itself, such as errors.
        if kind != "assistant" || message.model == "<synthetic>" {
            return;
        }
        let tokens = Tokens {
            input: message.usage.input_tokens.unwrap_or(0),
            output: message.usage.output_tokens.unwrap_or(0),
            cache_written: message.usage.cache_creation_input_tokens.unwrap_or(0),
            cache_read: message.usage.cache_read_input_tokens.unwrap_or(0),
        };
        let key = format!("{} {}", message.id, request.unwrap_or_default());
        answers.add(key, Answer { timestamp, directory: cwd, model: message.model, tokens });
    });
}
