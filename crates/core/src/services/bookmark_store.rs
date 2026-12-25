use std::io;
use std::path::PathBuf;

use crate::models::{Bookmark, SshHost};
use crate::services::app_paths;

/// Bookmarked folders, kept in `~/Library/Application Support/thedott.dev/bookmarks.json`.
pub struct BookmarkStore {
    bookmarks: Vec<Bookmark>,
    file: PathBuf,
}

impl Default for BookmarkStore {
    fn default() -> Self {
        Self::new(app_paths::support().join("bookmarks.json"))
    }
}

impl BookmarkStore {
    pub fn new(file: PathBuf) -> Self {
        Self { bookmarks: app_paths::read_json(&file), file }
    }

    pub fn bookmarks(&self) -> &[Bookmark] {
        &self.bookmarks
    }

    pub fn contains(&self, bookmark: &Bookmark) -> bool {
        self.bookmarks.iter().any(|saved| saved.is_same_place(bookmark))
    }

    /// The bookmarked folders on this Mac, or on a server.
    pub fn on<'a>(&'a self, host: Option<&'a SshHost>) -> impl Iterator<Item = &'a Bookmark> {
        self.bookmarks.iter().filter(move |bookmark| bookmark.is_on(host))
    }

    /// Adds the bookmark, or removes it if it is there already.
    pub fn toggle(&mut self, bookmark: Bookmark) -> io::Result<()> {
        let mut updated = self.bookmarks.clone();
        updated.retain(|saved| !saved.is_same_place(&bookmark));
        if updated.len() == self.bookmarks.len() {
            updated.push(bookmark);
        }
        app_paths::replace_file(&self.file, &serde_json::to_vec_pretty(&updated)?)?;
        self.bookmarks = updated;
        Ok(())
    }
}
