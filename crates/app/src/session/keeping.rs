use std::os::fd::OwnedFd;
use std::time::SystemTime;

use anyhow::Context as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use thedott_core::services::agent_sessions::turns;
use thedott_core::services::kubectl::Environment;
use thedott_core::services::program_keeper::{self, Place};
use thedott_core::services::shell_integration::ReportKeys;
use thedott_core::services::{KeptLogin, SshConnection};

use super::{Session, SessionKind, SessionStatus};
use crate::settings::Settings;
use crate::terminal::{KeptTerminal, Palette};

/// What a session needs to go on with its program after the app was closed. The next version of the app may be the one
/// that reads this, so whatever is added here or below needs a default.
#[derive(Serialize, Deserialize)]
struct KeptSession {
    terminal: Option<KeptTerminal>,
    /// Whether the shell is on this Mac, also if `ssh` was typed in it.
    is_local: bool,
    local_directory: Option<String>,
    server_directory: Option<String>,
    login: Option<KeptLogin>,
    #[serde(default)]
    keys: ReportKeys,
    /// Of the shells on this Mac and on the server.
    #[serde(default)]
    environments: [Environment; 2],
    status_since: Option<SystemTime>,
    /// When it was given away, in seconds since 1970.
    #[serde(default = "turns::now")]
    given_away: i64,
}

/// Programs that go on while the app is closed.
impl Session {
    /// Where the program of this terminal has been running since the app was closed.
    pub fn kept_program(&self) -> Option<&Place> {
        self.restoring.as_ref()?.kept.as_ref()
    }

    /// Gives the program and the login away without ending them. `None` if nothing runs here.
    pub fn hand_over(&mut self, cx: &mut Context<Self>) -> Option<(OwnedFd, Vec<u8>)> {
        if self.status != SessionStatus::Running {
            return None;
        }
        let (program, terminal) = self.terminal.update(cx, |terminal, _| terminal.hand_over())?;
        self.status = SessionStatus::Ended;
        let connection = self.connection.take();
        let login = connection.as_ref().and_then(|connection| connection.keep());
        // The last one to let go of it would log out.
        std::mem::forget(connection);
        let kept = KeptSession {
            terminal: Some(terminal),
            is_local: matches!(self.kind, SessionKind::Local),
            local_directory: self.local_directory.clone(),
            server_directory: self.server_directory.clone(),
            login,
            keys: ReportKeys::current(),
            environments: self.environments(),
            status_since: self.status_since,
            given_away: turns::now(),
        };
        Some((program, serde_json::to_vec(&kept).ok()?))
    }

    /// Goes on with a program that was given away. If it is gone, for example since the Mac was restarted, this starts
    /// as usual.
    pub(super) fn resume(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        self.status = SessionStatus::Connecting;
        let (scrollback, palette) = (Settings::get(cx).scrollback, Palette::new(cx));
        let taking = cx.background_executor().spawn(async move {
            let kept = program_keeper::take(&place)?;
            let mut session: KeptSession = serde_json::from_slice(&kept.state)?;
            // Before it reads what they have printed.
            session.keys.clone().accept();
            let terminal = session.terminal.take().context("No terminal was kept")?;
            let terminal = terminal.resume(kept.terminal, &kept.output, kept.is_cut, scrollback, palette)?;
            anyhow::Ok((terminal, session))
        });
        self.connecting = Some(cx.spawn_in(window, async move |this, cx| {
            let taken = taking.await;
            // Fails only if the terminal has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(saved) = &mut this.restoring {
                    saved.kept = None;
                }
                let Ok((terminal, kept)) = taken else {
                    return this.start(window, cx);
                };
                this.terminal.update(cx, |view, cx| view.take_back(terminal, cx));
                this.status = SessionStatus::Running;
                // The agent that this would continue is still running.
                this.proposed_command = None;
                this.local_directory = kept.local_directory;
                if kept.is_local {
                    this.kind = SessionKind::Local;
                }
                if let Some(command) = this.terminal.read(cx).running_command().map(String::from) {
                    this.follow_turns(&command, kept.given_away, cx);
                }
                // The program may go on for long before it says something new.
                this.measure_context(cx);
                this.stay_awake(cx);
                let state = this.program_status(cx).map(|status| status.state);
                this.count_time(state, kept.status_since.unwrap_or_else(SystemTime::now), cx);
                match kept.login {
                    Some(login) => {
                        this.server_directory = kept.server_directory;
                        // This also opens the files from last time.
                        this.open_files(SshConnection::resume(login), false, window, cx);
                    }
                    None => {
                        this.show_local_files(cx);
                        if let Some(saved) = this.restoring.take() {
                            this.reopen(saved, window, cx);
                        }
                    }
                }
                this.restore_environments(kept.environments, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }
}
