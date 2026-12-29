use std::collections::VecDeque;
use std::time::Duration;

use gpui_kit::*;
use thedott_core::services::ProgramState;

use super::Session;

/// Commands of an agent, such as `/clear`, often don’t count as work, so nothing tells when they are done.
const COMMAND_PAUSE: Duration = Duration::from_secs(15);

/// Whoever takes back a draft may be about to write something else.
const DRAFT_PAUSE: Duration = Duration::from_secs(3);

/// Messages that the agent gets one after the other, each once it is done with the one before.
#[derive(Default)]
pub struct Queue {
    messages: VecDeque<String>,
    /// What was written for the agent before the dialog was closed.
    unsent: String,
    /// The agent hasn’t started on the last message yet, so it only seems to be done.
    awaits_start: bool,
    /// Something went differently than planned, so the user goes on first.
    is_paused: bool,
    waiting: Option<Task<()>>,
}

/// Why the next message isn’t sent yet.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    NoAgent,
    /// The agent doesn’t say what it is doing.
    UnknownState,
    Working,
    Asking,
    Failed,
    Checking,
    CheckFailed,
    /// The user has begun to write something in the agent’s input.
    Draft,
    /// The user goes on with the agent first.
    Paused,
}

impl Session {
    pub fn queued(&self) -> &VecDeque<String> {
        &self.queue.messages
    }

    pub fn unsent_message(&self) -> &str {
        &self.queue.unsent
    }

    pub fn keep_unsent_message(&mut self, message: String) {
        self.queue.unsent = message;
    }

    pub fn queue_message(&mut self, message: String, cx: &mut Context<Self>) {
        self.queue.messages.push_back(message);
        self.send_next(cx);
        cx.notify();
    }

    /// Takes a message out, unless it has been sent in the meantime.
    pub fn take_queued(&mut self, index: usize, message: &str, cx: &mut Context<Self>) -> Option<String> {
        cx.notify();
        self.queue.messages.get(index).filter(|queued| *queued == message)?;
        self.queue.messages.remove(index)
    }

    /// Puts a message in the place of another one, unless it has been sent in the meantime.
    pub fn move_queued(&mut self, message: &str, from: usize, to: usize, cx: &mut Context<Self>) {
        if let Some(message) = self.take_queued(from, message, cx) {
            self.put_back(to, message, cx);
        }
    }

    /// For a message that couldn’t be passed on after all.
    pub fn put_back(&mut self, index: usize, message: String, cx: &mut Context<Self>) {
        self.queue.messages.insert(index.min(self.queue.messages.len()), message);
        cx.notify();
    }

    /// Brings back what was waiting when the app quit. The agent has to work once more before anything is sent.
    pub(super) fn restore_queue(messages: Vec<String>) -> Queue {
        Queue { is_paused: !messages.is_empty(), messages: messages.into(), ..Queue::default() }
    }

    pub fn hold(&self, cx: &App) -> Option<Hold> {
        let terminal = self.terminal.read(cx);
        // Without a running command it can’t be told whether the text would go to the shell.
        if !self.runs_agent(cx) || terminal.running_command().is_none() {
            return Some(Hold::NoAgent);
        }
        let state = self.program_status(cx).map(|status| status.state);
        let is_checking = self.remembering.is_some()
            || self.counting.is_some()
            || self.check().is_some_and(|check| check.is_running());
        match state {
            None => Some(Hold::UnknownState),
            Some(ProgramState::Working) => Some(Hold::Working),
            Some(ProgramState::Blocked) => Some(Hold::Asking),
            Some(ProgramState::Error) => Some(Hold::Failed),
            _ if self.queue.awaits_start => Some(Hold::Working),
            _ if self.queue.is_paused => Some(Hold::Paused),
            _ if is_checking => Some(Hold::Checking),
            _ if self.check().is_some_and(|check| check.has_failed()) => Some(Hold::CheckFailed),
            _ if terminal.has_draft() => Some(Hold::Draft),
            _ => None,
        }
    }

    /// Whether a message was sent that the agent hasn’t started on.
    pub(super) fn awaits_start(&self) -> bool {
        self.queue.awaits_start
    }

    /// The agent has started on something.
    pub(super) fn turn_started(&mut self) {
        self.queue.awaits_start = false;
        self.queue.is_paused = false;
    }

    /// The user pressed a key that stops most agents, and probably wants to say something else first.
    pub(super) fn interrupted(&mut self, cx: &mut Context<Self>) {
        let state = self.program_status(cx).map(|status| status.state);
        if matches!(state, Some(ProgramState::Working | ProgramState::Blocked)) {
            self.pause_queue();
            cx.notify();
        }
    }

    /// The user has taken back what was begun in the agent’s input, which may have been all that the queue waited for.
    pub(super) fn draft_cleared(&mut self, cx: &mut Context<Self>) {
        if self.queue.messages.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAFT_PAUSE).await;
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, cx| this.send_next(cx));
        })
        .detach();
    }

    pub(super) fn pause_queue(&mut self) {
        self.queue.is_paused = !self.queue.messages.is_empty();
    }

    /// Sends the next message if nothing speaks against it.
    pub(super) fn send_next(&mut self, cx: &mut Context<Self>) {
        if self.queue.messages.is_empty() || self.hold(cx).is_some() {
            return;
        }
        let Some(message) = self.queue.messages.pop_front() else { return };
        self.queue.awaits_start = true;
        self.queue.waiting = message.starts_with('/').then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COMMAND_PAUSE).await;
                // Fails only if the terminal has closed.
                let _ = this.update(cx, |this, cx| {
                    this.queue.awaits_start = false;
                    this.send_next(cx);
                });
            })
        });
        self.terminal.update(cx, |terminal, cx| terminal.send_message(&message, cx));
        cx.notify();
    }
}
