use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::*;
use thedott_core::services::ProgramState;
use thedott_core::services::project_check::{self, CheckResult};

use super::{Session, SessionEvent};
use crate::settings::Settings;

/// How much output is passed on to an agent.
const SENT_LINES: usize = 200;

/// The user’s check of the project, such as `make test`.
pub struct Check {
    pub command: String,
    pub state: CheckState,
    is_cancelled: Arc<AtomicBool>,
}

pub enum CheckState {
    Running,
    Done { result: CheckResult, duration: Duration },
}

impl Check {
    pub fn is_running(&self) -> bool {
        matches!(self.state, CheckState::Running)
    }

    pub fn has_failed(&self) -> bool {
        self.failure().is_some()
    }

    /// Why it failed.
    pub fn failure(&self) -> Option<&str> {
        match &self.state {
            CheckState::Running => None,
            CheckState::Done { result, .. } => result.failure.as_deref(),
        }
    }
}

impl Drop for Check {
    fn drop(&mut self) {
        self.is_cancelled.store(true, Ordering::Relaxed);
    }
}

/// Checks the project whenever an agent has changed something in it.
impl Session {
    pub fn check(&self) -> Option<&Check> {
        self.check.as_ref()
    }

    /// The project that is checked. Only on this Mac, because on a server nothing could stop a check that hangs.
    pub fn checked_project(&self) -> Option<String> {
        self.project().filter(|_| self.host().is_none() && self.connection.is_none())
    }

    /// The top folder of the files that are checked. Each worktree has its own.
    pub fn checked_folder(&self) -> Option<&str> {
        self.checkout.as_ref().map(|checkout| checkout.root.as_str())
    }

    pub fn check_command(&self, cx: &App) -> Option<String> {
        Settings::get(cx).check_commands.get(&self.checked_project()?).cloned()
    }

    /// Checks what the agent has done, unless it is still at it or waits for an answer.
    pub(super) fn check_turn(&mut self, cx: &mut Context<Self>) {
        let state = self.program_status(cx).map(|status| status.state);
        if !matches!(state, Some(ProgramState::Working | ProgramState::Blocked)) {
            self.run_check(cx);
        }
    }

    pub fn run_check(&mut self, cx: &mut Context<Self>) {
        // An older one is stopped.
        self.check = None;
        let folder = self.checked_folder().map(String::from);
        if let (Some(command), Some(folder)) = (self.check_command(cx), folder) {
            let is_cancelled = Arc::new(AtomicBool::new(false));
            let started = Instant::now();
            let running = cx.background_executor().spawn({
                let (command, is_cancelled) = (command.clone(), is_cancelled.clone());
                async move { project_check::run(&command, &folder, &is_cancelled) }
            });
            self.check = Some(Check { command, state: CheckState::Running, is_cancelled: is_cancelled.clone() });
            cx.spawn(async move |this, cx| {
                let result = running.await.unwrap_or_else(|error| {
                    Some(CheckResult {
                        failure: Some(format!("It couldn’t be started: {error}")),
                        output: String::new(),
                    })
                });
                let Some(result) = result else { return };
                // Fails only if the terminal has closed.
                let _ = this.update(cx, |this, cx| this.checked(result, started.elapsed(), &is_cancelled, cx));
            })
            .detach();
        }
        cx.notify();
    }

    fn checked(&mut self, result: CheckResult, duration: Duration, of: &Arc<AtomicBool>, cx: &mut Context<Self>) {
        // A newer one may have started since.
        let Some(check) = self.check.as_mut().filter(|check| Arc::ptr_eq(&check.is_cancelled, of)) else { return };
        let has_failed = result.failure.is_some();
        check.state = CheckState::Done { result, duration };
        if has_failed {
            cx.emit(SessionEvent::Notice("The check failed".into()));
        }
        self.send_next(cx);
        cx.notify();
    }

    pub fn stop_check(&mut self, cx: &mut Context<Self>) {
        self.check = None;
        self.pause_queue();
        cx.notify();
    }

    /// Passes a failed check on to the agent.
    pub fn send_check(&self, cx: &mut Context<Self>) {
        let Some(check) = &self.check else { return };
        let CheckState::Done { result: CheckResult { failure: Some(failure), output }, .. } = &check.state else {
            return;
        };
        let skipped = output.lines().count().saturating_sub(SENT_LINES);
        let start = if skipped > 0 { format!("… {skipped} lines left out\n") } else { String::new() };
        let output = output.lines().skip(skipped).collect::<Vec<_>>().join("\n");
        cx.emit(SessionEvent::Send(format!(
            "The check of this project failed. {failure}.\n```\n$ {}\n{start}{output}\n```\n",
            check.command
        )));
    }
}
