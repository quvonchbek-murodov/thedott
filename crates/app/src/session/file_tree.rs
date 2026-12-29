use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::Context;
use thedott_core::models::FileItem;
use thedott_core::models::file_item::parent;
use thedott_core::services::FileService;

/// How often a server is asked at least.
const LONGEST_REST: Duration = Duration::from_secs(15);

/// The folder shown in the file panel and the folders opened inside it.
#[derive(Default)]
pub struct FileTree {
    root: Option<String>,
    children: HashMap<String, Vec<FileItem>>,
    errors: HashMap<String, String>,
    expanded: HashSet<String>,
    files: Option<Arc<dyn FileService>>,
    /// How many folders are being read.
    loading: usize,
    looked_at: Option<Instant>,
    /// When something was different from before, or likely to be.
    changed_at: Option<Instant>,
}

/// A line in the file panel.
#[derive(Clone)]
pub enum Row {
    Item { item: FileItem, depth: usize, is_expanded: bool },
    Error { text: String, depth: usize },
}

impl FileTree {
    pub fn root(&self) -> Option<&str> {
        self.root.as_deref()
    }

    pub fn show(&mut self, directory: String, files: Option<Arc<dyn FileService>>, cx: &mut Context<Self>) {
        let is_same = match (&self.files, &files) {
            (Some(one), Some(other)) => Arc::ptr_eq(one, other),
            (one, other) => one.is_none() && other.is_none(),
        };
        // A path can be there on both servers, and what is deleted would be another file.
        if !is_same {
            self.children.clear();
            self.errors.clear();
        }
        self.files = files;
        self.root = Some(directory);
        self.refresh(cx);
        cx.notify();
    }

    pub fn toggle(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(path) {
            self.expanded.insert(path.into());
            self.load(path.into(), cx);
        }
        cx.notify();
    }

    /// Opens the folders above a path that is about to be shown.
    pub fn open_above(&mut self, path: &str) {
        let Some(root) = self.root.clone() else { return };
        let mut directory = parent(path);
        while directory.len() > root.len() && directory.starts_with(&root) {
            self.expanded.insert(directory.into());
            directory = parent(directory);
        }
    }

    /// Looks from time to time. A server where nothing changes is asked less often, because each folder on screen is sent
    /// again.
    pub fn look_in_turn(&mut self, cx: &mut Context<Self>) {
        let is_local = self.files.as_ref().is_none_or(|files| files.is_local());
        let quiet = self.changed_at.map_or(Duration::ZERO, |time| time.elapsed());
        let is_due = is_local || self.looked_at.is_none_or(|time| time.elapsed() >= LONGEST_REST.min(quiet / 4));
        if self.loading == 0 && is_due {
            self.refresh(cx);
        }
    }

    /// Shows what other programs have changed. A slow server isn’t asked again before it has answered.
    pub fn look_again(&mut self, cx: &mut Context<Self>) {
        self.changed_at = Some(Instant::now());
        if self.loading == 0 {
            self.refresh(cx);
        }
    }

    /// Reloads the folders on screen.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        self.looked_at = Some(Instant::now());
        let open: Vec<String> = self.expanded.iter().filter(|path| self.is_shown(path, &root)).cloned().collect();
        self.load(root, cx);
        for directory in open {
            self.load(directory, cx);
        }
    }

    /// Whether every folder between this one and the root is open.
    fn is_shown(&self, path: &str, root: &str) -> bool {
        let above = parent(path);
        above == root || above != path && self.expanded.contains(above) && self.is_shown(above, root)
    }

    pub fn rows(&self, shows_hidden: bool) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(root) = &self.root {
            self.add_rows(root, 0, shows_hidden, &mut rows);
        }
        rows
    }

    fn add_rows(&self, directory: &str, depth: usize, shows_hidden: bool, rows: &mut Vec<Row>) {
        if let Some(text) = self.errors.get(directory) {
            rows.push(Row::Error { text: text.clone(), depth });
        }
        let items = self.children.get(directory).into_iter().flatten();
        for item in items.filter(|item| shows_hidden || !item.name().starts_with('.')) {
            let is_expanded = item.is_directory && self.expanded.contains(&item.path);
            rows.push(Row::Item { item: item.clone(), depth, is_expanded });
            if is_expanded {
                self.add_rows(&item.path, depth + 1, shows_hidden, rows);
            }
        }
    }

    fn load(&mut self, directory: String, cx: &mut Context<Self>) {
        let Some(files) = self.files.clone() else { return };
        self.loading += 1;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let (files, directory) = (files.clone(), directory.clone());
                    async move { files.list(&directory) }
                })
                .await;
            // Fails only if the tab has been closed.
            let _ = this.update(cx, |this, cx| {
                this.loading -= 1;
                // The panel may have moved between this Mac and a server in the meantime.
                if !this.files.as_ref().is_some_and(|current| Arc::ptr_eq(current, &files)) {
                    return;
                }
                match result {
                    Ok(items) => {
                        let had_error = this.errors.remove(&directory).is_some();
                        if !had_error && this.children.get(&directory) == Some(&items) {
                            return;
                        }
                        this.children.insert(directory, items);
                    }
                    Err(error) => {
                        if error.is_missing() && this.root.as_ref() != Some(&directory) {
                            this.expanded.remove(&directory);
                        }
                        let had_items = this.children.remove(&directory).is_some();
                        let text = error.to_string();
                        if this.errors.insert(directory, text.clone()) == Some(text) && !had_items {
                            return;
                        }
                    }
                }
                this.changed_at = Some(Instant::now());
                cx.notify();
            });
        })
        .detach();
    }
}
