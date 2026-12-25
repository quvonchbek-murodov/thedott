use std::sync::Arc;

use crate::models::file_item::join;
use crate::models::{Bookmark, SshHost};
use crate::services::{FileError, FileService, unsaved_changes};

/// This Mac or a server, as seen from a terminal there.
#[derive(Clone)]
pub struct Computer {
    /// Where the terminal is.
    pub folder: Bookmark,
    pub files: Arc<dyn FileService>,
}

impl Computer {
    pub fn host(&self) -> Option<&SshHost> {
        self.folder.host.as_ref()
    }

    /// Computers with the same name count as one, since the user couldn’t tell them apart.
    pub fn is_same_computer(&self, other: &Self) -> bool {
        self.folder.is_on(other.host()) || self.name() == other.name()
    }

    pub fn name(&self) -> &str {
        self.host().map_or("this Mac", SshHost::display_name)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, FileError> {
        if self.files.info(path)?.is_directory {
            return Err(FileError::Message("There is a folder at that path.".into()));
        }
        let contents = self.files.read(path)?;
        if contents.contains(&0) {
            return Err(FileError::Message("It isn’t a text file.".into()));
        }
        Ok(contents)
    }

    fn explain(&self, error: FileError) -> String {
        let reason = match error {
            FileError::TooLarge => "It’s larger than 10 MB.".into(),
            error => error.to_string(),
        };
        format!("The file on {} couldn’t be compared. {reason}", self.name())
    }
}

pub struct Comparison {
    /// Where the other file is, if not at the same path.
    pub found_at: Option<String>,
    /// Or why there are none to show.
    pub changes: Result<String, &'static str>,
}

/// Reads both files, so it may block. An error says what to tell the user.
pub fn compare(path: &str, here: &Computer, there: &Computer) -> Result<Comparison, String> {
    let old = here.read(path).map_err(|error| here.explain(error))?;
    let folder = format!("{}/", here.folder.path.trim_end_matches('/'));
    // A project may be kept in another place on each computer.
    let elsewhere = path.strip_prefix(&folder).map(|rest| join(&there.folder.path, rest));
    let elsewhere = elsewhere.filter(|elsewhere| elsewhere != path);
    let (new, found_at) = match (there.read(path), elsewhere) {
        (Err(error), Some(elsewhere)) if error.is_missing() => (there.read(&elsewhere), Some(elsewhere)),
        (new, _) => (new, None),
    };
    let new = new.map_err(|error| match &found_at {
        _ if !error.is_missing() => there.explain(error),
        Some(elsewhere) => format!("There is no file at {path} or {elsewhere} on {}.", there.name()),
        None => format!("There is no file at {path} on {}.", there.name()),
    })?;
    if old == new {
        return Ok(Comparison { found_at, changes: Err("Both files are the same.") });
    }
    let (old, new) = match (String::from_utf8(old), String::from_utf8(new)) {
        (Ok(old), Ok(new)) => (old, new),
        // Latin-1 has a character for every byte, so no difference is hidden.
        (old, new) => {
            let latin1 = |text: Result<String, std::string::FromUtf8Error>| -> String {
                let bytes = text.map_or_else(|error| error.into_bytes(), String::into_bytes);
                bytes.into_iter().map(char::from).collect()
            };
            (latin1(old), latin1(new))
        }
    };
    // The lines would look the same.
    if old.replace("\r\n", "\n") == new.replace("\r\n", "\n") {
        return Ok(Comparison { found_at, changes: Err("Both files have the same text, but different line endings.") });
    }
    Ok(Comparison { found_at, changes: Ok(unsaved_changes::between(&old, &new, here.name(), there.name())) })
}
