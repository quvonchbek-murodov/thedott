pub mod background;
mod claude;
pub(super) mod codex;
pub mod context;
mod copilot;
pub(super) mod gemini;
pub mod limits;
pub(super) mod opencode;
pub(super) mod qwen;
pub mod retention;
pub mod turns;

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use regex::bytes::{Regex, RegexBuilder};
use serde_json::Value;

use crate::services::plain_text::{cut, without_disguises};
use context::ContextSize;

pub(super) use claude::folder as claude_folder;
pub(super) use gemini::{folder as gemini_folder, state_in_title as gemini_state};
pub(super) use qwen::{
    folder as qwen_folder, state_in_title as qwen_state, task_in_title as qwen_task, tokens as qwen_tokens,
};

/// How much is read at the end of a conversation, which can be very long.
const END: u64 = 256 * 1024;
/// A picture that was pasted can fill much more than the usual end of a conversation.
const LONG_END: u64 = 16 * 1024 * 1024;
const LONGEST_TITLE: usize = 200;
/// How many letters are shown before what was looked for.
const LETTERS_BEFORE: usize = 24;

/// Knows how one agent keeps its conversations. Another agent needs a file with one of these, and a place in `SOURCES`.
struct Source {
    agent: &'static str,
    /// Goes before the id of a conversation to continue it.
    resume_command: &'static str,
    /// The conversations that were used last, the latest first, at most this many.
    recent: fn(&'static Source, usize) -> Vec<AgentSession>,
    /// The lines with everything that was said.
    open: fn(&AgentSession) -> Option<Box<dyn Read>>,
    /// What the user or the agent wrote in a line, without what tools were asked and returned.
    said: fn(&Value) -> Vec<String>,
}

const SOURCES: [&Source; 6] =
    [&claude::SOURCE, &codex::SOURCE, &copilot::SOURCE, &gemini::SOURCE, &opencode::SOURCE, &qwen::SOURCE];

/// A conversation with an agent on this Mac that can be continued.
#[derive(Clone)]
pub struct AgentSession {
    source: &'static Source,
    /// Where it is kept, which can be the same for several.
    path: PathBuf,
    id: String,
    pub title: String,
    pub directory: String,
    pub branch: Option<String>,
    pub used: SystemTime,
}

impl AgentSession {
    pub fn agent(&self) -> &'static str {
        self.source.agent
    }

    /// The command that continues the conversation.
    pub fn resume_command(&self) -> String {
        let command = self.source.resume_command;
        let space = if command.ends_with('=') { "" } else { " " };
        format!("{command}{space}{}", self.id)
    }

    /// The first thing said in the conversation that contains every word, with a few words around it.
    pub fn find_said(&self, words: &[String]) -> Option<String> {
        let longest = words.iter().max_by_key(|word| word.len())?;
        // Most lines are what tools returned, and reading those as JSON takes long.
        let written = serde_json::to_string(longest).ok()?;
        let line_pattern = pattern(written.trim_matches('"'))?;
        let pattern = pattern(longest)?;
        let lines = BufReader::new((self.source.open)(self)?).split(b'\n').map_while(Result::ok);
        let mut lines = lines.filter(|line| line_pattern.is_match(line));
        lines.find_map(|line| {
            let entry: Value = serde_json::from_slice(&line).ok()?;
            (self.source.said)(&entry).into_iter().find_map(|text| excerpt(&text, words, &pattern))
        })
    }
}

/// The conversations that were used last, the latest first. The agents hardly document how they keep them, so one that
/// can’t be understood is left out.
pub fn recent(limit: usize) -> Vec<AgentSession> {
    let mut sessions: Vec<_> = SOURCES.iter().flat_map(|source| (source.recent)(source, limit)).collect();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.used));
    sessions.truncate(limit);
    sessions
}

/// An agent that runs in a terminal on this Mac.
#[derive(Clone, Debug)]
pub struct RunningAgent {
    /// What it is started with, such as `codex`. `None` if it isn’t one that is known.
    pub command: Option<&'static str>,
    pub process: i32,
    /// The command with which it says it can be continued, if it does.
    pub resume_arguments: Vec<String>,
    /// The title that it gives the window.
    pub title: String,
}

/// Where a conversation is kept that is going on.
pub(super) enum Conversation {
    Claude(PathBuf),
    Codex(PathBuf),
    Gemini(PathBuf),
    OpenCode(opencode::Place),
    Qwen(PathBuf),
}

impl RunningAgent {
    /// The command that goes on with the very same conversation, if it can be told which one it is.
    pub fn continue_command(&self) -> Option<String> {
        match self.command? {
            "claude" => claude::continue_command(self.process),
            "gemini" => gemini::continue_command(self.process),
            "opencode" => opencode::continue_command(self.process, &self.title),
            "qwen" => qwen::continue_command(self.process),
            _ => None,
        }
    }

    /// How many tokens the conversation takes up, or `None` if that isn’t known, as after it was compacted and until
    /// the agent answers again.
    pub fn context_size(&self) -> Option<ContextSize> {
        let conversation = self.conversation()?;
        let path = match &conversation {
            Conversation::OpenCode(place) => return place.size().map(ContextSize::from),
            Conversation::Claude(path)
            | Conversation::Codex(path)
            | Conversation::Gemini(path)
            | Conversation::Qwen(path) => path,
        };
        let last_size = |end: String| match conversation {
            Conversation::Claude(_) => Some(claude::last_size(&end)?.map(|tokens| context::in_claude(path, tokens))),
            Conversation::Codex(_) => codex::last_size(&end),
            Conversation::Gemini(_) => Some(gemini::last_size(&end)?.map(ContextSize::from)),
            Conversation::OpenCode(_) => None,
            Conversation::Qwen(_) => Some(qwen::last_size(&end)?.map(ContextSize::from)),
        };
        let mut file = File::open(path).ok()?;
        let length = file.metadata().ok()?.len();
        let mut ends = [END, LONG_END].into_iter();
        ends.find_map(|end| last_size(part(&mut file, length.saturating_sub(end), end)?)).flatten()
    }

    /// The conversation, if it is beyond doubt which one it is.
    pub(super) fn certain_conversation(&self) -> Option<Conversation> {
        match self.command {
            Some("gemini") => gemini::certain_conversation_in(self.process).map(Conversation::Gemini),
            _ => self.conversation(),
        }
    }

    pub(super) fn conversation(&self) -> Option<Conversation> {
        match self.command {
            Some("gemini") => return gemini::conversation_in(self.process).map(Conversation::Gemini),
            Some("opencode") => {
                return opencode::conversation_in(self.process, &self.title).map(Conversation::OpenCode);
            }
            Some("qwen") => return qwen::conversation_in(self.process).map(Conversation::Qwen),
            _ => {}
        }
        let claude = claude::conversation_in(self.process).map(Conversation::Claude);
        claude.or_else(|| codex::conversation(&self.resume_arguments, usize::MAX).map(Conversation::Codex))
    }
}

fn open_file(session: &AgentSession) -> Option<Box<dyn Read>> {
    Some(Box::new(File::open(&session.path).ok()?))
}

/// Reads the files that were changed last until there are enough conversations.
fn read_latest(
    files: impl Iterator<Item = PathBuf>,
    limit: usize,
    read: impl FnMut((SystemTime, PathBuf)) -> Option<AgentSession>,
) -> Vec<AgentSession> {
    let mut files: Vec<_> = files
        .filter(|file| file.extension().is_some_and(|extension| extension == "jsonl"))
        .filter_map(|file| Some((file.metadata().ok()?.modified().ok()?, file)))
        .collect();
    files.sort_by(|one, other| other.cmp(one));
    files.into_iter().filter_map(read).take(limit).collect()
}

/// What is in a folder, or nothing if it can’t be read.
fn inside(folder: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path())
}

/// A title in one line, or `None` if there is nothing in it.
fn title(text: &str) -> Option<String> {
    let line = without_disguises(&text.split_whitespace().collect::<Vec<_>>().join(" "));
    let title: String = line.chars().take(LONGEST_TITLE).collect();
    (!title.is_empty()).then_some(title)
}

pub(super) fn pattern(word: &str) -> Option<Regex> {
    RegexBuilder::new(&regex::escape(word)).case_insensitive(true).build().ok()
}

/// The part of a text around what was looked for, if every word is in there. `pattern` finds one of them.
pub(super) fn excerpt(text: &str, words: &[String], pattern: &Regex) -> Option<String> {
    let lowercase = text.to_lowercase();
    words.iter().all(|word| lowercase.contains(word)).then(|| around(text, pattern))
}

fn around(text: &str, pattern: &Regex) -> String {
    let place = pattern.find(text.as_bytes()).map_or(0, |found| found.start());
    let before = text[..text.floor_char_boundary(place)].char_indices().rev().take(LETTERS_BEFORE).last();
    let start = before.map_or(0, |(index, _)| index);
    // A long log can follow, of which only the start is shown.
    let shown = title(&cut(&text[start..], 4 * LONGEST_TITLE)).unwrap_or_default();
    if start == 0 { shown } else { format!("…{shown}") }
}

/// An id becomes part of a command, so it has to be one.
fn is_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

fn part(file: &mut File, from: u64, length: u64) -> Option<String> {
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut contents = Vec::new();
    file.take(length).read_to_end(&mut contents).ok()?;
    Some(String::from_utf8_lossy(&contents).into_owned())
}

/// Lines that were cut off are left out, because they can’t be read.
fn entries(part: &str) -> impl DoubleEndedIterator<Item = Value> {
    part.lines().filter_map(|line| serde_json::from_str(line).ok())
}

pub(super) fn text(entry: &Value, key: &str) -> Option<String> {
    entry.get(key)?.as_str().filter(|text| !text.trim().is_empty()).map(String::from)
}
