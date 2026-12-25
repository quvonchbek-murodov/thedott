use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

/// In rising order, so that levels can be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Debug,
    Info,
    Warning,
    Error,
}

/// One message of a log, with the lines below that belong to it, such as a stack trace.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    /// The first line as it was printed. Very long lines are cut off.
    pub text: String,
    /// What a tool that joins several logs put before the line, such as the container.
    pub source: Option<String>,
    /// Only the time of day, as it was written.
    pub time: Option<String>,
    pub level: Option<Level>,
    pub message: String,
    pub fields: Vec<(String, String)>,
    pub more: Vec<String>,
}

/// Messages that only differ in numbers and names.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    /// The one to show for all, by its place in the log.
    pub example: usize,
    pub count: usize,
}

const TIME_KEYS: [&str; 6] = ["time", "ts", "timestamp", "@timestamp", "datetime", "t"];
const LEVEL_KEYS: [&str; 6] = ["level", "severity", "lvl", "loglevel", "log.level", "levelname"];
const MESSAGE_KEYS: [&str; 5] = ["msg", "message", "event", "log", "text"];
/// A level stands near the start of a line. Later the word is part of the message.
const LEVEL_WORDS: usize = 6;
/// So that a summary stays short enough to be read, by people and by agents.
const SUMMARY_GROUPS: usize = 40;
const SUMMARY_MORE: usize = 25;
/// Longer lines are hardly read, and slow to show.
const LONGEST_LINE: usize = 2000;

static SOURCE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:\[((?:pod|container)/[^\]]+)\]|([\w./-]+)\s+\|) ?(.*)$"));
/// The container on a server, behind the name of the server, when the logs of several servers are followed together.
static INNER_SOURCE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:\[((?:pod|container)/[^\]]+)\]|([\w./-]+[-_]\d+)\s+\|) ?(.*)$"));
static TIME: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"^\[?(?:\d{4}[-/]\d\d[-/]\d\d[T ]|[A-Z][a-z]{2} [ \d]\d )?(\d\d:\d\d:\d\d(?:[.,]\d{1,3})?)\d*(?:Z| ?[+-]\d\d:?\d\d)?\]?\s*(.*)$",
    )
});
/// How Kubernetes and other Go programs write: `E1224 13:05:01.123456       1 controller.go:12] message`.
static KLOG: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^([IWEF])\d{4} (\d\d:\d\d:\d\d(?:\.\d{1,3})?)\d*\s+\d+ ([^\]\s]+)\] (.*)$"));
static PAIR: LazyLock<Regex> = LazyLock::new(|| pattern(r#"([A-Za-z_][\w.-]*)=("(?:[^"\\]|\\.)*"|[^\s"]*)"#));
static HTTP_STATUS: LazyLock<Regex> = LazyLock::new(|| pattern(r#"HTTP/[\d.]+" (\d)\d\d\b"#));
static VARYING: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"\b[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\b|\b0x[0-9a-fA-F]+\b|\b[0-9a-f]{12,}\b|\d+(?:[.:]\d+)*",
    )
});

fn pattern(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is fixed")
}

/// What a program prints about where it failed.
#[derive(Clone, Copy, PartialEq)]
enum Trace {
    Python,
    Go,
}

/// Understands JSON, `key=value` pairs, and the usual plain formats. Other text becomes messages without a level.
pub fn read(text: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    // The place of the last entry of each source, because their lines can be mixed, and the trace in it.
    let mut latest: HashMap<Option<String>, (usize, Option<Trace>)> = HashMap::new();
    for line in text.lines().map(str::trim_end).filter(|line| !line.trim().is_empty()) {
        let entry = read_line(line);
        if entry.source.is_some() && entry.message.trim().is_empty() {
            continue;
        }
        let begun = if entry.message.starts_with("Traceback ") {
            Some(Trace::Python)
        } else {
            entry.message.starts_with("goroutine ").then_some(Trace::Go)
        };
        match latest.get_mut(&entry.source) {
            Some((index, trace)) if belongs_to(&entry, &entries[*index], *trace) => {
                entries[*index].more.push(entry.text);
                *trace = begun.or(*trace);
            }
            _ => {
                latest.insert(entry.source.clone(), (entries.len(), begun));
                entries.push(entry);
            }
        }
    }
    entries
}

fn belongs_to(entry: &Entry, last: &Entry, trace: Option<Trace>) -> bool {
    let has_own_start = entry.level.is_some_and(|_| !is_trace(&entry.message)) || entry.time.is_some();
    let is_log = last.level.is_some() || last.time.is_some();
    if has_own_start || !is_log {
        return false;
    }
    let is_indented = entry.message.starts_with([' ', '\t', '}', ')']);
    let fits_trace = match trace {
        // The error itself comes after a Python trace, without a space before it.
        Some(Trace::Python) => {
            last.more.last().is_some_and(|line| split_source(line).1.starts_with(char::is_whitespace))
        }
        // Go doesn’t indent the names of functions.
        Some(Trace::Go) => true,
        None => false,
    };
    is_indented || is_trace(&entry.message) || fits_trace
}

/// Whether a line starts what a program prints about where it failed.
fn is_trace(message: &str) -> bool {
    ["Traceback ", "Caused by:", "goroutine ", "stack backtrace:"].iter().any(|start| message.starts_with(start))
}

fn read_line(line: &str) -> Entry {
    let mut entry = understand(line);
    entry.text = shortened(line.into());
    entry.message = shortened(entry.message);
    for (_, value) in &mut entry.fields {
        *value = shortened(std::mem::take(value));
    }
    entry
}

fn shortened(mut text: String) -> String {
    if let Some((end, _)) = text.char_indices().nth(LONGEST_LINE) {
        text.truncate(end);
        text.push('…');
    }
    text
}

/// Takes off what a tool that joins several logs put before the line.
fn split_source(line: &str) -> (Option<String>, &str) {
    let split = |pattern: &Regex, line| {
        let (_, [source, rest]) = pattern.captures(line)?.extract();
        Some((source, rest))
    };
    let Some((source, rest)) = split(&SOURCE, line) else { return (None, line) };
    match split(&INNER_SOURCE, rest) {
        Some((inner, rest)) => (Some(format!("{source} {inner}")), rest),
        None => (Some(source.into()), rest),
    }
}

fn understand(line: &str) -> Entry {
    let mut entry = Entry::default();
    let mut rest;
    (entry.source, rest) = split_source(line);
    if let Some(parts) = KLOG.captures(rest) {
        entry.level = Some(match &parts[1] {
            "I" => Level::Info,
            "W" => Level::Warning,
            _ => Level::Error,
        });
        entry.time = Some(parts[2].into());
        entry.fields.push(("source".into(), parts[3].into()));
        entry.message = parts[4].into();
        return entry;
    }
    if let Some(parts) = TIME.captures(rest) {
        entry.time = Some(parts[1].into());
        rest = parts.get(2).map_or("", |rest| rest.as_str());
    }
    let is_structured = read_json(rest, &mut entry) || read_pairs(rest, &mut entry);
    if !is_structured {
        entry.message = rest.into();
        entry.level = level_of_text(rest);
    }
    if entry.message.is_empty() {
        entry.message = rest.into();
    }
    entry
}

fn read_json(text: &str, entry: &mut Entry) -> bool {
    if !text.starts_with('{') {
        return false;
    }
    let Ok(Value::Object(object)) = serde_json::from_str(text) else { return false };
    for (key, value) in object {
        let value = match value {
            Value::String(text) => text,
            Value::Null => continue,
            other => other.to_string(),
        };
        set(entry, key, value);
    }
    true
}

fn read_pairs(text: &str, entry: &mut Entry) -> bool {
    let starts_with_pair = PAIR.find(text).is_some_and(|pair| pair.start() == 0);
    let has_level = PAIR.captures_iter(text).any(|pair| LEVEL_KEYS.contains(&&pair[1]));
    if !has_level && !(starts_with_pair && PAIR.find_iter(text).count() > 1) {
        return false;
    }
    for pair in PAIR.captures_iter(text) {
        // What is in quotes is written like in JSON.
        let value = serde_json::from_str(&pair[2]).ok().and_then(|value| match value {
            Value::String(text) => Some(text),
            _ => None,
        });
        set(entry, pair[1].into(), value.unwrap_or_else(|| pair[2].trim_matches('"').into()));
    }
    true
}

fn set(entry: &mut Entry, key: String, value: String) {
    let name = key.to_ascii_lowercase();
    let is = |keys: &[&str]| keys.contains(&name.as_str());
    if entry.level.is_none() && is(&LEVEL_KEYS) {
        entry.level = level_named(&value);
        if entry.level.is_some() {
            return;
        }
    } else if entry.time.is_none() && is(&TIME_KEYS) {
        entry.time = time_of_day(&value);
        if entry.time.is_some() {
            return;
        }
    } else if entry.message.is_empty() && is(&MESSAGE_KEYS) {
        entry.message = value;
        return;
    }
    entry.fields.push((key, value));
}

fn time_of_day(value: &str) -> Option<String> {
    if let Some(parts) = TIME.captures(value) {
        return Some(parts[1].into());
    }
    let seconds: f64 = value.parse().ok()?;
    // Many libraries count in smaller units since 1970.
    let seconds = match seconds {
        seconds if seconds > 1e17 => seconds / 1e9,
        seconds if seconds > 1e14 => seconds / 1e6,
        seconds if seconds > 1e11 => seconds / 1e3,
        seconds if seconds > 1e8 => seconds,
        _ => return None,
    };
    let second = seconds as u64 % 86_400;
    Some(format!("{:02}:{:02}:{:02}", second / 3600, second / 60 % 60, second % 60))
}

fn level_named(name: &str) -> Option<Level> {
    // Pino and Bunyan write numbers.
    if let Ok(number) = name.parse::<u32>() {
        return match number {
            10..30 => Some(Level::Debug),
            30..40 => Some(Level::Info),
            40..50 => Some(Level::Warning),
            50..=60 => Some(Level::Error),
            _ => None,
        };
    }
    match name.to_ascii_lowercase().as_str() {
        "trace" | "debug" | "verbose" | "dbg" => Some(Level::Debug),
        "info" | "information" | "notice" | "inf" | "default" => Some(Level::Info),
        "warn" | "warning" | "wrn" => Some(Level::Warning),
        "error" | "err" | "fatal" | "critical" | "crit" | "panic" | "severe" | "alert" | "emerg" | "emergency"
        | "ftl" | "dpanic" => Some(Level::Error),
        _ => None,
    }
}

fn level_of_text(text: &str) -> Option<Level> {
    if text.starts_with("panic: ") || text.starts_with("Traceback ") {
        return Some(Level::Error);
    }
    if let Some(status) = HTTP_STATUS.captures(text) {
        return Some(match &status[1] {
            "5" => Level::Error,
            "4" => Level::Warning,
            _ => Level::Info,
        });
    }
    text.split_whitespace().take(LEVEL_WORDS).find_map(|word| {
        let name = word.trim_matches(|character: char| !character.is_alphanumeric());
        // In small letters it is often only part of a sentence.
        let is_marked =
            word.starts_with('[') || word.ends_with(':') || !name.contains(|c: char| c.is_ascii_lowercase());
        let name = name.split('[').next().unwrap_or_default();
        (is_marked && name.len() > 2 && !name.starts_with(|c: char| c.is_ascii_digit())).then(|| level_named(name))?
    })
}

impl Entry {
    /// The message without what usually differs from one time to the next.
    pub fn shape(&self) -> String {
        VARYING.replace_all(&self.message, "#").into_owned()
    }

    /// Whether all words are in the entry. A word with a minus before it must not be. The words are in small letters.
    pub fn matches(&self, words: &[&str]) -> bool {
        if words.is_empty() {
            return true;
        }
        let text = std::iter::once(&self.text).chain(&self.more).map(|line| line.to_lowercase()).collect::<Vec<_>>();
        let has = |word: &str| text.iter().any(|line| line.contains(word));
        words.iter().all(|word| match word.strip_prefix('-') {
            Some(unwanted) if !unwanted.is_empty() => !has(unwanted),
            _ => has(word),
        })
    }
}

/// Puts messages together that say the same, the most frequent first.
pub fn groups(entries: &[Entry], chosen: impl Iterator<Item = usize>) -> Vec<Group> {
    let mut groups: HashMap<(Option<Level>, String), Group> = HashMap::new();
    for index in chosen {
        let entry = &entries[index];
        let group = groups.entry((entry.level, entry.shape())).or_insert(Group { example: index, count: 0 });
        // One that says where it failed is worth more than a later one that doesn’t.
        if !entry.more.is_empty() || entries[group.example].more.is_empty() {
            group.example = index;
        }
        group.count += 1;
    }
    let mut groups: Vec<_> = groups.into_values().collect();
    groups.sort_by_key(|group| (std::cmp::Reverse(group.count), group.example));
    groups
}

/// A log as short text for an agent: each kind of message once, with how often it came.
pub fn summary(command: &str, entries: &[Entry], chosen: &[usize]) -> String {
    let groups = groups(entries, chosen.iter().copied());
    let mut lines = vec![format!("$ {command}")];
    for group in groups.iter().take(SUMMARY_GROUPS) {
        let entry = &entries[group.example];
        let count = if group.count > 1 { format!("{}× ", group.count) } else { String::new() };
        lines.push(format!("{count}{}", entry.text));
        lines.extend(entry.more.iter().take(SUMMARY_MORE).cloned());
        if entry.more.len() > SUMMARY_MORE {
            lines.push(format!("… {} lines left out", entry.more.len() - SUMMARY_MORE));
        }
    }
    let left_out = groups.len().saturating_sub(SUMMARY_GROUPS);
    let note = if left_out > 0 { format!(" {left_out} rarer kinds are left out.") } else { String::new() };
    let count = chosen.len();
    format!("```\n{}\n```\n{count} messages. Similar ones are shown once, with their number.{note}\n", lines.join("\n"))
}
