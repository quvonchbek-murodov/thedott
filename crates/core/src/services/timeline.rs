//! What was run when: the user’s commands in all terminals, and those of agents on servers.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::services::command_history::is_private;
use crate::services::lent_server::{self, LentEnd};
use crate::services::plain_text::without_disguises;
use crate::services::{app_paths, timestamp};

const KEPT: u64 = 30 * 24 * 60 * 60;
const LONGEST_COMMAND: usize = 10_000;
/// Only the end of a longer file is read and kept.
const LONGEST_FILE: u64 = 8 * 1024 * 1024;

/// A command of the user that has ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoneCommand {
    pub command: String,
    /// The server, as `user@address`, or empty for this Mac.
    pub place: String,
    pub directory: String,
    /// In seconds since 1970.
    pub started: u64,
    pub seconds: u64,
    pub exit_status: Option<i32>,
    /// Whether its terminal or connection ended before it did.
    #[serde(default)]
    pub is_cut_off: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum By {
    User { seconds: u64, exit_status: Option<i32>, is_cut_off: bool },
    Agent(LentEnd),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub command: String,
    /// The server, or empty for this Mac.
    pub place: String,
    /// Empty for agents, which say it in the command.
    pub directory: String,
    pub started: u64,
    pub by: By,
}

impl Entry {
    pub fn is_by_agent(&self) -> bool {
        matches!(self.by, By::Agent(_))
    }

    /// How it ended, and whether that deserves a look.
    pub fn result(&self) -> (String, bool) {
        let ended = |status: i32, seconds: u64| match (status, seconds) {
            (0, 0) => ("Done".into(), false),
            (0, seconds) => (format!("Done in {}", duration(seconds)), false),
            (status, 0) => (format!("Exit {status}"), true),
            (status, seconds) => (format!("Exit {status} after {}", duration(seconds)), true),
        };
        match self.by {
            By::User { is_cut_off: true, .. } => ("Ended with its terminal or connection".into(), true),
            By::User { seconds, exit_status: Some(status), .. } => ended(status, seconds),
            By::User { seconds: 0, .. } => ("Ended".into(), false),
            By::User { seconds, .. } => (format!("Ended after {}", duration(seconds)), false),
            By::Agent(LentEnd::Unknown) => ("Not finished".into(), false),
            By::Agent(LentEnd::Stopped) => ("Stopped waiting. It may still run there.".into(), true),
            By::Agent(LentEnd::Refused) => ("Not run, because it could change something".into(), true),
            By::Agent(LentEnd::NotAllowed) => ("Not run, because you didn’t allow it".into(), true),
            By::Agent(LentEnd::Unanswered) => ("Not run without your answer".into(), true),
            By::Agent(LentEnd::Exited { status, seconds }) => ended(status, seconds),
        }
    }
}

/// Adds a command, unless it seems to hold a password or key. Blocks briefly.
pub fn add(command: DoneCommand) -> io::Result<()> {
    if is_private(&command.command) {
        return Ok(());
    }
    let command = DoneCommand { command: command.command.chars().take(LONGEST_COMMAND).collect(), ..command };
    let mut line = serde_json::to_vec(&command)?;
    line.push(b'\n');
    let _guard = lock();
    fs::create_dir_all(app_paths::support())?;
    OpenOptions::new().create(true).append(true).mode(0o600).open(file())?.write_all(&line)
}

/// Everything of the last 30 days, the latest first. Blocks until read.
pub fn entries() -> Vec<Entry> {
    // What can be read is still of use.
    let (own, _) = read();
    let own = own.into_iter().map(|done| Entry {
        by: By::User { seconds: done.seconds, exit_status: done.exit_status, is_cut_off: done.is_cut_off },
        command: done.command,
        place: done.place,
        directory: done.directory,
        started: done.started,
    });
    let agents = lent_server::log().into_iter().map(|run| Entry {
        by: By::Agent(run.end),
        command: run.command,
        place: run.server,
        directory: String::new(),
        started: run.started,
    });
    // Of those in the same second, the one that ended later comes first.
    let mut entries: Vec<_> = own.rev().chain(agents).collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.started));
    entries
}

/// Drops what is too old. Blocks until done.
pub fn forget_old() -> io::Result<()> {
    let _guard = lock();
    if !file().exists() {
        return Ok(());
    }
    let (commands, result) = read();
    // Otherwise what couldn’t be read would be lost.
    result?;
    let mut lines = Vec::new();
    for command in commands {
        serde_json::to_writer(&mut lines, &command)?;
        lines.push(b'\n');
    }
    app_paths::replace_file(&file(), &lines)
}

/// Forgets the user’s commands. What agents did on servers stays.
pub fn clear() -> io::Result<()> {
    let _guard = lock();
    match fs::remove_file(file()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Writes entries down for a report, in the order given.
pub fn as_markdown<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> String {
    let mut text = String::from("# Timeline\n");
    let mut last = None;
    for entry in entries {
        let time = timestamp::system_time(entry.started);
        let Some((day, clock)) = time.and_then(|time| timestamp::full_day(time).zip(timestamp::exact_clock(time)))
        else {
            continue;
        };
        if last.as_ref() != Some(&day) {
            text.push_str(&format!("\n## {day}\n\n"));
            last = Some(day);
        }
        let place = if entry.place.is_empty() { "this Mac" } else { &entry.place };
        let folder =
            if entry.directory.is_empty() { String::new() } else { format!(", in {}", code(&entry.directory)) };
        let who = if entry.is_by_agent() { "An agent on" } else { "On" };
        let (result, _) = entry.result();
        text.push_str(&format!("- **{clock}** {who} {place}{folder}: {}. {result}\n", code(&entry.command)));
    }
    text
}

/// A command inside of a line.
fn code(command: &str) -> String {
    let command = without_disguises(&command.trim().replace('\n', " ⏎ "));
    let longest = command.split(|character| character != '`').map(str::len).max().unwrap_or_default();
    let fence = "`".repeat(longest + 1);
    // The spaces belong to the marks if the code itself starts or ends with one.
    let space = if command.starts_with('`') || command.ends_with('`') { " " } else { "" };
    format!("{fence}{space}{command}{space}{fence}")
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min {} s", seconds / 60, seconds % 60),
        _ => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
    }
}

/// The oldest first, and whether everything could be read.
fn read() -> (Vec<DoneCommand>, io::Result<()>) {
    let mut contents = Vec::new();
    let result = match fs::File::open(file()) {
        Ok(mut file) => {
            let start = file.metadata().map(|metadata| metadata.len().saturating_sub(LONGEST_FILE));
            let start = start.and_then(|start| file.seek(SeekFrom::Start(start)));
            start.and_then(|_| file.take(LONGEST_FILE).read_to_end(&mut contents)).map(|_| ())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    };
    let oldest = lent_server::now().saturating_sub(KEPT);
    let lines = contents.split(|byte| *byte == b'\n').filter_map(|line| serde_json::from_slice(line).ok());
    (lines.filter(|done: &DoneCommand| done.started >= oldest).collect(), result)
}

/// One at a time, so that nothing is added while the file is replaced.
fn lock() -> MutexGuard<'static, ()> {
    static FILE: Mutex<()> = Mutex::new(());
    FILE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn file() -> PathBuf {
    app_paths::support().join("timeline.jsonl")
}
