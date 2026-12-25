use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::{AgentSession, END, Source, entries, inside, is_id, open_file, part, read_latest, text, title};
use crate::services::{ProgramState, app_paths, processes, timestamp};

const START: u64 = 256 * 1024;
/// How long Gemini CLI may take to begin a conversation, in seconds.
const STARTING: i64 = 60;
/// How many arguments can name the program, with those for Node.js.
const PROGRAM_ARGUMENTS: usize = 6;
const RESUME_COMMAND: &str = "gemini --resume";

/// Older versions of Gemini CLI wrote one large `.json` for each conversation. Those are left out, because it deletes
/// them after a month.
pub(super) const SOURCE: Source =
    Source { agent: "Gemini CLI", resume_command: RESUME_COMMAND, recent, open: open_file, said };

fn recent(source: &'static Source, limit: usize) -> Vec<AgentSession> {
    let projects = inside(&folder());
    // Subagents have folders of their own in there.
    let files = projects.flat_map(|project| inside(&project.join("chats")));
    read_latest(files, limit, |(used, path)| read(source, path, used))
}

/// It has a folder for each project.
pub(in crate::services) fn folder() -> PathBuf {
    let home = std::env::var_os("GEMINI_CLI_HOME").map_or_else(app_paths::home, PathBuf::from);
    home.join(".gemini/tmp")
}

fn read(source: &'static Source, path: PathBuf, used: SystemTime) -> Option<AgentSession> {
    let mut file = File::open(&path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = part(&mut file, 0, START)?;
    let end = part(&mut file, length.saturating_sub(END), END)?;
    let about = entries(&start).next()?;
    if text(&about, "kind").is_some_and(|kind| kind == "subagent") {
        return None;
    }
    let id = text(&about, "sessionId").filter(|id| is_id(id))?;
    let summary = entries(&end).rev().find_map(|entry| text(entry.get("$set").unwrap_or(&entry), "summary"));
    let request = || entries(&start).chain(entries(&end)).find_map(|entry| request(&entry));
    let title = title(&summary.or_else(request)?)?;
    // Conversations are only found again from the folder they were begun in.
    let directory = fs::read_to_string(path.parent()?.parent()?.join(".project_root")).ok()?.trim().to_string();
    let is_folder = Path::new(&directory).is_absolute() && Path::new(&directory).is_dir();
    is_folder.then_some(AgentSession { source, path, id, title, directory, branch: None, used })
}

fn said(entry: &Value) -> Vec<String> {
    request(entry).or_else(|| answer(entry)).into_iter().collect()
}

/// What Gemini said, if this entry is that.
pub(in crate::services) fn answer(entry: &Value) -> Option<String> {
    content(entry).filter(|_| text(entry, "type").as_deref() == Some("gemini"))
}

/// What the user asked, without commands and what Gemini CLI adds itself.
pub(in crate::services) fn request(entry: &Value) -> Option<String> {
    let request = content(entry).filter(|_| text(entry, "type").as_deref() == Some("user"))?;
    let is_own = !["/", "?", "<session_context>", "<hook_context>", "<state_snapshot>"]
        .iter()
        .any(|start| request.starts_with(start));
    is_own.then_some(request)
}

/// The text of a message as it was shown.
fn content(entry: &Value) -> Option<String> {
    let content = entry.get("displayContent").or_else(|| entry.get("content"))?;
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let parts = parts.iter().filter_map(|part| part.as_str().map(String::from).or_else(|| text(part, "text")));
            parts.collect::<Vec<_>>().join("\n")
        }
        _ => text(content, "text")?,
    };
    Some(text.trim().to_string()).filter(|text| !text.is_empty())
}

/// The file of the conversation in a running Gemini CLI. It doesn’t say which one that is, so it has to be the one in
/// this folder that was written to since then, and nobody else’s.
pub(super) fn conversation_in(process: i32) -> Option<PathBuf> {
    find_conversation(process, false)
}

/// The same, but nothing if another Gemini CLI that has quit by now could have written it.
pub(super) fn certain_conversation_in(process: i32) -> Option<PathBuf> {
    find_conversation(process, true)
}

fn find_conversation(process: i32, has_to_be_certain: bool) -> Option<PathBuf> {
    let own = processes::running(process)?;
    let directory = processes::folder(process)?;
    let is_here = |project: &PathBuf| {
        let root = fs::read_to_string(project.join(".project_root")).unwrap_or_default();
        fs::canonicalize(root.trim()).is_ok_and(|root| root == directory)
    };
    let written = |file: &Path| {
        let modified = file.metadata().ok()?.modified().ok()?;
        modified.duration_since(UNIX_EPOCH).ok()?.as_secs().try_into().ok()
    };
    let project = inside(&folder()).find(is_here)?;
    let mut files: Vec<(i64, PathBuf)> = inside(&project.join("chats"))
        .filter(|file| file.extension().is_some_and(|extension| extension == "jsonl"))
        .filter_map(|file| Some((written(&file)?, file)))
        .filter(|(written, _)| *written >= own.started)
        .collect();
    let mut others = processes::all().into_iter().filter_map(|process| {
        let other = processes::running(process).filter(|_| processes::folder(process).as_ref() == Some(&directory))?;
        let may_be = other.group != own.group && ["node", "bun", "gemini"].contains(&&*other.name);
        // Something else, such as a development server, can run on Node.js as well.
        let is_gemini = || {
            let arguments = processes::arguments(process).unwrap_or_default();
            arguments.iter().take(PROGRAM_ARGUMENTS).any(|argument| argument.contains("gemini"))
        };
        (may_be && is_gemini()).then_some(other.started)
    });
    if let Some(first) = others.next() {
        // Only the one that was begun right after the start, and before another one was started, is surely its own.
        let mut starts: Vec<_> = others.chain([first, own.started]).collect();
        starts.sort_unstable();
        let started_by = |file: &Path| {
            let begun = begun(file)?;
            starts.iter().rev().copied().find(|start| *start <= begun).filter(|start| begun < start + STARTING)
        };
        // Any of them can have gone on to one that was begun later, or taken up an older one.
        if starts.windows(2).any(|two| two[0] == two[1]) || files.iter().any(|(_, file)| started_by(file).is_none()) {
            return None;
        }
        files.retain(|(_, file)| started_by(file) == Some(own.started));
        return (files.len() == 1).then(|| files.remove(0).1);
    }
    if has_to_be_certain {
        let [(_, file)] = &files[..] else { return None };
        let is_begun_here = begun(file).is_some_and(|begun| (own.started..own.started + STARTING).contains(&begun));
        let is_resumed = || Some(id_in(file)? == resumed_id(&processes::arguments(process)?)?);
        if !is_begun_here && is_resumed() != Some(true) {
            return None;
        }
    }
    files.into_iter().max().map(|(_, file)| file)
}

/// The command that goes on with what the Gemini CLI with this process number is doing.
pub(super) fn continue_command(process: i32) -> Option<String> {
    Some(format!("{RESUME_COMMAND} {}", id_in(&conversation_in(process)?)?))
}

fn id_in(file: &Path) -> Option<String> {
    let start = part(&mut File::open(file).ok()?, 0, START)?;
    text(&entries(&start).next()?, "sessionId").filter(|id| is_id(id))
}

/// The conversation that Gemini CLI was started with. It can also be given a number or `latest`, which say less.
fn resumed_id(arguments: &[String]) -> Option<String> {
    let place = arguments.iter().position(|argument| argument == "--resume" || argument == "-r");
    let next = place.and_then(|place| arguments.get(place + 1)).map(String::as_str);
    let id = next.or_else(|| arguments.iter().find_map(|argument| argument.strip_prefix("--resume=")))?;
    is_id(id).then(|| id.into())
}

/// When a conversation was begun, in seconds since 1970.
fn begun(file: &Path) -> Option<i64> {
    let start = part(&mut File::open(file).ok()?, 0, START)?;
    timestamp::seconds(&text(&entries(&start).next()?, "startTime")?)
}

/// `None` if nothing tells how many tokens the conversation takes up.
pub(super) fn last_size(end: &str) -> Option<Option<u64>> {
    entries(end).rev().find_map(|entry| Some(Some(entry.get("tokens")?.get("total")?.as_u64()?)))
}

/// What Gemini CLI is doing and its task, which it only tells in the title of the window:
/// `computeTerminalTitle` in `packages/cli/src/utils/windowTitle.ts`.
pub fn state_in_title(title: &str) -> Option<(ProgramState, &str)> {
    let (sign, rest) = title.split_once("  ")?;
    // The folder comes last, in brackets, and may have some of its own.
    let rest = rest.trim_end();
    let state = rest.split_once(" (").map_or(rest, |(state, _)| state);
    let task = rest.strip_suffix(')').and_then(|rest| rest.rsplit_once(" (")).map_or(rest, |(task, _)| task);
    match (sign, state) {
        ("◇", "Ready") => Some((ProgramState::Idle, "")),
        ("✋", "Action Required") => Some((ProgramState::Blocked, "")),
        ("⏲" | "✦", "Working…") => Some((ProgramState::Working, "")),
        ("✦", _) => Some((ProgramState::Working, task)),
        _ => None,
    }
}
