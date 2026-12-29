use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::models::file_item::{join, parent};
use crate::services::code_changes::{ChangeKind, FIND_GIT};
use crate::services::shell_integration::quoted;
use crate::services::{FileError, SshConnection, app_paths, script};

const LIMIT: usize = 1024 * 1024;
/// A project that takes longer than this has to do without.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// Nobody has asked for this, so programs that the settings of a repository name aren’t run, also not to fetch what is
/// missing, because it may be from anywhere. Git leaves its locks alone, because an agent may be at work.
const LIST: &str = r#"
export GIT_OPTIONAL_LOCKS=0 GIT_NO_LAZY_FETCH=1 GIT_ALLOW_PROTOCOL=
set -f --
for filter in $(git config -z --get-regexp '^filter\.' | LC_ALL=C tr '\n\0 \t' '\001\n\002\002' |
  LC_ALL=C awk -F '\001' '{ sub(/\.[^.]*$/, "", $1); print $1 }' | sort -u); do
  case $filter in *[!A-Za-z0-9._-]*) exit 0 ;; esac
  set -- "$@" -c "$filter.clean=" -c "$filter.process=" -c "$filter.required=false"
done
git -c core.fsmonitor=false -c status.renames=false "$@" \
  status --porcelain -z --untracked-files=normal --ignore-submodules=all
"#;

/// What is different in a project than in its last commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangedFiles {
    /// By path. A new folder is only there itself.
    kinds: HashMap<String, ChangeKind>,
    /// The folders above them.
    folders: HashSet<String>,
}

impl ChangedFiles {
    pub fn kind(&self, path: &str) -> Option<ChangeKind> {
        if self.kinds.is_empty() {
            return None;
        }
        if let Some(kind) = self.kinds.get(path) {
            return Some(*kind);
        }
        let above = std::iter::successors(Some(parent(path)), |path| Some(parent(path)).filter(|above| above != path));
        above.take_while(|path| *path != "/").find_map(|path| self.kinds.get(path)).copied()
    }

    /// Whether something in a folder has changed.
    pub fn is_inside(&self, folder: &str) -> bool {
        self.folders.contains(folder)
    }
}

/// Asks git about the project in a folder, unless that takes too long. Blocks until done.
pub fn list(connection: Option<&SshConnection>, root: &str) -> Result<ChangedFiles, FileError> {
    // Looking for new files in the whole home folder would take long, and macOS would ask the user about some folders.
    if connection.is_none() && app_paths::home().starts_with(root) {
        return Ok(ChangedFiles::default());
    }
    let find_git = if connection.is_none() { FIND_GIT } else { "" };
    let list = format!("{find_git}cd -- {} || exit 1\n{LIST}", quoted(root));
    let list = script::run_within(connection, &list, LIMIT, PATIENCE, &AtomicBool::new(false))?;
    Ok(parse(&String::from_utf8_lossy(&list.unwrap_or_default()), root))
}

fn parse(list: &str, root: &str) -> ChangedFiles {
    let mut changed = ChangedFiles::default();
    let mut entries = list.split('\0');
    while let Some(entry) = entries.next() {
        let Some((state, path)) = entry.split_at_checked(3) else { continue };
        let Some(state) = state.get(..2) else { continue };
        let kind = match state {
            "??" => ChangeKind::Added,
            state if state.contains(['R', 'C']) => {
                // Its old name follows.
                entries.next();
                ChangeKind::Added
            }
            state if state.contains('D') => ChangeKind::Deleted,
            state if state.starts_with('A') => ChangeKind::Added,
            _ => ChangeKind::Modified,
        };
        let path = join(root, path.trim_end_matches('/'));
        let mut folder = parent(&path);
        while folder.len() > root.len() && changed.folders.insert(folder.into()) {
            folder = parent(folder);
        }
        changed.kinds.insert(path, kind);
    }
    changed
}
