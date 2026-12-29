use std::io;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use gpui_kit::SharedString;
use serde::{Deserialize, Serialize};
use thedott_core::models::SshHost;
use thedott_core::models::file_item::FileInfo;
use thedott_core::services::program_keeper::Place;
use thedott_core::services::{app_paths, secrets};

use crate::session::Attempt;
use crate::window_frame::WindowFrame;

/// What was open when the app quit, kept in `~/Library/Application Support/thedott.dev/windows.json`.
/// It holds paths, hosts, messages for agents and text that isn’t saved yet, but no text that seems to hold a password.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedWindow {
    pub terminals: Vec<SavedTerminal>,
    pub active: usize,
    /// Terminals shown side by side, by their place in `terminals`.
    pub pairs: Vec<[usize; 2]>,
    pub frame: Option<WindowFrame>,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedTerminal {
    /// The server it was on, or `None` for this Mac.
    pub host: Option<SshHost>,
    pub directory: Option<String>,
    /// The name the user gave it.
    pub name: Option<String>,
    /// Continues the agent that was running. It is put at the prompt, and the user decides whether to run it.
    pub resume_command: Option<String>,
    pub attempt: Option<Attempt>,
    /// Messages the agent was to get next.
    pub queue: Vec<String>,
    pub documents: Vec<SavedDocument>,
    pub active_document: usize,
    /// Where its program was kept running.
    pub kept: Option<Place>,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedDocument {
    pub path: String,
    pub is_on_server: bool,
    /// Which server that is. Unknown for files that older versions have saved.
    pub server: Option<String>,
    /// Where the cursor was, counted from 1.
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<Draft>,
}

/// Text in the editor that isn’t in its file yet, which would be lost in a crash or when the Mac restarts.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    pub text: SharedString,
    /// The file that was changed, so that a newer one isn’t replaced without a question.
    pub info: FileInfo,
    pub is_latin1: bool,
    pub has_crlf: bool,
}

impl SavedWindow {
    fn documents(&mut self) -> impl Iterator<Item = &mut SavedDocument> {
        self.terminals.iter_mut().flat_map(|terminal| &mut terminal.documents)
    }
}

/// The windows to open again. None if there are none, or they can't be read.
pub fn load() -> Vec<SavedWindow> {
    app_paths::read_json(&file())
}

/// `number` counts the states of the windows, so that an older one never replaces a newer one, which matters when the app
/// quits. Returns whether this one was written.
pub fn save(windows: &[SavedWindow], number: u64) -> io::Result<bool> {
    static WRITTEN: Mutex<u64> = Mutex::new(0);
    let mut written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
    if number < *written {
        return Ok(false);
    }
    *written = number;
    let mut windows = windows.to_vec();
    for document in windows.iter_mut().flat_map(SavedWindow::documents) {
        document.draft.take_if(|draft| secrets::is_likely_in(&document.path, &draft.text));
    }
    app_paths::replace_file(&file(), &serde_json::to_vec_pretty(&windows)?)?;
    Ok(true)
}

fn file() -> PathBuf {
    app_paths::support().join("windows.json")
}
