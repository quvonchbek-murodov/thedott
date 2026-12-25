mod claude;
mod codex;
mod gemini;
mod opencode;
mod qwen;

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::bytes::Regex;

use crate::services::{LocalFileService, git_branch};

/// Tokens that agents used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_written: u64,
    pub cache_read: u64,
}

impl Tokens {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_written + self.cache_read
    }

    fn add(&mut self, other: Self) {
        self.input += other.input;
        self.output += other.output;
        self.cache_written += other.cache_written;
        self.cache_read += other.cache_read;
    }
}

/// What was used in a number of days, by agent, folder and model, the most first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub total: Tokens,
    pub agents: Vec<(String, Tokens)>,
    pub projects: Vec<(String, Tokens)>,
    pub models: Vec<(String, Tokens)>,
}

/// Knows where one agent writes down what it used. Another agent needs a file with one of these, and a place in
/// `SOURCES`.
struct Source {
    agent: &'static str,
    kept: Kept,
}

enum Kept {
    Files {
        /// Where its conversations are, also in folders further down.
        folders: fn() -> Vec<PathBuf>,
        /// Finds the answers in a conversation.
        read: fn(&Path, &AtomicBool, &mut Answers),
    },
    /// Finds the answers since a time, which is in seconds.
    Database(fn(i64, &AtomicBool, &mut Answers)),
}

const SOURCES: [Source; 5] = [claude::SOURCE, codex::SOURCE, gemini::SOURCE, opencode::SOURCE, qwen::SOURCE];

struct Answer {
    /// As the agents write it, in UTC.
    timestamp: String,
    directory: String,
    model: String,
    tokens: Tokens,
}

/// Answers by what tells them apart. Agents write some of them more than once: while they grow, and again in other files
/// when a conversation is continued or forked.
#[derive(Default)]
struct Answers(HashMap<String, Answer>);

impl Answers {
    fn add(&mut self, key: String, new: Answer) {
        match self.0.entry(key) {
            Entry::Vacant(entry) => drop(entry.insert(new)),
            Entry::Occupied(mut entry) => {
                let known = entry.get_mut();
                // A copy may have been cut off early, so the longest one is the final one.
                if new.tokens.output >= known.tokens.output {
                    known.tokens = new.tokens;
                    known.model = new.model;
                }
                // It belongs to where and when it was first given.
                if new.timestamp < known.timestamp {
                    known.timestamp = new.timestamp;
                    known.directory = new.directory;
                }
            }
        }
    }
}

/// Counts what coding agents used on this Mac today and on the days before, `days` in all. Blocks until done, and returns `None`
/// if it was cancelled.
pub fn count(days: i32, is_cancelled: &AtomicBool) -> Option<Usage> {
    let first = start_of_day(SystemTime::now(), days - 1)?;
    let (changed, start) = (UNIX_EPOCH + Duration::from_secs(first.try_into().ok()?), utc(first)?);
    let mut total = Tokens::default();
    let (mut agents, mut directories, mut models) = (HashMap::new(), HashMap::new(), HashMap::new());
    for source in SOURCES {
        let mut answers = Answers::default();
        match source.kept {
            Kept::Files { folders, read } => {
                let files = changed_since(changed, folders()).into_iter();
                files
                    .take_while(|_| !is_cancelled.load(Ordering::Relaxed))
                    .for_each(|file| read(&file, is_cancelled, &mut answers));
            }
            Kept::Database(read) => read(first, is_cancelled, &mut answers),
        }
        if is_cancelled.load(Ordering::Relaxed) {
            return None;
        }
        // Times that are written the same way sort like text.
        for answer in answers.0.into_values().filter(|answer| answer.timestamp >= start) {
            total.add(answer.tokens);
            agents.entry(source.agent.to_string()).or_insert_with(Tokens::default).add(answer.tokens);
            directories.entry(answer.directory).or_insert_with(Tokens::default).add(answer.tokens);
            models.entry(answer.model).or_insert_with(Tokens::default).add(answer.tokens);
        }
    }
    let mut projects = HashMap::new();
    for (directory, tokens) in directories {
        let project =
            git_branch::checkout(&LocalFileService, &directory).map_or(directory, |checkout| checkout.repository);
        projects.entry(project).or_insert_with(Tokens::default).add(tokens);
    }
    Some(Usage { total, agents: most_first(agents), projects: most_first(projects), models: most_first(models) })
}

fn most_first(parts: HashMap<String, Tokens>) -> Vec<(String, Tokens)> {
    let mut parts: Vec<_> = parts.into_iter().filter(|(_, tokens)| tokens.total() > 0).collect();
    parts
        .sort_by(|(name, one), (other_name, other)| other.total().cmp(&one.total()).then_with(|| name.cmp(other_name)));
    parts
}

/// The conversations with something new since then, the oldest first. Those of subagents are in folders further down.
fn changed_since(start: SystemTime, mut folders: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    while let Some(folder) = folders.pop() {
        for item in fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = item.path();
            if item.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(path);
            } else if path.extension().is_some_and(|extension| extension == "jsonl")
                && let Ok(changed) = item.metadata().and_then(|metadata| metadata.modified())
                && changed >= start
            {
                files.push((changed, path));
            }
        }
    }
    files.sort();
    files.into_iter().map(|(_, path)| path).collect()
}

/// Goes through the lines of a conversation that contain one of these words. Most lines are what the user and tools said,
/// and reading those as JSON takes long. Inside text the quotation marks would have backslashes.
fn each_line(path: &Path, words: &[&str], is_cancelled: &AtomicBool, mut look: impl FnMut(&[u8])) {
    let words = words.iter().map(|word| format!("\"{word}\"")).collect::<Vec<_>>().join("|");
    let (Ok(file), Ok(pattern)) = (File::open(path), Regex::new(&words)) else { return };
    let mut file = BufReader::with_capacity(256 * 1024, file);
    let mut line = Vec::new();
    while !is_cancelled.load(Ordering::Relaxed) {
        line.clear();
        if !file.read_until(b'\n', &mut line).is_ok_and(|length| length > 0) {
            return;
        }
        if pattern.is_match(&line) {
            look(&line);
        }
    }
}

/// When the day began on this Mac that was `days_ago`, in seconds. Days aren’t all equally long.
fn start_of_day(now: SystemTime, days_ago: i32) -> Option<i64> {
    let now: i64 = now.duration_since(UNIX_EPOCH).ok()?.as_secs().try_into().ok()?;
    // SAFETY: The pointers are to values that outlive the calls, and all zeros is a valid `tm`.
    unsafe {
        let mut day: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut day).is_null() {
            return None;
        }
        (day.tm_hour, day.tm_min, day.tm_sec) = (0, 0, 0);
        day.tm_mday -= days_ago;
        // Whether it was summer time then is to be found out.
        day.tm_isdst = -1;
        Some(libc::mktime(&mut day)).filter(|start| *start > 0)
    }
}

/// A time as the agents write it, up to the seconds.
fn utc(seconds: i64) -> Option<String> {
    // SAFETY: As above.
    let time = unsafe {
        let mut time: libc::tm = std::mem::zeroed();
        if libc::gmtime_r(&seconds, &mut time).is_null() {
            return None;
        }
        time
    };
    let (year, month) = (time.tm_year + 1900, time.tm_mon + 1);
    let (day, hour, minute, second) = (time.tm_mday, time.tm_hour, time.tm_min, time.tm_sec);
    Some(format!("{year}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}"))
}
