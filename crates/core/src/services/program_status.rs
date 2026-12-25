use base64::Engine;
use base64::prelude::BASE64_STANDARD_NO_PAD;
use serde::{Deserialize, Serialize};

use crate::services::plain_text::without_disguises;

/// What programs such as coding agents report about themselves with OSC 7501, the Program Status Protocol:
/// <https://www.superlogical.com/rex/docs/build/program-status>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgramState {
    /// At rest, waiting for the user to begin something.
    Idle,
    Working,
    /// Finished, and the user hasn’t seen it yet.
    Done,
    /// Can’t go on until the user does something.
    Blocked,
    Error,
}

/// What a blocked program needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Need {
    Permission,
    Answer,
    Login,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatus {
    pub state: ProgramState,
    pub need: Option<Need>,
    /// In percent.
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusReport {
    /// Asks whether the terminal understands these reports. Only `SUPPORT_REPLY` is ever sent back.
    Query,
    /// Replaces the record with this id. The program’s own record has an empty one.
    Set { id: String, status: ProgramStatus },
    /// Removes a record and those below it.
    Clear { id: String },
    /// Progress in the older form that some programs use instead.
    Progress(Option<ProgramStatus>),
}

pub const SUPPORT_REPLY: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

const REPORT_LIMIT: usize = 4096;
const KEY_LIMIT: usize = 16;
const APP_LIMIT: usize = 32;
const ID_LIMIT: usize = 128;
const ID_PART_LIMIT: usize = 32;
const ID_PARTS: usize = 8;
const TITLE_LIMIT: usize = 192;
const MESSAGE_LIMIT: usize = 2048;
const RECORD_LIMIT: usize = 256;

impl ProgramStatus {
    fn new(state: ProgramState) -> Self {
        Self { state, need: None, progress: None, app: None, title: None, message: None }
    }

    /// What the program is doing, for a list. `window_title` is shown if the program says no more than its state.
    pub fn summary(&self, window_title: &str) -> String {
        let label = match (self.state, self.need) {
            (ProgramState::Idle, _) => "Ready".to_string(),
            (ProgramState::Working, _) => match self.progress {
                Some(progress) => format!("Working, {progress}%"),
                None => "Working".into(),
            },
            (ProgramState::Done, _) => "Done".into(),
            (ProgramState::Error, _) => "Failed".into(),
            (ProgramState::Blocked, Some(Need::Permission)) => "Needs permission".into(),
            (ProgramState::Blocked, Some(Need::Answer)) => "Has a question".into(),
            (ProgramState::Blocked, Some(Need::Login)) => "Needs you to log in".into(),
            (ProgramState::Blocked, None) => "Waiting for you".into(),
        };
        let window_title = Some(window_title).filter(|title| !title.is_empty());
        match self.message.as_deref().or(self.title.as_deref()).or(window_title) {
            Some(text) => format!("{label}: {text}"),
            None => label,
        }
    }

    fn is_at_rest(&self) -> bool {
        matches!(self.state, ProgramState::Idle | ProgramState::Done)
    }

    /// How soon the user should know.
    fn urgency(&self) -> u8 {
        match self.state {
            ProgramState::Blocked => 4,
            ProgramState::Error => 3,
            ProgramState::Done => 2,
            ProgramState::Working => 1,
            ProgramState::Idle => 0,
        }
    }
}

/// Reads the part of a report after `7501;`. `None` means that it is to be ignored.
pub fn parse(report: &str) -> Option<StatusReport> {
    if report.trim() == "?" {
        return Some(StatusReport::Query);
    }
    if report.len() > REPORT_LIMIT {
        return None;
    }
    let (mut state, mut id, mut need, mut progress) = (None, String::new(), None, None);
    let (mut app, mut title, mut message) = (None, None, None);
    for pair in report.split(':') {
        let Some((key, value)) = pair.split_once('=') else { continue };
        let (key, value) = (key.trim_matches(' '), value.trim_matches(' '));
        let is_allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"_.,+/=-".contains(&byte);
        if key.len() > KEY_LIMIT {
            return None;
        }
        if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_lowercase()) || !value.bytes().all(is_allowed) {
            continue;
        }
        match key {
            "state" => state = Some(value),
            "id" => id = Some(value).filter(|id| is_valid_id(id))?.into(),
            "kind" => {
                need = match value {
                    "permission" => Some(Need::Permission),
                    "question" => Some(Need::Answer),
                    "auth" => Some(Need::Login),
                    _ => None,
                }
            }
            "progress" => progress = value.parse().ok().filter(|progress| *progress <= 100),
            "app" if value.len() > APP_LIMIT => return None,
            "app" => app = Some(value).filter(|app| !app.is_empty()).map(String::from),
            "title" => title = decode(value, TITLE_LIMIT)?,
            "msg" => message = decode(value, MESSAGE_LIMIT)?,
            _ => {}
        }
    }
    let state = match state? {
        "idle" => ProgramState::Idle,
        "working" => ProgramState::Working,
        "done" => ProgramState::Done,
        "blocked" => ProgramState::Blocked,
        "error" => ProgramState::Error,
        "clear" => return Some(StatusReport::Clear { id }),
        _ => return None,
    };
    let need = need.filter(|_| state == ProgramState::Blocked);
    let progress = progress.filter(|_| matches!(state, ProgramState::Blocked | ProgramState::Working));
    Some(StatusReport::Set { id, status: ProgramStatus { state, need, progress, app, title, message } })
}

/// Reads the part of a progress report after `9;4;`: a state and a number of percent.
pub fn parse_progress(report: &str) -> Option<StatusReport> {
    let mut parts = report.split(';');
    let state = match parts.next()? {
        "0" => return Some(StatusReport::Progress(None)),
        "1" | "3" | "4" => ProgramState::Working,
        "2" => ProgramState::Error,
        _ => return None,
    };
    let progress = parts.next().and_then(|progress| progress.parse().ok()).filter(|progress| *progress <= 100);
    let progress = progress.filter(|_| report.starts_with(['1', '4']));
    Some(StatusReport::Progress(Some(ProgramStatus { progress, ..ProgramStatus::new(state) })))
}

fn is_valid_id(id: &str) -> bool {
    let parts: Vec<_> = id.split('/').collect();
    let is_valid = |part: &&str| {
        let is_allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"_.+-".contains(&byte);
        (1..=ID_PART_LIMIT).contains(&part.len()) && part.bytes().all(is_allowed)
    };
    id.len() <= ID_LIMIT && parts.len() <= ID_PARTS && parts.iter().all(is_valid)
}

/// `None` means that the whole report is to be ignored.
fn decode(value: &str, limit: usize) -> Option<Option<String>> {
    if value.len() > limit.div_ceil(3) * 4 {
        return None;
    }
    let text = String::from_utf8(BASE64_STANDARD_NO_PAD.decode(value.trim_end_matches('=')).ok()?).ok()?;
    if text.len() > limit || text.contains(char::is_control) {
        return None;
    }
    let text = without_disguises(&text);
    Some(Some(text).filter(|text| !text.trim().is_empty()))
}

/// The records of the programs in one terminal.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ProgramStatuses {
    /// The one that changed last comes last.
    records: Vec<(String, ProgramStatus)>,
    /// Programs that report their status may also send the older progress or show it in their title, which says less.
    has_reported: bool,
    /// Whether what is left are only results of a program that has ended.
    has_ended: bool,
}

impl ProgramStatuses {
    pub fn apply(&mut self, report: StatusReport) {
        match report {
            StatusReport::Query => {}
            StatusReport::Set { id, status } => {
                if !self.has_reported {
                    // What was only guessed no longer counts.
                    self.records.retain(|(record, _)| !record.is_empty());
                    self.has_reported = true;
                }
                self.set(id, status);
            }
            StatusReport::Clear { id } => {
                let is_below = |record: &str| record.strip_prefix(&id).is_some_and(|rest| rest.starts_with('/'));
                self.records.retain(|(record, _)| !id.is_empty() && *record != id && !is_below(record));
            }
            StatusReport::Progress(_) if self.has_reported => {}
            StatusReport::Progress(Some(status)) => self.set(String::new(), status),
            StatusReport::Progress(None) => self.records.retain(|(record, _)| !record.is_empty()),
        }
    }

    /// Takes what is known about a program that doesn’t report its status.
    pub fn infer(&mut self, state: ProgramState) {
        if !self.has_reported {
            self.set(String::new(), ProgramStatus::new(state));
        }
    }

    /// Takes what a program shows in its title, which doesn’t tell being done from being at rest.
    pub fn infer_from_title(&mut self, state: ProgramState) {
        let previous = self.own().map(|status| status.state);
        let state = match (previous, state) {
            // It has been at work, and the user may not have seen that it no longer is.
            (Some(ProgramState::Working | ProgramState::Done), ProgramState::Idle) => ProgramState::Done,
            _ => state,
        };
        self.infer(state);
    }

    fn set(&mut self, id: String, status: ProgramStatus) {
        self.has_ended = false;
        self.records.retain(|(record, _)| *record != id);
        if self.records.len() == RECORD_LIMIT {
            self.records.remove(0);
        }
        self.records.push((id, status));
    }

    /// Call when the program has ended. What it had finished is still news.
    pub fn program_ended(&mut self) {
        self.records.retain(|(_, status)| matches!(status.state, ProgramState::Done | ProgramState::Error));
        self.has_reported = false;
        self.has_ended = true;
    }

    /// Call when the user has seen the terminal, so that results are no longer news.
    pub fn mark_seen(&mut self) {
        for (_, status) in &mut self.records {
            if matches!(status.state, ProgramState::Done | ProgramState::Error) {
                *status = ProgramStatus { app: status.app.take(), ..ProgramStatus::new(ProgramState::Idle) };
            }
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether the program in front has said what it is doing.
    pub fn has_program(&self) -> bool {
        !self.has_ended && !self.records.is_empty()
    }

    /// Whether anything is still at work, also in the background.
    pub fn is_working(&self) -> bool {
        self.records.iter().any(|(_, status)| status.state == ProgramState::Working)
    }

    /// The one the user should know about first. What the program says about itself goes before what it says about its
    /// parts, except if one of them needs the user, or has ended after the program came to rest.
    pub fn main(&self) -> Option<&ProgramStatus> {
        let own = self.own();
        let is_at_rest = own.is_some_and(ProgramStatus::is_at_rest);
        let matters = |id: &str, state| match state {
            _ if own.is_none() || id.is_empty() => true,
            ProgramState::Blocked => true,
            ProgramState::Done | ProgramState::Error => is_at_rest,
            ProgramState::Working | ProgramState::Idle => false,
        };
        let records = self.records.iter().filter(|(id, status)| matters(id, status.state));
        records.map(|(_, status)| status).max_by_key(|status| status.urgency())
    }

    /// The parts that go on in the background while the program itself is ready for the user.
    pub fn background(&self) -> impl Iterator<Item = &ProgramStatus> {
        let is_at_rest = self.own().is_some_and(ProgramStatus::is_at_rest);
        let parts = self.records.iter().filter(move |_| is_at_rest).map(|(_, status)| status);
        parts.filter(|status| status.state == ProgramState::Working)
    }

    fn own(&self) -> Option<&ProgramStatus> {
        self.records.iter().find(|(id, _)| id.is_empty()).map(|(_, status)| status)
    }
}
