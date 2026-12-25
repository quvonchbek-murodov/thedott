use std::io;
use std::path::PathBuf;

use crate::models::Snippet;
use crate::services::app_paths;

/// Commands and messages the user has kept, in `~/Library/Application Support/thedott.dev/snippets.json`.
pub struct SnippetStore {
    snippets: Vec<Snippet>,
    file: PathBuf,
}

impl Default for SnippetStore {
    fn default() -> Self {
        Self::new(app_paths::support().join("snippets.json"))
    }
}

impl SnippetStore {
    pub fn new(file: PathBuf) -> Self {
        Self { snippets: app_paths::read_json(&file), file }
    }

    /// In the order the user has put them in.
    pub fn snippets(&self) -> &[Snippet] {
        &self.snippets
    }

    /// Puts a snippet in the place of an old one, or adds it.
    pub fn save(&mut self, old: Option<&Snippet>, new: Snippet) -> io::Result<()> {
        let mut updated = self.snippets.clone();
        match updated.iter_mut().find(|saved| Some(&**saved) == old) {
            Some(saved) => *saved = new,
            None => updated.push(new),
        }
        self.replace(updated)
    }

    /// Puts a snippet in the place of another one.
    pub fn place(&mut self, snippet: &Snippet, target: &Snippet) -> io::Result<()> {
        let place = |snippet| self.snippets.iter().position(|saved| saved == snippet);
        let Some((from, to)) = place(snippet).zip(place(target)).filter(|(from, to)| from != to) else {
            return Ok(());
        };
        let mut updated = self.snippets.clone();
        let snippet = updated.remove(from);
        updated.insert(to, snippet);
        self.replace(updated)
    }

    pub fn delete(&mut self, snippet: &Snippet) -> io::Result<()> {
        let mut left = self.snippets.clone();
        // Two can be the same, and then only one of them is meant.
        if let Some(place) = left.iter().position(|saved| saved == snippet) {
            left.remove(place);
        }
        self.replace(left)
    }

    fn replace(&mut self, updated: Vec<Snippet>) -> io::Result<()> {
        app_paths::replace_file(&self.file, &serde_json::to_vec_pretty(&updated)?)?;
        self.snippets = updated;
        Ok(())
    }
}
