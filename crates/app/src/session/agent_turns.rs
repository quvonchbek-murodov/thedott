use std::time::Duration;

use gpui_kit::*;
use thedott_core::services::agent_sessions::turns::{self, CodexTurns, TurnState};
use thedott_core::services::{ProgramState, coding_agents};

use super::Session;

const INTERVAL: Duration = Duration::from_secs(1);

/// What is known about the turns of the Codex in this terminal.
#[derive(Default)]
pub(super) struct CodexState {
    following: Option<Task<()>>,
    is_in_turn: bool,
    /// When it asked the question that is still open, in seconds since 1970.
    asked: Option<i64>,
}

/// Finds out what a Codex before version 0.163 is doing. A later one says so itself, which then counts instead.
impl Session {
    /// Call when a command has started, or is taken back that nobody has followed since this time.
    pub(super) fn follow_turns(&mut self, command: &str, since: i64, cx: &mut Context<Self>) {
        if !is_codex(command) || self.host().is_some() {
            return;
        }
        let mut turns = CodexTurns::since(since);
        self.codex = CodexState::default();
        self.codex.following = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(INTERVAL).await;
                let agent = this.read_with(cx, |this, cx| {
                    let is_running = this.terminal.read(cx).running_command().is_some_and(is_codex);
                    is_running.then(|| this.local_agent(cx))
                });
                // It has ended, or the terminal has closed.
                let Ok(Some(agent)) = agent else { return };
                let Some(agent) = agent else { continue };
                let looking = cx.background_executor().spawn(async move {
                    let state = turns.look(&agent);
                    (turns, state)
                });
                let state;
                (turns, state) = looking.await;
                // Fails only if the terminal has closed.
                let _ = this.update(cx, |this, cx| {
                    let is_running = this.terminal.read(cx).running_command().is_some_and(is_codex);
                    if let Some(state) = state.filter(|_| is_running) {
                        this.turn_changed(state, cx);
                    }
                });
            }
        }));
    }

    fn turn_changed(&mut self, TurnState { state, time }: TurnState, cx: &mut Context<Self>) {
        self.codex.is_in_turn = state == ProgramState::Working;
        // What it wrote down before it asked doesn’t answer the question.
        if self.codex.asked.is_none_or(|asked| time > asked) {
            self.codex.asked = None;
            self.terminal.update(cx, |terminal, cx| terminal.infer_status(state, cx));
        }
    }

    /// The user has pressed a key that can answer a question. Codex doesn’t write down that it goes on.
    pub(super) fn question_answered(&mut self, cx: &mut Context<Self>) {
        if self.codex.asked.take().is_some() && self.codex.is_in_turn {
            self.terminal.update(cx, |terminal, cx| terminal.infer_status(ProgramState::Working, cx));
        }
    }

    /// Takes a question of Codex from its notification. It only sends one while the user looks at something else.
    pub(super) fn is_codex_question(&mut self, text: Option<&str>, cx: &mut Context<Self>) -> bool {
        let is_question = text.is_some_and(turns::is_codex_question)
            && self.host().is_none()
            && self.terminal.read(cx).running_command().is_some_and(is_codex);
        if is_question {
            self.codex.asked = Some(turns::now());
            self.terminal.update(cx, |terminal, cx| terminal.infer_status(ProgramState::Blocked, cx));
        }
        is_question
    }
}

fn is_codex(command: &str) -> bool {
    coding_agents::agent_in(command).is_some_and(|agent| agent.command == "codex")
}
