use std::cmp::Reverse;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use super::{AgentSession, claude, text, title};
use crate::services::plain_text::{is_hidden, one_line};
use crate::services::user_tool::{Failure, Question};
use crate::services::{app_paths, timestamp};

const LIMIT: usize = 4 * 1024 * 1024;
/// The user looks at the list in the meantime, and Claude Code usually needs less than a second.
const TIME: Duration = Duration::from_secs(5);
/// What a shell says if it can’t start a program, here because the Node.js that Claude Code runs with isn’t found.
const NOT_STARTED: i32 = 127;
const LONGEST_NEED: usize = 60;
const LONGEST_ID: usize = 64;

/// What a session in the background is doing, the ones to look at first before the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BackgroundState {
    /// Can’t go on until the user does something.
    Blocked,
    Working,
    Done,
    Failed,
    Stopped,
    /// One that a later Claude Code may tell.
    Unknown,
}

/// A session of Claude Code that has no terminal, as `claude --bg` starts it.
#[derive(Clone)]
pub struct BackgroundSession {
    id: String,
    name: String,
    pub directory: String,
    pub state: BackgroundState,
    /// What the user has to do, in the words of Claude Code.
    need: Option<String>,
    /// Whether it has a process or is about to get one.
    pub is_running: bool,
    started: SystemTime,
    conversation_id: Option<String>,
    conversation: Option<AgentSession>,
}

impl BackgroundSession {
    fn read(entry: &Value) -> Option<Self> {
        if entry.get("kind")?.as_str()? != "background" {
            return None;
        }
        let id = text(entry, "id").filter(|id| is_id(id))?;
        let state = match entry.get("state").and_then(Value::as_str) {
            Some("blocked") => BackgroundState::Blocked,
            Some("working") => BackgroundState::Working,
            Some("done") => BackgroundState::Done,
            Some("failed") => BackgroundState::Failed,
            Some("stopped") => BackgroundState::Stopped,
            _ => BackgroundState::Unknown,
        };
        let directory = text(entry, "cwd").filter(|path| path.starts_with('/') && !path.chars().any(is_hidden))?;
        // It may have worked in a worktree that is gone, and can be attached to from anywhere.
        let has_directory = Path::new(&directory).is_dir();
        let started = timestamp::system_time(entry.get("startedAt")?.as_u64()? / 1000)?;
        let has_process = entry.get("pid").is_some_and(Value::is_number);
        Some(Self {
            name: text(entry, "name").and_then(|name| title(&name)).unwrap_or_default(),
            directory: if has_directory { directory } else { app_paths::home().to_string_lossy().into() },
            state,
            need: text(entry, "waitingFor").map(|need| one_line(&need, LONGEST_NEED)).filter(|need| !need.is_empty()),
            is_running: has_process || matches!(state, BackgroundState::Blocked | BackgroundState::Working),
            started: started.min(SystemTime::now()),
            conversation_id: text(entry, "sessionId"),
            conversation: None,
            id,
        })
    }

    /// What it is doing, in words to show.
    pub fn status(&self) -> String {
        match (self.state, &self.need) {
            (BackgroundState::Blocked, Some(need)) => format!("Waiting for you: {need}"),
            (BackgroundState::Blocked, None) => "Waiting for you".into(),
            (BackgroundState::Working, _) => "Working".into(),
            (BackgroundState::Done, _) => "Done".into(),
            (BackgroundState::Failed, _) => "Failed".into(),
            (BackgroundState::Stopped, _) => "Stopped".into(),
            (BackgroundState::Unknown, _) => "In the background".into(),
        }
    }

    pub fn attach_command(&self) -> String {
        format!("claude attach {}", self.id)
    }

    pub fn logs_command(&self) -> String {
        format!("claude logs {}", self.id)
    }

    pub fn stop_command(&self) -> String {
        format!("claude stop {}", self.id)
    }
}

/// Something to go on with: a conversation, or a session in the background, which can have one too.
#[derive(Clone)]
pub enum ListedSession {
    Conversation(AgentSession),
    Background(BackgroundSession),
}

impl ListedSession {
    pub fn conversation(&self) -> Option<&AgentSession> {
        match self {
            Self::Conversation(conversation) => Some(conversation),
            Self::Background(session) => session.conversation.as_ref(),
        }
    }

    pub fn background(&self) -> Option<&BackgroundSession> {
        match self {
            Self::Conversation(_) => None,
            Self::Background(session) => Some(session),
        }
    }

    pub fn title(&self) -> &str {
        let name = self.background().map(|session| &*session.name).filter(|name| !name.is_empty());
        let title = || self.conversation().map(|conversation| &*conversation.title);
        name.or_else(title).unwrap_or("Session without a name")
    }

    pub fn directory(&self) -> &str {
        match self {
            Self::Conversation(conversation) => &conversation.directory,
            Self::Background(session) => &session.directory,
        }
    }

    pub fn agent(&self) -> &'static str {
        self.conversation().map_or(claude::SOURCE.agent, AgentSession::agent)
    }

    pub fn used(&self) -> SystemTime {
        match self {
            Self::Conversation(conversation) => conversation.used,
            Self::Background(session) => session.conversation.as_ref().map_or(session.started, |own| own.used),
        }
    }

    /// Whether both are the same, also if one of them was found to be in the background only later.
    pub fn is_same(&self, other: &Self) -> bool {
        let place = |session: &Self| session.conversation().map(|conversation| conversation.id.clone());
        match (self, other) {
            (Self::Background(one), Self::Background(other)) => one.id == other.id,
            _ => place(self).is_some_and(|id| place(other) == Some(id)),
        }
    }
}

/// The sessions of Claude Code in the background, or none if there is no Claude Code that can tell. Blocks until it has
/// answered, and only reads.
pub fn sessions(is_cancelled: &AtomicBool) -> Vec<BackgroundSession> {
    // Looking for a program that isn’t there would start the user’s shell each time.
    if !claude::folder().is_dir() {
        return Vec::new();
    }
    let home = app_paths::home();
    let question = Question {
        connection: None,
        folder: &home.to_string_lossy(),
        programs: &["claude"],
        script: "\"$tool\" agents --json --all",
        limit: LIMIT,
        time: TIME,
        is_cancelled,
    };
    // An older one doesn’t know the options and says so.
    let answer = question.ask(|failure| matches!(failure, Failure::Said { code: NOT_STARTED, .. }));
    read(&answer.unwrap_or_default())
}

fn read(answer: &[u8]) -> Vec<BackgroundSession> {
    let entries: Vec<Value> = serde_json::from_slice(answer).unwrap_or_default();
    entries.iter().filter_map(BackgroundSession::read).collect()
}

/// Puts the sessions that run in the background before the conversations, and those that have ended among them by time.
/// A conversation that is in the background isn’t listed twice, because it can’t be resumed while it runs there.
pub fn listed(conversations: Vec<AgentSession>, background: Vec<BackgroundSession>) -> Vec<ListedSession> {
    let mut conversations: Vec<_> = conversations.into_iter().map(Some).collect();
    let mut sessions = Vec::with_capacity(background.len() + conversations.len());
    for mut session in background {
        let is_own = |conversation: &&mut Option<AgentSession>| {
            let id = conversation.as_ref().map(|conversation| &conversation.id);
            id.is_some() && id == session.conversation_id.as_ref()
        };
        session.conversation = conversations.iter_mut().find(is_own).and_then(Option::take);
        sessions.push(ListedSession::Background(session));
    }
    sessions.extend(conversations.into_iter().flatten().map(ListedSession::Conversation));
    sessions.sort_by_cached_key(|session| {
        let running = session.background().filter(|background| background.is_running);
        (running.is_none(), running.map(|background| background.state), Reverse(session.used()))
    });
    sessions
}

/// An id becomes part of a command, so it has to be one.
fn is_id(id: &str) -> bool {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
    id.len() <= LONGEST_ID && !id.starts_with('-') && id.bytes().all(is_plain)
}
