use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use gpui_kit::*;
use thedott_core::models::SshHost;
use thedott_core::services::login_problems::{self, LoginProblem};
use thedott_core::services::ssh_command_parser;

use super::{Session, SessionEvent, SessionKind, SessionStatus, pause};
use crate::terminal::FinishedCommand;

/// How `ssh` ends when the connection itself failed, rather than the last command.
const CONNECTION_FAILED: u32 = 255;
/// Waits longer each time. After the last one the user decides, because a server may block an address
/// that keeps failing to log in.
const DELAYS: [u64; 5] = [1, 3, 10, 30, 60];
pub const ATTEMPTS: usize = DELAYS.len();
/// Tries after that, one each minute, as long as the server can’t be reached at all. Then nobody is asked for a password,
/// and no login fails.
const PATIENT_ATTEMPTS: usize = 60;
/// The last words of `ssh` may arrive after its end.
const LAST_WORDS: Duration = Duration::from_millis(200);
/// After a connection that held this long, counting starts again.
const STABLE: Duration = Duration::from_secs(60);
/// How often the server is asked for a sign of life, and how long it may take to answer.
const CHECK_INTERVAL: Duration = Duration::from_secs(5);
const PATIENCE: Duration = Duration::from_secs(4);

impl Session {
    pub fn attempts(&self) -> usize {
        self.attempts
    }

    /// Looks again soon whether to connect, because another terminal is about to get the login.
    pub fn postpone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.retry_after(Duration::from_secs(1), window, cx);
    }

    /// Reacts to the end of the shell or `ssh`. A connection that was cut off is tried again.
    pub(super) fn ended(&mut self, exit_status: u32, window: &mut Window, cx: &mut Context<Self>) {
        let was_connected = self.status == SessionStatus::Running;
        if let Some(directory) = self.server_directory.take() {
            self.lost_directory = Some(directory);
        }
        self.has_lost_monitor |= self.host().is_some() && self.monitor.is_some();
        if self.connected_since.take().is_some_and(|since| since.elapsed() >= STABLE) {
            self.attempts = 0;
        }
        let connection = self.connection.clone();
        self.disconnect(cx);
        self.status = SessionStatus::Ended;
        let may_be_lost = matches!(self.kind, SessionKind::Ssh(_))
            && exit_status == CONNECTION_FAILED
            && (was_connected || self.attempts > 0);
        let Some(connection) = connection.filter(|_| may_be_lost) else {
            self.attempts = 0;
            if let SessionKind::Ssh(host) = self.kind.clone()
                && exit_status == CONNECTION_FAILED
            {
                self.explain_login(host, cx);
            }
            return;
        };
        // The last command on the server may have ended like this too. Then the login is still there.
        self.status = SessionStatus::Connecting;
        self.retrying = Some(cx.spawn_in(window, async move |this, cx| {
            let is_alive = cx
                .background_executor()
                .spawn(async move {
                    let is_alive = connection.is_ready();
                    // Another terminal may still use the login.
                    if let Some(connection) = Arc::into_inner(connection) {
                        connection.close();
                    }
                    is_alive
                })
                .await;
            cx.background_executor().timer(LAST_WORDS).await;
            // Fails only if the terminal has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                if is_alive {
                    this.stop_reconnecting(cx);
                } else {
                    this.try_again(window, cx);
                }
            });
        }));
    }

    fn try_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let is_patient = self.attempts < ATTEMPTS + PATIENT_ATTEMPTS && self.terminal.read(cx).shows_unreachable();
        let Some(delay) = DELAYS.get(self.attempts).or(DELAYS.last().filter(|_| is_patient)) else {
            return self.stop_reconnecting(cx);
        };
        self.attempts += 1;
        self.status = SessionStatus::Lost;
        self.retry_after(Duration::from_secs(*delay), window, cx);
    }

    fn retry_after(&mut self, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        self.retrying = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            // Fails only if the terminal has closed.
            let _ = this.update_in(cx, |_, _, cx| cx.emit(SessionEvent::Retry));
        }));
    }

    pub fn stop_reconnecting(&mut self, cx: &mut Context<Self>) {
        self.retrying = None;
        self.attempts = 0;
        self.status = SessionStatus::Ended;
        if let SessionKind::Ssh(host) = self.kind.clone() {
            self.explain_login(host, cx);
        }
        cx.notify();
    }

    /// Why the last login failed, if that is known.
    pub fn login_problem(&self) -> Option<&LoginProblem> {
        self.login_problem.as_ref()
    }

    pub fn dismiss_login_problem(&mut self, cx: &mut Context<Self>) {
        self.explaining = None;
        self.login_problem = None;
        cx.notify();
    }

    /// Finds out why `ssh` has failed.
    fn explain_login(&mut self, host: SshHost, cx: &mut Context<Self>) {
        let terminal = self.terminal.downgrade();
        let is_typed = matches!(self.kind, SessionKind::Local);
        self.explaining = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LAST_WORDS).await;
            let output = terminal.read_with(cx, |terminal, _| match terminal.last_command() {
                // Of an `ssh` that was typed. Below it is the next prompt.
                Some(prompt) if is_typed => terminal.output(prompt).unwrap_or_default(),
                _ => terminal.end_of_output(),
            });
            let Ok(output) = output else { return };
            let explaining = cx.background_spawn(async move { login_problems::explain(&output, &host) });
            let problem = explaining.await;
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, cx| {
                this.login_problem = problem;
                cx.notify();
            });
        }));
    }

    /// Looks at an `ssh` that the user has typed.
    pub(super) fn typed_login_ended(&mut self, finished: &FinishedCommand, cx: &mut Context<Self>) {
        let has_failed = finished.exit_status == Some(CONNECTION_FAILED.cast_signed());
        // On a server, the user’s own settings say nothing about it.
        let is_here = matches!(self.kind, SessionKind::Local) && self.connection().is_none();
        let host = (has_failed && is_here).then(|| ssh_command_parser::host(&finished.command)).flatten();
        if let Some(host) = host.filter(|host| host.other_options.is_empty()) {
            self.explain_login(host, cx);
        }
    }

    /// Whether the server has stopped answering. `ssh` itself only gives up much later.
    pub fn is_silent(&self) -> bool {
        self.is_silent
    }

    pub(super) fn watch_server(&mut self, cx: &mut Context<Self>) {
        self.watching = Some(cx.spawn(async move |this, cx| {
            let background = cx.background_executor().clone();
            loop {
                pause(CHECK_INTERVAL, cx).await;
                let Ok(files) = this.update(cx, |this, _| {
                    // Behind a file that is being copied, an answer may take long.
                    this.files.clone().filter(|_| !this.is_transferring())
                }) else {
                    return;
                };
                let Some(files) = files else { continue };
                // Any answer will do, also an error.
                let mut answer = background.spawn(async move { drop(files.info("/")) }).fuse();
                let is_late = futures::select_biased! {
                    _ = answer => false,
                    _ = background.timer(PATIENCE).fuse() => true,
                };
                if is_late {
                    // One folder on a network drive that is gone stops all access to files, but nothing else.
                    loop {
                        let Ok(connection) = this.update(cx, |this, _| this.connection().cloned()) else { return };
                        let Some(connection) = connection else { break };
                        let is_silent = !background.spawn(async move { connection.answers(PATIENCE) }).await;
                        if this.update(cx, |this, cx| this.set_silent(is_silent, cx)).is_err() {
                            return;
                        }
                        futures::select_biased! {
                            _ = answer => break,
                            _ = background.timer(CHECK_INTERVAL).fuse() => {}
                        }
                    }
                }
                if this.update(cx, |this, cx| this.set_silent(false, cx)).is_err() {
                    return;
                }
            }
        }));
    }

    fn set_silent(&mut self, is_silent: bool, cx: &mut Context<Self>) {
        if self.is_silent != is_silent {
            self.is_silent = is_silent;
            cx.notify();
        }
    }
}
