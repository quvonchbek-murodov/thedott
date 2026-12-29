use std::sync::Arc;

use gpui_kit::*;
use thedott_core::models::Bookmark;
use thedott_core::services::SshConnection;
use thedott_core::services::plain_text::without_disguises;
use thedott_core::services::worktrees::{self, Contents};

use super::Workspace;
use crate::actions::ShowWorktrees;
use crate::prompt;
use crate::session::Session;
use crate::views::worktrees_dialog::{WorktreesDialog, WorktreesDialogEvent};

/// How many ignored files are named before a worktree is deleted.
const IGNORED_SHOWN: usize = 4;
/// How much of a command that would be stopped is shown.
const COMMAND_SHOWN: usize = 60;
const NOT_DELETED: &str = "The worktree couldn’t be deleted";

/// The folders that agents were given to work in.
impl Workspace {
    /// Shows all worktrees of the repository around the terminal in front.
    pub(super) fn show_worktrees(&mut self, _: &ShowWorktrees, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<WorktreesDialog>(window, cx) {
            return;
        }
        let Some(session) = self.session().map(|session| session.read(cx)) else { return };
        let Some(directory) = session.directory().map(String::from) else { return };
        let (connection, host) = (session.connection().cloned(), session.host().cloned());
        if host.is_some() && connection.is_none() {
            return prompt::show_disconnected(window, cx);
        }
        let dialog = cx.new(|cx| WorktreesDialog::new(connection.clone(), directory, window, cx));
        cx.subscribe_in(&dialog, window, move |this, dialog, event: &WorktreesDialogEvent, window, cx| match event {
            WorktreesDialogEvent::Close => this.dismiss(window, cx),
            WorktreesDialogEvent::Open(path) => {
                this.dismiss(window, cx);
                let place = Bookmark { host: host.clone(), path: path.clone() };
                let finding = this.sessions_in(&place, connection.clone(), cx);
                cx.spawn_in(window, async move |this, cx| {
                    let sessions = finding.await;
                    // Fails only if the window has closed.
                    let _ = this.update_in(cx, |this, window, cx| match sessions.first() {
                        Some(session) => this.show_session(session, window, cx),
                        None => drop(this.open_last(place, None, window, cx)),
                    });
                })
                .detach();
            }
            WorktreesDialogEvent::Delete(path) => {
                let place = Bookmark { host: host.clone(), path: path.clone() };
                let finding = this.sessions_in(&place, connection.clone(), cx);
                let deleting = this.delete_folder(path.clone(), connection.clone(), finding, window, cx);
                let dialog = dialog.downgrade();
                cx.spawn(async move |_, cx| {
                    if deleting.await {
                        // Fails only if the dialog has closed.
                        let _ = dialog.update(cx, |dialog, cx| dialog.look(cx));
                    }
                })
                .detach();
            }
        })
        .detach();
        self.show_dialog(dialog, cx);
    }

    /// The terminals whose shells are in a worktree. They may have gone there through a link.
    fn sessions_in(
        &self,
        place: &Bookmark,
        connection: Option<Arc<SshConnection>>,
        cx: &App,
    ) -> Task<Vec<Entity<Session>>> {
        let in_worktree = |session: &Entity<Session>| {
            let current = session.read(cx);
            let path = current.worktree().filter(|_| current.host() == place.host.as_ref())?;
            Some((session.clone(), path.to_string()))
        };
        let (sessions, mut paths): (Vec<_>, Vec<_>) = self.sessions.iter().filter_map(in_worktree).unzip();
        paths.push(place.path.clone());
        cx.background_executor().spawn(async move {
            // Without an answer, the paths are compared as they are.
            let mut paths = worktrees::resolved(connection.as_deref(), &paths).unwrap_or(paths);
            let place = paths.pop();
            sessions.into_iter().zip(paths).filter(|(_, path)| Some(path) == place.as_ref()).map(|it| it.0).collect()
        })
    }

    /// Closes a terminal and deletes the worktree it is in.
    pub fn delete_worktree(&mut self, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let current = session.read(cx);
        let Some(path) = current.worktree().map(String::from) else { return };
        let (place, connection) = (current.bookmark(path.clone()), current.connection().cloned());
        if current.host().is_some() && connection.is_none() {
            return prompt::show_disconnected(window, cx);
        }
        let sessions = self.sessions_in(&place, connection.clone(), cx);
        self.delete_folder(path, connection, sessions, window, cx).detach();
    }

    /// Deletes a worktree and closes the terminals in it, after asking. The branch stays. Gives whether it is gone.
    fn delete_folder(
        &mut self,
        path: String,
        connection: Option<Arc<SshConnection>>,
        sessions: Task<Vec<Entity<Session>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        cx.spawn_in(window, async move |this, cx| {
            let background = cx.background_executor().clone();
            let looked = background.spawn({
                let (connection, path) = (connection.clone(), path.clone());
                async move { worktrees::contents(connection.as_deref(), &path) }
            });
            let contents = match looked.await {
                Ok(contents) => contents,
                Err(error) => {
                    // Fails only if the window has closed, here and below.
                    let _ = cx.update(|window, cx| prompt::show_error(NOT_DELETED, &error.to_string(), window, cx));
                    return false;
                }
            };
            let sessions = sessions.await;
            let command = |session: &Entity<Session>, cx: &App| session.read(cx).running_program(cx).map(String::from);
            let running = cx.update(|_, cx| sessions.iter().map(|session| command(session, cx)).collect::<Vec<_>>());
            let Ok(running) = running else { return false };
            let detail = without_disguises(&losses(&contents, &running));
            let question = format!("Delete the folder {}?", without_disguises(&path));
            let answers = [PromptButton::new("Delete"), PromptButton::cancel("Cancel")];
            let answer =
                cx.update(|window, cx| window.prompt(PromptLevel::Critical, &question, Some(&detail), &answers, cx));
            let Ok(answer) = answer else { return false };
            if answer.await != Ok(0) {
                return false;
            }
            for (session, known) in sessions.iter().zip(&running) {
                // Files that are open here may be from other folders, and something else may be running by now.
                let confirming = cx.update(|window, cx| {
                    let state = session.read(cx);
                    let asks_about_command = state.has_unopened_draft() || command(session, cx) != *known;
                    let is_needed =
                        state.has_unfinished_files(cx) || asks_about_command && state.needs_confirmation(cx);
                    is_needed.then(|| {
                        session.update(cx, |session, cx| session.confirm_close(asks_about_command, window, cx))
                    })
                });
                if let Ok(Some(confirming)) = confirming
                    && !confirming.await
                {
                    // Fails only if the window has closed.
                    let _ = this.update(cx, |this, cx| this.stay_open(cx));
                    return false;
                }
            }
            let by_force = contents.has_changes || contents.has_submodules;
            // Without force, git itself refuses to delete changes that have come up since the question.
            if by_force && !contents.has_changes {
                let looked = background.spawn({
                    let (connection, path) = (connection.clone(), path.clone());
                    async move { worktrees::contents(connection.as_deref(), &path) }
                });
                let problem = match looked.await {
                    Ok(now) if now.has_changes => Some("It has changes now that aren’t committed.".to_string()),
                    Ok(_) => None,
                    Err(error) => Some(error.to_string()),
                };
                if let Some(problem) = problem {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.stay_open(cx);
                        prompt::show_error(NOT_DELETED, &problem, window, cx);
                    });
                    return false;
                }
            }
            let removed =
                background.spawn(async move { worktrees::remove(connection.as_deref(), &path, by_force) }).await;
            let is_removed = removed.is_ok();
            let _ = this.update_in(cx, |this, window, cx| match removed {
                Ok(()) => {
                    // Something may have been typed since the questions.
                    let is_done = |session: &&Entity<Session>, cx: &App| !session.read(cx).has_undecided_files(cx);
                    let done: Vec<_> = sessions.iter().filter(|session| is_done(session, cx)).collect();
                    done.into_iter().for_each(|session| this.remove(session, window, cx));
                    this.stay_open(cx);
                }
                Err(error) => {
                    this.stay_open(cx);
                    prompt::show_error(NOT_DELETED, &error.to_string(), window, cx);
                }
            });
            is_removed
        })
    }
}

/// What the user has to know before a worktree is deleted. `running` has the command of each terminal in it.
fn losses(contents: &Contents, running: &[Option<String>]) -> String {
    let changes = match contents.has_changes {
        true => "It has changes that aren’t committed, and they will be lost.",
        false => "All changes in it are committed.",
    };
    let branch = match &contents.branch {
        Some(branch) => format!("The branch “{branch}” stays."),
        None => "It isn’t on a branch, so commits that are only here will be lost too.".into(),
    };
    let mut text = format!("{changes} {branch}");
    if contents.has_submodules {
        text += " Its submodules are deleted too, with commits in them that you haven’t pushed.";
    }
    if !contents.ignored.is_empty() {
        let shown = contents.ignored.iter().take(IGNORED_SHOWN).map(String::as_str).collect::<Vec<_>>().join(", ");
        let more = if contents.ignored.len() > IGNORED_SHOWN { " and more" } else { "" };
        text += &format!(" Files that git ignores are deleted as well: {shown}{more}.");
    }
    let commands = running.iter().flatten().map(|command| command.chars().take(COMMAND_SHOWN).collect::<String>());
    let commands = commands.map(|command| format!("“{command}”")).collect::<Vec<_>>().join(" and ");
    text += &match running.len() {
        0 => return text,
        1 => " The terminal in it closes".into(),
        terminals => format!(" The {terminals} terminals in it close"),
    };
    text += &if commands.is_empty() { ".".into() } else { format!(", which stops {commands}.") };
    text
}
