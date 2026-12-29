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
    /// What git has begun here and waits to go on with.
    pub unfinished: Option<Unfinished>,
}

/// Something that git does in several steps, such as after a conflict. It is easily forgotten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfinished {
    Rebase,
    Patches,
    Merge,
    CherryPick,
    Revert,
    Bisect,
}

impl Unfinished {
    pub fn title(self) -> &'static str {
        match self {
            Self::Rebase => "Rebasing",
            Self::Patches => "Applying patches",
            Self::Merge => "Merging",
            Self::CherryPick => "Cherry-picking",
            Self::Revert => "Reverting",
            Self::Bisect => "Bisecting",
        }
    }

    /// How it can go on or end, with what each is called.
    pub fn commands(self) -> Vec<(&'static str, String)> {
        let action = match self {
            Self::Rebase => "rebase",
            Self::Patches => "am",
            Self::Merge => "merge",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
            Self::Bisect => {
                let steps = [("This commit is good", "good"), ("This commit is bad", "bad"), ("Stop looking", "reset")];
                return steps.map(|(title, step)| (title, format!("git bisect {step}"))).into();
            }
        };
        let mut steps =
            vec![("See what is left", "git status".into()), ("Continue", format!("git {action} --continue"))];
        // A merge is only one step.
        if self != Self::Merge {
            steps.push(("Leave this commit out", format!("git {action} --skip")));
        }
        steps.push(("Go back to before", format!("git {action} --abort")));
        steps
    }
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
            let is_worktree = !info.is_directory && git.rsplit('/').nth(1) == Some("worktrees");
            let (unfinished, begun_on) = unfinished(files, &git).unzip();
            // During a rebase, only this file names the branch.
            let branch = begun_on.flatten().or_else(|| name(&text(files, &join(&git, "HEAD"))?))?;
            let repository = git.split_once("/.git/worktrees/").map_or(folder, |(repository, _)| repository).into();
            return Some(Checkout { branch, root: folder.into(), is_worktree, repository, unfinished });
        }
        if folder == "/" || folder.is_empty() {
            return None;
        }
        folder = parent(folder);
    }
}

/// What git waits to go on with, and the branch that it works on if `HEAD` doesn’t tell.
fn unfinished(files: &dyn FileService, git: &str) -> Option<(Unfinished, Option<String>)> {
    let items = files.list(git).ok()?;
    let has = |name: &str| items.iter().any(|item| item.name() == name);
    let branch = |folder: &str| name(&format!("ref: {}", text(files, &join(&join(git, folder), "head-name"))?));
    // A rebase can stop at a commit that it picks.
    if has("rebase-merge") {
        return Some((Unfinished::Rebase, branch("rebase-merge")));
    }
    if has("rebase-apply") {
        let is_rebase = files.info(&join(&join(git, "rebase-apply"), "applying")).is_err();
        return Some(if is_rebase {
            (Unfinished::Rebase, branch("rebase-apply"))
        } else {
            (Unfinished::Patches, None)
        });
    }
    let others = [
        ("MERGE_HEAD", Unfinished::Merge),
        ("CHERRY_PICK_HEAD", Unfinished::CherryPick),
        ("REVERT_HEAD", Unfinished::Revert),
        ("BISECT_LOG", Unfinished::Bisect),
    ];
    others.into_iter().find(|(name, _)| has(name)).map(|(_, unfinished)| (unfinished, None))
}

/// In a worktree or submodule, `.git` is a file that says where the rest is.
fn linked(files: &dyn FileService, git: &str, folder: &str) -> Option<String> {
    let link = text(files, git)?;
    let target = link.strip_prefix("gitdir:")?.trim();
    if target.starts_with('/') {
        return Some(target.into());
    }
    // The path is compared with others, so it can’t have `..` in it.
    let mut path = folder;
    let mut rest = target;
    while let Some(after) = rest.strip_prefix("../") {
        (path, rest) = (parent(path), after);
    }
    Some(join(path, rest.trim_start_matches("./")))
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
