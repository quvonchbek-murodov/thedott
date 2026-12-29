mod administrator;
mod agent;
mod agent_turns;
mod attempt;
mod aws;
mod branch;
mod check;
mod cluster;
mod docker;
mod document;
mod documents;
mod file_marks;
mod file_tree;
mod keeping;
mod kubernetes;
mod language;
mod log;
mod monitor;
mod pasted_files;
mod queue;
mod reconnect;
mod review;
mod shared_codex;
mod shell;
mod transfers;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use futures::channel::oneshot;
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::file_item::file_name;
use thedott_core::models::{Bookmark, HostColor, SshHost};
use thedott_core::services::agent_sessions::context::ContextSize;
use thedott_core::services::agent_sessions::limits::Limit;
use thedott_core::services::command_help::Help;
use thedott_core::services::file_comparison::Computer;
use thedott_core::services::git_branch::Checkout;
use thedott_core::services::login_problems::LoginProblem;
use thedott_core::services::tmux::{self, TmuxSession};
use thedott_core::services::{
    FileService, KeepAwake, LocalFileService, RemoteFileService, Repository, SshConnection, app_paths, file_to_edit,
    secrets, shell_integration, worktree_ports,
};

pub use attempt::Attempt;
use aws::Aws;
pub use check::{Check, CheckState};
pub use cluster::{ClusterMonitor, GlanceState, Scope};
pub use docker::DockerMonitor;
pub use document::{Document, Reading};
use documents::OpenRequest;
use file_marks::FileMarks;
pub use file_tree::{FileTree, Row};
use kubernetes::Kubernetes;
pub use log::{Log, LogTimeline};
pub use monitor::{Monitor, pause};
pub use queue::Hold;
use queue::Queue;
pub use reconnect::ATTEMPTS as RECONNECT_ATTEMPTS;
use review::Kept as ReviewKept;
pub use review::{CommitRequested, History, Outcome as ReviewOutcome, Review, Row as ReviewRow, Turn};
pub use shared_codex::SharedCodexNotice;
pub use transfers::Transfer;

use crate::prompt;
use crate::saved_state::{SavedDocument, SavedTerminal};
use crate::settings::Settings;
use crate::stores::Stores;
use crate::terminal::{FinishedCommand, Process, TerminalView};

#[expect(clippy::large_enum_variant, reason = "there are only ever a few of these")]
#[derive(Clone)]
pub enum SessionKind {
    Local,
    Ssh(SshHost),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    /// Starts when it is first shown.
    Waiting,
    Connecting,
    Running,
    /// The connection was cut off, and it will be tried again.
    Lost,
    Ended,
}

pub enum SessionEvent {
    /// The shell has ended and there is nothing left to show.
    Finished,
    CommandFinished(FinishedCommand),
    /// The user should read this if they are looking at something else.
    Notice(String),
    /// To be passed on to an agent.
    Send(String),
    /// The comments on the changes are to be passed on to an agent.
    SendComments,
    /// Another agent is to look at the changes.
    SecondOpinion,
    /// A program wants the user to look, and can’t be asked later whether it still does.
    Attention,
    /// It is time to try a lost connection again.
    Retry,
}

/// One terminal, on this Mac or a server, with its files and open documents.
pub struct Session {
    kind: SessionKind,
    /// The name the user gave it.
    name: Option<String>,
    status: SessionStatus,
    pub terminal: Entity<TerminalView>,
    pub tree: Entity<FileTree>,
    files: Option<Arc<dyn FileService>>,
    /// The server `files` belongs to, or `None` for this Mac.
    server: Option<String>,
    /// Whether the user of the server may do everything.
    is_root: bool,
    files_error: Option<&'static str>,
    documents: Vec<Entity<Document>>,
    active_document: Option<Entity<Document>>,
    /// Files from last time that aren’t open again yet, with text that may be nowhere else.
    unopened: Vec<SavedDocument>,
    /// How many of those with such text the user has been told of.
    known_drafts: Vec<(Option<String>, String)>,
    /// Whether the user last typed in the editor and not in the shell.
    was_in_editor: bool,
    /// A host the user connected to by typing `ssh`, offered for saving.
    suggested_host: Option<SshHost>,
    /// Work that was left on the server, offered at the first prompt after the login.
    offered_tmux: Option<TmuxSession>,
    /// What helps after the last command, which has failed.
    offered_help: Option<Help>,
    stores: Stores,
    connection: Option<Arc<SshConnection>>,
    /// The login of another terminal, to be used instead of asking the user to log in again.
    shared_connection: Option<Arc<SshConnection>>,
    connecting: Option<Task<()>>,
    requests: VecDeque<OpenRequest>,
    opening: Option<Task<()>>,
    local_directory: Option<String>,
    server_directory: Option<String>,
    /// What git has in the folder of the shell.
    checkout: Option<Checkout>,
    finding_branch: Option<Task<()>>,
    /// The host’s command to run at the first prompt.
    start_command: Option<String>,
    /// Put at the prompt when there is nothing to run first.
    proposed_command: Option<String>,
    /// What was put at this prompt and hasn’t been run yet, so that quitting now doesn’t lose it.
    waiting_command: Option<String>,
    starting: Option<Task<()>>,
    reloading: Option<Task<()>>,
    /// Hears how the `sudo` that saves a file ends.
    administrator_command: Option<oneshot::Sender<()>>,
    /// What to bring back from last time, until that is done.
    restoring: Option<SavedTerminal>,
    transfers: Vec<Transfer>,
    last_transfer: usize,
    /// Where to go on after the connection was lost.
    lost_directory: Option<String>,
    /// The overview was open when the connection was lost, so it opens again after the next login.
    has_lost_monitor: bool,
    /// The user has asked to close it, and nothing can be seen until a file is saved.
    is_waiting_for_save: bool,
    /// How often the lost connection has been tried again.
    attempts: usize,
    retrying: Option<Task<()>>,
    login_problem: Option<LoginProblem>,
    explaining: Option<Task<()>>,
    /// Checks now and then that the server still answers.
    watching: Option<Task<()>>,
    is_silent: bool,
    /// When the login worked, so that it can be shared.
    connected_since: Option<Instant>,
    /// Whether a command ended well or not, while the user was looking at something else.
    unseen_result: Option<bool>,
    /// The files around the shell, once they have been looked at.
    repository: Option<Arc<Repository>>,
    /// How the files were when the agent last started to work.
    turn: Option<String>,
    /// That turn and the ones before it, the latest last.
    turns: Vec<Turn>,
    /// Whether the agent is still at it, as far as is known.
    is_in_turn: bool,
    file_marks: FileMarks,
    remembering: Option<Task<()>>,
    counting: Option<Task<()>>,
    /// How many lines the agent has added and removed in its last turn.
    turn_changes: Option<(usize, usize)>,
    /// How the user’s check of the project went after that, or that it is running.
    check: Option<Check>,
    queue: Queue,
    attempt: Option<Attempt>,
    /// The process number of an agent, and how many tokens its conversation takes up.
    context_size: Option<(i32, ContextSize)>,
    /// How much of the plan is used, by the same process.
    limits: Option<(i32, Vec<Limit>)>,
    /// The command that goes on with its conversation, by the same process. Finding it can take a while.
    continue_command: Option<(i32, String)>,
    measuring: Option<Task<()>>,
    codex: agent_turns::CodexState,
    shared_codex: shared_codex::SharedCodex,
    review: Option<Entity<Review>>,
    /// What the user hasn’t finished in the changes that were closed.
    /// One for each repository.
    kept_reviews: Vec<ReviewKept>,
    /// Changes that were closed while files were being discarded, which can only be brought back once that is done.
    changing_review: Option<Entity<Review>>,
    monitor: Option<Entity<Monitor>>,
    log: Option<Entity<Log>>,
    cluster: Option<Entity<ClusterMonitor>>,
    docker: Option<Entity<DockerMonitor>>,
    kubernetes: Kubernetes,
    aws: Aws,
    wants_attention: bool,
    last_notice: Option<Instant>,
    /// Since when the program has been doing what it says.
    status_since: Option<SystemTime>,
    counting_time: Option<Task<()>>,
    keep_awake: Option<KeepAwake>,
}

impl EventEmitter<SessionEvent> for Session {}

impl Session {
    pub fn new(kind: SessionKind, stores: Stores, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let terminal = cx.new(|cx| TerminalView::new(stores.history.clone(), cx));
        cx.subscribe_in(&terminal, window, Self::terminal_event).detach();
        // These also tell when another window or app comes to the front.
        let focus = terminal.focus_handle(cx);
        cx.on_focus_in(&focus, window, |this, _, cx| {
            this.was_in_editor = false;
            this.terminal.update(cx, |terminal, _| terminal.report_focus(true))
        })
        .detach();
        cx.on_focus_out(&focus, window, |this, _, _, cx| {
            this.terminal.update(cx, |terminal, _| terminal.report_focus(false))
        })
        .detach();
        cx.on_release(|this, cx| this.stop(cx)).detach();
        Self {
            kind,
            name: None,
            status: SessionStatus::Waiting,
            terminal,
            tree: cx.new(|_| FileTree::default()),
            files: None,
            server: None,
            is_root: false,
            files_error: None,
            documents: Vec::new(),
            active_document: None,
            unopened: Vec::new(),
            known_drafts: Vec::new(),
            was_in_editor: false,
            suggested_host: None,
            offered_tmux: None,
            offered_help: None,
            stores,
            connection: None,
            shared_connection: None,
            connecting: None,
            requests: VecDeque::new(),
            opening: None,
            local_directory: None,
            server_directory: None,
            checkout: None,
            finding_branch: None,
            start_command: None,
            proposed_command: None,
            waiting_command: None,
            starting: None,
            reloading: None,
            administrator_command: None,
            restoring: None,
            transfers: Vec::new(),
            last_transfer: 0,
            lost_directory: None,
            has_lost_monitor: false,
            is_waiting_for_save: false,
            attempts: 0,
            retrying: None,
            login_problem: None,
            explaining: None,
            watching: None,
            is_silent: false,
            connected_since: None,
            unseen_result: None,
            repository: None,
            turn: None,
            turns: Vec::new(),
            is_in_turn: false,
            file_marks: FileMarks::default(),
            remembering: None,
            counting: None,
            turn_changes: None,
            check: None,
            queue: Queue::default(),
            attempt: None,
            context_size: None,
            limits: None,
            continue_command: None,
            measuring: None,
            codex: agent_turns::CodexState::default(),
            shared_codex: shared_codex::SharedCodex::default(),
            review: None,
            kept_reviews: Vec::new(),
            changing_review: None,
            monitor: None,
            log: None,
            cluster: None,
            docker: None,
            kubernetes: Kubernetes::default(),
            aws: Aws::default(),
            wants_attention: false,
            last_notice: None,
            status_since: None,
            counting_time: None,
            keep_awake: None,
        }
    }

    /// Continues where a terminal was when the app quit.
    pub fn restore(saved: SavedTerminal, stores: Stores, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kind = match &saved.host {
            None => SessionKind::Local,
            // The host may have been edited in another window since.
            Some(host) => {
                let current = stores.hosts.read(cx).hosts().iter().find(|current| current.id == host.id);
                SessionKind::Ssh(current.unwrap_or(host).clone())
            }
        };
        Self {
            name: saved.name.clone(),
            proposed_command: saved.resume_command.clone(),
            queue: Self::restore_queue(saved.queue.clone()),
            attempt: saved.attempt.clone(),
            restoring: Some(saved),
            ..Self::new(kind, stores, window, cx)
        }
    }

    /// Puts this at the first prompt, for the user to check and run.
    pub fn propose_at_start(&mut self, command: String) {
        self.proposed_command = Some(command);
    }

    /// Runs this at the first prompt.
    pub fn start_with(&mut self, command: String) {
        self.start_command = Some(command);
    }

    /// Uses the login of another terminal on the same server.
    pub fn share(&mut self, connection: Arc<SshConnection>) {
        self.shared_connection = Some(connection);
    }

    /// `keeps_drafts` tells whether text that isn’t saved is to come back, also of the files that are open.
    pub fn saved(&self, keeps_drafts: bool, cx: &App) -> SavedTerminal {
        if let Some(saved) = &self.restoring {
            // The queue may have changed while the user was logging in.
            return SavedTerminal {
                name: self.name.clone(),
                attempt: self.attempt.clone(),
                queue: self.queue_to_save(),
                ..saved.clone()
            };
        }
        let host = self.host().cloned();
        let documents = self.documents.iter().map(|document| {
            let document = document.read(cx);
            SavedDocument {
                path: document.path.clone(),
                is_on_server: document.server.is_some(),
                server: document.server.clone(),
                line: document.line(cx),
                draft: document.draft(cx).filter(|_| keeps_drafts),
            }
        });
        let documents = documents.chain(self.unopened.iter().cloned());
        let active = self.documents.iter().position(|document| self.active_document.as_ref() == Some(document));
        let proposed = || self.proposed_command.as_ref().or(self.waiting_command.as_ref()).cloned();
        SavedTerminal {
            name: self.name.clone(),
            directory: if host.is_some() {
                self.server_directory.clone().or_else(|| self.lost_directory.clone())
            } else {
                self.local_directory.clone()
            },
            host,
            resume_command: self.resume_command(cx).or_else(proposed),
            attempt: self.attempt.clone(),
            queue: self.queue_to_save(),
            documents: documents.collect(),
            active_document: active.unwrap_or(0),
            kept: None,
        }
    }

    fn queue_to_save(&self) -> Vec<String> {
        // They are kept as plain text.
        self.queued().iter().filter(|message| secrets::first_place(message).is_none()).cloned().collect()
    }

    /// The server the shell in front is on, or `None` for this Mac.
    pub fn host(&self) -> Option<&SshHost> {
        match &self.kind {
            SessionKind::Ssh(host) => Some(host),
            SessionKind::Local => self.connection.as_ref().map(|connection| &connection.host),
        }
    }

    /// The login, once it can be shared.
    pub fn connection(&self) -> Option<&Arc<SshConnection>> {
        self.connection.as_ref().filter(|_| self.connected_since.is_some())
    }

    /// Whether something can be asked of the computer that this terminal is for. Without a login, a server can’t, and
    /// what this Mac says would be taken for its answer.
    pub fn is_reachable(&self) -> bool {
        self.host().is_none() || self.connection().is_some()
    }

    /// The label the user gave the server, also when they typed `ssh` to get there.
    pub fn color(&self, cx: &App) -> Option<HostColor> {
        self.saved_host(cx)?.color
    }

    /// Whether to ask before a command that could break something.
    pub fn is_protected(&self, cx: &App) -> bool {
        self.saved_host(cx).is_some_and(|host| host.is_protected)
    }

    fn saved_host<'a>(&self, cx: &'a App) -> Option<&'a SshHost> {
        let host = self.host()?;
        let saved = self.stores.hosts.read(cx).hosts();
        saved.iter().find(|saved| saved.id == host.id || saved.is_same_target(host))
    }

    /// Takes over what the user has changed about the host, for the next login.
    pub fn refresh_host(&mut self, cx: &mut App) {
        let SessionKind::Ssh(host) = &mut self.kind else { return };
        let saved = self.stores.hosts.read(cx).hosts().iter().find(|saved| saved.id == host.id).cloned();
        let Some(saved) = saved else { return };
        let old = std::mem::replace(host, saved);
        let (before, now) = (old.full_name(), host.full_name());
        // Only the way there is new, so its files are still the same ones.
        if old.summary() == host.summary() && before != now {
            for document in &self.documents {
                document.update(cx, |document, _| {
                    if document.server.as_ref() == Some(&before) {
                        document.server = Some(now.clone());
                    }
                });
            }
            for document in self.unopened.iter_mut().filter(|document| document.server.as_ref() == Some(&before)) {
                document.server = Some(now.clone());
            }
        }
    }

    /// A bookmark for a folder where this terminal is.
    pub fn bookmark(&self, path: String) -> Bookmark {
        Bookmark { host: self.host().cloned(), path }
    }

    /// `None` while the terminal has no files.
    pub fn computer(&self, cx: &App) -> Option<Computer> {
        let folder = self.directory().or(self.tree.read(cx).root())?;
        Some(Computer { folder: self.bookmark(folder.into()), files: self.files()?.clone() })
    }

    /// Changes to a folder. While a command is running, only the file panel goes there, so that has to be open.
    pub fn go_to(&mut self, directory: String, cx: &mut Context<Self>) {
        if self.is_at_prompt(cx) {
            // The space in front keeps it out of the history.
            let command = format!(" {}", shell_integration::go_to(&directory));
            self.terminal.update(cx, |terminal, cx| terminal.run(&command, cx));
        } else if self.files.is_some() {
            self.show_directory(directory, cx);
            Settings::update(cx, |settings| settings.shows_files = true);
        }
    }

    /// Shows what is added to a file, such as a log, in the terminal.
    pub fn follow(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_at_prompt(cx) {
            self.terminal.update(cx, |terminal, cx| terminal.run(&shell_integration::follow(path), cx));
            self.focus_terminal(window, cx);
        }
    }

    /// Whether the shell waits for a command on the computer that the files are on.
    pub fn is_at_prompt(&self, cx: &App) -> bool {
        let is_on_server = self.connection.is_some();
        self.status == SessionStatus::Running && self.terminal.read(cx).is_at_prompt_on(is_on_server)
    }

    pub fn unseen_result(&self) -> Option<bool> {
        self.unseen_result
    }

    pub fn set_unseen_result(&mut self, result: Option<bool>, cx: &mut Context<Self>) {
        if self.unseen_result != result {
            self.unseen_result = result;
            cx.notify();
        }
    }

    pub fn rename(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        self.name = name;
        cx.notify();
    }

    pub fn has_own_name(&self) -> bool {
        self.name.is_some()
    }

    pub fn title(&self) -> String {
        if let Some(name) = &self.name {
            return name.clone();
        }
        match &self.kind {
            SessionKind::Local => match (&self.server, file_name(&self.subtitle())) {
                (Some(server), _) => server.clone(),
                // The shell hasn’t said yet where it is.
                (None, "") => "Terminal".into(),
                (None, folder) => folder.into(),
            },
            SessionKind::Ssh(host) => host.display_name().into(),
        }
    }

    /// Where the shell in front is, on the Mac or the server.
    pub fn directory(&self) -> Option<&str> {
        if let Some(saved) = &self.restoring {
            return saved.directory.as_deref();
        }
        if self.connection.is_none() { self.local_directory.as_deref() } else { self.server_directory.as_deref() }
    }

    pub fn subtitle(&self) -> String {
        let path = self.directory().unwrap_or_default();
        // "~" would be this Mac's home folder, so server paths stay as they are.
        let is_local = self.connection.is_none() && matches!(self.kind, SessionKind::Local);
        if is_local { app_paths::abbreviate_home(path) } else { path.into() }
    }

    pub fn status(&self) -> SessionStatus {
        self.status
    }

    pub fn files(&self) -> Option<&Arc<dyn FileService>> {
        self.files.as_ref()
    }

    /// The server that `files` is on, or `None` for this Mac.
    pub fn server(&self) -> Option<&str> {
        self.server.as_deref()
    }

    pub fn files_error(&self) -> Option<&'static str> {
        self.files_error
    }

    pub fn documents(&self) -> &[Entity<Document>] {
        &self.documents
    }

    pub fn active_document(&self) -> Option<&Entity<Document>> {
        self.active_document.as_ref()
    }

    /// The server that it was opened for, also while there is no connection.
    pub fn intended_host(&self) -> Option<&SshHost> {
        match &self.kind {
            SessionKind::Local => None,
            SessionKind::Ssh(host) => Some(host),
        }
    }

    pub fn suggested_host(&self) -> Option<&SshHost> {
        self.suggested_host.as_ref()
    }

    pub fn take_suggested_host(&mut self, cx: &mut Context<Self>) -> Option<SshHost> {
        cx.notify();
        self.suggested_host.take()
    }

    /// Only while the prompt is free for it.
    pub fn offered_tmux(&self, cx: &App) -> Option<&TmuxSession> {
        self.offered_tmux.as_ref().filter(|_| self.waiting_command.is_none() && self.is_at_prompt(cx))
    }

    pub fn offered_help(&self, cx: &App) -> Option<&Help> {
        self.offered_help.as_ref().filter(|_| self.is_at_prompt(cx))
    }

    pub fn take_offered_help(&mut self, cx: &mut Context<Self>) -> Option<Help> {
        cx.notify();
        self.offered_help.take()
    }

    pub fn take_offered_tmux(&mut self, cx: &mut Context<Self>) -> Option<TmuxSession> {
        cx.notify();
        self.offered_tmux.take()
    }

    /// Whether the shell runs here, with no `ssh` typed in it.
    pub fn is_on_this_mac(&self) -> bool {
        matches!(self.kind, SessionKind::Local) && self.server.is_none()
    }

    pub fn has_unsaved_changes(&self, cx: &App) -> bool {
        self.documents.iter().any(|document| document.read(cx).is_dirty())
    }

    pub fn needs_confirmation(&self, cx: &App) -> bool {
        self.has_unfinished_files(cx) || self.running_program(cx).is_some() || self.has_unopened_draft()
    }

    pub fn has_unfinished_files(&self, cx: &App) -> bool {
        self.has_undecided_files(cx) || self.is_transferring() || self.is_saving(cx)
    }

    pub fn has_undecided_files(&self, cx: &App) -> bool {
        self.documents.iter().any(|document| document.read(cx).is_undecided())
    }

    fn is_saving(&self, cx: &App) -> bool {
        self.documents.iter().any(|document| document.read(cx).is_saving())
    }

    pub fn is_waiting_for_save(&self) -> bool {
        self.is_waiting_for_save
    }

    pub fn has_unopened_draft(&self) -> bool {
        self.unopened_draft().is_some()
    }

    /// A file with text that was typed last time, never saved, and can’t be shown yet.
    fn unopened_draft(&self) -> Option<&SavedDocument> {
        let restoring = self.restoring.iter().flat_map(|saved| &saved.documents);
        restoring.chain(&self.unopened).find(|document| document.draft.is_some())
    }

    /// Such a file that needs another server than the one this terminal is on, if the user doesn’t know of it yet.
    pub fn draft_for_elsewhere(&self) -> Option<&SavedDocument> {
        let is_reachable = |document: &SavedDocument| {
            !document.is_on_server || document.server == self.server && self.server.is_some()
        };
        let is_known = |document: &SavedDocument| {
            self.known_drafts.iter().any(|(server, path)| (server, path) == (&document.server, &document.path))
        };
        let mut waiting = self.unopened.iter().filter(|document| document.draft.is_some());
        waiting
            .find(|document| !is_reachable(document) && !is_known(document))
            .filter(|_| self.connecting.is_none() || self.server.is_some())
    }

    pub fn pass_draft(&mut self, cx: &mut Context<Self>) {
        let shown = self.draft_for_elsewhere().map(|document| (document.server.clone(), document.path.clone()));
        self.known_drafts.extend(shown);
        cx.notify();
    }

    /// The command that would end with this terminal.
    pub fn running_program<'a>(&self, cx: &'a App) -> Option<&'a str> {
        self.terminal.read(cx).running_command().filter(|_| self.status != SessionStatus::Ended)
    }

    // Lifecycle

    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(directory) = self.server_directory.take() {
            self.lost_directory = Some(directory);
        }
        self.has_lost_monitor |= self.host().is_some() && self.monitor.is_some();
        // An `ssh` that was typed and hangs takes its shell with it, but the user wants to go back to the server.
        // With options that can’t be repeated, only the user can log in again.
        if self.is_silent
            && let Some(host) = self.host().filter(|host| host.other_options.is_empty()).cloned()
        {
            self.kind = SessionKind::Ssh(host);
        }
        self.disconnect(cx);
        if let Some(place) = self.kept_program().cloned() {
            return self.resume(place, window, cx);
        }
        self.retrying = None;
        // The old login may still seem to be there, if the server has only stopped answering.
        self.end_with_terminal(cx);
        self.dismiss_login_problem(cx);
        self.status = SessionStatus::Connecting;
        self.files_error = None;
        if let Err(error) = self.launch(window, cx) {
            self.status = SessionStatus::Ended;
            prompt::show_error("The terminal couldn’t start", &error.to_string(), window, cx);
        }
        cx.notify();
    }

    fn launch(&mut self, window: &mut Window, cx: &mut Context<Self>) -> anyhow::Result<()> {
        match self.kind.clone() {
            SessionKind::Local => {
                let saved = self.restoring.take();
                if let Some(saved) = &saved {
                    self.unopened = saved.documents.clone();
                }
                if let Some(directory) = saved.as_ref().and_then(|saved| saved.directory.clone()) {
                    self.local_directory = Some(directory);
                }
                let last = self.local_directory.take().filter(|directory| Path::new(directory).is_dir());
                let directory = last.map_or_else(app_paths::home, PathBuf::from);
                self.local_directory = Some(directory.to_string_lossy().into());
                let mut launch = shell_integration::local_launch(Settings::get(cx).shows_claude_limits)?;
                if Settings::get(cx).edits_for_programs
                    && let Some(editor) = file_to_edit::command()
                {
                    // Not `VISUAL`, which would go before an `EDITOR` of the user.
                    launch.environment.insert("EDITOR".into(), editor);
                }
                worktree_ports::set(&Settings::get(cx).worktree_ports, &directory, &mut launch.environment);
                let process = Process {
                    executable: launch.executable,
                    arguments: launch.arguments,
                    environment: launch.environment,
                    directory,
                };
                self.terminal.update(cx, |terminal, cx| terminal.start(process, cx))?;
                self.status = SessionStatus::Running;
                self.show_local_files(cx);
                self.remove_leftovers(cx);
                match saved {
                    Some(saved) => self.reopen(saved, window, cx),
                    None => self.open_unopened(window, cx),
                }
            }
            SessionKind::Ssh(host) => {
                // Another terminal with the same login has already offered it, and a command to start with goes first.
                let offers_tmux =
                    self.shared_connection.is_none() && self.start_command.is_none() && host.start_command.is_empty();
                let connection = match self.shared_connection.take() {
                    Some(connection) => connection,
                    None => Arc::new(SshConnection::new(host.clone())?),
                };
                let saved = self.restoring.as_ref().and_then(|saved| saved.directory.as_deref());
                let directory = saved.or(self.lost_directory.as_deref()).or(host.first_directory());
                let process = Process {
                    executable: SshConnection::EXECUTABLE.into(),
                    arguments: connection.terminal_arguments(directory),
                    environment: shell_integration::terminal_environment(),
                    directory: app_paths::home(),
                };
                self.terminal.update(cx, |terminal, cx| terminal.start(process, cx))?;
                // A task for an agent goes before what the host usually starts with.
                self.start_command =
                    self.start_command.take().or(Some(host.start_command)).filter(|command| !command.is_empty());
                self.open_files(connection, offers_tmux, window, cx);
            }
        }
        Ok(())
    }

    fn stop(&mut self, cx: &mut App) {
        for transfer in &self.transfers {
            transfer.progress.cancel();
        }
        self.end_with_terminal(cx);
        self.terminal.update(cx, |terminal, _| terminal.stop());
        self.disconnect(cx);
    }

    fn disconnect(&mut self, cx: &mut App) {
        self.connecting = None;
        self.watching = None;
        self.is_silent = false;
        self.connected_since = None;
        self.monitor = None;
        self.docker = None;
        self.offered_tmux = None;
        self.offered_help = None;
        self.forget_cluster();
        let (files, connection) = (self.files.take(), self.connection.take());
        self.server = None;
        self.is_root = false;
        self.server_directory = None;
        self.finding_branch = None;
        self.starting = None;
        self.administrator_command = None;
        self.checkout = None;
        self.forget_repository(cx);
        if files.is_none() && connection.is_none() {
            return;
        }
        cx.background_executor()
            .spawn(async move {
                if let Some(files) = files {
                    files.close();
                }
                // Another terminal may still use the login.
                if let Some(connection) = connection.and_then(Arc::into_inner) {
                    connection.close();
                }
            })
            .detach();
    }

    fn show_local_files(&mut self, cx: &mut Context<Self>) {
        self.files = Some(Arc::new(LocalFileService));
        let directory = self.local_directory.clone().unwrap_or_else(|| app_paths::home().to_string_lossy().into());
        self.show_directory(directory, cx);
    }

    fn show_directory(&mut self, directory: String, cx: &mut Context<Self>) {
        let files = self.files.clone();
        self.tree.update(cx, |tree, cx| tree.show(directory, files, cx));
        self.update_branch(cx);
    }

    /// Waits for the user to finish logging in, however long that takes, then opens file access.
    fn open_files(
        &mut self,
        connection: Arc<SshConnection>,
        offers_tmux: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connection = Some(connection.clone());
        self.connecting = Some(cx.spawn_in(window, async move |this, cx| {
            let background = cx.background_executor().clone();
            loop {
                let connection = connection.clone();
                if background.spawn(async move { connection.is_ready() }).await {
                    break;
                }
                background.timer(Duration::from_millis(300)).await;
            }
            let connected = this.update(cx, |this, cx| {
                this.status = SessionStatus::Running;
                this.connected_since = Some(Instant::now());
                // It would cover the file that the user is writing in.
                let is_in_file = this.was_in_editor && this.active_document.is_some();
                if std::mem::take(&mut this.has_lost_monitor) && !this.has_pane() && !is_in_file {
                    this.toggle_monitor(cx);
                }
                cx.notify();
            });
            if connected.is_err() {
                return;
            }
            let (summary, server) = (connection.host.summary(), connection.host.full_name());
            let tmux_server = connection.clone();
            let opened = background
                .spawn(async move {
                    let opened = RemoteFileService::connect(&connection)
                        .and_then(|files| files.home_directory().map(|home| (files, home)));
                    opened.map_err(|_| connection.is_ready())
                })
                .await;
            // Fails only if the tab has been closed.
            let _ = this.update_in(cx, |this, window, cx| {
                // After another failure of the connection, they are still to be opened the next time.
                let mut saved = this.restoring.take_if(|_| !matches!(opened, Err(false)));
                // Older versions didn’t say how the server was reached.
                let documents = saved.iter_mut().flat_map(|saved| &mut saved.documents).chain(&mut this.unopened);
                for document in documents.filter(|document| document.server.as_ref() == Some(&summary)) {
                    document.server = Some(server.clone());
                }
                match opened {
                    Ok((files, home)) => {
                        this.files = Some(Arc::new(files));
                        this.server = Some(server);
                        // The name may only be in the user’s SSH settings.
                        this.is_root = home == "/root" || this.host().is_some_and(|host| host.user == "root");
                        let directory = this.server_directory.clone().unwrap_or(home);
                        this.show_directory(directory, cx);
                        this.watch_server(cx);
                        this.remove_leftovers(cx);
                        match saved {
                            Some(saved) => this.reopen(saved, window, cx),
                            None => this.open_unopened(window, cx),
                        }
                    }
                    Err(is_connected) => {
                        if let Some(saved) = saved {
                            this.unopened = saved.documents;
                        }
                        this.files_error = Some(if is_connected {
                            "This server doesn’t offer file access (SFTP). The terminal still works."
                        } else {
                            "The connection was lost before the files could be read."
                        });
                    }
                }
                cx.notify();
            });
            if !offers_tmux {
                return;
            }
            let left = background.spawn(async move { tmux::latest_detached(&tmux_server) }).await;
            // Fails only if the tab has been closed.
            let _ = this.update(cx, |this, cx| {
                // Somebody who is already busy, perhaps in that session, needs no offer.
                this.offered_tmux = left.filter(|_| this.terminal.read(cx).running_command().is_none());
                cx.notify();
            });
        }));
    }
}
