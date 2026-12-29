use gpui_kit::*;
use thedott_core::services::app_paths;
use thedott_core::services::recent_changes::Next;

use super::Workspace;
use crate::actions::{ShowRecentChanges, ShowUsedSpace};
use crate::prompt;
use crate::views::recent_changes::{RecentChanges, RecentChangesEvent};
use crate::views::space_dialog::{SpaceDialog, SpaceDialogEvent};

/// What fills the disks, and what has changed on them.
impl Workspace {
    pub(super) fn show_used_space(&mut self, _: &ShowUsedSpace, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_open::<SpaceDialog>(window, cx) {
            self.show_space_of(None, window, cx);
        }
    }

    pub(super) fn show_recent_changes(&mut self, _: &ShowRecentChanges, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_open::<RecentChanges>(window, cx) {
            return;
        }
        let Some(origin) = self.session().cloned() else { return };
        let session = origin.read(cx);
        let (connection, host) = (session.connection().cloned(), session.host().cloned());
        if host.is_some() && connection.is_none() {
            return prompt::show_disconnected(window, cx);
        }
        let changes = cx.new(|cx| RecentChanges::new(connection, window, cx));
        cx.subscribe_in(&changes, window, move |this, _, event: &RecentChangesEvent, window, cx| {
            this.dismiss(window, cx);
            let next = match event {
                RecentChangesEvent::Dismiss => return,
                RecentChangesEvent::Send(message) => {
                    return origin.update(cx, |session, cx| session.send_problem(message.clone(), cx));
                }
                RecentChangesEvent::Choose(next) => next,
            };
            // Another terminal may be in front by now, and the same path elsewhere is something else.
            let Some(index) = this.sessions.iter().position(|open| *open == origin) else { return };
            if origin.read(cx).host() != host.as_ref() {
                return prompt::show_disconnected(window, cx);
            }
            this.show(index, window, cx);
            match next {
                Next::Run(command) => {
                    let command = origin.read(cx).for_user(command.clone());
                    this.propose_command(command, window, cx);
                }
                Next::Open(path) => origin.update(cx, |session, cx| session.open(path.clone(), None, window, cx)),
            }
        })
        .detach();
        self.show_dialog(changes, cx);
    }

    /// Begins with a disk, or with the folder of the terminal in front.
    pub fn show_space_of(&mut self, disk: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(origin) = self.session().cloned() else { return };
        let session = origin.read(cx);
        let (connection, host) = (session.connection().cloned(), session.host().cloned());
        if host.is_some() && connection.is_none() {
            return prompt::show_disconnected(window, cx);
        }
        // The files of a user fill the disk of a Mac, and its top folder shows them as if they were elsewhere.
        let is_mac_disk = host.is_none() && disk.as_deref() == Some("/");
        let home = is_mac_disk.then(|| app_paths::home().to_string_lossy().into_owned());
        let Some(folder) = home.or(disk).or_else(|| session.directory().map(String::from)) else { return };
        let dialog = cx.new(|cx| SpaceDialog::new(connection, folder, window, cx));
        cx.subscribe_in(&dialog, window, move |this, _, event: &SpaceDialogEvent, window, cx| {
            this.dismiss(window, cx);
            let SpaceDialogEvent::Propose(command) = event else { return };
            // Another terminal may be in front by now, and the same path elsewhere is something else.
            let Some(index) = this.sessions.iter().position(|open| *open == origin) else { return };
            if origin.read(cx).host() != host.as_ref() {
                return prompt::show_disconnected(window, cx);
            }
            this.show(index, window, cx);
            this.propose_command(command.clone(), window, cx);
        })
        .detach();
        self.show_dialog(dialog, cx);
    }
}
