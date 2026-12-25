use gpui_kit::*;
use thedott_core::services::{coding_agents, shared_codex};

use super::Session;

/// What is known about the background process that the Codex in this terminal may share with others.
#[derive(Default)]
pub(super) struct SharedCodex {
    notice: Option<SharedCodexNotice>,
    /// Once is enough for each terminal.
    has_told: bool,
    looking: Option<Task<()>>,
}

/// Says that commands of Codex may get the environment of an older terminal.
pub enum SharedCodexNotice {
    /// With the command that starts Codex without the shared process.
    Found(String),
    /// The user wants that command, which can only be put at the prompt once Codex has quit.
    Waiting,
}

impl Session {
    /// Call when a command has started.
    pub(super) fn look_for_shared_codex(&mut self, command: &str, cx: &mut Context<Self>) {
        self.shared_codex.notice = None;
        self.shared_codex.looking = None;
        if self.shared_codex.has_told || self.host().is_some() || !shared_codex::is_shared(command) {
            return;
        }
        let Some(process) = self.terminal.read(cx).front_process() else { return };
        let own_command = coding_agents::as_started(command, "codex --no-daemon");
        self.shared_codex.looking = Some(cx.spawn(async move |this, cx| {
            let looking = cx.background_executor().spawn(async move { shared_codex::is_older_than_terminal(process) });
            if looking.await {
                // Fails only if the terminal has closed.
                let _ = this.update(cx, |this, cx| {
                    this.shared_codex.has_told = true;
                    this.shared_codex.notice = Some(SharedCodexNotice::Found(own_command));
                    cx.notify();
                });
            }
        }));
    }

    pub fn shared_codex_notice(&self) -> Option<&SharedCodexNotice> {
        self.shared_codex.notice.as_ref()
    }

    /// The command that goes on without the shared process, in the same conversation if Codex has said which one it is.
    pub fn own_codex_command(&self, cx: &App) -> Option<String> {
        let Some(SharedCodexNotice::Found(command)) = &self.shared_codex.notice else { return None };
        let resumed = self.reported_resume(cx).map(|resume| resume.text(self.local_directory.as_deref()));
        Some(resumed.map_or_else(|| command.clone(), |resumed| format!("{resumed} --no-daemon")))
    }

    /// Puts that command at the prompt, now or as soon as Codex has quit.
    pub fn use_own_codex(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = self.own_codex_command(cx) else { return };
        if self.is_at_prompt(cx) {
            self.shared_codex.notice = None;
            self.suggest(&command, window, cx);
        } else {
            self.proposed_command = Some(command);
            self.shared_codex.notice = Some(SharedCodexNotice::Waiting);
            self.focus_terminal(window, cx);
        }
        cx.notify();
    }

    pub fn dismiss_shared_codex(&mut self, cx: &mut Context<Self>) {
        if matches!(self.shared_codex.notice.take(), Some(SharedCodexNotice::Waiting)) {
            self.proposed_command = None;
        }
        cx.notify();
    }

    /// Call when the prompt is back, where the command is put if the user is waiting for it.
    pub(super) fn end_shared_codex_wait(&mut self) {
        self.shared_codex.notice.take_if(|notice| matches!(notice, SharedCodexNotice::Waiting));
    }
}
