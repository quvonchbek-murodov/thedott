use crate::models::file_item::{join, parent};
use crate::services::FileService;

const LONGEST_NAME: usize = 200;

/// What is checked out around a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkout {
    /// The branch, or the start of the commit's name if there is no branch.
    pub branch: String,
    /// The top folder.
    pub root: String,
    /// Whether this is an additional worktree of a repository.
    pub is_worktree: bool,
    /// The top folder of the repository itself, which is another one for a worktree.
    pub repository: String,
}

/// Looks for the repository around a folder. Reads files only, so nothing in the repository is run.
pub fn checkout(files: &dyn FileService, directory: &str) -> Option<Checkout> {
    let mut folder = directory;
    loop {
        // One question per folder, because a server may be far away.
        let git = join(folder, ".git");
        if let Ok(info) = files.info(&git) {
            let git = if info.is_directory { git } else { linked(files, &git, folder)? };
            // A submodule is linked as well, but from another place.
            let is_worktree = git.contains("/worktrees/");
            let branch = name(&text(files, &join(&git, "HEAD"))?)?;
            let repository = git.split_once("/.git/worktrees/").map_or(folder, |(repository, _)| repository).into();
            return Some(Checkout { branch, root: folder.into(), is_worktree, repository });
        }
        if folder == "/" || folder.is_empty() {
            return None;
        }
        folder = parent(folder);
    }
}

/// In a worktree or submodule, `.git` is a file that says where the rest is.
fn linked(files: &dyn FileService, git: &str, folder: &str) -> Option<String> {
    let link = text(files, git)?;
    let target = link.strip_prefix("gitdir:")?.trim();
    Some(if target.starts_with('/') { target.into() } else { join(folder, target) })
}

fn text(files: &dyn FileService, path: &str) -> Option<String> {
    String::from_utf8(files.read(path).ok()?).ok()
}

fn name(head: &str) -> Option<String> {
    let head = head.lines().next()?.trim();
    let name: String = match head.strip_prefix("ref:") {
        Some(reference) => {
            let reference = reference.trim();
            reference.strip_prefix("refs/heads/").unwrap_or(reference).chars().take(LONGEST_NAME).collect()
        }
        None if head.len() >= 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit()) => head[..7].into(),
        None => return None,
    };
    Some(name).filter(|name| !name.is_empty() && !name.contains(char::is_control))
}
