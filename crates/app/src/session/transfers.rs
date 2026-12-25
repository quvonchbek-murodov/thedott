use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use thedott_core::models::FileItem;
use thedott_core::models::file_item::file_name;
use thedott_core::services::app_paths;
use thedott_core::services::file_transfer::{TransferProgress, Upload, download};

use super::Session;
use crate::prompt;

/// A copy that is running, or a download that has finished.
pub struct Transfer {
    pub id: usize,
    pub label: String,
    pub progress: Arc<TransferProgress>,
    /// Where a finished download is.
    pub result: Option<PathBuf>,
}

/// Copies files between this Mac and the folder in the file panel.
impl Session {
    pub fn transfers(&self) -> &[Transfer] {
        &self.transfers
    }

    pub(super) fn is_transferring(&self) -> bool {
        self.transfers.iter().any(|transfer| transfer.result.is_none())
    }

    pub fn dismiss_transfer(&mut self, id: usize, cx: &mut Context<Self>) {
        self.transfers.retain(|transfer| transfer.id != id);
        cx.notify();
    }

    fn add_transfer(&mut self, label: String, cx: &mut Context<Self>) -> (usize, Arc<TransferProgress>) {
        let id = self.last_transfer + 1;
        self.last_transfer = id;
        let progress = Arc::new(TransferProgress::default());
        self.transfers.push(Transfer { id, label, progress: progress.clone(), result: None });
        // The copy runs on another thread, so look at how far it is from time to time.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let is_running = this.update(cx, |this, cx| {
                    cx.notify();
                    this.transfers.iter().any(|transfer| transfer.id == id && transfer.result.is_none())
                });
                if !is_running.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
        (id, progress)
    }

    /// Takes files from this Mac dropped on the terminal: a server gets a copy in the folder of its shell, and a shell
    /// on this Mac gets their paths.
    pub fn receive_dropped(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        if self.host().is_none() {
            let paths = paths.iter().map(|path| path.to_string_lossy().into_owned());
            self.terminal.update(cx, |terminal, cx| terminal.insert_paths(paths, cx));
            return self.focus_terminal(window, cx);
        }
        // An agent is to look at them, so they don’t belong among the files it works on.
        if self.server.is_some() && self.runs_agent(cx) {
            return self.pass_files(paths.to_vec(), window, cx);
        }
        let directory = self.directory().or(self.tree.read(cx).root()).map(String::from);
        match directory.filter(|_| self.server.is_some()) {
            Some(directory) => self.upload(paths.to_vec(), directory, window, cx),
            None => {
                let detail = self.files_error.unwrap_or("Log in to the server first, then drop them again.");
                prompt::show_error("The files couldn’t be uploaded", detail, window, cx);
            }
        }
    }

    /// Copies files from this Mac into a folder, asking first if that would replace anything.
    pub fn upload(&mut self, sources: Vec<PathBuf>, directory: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(files) = self.files.clone() else { return };
        let verb = if files.is_local() { "Copying" } else { "Uploading" };
        let title = if files.is_local() { "The files couldn’t be copied" } else { "The upload didn’t finish" };
        let folder = file_name(&directory).to_string();
        cx.spawn_in(window, async move |this, cx| {
            let background = cx.background_executor().clone();
            let label = match &*sources {
                [source] => format!("{verb} “{}” to “{folder}”", file_name(&source.to_string_lossy())),
                sources => format!("{verb} {} items to “{folder}”", sources.len()),
            };
            let upload = match background.spawn(async move { Upload::new(files, &sources, directory) }).await {
                Ok(upload) if upload.is_empty() => return,
                Ok(upload) => upload,
                Err(error) => {
                    // Fails only if the window has closed.
                    let _ = cx.update(|window, cx| prompt::show_error(title, &error.to_string(), window, cx));
                    return;
                }
            };
            let question = match upload.conflicts() {
                [] => None,
                [name] => Some(format!("Replace “{name}” in “{folder}”?")),
                names => Some(format!("Replace {} items in “{folder}”?", names.len())),
            };
            if let Some(question) = question {
                let answer = cx.prompt(
                    PromptLevel::Critical,
                    &question,
                    Some("Files with the same names will be replaced. You can’t undo this."),
                    &[PromptButton::new("Replace"), PromptButton::cancel("Cancel")],
                );
                if answer.await != Ok(0) {
                    return;
                }
            }
            let Ok((id, progress)) = this.update(cx, |this, cx| this.add_transfer(label, cx)) else { return };
            let result = background
                .spawn({
                    let progress = progress.clone();
                    async move { upload.run(&progress) }
                })
                .await;
            // Fails only if the window has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                this.dismiss_transfer(id, cx);
                this.tree.update(cx, |tree, cx| tree.refresh(cx));
                match result {
                    Ok(skipped) => report_skipped(skipped, window, cx),
                    Err(_) if progress.is_cancelled() => {}
                    Err(error) => prompt::show_error(title, &error.to_string(), window, cx),
                }
            });
        })
        .detach();
    }

    /// Copies a file or folder from the server into the Downloads folder.
    pub fn download(&mut self, item: FileItem, window: &mut Window, cx: &mut Context<Self>) {
        let Some(files) = self.files.clone() else { return };
        let (id, progress) = self.add_transfer(format!("Downloading “{}”", item.name()), cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let progress = progress.clone();
                    async move { download(&*files, &item, &app_paths::home().join("Downloads"), &progress) }
                })
                .await;
            // Fails only if the window has closed.
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(downloaded) => {
                    if let Some(transfer) = this.transfers.iter_mut().find(|transfer| transfer.id == id) {
                        transfer.label = format!("Downloaded “{}”", file_name(&downloaded.path.to_string_lossy()));
                        transfer.result = Some(downloaded.path);
                    }
                    report_skipped(downloaded.skipped, window, cx);
                    cx.notify();
                }
                Err(error) => {
                    this.dismiss_transfer(id, cx);
                    if !progress.is_cancelled() {
                        prompt::show_error("The download didn’t finish", &error.to_string(), window, cx);
                    }
                }
            });
        })
        .detach();
    }
}

fn report_skipped(count: usize, window: &mut Window, cx: &mut App) {
    if count > 0 {
        let title = if count == 1 { "1 item was left out".into() } else { format!("{count} items were left out") };
        prompt::show_error(&title, "Links to folders, broken links and special files aren’t copied.", window, cx);
    }
}
