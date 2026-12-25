use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde::Deserialize;
use serde_json::Value;

use super::{Answer, Answers, Kept, Source, Tokens, each_line};
use crate::services::agent_sessions;

pub(super) const SOURCE: Source =
    Source { agent: "Qwen Code", kept: Kept::Files { folders: || vec![agent_sessions::qwen_folder()], read } };

/// An answer: `ChatRecord` in `packages/core/src/services/chatRecordingService.ts`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    /// Stays the same when a conversation is forked.
    uuid: String,
    timestamp: String,
    r#type: String,
    cwd: String,
    model: Option<String>,
    usage_metadata: Value,
}

fn read(path: &Path, is_cancelled: &AtomicBool, answers: &mut Answers) {
    each_line(path, &["usageMetadata"], is_cancelled, |line| {
        let Ok(line) = serde_json::from_slice::<Line>(line) else { return };
        let Some((input, output)) = agent_sessions::qwen_tokens(&line.usage_metadata) else { return };
        if line.r#type != "assistant" {
            return;
        }
        let cached = line.usage_metadata.get("cachedContentTokenCount").and_then(Value::as_u64).unwrap_or(0);
        let cache_read = cached.min(input);
        let tokens = Tokens { input: input - cache_read, output, cache_written: 0, cache_read };
        let model = line.model.unwrap_or_else(|| "Unknown".into());
        answers.add(line.uuid, Answer { timestamp: line.timestamp, directory: line.cwd, model, tokens });
    });
}
