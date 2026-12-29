use std::any::TypeId;
use std::io;
use std::rc::Rc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::{Bookmark, Snippet, SshHost};
use thedott_core::services::command_history::is_private;
use thedott_core::services::file_comparison::Computer;
use thedott_core::services::{
    HostStore, LocalFileService, app_paths, project_check, risky_commands, shell_integration,
};

use super::Workspace;
use crate::actions::{
    CheckAddress, ResumeSession, SearchCommands, SearchFiles, ShowCheck, ShowQuickOpen, ShowRecap, ShowSettings,
    ShowShortcuts, ShowUsage,
};
use crate::prompt;
use crate::session::{Session, SessionKind};
use crate::settings::Settings;
use crate::views::address_dialog::AddressDialog;
use crate::views::agent_dialog::Purpose;
use crate::views::check_dialog::{CheckDialog, CheckDialogEvent};
use crate::views::command_search::{CommandSearch, CommandSearchEvent};
use crate::views::compare_dialog::CompareDialog;
use crate::views::file_search::{FileSearch, FileSearchEvent};
use crate::views::host_command_dialog::{AddHost, Follow, HostCommandDialog, Target};
use crate::views::host_editor::{HostEditor, HostEditorEvent};
use crate::views::name_dialog::{NameDialog, NameQuestion};
use crate::views::permissions_dialog::PermissionsDialog;
use crate::views::quick_open::{Choice, QuickOpen, QuickOpenEvent};
use crate::views::recap_dialog::{HandOver, RecapDialog, Remind};
use crate::views::session_search::{SessionSearch, SessionSearchEvent};
use crate::views::settings_view::SettingsView;
use crate::views::shortcuts_view::ShortcutsView;
use crate::views::usage_dialog::UsageDialog;

/// How many recent folders quick open lists.
const RECENT_FOLDERS: usize = 15;

impl Workspace {
    /// Whether a dialog that is opened from the keyboard may appear. The same shortcut also closes it, and what was
    /// typed in another one would be lost.
    pub(super) fn may_open<T: 'static>(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let shown = self.dialog.as_ref().map(AnyView::entity_type);
        if shown == Some(TypeId::of::<T>()) {
            self.dismiss(window, cx);
        }
        shown.is_none()
    }

    /// Shows something over the window until it is dismissed.
    pub(super) fn show_dialog(&mut self, dialog: impl Into<AnyView>, cx: &mut Context<Self>) {
        self.dialog = Some(dialog.into());
        cx.notify();
    }

    /// Shows a dialog that closes itself.
    pub(super) fn show_closing_dialog<T: EventEmitter<DismissEvent> + Render>(
        &mut self,
        dialog: Entity<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe_in(&dialog, window, |this, _, _: &DismissEvent, window, cx| this.dismiss(window, cx)).detach();
        self.show_dialog(dialog, cx);
    }

    pub fn edit_host(&mut self, host: SshHost, window: &mut Window, cx: &mut Context<Self>) {
        let host_store = self.stores.hosts.clone();
        let editor = cx.new(|cx| HostEditor::new(host, host_store, window, cx));
        cx.subscribe_in(&editor, window, |this, _, event: &HostEditorEvent, window, cx| {
            this.dismiss(window, cx);
            if let HostEditorEvent::Connect(host) = event {
                this.open(SessionKind::Ssh(host.clone()), window, cx);
            }
        })
        .detach();
        self.show_dialog(editor, cx);
    }

    /// Lets the user run a command on several hosts. Those in `folder` are chosen already.
    pub fn run_on_hosts(&mut self, folder: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<HostCommandDialog>(window, cx) {
            return;
        }
        let store = self.stores.hosts.read(cx);
        let hosts: Vec<_> = store.hosts().iter().chain(store.config_hosts()).cloned().collect();
        let target = |host: SshHost| Target {
            login: self.login(&host, cx),
            is_chosen: folder.is_some_and(|folder| host.folder == folder),
            host,
        };
        let targets = hosts.into_iter().map(target).collect();
        let dialog = cx.new(|cx| HostCommandDialog::new(targets, window, cx));
        cx.subscribe_in(&dialog, window, |this, _, Follow(command): &Follow, window, cx| {
            this.dismiss(window, cx);
            this.open_with_proposal(app_paths::home().to_string_lossy().into(), command.clone(), window, cx);
        })
        .detach();
        cx.subscribe_in(&dialog, window, |this, _, _: &AddHost, window, cx| {
            this.dismiss(window, cx);
            this.edit_host(SshHost::default(), window, cx);
        })
        .detach();
        self.show_closing_dialog(dialog, window, cx);
    }

    pub fn delete_host(&mut self, host: SshHost, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Critical,
            &format!("Delete “{}”?", host.display_name()),
            Some("This removes it from your saved hosts. Nothing changes on the server."),
            &[PromptButton::new("Delete"), PromptButton::cancel("Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            // Fails only if the window has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                this.stores.change_hosts("The host couldn’t be deleted", |store| store.delete(&host), window, cx);
            });
        })
        .detach();
    }

    /// Asks for a name.
    pub fn ask_name(
        &mut self,
        question: NameQuestion,
        commit: impl Fn(String, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = cx.new(|cx| NameDialog::new(question, Rc::new(commit), window, cx));
        self.show_closing_dialog(dialog, window, cx);
    }

    /// Asks who may do what with a file or folder.
    pub fn ask_permissions(
        &mut self,
        title: String,
        is_directory: bool,
        permissions: u32,
        commit: impl Fn(u32, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A slow server may answer only after the user has opened something else.
        if self.dialog.is_some() {
            return;
        }
        let commit = Box::new(commit);
        let dialog = cx.new(|cx| PermissionsDialog::new(title, is_directory, permissions, commit, window, cx));
        self.show_closing_dialog(dialog, window, cx);
    }

    /// Shows how the file at a path differs between two computers.
    pub fn compare(
        &mut self,
        path: String,
        here: Computer,
        there: Computer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = cx.new(|cx| CompareDialog::new(path, here, there, window, cx));
        self.show_closing_dialog(dialog, window, cx);
    }

    pub fn rename_terminal(&mut self, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let name = session.read(cx).label(cx);
        let commit = move |name: String, _: &mut Window, cx: &mut App| {
            session.update(cx, |session, cx| session.rename(Some(name), cx));
        };
        let title = "Name this terminal".into();
        self.ask_name(
            NameQuestion { title, button: "Rename", hint: "Name", name, check: |_| None },
            commit,
            window,
            cx,
        );
    }

    pub(super) fn show_settings(&mut self, _: &ShowSettings, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<SettingsView>(window, cx) {
            return;
        }
        let settings = cx.new(|cx| SettingsView::new(self.stores.history.clone(), window, cx));
        self.show_closing_dialog(settings, window, cx);
    }

    pub(super) fn show_shortcuts(&mut self, _: &ShowShortcuts, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<ShortcutsView>(window, cx) {
            return;
        }
        let shortcuts = cx.new(|cx| ShortcutsView::new(window, cx));
        self.show_closing_dialog(shortcuts, window, cx);
    }

    pub(super) fn show_quick_open(&mut self, _: &ShowQuickOpen, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<QuickOpen>(window, cx) {
            return;
        }
        let store = self.stores.hosts.read(cx);
        let hosts = store.hosts().iter().chain(store.config_hosts()).cloned().collect();
        let bookmarks = self.stores.bookmarks.read(cx).bookmarks().to_vec();
        let folder = self.session().and_then(|session| {
            let session = session.read(cx);
            Some((session.files()?.clone(), session.tree.read(cx).root()?.to_string()))
        });
        let recent = self.session().map(|session| self.recent_folders(session.read(cx), &bookmarks, cx));
        // Going to the one in front would do nothing.
        let others = self.sessions.iter().filter(|session| Some(*session) != self.session()).cloned().collect();
        let quick_open =
            cx.new(|cx| QuickOpen::new(others, hosts, bookmarks, recent.unwrap_or_default(), folder, window, cx));
        let snippets = self.stores.snippets.read(cx).snippets().to_vec();
        quick_open.update(cx, |quick_open, cx| quick_open.add_snippets(&snippets, cx));
        if let Some(document) = self.session().and_then(|session| session.read(cx).active_document()).cloned()
            && document.read(cx).picture.is_none()
        {
            let name = document.read(cx).name().to_string();
            quick_open.update(cx, |quick_open, _| quick_open.add_open_file(&name));
        }
        // They run where the terminal is, and the file panel may show another folder.
        if let Some(session) = self.session().map(|session| session.read(cx))
            && let Some((files, directory)) = session.files().cloned().zip(session.directory().map(String::from))
        {
            quick_open.update(cx, |quick_open, cx| quick_open.find_project_commands(files, directory, cx));
        }
        // The user may go to another terminal before choosing.
        let searched = self.session().cloned();
        cx.subscribe_in(&quick_open, window, move |this, _, event: &QuickOpenEvent, window, cx| {
            this.dismiss(window, cx);
            let QuickOpenEvent::Choose(choice) = event else { return };
            if matches!(&**choice, Choice::File(..) | Choice::Line(_) | Choice::ProjectCommand(_))
                && this.session() != searched.as_ref()
            {
                let index = this.sessions.iter().position(|open| Some(open) == searched.as_ref());
                let Some(index) = index else { return };
                this.show(index, window, cx);
            }
            match &**choice {
                Choice::Terminal(session) => {
                    if let Some(index) = this.sessions.iter().position(|open| open == session) {
                        this.show(index, window, cx);
                    }
                }
                Choice::Host(host) => this.open(SessionKind::Ssh(host.clone()), window, cx),
                Choice::File(path, line) => {
                    if let Some(session) = this.session().cloned() {
                        session.update(cx, |session, cx| session.open(path.clone(), *line, window, cx));
                    }
                }
                Choice::Line(line) => {
                    if let Some(session) = this.session().cloned()
                        && let Some(document) = session.read(cx).active_document().cloned()
                    {
                        session.update(cx, |session, cx| session.activate(document, Some(*line), window, cx));
                    }
                }
                Choice::Bookmark(bookmark) => {
                    this.open_bookmark(bookmark.clone(), window, cx);
                }
                Choice::Command(action) => window.dispatch_action(action.boxed_clone(), cx),
                Choice::ProjectCommand(command) => this.propose_command(command.clone(), window, cx),
                Choice::Snippet(snippet) => this.use_snippet(snippet.clone(), window, cx),
            }
        })
        .detach();
        self.show_dialog(quick_open, cx);
    }

    /// Folders used lately on the session's computer, other than the current one and those with a bookmark.
    fn recent_folders(&self, session: &Session, bookmarks: &[Bookmark], cx: &App) -> Vec<Bookmark> {
        let (place, current) = session.terminal.read(cx).place.clone();
        let folders = self.stores.history.read(cx).recent_folders(&place, RECENT_FOLDERS);
        let folders = folders.into_iter().filter(|folder| *folder != current);
        let folders = folders.map(|folder| session.bookmark(folder.into()));
        folders.filter(|folder| !bookmarks.iter().any(|bookmark| bookmark.is_same_place(folder))).collect()
    }

    pub(super) fn show_command_search(&mut self, _: &SearchCommands, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<CommandSearch>(window, cx) {
            return;
        }
        let Some(session) = self.session().cloned() else { return };
        let (place, _) = session.read(cx).terminal.read(cx).place.clone();
        let search = cx.new(|cx| CommandSearch::new(self.stores.history.clone(), place, window, cx));
        cx.subscribe_in(&search, window, move |this, _, event: &CommandSearchEvent, window, cx| {
            this.dismiss(window, cx);
            if let CommandSearchEvent::Save(command) = event {
                let draft = Snippet { text: command.clone(), ..Snippet::default() };
                return this.edit_snippet(None, draft, window, cx);
            }
            if matches!(event, CommandSearchEvent::Dismiss) {
                return;
            }
            // It may have ended, with another one in front now.
            let Some(index) = this.sessions.iter().position(|open| *open == session) else { return };
            this.show(index, window, cx);
            let terminal = session.read(cx).terminal.clone();
            match event {
                CommandSearchEvent::Dismiss | CommandSearchEvent::Save(_) => {}
                // Text sent while something else is running would go to that program.
                _ if !terminal.read(cx).is_at_prompt() => prompt::show_busy(window, cx),
                CommandSearchEvent::Insert(command) => terminal.update(cx, |terminal, cx| terminal.insert(command, cx)),
                // It waits at the prompt, where Return asks first.
                CommandSearchEvent::Run(command)
                    if risky_commands::risk(command).is_some() && session.read(cx).may_ask_before(command, cx) =>
                {
                    terminal.update(cx, |terminal, cx| terminal.insert(command, cx));
                }
                CommandSearchEvent::Run(command) => terminal.update(cx, |terminal, cx| terminal.run(command, cx)),
            }
        })
        .detach();
        self.show_dialog(search, cx);
    }

    pub(super) fn show_session_search(&mut self, _: &ResumeSession, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<SessionSearch>(window, cx) {
            return;
        }
        let search = cx.new(|cx| SessionSearch::new(window, cx));
        cx.subscribe_in(&search, window, |this, _, event: &SessionSearchEvent, window, cx| {
            this.dismiss(window, cx);
            match event {
                SessionSearchEvent::Resume(past) => {
                    let place = Bookmark { host: None, path: past.directory.clone() };
                    this.open_last(place, Some(past.resume_command()), window, cx);
                }
                SessionSearchEvent::Propose { directory, command } => {
                    this.open_with_proposal(directory.clone(), command.clone(), window, cx);
                }
                SessionSearchEvent::OpenSettings(path) => this.open_on_this_mac(path.clone(), window, cx),
                SessionSearchEvent::Dismiss => {}
            }
        })
        .detach();
        self.show_dialog(search, cx);
    }

    /// Opens a terminal in a folder on this Mac with a command at its prompt, for the user to check and run.
    pub(super) fn open_with_proposal(
        &mut self,
        path: String,
        command: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.open_last(Bookmark { host: None, path }, None, window, cx);
        if shell_integration::reports_prompts() {
            return session.update(cx, |session, _| session.propose_at_start(command));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(command));
        let detail = "Your shell doesn’t say when it is ready. Paste the command there, and press Return.";
        prompt::show_error("The command was copied", detail, window, cx);
    }

    /// Opens a file of this Mac in the editor, also if the terminal in front is on a server.
    fn open_on_this_mac(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.session().is_some_and(|session| session.read(cx).is_on_this_mac()) {
            self.show_local_shell(window, cx);
        }
        if let Some(session) = self.session().cloned() {
            session.update(cx, |session, cx| session.open(path, None, window, cx));
        }
    }

    pub(super) fn show_recap(&mut self, _: &ShowRecap, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<RecapDialog>(window, cx) {
            return;
        }
        let session = self.session().cloned();
        let origin = session.clone();
        let agent = session.as_ref().and_then(|session| session.read(cx).local_agent(cx));
        let recap = cx.new(|cx| RecapDialog::new(agent, window, cx));
        cx.subscribe_in(&recap, window, move |this, _, Remind(text): &Remind, window, cx| {
            this.dismiss(window, cx);
            if let Some(session) = &session {
                this.send_to_agent(session, text.clone(), None, window, cx);
            }
        })
        .detach();
        cx.subscribe_in(&recap, window, move |this, _, HandOver(request): &HandOver, window, cx| {
            this.dismiss(window, cx);
            // Another terminal may be in front by now.
            if let Some(index) = this.sessions.iter().position(|open| Some(open) == origin.as_ref()) {
                this.show(index, window, cx);
            }
            this.ask_agent(Purpose::HandOver(request.clone()), window, cx);
        })
        .detach();
        self.show_closing_dialog(recap, window, cx);
    }

    /// Shows how the check of the project went, or asks what to run if there is none.
    pub(super) fn show_check(&mut self, _: &ShowCheck, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<CheckDialog>(window, cx) {
            return;
        }
        let Some(session) = self.session().cloned() else { return };
        if session.read(cx).checked_project().is_none() {
            let detail = "A check needs a folder in a git repository on this Mac.";
            return prompt::show_error("There is nothing to check here", detail, window, cx);
        }
        if session.read(cx).check_command(cx).is_none() {
            return self.ask_check(session, window, cx);
        }
        let dialog = cx.new(|cx| CheckDialog::new(session.clone(), window, cx));
        cx.subscribe_in(&dialog, window, move |this, _, event: &CheckDialogEvent, window, cx| {
            this.dismiss(window, cx);
            if matches!(event, CheckDialogEvent::Change) {
                this.ask_check(session.clone(), window, cx);
            }
        })
        .detach();
        self.show_dialog(dialog, cx);
    }

    fn ask_check(&mut self, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let current = session.read(cx);
        let Some(project) = current.checked_project() else { return };
        let known = current.check_command(cx);
        let folder = current.checked_folder().unwrap_or_default().to_string();
        cx.spawn_in(window, async move |this, cx| {
            let looking = cx.background_executor().spawn(async move {
                known.or_else(|| project_check::suggestion(&LocalFileService, &folder)).unwrap_or_default()
            });
            let name = looking.await;
            // Fails only if the window has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                // The user may have opened something else in the meantime.
                if this.dialog.is_some() {
                    return;
                }
                let commit = move |command: String, _: &mut Window, cx: &mut App| {
                    Settings::update(cx, |settings| {
                        settings.check_commands.insert(project.clone(), command);
                    });
                    session.update(cx, |session, cx| session.run_check(cx));
                };
                let title = "Command to run after each turn of an agent".into();
                let check = |command: &str| {
                    is_private(command).then_some("This seems to hold a password or key, and it would be saved.")
                };
                this.ask_name(
                    NameQuestion { title, button: "Run", hint: "Such as “npm test”", name, check },
                    commit,
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    pub(super) fn show_usage(&mut self, _: &ShowUsage, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<UsageDialog>(window, cx) {
            return;
        }
        let usage = cx.new(|cx| UsageDialog::new(window, cx));
        self.show_closing_dialog(usage, window, cx);
    }

    pub(super) fn show_address_check(&mut self, _: &CheckAddress, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<AddressDialog>(window, cx) {
            return;
        }
        let connection = self.session().and_then(|session| session.read(cx).connection().cloned());
        let dialog = cx.new(|cx| AddressDialog::new(connection, window, cx));
        self.show_closing_dialog(dialog, window, cx);
    }

    pub(super) fn show_file_search(&mut self, _: &SearchFiles, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<FileSearch>(window, cx) {
            return;
        }
        let Some(session) = self.session().cloned() else { return };
        let (connection, root) = {
            let session = session.read(cx);
            let root = session.tree.read(cx).root().map(String::from);
            (session.connection().cloned(), root.filter(|_| session.files().is_some()))
        };
        let Some(root) = root else { return };
        let last = self.last_file_search.clone();
        let search = cx.new(|cx| FileSearch::new(connection, root, last, window, cx));
        cx.subscribe_in(&search, window, move |this, search, event: &FileSearchEvent, window, cx| {
            this.last_file_search = search.read(cx).last(cx);
            this.dismiss(window, cx);
            if let FileSearchEvent::Open(path, line) = event {
                session.update(cx, |session, cx| session.open(path.clone(), Some(*line), window, cx));
            }
        })
        .detach();
        self.show_dialog(search, cx);
    }

    /// Asks for the name of a new folder for hosts, and puts a host in it.
    pub fn add_host_folder(&mut self, host: Option<SshHost>, window: &mut Window, cx: &mut Context<Self>) {
        let stores = self.stores.clone();
        let commit = move |name: String, window: &mut Window, cx: &mut App| {
            let add = |store: &mut HostStore| {
                store.add_folder(&name)?;
                host.as_ref().map_or(Ok(()), |host| store.move_host(host.id, &name))
            };
            stores.change_hosts("The folder couldn’t be added", add, window, cx);
        };
        let title = "New folder for hosts".into();
        let question = NameQuestion { title, button: "Create", hint: "Name", name: String::new(), check: |_| None };
        self.ask_name(question, commit, window, cx);
    }

    pub fn rename_host_folder(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let (stores, old_name) = (self.stores.clone(), name.clone());
        let commit = move |new_name: String, window: &mut Window, cx: &mut App| {
            let rename = |store: &mut HostStore| store.rename_folder(&old_name, &new_name);
            stores.change_hosts("The folder couldn’t be renamed", rename, window, cx);
        };
        let title = format!("Rename “{name}”");
        self.ask_name(
            NameQuestion { title, button: "Rename", hint: "Name", name, check: |_| None },
            commit,
            window,
            cx,
        );
    }

    pub fn change_hosts(
        &mut self,
        change: impl FnOnce(&mut HostStore) -> io::Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stores.change_hosts("The change couldn’t be saved", change, window, cx);
    }

    pub(super) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        if std::mem::take(&mut self.was_in_files) && Settings::get(cx).shows_files {
            self.files_panel.update(cx, |panel, cx| panel.take_keyboard(window, cx));
        } else if let Some(session) = self.session().cloned() {
            session.update(cx, |session, cx| session.take_focus_back(window, cx));
        }
        cx.notify();
    }
}
