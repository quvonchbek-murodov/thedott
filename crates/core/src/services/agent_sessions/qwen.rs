use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use super::{AgentSession, END, Source, entries, inside, is_id, open_file, part, read_latest, text, title};
use crate::services::{ProgramState, app_paths, processes};

const RESUME_COMMAND: &str = "qwen --resume";
const START: u64 = 256 * 1024;
/// The most that Qwen Code itself reads of what a running one says about itself.
const LONGEST_RECORD: u64 = 64 * 1024;

/// Although Qwen Code began as a copy of Gemini CLI, its conversations are written down in another way: `ChatRecord` in
/// `packages/core/src/services/chatRecordingService.ts`, as of version 0.31.
pub(super) const SOURCE: Source =
    Source { agent: "Qwen Code", resume_command: RESUME_COMMAND, recent, open: open_file, said };

fn recent(source: &'static Source, limit: usize) -> Vec<AgentSession> {
    let files = inside(&folder()).flat_map(|project| inside(&project.join("chats")));
    read_latest(files, limit, |(used, path)| read(source, path, used))
}

/// It has a folder for each project: `getProjectsDir` in `packages/core/src/config/storage.ts`. A place that is only in
/// its settings is not looked at.
pub(in crate::services) fn folder() -> PathBuf {
    std::env::var_os("QWEN_RUNTIME_DIR").map_or_else(home, PathBuf::from).join("projects")
}

fn home() -> PathBuf {
    std::env::var_os("QWEN_HOME").map_or_else(|| app_paths::home().join(".qwen"), PathBuf::from)
}

fn read(source: &'static Source, path: PathBuf, used: SystemTime) -> Option<AgentSession> {
    let id = path.file_stem()?.to_str().filter(|id| is_id(id))?.to_string();
    let mut file = File::open(&path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = part(&mut file, 0, START)?;
    let end = part(&mut file, length.saturating_sub(END), END)?;
    if is_managed(&start) {
        return None;
    }
    let own_title = entries(&end).rev().find_map(|entry| text(entry.get("systemPayload")?, "customTitle"));
    let request = || entries(&start).chain(entries(&end)).find_map(|entry| request(&entry));
    let title = title(&own_title.or_else(|| kept_title(&path)).or_else(request)?)?;
    // Conversations are only found again from the folder that they are kept for.
    let project = path.parent()?.parent()?.file_name()?.to_str()?;
    let mut directories = entries(&end).rev().chain(entries(&start)).filter_map(|entry| text(&entry, "cwd"));
    let directory = directories.find(|directory| project_name(directory) == project)?;
    let branch = entries(&end).rev().find_map(|entry| text(&entry, "gitBranch"));
    let is_folder = Path::new(&directory).is_absolute() && Path::new(&directory).is_dir();
    is_folder.then_some(AgentSession { source, path, id, title, directory, branch, used })
}

/// The title that is kept next to a long conversation: `packages/core/src/services/session-title-sidecar.ts`.
fn kept_title(path: &Path) -> Option<String> {
    let contents = part(&mut File::open(path.with_extension("title.json")).ok()?, 0, LONGEST_RECORD)?;
    text(&serde_json::from_str(&contents).ok()?, "displayName")
}

/// What the folder for a project is called: `sanitizeCwd` in `packages/core/src/utils/paths.ts`.
fn project_name(directory: &str) -> String {
    directory.encode_utf16().map(plain_letter).collect()
}

fn plain_letter(unit: u16) -> char {
    u8::try_from(unit).ok().filter(u8::is_ascii_alphanumeric).map_or('-', char::from)
}

/// Whether this is of the newer kind that a server of Qwen Code writes, which is made up differently.
fn is_managed(start: &str) -> bool {
    entries(start).next().is_some_and(|entry| {
        let subtype = text(&entry, "subtype").unwrap_or_default();
        let engine = entry.get("systemPayload").and_then(|payload| text(payload, "engine"));
        subtype.starts_with("managed_session") || engine.as_deref() == Some("managed")
    })
}

fn said(entry: &Value) -> Vec<String> {
    request(entry).or_else(|| answer(entry)).into_iter().collect()
}

/// What the user asked. Everything that Qwen Code or its extensions add themselves has a subtype or says where it is from.
pub(in crate::services) fn request(entry: &Value) -> Option<String> {
    let is_own = is_type(entry, "user")
        && entry.get("subtype").is_none()
        && text(entry, "provenance").is_none_or(|provenance| provenance == "real_user");
    if !is_own {
        return None;
    }
    // Files that are mentioned are added to the message in parts of their own.
    let shown = entry.get("systemPayload").and_then(|payload| text(payload, "displayText"));
    shown.or_else(|| parts(entry).find_map(|part| text(part, "text")))
}

/// What Qwen said, without its thoughts.
pub(in crate::services) fn answer(entry: &Value) -> Option<String> {
    if !is_type(entry, "assistant") {
        return None;
    }
    let is_thought = |part: &&Value| part.get("thought").and_then(Value::as_bool) == Some(true);
    let texts: Vec<_> = parts(entry).filter(|part| !is_thought(part)).filter_map(|part| text(part, "text")).collect();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

pub(in crate::services) fn parts(entry: &Value) -> impl Iterator<Item = &Value> {
    entry.get("message").and_then(|message| message.get("parts")).and_then(Value::as_array).into_iter().flatten()
}

/// Whether an entry is of this type and belongs to the conversation itself, and not to a subagent.
pub(in crate::services) fn is_type(entry: &Value, kind: &str) -> bool {
    entry.get("type").and_then(Value::as_str) == Some(kind)
        && entry.get("isSidechain").and_then(Value::as_bool) != Some(true)
}

/// The file of the conversation in a running Qwen Code.
pub(super) fn conversation_in(process: i32) -> Option<PathBuf> {
    let path = file_of(&running_id(process)?)?;
    let start = part(&mut File::open(&path).ok()?, 0, START)?;
    (!is_managed(&start)).then_some(path)
}

/// The command that goes on with what the Qwen Code with this process number is doing.
pub(super) fn continue_command(process: i32) -> Option<String> {
    let id = running_id(process)?;
    // Nothing is kept until something has been said.
    Some(if file_of(&id).is_some() { format!("{RESUME_COMMAND} {id}") } else { "qwen".into() })
}

fn file_of(id: &str) -> Option<PathBuf> {
    inside(&folder()).map(|project| project.join(format!("chats/{id}.jsonl"))).find(|path| path.exists())
}

/// The conversation in a running Qwen Code, which keeps note of it by its process number: `SessionRegistryRecord` in
/// `packages/core/src/services/session-registry.ts`. Older versions don’t, and then nothing is known.
fn running_id(process: i32) -> Option<String> {
    let group = processes::running(process)?.group;
    let mut ids = inside(&home().join("sessions")).filter_map(|file| id_in(&file, group));
    let id = ids.next()?;
    // With two in one command, nothing tells which one is in front.
    ids.next().is_none().then_some(id)
}

/// The conversation in this note, if it is from a process of this command. Qwen Code can start itself once more, so
/// that isn’t always the first process.
fn id_in(file: &Path, group: i32) -> Option<String> {
    let process: i32 = file.file_name()?.to_str()?.strip_suffix(".json")?.parse().ok()?;
    let running = processes::running(process).filter(|running| running.group == group)?;
    let record: Value = serde_json::from_str(&part(&mut File::open(file).ok()?, 0, LONGEST_RECORD)?).ok()?;
    let is_same = record.get("pid").and_then(Value::as_i64) == Some(process.into());
    let is_shown = text(&record, "kind").is_none_or(|kind| kind == "tui");
    // One that crashed leaves its note behind, and its number can be given to another process.
    let is_current = record.get("startedAt")?.as_f64()? / 1000.0 >= running.started as f64;
    text(&record, "sessionId").filter(|id| is_same && is_shown && is_current && is_id(id))
}

/// How many tokens there are after an answer or after the conversation was made shorter:
/// `packages/core/src/services/session-resume-token-counts.ts`. `None` if nothing tells, and `Some(None)` if the user
/// went back since then.
pub(super) fn last_size(end: &str) -> Option<Option<u64>> {
    entries(end).rev().find_map(|entry| {
        if is_type(&entry, "assistant") {
            let (input, output) = tokens(entry.get("usageMetadata")?)?;
            return Some(Some(input.saturating_add(output)));
        }
        match text(&entry, "subtype").filter(|_| is_type(&entry, "system"))?.as_str() {
            "rewind" => Some(None),
            "chat_compression" => Some(entry.get("systemPayload")?.get("info")?.get("newTokenCount")?.as_u64()),
            _ => None,
        }
    })
}

/// What was read, with what came from the cache, and what was written. Some services count thoughts twice, so the total
/// says more: `getUsageOutputTokenCountForPromptEstimate` in `packages/core/src/services/tokenEstimation.ts`.
pub(in crate::services) fn tokens(usage: &Value) -> Option<(u64, u64)> {
    let count = |key: &str| usage.get(key).and_then(Value::as_u64);
    let input = count("promptTokenCount").filter(|input| *input > 0)?;
    let output = count("totalTokenCount").map(|total| total.saturating_sub(input)).unwrap_or_else(|| {
        let (answer, thoughts) = (count("candidatesTokenCount").unwrap_or(0), count("thoughtsTokenCount").unwrap_or(0));
        if answer > thoughts { answer } else { answer.saturating_add(thoughts) }
    });
    Some((input, output))
}

/// What Qwen Code is doing and its task, which it only tells in the title of the window: `titleStatusPrefix` and
/// `formatSessionWindowTitle` in `packages/cli/src/ui/utils/windowTitle.ts`. At rest there is no sign, just like in
/// older versions that never show one, so that only counts if a sign has been there before.
pub fn state_in_title(title: &str, had_state: bool) -> Option<(ProgramState, &str)> {
    let signs = [("◐", ProgramState::Working), ("✳", ProgramState::Blocked)];
    let signed = signs.into_iter().find_map(|(sign, state)| {
        let rest = title.strip_prefix(sign)?;
        Some((state, rest.strip_prefix('\u{fe0e}').unwrap_or(rest).strip_prefix(' ')?))
    });
    let (state, name) = signed.or_else(|| had_state.then_some((ProgramState::Idle, title)))?;
    // An empty one is left behind when it quits.
    (!name.trim().is_empty()).then(|| (state, task_in_title(name)))
}

/// Without a name for the conversation, the title is only the folder.
pub fn task_in_title(title: &str) -> &str {
    if title.starts_with("Qwen - ") { "" } else { title.trim_end() }
}
