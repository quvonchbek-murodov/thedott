use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use super::{AgentSession, END, Source, entries, inside, is_id, open_file, part, read_latest, text, title as title_of};
use crate::services::{app_paths, processes};

/// How much is read at the start of a conversation, which can be very long.
const START: u64 = 128 * 1024;
const RESUME_COMMAND: &str = "claude --resume";

pub(super) const SOURCE: Source =
    Source { agent: "Claude Code", resume_command: RESUME_COMMAND, recent, open: open_file, said };

fn recent(source: &'static Source, limit: usize) -> Vec<AgentSession> {
    let files = inside(&folder().join("projects")).flat_map(|project| inside(&project));
    read_latest(files, limit, |(used, file)| read(source, file, used))
}

/// What the user or Claude wrote, without what tools were asked and returned.
fn said(entry: &Value) -> Vec<String> {
    let is_said = matches!(entry.get("type").and_then(Value::as_str), Some("user" | "assistant"));
    if !is_said || entry.get("isMeta").and_then(Value::as_bool) == Some(true) {
        return Vec::new();
    }
    match entry.get("message").and_then(|message| message.get("content")) {
        // Commands and notes that Claude Code adds itself are in tags.
        Some(Value::String(request)) if !request.trim_start().starts_with('<') => vec![request.clone()],
        Some(Value::Array(parts)) => parts.iter().filter_map(|part| text(part, "text")).collect(),
        _ => Vec::new(),
    }
}

/// The command that goes on with what the Claude Code with this process number is doing.
pub(super) fn continue_command(process: i32) -> Option<String> {
    let id = id_in(process)?;
    // Nothing is kept until something has been said.
    Some(if conversation(&id).is_some() { format!("{RESUME_COMMAND} {id}") } else { "claude".into() })
}

/// `None` if nothing tells, and `Some(None)` if the conversation was compacted last.
pub(super) fn last_size(end: &str) -> Option<Option<u64>> {
    let mut size = None;
    // Subagents have a context of their own.
    for entry in entries(end).filter(|entry| entry.get("isSidechain").and_then(Value::as_bool) != Some(true)) {
        match entry.get("type").and_then(Value::as_str) {
            Some("system") if text(&entry, "subtype").as_deref() == Some("compact_boundary") => size = Some(None),
            Some("assistant") => {
                let Some(message) = entry.get("message") else { continue };
                // Claude Code writes some answers itself, such as errors, and counts nothing for them.
                if text(message, "model").as_deref() != Some("<synthetic>") {
                    size = Some(message.get("usage").and_then(used_tokens));
                }
            }
            _ => {}
        }
    }
    size
}

/// What Claude has read and written for an answer, all of which is there again for the next one.
fn used_tokens(usage: &Value) -> Option<u64> {
    let counts = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens", "output_tokens"];
    counts.iter().map(|count| usage.get(count)?.as_u64()).sum()
}

/// The conversation that the Claude Code with this process number is in.
fn id_in(process: i32) -> Option<String> {
    let contents = fs::read(folder().join(format!("sessions/{process}.json"))).ok()?;
    let session: Value = serde_json::from_slice(&contents).ok()?;
    let is_same = session.get("pid").and_then(Value::as_i64) == Some(process.into());
    // One that crashed leaves its note behind, and its number can be given to another process.
    let started = processes::running(process)?.started as f64;
    let is_current = session.get("startedAt").and_then(Value::as_f64).is_none_or(|time| time / 1000.0 >= started);
    text(&session, "sessionId").filter(|id| is_same && is_current && is_id(id))
}

/// The file of the conversation that the Claude Code with this process number is in.
pub(super) fn conversation_in(process: i32) -> Option<PathBuf> {
    conversation(&id_in(process)?)
}

/// The file with everything that was said.
fn conversation(id: &str) -> Option<PathBuf> {
    let projects = fs::read_dir(folder().join("projects")).ok()?.flatten();
    projects.map(|project| project.path().join(format!("{id}.jsonl"))).find(|path| path.exists())
}

pub fn folder() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").map_or_else(|| app_paths::home().join(".claude"), PathBuf::from)
}

fn read(source: &'static Source, path: PathBuf, used: SystemTime) -> Option<AgentSession> {
    let id = path.file_stem()?.to_str().filter(|id| is_id(id))?.to_string();
    let mut file = File::open(&path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = part(&mut file, 0, START)?;
    let end = part(&mut file, length.saturating_sub(END), END)?;

    let mut directory = None;
    let mut request = None;
    // One that a script started has nothing to go on with.
    let is_script = |entry: &Value| text(entry, "entrypoint").is_some_and(|entrypoint| entrypoint.starts_with("sdk"));
    for entry in entries(&start) {
        if is_script(&entry) {
            return None;
        }
        directory = directory.or_else(|| text(&entry, "cwd"));
        if request.is_none() && entry.get("isMeta").and_then(Value::as_bool) != Some(true) {
            request = first_request(&entry);
        }
        if directory.is_some() && request.is_some() {
            break;
        }
    }
    // A picture in the first request can take up all of the start.
    let mut later_directory = None;
    let (mut own_title, mut title, mut last_request, mut branch) = (None, None, None, None);
    for entry in entries(&end) {
        if is_script(&entry) {
            return None;
        }
        own_title = text(&entry, "customTitle").or(own_title);
        title = text(&entry, "aiTitle").or(title);
        last_request = text(&entry, "lastPrompt").or(last_request);
        branch = text(&entry, "gitBranch").or(branch);
        directory = text(&entry, "relocatedCwd").or(directory);
        later_directory = later_directory.or_else(|| text(&entry, "cwd"));
    }
    let title = own_title.or(title).or(request).or(last_request)?;
    let title = title_of(&title)?;
    let directory = directory.or(later_directory).filter(|directory| Path::new(directory).is_dir())?;
    Some(AgentSession { source, path, id, title, directory, branch, used })
}

fn first_request(entry: &Value) -> Option<String> {
    if entry.get("type")?.as_str()? != "user" {
        return None;
    }
    let content = entry.get("message")?.get("content")?;
    let request = match content {
        Value::String(request) => request.clone(),
        Value::Array(parts) => parts.iter().find_map(|part| text(part, "text"))?,
        _ => return None,
    };
    // Commands and notes that Claude Code adds itself are in tags.
    (!request.trim_start().starts_with('<')).then_some(request)
}
