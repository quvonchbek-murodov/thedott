use std::sync::Arc;

use futures::channel::oneshot;
use gpui_kit::*;
use thedott_core::models::file_item::file_name;
use thedott_core::services::{FileError, FileService, administrator, file_transfer};

use super::Session;

/// Saves files that belong to another user, with `sudo` in the terminal, where a password can be typed.
impl Session {
    /// `refusal` is why the file couldn't be saved. Resolves to false if the user cancelled.
    pub(super) async fn save_as_administrator(
        this: &WeakEntity<Self>,
        path: &str,
        contents: Arc<Vec<u8>>,
        files: Arc<dyn FileService>,
        refusal: FileError,
        cx: &mut AsyncWindowContext,
    ) -> Result<bool, FileError> {
        let is_free = |this: &Self, cx: &App| {
            let is_same = |current: &Arc<dyn FileService>| {
                Arc::ptr_eq(current, &files) || (current.is_local() && files.is_local())
            };
            let is_same_place = this.files.as_ref().is_some_and(is_same);
            is_same_place && this.is_at_prompt(cx)
        };
        let can_type = administrator::save_command("", path).is_some();
        if !can_type || !this.read_with(cx, is_free).unwrap_or(false) {
            return Err(refusal);
        }
        let answer = cx.prompt(
            PromptLevel::Info,
            &format!("You don’t have permission to save “{}”", file_name(path)),
            Some("An administrator can. This runs sudo in the terminal, which may ask for your password there."),
            &[PromptButton::ok("Save as administrator"), PromptButton::cancel("Cancel")],
        );
        if answer.await != Ok(0) {
            return Ok(false);
        }
        let background = cx.background_executor().clone();
        let staging = files.clone();
        let staged = background.spawn(async move { administrator::stage(&*staging, &contents) }).await?;
        let running = this.update_in(cx, |this, window, cx| {
            // The user may have started something else since the question.
            let command = administrator::save_command(&staged, path).filter(|_| is_free(this, cx))?;
            let (sender, ended) = oneshot::channel();
            this.administrator_command = Some(sender);
            // The space in front keeps it out of the history.
            this.terminal.update(cx, |terminal, cx| terminal.run(&format!(" {command}"), cx));
            this.focus_terminal(window, cx);
            Some(ended)
        });
        let has_run = match running {
            Ok(Some(ended)) => ended.await.is_ok(),
            _ => false,
        };
        // The prompt may belong to another command, so only the file itself tells whether this one worked.
        let is_saved = background.spawn(async move { administrator::finish(&*files, &staged) }).await;
        if has_run && is_saved {
            return Ok(true);
        }
        Err(FileError::Message(
            "The command in the terminal didn’t finish successfully. Your changes are still open in the editor.".into(),
        ))
    }

    pub(super) fn remove_leftovers(&self, cx: &App) {
        let Some(files) = self.files.clone() else { return };
        let connection = self.connection.clone();
        cx.background_executor()
            .spawn(async move {
                // Tried again with the next connection, both.
                let _ = administrator::remove_leftovers(&*files);
                if let Some(connection) = connection {
                    let _ = file_transfer::remove_old_copies(&connection);
                }
            })
            .detach();
    }
}
