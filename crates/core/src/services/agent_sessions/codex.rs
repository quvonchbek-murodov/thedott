use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use super::context::ContextSize;
use super::{AgentSession, END, Source, entries, inside, is_id, open_file, part, read_latest, text, title};
use crate::services::app_paths;

/// The instructions for the model and a description of the computer come before the first request.
const START: u64 = 1024 * 1024;
/// Names are added at the end of their file, and an old one is only worth having if it is quick to find.
const NAMES: u64 = 4 * 1024 * 1024;
/// Goes before the request when Codex has added what is open in an editor.
const REQUEST_HEADING: &str = "## My request for Codex:";

/// Conversations that Codex has compressed to save space (`.jsonl.zst`) are left out.
pub(super) const SOURCE: Source =
    Source { agent: "Codex", resume_command: "codex resume", recent, open: open_file, said };

fn recent(source: &'static Source, limit: usize) -> Vec<AgentSession> {
    let names = names();
    // They are in folders for the year, the month and the day.
    let days = inside(&folder().join("sessions")).flat_map(|year| inside(&year)).flat_map(|month| inside(&month));
    let mut sessions = read_latest(days.flat_map(|day| inside(&day)), limit, |file| read(source, file, &names));
    // One that was taken back to an earlier point has a file for each time.
    let mut seen = std::collections::HashSet::new();
    sessions.retain(|session| seen.insert(session.id.clone()));
    sessions
}

/// What conversations are called, by their ids.
fn names() -> HashMap<String, String> {
    let read = || {
        let mut file = File::open(folder().join("session_index.jsonl")).ok()?;
        let length = file.metadata().ok()?.len();
        part(&mut file, length.saturating_sub(NAMES), NAMES)
    };
    let named = read().unwrap_or_default();
    entries(&named).filter_map(|entry| Some((text(&entry, "id")?, text(&entry, "thread_name")?))).collect()
}

fn read(
    source: &'static Source,
    (used, path): (SystemTime, PathBuf),
    names: &HashMap<String, String>,
) -> Option<AgentSession> {
    let mut file = File::open(&path).ok()?;
    let mut first = Vec::new();
    BufReader::new((&mut file).take(START)).read_until(b'\n', &mut first).ok()?;
    let first: Value = serde_json::from_slice(&first).ok()?;
    let about = first.get("payload").filter(|_| is_type(&first, "session_meta"))?;
    // Scripts, subagents and reviews have conversations of their own, with nothing to go on with.
    let is_users = matches!(about.get("source").and_then(Value::as_str), Some("cli" | "vscode"));
    if !is_users || text(about, "thread_source").is_some_and(|source| source != "user") {
        return None;
    }
    let id = text(about, "id").filter(|id| is_id(id))?;
    let name = names.get(&id).cloned().or_else(|| {
        let start = part(&mut file, 0, START)?;
        let lines = start.lines().filter(|line| line.contains("UserMessage") || line.contains("user_message"));
        let mut entries = lines.filter_map(|line| serde_json::from_str(line).ok());
        entries.find_map(|entry: Value| request(entry.get("payload")?))
    });
    let title = title(&name?)?;
    let length = file.metadata().ok()?.len();
    let end = part(&mut file, length.saturating_sub(END), END)?;
    let last = entries(&end).rev().find(|entry| is_type(entry, "turn_context"));
    let directory = last.and_then(|entry| text(entry.get("payload")?, "cwd")).or_else(|| text(about, "cwd"));
    let directory = directory.filter(|directory| Path::new(directory).is_dir())?;
    let branch = about.get("git").and_then(|git| text(git, "branch"));
    Some(AgentSession { source, path, id, title, directory, branch, used })
}

fn said(entry: &Value) -> Vec<String> {
    let Some(event) = entry.get("payload").filter(|_| is_type(entry, "event_msg")) else { return Vec::new() };
    request(event).or_else(|| answer(event)).into_iter().collect()
}

/// What the user asked, if this event is that. Newer versions of Codex write down items, and older ones messages.
pub(in crate::services) fn request(event: &Value) -> Option<String> {
    let request = match item(event, "UserMessage") {
        Some(item) => texts(item)?,
        None => text(event, "message").filter(|_| is_type(event, "user_message"))?,
    };
    let request = request.rsplit_once(REQUEST_HEADING).map_or(&*request, |(_, request)| request).trim();
    (!request.is_empty()).then(|| request.into())
}

/// What Codex said, if this event is that.
pub(in crate::services) fn answer(event: &Value) -> Option<String> {
    match item(event, "AgentMessage") {
        Some(item) => texts(item),
        None => text(event, "message").filter(|_| is_type(event, "agent_message")),
    }
}

/// What was done or said, if this event is that and it is of this kind.
pub(in crate::services) fn item<'a>(event: &'a Value, kind: &str) -> Option<&'a Value> {
    event.get("item").filter(|item| is_type(event, "item_completed") && is_type(item, kind))
}

pub(in crate::services) fn is_type(value: &Value, kind: &str) -> bool {
    value.get("type").and_then(Value::as_str) == Some(kind)
}

fn texts(item: &Value) -> Option<String> {
    let texts: Vec<_> = item.get("content")?.as_array()?.iter().filter_map(|part| text(part, "text")).collect();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

/// The file of the conversation that a Codex says it can be continued with, as in `codex resume <id>`. Only the latest
/// days on which it was used are searched.
pub(super) fn conversation(resume_arguments: &[String], days: usize) -> Option<PathBuf> {
    let place = resume_arguments.iter().position(|argument| argument == "resume")?;
    let id = resume_arguments.get(place + 1).filter(|id| is_id(id))?;
    let is_it = |path: &PathBuf| {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        name.ends_with(".jsonl") && name.contains(&**id)
    };
    let latest = |folder: &Path| {
        let mut inside: Vec<_> = inside(folder).collect();
        inside.sort_by(|one, other| other.cmp(one));
        inside.into_iter()
    };
    // The names of folders and files begin with the time.
    let months = latest(&folder().join("sessions")).flat_map(|year| latest(&year));
    months.flat_map(|month| latest(&month)).take(days).flat_map(|day| latest(&day)).find(is_it)
}

/// `None` if nothing tells how many tokens the conversation takes up.
pub(super) fn last_size(end: &str) -> Option<Option<ContextSize>> {
    entries(end).rev().find_map(|entry| {
        let event = entry.get("payload").filter(|event| is_type(event, "token_count"))?;
        let info = event.get("info")?;
        let tokens = info.get("last_token_usage")?.get("total_tokens")?.as_u64()?;
        let window = info.get("model_context_window").and_then(Value::as_u64);
        Some(Some(ContextSize { window, ..ContextSize::from(tokens) }))
    })
}

pub(in crate::services) fn folder() -> PathBuf {
    std::env::var_os("CODEX_HOME").map_or_else(|| app_paths::home().join(".codex"), PathBuf::from)
}
