use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::codex::is_type;
use super::{Conversation, RunningAgent, claude, codex, context, entries, inside, part, text};
use crate::services::{app_paths, timestamp};

/// Lets Claude Code read a folder with a mod of ours for as long as it runs, without any change to its settings.
/// <https://code.claude.com/docs/en/env-vars>
pub(in crate::services) const CLAUDE_VARIABLE: &str = "CLAUDE_CODE_PLUGIN_DIRS";
const CLAUDE_MANIFEST: &str = include_str!("../../../shell/claude-limits/plugin.json");
const CLAUDE_HOOKS: &str = include_str!("../../../shell/claude-limits/hooks.json");
const CLAUDE_MOD: &str = include_str!("../../../shell/claude-limits/limits.js");
/// With the first of these, Claude Code refuses to start if there is such a folder. The others keep the mod out or
/// can set the first.
const CLAUDE_BARRIERS: [&str; 4] =
    ["disableSideloadFlags", "allowManagedModsOnly", "allowManagedHooksOnly", "policyHelper"];
/// Far more than Claude Code and the mod write.
pub(super) const LONGEST_FILE: u64 = 64 * 1024;

/// How many days with conversations of Codex are searched, and how many of the files that were changed last.
const CODEX_DAYS: usize = 30;
const CODEX_FILES: usize = 4;
/// How much is read at the end of each, which happens again and again while an agent works.
const CODEX_END: u64 = 1024 * 1024;

/// The clock of this Mac can differ from that of the service.
const CLOCK_ERROR: Duration = Duration::from_secs(60 * 60);

/// How much is used of what the plan allows in a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    /// How long the time is.
    minutes: u64,
    pub percent: u16,
    resets: SystemTime,
}

impl Limit {
    /// `resets` is in seconds since 1970.
    fn new(minutes: u64, percent: f64, resets: i64) -> Option<Self> {
        // Codex has written 299 and 10079.
        let minutes = if minutes % 60 == 59 { minutes.checked_add(1)? } else { minutes };
        let resets = UNIX_EPOCH.checked_add(Duration::from_secs(resets.try_into().ok()?))?;
        let latest = SystemTime::now().checked_add(Duration::from_secs(minutes.checked_mul(60)?) + CLOCK_ERROR)?;
        let is_valid = minutes > 0 && (0.0..=999.0).contains(&percent) && resets <= latest;
        is_valid.then_some(Self { minutes, percent: percent.round() as u16, resets })
    }

    /// What was used no longer counts once the time has passed.
    pub fn is_current(&self) -> bool {
        self.resets > SystemTime::now()
    }

    /// Whether the agent can’t go on until the reset.
    pub fn is_used_up(&self) -> bool {
        self.percent >= 100
    }

    /// The time it is for, such as `5 h` or `7 days`.
    pub fn period(&self) -> String {
        match self.minutes {
            1440 => "1 day".into(),
            minutes if minutes % 1440 == 0 => format!("{} days", minutes / 1440),
            minutes if minutes % 60 == 0 => format!("{} h", minutes / 60),
            minutes => format!("{minutes} min"),
        }
    }

    /// When it starts again from nothing, in the time here.
    pub fn reset(&self) -> String {
        timestamp::day_and_clock(self.resets).map_or_else(String::new, |time| format!("Resets {time}"))
    }
}

/// The limits of each agent that has told them, the shortest time first.
pub fn all() -> Vec<(&'static str, Vec<Limit>)> {
    let agents = [("Claude Code", claude_limits()), ("Codex", codex_limits())];
    agents.into_iter().filter(|(_, limits)| !limits.is_empty()).collect()
}

impl RunningAgent {
    /// The limits of the plan that this agent uses, as they were told last in any terminal.
    pub fn limits(&self) -> Vec<Limit> {
        match self.command {
            Some("claude") => claude_limits(),
            Some("codex") => codex_limits(),
            Some(_) => Vec::new(),
            // It was started by another name.
            None => match self.conversation() {
                Some(Conversation::Claude(_)) => claude_limits(),
                Some(Conversation::Codex(_)) => codex_limits(),
                _ => Vec::new(),
            },
        }
    }
}

fn current(limits: impl Iterator<Item = Limit>) -> Vec<Limit> {
    let mut limits: Vec<_> = limits.filter(Limit::is_current).collect();
    limits.sort_by_key(|limit| limit.minutes);
    limits
}

// Claude Code

fn claude_folder() -> PathBuf {
    app_paths::support().join("claude-limits")
}

fn claude_file() -> PathBuf {
    app_paths::support().join("claude-limits.json")
}

/// Writes the mod with which Claude Code tells its limits, and returns its folder. `None` if it can’t be used.
pub(in crate::services) fn prepare_claude() -> Option<PathBuf> {
    let folder = claude_folder();
    // Several folders are separated by this.
    if is_claude_restricted() || folder.to_string_lossy().contains(':') {
        return None;
    }
    let file = serde_json::to_string(&claude_file()).ok()?;
    let chats = serde_json::to_string(&context::prepare_claude_chats()?).ok()?;
    let files = [
        (".claude-plugin/plugin.json", CLAUDE_MANIFEST.into()),
        ("hooks/hooks.json", CLAUDE_HOOKS.into()),
        ("hooks/limits.js", CLAUDE_MOD.replace("{{file}}", &file).replace("{{chats}}", &chats)),
    ];
    for (name, contents) in files {
        let path = folder.join(name);
        // Claude Code may be reading it for another terminal.
        if fs::read(&path).is_ok_and(|existing| existing == contents.as_bytes()) {
            continue;
        }
        app_paths::replace_file(&path, contents.as_bytes()).ok()?;
    }
    Some(folder)
}

/// Whether an organization may have ruled out mods. What it has set is only searched for the words, because the files
/// have several forms, and leaving the mod out does no harm.
fn is_claude_restricted() -> bool {
    let system = Path::new("/Library/Application Support/ClaudeCode");
    let preferences = Path::new("/Library/Managed Preferences");
    let name = "com.anthropic.claudecode.plist";
    let files = [system.join("managed-settings.json"), claude::folder().join("remote-settings.json")];
    let files = files.into_iter().chain(inside(&system.join("managed-settings.d")));
    let files = files.chain([preferences.join(name)]).chain(inside(preferences).map(|user| user.join(name)));
    files.filter(|file| file.exists()).any(|file| {
        // One that can’t be read may say anything.
        fs::read(file).map_or(true, |contents| {
            let contents = String::from_utf8_lossy(&contents);
            CLAUDE_BARRIERS.iter().any(|barrier| contents.contains(barrier))
        })
    })
}

fn claude_limits() -> Vec<Limit> {
    let read = || {
        let contents = part(&mut File::open(claude_file()).ok()?, 0, LONGEST_FILE)?;
        serde_json::from_str::<Value>(&contents).ok()
    };
    let written = read().unwrap_or_default();
    current(written["limits"].as_array().into_iter().flatten().filter_map(|limit| {
        let minutes = match limit["kind"].as_str()? {
            "five_hour" => 5 * 60,
            "seven_day" => 7 * 24 * 60,
            _ => return None,
        };
        Limit::new(minutes, limit["percentUsed"].as_f64()?, timestamp::seconds(limit["resetsAt"].as_str()?)?)
    }))
}

// Codex

/// Codex writes its limits down with the tokens that it used.
fn codex_limits() -> Vec<Limit> {
    let latest = |folder: &Path| {
        let mut inside: Vec<_> = inside(folder).collect();
        inside.sort_by(|one, other| other.cmp(one));
        inside.into_iter()
    };
    // The names of the folders are the year, the month and the day.
    let months = latest(&codex::folder().join("sessions")).flat_map(|year| latest(&year));
    let files = months.flat_map(|month| latest(&month)).take(CODEX_DAYS).flat_map(|day| inside(&day));
    let mut files: Vec<_> = files
        .filter(|file| file.extension().is_some_and(|extension| extension == "jsonl"))
        .filter_map(|file| Some((file.metadata().ok()?.modified().ok()?, file)))
        .collect();
    files.sort_by(|one, other| other.cmp(one));
    let told = files.into_iter().take(CODEX_FILES).filter_map(|(_, file)| last_codex_limits(&file));
    told.max_by_key(|(time, _)| *time).map(|(_, limits)| current(limits.into_iter())).unwrap_or_default()
}

/// The limits that a conversation told last, and when, in seconds since 1970.
fn last_codex_limits(path: &Path) -> Option<(i64, Vec<Limit>)> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let end = part(&mut file, length.saturating_sub(CODEX_END), CODEX_END)?;
    // Most lines are something else, and long.
    let lines = end.lines().rev().filter(|line| line.contains("\"rate_limits\""));
    lines.flat_map(entries).find_map(|entry| codex_limits_in(&entry))
}

/// `RateLimitSnapshot` in `codex-rs/protocol/src/protocol.rs`.
fn codex_limits_in(entry: &Value) -> Option<(i64, Vec<Limit>)> {
    let told = entry.get("payload").filter(|event| is_type(event, "token_count"))?.get("rate_limits")?;
    // Some models have limits of their own, which say nothing about the others.
    if text(told, "limit_id").is_some_and(|id| id != "codex") {
        return None;
    }
    let time = timestamp::seconds(entry.get("timestamp")?.as_str()?)?;
    let limits = ["primary", "secondary"].iter().filter_map(|name| {
        let limit = told.get(name)?;
        // Versions of 2025 wrote how long it takes from then on.
        let resets = limit["resets_at"].as_i64().or_else(|| time.checked_add(limit["resets_in_seconds"].as_i64()?))?;
        Limit::new(limit["window_minutes"].as_u64()?, limit["used_percent"].as_f64()?, resets)
    });
    let limits: Vec<_> = limits.collect();
    (!limits.is_empty()).then_some((time, limits))
}
