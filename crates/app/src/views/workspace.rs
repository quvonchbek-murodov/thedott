mod agents;
mod attempts;
mod conversation;
mod delivery;
mod dialogs;
mod notice;
mod panes;
mod snippets;
mod title_bar;
mod used_space;
mod worktrees;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use alacritty_terminal::index::Direction;
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::{Bookmark, SshHost};
use thedott_core::services::SshConnection;
use thedott_core::services::command_history::is_private;

use self::notice::ShownQuestion;
use super::file_search::LastSearch;
use super::files_panel::FilesPanel;
use super::sidebar;
use crate::actions::*;
use crate::app;
use crate::prompt;
use crate::saved_state::{SavedTerminal, SavedWindow};
use crate::session::{Session, SessionEvent, SessionKind, SessionStatus, pause};
use crate::settings::Settings;
use crate::stores::Stores;
use crate::terminal::{FinishedCommand, TerminalView};
use crate::theme;
use crate::ui::{self, card};
use crate::window_frame::WindowFrame;

/// Commands shorter than this end before the user has turned to something else.
const LONG_COMMAND: Duration = Duration::from_secs(10);

/// How often files that other programs may have changed are looked at.
const LOOK_INTERVAL: Duration = Duration::from_secs(3);

const SIDEBAR_WIDTH: Pixels = px(248.0);
const CENTER_MIN_WIDTH: Pixels = px(320.0);
const FILES_WIDTH: Pixels = px(264.0);
/// In a narrower window, only the sidebar or the files are shown beside the terminal.
const WIDTH_FOR_ALL: Pixels = px(832.0);

/// A window with its terminals. One of them is shown at a time, or two side by side.
pub struct Workspace {
    pub(super) sessions: Vec<Entity<Session>>,
    active: usize,
    /// Terminals shown side by side, the left one first.
    pairs: Vec<[Entity<Session>; 2]>,
    pub(super) stores: Stores,
    files_panel: Entity<FilesPanel>,
    layout: Entity<ResizableState>,
    dialog: Option<AnyView>,
    /// The dialog was opened while the keyboard was in the files.
    was_in_files: bool,
    last_file_search: LastSearch,
    /// What was written for a new agent before the dialog was closed.
    unsent_task: String,
    shown_question: Option<ShownQuestion>,
    is_close_confirmed: bool,
    /// Stays as it was saved until the window is shown.
    frame: Option<WindowFrame>,
    focus: FocusHandle,
}

impl Workspace {
    /// Shows the terminals of a saved window, or a new one.
    pub fn new(saved: Option<SavedWindow>, stores: Stores, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&stores.hosts, |_, _, cx| cx.notify()).detach();
        cx.observe(&stores.questions, |_, _, cx| cx.notify()).detach();
        cx.observe(&stores.bookmarks, |_, _, cx| cx.notify()).detach();
        cx.observe_window_appearance(window, |_, window, cx| theme::sync(Some(window), cx)).detach();
        // Without this, shortcuts would stop working once the field that was typed in has gone away.
        cx.on_focus_lost(window, |this, window, cx| {
            if this.dialog.is_none()
                && let Some(session) = this.session().cloned()
            {
                session.update(cx, |session, cx| session.focus_terminal(window, cx));
            }
        })
        .detach();
        cx.observe_window_bounds(window, |this, window, cx| this.note_frame(window, cx)).detach();
        cx.observe_window_display(window, |this, window, cx| this.note_frame(window, cx)).detach();
        // The list of hosts in ~/.ssh/config may have changed while another app was in front.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.note_frame(window, cx);
                this.stores.hosts.update(cx, |store, cx| {
                    store.reload_config();
                    cx.notify();
                });
                this.mark_seen(cx);
                for session in this.visible() {
                    session.update(cx, |session, cx| {
                        session.look_again(false, window, cx);
                        session.mark_changed_files(cx);
                        session.refresh_review(cx);
                    });
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                pause(LOOK_INTERVAL, cx).await;
                let looked = this.update_in(cx, |this, window, cx| {
                    if !window.visibility().is_visible() {
                        return;
                    }
                    for session in this.visible() {
                        // Behind another app, only what runs here is likely to change anything.
                        let is_running = session.read(cx).terminal.read(cx).running_command().is_some();
                        if is_running || window.is_window_active() {
                            session.update(cx, |session, cx| session.look_again(true, window, cx));
                        }
                    }
                });
                // An error means that the window has closed.
                if looked.is_err() {
                    return;
                }
            }
        })
        .detach();
        let workspace = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            workspace.update(cx, |this, cx| this.should_close(window, cx)).unwrap_or(true)
        });
        let this = cx.weak_entity();
        let files_panel = cx.new(|cx| FilesPanel::new(this, stores.clone(), cx));
        let files_focus = files_panel.read(cx).focus_handle().clone();
        cx.on_focus_out(&files_focus, window, |this, _, _, _| this.was_in_files = this.dialog.is_some()).detach();
        let mut this = Self {
            sessions: Vec::new(),
            active: 0,
            pairs: Vec::new(),
            stores,
            files_panel,
            layout: cx.new(Self::layout),
            dialog: None,
            was_in_files: false,
            last_file_search: LastSearch::default(),
            unsent_task: String::new(),
            shown_question: None,
            is_close_confirmed: false,
            frame: saved.as_ref().and_then(|saved| saved.frame.clone()),
            focus: cx.focus_handle(),
        };
        match saved.filter(|saved| !saved.terminals.is_empty()) {
            Some(saved) => {
                for terminal in saved.terminals {
                    let stores = this.stores.clone();
                    let session = cx.new(|cx| Session::restore(terminal, stores, window, cx));
                    this.add(session.clone(), this.sessions.len(), window, cx);
                    // It is running already, and the sidebar should show how it is doing.
                    if session.read(cx).kept_program().is_some() {
                        session.update(cx, |session, cx| session.start(window, cx));
                    }
                }
                for [left, right] in saved.pairs {
                    if let (Some(left), Some(right)) = (this.sessions.get(left), this.sessions.get(right))
                        && left != right
                    {
                        this.pairs.push([left.clone(), right.clone()]);
                    }
                }
                this.show(saved.active.min(this.sessions.len() - 1), window, cx);
            }
            None => this.open(SessionKind::Local, window, cx),
        }
        this
    }

    /// The widths of the sidebar, the terminal and the files. A panel that starts hidden would otherwise come up with
    /// its smallest width.
    fn layout(cx: &mut Context<ResizableState>) -> ResizableState {
        let mut layout = ResizableState::default();
        for width in [SIDEBAR_WIDTH, CENTER_MIN_WIDTH, FILES_WIDTH] {
            layout.insert_panel(Some(width), None, cx);
        }
        layout
    }

    /// In a narrow window, the files take the place of the sidebar.
    fn shows_sidebar(window_width: Pixels, cx: &App) -> bool {
        let settings = Settings::get(cx);
        settings.shows_sidebar && (!settings.shows_files || window_width >= WIDTH_FOR_ALL)
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, window: &mut Window, cx: &mut Context<Self>) {
        let width = window.viewport_size().width;
        let shows = !Self::shows_sidebar(width, cx);
        Settings::update(cx, |settings| {
            settings.shows_sidebar = shows;
            settings.shows_files &= !shows || width >= WIDTH_FOR_ALL;
        });
    }

    /// `keeps_drafts` as in `Session::saved`.
    pub fn saved(&self, keeps_drafts: bool, cx: &App) -> SavedWindow {
        let terminals = self.sessions.iter().map(|session| session.read(cx).saved(keeps_drafts, cx)).collect();
        let place = |session: &Entity<Session>| self.sessions.iter().position(|open| open == session);
        let pairs = self.pairs.iter().filter_map(|[left, right]| Some([place(left)?, place(right)?])).collect();
        SavedWindow { terminals, active: self.active, pairs, frame: self.frame.clone() }
    }

    pub fn frame(&self) -> Option<&WindowFrame> {
        self.frame.as_ref()
    }

    fn note_frame(&mut self, window: &Window, cx: &App) {
        if let Some(frame) = WindowFrame::of(window, cx) {
            self.frame = Some(frame);
        }
    }

    pub fn session(&self) -> Option<&Entity<Session>> {
        self.sessions.get(self.active)
    }

    pub fn sessions(&self) -> &[Entity<Session>] {
        &self.sessions
    }

    // Terminals

    pub fn open(&mut self, kind: SessionKind, window: &mut Window, cx: &mut Context<Self>) {
        let stores = self.stores.clone();
        let session = cx.new(|cx| Session::new(kind, stores, window, cx));
        self.add(session, self.sessions.len(), window, cx);
        self.show(self.sessions.len() - 1, window, cx);
    }

    /// The login of a terminal that is on this server already, so that the user isn't asked again.
    pub(super) fn login(&self, host: &SshHost, cx: &App) -> Option<Arc<SshConnection>> {
        let sessions = self.sessions.iter().map(|session| session.read(cx)).filter(|session| !session.is_silent());
        sessions.filter_map(Session::connection).find(|login| login.host.can_serve(host)).cloned()
    }

    /// Starts a terminal. Of several on the same server only one logs in, and the others then use its login.
    fn connect(&mut self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        session.update(cx, |session, cx| session.refresh_host(cx));
        let Some(host) = session.read(cx).host().cloned() else {
            return session.update(cx, |session, cx| session.start(window, cx));
        };
        let login = self.login(&host, cx);
        let attempts = session.read(cx).attempts();
        let is_ahead = |other: &Entity<Session>| {
            let state = other.read(cx);
            other != session
                && state.host().is_some_and(|other| other.can_serve(&host))
                && (state.status() == SessionStatus::Connecting
                    || (state.status() == SessionStatus::Lost && state.attempts() > attempts))
        };
        let must_wait = login.is_none() && self.sessions.iter().any(is_ahead);
        session.update(cx, |session, cx| {
            if must_wait {
                return session.postpone(window, cx);
            }
            if let Some(login) = login {
                session.share(login);
            }
            session.start(window, cx);
        });
    }

    /// Opens a terminal in a folder on this Mac or a server.
    fn open_at(
        &mut self,
        place: Bookmark,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Session> {
        let stores = self.stores.clone();
        let saved = SavedTerminal { host: place.host, directory: Some(place.path), ..SavedTerminal::default() };
        let session = cx.new(|cx| Session::restore(saved, stores, window, cx));
        self.add(session.clone(), index, window, cx);
        session
    }

    /// Opens a terminal in a folder on this Mac.
    pub fn open_folder(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.open_last(Bookmark { host: None, path }, None, window, cx);
    }

    /// Opens a terminal after the others and shows it. The command runs as soon as its shell is ready.
    pub(super) fn open_last(
        &mut self,
        place: Bookmark,
        command: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Session> {
        let session = self.open_at(place, self.sessions.len(), window, cx);
        if let Some(command) = command {
            session.update(cx, |session, _| session.start_with(command));
        }
        self.show(self.sessions.len() - 1, window, cx);
        session
    }

    /// Goes to a bookmarked folder, in the terminal in front if it is on the same computer.
    pub fn open_bookmark(&mut self, bookmark: Bookmark, window: &mut Window, cx: &mut Context<Self>) {
        let is_here = |session: &&Entity<Session>| {
            let session = session.read(cx);
            bookmark.is_on(session.host()) && session.status() == SessionStatus::Running
        };
        match self.session().filter(is_here).cloned() {
            Some(session) => session.update(cx, |session, cx| session.go_to(bookmark.path, cx)),
            None => {
                self.open_last(bookmark, None, window, cx);
            }
        }
    }

    fn add(&mut self, session: Entity<Session>, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        cx.observe_in(&session, window, |this, session, window, cx| {
            if this.session() == Some(&session) {
                this.update_window_title(window, cx);
            }
            cx.notify();
        })
        .detach();
        cx.subscribe_in(&session, window, |this, session, event: &SessionEvent, window, cx| match event {
            SessionEvent::Finished => this.remove(session, window, cx),
            SessionEvent::Retry => this.connect(session, window, cx),
            SessionEvent::Notice(text) => this.tell_user(session, text.clone(), window, cx),
            SessionEvent::Send(text) => {
                this.send_to_agent(session, text.clone(), None, window, cx);
            }
            SessionEvent::SendComments => this.send_comments(session, window, cx),
            SessionEvent::SecondOpinion => this.ask_second_opinion(session, window, cx),
            SessionEvent::Attention => {
                if !(window.is_window_active() && this.shows(session)) {
                    session.update(cx, |session, cx| session.set_wants_attention(true, cx));
                }
            }
            SessionEvent::CommandFinished(finished) => this.command_finished(session, finished, window, cx),
        })
        .detach();
        // Clicking the other one of two terminals makes it the active one.
        let (terminal, clicked) = (session.read(cx).terminal.focus_handle(cx), session.downgrade());
        cx.on_focus_in(&terminal, window, move |this, window, cx| {
            let index = this.sessions.iter().position(|open| clicked == open.downgrade());
            if let Some(index) = index.filter(|index| *index != this.active) {
                this.bring_forward(index, window, cx);
            }
        })
        .detach();
        self.sessions.insert(index, session);
    }

    /// Tells the user that a command ended while they were doing something else.
    fn command_finished(
        &mut self,
        session: &Entity<Session>,
        finished: &FinishedCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.is_window_active() && self.shows(session) {
            return;
        }
        let has_succeeded = finished.exit_status.is_none_or(|status| status == 0);
        session.update(cx, |session, cx| session.set_unseen_result(Some(has_succeeded), cx));
        if finished.duration < LONG_COMMAND || window.is_window_active() || !Settings::get(cx).notifies {
            return;
        }
        let result = match finished.exit_status {
            Some(status) if status != 0 => format!("failed with exit status {status}"),
            _ => "finished".into(),
        };
        // Notifications stay on screen and may show while the Mac is locked.
        let title = match is_private(&finished.command) {
            true => "Command".into(),
            false => finished.command.chars().take(80).collect::<String>(),
        };
        cx.show_system_notification(SystemNotification {
            tag: tag(session),
            title: title.into(),
            body: format!("{}: {result}", session.read(cx).title()).into(),
            actions: Vec::new(),
        });
    }

    /// Shows the terminal that a notification came from, if it is in this window.
    pub fn show_tagged(&mut self, wanted: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.sessions.iter().position(|session| *tag(session) == *wanted) {
            window.activate_window();
            self.show(index, window, cx);
        }
    }

    fn mark_seen(&self, cx: &mut Context<Self>) {
        for session in self.visible() {
            session.update(cx, |session, cx| {
                session.set_unseen_result(None, cx);
                session.set_wants_attention(false, cx);
            });
        }
    }

    pub fn show(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.bring_forward(index, window, cx);
        // A dialog keeps the keyboard. What is typed there must not end up in a shell.
        if self.dialog.is_none()
            && let Some(session) = self.session().cloned()
        {
            session.update(cx, |session, cx| session.focus_terminal(window, cx));
        }
    }

    /// Shows the terminal that comes `count` places later in the sidebar, where the first one follows the last.
    fn step(&mut self, count: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.show((self.active + count) % self.sessions.len().max(1), window, cx);
    }

    /// Makes a terminal the active one, and leaves the keyboard where it is.
    fn bring_forward(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(index).cloned() else { return };
        self.active = index;
        self.files_panel.update(cx, |panel, cx| panel.show(session, cx));
        for visible in self.visible() {
            if visible.read(cx).status() == SessionStatus::Waiting {
                self.connect(&visible, window, cx);
            }
        }
        if window.is_window_active() {
            self.mark_seen(cx);
        }
        self.update_window_title(window, cx);
        cx.notify();
    }

    /// Returns to a shell on this Mac, opening one if every terminal is on a server.
    pub fn show_local_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.sessions.iter().rposition(|session| session.read(cx).is_on_this_mac()) {
            Some(index) => self.show(index, window, cx),
            None => self.open(SessionKind::Local, window, cx),
        }
    }

    pub fn close(&mut self, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        if session.read(cx).is_waiting_for_save() {
            return;
        }
        if !session.read(cx).needs_confirmation(cx) {
            return self.remove(&session, window, cx);
        }
        if let Some(index) = self.sessions.iter().position(|open| *open == session) {
            self.show(index, window, cx);
        }
        let confirming = session.update(cx, |session, cx| session.confirm_close(true, window, cx));
        cx.spawn_in(window, async move |this, cx| {
            if confirming.await {
                // Fails only if the window has closed.
                let _ = this.update_in(cx, |this, window, cx| this.remove(&session, window, cx));
            }
        })
        .detach();
    }

    fn remove(&mut self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.sessions.iter().position(|open| open == session) else { return };
        if self.sessions.len() == 1 {
            self.forget_drafts(cx);
        }
        let partner = self.partner(session).cloned();
        let was_active = index == self.active;
        self.sessions.remove(index);
        self.pairs.retain(|pair| !pair.contains(session));
        if self.sessions.is_empty() {
            return window.remove_window();
        }
        // The terminal beside it stays in view.
        if was_active
            && let Some(index) = partner.and_then(|partner| self.sessions.iter().position(|open| *open == partner))
        {
            return self.show(index, window, cx);
        }
        if index < self.active || self.active == self.sessions.len() {
            self.active -= 1;
        }
        if was_active { self.show(self.active, window, cx) } else { self.bring_forward(self.active, window, cx) }
    }

    /// Asks about every terminal with unsaved files or a running command, as `Session::confirm_close` does. Resolves to
    /// false if the user cancelled.
    pub fn confirm_close(
        &mut self,
        asks_about_commands: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let mut asking: VecDeque<_> = self.sessions.iter().cloned().collect();
        let mut asks_about_commands = asks_about_commands;
        cx.spawn_in(window, async move |this, cx| {
            while let Some(session) = asking.pop_front() {
                let confirming = this.update_in(cx, |this, window, cx| {
                    let state = session.read(cx);
                    if !(asks_about_commands && state.needs_confirmation(cx) || state.has_unfinished_files(cx)) {
                        return None;
                    }
                    window.activate_window();
                    let index = this.sessions.iter().position(|open| *open == session)?;
                    this.show(index, window, cx);
                    Some(session.update(cx, |session, cx| session.confirm_close(asks_about_commands, window, cx)))
                });
                if let Ok(Some(confirming)) = confirming
                    && !confirming.await
                {
                    // Fails only if the window has closed.
                    let _ = this.update(cx, |this, cx| this.stay_open(cx));
                    return false;
                }
                if asking.is_empty() {
                    // The user can go on typing in one terminal while a file of another one is saved.
                    asks_about_commands = false;
                    let is_undecided = |session: &&Entity<Session>, cx: &App| session.read(cx).has_undecided_files(cx);
                    let undecided = this.update(cx, |this, cx| {
                        this.sessions.iter().filter(|session| is_undecided(session, cx)).cloned().collect()
                    });
                    asking = undecided.unwrap_or_default();
                }
            }
            true
        })
    }

    pub fn stay_open(&self, cx: &mut Context<Self>) {
        for session in &self.sessions {
            session.update(cx, |session, cx| session.stay_open(cx));
        }
    }

    pub fn has_undecided_files(&self, cx: &App) -> bool {
        self.sessions.iter().any(|session| session.read(cx).has_undecided_files(cx))
    }

    /// The last window comes back at the next launch, but not with text that the user didn’t want to save.
    fn forget_drafts(&self, cx: &mut Context<Self>) {
        app::save_last_window(self.saved(false, cx), cx);
    }

    fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.is_close_confirmed && self.sessions.iter().any(|session| session.read(cx).is_waiting_for_save()) {
            return false;
        }
        if !self.is_close_confirmed {
            self.forget_drafts(cx);
        }
        if self.is_close_confirmed || !self.sessions.iter().any(|session| session.read(cx).needs_confirmation(cx)) {
            return true;
        }
        let confirming = self.confirm_close(true, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if confirming.await {
                // Fails only if the window has closed.
                let _ = this.update_in(cx, |this, window, cx| {
                    this.is_close_confirmed = true;
                    this.forget_drafts(cx);
                    window.remove_window();
                });
            }
        })
        .detach();
        false
    }

    fn update_window_title(&self, window: &mut Window, cx: &App) {
        if let Some(session) = self.session() {
            window.set_window_title(&session.read(cx).label(cx));
        }
        window.set_window_edited(self.sessions.iter().any(|session| session.read(cx).has_unsaved_changes(cx)));
    }

    // Menu actions

    /// Closes the dialog, the pane or file that has the keyboard, or else the terminal.
    fn close_current(&mut self, _: &Close, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return self.dismiss(window, cx);
        }
        let Some(session) = self.session().cloned() else { return };
        // Someone who types a filter or a remark wants to be rid of that, not of the terminal.
        let is_in_terminal = session.read(cx).terminal.focus_handle(cx).contains_focused(window, cx);
        if !is_in_terminal && session.update(cx, |session, cx| session.close_pane(cx)) {
            return session.update(cx, |session, cx| session.focus_terminal(window, cx));
        }
        let document = session.read(cx).active_document().cloned();
        // A picture never has the keyboard, and can be behind a pane.
        let has_pane = session.read(cx).has_pane();
        let document = document.filter(|document| {
            let document = document.read(cx);
            document.picture.is_some() && !has_pane || document.editor.focus_handle(cx).contains_focused(window, cx)
        });
        match document {
            Some(document) => session.update(cx, |session, cx| session.close(document, window, cx)),
            None => self.close(session, window, cx),
        }
    }

    /// The terminal in front, unless a dialog is open. That keeps the keyboard, and hides what happens behind it.
    fn uncovered_session(&self) -> Option<Entity<Session>> {
        self.session().filter(|_| self.dialog.is_none()).cloned()
    }

    /// Shows or hides what tells about the computer of the terminal.
    fn toggle_pane(
        &self,
        toggle: impl FnOnce(&mut Session, &mut Context<Session>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.uncovered_session() {
            Some(session) if session.read(cx).is_reachable() => session.update(cx, toggle),
            Some(_) => prompt::show_disconnected(window, cx),
            None => {}
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session().cloned() else { return };
        session.update(cx, |session, cx| {
            if let Some(document) = session.active_document().cloned() {
                session.save(document, window, cx).detach();
            }
        });
    }

    fn with_terminal(
        &self,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut TerminalView, &mut Context<TerminalView>),
    ) {
        if let Some(session) = self.session() {
            let terminal = session.read(cx).terminal.clone();
            terminal.update(cx, action);
        }
    }
}

/// Names a terminal in notifications.
fn tag(session: &Entity<Session>) -> SharedString {
    format!("terminal-{}", session.entity_id()).into()
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(entity) = self.session().cloned() else { return div() };
        let settings = Settings::get(cx).clone();
        let title_bar = self.title_bar(&entity, window.viewport_size().width, cx);
        let center = self.center(&entity, window.viewport_size().height, cx);
        // Over a dialog, because an agent waits for the answer.
        let (question, question_above) = match (self.question(cx), &self.dialog) {
            (question, None) => (question, None),
            (question, Some(_)) => (None, question),
        };
        let body = h_resizable("body")
            .with_state(&self.layout)
            .with_handle_appearance(ui::resize_line())
            .child(
                resizable_panel()
                    .visible(Self::shows_sidebar(window.viewport_size().width, cx))
                    .size(SIDEBAR_WIDTH)
                    .size_range(px(200.0)..px(420.0))
                    .fixed()
                    .child(sidebar::render(self, cx)),
            )
            .child(
                resizable_panel().size_range(CENTER_MIN_WIDTH..Pixels::MAX).child(
                    div()
                        .size_full()
                        .pl_2()
                        .pr_1()
                        .flex()
                        .flex_col()
                        .children(question)
                        .child(div().flex_1().min_h_0().child(center)),
                ),
            )
            .child(
                resizable_panel()
                    .visible(settings.shows_files)
                    .size(FILES_WIDTH)
                    .size_range(px(200.0)..px(480.0))
                    .fixed()
                    .child(div().size_full().pl_1().child(card(cx).child(self.files_panel.clone()))),
            );

        div()
            .key_context("Workspace")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().foreground)
            .text_size(theme::TEXT)
            .line_height(px(18.0))
            .on_action(cx.listener(|this, _: &NewTerminal, window, cx| this.open(SessionKind::Local, window, cx)))
            .on_action(cx.listener(Self::close_current))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::show_settings))
            .on_action(cx.listener(Self::show_shortcuts))
            .on_action(cx.listener(Self::show_quick_open))
            .on_action(cx.listener(Self::show_command_search))
            .on_action(cx.listener(Self::show_snippets))
            .on_action(cx.listener(Self::show_file_search))
            .on_action(cx.listener(|this, _: &SplitTerminal, window, cx| this.split(window, cx)))
            .on_action(cx.listener(|this, _: &SeparateTerminals, window, cx| this.separate(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleBookmark, window, cx| {
                this.files_panel.update(cx, |panel, cx| panel.toggle_bookmark(window, cx));
            }))
            .on_action(cx.listener(|this, _: &Save, window, cx| this.save(window, cx)))
            .on_action(cx.listener(|this, _: &GoToLocalShell, window, cx| this.show_local_shell(window, cx)))
            .on_action(cx.listener(|this, _: &PreviousTerminal, window, cx| {
                this.step(this.sessions.len().saturating_sub(1), window, cx)
            }))
            .on_action(cx.listener(|this, _: &NextTerminal, window, cx| this.step(1, window, cx)))
            .on_action(cx.listener(Self::new_agent_task))
            .on_action(cx.listener(Self::show_session_search))
            .on_action(cx.listener(Self::show_recap))
            .on_action(cx.listener(Self::show_conversation_search))
            .on_action(cx.listener(Self::copy_last_answer))
            .on_action(cx.listener(Self::show_check))
            .on_action(cx.listener(Self::show_pipeline))
            .on_action(cx.listener(Self::show_open_requests))
            .on_action(cx.listener(Self::show_lent_log))
            .on_action(cx.listener(Self::show_timeline))
            .on_action(cx.listener(Self::show_address_check))
            .on_action(cx.listener(Self::show_recent_changes))
            .on_action(cx.listener(Self::show_plan))
            .on_action(cx.listener(Self::show_usage))
            .on_action(cx.listener(Self::show_agent_setup))
            .on_action(cx.listener(Self::show_worktrees))
            .on_action(cx.listener(Self::show_used_space))
            .on_action(cx.listener(Self::send_selection))
            .on_action(cx.listener(Self::show_queue))
            .on_action(cx.listener(Self::compare_attempts))
            .on_action(cx.listener(|this, _: &ReviewChanges, window, cx| match this.uncovered_session() {
                Some(session) if session.read(cx).is_reachable() => {
                    session.update(cx, |session, cx| session.toggle_review(window, cx));
                }
                Some(_) => prompt::show_disconnected(window, cx),
                None => {}
            }))
            .on_action(cx.listener(|this, _: &MarkAsRead, window, cx| {
                match this.session().and_then(|session| session.read(cx).review().cloned()) {
                    Some(review) => review.update(cx, |review, cx| review.read_current(cx)),
                    // There the user sees which file it is about.
                    None => window.dispatch_action(Box::new(ReviewChanges), cx),
                }
            }))
            .on_action(cx.listener(|this, _: &RunOnHosts, window, cx| this.run_on_hosts(None, window, cx)))
            .on_action(
                cx.listener(|this, _: &ToggleOverview, window, cx| {
                    this.toggle_pane(Session::toggle_monitor, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &ShowCluster, window, cx| this.toggle_pane(Session::toggle_cluster, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ShowDocker, window, cx| this.toggle_pane(Session::toggle_docker, window, cx)),
            )
            .on_action(cx.listener(|this, _: &GoToWaiting, window, cx| this.show_next_waiting(window, cx)))
            .on_action(cx.listener(|this, action: &GoToTerminal, window, cx| this.show(action.0, window, cx)))
            .on_action(cx.listener(|this, _: &ShowEditor, window, cx| {
                if let Some(session) = this.uncovered_session() {
                    session.update(cx, |session, cx| session.focus_editor(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &ShowTerminal, window, cx| {
                if let Some(session) = this.uncovered_session() {
                    session.update(cx, |session, cx| session.focus_terminal(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &ShowFiles, window, cx| {
                if this.dialog.is_none() {
                    this.files_panel.update(cx, |panel, cx| panel.show_files(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &PreviousCommand, _, cx| {
                this.with_terminal(cx, |terminal, cx| terminal.scroll_to_command(Direction::Left, cx));
            }))
            .on_action(cx.listener(|this, _: &NextCommand, _, cx| {
                this.with_terminal(cx, |terminal, cx| terminal.scroll_to_command(Direction::Right, cx));
            }))
            .on_action(cx.listener(|this, _: &FilterOutput, window, cx| {
                if let Some(session) = this.uncovered_session() {
                    session.update(cx, |session, cx| session.toggle_log(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &CopyLastOutput, _, cx| {
                this.with_terminal(cx, |terminal, cx| terminal.copy_last_output(cx));
            }))
            .on_action(cx.listener(|this, _: &CopyRunbook, _, cx| {
                this.with_terminal(cx, |terminal, cx| terminal.copy_runbook(cx));
            }))
            .on_action(cx.listener(|this, _: &GoToLatestOutput, _, cx| {
                this.with_terminal(cx, |terminal, cx| terminal.scroll_to_latest(cx));
            }))
            .on_action(cx.listener(|this, _: &PickFromScreen, window, cx| {
                this.with_terminal(cx, |terminal, cx| terminal.start_picking(window, cx));
            }))
            .on_action(cx.listener(|this, _: &ClearTerminal, _, cx| {
                this.with_terminal(cx, |terminal, cx| terminal.clear(cx));
            }))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| {
                this.with_terminal(cx, |terminal, cx| terminal.find_again(Direction::Right, cx));
            }))
            .on_action(cx.listener(|this, _: &FindPrevious, _, cx| {
                this.with_terminal(cx, |terminal, cx| terminal.find_again(Direction::Left, cx));
            }))
            .on_action(|_: &ShowLicenses, _, cx| {
                // Beside the program in the app, see the Makefile.
                if let Ok(program) = std::env::current_exe() {
                    cx.open_with_system(&program.with_file_name("../Resources/Licenses.txt"));
                }
            })
            .on_action(|_: &About, window, cx| {
                let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
                drop(window.prompt(PromptLevel::Info, "thedott.dev", Some(&version), &["OK"], cx));
            })
            .on_action(|_: &Minimize, window, _| window.minimize_window())
            .on_action(|_: &Zoom, window, _| window.zoom_window())
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    // A click on a divider or an empty place leaves the keyboard where it is, usually in the terminal.
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .child(title_bar)
                    .child(div().flex_1().min_h_0().pr_2().pb_2().child(body)),
            )
            .children(self.dialog.clone().map(|dialog| {
                div().absolute().inset_0().child(dialog).on_key_down(cx.listener(
                    |this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            this.dismiss(window, cx);
                        }
                    },
                ))
            }))
            .children(question_above.map(|question| {
                let card = ui::popup(cx).w(px(640.0)).max_w_full().overflow_hidden().occlude();
                div()
                    .absolute()
                    .top(px(8.0))
                    .left_0()
                    .right_0()
                    .px_2()
                    .flex()
                    .justify_center()
                    .child(card.child(question))
            }))
    }
}
