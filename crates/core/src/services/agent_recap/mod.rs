mod claude;
mod codex;
mod gemini;
mod messages;
mod opencode;
mod qwen;

use std::fmt::Write;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

pub use messages::{Found, Message, Messages, messages};

use self::messages::as_written;
use crate::models::file_item::file_name;
use crate::services::agent_sessions::{Conversation, RunningAgent, text};
use crate::services::app_paths;
use crate::services::plain_text::{cut, one_line, without_disguises};
use crate::services::timestamp::seconds;
use crate::services::{risky_commands, secrets};

/// How much is read at the end of a conversation, which can be very long.
const END: u64 = 32 * 1024 * 1024;
const TURNS: usize = 100;
/// How far back an answer is looked for that an agent writes down again.
const REWRITTEN: usize = 50;
/// How many letters of a text are kept. A log that was pasted can be much longer.
const LONGEST_TEXT: usize = 20_000;
const LONGEST_COMMAND: usize = 500;
const LONGEST_SCRIPT: usize = 10_000;
/// What another agent is told of the conversation. It is also given on a command line, which can’t be much longer.
const HANDED_REQUESTS: usize = 8;
const HANDED_FILES: usize = 30;
const HANDED_REQUEST: usize = 400;
const HANDED_ANSWER: usize = 1500;
/// What the agent itself is reminded of. These are the words of the user, so more of them are kept.
const REMINDED_REQUESTS: usize = 15;
const REMINDED_REQUEST: usize = 800;
const REMINDED_ANSWERS: usize = 20;
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// What was asked and done in a conversation with an agent, the oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recap {
    pub turns: Vec<Turn>,
    /// Whether there was more before the first turn.
    pub is_cut: bool,
}

/// A request and what came of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Turn {
    /// When it was asked, in the time of this Mac.
    pub time: Option<String>,
    /// Empty if there were only images.
    pub request: String,
    pub images: usize,
    /// The last thing the agent said.
    pub answer: String,
    /// The files that were edited or written, each once.
    pub files: Vec<String>,
    /// The commands that were run, in their order.
    pub commands: Vec<AgentCommand>,
    pub questions: Vec<Question>,
    pub is_interrupted: bool,
    /// Whether the agent only has a summary of it, because the conversation was compacted since.
    pub is_compacted: bool,
    /// Whether the user went back to before it, so that the agent doesn’t know of it.
    is_undone: bool,
    /// How long the agent worked, in seconds.
    seconds: i64,
    /// Whether it is a command of the agent’s program, many of which the agent never hears of.
    is_command: bool,
}

/// A command that the agent ran, without what seems to be a password or key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentCommand {
    /// Empty if the agent didn’t write it down.
    pub text: String,
    /// What it could have broken, if it looks like that.
    pub risk: Option<&'static str>,
}

/// Something the agent let the user choose.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Question {
    pub text: String,
    pub answer: Option<String>,
}

impl Turn {
    pub fn duration(&self) -> Option<String> {
        let minutes = self.seconds / 60;
        match self.seconds {
            ..1 => None,
            1..60 => Some(format!("{} s", self.seconds)),
            60..3600 => Some(format!("{minutes} min")),
            _ => Some(format!("{} h {} min", minutes / 60, minutes % 60)),
        }
    }

    fn add_file(&mut self, path: &str) {
        let file = without_disguises(&app_paths::abbreviate_home(path));
        if !self.files.contains(&file) {
            self.files.push(file);
        }
    }

    fn add_command(&mut self, command: Option<String>) {
        let command = command.unwrap_or_default();
        let script = without_documents(&command);
        // Scripts can be long, and it is only for a look.
        let risk = (script.len() <= LONGEST_SCRIPT).then(|| risky_commands::risk(&script)).flatten();
        // Hidden first, because half of a key isn’t recognized any more.
        let text = one_line(
            &secrets::hide_in_command(&cut(command.trim(), LONGEST_TEXT)).replace('\n', " ↵ "),
            LONGEST_COMMAND,
        );
        self.commands.push(AgentCommand { text, risk });
    }

    /// Whether nothing came of it, as far as the conversation tells.
    fn is_empty(&self) -> bool {
        self.answer.is_empty() && self.files.is_empty() && self.commands.is_empty() && self.questions.is_empty()
    }
}

impl Recap {
    /// The whole recap for another agent or a pull request.
    pub fn markdown(&self) -> String {
        let mut text = String::from("# Recap\n");
        if self.is_cut {
            text.push_str("\nEarlier requests are left out.\n");
        }
        for turn in &self.turns {
            // Writing to a string can’t fail.
            let _ = write!(text, "\n## {}\n", turn.time.as_deref().unwrap_or("Request"));
            if !turn.request.is_empty() {
                let _ = write!(text, "\n> {}\n", turn.request.replace('\n', "\n> "));
            }
            if !turn.answer.is_empty() {
                let _ = write!(text, "\n{}\n", turn.answer);
            }
            let files: Vec<_> = turn.files.iter().map(|file| format!("`{file}`")).collect();
            let details = [
                (turn.images > 0).then(|| format!("Images in the request: {}", turn.images)),
                (!files.is_empty()).then(|| format!("Files changed: {}", files.join(", "))),
                (!turn.commands.is_empty()).then(|| format!("Commands run: {}", turn.commands.len())),
                turn.duration().map(|duration| format!("Time: {duration}")),
                turn.is_interrupted.then(|| "Interrupted by the user".into()),
            ];
            let questions = turn.questions.iter().map(|question| match &question.answer {
                Some(answer) => format!("Asked: {} Answer: {answer}", question.text),
                None => format!("Asked: {}", question.text),
            });
            let risky = turn
                .commands
                .iter()
                .filter_map(|command| Some(format!("Risky command: {}. {}", in_code(&command.text), command.risk?)));
            let details: Vec<_> = questions.chain(details.into_iter().flatten()).chain(risky).collect();
            if !details.is_empty() {
                let _ = write!(text, "\n- {}\n", details.join("\n- "));
            }
        }
        text
    }

    /// A request to another agent to go on with the work, without anything that seems to be a password or key.
    pub fn handover(&self) -> String {
        let mut text = String::from("Go on with work that another agent began in this folder.");
        let requests: Vec<_> = self.turns.iter().filter(|turn| !turn.request.is_empty() && !turn.is_undone).collect();
        if !requests.is_empty() {
            text.push_str(" I asked it, the oldest request first:\n");
        }
        for turn in requests.iter().skip(requests.len().saturating_sub(HANDED_REQUESTS)) {
            // Writing to a string can’t fail.
            let _ = writeln!(text, "- {}", brief(&turn.request, HANDED_REQUEST));
        }
        if let Some(answer) = self.turns.iter().rev().map(|turn| &turn.answer).find(|answer| !answer.is_empty()) {
            let _ = write!(text, "\nThe last thing it said: {}\n", brief(answer, HANDED_ANSWER));
        }
        if let Some(files) = changed_files(self.turns.iter().rev()) {
            let _ = write!(text, "\nIt changed {files}.\n");
        }
        text.push_str("\nLook at the current state of the files first, then finish what is missing.");
        secrets::hide(&text)
    }

    /// What the user asked and decided before the conversation was compacted, in their own words, for the agent that may
    /// have forgotten it. `None` if there is nothing like that. Leaves out what seems to be a password or key.
    pub fn reminder(&self) -> Option<String> {
        let turns: Vec<_> = self.turns.iter().filter(|turn| turn.is_compacted && !turn.is_undone).collect();
        let requests: Vec<_> = turns
            .iter()
            .filter(|turn| !turn.request.is_empty() && !turn.is_command)
            .map(|turn| &turn.request)
            .collect();
        let questions = turns.iter().flat_map(|turn| &turn.questions);
        let decisions: Vec<_> =
            questions.filter_map(|question| Some((&question.text, question.answer.as_ref()?))).collect();
        if requests.is_empty() && decisions.is_empty() {
            return None;
        }
        let mut text = String::from("This conversation was compacted, so you may have lost details of it.");
        if !requests.is_empty() {
            text.push_str(" This is what I asked before, the oldest first. Where two differ, the later one counts:\n");
        }
        for request in requests.iter().skip(requests.len().saturating_sub(REMINDED_REQUESTS)) {
            // Writing to a string can’t fail.
            let _ = writeln!(text, "- {}", brief(request, REMINDED_REQUEST));
        }
        if !decisions.is_empty() {
            text.push_str("\nWhat I answered when you asked:\n");
        }
        for (question, answer) in decisions.iter().skip(decisions.len().saturating_sub(REMINDED_ANSWERS)) {
            let _ = writeln!(text, "- {} {}", brief(question, HANDED_REQUEST), brief(answer, HANDED_REQUEST));
        }
        if let Some(files) = changed_files(turns.iter().rev().copied()) {
            let _ = write!(text, "\nYou changed {files}.\n");
        }
        text.push_str("\nKeep to this, don’t do again what is done, and go on with what you were doing.");
        Some(secrets::hide(&text))
    }
}

/// The start of a text. Passwords go first, because half of a key isn’t recognized any more.
fn brief(text: &str, length: usize) -> String {
    one_line(&secrets::hide(text), length)
}

/// The names of the files that were changed, those of the first turns first.
fn changed_files<'a>(turns: impl Iterator<Item = &'a Turn>) -> Option<String> {
    let mut files: Vec<&str> = Vec::new();
    for file in turns.flat_map(|turn| &turn.files) {
        if !files.contains(&file.as_str()) {
            files.push(file);
        }
    }
    let more = if files.len() > HANDED_FILES { " and others" } else { "" };
    files.truncate(HANDED_FILES);
    (!files.is_empty()).then(|| format!("{}{more}", files.join(", ")))
}

/// What was said and done in an agent. Blocks until done, and has no turns if nothing was said yet or that isn’t known.
pub fn recap(agent: &RunningAgent, is_cancelled: &AtomicBool) -> Recap {
    let read = agent.conversation().and_then(|conversation| read(&conversation, false, is_cancelled));
    let mut recap = read.map(|builder| builder.recap).unwrap_or_default();
    recap.turns.retain(|turn| !turn.is_command || !turn.is_empty());
    recap
}

/// `None` if it was cancelled or can’t be read.
fn read(conversation: &Conversation, keeps_messages: bool, is_cancelled: &AtomicBool) -> Option<Builder> {
    let builder = Builder { keeps_messages, ..Builder::default() };
    match conversation {
        Conversation::Claude(path) => read_file(path, claude::ClaudeReader::default(), builder, is_cancelled),
        Conversation::Codex(path) => read_file(path, codex::CodexReader, builder, is_cancelled),
        Conversation::Gemini(path) => read_file(path, gemini::GeminiReader::default(), builder, is_cancelled),
        Conversation::OpenCode(place) => opencode::read(place, builder, is_cancelled),
        Conversation::Qwen(path) => read_file(path, qwen::QwenReader::default(), builder, is_cancelled),
    }
}

/// Understands the lines of one agent.
trait Reader {
    /// Adds what a line tells. The time is in seconds.
    fn add(&mut self, recap: &mut Builder, entry: &Value, time: Option<i64>);
}

fn read_file(path: &Path, mut reader: impl Reader, mut builder: Builder, is_cancelled: &AtomicBool) -> Option<Builder> {
    let mut file = File::open(path).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(END);
    file.seek(SeekFrom::Start(start)).ok()?;
    builder.recap.is_cut = start > 0;
    builder.is_start_missing = start > 0;
    for line in BufReader::with_capacity(256 * 1024, file.take(END)).split(b'\n') {
        if is_cancelled.load(Ordering::Relaxed) {
            return None;
        }
        // Agents hardly document the lines, so one that can’t be understood is left out.
        if let Ok(entry) = serde_json::from_slice(&line.ok()?) {
            reader.add(&mut builder, &entry, time(&entry));
        }
    }
    Some(builder)
}

/// When a line was written, in seconds.
fn time(entry: &Value) -> Option<i64> {
    seconds(&text(entry, "timestamp")?)
}

#[derive(Default)]
struct Builder {
    recap: Recap,
    /// Everything that was said, if it is wanted.
    messages: Vec<Message>,
    keeps_messages: bool,
    /// Whether there was more before what was read.
    is_start_missing: bool,
    /// When something last happened, in seconds.
    last: Option<i64>,
}

impl Builder {
    /// Begins a turn with a request as it was written.
    fn begin(&mut self, request: &str, turn: Turn, time: Option<i64>) {
        self.last = time;
        if self.keeps_messages {
            let (text, is_command) = (as_written(request), turn.is_command);
            self.messages.push(Message { is_request: true, text, time, id: None, is_command });
        }
        if self.recap.turns.len() == TURNS {
            self.recap.turns.remove(0);
            self.recap.is_cut = true;
        }
        self.recap.turns.push(Turn { time: time.and_then(local_time), request: clean(request), ..turn });
    }

    /// Takes the last thing the agent said. One with the same id is replaced.
    fn say(&mut self, answer: &str, id: Option<String>, time: Option<i64>) {
        if let Some(turn) = self.turn() {
            turn.answer = clean(answer);
        }
        if !self.keeps_messages {
            return;
        }
        let text = as_written(answer);
        let answers = self.messages.iter_mut().rev().take(REWRITTEN).take_while(|message| !message.is_request);
        match answers.filter(|_| id.is_some()).find(|message| message.id == id) {
            Some(message) => message.text = text,
            None => self.messages.push(Message { is_request: false, text, time, id, is_command: false }),
        }
    }

    /// Adds another part to the last thing the agent said.
    fn say_more(&mut self, part: &str) {
        if let Some(turn) = self.turn() {
            turn.answer = format!("{}\n\n{}", turn.answer, clean(part));
        }
        if let Some(message) = self.messages.last_mut() {
            message.text.push_str("\n\n");
            message.text.push_str(&as_written(part));
        }
    }

    /// Adds the error that ended the turn, such as a usage limit, to what the agent said before.
    fn stop(&mut self, error: &str, time: Option<i64>) {
        let error = format!("Stopped: {error}");
        if self.turn().is_some_and(|turn| !turn.answer.is_empty()) {
            self.say_more(&error);
        } else {
            self.say(&error, None, time);
        }
    }

    /// Forgets what was said in the last turns, which the user has undone. What they changed may still be there.
    fn take_back(&mut self, count: usize) {
        let turns = self.recap.turns.iter_mut().rev().filter(|turn| !turn.is_undone);
        turns.take(count).for_each(|turn| turn.is_undone = true);
        let Some(others) = count.checked_sub(1) else { return };
        let mut requests = self.messages.iter().enumerate().rev().filter(|(_, message)| message.is_request);
        let place = requests.nth(others).map_or(0, |(place, _)| place);
        self.messages.truncate(place);
    }

    /// Marks the last turns, because the user went back to before them. What they changed may still be there.
    fn undo(&mut self, count: usize) {
        self.recap.turns.iter_mut().rev().take(count).for_each(|turn| turn.is_undone = true);
    }

    /// Forgets everything, also what was said before the first turn that was read.
    fn forget(&mut self) {
        self.recap.turns.clear();
        self.messages.clear();
    }

    /// From here on, the agent only has a summary of what was before.
    fn compact(&mut self) {
        self.recap.turns.iter_mut().for_each(|turn| turn.is_compacted = true);
    }

    fn turn(&mut self) -> Option<&mut Turn> {
        self.recap.turns.last_mut()
    }

    /// Counts the time since something last happened.
    fn work(&mut self, time: Option<i64>) {
        let (Some(time), Some(turn)) = (time, self.recap.turns.last_mut()) else { return };
        // Tools that ran side by side are not always written down in order.
        turn.seconds += (time - self.last.unwrap_or(time)).max(0);
        self.last = self.last.max(Some(time));
    }

    /// Leaves out the time since something last happened.
    fn pause(&mut self, time: Option<i64>) {
        self.last = time.or(self.last);
    }
}

/// A script without the texts that it writes or hands over (`<<EOF`), which aren’t commands, unless a shell gets them.
fn without_documents(script: &str) -> String {
    let mut lines = script.lines();
    let mut kept = Vec::new();
    while let Some(line) = lines.next() {
        kept.push(line);
        // `<<<` is followed by the text itself.
        let mark = line.split_once("<<").map(|(_, rest)| rest).filter(|rest| !rest.starts_with('<'));
        let mark = mark.map_or("", |rest| rest.trim_start_matches(['-', '~', ' ', '\\', '\'', '"']));
        let mark = mark.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or_default();
        // Without an end it was something else, such as a search for `<<`.
        let runs_it = || {
            line.split([' ', '|', ';', '&', '(']).any(|word| {
                let name = file_name(word);
                name == "ssh" || risky_commands::SHELLS.contains(&name)
            })
        };
        if !mark.is_empty() && !runs_it() && lines.clone().any(|line| line.trim() == mark) {
            lines.find(|line| line.trim() == mark);
        }
    }
    kept.join("\n")
}

/// As code in Markdown, also if there are backquotes inside.
fn in_code(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let (fence, space) = ("`".repeat(longest + 1), if longest > 0 { " " } else { "" });
    format!("{fence}{space}{text}{space}{fence}")
}

/// Plain text in lines, without anything that can’t be seen.
fn clean(text: &str) -> String {
    let mut letters = text.trim().chars();
    let kept: String = letters.by_ref().take(LONGEST_TEXT).collect();
    let lines: Vec<_> = kept.lines().map(|line| without_disguises(&line.replace('\t', "    "))).collect();
    let end = if letters.next().is_some() { "…" } else { "" };
    format!("{}{end}", lines.join("\n").trim())
}

fn local_time(seconds: i64) -> Option<String> {
    // SAFETY: All zeros is a valid `tm`, and the pointers are to values that outlive the call.
    let time = unsafe {
        let mut time: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut time).is_null() {
            return None;
        }
        time
    };
    let month = MONTHS.get(usize::try_from(time.tm_mon).ok()?)?;
    Some(format!("{} {month}, {:02}:{:02}", time.tm_mday, time.tm_hour, time.tm_min))
}
