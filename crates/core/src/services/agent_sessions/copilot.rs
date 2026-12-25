use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use super::{AgentSession, END, Source, entries, inside, is_id, open_file, part, read_latest, text, title};
use crate::services::app_paths;

const START: u64 = 256 * 1024;

/// It writes down the events that `nodejs/src/generated/session-events.ts` in <https://github.com/github/copilot-sdk>
/// describes. The title is not among them.
pub(super) const SOURCE: Source =
    Source { agent: "Copilot CLI", resume_command: "copilot --resume=", recent, open: open_file, said };

fn recent(source: &'static Source, limit: usize) -> Vec<AgentSession> {
    let files = inside(&home().join("session-state")).map(|session| session.join("events.jsonl"));
    read_latest(files, limit, |(used, path)| read(source, path, used))
}

fn home() -> PathBuf {
    std::env::var_os("COPILOT_HOME").map_or_else(|| app_paths::home().join(".copilot"), PathBuf::from)
}

fn read(source: &'static Source, path: PathBuf, used: SystemTime) -> Option<AgentSession> {
    let id = path.parent()?.file_name()?.to_str().filter(|id| is_id(id))?.to_string();
    let mut file = File::open(&path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = part(&mut file, 0, START)?;
    let end = part(&mut file, length.saturating_sub(END), END)?;
    let title = title(&entries(&start).chain(entries(&end)).find_map(|entry| request(&entry))?)?;
    // It can go on in another folder than it began in.
    let place = entries(&end).rev().chain(entries(&start)).find_map(|entry| {
        let is_place = ["session.start", "session.resume"].iter().any(|kind| is_type(&entry, kind));
        let place = entry.get("data")?.get("context").filter(|_| is_place)?;
        Some((text(place, "cwd")?, text(place, "branch")))
    });
    let (directory, branch) = place?;
    let is_folder = Path::new(&directory).is_absolute() && Path::new(&directory).is_dir();
    is_folder.then_some(AgentSession { source, path, id, title, directory, branch, used })
}

fn said(entry: &Value) -> Vec<String> {
    let answer = || text(entry.get("data")?, "content").filter(|_| is_type(entry, "assistant.message"));
    request(entry).or_else(answer).into_iter().collect()
}

/// What the user typed. Whatever else is sent like it, such as a skill, says where it is from.
fn request(entry: &Value) -> Option<String> {
    let data = entry.get("data").filter(|_| is_type(entry, "user.message"))?;
    let is_own = text(data, "source").is_none_or(|source| source == "user")
        && data.get("isAutopilotContinuation").and_then(Value::as_bool) != Some(true);
    text(data, "content").filter(|_| is_own)
}

/// Whether an entry is of this type and not from a subagent.
fn is_type(entry: &Value, kind: &str) -> bool {
    entry.get("type").and_then(Value::as_str) == Some(kind) && entry.get("agentId").is_none_or(Value::is_null)
}
