use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{Either, select};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::FileInfo;
use thedott_core::models::file_item::{file_name, join, parent};
use thedott_core::services::file_to_edit::FileToEdit;
use thedott_core::services::{FileError, FileService, LocalFileService};

use super::{Document, Session, SessionEvent, SessionStatus};
use crate::prompt;
use crate::saved_state::{Draft, SavedDocument, SavedTerminal};
use crate::settings::Settings;

/// How long closing a file or a terminal waits for a save. One with `sudo` can wait for a password forever.
const SAVING_PATIENCE: Duration = Duration::from_secs(10);

pub(super) struct OpenRequest {
    path: String,
    line: Option<usize>,
    files: Arc<dyn FileService>,
    server: Option<String>,
    /// Part of what was open last time, so it opens without complaining.
    is_restored: bool,
    /// What was typed last time and never saved.
    draft: Option<Draft>,
    takes_keyboard: bool,
    /// The program that asked for it.
    waiting: Option<FileToEdit>,
}

/// Opens, saves and closes files.
impl Session {
    pub fn open(&mut self, path: String, line: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(document) = self.document(&path, &self.server, cx) {
            return self.activate(document, line, window, cx);
        }
        let Some(files) = self.files.clone() else { return };
        self.requests.push_back(OpenRequest {
            path,
            line,
            files,
            server: self.server.clone(),
            is_restored: false,
            draft: None,
            takes_keyboard: true,
            waiting: None,
        });
        self.open_requested(window, cx);
    }

    /// Opens a file that a program in this terminal waits for.
    pub fn edit(&mut self, file: FileToEdit, window: &mut Window, cx: &mut Context<Self>) {
        file.accept();
        cx.emit(SessionEvent::Attention);
        self.requests.push_back(OpenRequest {
            path: file.path.clone(),
            line: file.line,
            files: Arc::new(LocalFileService),
            server: None,
            is_restored: false,
            draft: None,
            // The user may be typing in another terminal by now.
            takes_keyboard: self.terminal.focus_handle(cx).is_focused(window),
            waiting: Some(file),
        });
        self.open_requested(window, cx);
    }

    /// Lets programs that wait for files go on doing so when the app is opened again.
    pub fn leave_waiting(&mut self, cx: &mut App) {
        let mut waiting: Vec<_> = self.requests.iter_mut().filter_map(|request| request.waiting.take()).collect();
        for document in &self.documents {
            waiting.append(&mut document.update(cx, |document, _| std::mem::take(&mut document.waiting)));
        }
        waiting.into_iter().for_each(FileToEdit::leave);
    }

    /// The program with this number has stopped waiting.
    pub fn forget_waiting(&mut self, number: u64, cx: &mut Context<Self>) {
        for request in &mut self.requests {
            request.waiting.take_if(|file| file.number == number);
        }
        for document in &self.documents {
            document.update(cx, |document, cx| {
                document.waiting.retain(|file| file.number != number);
                cx.notify();
            });
        }
    }

    /// Saves a file and closes it, for a program that waits for that.
    pub fn finish(&mut self, document: Entity<Document>, window: &mut Window, cx: &mut Context<Self>) {
        if !document.read(cx).is_dirty() {
            return self.remove(&document, window, cx);
        }
        let saving = self.save(document.clone(), window, cx);
        cx.spawn_in(window, async move |this, cx| {
            // What was typed during a slow save isn’t in the file, so it stays open.
            if saving.await && !document.read_with(cx, |document, _| document.is_dirty()) {
                // Fails only if the window has closed.
                let _ = this.update_in(cx, |this, window, cx| this.remove(&document, window, cx));
            }
        })
        .detach();
    }

    /// Opens the files that were open when the app quit. One that has been deleted since is left out.
    pub(super) fn reopen(&mut self, saved: SavedTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let active = saved.documents.get(saved.active_document).cloned();
        self.unopened = saved.documents;
        self.open_unopened(window, cx);
        // Asking for the active file again shows it once all of them are open.
        let active = active.map(|active| SavedDocument { draft: None, ..active });
        self.request_saved(active.into_iter().collect());
        self.open_requested(window, cx);
    }

    /// Opens files from last time, now that they can be reached.
    pub(super) fn open_unopened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_saved(self.unopened.clone());
        self.open_requested(window, cx);
    }

    fn request_saved(&mut self, documents: Vec<SavedDocument>) {
        for document in documents {
            let (files, server): (Arc<dyn FileService>, _) = if document.is_on_server {
                // Older versions didn’t say which server it was. In a terminal of a host, it can only be that one.
                let is_same = document.server == self.server || document.server.is_none() && self.host().is_some();
                let is_there = self.server.is_some() && is_same;
                match &self.files {
                    Some(files) if is_there => (files.clone(), self.server.clone()),
                    // The same path on another computer is another file. This one waits until the user is there again.
                    _ => {
                        self.unopened.retain(|other| *other != document || document.draft.is_some());
                        continue;
                    }
                }
            } else {
                (Arc::new(LocalFileService), None)
            };
            let line = Some(document.line);
            self.requests.push_back(OpenRequest {
                path: document.path,
                line,
                files,
                server,
                is_restored: true,
                draft: document.draft,
                takes_keyboard: false,
                waiting: None,
            });
        }
    }

    fn open_requested(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.opening.is_some() {
            return;
        }
        // One at a time, so that several files asked for at once open in that order.
        self.opening = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(Some((request, focus))) = this.update_in(cx, |this, window, cx| {
                let next = this.requests.pop_front();
                if next.is_none() {
                    this.opening = None;
                }
                next.map(|request| (request, window.focused(cx)))
            }) {
                let (files, path) = (request.files.clone(), request.path.clone());
                let loaded = cx
                    .background_executor()
                    .spawn(async move {
                        let info = files.info(&path)?;
                        if info.is_special {
                            let message = "This is a pipe, a socket or a device, so there is no text to open.";
                            return Err(FileError::Message(message.into()));
                        }
                        Ok((info, if info.is_directory { Vec::new() } else { files.read(&path)? }))
                    })
                    .await;
                // It stays in the list of those to open after the next login.
                if request.is_restored && matches!(loaded, Err(FileError::Disconnected)) {
                    continue;
                }
                // The text that was never saved is worth more than a file that can’t be read or shown any more.
                let loaded = match &request.draft {
                    Some(draft) => {
                        let shown =
                            loaded.ok().filter(|(info, contents)| !info.is_directory && Document::is_text(contents));
                        Ok(shown.unwrap_or_else(|| (draft.info, Vec::new())))
                    }
                    None => loaded,
                };
                let shown = this.update_in(cx, |this, window, cx| {
                    if request.is_restored {
                        let is_this = |other: &SavedDocument| {
                            let is_same_server = other.server.is_none() || other.server == request.server;
                            other.path == request.path
                                && other.is_on_server == request.server.is_some()
                                && is_same_server
                        };
                        this.unopened.retain(|other| !is_this(other));
                    }
                    let title = format!("“{}” couldn’t be opened", file_name(&request.path));
                    let result = loaded.and_then(|(info, contents)| {
                        if info.is_directory {
                            if request.is_restored {
                                return Ok(());
                            }
                            this.show_directory(request.path, cx);
                            return Ok(());
                        }
                        // The same file may have been asked for twice.
                        let document = match this.document(&request.path, &request.server, cx) {
                            Some(document) => document,
                            None => {
                                let document = Document::new(request.path, request.server, contents, info, window, cx)?;
                                cx.observe(&document, |_, _, cx| cx.notify()).detach();
                                let editor = document.read(cx).editor.focus_handle(cx);
                                cx.on_focus_in(&editor, window, |this, _, _| this.was_in_editor = true).detach();
                                this.documents.push(document.clone());
                                document
                            }
                        };
                        document.update(cx, |document, cx| {
                            document.waiting.extend(request.waiting);
                            if let Some(draft) = request.draft.filter(|_| !document.is_dirty()) {
                                document.restore(draft, window, cx);
                            }
                        });
                        // On a slow server, the user may have gone on typing somewhere else.
                        let focused = window.focused(cx);
                        let focused = focused.filter(|now| !request.takes_keyboard || Some(now) != focus.as_ref());
                        if request.is_restored {
                            this.bring_forward(document, request.line, window, cx);
                        } else {
                            this.activate(document, request.line, window, cx);
                        }
                        if let Some(focused) = focused {
                            window.focus(&focused, cx);
                        }
                        Ok::<_, FileError>(())
                    });
                    if let Err(error) = result
                        && !request.is_restored
                    {
                        prompt::show_error(&title, &error.to_string(), window, cx);
                    }
                });
                if shown.is_err() {
                    break;
                }
            }
        }));
    }

    fn document(&self, path: &str, server: &Option<String>, cx: &App) -> Option<Entity<Document>> {
        let is_match = |document: &&Entity<Document>| {
            let document = document.read(cx);
            document.path == path && document.server == *server
        };
        self.documents.iter().find(is_match).cloned()
    }

    pub fn activate(
        &mut self,
        document: Entity<Document>,
        line: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // It would open behind them.
        self.close_panes(cx);
        self.bring_forward(document, line, window, cx);
    }

    fn bring_forward(
        &mut self,
        document: Entity<Document>,
        line: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(line) = line {
            document.update(cx, |document, cx| document.go_to(line, window, cx));
        }
        self.active_document = Some(document);
        self.focus_editor(window, cx);
        self.reload_changed(window, cx);
        cx.notify();
    }

    /// Shows what other programs, such as an agent, have changed in the file in front and in the file panel.
    /// `is_routine` if nothing has happened that is likely to have changed them.
    pub fn look_again(&mut self, is_routine: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.status != SessionStatus::Running {
            return;
        }
        // A slow server isn’t asked again before it has answered.
        if self.reloading.as_ref().is_none_or(Task::is_ready) {
            self.reload_changed(window, cx);
        }
        if Settings::get(cx).shows_files {
            self.tree.update(cx, |tree, cx| if is_routine { tree.look_in_turn(cx) } else { tree.look_again(cx) });
            self.follow_changed_files(cx);
        }
        self.look_at_kubeconfig(cx);
        self.look_at_aws_sign_in(cx);
    }

    /// Shows the newer version of the file in front if another program has changed it. One with unsaved changes is
    /// left alone: saving it asks first.
    pub fn reload_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.active_document.clone() else { return };
        let Some(files) = self.service(document.read(cx)) else { return };
        let (path, known) = (document.read(cx).path.clone(), document.read(cx).info);
        let is_dirty = document.read(cx).is_dirty();
        self.reloading = Some(cx.spawn_in(window, async move |_, cx| {
            let changed = cx.background_executor().spawn(async move {
                // A file that is gone or can't be read any more stays as it was.
                let info = files.info(&path);
                let is_deleted = info.as_ref().is_err_and(FileError::is_missing);
                let permissions = info.as_ref().ok().map(|info| info.permissions);
                let newer = info.ok().filter(|info| !is_dirty && *info != known && !info.is_directory);
                (is_deleted, permissions, newer.and_then(|info| Some((files.read(&path).ok()?, info))))
            });
            let (is_deleted, permissions, newer) = changed.await;
            // Fails only if the window has closed.
            let _ = document.update_in(cx, |document, window, cx| {
                // It may have been saved here in the meantime.
                if document.info == known {
                    document.info.permissions = permissions.unwrap_or(document.info.permissions);
                    // A picture can’t be saved again.
                    let is_deleted = is_deleted && document.picture.is_none();
                    if document.is_deleted != is_deleted {
                        document.is_deleted = is_deleted;
                        cx.notify();
                    }
                }
                let Some((contents, info)) = newer else { return };
                // It may have been changed or saved here in the meantime.
                if !document.is_dirty() && document.info == known {
                    document.reload(contents, info, window, cx);
                }
            });
        }));
    }

    /// Whether the shell in front runs where this file is.
    pub fn is_beside(&self, document: &Document) -> bool {
        document.server == self.server
    }

    pub fn focus_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(document) = &self.active_document {
            // A picture has nothing to type in.
            if document.read(cx).picture.is_some() {
                return self.focus_terminal(window, cx);
            }
            let editor = document.read(cx).editor.clone();
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    /// After a dialog. What is typed next must not run in a shell if it was meant for a file.
    pub fn take_focus_back(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.was_in_editor && self.active_document.is_some() {
            self.focus_editor(window, cx);
        } else {
            self.focus_terminal(window, cx);
        }
    }

    /// Opens the folders above the file in front, and returns its path, if it is in the folder that is shown.
    pub fn reveal_document(&self, cx: &mut Context<Self>) -> Option<String> {
        let document = self.active_document.as_ref()?.read(cx);
        let path = document.path.clone();
        let is_shown = document.server == self.server
            && self.tree.read(cx).root().is_some_and(|root| Path::new(&path).starts_with(root));
        is_shown.then(|| {
            self.tree.update(cx, |tree, cx| {
                tree.open_above(&path);
                tree.refresh(cx);
            });
            path
        })
    }

    /// Writes a path where the user is typing in the terminal, such as in a message for an agent.
    pub fn insert_path(&self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal.update(cx, |terminal, cx| terminal.insert_paths([path], cx));
        self.focus_terminal(window, cx);
    }

    pub fn focus_terminal(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.terminal.focus_handle(cx), cx);
    }

    fn service(&self, document: &Document) -> Option<Arc<dyn FileService>> {
        match &document.server {
            None => Some(Arc::new(LocalFileService)),
            server if *server == self.server => self.files.clone(),
            _ => None,
        }
    }

    /// Resolves to whether the file was saved.
    pub fn save(&mut self, document: Entity<Document>, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        if document.read(cx).picture.is_some() {
            return Task::ready(true);
        }
        let (path, name, saving, server) = {
            let document = document.read(cx);
            (document.path.clone(), document.name().to_string(), document.saving.clone(), document.server.clone())
        };
        let title = format!("“{name}” couldn’t be saved");
        let Some(files) = self.service(document.read(cx)) else {
            let detail = format!("Reconnect to {} to save this file.", server.as_deref().unwrap_or("the server"));
            prompt::show_error(&title, &detail, window, cx);
            return Task::ready(false);
        };
        let user = self.host().map(|host| host.user.clone());
        cx.spawn_in(window, async move |this, cx| {
            let _saving = saving.lock().await;
            let background = cx.background_executor().clone();
            let unsaved = cx.update(|_, cx| {
                let document = document.read(cx);
                document.unsaved(cx).map(|unsaved| (document.new_problem(&unsaved, cx), document.info, unsaved))
            });
            let result = match unsaved {
                Ok(Ok((problem, opened_info, mut unsaved))) => {
                    if let Some(problem) = problem.await {
                        let answer = cx.prompt(
                            PromptLevel::Info,
                            "This file has a syntax error",
                            Some(&format!("Line {}: {}", problem.line, problem.reason)),
                            &[PromptButton::cancel("Go back"), PromptButton::new("Save anyway")],
                        );
                        let answer = answer.await;
                        if answer == Ok(0) {
                            // Fails only if the window has closed.
                            let _ = this.update_in(cx, |this, window, cx| {
                                this.activate(document.clone(), Some(problem.line), window, cx);
                            });
                        }
                        if answer != Ok(1) {
                            return false;
                        }
                    }
                    // Asked last, so that nothing newer is replaced unnoticed.
                    let current = background.spawn({
                        let (files, path) = (files.clone(), path.clone());
                        async move { files.info(&path) }
                    });
                    let current = current.await;
                    if current.as_ref().is_ok_and(|current| *current != opened_info) {
                        let comparing = background.spawn({
                            let (files, path) = (files.clone(), path.clone());
                            async move {
                                let newer = files.read(&path).ok();
                                let is_unchanged = newer.as_ref().is_some_and(|newer| unsaved.is_unchanged(newer));
                                let wanted = newer.as_ref().filter(|_| !is_unchanged);
                                let can_keep_both = wanted.is_some_and(|newer| unsaved.merged_into(newer).is_some());
                                (newer, is_unchanged, can_keep_both, unsaved)
                            }
                        });
                        let (newer, is_unchanged, can_keep_both);
                        (newer, is_unchanged, can_keep_both, unsaved) = comparing.await;
                        if !is_unchanged {
                            let mut buttons = vec![PromptButton::new("Save anyway"), PromptButton::cancel("Cancel")];
                            buttons.extend(newer.is_some().then(|| PromptButton::new("Compare")));
                            buttons.extend(can_keep_both.then(|| PromptButton::new("Keep both")));
                            let detail = match can_keep_both {
                                true => {
                                    "Saving replaces the newer version with yours. The changes are in different places, \
                                     so you can also keep both."
                                }
                                false => "Saving replaces the newer version with yours.",
                            };
                            let answer = cx.prompt(
                                PromptLevel::Critical,
                                &format!("“{name}” has changed since you opened it"),
                                Some(detail),
                                &buttons,
                            );
                            match (answer.await, newer) {
                                (Ok(0), _) => {}
                                (Ok(answer @ (2 | 3)), Some(newer)) => {
                                    // Fails only if the window has closed.
                                    let _ = this.update_in(cx, |this, window, cx| {
                                        this.activate(document.clone(), None, window, cx);
                                        document.update(cx, |document, cx| match current {
                                            Ok(info) if answer == 3 => document.keep_both(newer, info, window, cx),
                                            _ => document.compare_with(newer, window, cx),
                                        });
                                    });
                                    return false;
                                }
                                _ => return false,
                            }
                        }
                    }
                    let contents = Arc::new(std::mem::take(&mut unsaved.contents));
                    let size = contents.len() as u64;
                    let is_gone = current.as_ref().is_err_and(FileError::is_missing);
                    let written = background.spawn({
                        let (files, path, contents) = (files.clone(), path.clone(), contents.clone());
                        async move {
                            // Its folder may have gone with it.
                            if is_gone {
                                files.create_directories_above(&path)?;
                                // A file with secrets must not come back readable for everybody.
                                let permissions = opened_info.permissions & 0o777;
                                let there = files.list(parent(&path)).unwrap_or_default();
                                // A link stays one, and what it leads to comes back.
                                if there.iter().any(|item| item.is_symlink && item.path == path) {
                                    match files.write(&path, &[]) {
                                        // Its folder is gone as well, so the file takes the place of the link.
                                        Err(error) if error.is_missing() => {}
                                        result => {
                                            result?;
                                            files.set_permissions(&path, permissions | 0o600)?;
                                            return files.write(&path, &contents);
                                        }
                                    }
                                }
                                if permissions != 0 {
                                    return files.receive(&path, &mut contents.as_slice(), permissions);
                                }
                            }
                            files.write(&path, &contents)
                        }
                    });
                    let written = match written.await {
                        // `sudo` would create it with the wrong owner and permissions.
                        Err(refusal) if refusal.is_denied() && is_gone => {
                            Err(FileError::Message(
                                "The file is no longer there, and you don’t have permission to create it again.".into(),
                            ))
                        }
                        Err(refusal) if refusal.is_denied() => {
                            Self::save_as_administrator(&this, &path, contents, files.clone(), refusal, cx).await
                        }
                        written => written.map(|()| true),
                    };
                    match written {
                        Ok(false) => return false,
                        Ok(true) => {
                            let (files, path) = (files.clone(), path.clone());
                            let info = background.spawn(async move { files.info(&path) }).await;
                            // With another size, somebody has changed it since, and that is still to be noticed.
                            info.map(|info| (unsaved, FileInfo { size, ..info }))
                        }
                        Err(error) => Err(error),
                    }
                }
                Ok(Err(error)) => Err(error),
                // The window has closed.
                Err(_) => return false,
            };
            let is_saved = result.is_ok();
            if is_saved {
                // Fails only if the terminal has closed.
                let _ = this.update(cx, |this, cx| this.mark_changed_files(cx));
            }
            let shown = cx.update(|window, cx| match result {
                Ok((unsaved, info)) => document.update(cx, |document, cx| {
                    document.mark_saved(unsaved, info, window, cx);
                    document.look_for_next_step(files, user, cx);
                }),
                Err(error) => prompt::show_error(&title, &error.to_string(), window, cx),
            });
            shown.is_ok() && is_saved
        })
    }

    pub fn close(&mut self, document: Entity<Document>, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut document.as_mut(cx).is_closing, true) {
            return;
        }
        let saving = document.read(cx).is_saving().then(|| document.read(cx).saving.clone());
        cx.spawn_in(window, async move |this, cx| {
            // It may be all that was to be saved.
            if let Some(saving) = saving {
                select(saving.lock(), cx.background_executor().timer(SAVING_PATIENCE)).await;
            }
            document.update(cx, |document, _| document.is_closing = false);
            let confirming = this.update_in(cx, |this, window, cx| this.confirm_loss(document.clone(), window, cx));
            if let Ok(confirming) = confirming
                && confirming.await
            {
                // Fails only if the window has closed.
                let _ = this.update_in(cx, |this, window, cx| this.remove(&document, window, cx));
            }
        })
        .detach();
    }

    /// Asks what becomes of unsaved changes, and saves them if the user wants that. Resolves to false if the file has to
    /// stay open.
    fn confirm_loss(&mut self, document: Entity<Document>, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        if !document.read(cx).is_dirty() {
            return Task::ready(true);
        }
        let name = document.read(cx).name().to_string();
        cx.spawn_in(window, async move |this, cx| {
            let answer = cx.prompt(
                PromptLevel::Info,
                &format!("Do you want to save the changes to “{name}”?"),
                Some("Your changes will be lost if you don’t save them."),
                &[PromptButton::ok("Save"), PromptButton::cancel("Cancel"), PromptButton::new("Don’t save")],
            );
            match answer.await {
                Ok(0) => {
                    let Ok(saving) = this.update_in(cx, |this, window, cx| this.save(document.clone(), window, cx))
                    else {
                        return false;
                    };
                    // What was typed during a slow save isn’t in the file, so it stays open.
                    saving.await && !document.read_with(cx, |document, _| document.is_dirty())
                }
                Ok(2) => {
                    document.update(cx, |document, _| document.discard());
                    true
                }
                _ => false,
            }
        })
    }

    fn remove(&mut self, document: &Entity<Document>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.documents.iter().position(|open| open == document) else { return };
        self.documents.remove(index);
        let waiting = document.update(cx, |document, _| std::mem::take(&mut document.waiting));
        let was_awaited = !waiting.is_empty();
        waiting.into_iter().for_each(FileToEdit::finish);
        // The decoded picture would stay in memory otherwise.
        if let Some(picture) = document.read(cx).picture.clone() {
            picture.remove_asset(cx);
        }
        if self.active_document.as_ref() == Some(document) {
            self.active_document = self.documents.get(index).or(self.documents.last()).cloned();
            if self.active_document.is_some() && !was_awaited {
                self.focus_editor(window, cx);
            } else {
                self.focus_terminal(window, cx);
            }
        }
        cx.notify();
    }

    /// Puts a file in another place among the tabs.
    pub fn move_document(&mut self, document: &Entity<Document>, index: usize, cx: &mut Context<Self>) {
        // It may be a tab of the terminal beside this one.
        let Some(from) = self.documents.iter().position(|open| open == document) else { return };
        let document = self.documents.remove(from);
        self.documents.insert(index.min(self.documents.len()), document);
        cx.notify();
    }

    /// Asks about unsaved files and, unless the user has said already what becomes of it, a running command. Resolves to
    /// false if the user cancelled. Files stay open until the terminal closes, because the user can still cancel.
    pub fn confirm_close(
        &mut self,
        asks_about_command: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let confirming = self.confirm_each(asks_about_command, window, cx);
        cx.spawn(async move |this, cx| {
            let is_closing = confirming.await;
            if !is_closing {
                // Fails only if the terminal has closed.
                let _ = this.update(cx, |this, cx| this.stay_open(cx));
            }
            is_closing
        })
    }

    /// The user doesn’t want to close the terminal after all, or another one that was to be closed with it, so the next
    /// time they are asked again.
    pub fn stay_open(&mut self, cx: &mut Context<Self>) {
        for document in &self.documents {
            document.update(cx, |document, _| document.forget_decision());
        }
    }

    fn confirm_each(&mut self, asks_about_command: bool, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        cx.spawn_in(window, async move |this, cx| {
            let mut given_up = Vec::new();
            loop {
                // Closing in the middle of a save could leave half of the file. It may also be all that was to be saved.
                let saving = this.update(cx, |this, cx| {
                    let mut documents = this.documents.iter().filter(|document| !given_up.contains(*document));
                    let document = documents.find(|document| document.read(cx).is_saving())?;
                    let (saving, name) = (document.read(cx).saving.clone(), document.read(cx).name().to_string());
                    Some((document.clone(), saving, name))
                });
                if let Ok(Some((document, saving, name))) = saving {
                    let patience = cx.background_executor().timer(SAVING_PATIENCE);
                    let _ = this.update(cx, |this, _| this.is_waiting_for_save = true);
                    let is_slow = matches!(select(saving.lock(), patience).await, Either::Right(_));
                    let _ = this.update(cx, |this, _| this.is_waiting_for_save = false);
                    if is_slow {
                        let answer = cx.prompt(
                            PromptLevel::Critical,
                            &format!("“{name}” is still being saved"),
                            Some("If you close this terminal now, the file may be left incomplete."),
                            &[PromptButton::new("Close anyway"), PromptButton::cancel("Cancel")],
                        );
                        if answer.await != Ok(0) {
                            return false;
                        }
                        document.update(cx, |document, _| document.discard());
                        given_up.push(document);
                    }
                    continue;
                }
                let confirming = this.update_in(cx, |this, window, cx| {
                    let document = this.documents.iter().find(|document| document.read(cx).is_undecided())?.clone();
                    this.activate(document.clone(), None, window, cx);
                    Some(this.confirm_loss(document, window, cx))
                });
                match confirming {
                    Ok(Some(confirming)) => {
                        if !confirming.await {
                            return false;
                        }
                    }
                    Ok(None) => break,
                    // The window has closed.
                    Err(_) => return true,
                }
            }
            let unopened = this.update(cx, |this, _| {
                let document = this.unopened_draft().filter(|_| asks_about_command)?;
                Some(file_name(&document.path).to_string())
            });
            if let Ok(Some(name)) = unopened {
                let answer = cx.prompt(
                    PromptLevel::Critical,
                    &format!("“{name}” has changes from last time that aren’t saved"),
                    Some(
                        "They can be saved once the file is open again. If you close this terminal, you may lose them.",
                    ),
                    &[PromptButton::new("Close anyway"), PromptButton::cancel("Cancel")],
                );
                if answer.await != Ok(0) {
                    return false;
                }
            }
            if this.update(cx, |this, _| this.is_transferring()).unwrap_or(false) {
                let answer = cx.prompt(
                    PromptLevel::Info,
                    "Do you want to stop copying files?",
                    Some("Closing this terminal stops the copy before it is done."),
                    &[PromptButton::ok("Close"), PromptButton::cancel("Cancel")],
                );
                if answer.await != Ok(0) {
                    return false;
                }
            }
            let running = this.update(cx, |this, cx| {
                let command = this.running_program(cx).filter(|_| asks_about_command)?;
                Some(command.chars().take(60).collect::<String>())
            });
            let Ok(Some(command)) = running else { return true };
            let answer = cx.prompt(
                PromptLevel::Info,
                &format!("Do you want to stop “{command}”?"),
                Some("Closing this terminal stops the command."),
                &[PromptButton::ok("Close"), PromptButton::cancel("Cancel")],
            );
            answer.await == Ok(0)
        })
    }

    /// Points open documents at their new location after a rename on `server`.
    pub fn moved(&mut self, server: Option<&str>, path: &str, destination: &str, cx: &mut Context<Self>) {
        if self.server() == server {
            self.tree.update(cx, |tree, cx| tree.look_again(cx));
        }
        let prefix = format!("{path}/");
        for document in &self.documents {
            document.update(cx, |document, cx| {
                if document.server.as_deref() != server {
                    return;
                }
                if document.path == path {
                    document.path = destination.into();
                    document.next_step = None;
                } else if let Some(rest) = document.path.strip_prefix(&prefix) {
                    document.path = join(destination, rest);
                    document.next_step = None;
                }
                cx.notify();
            });
        }
    }
}
