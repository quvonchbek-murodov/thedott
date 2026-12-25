use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::codex::{self, is_type};
use super::{LONG_END, RunningAgent, text};
use crate::services::{ProgramState, timestamp};

/// How many days are searched for a new conversation, which may have been begun before midnight.
const NEW_DAYS: usize = 2;

/// Follows what a Codex on this Mac writes down about its turns, because it only reports its state to
/// the terminal since version 0.163.
pub struct CodexTurns {
    /// In seconds. What was written down before that is about an earlier run.
    started: i64,
    resume_arguments: Vec<String>,
    path: Option<PathBuf>,
    has_searched: bool,
    /// How far the file has been read.
    end: u64,
    is_planning: bool,
}

/// What Codex has written down about a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnState {
    pub state: ProgramState,
    /// In seconds since 1970.
    pub time: i64,
}

impl CodexTurns {
    pub fn from_now() -> Self {
        Self {
            started: now(),
            resume_arguments: Vec::new(),
            path: None,
            has_searched: false,
            end: 0,
            is_planning: false,
        }
    }

    /// The state after what is new since the last look, or `None` if nothing tells of another one.
    pub fn look(&mut self, agent: &RunningAgent) -> Option<TurnState> {
        // Another conversation can be begun without leaving Codex.
        if self.resume_arguments != agent.resume_arguments {
            *self = Self { started: self.started, ..Self::from_now() };
            self.resume_arguments.clone_from(&agent.resume_arguments);
        }
        if self.path.is_none() {
            // The file is only there after the first request. One that isn’t there yet will be among the latest.
            let days = if self.has_searched { NEW_DAYS } else { usize::MAX };
            self.path = codex::conversation(&self.resume_arguments, days);
            self.has_searched = true;
        }
        let mut file = File::open(self.path.as_ref()?).ok()?;
        let length = file.metadata().ok()?.len();
        if length <= self.end {
            return None;
        }
        let start = self.end.max(length.saturating_sub(LONG_END));
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut added = Vec::new();
        file.take(length - start).read_to_end(&mut added).ok()?;
        // The last line may not be complete yet.
        added.truncate(added.iter().rposition(|byte| *byte == b'\n')? + 1);
        self.end = start + added.len() as u64;
        String::from_utf8_lossy(&added).lines().filter_map(|line| self.state(line)).last()
    }

    /// The state after a line, if it says something about that.
    fn state(&mut self, line: &str) -> Option<TurnState> {
        // Most lines are something else, and long.
        if !["\"task_", "\"turn_"].iter().any(|sign| line.contains(sign)) {
            return None;
        }
        let entry: Value = serde_json::from_str(line).ok()?;
        let time = timestamp::seconds(&text(&entry, "timestamp")?)?;
        let event = entry.get("payload")?;
        let mode = event.get("collaboration_mode").and_then(|mode| mode.get("mode"));
        if let Some(mode) = mode.or_else(|| event.get("collaboration_mode_kind")) {
            self.is_planning = mode == "plan";
        }
        if time < self.started || !is_type(&entry, "event_msg") {
            return None;
        }
        let state = match event.get("type")?.as_str()? {
            "task_started" | "turn_started" => ProgramState::Working,
            "task_complete" | "turn_complete" if event.get("error").is_some_and(|error| !error.is_null()) => {
                ProgramState::Error
            }
            // It asks whether to carry out the plan, and nothing may answer that but the user.
            "task_complete" | "turn_complete" if self.is_planning => ProgramState::Blocked,
            "task_complete" | "turn_complete" => ProgramState::Done,
            "turn_aborted" => ProgramState::Idle,
            _ => return None,
        };
        Some(TurnState { state, time })
    }
}

/// In seconds since 1970, as Codex writes down its times.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs()).cast_signed()
}

/// Whether a notification of Codex asks the user something. These aren’t written down.
pub fn is_codex_question(notification: &str) -> bool {
    let beginnings =
        ["Approval requested: ", "Approval requested by ", "Codex wants to edit ", "Plan mode prompt: ", "Question: "];
    beginnings.iter().any(|beginning| notification.starts_with(beginning))
}
