use gpui_kit::*;
use thedott_core::models::Bookmark;
use thedott_core::services::shell_integration::quoted;

use super::Workspace;
use crate::actions::CompareAttempts;
use crate::prompt;
use crate::session::{Attempt, Session};
use crate::views::attempts_dialog::{AttemptsDialog, AttemptsDialogEvent};

/// Several agents that got the same task.
impl Workspace {
    /// Shows the attempts at the task of the terminal in front, or else at the latest one.
    pub(super) fn compare_attempts(&mut self, _: &CompareAttempts, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<AttemptsDialog>(window, cx) {
            return;
        }
        let attempts: Vec<_> = self
            .sessions
            .iter()
            .filter_map(|session| Some((session.clone(), session.read(cx).attempt()?.clone())))
            .collect();
        let current = self.session().and_then(|session| session.read(cx).attempt());
        let Some(shown) = current.or(attempts.last().map(|(_, attempt)| attempt)).cloned() else {
            let detail = "Choose Agent › New Task… and then “Give it to another agent too”.";
            return prompt::show_error("There are no attempts to compare", detail, window, cx);
        };
        let is_same = |attempt: &Attempt| attempt.task == shown.task && attempt.origin == shown.origin;
        let attempts = attempts.into_iter().filter(|(_, attempt)| is_same(attempt)).collect();
        let dialog = cx.new(|cx| AttemptsDialog::new(attempts, window, cx));
        cx.subscribe_in(&dialog, window, |this, _, event: &AttemptsDialogEvent, window, cx| {
            this.dismiss(window, cx);
            match event {
                AttemptsDialogEvent::Close => {}
                AttemptsDialogEvent::Show(session) => this.show_session(session, window, cx),
                AttemptsDialogEvent::Review(session) => {
                    this.show_session(session, window, cx);
                    session.update(cx, |session, cx| {
                        if session.review().is_none() {
                            session.toggle_review(window, cx);
                        }
                    });
                }
                AttemptsDialogEvent::Merge(session) => this.propose_merge(session, window, cx),
            }
        })
        .detach();
        self.show_dialog(dialog, cx);
    }

    pub(in crate::views) fn show_session(
        &mut self,
        session: &Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.sessions.iter().position(|open| open == session) {
            self.show(index, window, cx);
        }
    }

    /// Puts the command at a prompt in the folder that the task was given in. The user runs it.
    fn propose_merge(&mut self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) {
        let current = session.read(cx);
        let Some(attempt) = current.attempt().cloned() else { return };
        let host = current.host().cloned();
        let command = format!("git merge {}", quoted(&attempt.branch));
        let place = Bookmark { host, path: attempt.origin };
        let free = self.sessions.iter().position(|open| {
            let open = open.read(cx);
            place.is_on(open.host()) && open.directory() == Some(&place.path) && open.is_at_prompt(cx)
        });
        if let Some(index) = free {
            self.show(index, window, cx);
            return self.sessions[index].clone().update(cx, |session, cx| session.suggest(&command, window, cx));
        }
        let index = self.sessions.len();
        let opened = self.open_at(place, index, window, cx);
        opened.update(cx, |session, _| session.propose_at_start(command));
        self.show(index, window, cx);
    }
}
