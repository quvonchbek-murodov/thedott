use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui_kit::*;
use thedott_core::models::file_item::join;
use thedott_core::services::agent_sessions::turns;
use thedott_core::services::cluster_commands;
use thedott_core::services::risky_commands::Target;
use thedott_core::services::shell_events::ShellEvent;
use thedott_core::services::timeline::{self, DoneCommand};
use thedott_core::services::{
    SshConnection, coding_agents, command_help, command_help::Help, lent_server, ssh_command_parser,
};

use super::kubernetes::protected_risk;
use super::{Session, SessionEvent, SessionKind};
use crate::prompt;
use crate::settings::Settings;
use crate::terminal::{FinishedCommand, TerminalView, TerminalViewEvent};

/// The status after ⌃C.
const INTERRUPTED: i32 = 130;

/// The shell reports its prompt just before it starts to read keys.
const FIRST_KEY: Duration = Duration::from_millis(250);

/// Reacts to what happens in the terminal.
impl Session {
    pub(super) fn terminal_event(
        &mut self,
        _: &Entity<TerminalView>,
        event: &TerminalViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TerminalViewEvent::Shell { event, is_server } => self.shell_event(event, *is_server, window, cx),
            TerminalViewEvent::OpenPath(link) => self.open_link(link, window, cx),
            TerminalViewEvent::Finished(finished) => {
                let (place, _) = self.place();
                if finished.is_exact {
                    self.stores.history.update(cx, |history, _| {
                        history.finish(&finished.command, &place, finished.exit_status);
                    });
                    note_done(finished, false, cx);
                }
                self.look_again(false, window, cx);
                self.refresh_review(cx);
                self.cluster_command_finished(&finished.command, cx);
                self.offered_help =
                    finished.exit_status.filter(|status| ![0, INTERRUPTED].contains(status)).and_then(|_| {
                        // Agents write about failures that others had.
                        if coding_agents::agent_in(&finished.command).is_some() {
                            return None;
                        }
                        let output = self.terminal.read(cx).last_output()?;
                        let help = command_help::help(&finished.command, &output, self.host().is_some())?;
                        Some(Help { command: self.for_user(help.command), ..help })
                    });
                self.docker_command_finished(&finished.command, cx);
                if ["systemctl", "cron"].iter().any(|name| finished.command.contains(name))
                    && let Some(monitor) = &self.monitor
                {
                    monitor.update(cx, |monitor, _| monitor.look_at_all());
                }
                self.typed_login_ended(finished, cx);
                if coding_agents::agent_in(&finished.command).is_some() {
                    // What is left was meant for this agent, and not for the one that is started next.
                    self.pause_queue();
                    self.agent_quit(cx);
                }
                cx.emit(SessionEvent::CommandFinished(finished.clone()));
            }
            TerminalViewEvent::PastedImage(image) => self.pass_image(image, window, cx),
            TerminalViewEvent::PastedFiles(paths) => {
                if self.host().is_none() || self.runs_agent(cx) {
                    self.receive_dropped(paths, window, cx);
                }
            }
            // Nothing here changes with it.
            TerminalViewEvent::Printed => return,
            TerminalViewEvent::ReadOutput(prompt) => self.show_log(*prompt, window, cx),
            TerminalViewEvent::Send(text) => cx.emit(SessionEvent::Send(text.clone())),
            TerminalViewEvent::StatusChanged(previous) => self.status_changed(*previous, cx),
            TerminalViewEvent::Interrupted => self.interrupted(cx),
            TerminalViewEvent::DraftCleared => self.draft_cleared(cx),
            TerminalViewEvent::Answered => self.question_answered(cx),
            TerminalViewEvent::Notified(text) => self.program_notified(text.as_deref(), cx),
            TerminalViewEvent::Risky { command, risk } => self.confirm_risk(command.clone(), risk, window, cx),
            TerminalViewEvent::Exited { status, command } => {
                if let Some(finished) = command {
                    // Its status is that of the command before.
                    let is_wanted =
                        ["exit", "logout"].contains(&finished.command.split(' ').next().unwrap_or_default());
                    note_done(finished, *status != 0 && !is_wanted, cx);
                }
                if let Some(finished) = command {
                    self.agent_cut_off(&finished.command);
                }
                self.ended(*status, window, cx);
                // A closed local shell has nothing left to show; a server tab stays so the user can reconnect.
                let has_text = !self.documents.is_empty() || self.has_unopened_draft();
                if matches!(self.kind, SessionKind::Local) && !has_text {
                    cx.emit(SessionEvent::Finished);
                }
            }
        }
        let place = self.place();
        self.terminal.update(cx, |terminal, _| terminal.place = place);
        cx.notify();
    }

    /// The computer and folder the shell is in, as the command history knows them.
    fn place(&self) -> (String, String) {
        let place = self.connection.as_ref().map(|connection| connection.host.summary()).unwrap_or_default();
        (place, self.directory().unwrap_or_default().into())
    }

    fn shell_event(&mut self, event: &ShellEvent, is_server: bool, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ShellEvent::Prompt { .. } => {
                if is_server == self.connection.is_some()
                    && let Some(command) = self.administrator_command.take()
                {
                    // Nobody listens any more if the window has closed.
                    let _ = command.send(());
                }
                // The Mac's own prompt is back, so the typed `ssh` has ended.
                if !is_server && self.connection.is_some() {
                    // It is about this `ssh`.
                    let help = self.offered_help.take();
                    self.disconnect(cx);
                    self.offered_help = help;
                    if self.offered_help.as_ref().is_some_and(Help::is_plain_login)
                        && let Some(host) = &mut self.suggested_host
                    {
                        host.shell_integration = false;
                    }
                    self.files_error = None;
                    self.show_local_files(cx);
                    // If the login never came about, the files of this Mac still wait for it.
                    match self.restoring.take() {
                        Some(saved) => self.reopen(saved, window, cx),
                        None => self.open_unopened(window, cx),
                    }
                }
                self.waiting_command = None;
                if is_server == self.connection.is_some() {
                    if let Some(command) = self.start_command.take() {
                        self.run_first(command, cx);
                    } else if let Some(command) = self.proposed_command.take() {
                        self.propose(command, cx);
                    }
                }
                self.end_shared_codex_wait();
                // The last command may have switched to another one.
                self.update_branch(cx);
                self.update_context(cx);
            }
            ShellEvent::Execute { command, is_exact } => {
                self.dismiss_login_problem(cx);
                self.waiting_command = None;
                self.offered_tmux = None;
                self.offered_help = None;
                // Agents that don’t report their status are followed from here.
                if coding_agents::agent_in(command).is_some() {
                    self.begin_turn(cx);
                }
                self.follow_turns(command, turns::now(), cx);
                self.look_for_shared_codex(command, cx);
                self.cluster_command_started(cx);
                if Settings::get(cx).remembers_commands && *is_exact {
                    let (place, directory) = self.place();
                    self.stores.history.update(cx, |history, _| history.add(command, &place, &directory));
                }
            }
            ShellEvent::Login { socket_name, command } => {
                if is_server || !matches!(self.kind, SessionKind::Local) {
                    return;
                }
                let Some(host) = ssh_command_parser::host(command) else { return };
                // Shows a server's files while an `ssh` typed in this local shell is running.
                let Some(connection) = SshConnection::typed(host.clone(), socket_name) else { return };
                // A saved host can't hold other options, and without them it may be another server.
                if host.other_options.is_empty() && !self.stores.hosts.read(cx).contains(&host) {
                    self.suggested_host = Some(host);
                }
                self.disconnect(cx);
                self.open_files(Arc::new(connection), true, window, cx);
            }
            ShellEvent::Variable { name, value } => self.set_variable(name, value, is_server),
            ShellEvent::Directory(path) => {
                if is_server {
                    if self.connection.is_none() || self.server_directory.as_ref() == Some(path) {
                        return;
                    }
                    self.server_directory = Some(path.clone());
                    if self.server.is_some() {
                        self.show_directory(path.clone(), cx);
                    }
                } else if self.local_directory.as_ref() != Some(path) {
                    self.local_directory = Some(path.clone());
                    if self.connection.is_none() {
                        self.show_directory(path.clone(), cx);
                    }
                }
                // It is told after the prompt.
                self.directory_changed(cx);
            }
            ShellEvent::Open(path) => {
                if is_server == self.server.is_some() {
                    self.open(path.clone(), None, window, cx);
                }
            }
        }
    }

    /// Runs a command that could break something, after asking if the server or the cluster is protected.
    fn confirm_risk(&mut self, command: String, risk: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let (risks, protected) = (cluster_commands::risks(&command), self.protected_contexts(cx));
        let needs_context = !protected.is_empty() && risks.iter().any(|risk| risk.target == Target::Current);
        if !needs_context {
            let cluster = protected_risk(&risks, &protected, None);
            return self.ask_about_risk(command, risk, cluster, window, cx);
        }
        // Another terminal may have switched to another cluster since the last look.
        let kubectl = self.kubectl().filter(|kubectl| kubectl.environment.is_known());
        self.kubernetes.confirming = Some(cx.spawn_in(window, async move |this, cx| {
            let reading = cx.background_executor().spawn(async move { kubectl?.context().ok() });
            let current = reading.await;
            // Fails only if the terminal has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                let current = current.as_ref().map(|context| context.as_ref().map(|context| &*context.name));
                let cluster = protected_risk(&risks, &protected, current);
                this.ask_about_risk(command, risk, cluster, window, cx);
            });
        }));
    }

    /// `cluster` is the risk for a protected cluster and the name of its context, if that is known.
    fn ask_about_risk(
        &mut self,
        command: String,
        risk: &str,
        cluster: Option<(&'static str, Option<String>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let aws = self.protected_aws_risk(&command, cx).map(|(risk, profile)| match profile {
            Some(profile) => (format!("Run this with the AWS profile {profile}?"), risk.to_string()),
            None => {
                let unknown = "It can’t be told which AWS profile this is for, and it may be one you want to be asked \
                               about.";
                ("Run this on AWS?".into(), format!("{risk} {unknown}"))
            }
        });
        let (question, risk) = match (cluster, aws) {
            (Some((risk, Some(context))), _) => (format!("Run this on the cluster {context}?"), risk.to_string()),
            (Some((risk, None)), _) => {
                let unknown =
                    "It can’t be told which cluster this is for, and it may be one you want to be asked about.";
                ("Run this on a cluster?".into(), format!("{risk} {unknown}"))
            }
            (None, Some(asked)) => asked,
            _ if self.is_protected(cx) => (format!("Run this on {}?", self.title()), risk.to_string()),
            _ => return self.terminal.update(cx, |terminal, cx| terminal.submit(&command, cx)),
        };
        let detail = format!("{risk}\n\n{}", command.chars().take(300).collect::<String>());
        // Return pressed twice must not be enough, so it cancels.
        let answers = [PromptButton::cancel("Cancel"), PromptButton::new("Run")];
        let answer = window.prompt(PromptLevel::Warning, &question, Some(&detail), &answers, cx);
        let terminal = self.terminal.clone();
        cx.spawn(async move |_, cx| {
            if answer.await == Ok(1) {
                terminal.update(cx, |terminal, cx| terminal.submit(&command, cx));
            }
        })
        .detach();
    }

    fn run_first(&mut self, command: String, cx: &mut Context<Self>) {
        self.starting = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIRST_KEY).await;
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, cx| {
                if this.is_at_prompt(cx) {
                    this.terminal.update(cx, |terminal, cx| terminal.run(&command, cx));
                } else {
                    // Something typed during the login is running, so wait for the next prompt.
                    this.start_command = Some(command);
                }
            });
        }));
    }

    /// Puts a command at the prompt without running it.
    fn propose(&mut self, command: String, cx: &mut Context<Self>) {
        self.waiting_command = Some(command.clone());
        self.starting = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIRST_KEY).await;
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, cx| {
                if this.is_at_prompt(cx) {
                    this.terminal.update(cx, |terminal, cx| terminal.insert(&command, cx));
                } else {
                    // Something typed during the login is running, so wait for the next prompt.
                    this.proposed_command = Some(command);
                }
            });
        }));
    }

    /// Opens a path clicked in the terminal, such as `src/main.go:42`.
    fn open_link(&mut self, link: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (path, line) = split_line(link);
        if let Some(rest) = path.strip_prefix('~') {
            let (Some(files), rest) = (self.files.clone(), rest.to_string()) else { return };
            cx.spawn_in(window, async move |this, cx| {
                let home = cx.background_executor().spawn(async move { files.home_directory() }).await;
                // Fails only if the tab has been closed.
                let _ = this.update_in(cx, |this, window, cx| match home {
                    Ok(home) => this.open(home + &rest, line, window, cx),
                    Err(error) => prompt::show_error("The file couldn’t be opened", &error.to_string(), window, cx),
                });
            })
            .detach();
            return;
        }
        let path = if path.starts_with('/') {
            path.to_string()
        } else {
            join(self.directory().or(self.tree.read(cx).root()).unwrap_or("/"), path)
        };
        self.open(normalize(&path), line, window, cx);
    }
}

/// Splits `main.go:42` or `main.go:42:7` into the path and the line.
fn split_line(link: &str) -> (&str, Option<usize>) {
    let mut path = link.trim_end_matches(':');
    let mut numbers = Vec::new();
    while numbers.len() < 2
        && let Some((rest, number)) = path.rsplit_once(':')
        && let Ok(number) = number.parse()
        && !rest.is_empty()
    {
        numbers.push(number);
        path = rest;
    }
    (path, numbers.last().copied())
}

/// Removes `.` and `..` from an absolute path.
fn normalize(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

impl Session {
    /// Ends the running command with the terminal it is in, and puts it into the timeline.
    pub(super) fn end_with_terminal(&mut self, cx: &mut App) {
        let command = self.terminal.read(cx).running_command().map(String::from);
        if let Some(done) = self.cut_off(cx) {
            cx.background_executor().spawn(async { timeline::add(done) }).detach();
        }
        if let Some(command) = command {
            self.agent_cut_off(&command);
        }
    }

    /// An agent on a server ends with the connection, and can be continued after the next login.
    fn agent_cut_off(&mut self, command: &str) {
        let Some(agent) = coding_agents::agent_in(command) else { return };
        self.pause_queue();
        if let Some(own) = agent.resume_command {
            self.proposed_command = Some(coding_agents::as_started(command, own));
        }
    }

    /// Ends the running command, unless it was handed over, and tells what the timeline is to say about it.
    pub fn cut_off(&mut self, cx: &mut App) -> Option<DoneCommand> {
        let finished = self.terminal.update(cx, |terminal, _| terminal.cut_off())?;
        done_command(&finished, true, cx)
    }
}

/// Adds a command to the timeline.
fn note_done(finished: &FinishedCommand, is_cut_off: bool, cx: &App) {
    if let Some(done) = done_command(finished, is_cut_off, cx) {
        // Like the history, this is worth no message if it fails.
        cx.background_executor().spawn(async { timeline::add(done) }).detach();
    }
}

/// What the timeline is to say about a command. `None` if that is nothing.
fn done_command(finished: &FinishedCommand, is_cut_off: bool, cx: &App) -> Option<DoneCommand> {
    if !Settings::get(cx).remembers_commands || !finished.is_exact {
        return None;
    }
    let now = lent_server::now();
    let started = finished.started_at.and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok());
    let started = started.map_or(now, |time| time.as_secs());
    let (place, directory) = finished.place.clone();
    Some(DoneCommand {
        command: finished.command.clone(),
        place,
        directory,
        started,
        seconds: now.saturating_sub(started),
        exit_status: finished.exit_status,
        is_cut_off,
    })
}
