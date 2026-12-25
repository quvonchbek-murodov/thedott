use std::collections::HashMap;

use crate::services::code_changes::{ChangedFile, Contents};

/// The top folder of a repository.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ReadFolder {
    /// `None` for this Mac.
    pub server: Option<String>,
    pub root: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ReadState {
    #[default]
    Unread,
    Read,
    /// It isn’t any more how the user read it, which was with these contents.
    Changed(Contents),
}

/// Which changed files the user has read, and with which contents. Only lasts while the app runs.
#[derive(Default)]
pub struct ReadMarks {
    folders: HashMap<ReadFolder, HashMap<String, Contents>>,
}

impl ReadMarks {
    pub fn mark(&mut self, folder: ReadFolder, file: &ChangedFile) {
        self.folders.entry(folder).or_default().insert(file.path.clone(), file.contents.clone());
    }

    pub fn unmark(&mut self, folder: &ReadFolder, path: &str) {
        if let Some(files) = self.folders.get_mut(folder) {
            files.remove(path);
        }
    }

    /// Tells for each of the files whether it was read.
    pub fn states(&self, folder: &ReadFolder, files: &[ChangedFile]) -> Vec<ReadState> {
        let marks = self.folders.get(folder);
        let state = |file: &ChangedFile| match marks.and_then(|marks| marks.get(&file.path)) {
            None => ReadState::Unread,
            Some(contents) if *contents == file.contents => ReadState::Read,
            Some(contents) => ReadState::Changed(contents.clone()),
        };
        files.iter().map(state).collect()
    }
}
