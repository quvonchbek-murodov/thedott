use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

use gpui_kit::*;
use thedott_core::models::file_item::file_name;
use thedott_core::services::FileError;
use thedott_core::services::file_transfer::temporary_copy;

use super::Session;
use crate::prompt;

/// Larger files are better uploaded to a folder, where they can be seen and removed.
const LARGEST: u64 = 50 * 1024 * 1024;

/// Gives pictures and files to the program in the terminal, also when it runs on a server. It gets the path of a
/// temporary copy, which agents such as Claude Code read as an attachment.
impl Session {
    pub(super) fn pass_image(&mut self, image: &Image, window: &mut Window, cx: &mut Context<Self>) {
        let (name, contents) = (format!("image.{}", image.format.extension()), image.bytes.clone());
        self.pass(move || Ok(vec![(name, Box::new(std::io::Cursor::new(contents)) as Contents)]), window, cx);
    }

    pub(super) fn pass_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let open = move || {
            let open = |path: PathBuf| {
                let name = file_name(&path.to_string_lossy()).to_string();
                let file = File::open(&path)?;
                let info = file.metadata()?;
                if !info.is_file() || info.len() > LARGEST {
                    let reason =
                        format!("“{name}” is a folder or larger than 50 MB. Drop it on the files panel to upload it.");
                    return Err(FileError::Message(reason));
                }
                Ok((name, Box::new(file) as Contents))
            };
            paths.into_iter().map(open).collect()
        };
        self.pass(open, window, cx);
    }

    fn pass(
        &mut self,
        open: impl FnOnce() -> Result<Vec<(String, Contents)>, FileError> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(files) = self.files.clone() else {
            let detail = self.files_error.unwrap_or("Log in to the server first, then try again.");
            return prompt::show_error("The file couldn’t be uploaded", detail, window, cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let copied = cx.background_executor().spawn(async move {
                let copy = |(name, mut contents): (String, Contents)| temporary_copy(&*files, &name, &mut contents);
                open()?.into_iter().map(copy).collect::<Result<Vec<_>, FileError>>()
            });
            let copied = copied.await;
            // Fails only if the terminal has closed.
            let _ = this.update_in(cx, |this, window, cx| match copied {
                Ok(copies) => this.terminal.update(cx, |terminal, cx| terminal.insert_paths(copies, cx)),
                Err(error) => prompt::show_error("The file couldn’t be uploaded", &error.to_string(), window, cx),
            });
        })
        .detach();
    }
}

type Contents = Box<dyn Read + Send>;
