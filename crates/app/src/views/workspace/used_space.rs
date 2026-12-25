use gpui_kit::*;
use thedott_core::services::app_paths;

use super::Workspace;
use crate::actions::ShowUsedSpace;
use crate::prompt;
use crate::views::space_dialog::{SpaceDialog, SpaceDialogEvent};

/// What fills the disks.
impl Workspace {
    pub(super) fn show_used_space(&mut self, _: &ShowUsedSpace, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_open::<SpaceDialog>(window, cx) {
            self.show_space_of(None, window, cx);
        }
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
