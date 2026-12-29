use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::Bookmark;
use thedott_core::services::app_paths;

use super::Workspace;
use crate::actions::{ReviewPlan, ShowOpenRequests, ShowPipeline};
use crate::prompt;
use crate::session::Session;
use crate::views::pipeline_dialog::{PipelineDialog, PipelineDialogEvent};
use crate::views::plan_dialog::{PlanDialog, PlanDialogEvent};
use crate::views::request_search::{RequestSearch, RequestSearchEvent};

/// What happens to the changes after they are made.
impl Workspace {
    /// Shows the pull request of the branch in the terminal in front, and how its checks go.
    pub(super) fn show_pipeline(&mut self, _: &ShowPipeline, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<PipelineDialog>(window, cx) {
            return;
        }
        let Some(session) = self.session().cloned() else { return };
        let current = session.read(cx);
        let folder = current.checked_folder().filter(|_| current.checked_project().is_some()).map(String::from);
        let Some(folder) = folder else {
            let detail = "Go to a folder in a git repository on this Mac first.";
            return prompt::show_error("There is no branch here", detail, window, cx);
        };
        let place = current.bookmark(current.directory().unwrap_or(&folder).into());
        let dialog = cx.new(|cx| PipelineDialog::new(session.clone(), folder, window, cx));
        cx.subscribe_in(&dialog, window, move |this, _, event: &PipelineDialogEvent, window, cx| {
            this.dismiss(window, cx);
            if let PipelineDialogEvent::Propose(command) = event {
                this.propose_in(&session, &place, command.clone(), window, cx);
            }
        })
        .detach();
        self.show_dialog(dialog, cx);
    }

    /// Shows the user’s open pull requests in all repositories.
    pub(super) fn show_open_requests(&mut self, _: &ShowOpenRequests, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<RequestSearch>(window, cx) {
            return;
        }
        let search = cx.new(|cx| RequestSearch::new(window, cx));
        cx.subscribe_in(&search, window, |this, _, event: &RequestSearchEvent, window, cx| {
            this.dismiss(window, cx);
            // The terminal in front may be on a server, but `gh` was asked on this Mac.
            if let RequestSearchEvent::Propose(command) = event {
                this.open_with_proposal(app_paths::home().to_string_lossy().into(), command.clone(), window, cx);
            }
        })
        .detach();
        self.show_dialog(search, cx);
    }

    /// Shows what a saved Terraform plan in the folder of the terminal in front would do.
    pub(super) fn show_plan(&mut self, _: &ReviewPlan, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<PlanDialog>(window, cx) {
            return;
        }
        let Some(session) = self.session().cloned() else { return };
        let current = session.read(cx);
        let connection = current.connection().cloned();
        if current.host().is_some() && connection.is_none() {
            return prompt::show_disconnected(window, cx);
        }
        let Some(folder) = current.directory().map(String::from) else {
            let detail = "The shell hasn’t said yet which folder it is in. Go to the folder with your .tf files.";
            return prompt::show_error("The folder isn’t known", detail, window, cx);
        };
        let place = current.bookmark(folder.clone());
        let dialog = cx.new(|cx| PlanDialog::new(session.clone(), connection, folder, window, cx));
        cx.subscribe_in(&dialog, window, move |this, _, event: &PlanDialogEvent, window, cx| {
            this.dismiss(window, cx);
            if let PlanDialogEvent::Propose(command) = event {
                this.propose_in(&session, &place, command.clone(), window, cx);
            }
        })
        .detach();
        self.show_dialog(dialog, cx);
    }

    /// Another terminal may be in front by now, or this one somewhere else, where the command would be about something
    /// else.
    pub(super) fn propose_in(
        &mut self,
        origin: &Entity<Session>,
        place: &Bookmark,
        command: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.sessions.iter().position(|open| open == origin) else { return };
        self.show(index, window, cx);
        let current = origin.read(cx);
        if current.directory().is_none_or(|directory| current.bookmark(directory.into()) == *place) {
            return self.propose_command(command, window, cx);
        }
        let session = self.open_at(place.clone(), index + 1, window, cx);
        session.update(cx, |session, _| session.propose_at_start(command));
        self.show(index + 1, window, cx);
    }
}
