use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread;

use crate::models::file_item::{file_name, join};
use crate::services::{FileService, app_paths};

const LIMIT: usize = 20_000;
/// A server answers one listing at a time slowly, but many at once well.
const WORKERS: usize = 8;
/// Folders full of files that are rarely opened by hand.
const SKIPPED: [&str; 11] =
    [".git", ".hg", ".svn", ".cache", ".npm", ".cargo", ".rustup", ".venv", "__pycache__", "node_modules", "target"];
/// Folders in the home folder that macOS asks the user about when an app looks inside.
const PRIVATE: [&str; 7] = ["Desktop", "Documents", "Downloads", "Library", "Movies", "Music", "Pictures"];

#[derive(Default)]
struct Search {
    folders: VecDeque<String>,
    busy: usize,
    found: usize,
    is_done: bool,
}

/// Finds the files in a folder and the folders inside it, nearest first. Blocks until done.
/// Each batch of paths goes to `found`, which returns whether to go on.
pub fn find_files(files: &dyn FileService, root: String, found: impl Fn(Vec<String>) -> bool + Sync) {
    let left_out = left_out(files.is_local());
    let search = Mutex::new(Search { folders: [root].into(), ..Search::default() });
    let changed = Condvar::new();
    // Every update to the search is complete before it can panic, so a poisoned lock is still usable.
    let lock = || search.lock().unwrap_or_else(PoisonError::into_inner);
    let work = || {
        loop {
            let mut state = lock();
            let folder = loop {
                if state.is_done || (state.folders.is_empty() && state.busy == 0) {
                    return;
                }
                if let Some(folder) = state.folders.pop_front() {
                    state.busy += 1;
                    break folder;
                }
                state = changed.wait(state).unwrap_or_else(PoisonError::into_inner);
            };
            drop(state);

            // A folder that can't be read has nothing to offer.
            let items = files.list(&folder).unwrap_or_default();
            let (folders, items): (Vec<_>, Vec<_>) = items.into_iter().partition(|item| item.is_directory);
            // Links are left out because one may lead back to a folder that contains it.
            let folders = folders
                .into_iter()
                .filter(|item| !item.is_symlink && !SKIPPED.contains(&item.name()) && !left_out.contains(&item.path))
                .filter(|item| files.is_local() || !is_private(&item.path));
            let paths: Vec<String> = items.into_iter().map(|item| item.path).collect();
            let count = paths.len();
            let goes_on = found(paths);

            let mut state = lock();
            state.folders.extend(folders.map(|item| item.path));
            state.busy -= 1;
            state.found += count;
            state.is_done |= !goes_on || state.found >= LIMIT;
            drop(state);
            changed.notify_all();
        }
    };
    thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(work);
        }
    });
}

/// Whether it is such a folder on a Mac that is reached as a server, where the question would appear on its screen.
fn is_private(path: &str) -> bool {
    let mut parts = path.strip_prefix("/Users/").into_iter().flat_map(|path| path.split('/')).skip(1);
    parts.next().is_some_and(|name| PRIVATE.contains(&name)) && parts.next().is_none()
}

/// Folders that are searched only when the search starts inside them.
fn left_out(is_local: bool) -> Vec<String> {
    if !is_local {
        return ["/proc", "/sys", "/dev", "/run"].map(String::from).into();
    }
    let home = app_paths::home().to_string_lossy().into_owned();
    let private = PRIVATE.iter().map(|name| join(&home, name));
    private.chain(["/System", "/Volumes", "/Network", "/dev"].map(String::from)).collect()
}

/// The names of folders to leave out when searching inside files with a tool that only knows names.
pub(crate) fn folders_to_skip(root: &str, is_local: bool) -> Vec<&'static str> {
    let mut names = SKIPPED.to_vec();
    // `grep` would leave out the folder it was asked to search as well.
    names.retain(|name| *name != file_name(root));
    if is_local && app_paths::home().starts_with(root) {
        names.extend(PRIVATE);
    }
    if root == "/" {
        names.extend(["proc", "sys", "dev", "run", "System", "Volumes", "Network"]);
    }
    names
}
