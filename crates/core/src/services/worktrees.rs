use std::time::SystemTime;

use crate::services::code_changes::FIND_GIT;
use crate::services::shell_integration::quoted;
use crate::services::{FileError, SshConnection, script, timestamp};

const LIMIT: usize = 1024 * 1024;
const LONGEST_NAME: usize = 40;

/// Of the files that git leaves out, the ones that `.worktreeinclude` names are copied, as Claude Code does it. Without
/// that file these are the ones that hold settings, because hardly a project runs without them.
const ADD: &str = r#"
git check-ref-format --branch "$BRANCH" >/dev/null 2>&1 || { echo "“$BRANCH” can’t be the name of a branch." >&2; exit 1; }
main=$(git worktree list --porcelain | sed -n '1s/^worktree //p')
[ -n "$main" ] || exit 1
path="$main-worktrees/$FOLDER"
[ ! -e "$path" ] || { echo "The folder $path already exists." >&2; exit 1; }
start=$(git rev-parse -q --verify "HEAD^{commit}") || { echo "There is no commit to start from yet." >&2; exit 1; }
! git show-ref -q --verify "refs/heads/$BRANCH" || { echo "The branch $BRANCH already exists. Choose another name." >&2; exit 1; }
# A hook of the repository can fail when the folder is already there.
git worktree add -q -b "$BRANCH" -- "$path" "$start" >&2 || {
  git worktree remove --force -- "$path" 2>/dev/null; git update-ref -d "refs/heads/$BRANCH" "$start" 2>/dev/null; exit 1; }
root=$(git rev-parse --show-toplevel) && cd -- "$root" || exit 1
if [ -f .worktreeinclude ]; then
  git ls-files -z -o -i --exclude-from=.worktreeinclude
else
  git ls-files -z -o -i --exclude-standard --directory | xargs -0 sh -c '
    for f do case "${f##*/}" in .env|.env.*|.envrc|.npmrc) printf "%s\0" "$f" ;; esac; done' sh
fi | xargs -0 sh -c 'path=$1; shift; [ $# -eq 0 ] || tar -cf - -- "$@" | (cd -- "$path" && tar -xkf -)' sh "$path" 2>/dev/null
printf '%s\0%s' "$path" "$start"
"#;

/// Goes to the main folder first, because the one to remove can’t be the current one. The user’s settings may hide new
/// files, and git would then delete them without a word.
const REMOVE: &str = r#"
main=$(git worktree list --porcelain | sed -n '1s/^worktree //p')
[ -n "$main" ] && cd -- "$main" && git -c status.showUntrackedFiles=normal worktree remove"#;

/// Tells about each worktree whether something in it isn’t in the main folder’s branch. A merge is tried out for that,
/// since commits that were squashed have other names. What it makes goes to a place of its own, and git leaves its locks
/// alone, because an agent may be at work.
const LIST: &str = r#"
export GIT_OPTIONAL_LOCKS=0
main=$(git worktree list --porcelain | sed -n '1s/^worktree //p')
[ -n "$main" ] || exit 1
base=$(git -C "$main" rev-parse -q --verify 'HEAD^{commit}')
tree=$(git -C "$main" rev-parse -q --verify 'HEAD^{tree}')
objects=$(cd -- "$(git rev-parse --git-common-dir)/objects" && pwd) || exit 1
# Colons separate several, and older versions of git don’t know quotes.
case $objects in *:*) objects=\"$(printf '%s' "$objects" | sed 's/[\\"]/\\&/g')\" ;; esac
tried=$(mktemp -d "${TMPDIR:-/tmp}/thedott.XXXXXX") || exit 1
trap 'rm -rf -- "$tried"' EXIT
printf '%s\0%s\0%s\0' "$main" "$(git -C "$main" symbolic-ref -q --short HEAD)" \
  "$(git worktree list --porcelain | grep -c '^worktree ')"
git worktree list --porcelain | sed -n '2,$s/^worktree //p' | head -n 100 | while IFS= read -r path; do
  branch= state=missing count= time=
  if [ -e "$path" ]; then
    # A folder without git’s note of it may be in another repository.
    state=broken
    cd -- "$path" 2>/dev/null && [ "$(git rev-parse --show-toplevel 2>/dev/null)" = "$(pwd -P)" ]
  else
    false
  fi && {
    branch=$(git symbolic-ref -q --short HEAD)
    time=$(git log -1 --format=%ct 2>/dev/null)
    if changes=$(git -c status.showUntrackedFiles=normal status --porcelain 2>/dev/null </dev/null); then
      state=${changes:+changed}
      [ -z "$base" ] || count=$(git rev-list --count "$base..HEAD" 2>/dev/null)
      if [ "${count:-0}" != 0 ]; then
        merged=$(GIT_OBJECT_DIRECTORY=$tried GIT_ALTERNATE_OBJECT_DIRECTORIES=$objects \
          git merge-tree --write-tree "$base" HEAD 2>/dev/null | head -n 1)
        [ "$merged" != "$tree" ] || count=merged
      fi
    fi
  }
  printf '%s\0%s\0%s\0%s\0%s\0' "$path" "$branch" "$state" "$count" "$time"
done
"#;

/// Tries out merges with the main folder and between the worktrees whose paths follow, with what isn’t committed yet but
/// without new files. What it makes goes to a place of its own. Git before version 2.38 can’t do that.
const COLLIDE: &str = r#"
export GIT_OPTIONAL_LOCKS=0
base=$(git rev-parse -q --verify 'HEAD^{commit}') || exit 0
objects=$(cd -- "$(git rev-parse --git-common-dir)/objects" && pwd) || exit 1
# Colons separate several, and older versions of git don’t know quotes.
case $objects in *:*) objects=\"$(printf '%s' "$objects" | sed 's/[\\"]/\\&/g')\" ;; esac
tried=$(mktemp -d "${TMPDIR:-/tmp}/thedott.XXXXXX") || exit 1
trap 'rm -rf -- "$tried"' EXIT
# Without this, "no conflicts" could also mean that nothing was compared.
( export GIT_OBJECT_DIRECTORY="$tried" GIT_ALTERNATE_OBJECT_DIRECTORIES="$objects"
  git merge-tree --write-tree "$base" "$base" >/dev/null 2>&1 ) || { echo "Finding conflicts needs git 2.38 or newer." >&2; exit 1; }
# Everything below is only for the programs in these brackets, and settings that would write elsewhere are off. Prints
# the commit, or one with the changes that aren’t committed.
as_it_is() (
  # Conflicts that aren’t solved yet say nothing about later ones.
  [ -z "$(git ls-files -u | head -n 1)" ] || exit 1
  index=$(cd -- "$(git rev-parse --git-dir)" && pwd)/index && cd -- "$(git rev-parse --show-toplevel)" || exit 1
  merged=$(git rev-parse -q --verify MERGE_HEAD)
  # With its age, git knows which files it has to look at again.
  cp -p -- "$index" "$tried/index" || exit 1
  export GIT_INDEX_FILE="$tried/index" GIT_OBJECT_DIRECTORY="$tried" GIT_ALTERNATE_OBJECT_DIRECTORIES="$objects"
  export GIT_AUTHOR_NAME=a GIT_AUTHOR_EMAIL=a GIT_COMMITTER_NAME=a GIT_COMMITTER_EMAIL=a
  own() { git -c core.splitIndex=false -c core.fsmonitor=false -c core.hooksPath=/dev/null -c core.safecrlf=false "$@"; }
  own update-index --no-split-index
  # Filters may keep copies of large files in the repository, as git-lfs does, so these files stay as they were.
  own diff-files --name-only -z | own check-attr -z --stdin filter | tr '\n\0' '\001\n' |
    awk 'NR % 3 == 1 { file = $0 } NR % 3 == 0 && $0 != "unspecified" && $0 != "unset" { print file }' |
    tr '\n\001' '\0\n' | own update-index -z --assume-unchanged --stdin
  # A file that can’t be read stays as it was committed.
  own add -u --ignore-errors
  [ $? -lt 128 ] && all=$(own write-tree) && own commit-tree "$all" -p HEAD ${merged:+-p $merged} -m a
)
collide() {
  files=$(export GIT_OBJECT_DIRECTORY="$tried" GIT_ALTERNATE_OBJECT_DIRECTORIES="$objects"
    git -c core.quotePath=false merge-tree --write-tree --name-only --no-messages "$1" "$2" 2>/dev/null)
  [ $? = 1 ] || return
  files=$(printf '%s\n' "$files" | sed 1d | sort -u)
  printf '%s\0%s\0%s\0%s\0' "$3" "$4" "$(printf '%s\n' "$files" | grep -c .)" "$(printf '%s\n' "$files" | head -n 20)"
}
number=0
for path do
  number=$((number + 1))
  # Without the changes, there is still what was committed.
  commit=$(cd -- "$path" 2>/dev/null && { as_it_is || git rev-parse -q --verify HEAD; }) || continue
  collide "$base" "$commit" $number 0
  while read -r other before; do
    collide "$other" "$commit" $number $before
  done < "$tried/before"
  echo "$commit $number" >> "$tried/before"
done 2>/dev/null
exit 0
"#;
/// Each of them is compared with all others.
pub const MAX_COMPARED: usize = 12;

/// The worktrees of a repository besides its main folder.
#[derive(Clone)]
pub struct Overview {
    pub main: String,
    /// What is checked out in the main folder, if it is a branch.
    pub branch: Option<String>,
    pub worktrees: Vec<KeptWorktree>,
    /// How many there are, if they are too many to look at.
    pub total: Option<usize>,
}

impl Overview {
    /// The worktrees with something that isn’t in the main folder.
    pub fn to_merge(&self) -> impl Iterator<Item = &KeptWorktree> {
        let has_something =
            |worktree: &&KeptWorktree| matches!(worktree.state, WorktreeState::Changed | WorktreeState::Ahead(_));
        self.worktrees.iter().filter(has_something)
    }
}

#[derive(Clone)]
pub struct KeptWorktree {
    pub path: String,
    pub branch: Option<String>,
    /// When something was last committed.
    pub used: Option<SystemTime>,
    pub state: WorktreeState,
}

/// What would be lost, or still has to be merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeState {
    /// The folder is gone, and only git’s note of it is left.
    Missing,
    /// Git can’t read it.
    Unreadable,
    /// There is no commit here or in the main folder to compare with.
    Incomparable,
    /// Not all changes are committed.
    Changed,
    /// So many commits hold something that the branch of the main folder doesn’t have.
    Ahead(usize),
    /// Everything that was committed is in the branch of the main folder, though under other names.
    Merged,
    /// There is no commit that the branch of the main folder doesn’t have.
    NothingNew,
}

/// A new folder with a branch of its own.
#[derive(Clone, Debug)]
pub struct Worktree {
    pub path: String,
    pub branch: String,
    /// The commit it was made from.
    pub start: String,
}

/// Makes a folder with a new branch of the repository around `directory`, beside the repository. Blocks until done, like
/// the other functions here.
fn add(connection: Option<&SshConnection>, directory: &str, branch: &str) -> Result<Worktree, FileError> {
    let folder = branch.replace('/', "-");
    let values = format!("BRANCH={}\nFOLDER={}", quoted(branch), quoted(&folder));
    let output = run(connection, directory, &format!("{values}\n{ADD}"))?;
    let output = String::from_utf8(output).map_err(|_| FileError::Malformed)?;
    let (path, start) =
        output.split_once('\0').filter(|(path, _)| path.starts_with('/')).ok_or(FileError::Malformed)?;
    Ok(Worktree { path: path.into(), branch: branch.into(), start: start.into() })
}

/// What would be lost with a worktree.
pub struct Contents {
    /// Missing if none is checked out.
    pub branch: Option<String>,
    pub has_changes: bool,
    /// Whether submodules have been fetched into it. Git then only deletes it by force.
    pub has_submodules: bool,
    /// Files and folders that git leaves out, or the first of them if there are many.
    pub ignored: Vec<String>,
}

pub fn contents(connection: Option<&SshConnection>, path: &str) -> Result<Contents, FileError> {
    let script = "changes=$(git status --porcelain --untracked-files=normal) || exit 1\n\
         # Git doesn’t tell about changes in files that it was told to overlook.\n\
         [ -n \"$changes\" ] || changes=$(git ls-files -v -z | tr '\\n\\0' '\\001\\n' | LC_ALL=C sed -n 's/^[Sa-z] //p' |\n\
         tr '\\n\\001' '\\0\\n' | xargs -0 sh -c 'for f do \n\
         if [ -L \"$f\" ]; then [ \"$(readlink \"$f\")\" = \"$(git cat-file blob \":$f\")\" ] || echo yes; fi\n\
         [ ! -f \"$f\" ] || [ -L \"$f\" ] ||\n\
         [ \"$(git hash-object -- \"$f\")\" = \"$(git rev-parse \":$f\")\" ] || echo yes; done' sh | head -n 1)\n\
         branch=$(git symbolic-ref -q --short HEAD)\n\
         submodules=; [ ! -d \"$(git rev-parse --git-dir)/modules\" ] || submodules=yes\n\
         printf '%s\\0%s\\0%s\\0' \"$branch\" \"${changes:+yes}\" \"$submodules\"\n\
         git ls-files -z -o -i --exclude-standard --directory | head -c 4000";
    // The last name may be cut in the middle of a letter.
    let output = String::from_utf8_lossy(&run(connection, path, script)?).into_owned();
    let mut parts = output.split_terminator('\0').map(String::from);
    let mut next = || parts.next().unwrap_or_default();
    let (branch, changes, submodules) = (next(), next(), next());
    let branch = Some(branch).filter(|branch| !branch.is_empty());
    let (has_changes, has_submodules) = (!changes.is_empty(), !submodules.is_empty());
    Ok(Contents { branch, has_changes, has_submodules, ignored: parts.collect() })
}

/// The worktrees of the repository around `directory`, the ones with the latest commits first.
pub fn overview(connection: Option<&SshConnection>, directory: &str) -> Result<Overview, FileError> {
    let output = String::from_utf8_lossy(&run(connection, directory, LIST)?).into_owned();
    let mut parts = output.split_terminator('\0').map(String::from);
    let filled = |part: String| Some(part).filter(|part| !part.is_empty());
    let main = parts.next().filter(|main| main.starts_with('/')).ok_or(FileError::Malformed)?;
    let branch = parts.next().and_then(filled);
    // The main folder is among them.
    let total =
        parts.next().and_then(|count| count.parse::<usize>().ok()).ok_or(FileError::Malformed)?.saturating_sub(1);
    let mut worktrees = Vec::new();
    while let (Some(path), Some(branch), Some(state), Some(count), Some(time)) =
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
    {
        let state = match (&*state, &*count) {
            ("missing", _) => WorktreeState::Missing,
            ("changed", _) => WorktreeState::Changed,
            ("", "") => WorktreeState::Incomparable,
            ("", "0") => WorktreeState::NothingNew,
            ("", "merged") => WorktreeState::Merged,
            ("", count) => count.parse().map_or(WorktreeState::Unreadable, WorktreeState::Ahead),
            _ => WorktreeState::Unreadable,
        };
        let used = time.parse().ok().and_then(timestamp::system_time);
        worktrees.push(KeptWorktree { path, branch: filled(branch), used, state });
    }
    worktrees.sort_by_key(|worktree| std::cmp::Reverse(worktree.used));
    let total = Some(total).filter(|total| *total > worktrees.len());
    Ok(Overview { main, branch, worktrees, total })
}

/// A merge that would leave conflicts to solve by hand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Collision {
    /// The path of the worktree.
    pub path: String,
    /// The path of the other one, or `None` for what is committed in the main folder.
    pub with: Option<String>,
    /// The files, or the first of them if there are many.
    pub files: Vec<String>,
    pub count: usize,
}

/// Which worktrees can’t be merged into the main folder without conflicts, or not one after the other. Each pair is
/// there once.
pub fn collisions(connection: Option<&SshConnection>, overview: &Overview) -> Result<Vec<Collision>, FileError> {
    let paths: Vec<_> = overview.to_merge().map(|worktree| &worktree.path).collect();
    let paths = &paths[..paths.len().min(MAX_COMPARED)];
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let values = paths.iter().map(|path| quoted(path)).collect::<Vec<_>>().join(" ");
    let output =
        String::from_utf8_lossy(&run(connection, &overview.main, &format!("set -- {values}\n{COLLIDE}"))?).into_owned();
    let path = |number: &str| Some(paths.get(number.parse::<usize>().ok()?.checked_sub(1)?)?.to_string());
    let parts: Vec<_> = output.split_terminator('\0').collect();
    let collisions = parts.as_chunks::<4>().0.iter().filter_map(|parts| {
        let files: Vec<_> = parts[3].lines().map(String::from).collect();
        let count = parts[2].trim().parse().ok()?;
        Some(Collision { path: path(parts[0])?, with: path(parts[1]), files, count })
    });
    Ok(collisions.collect())
}

/// The same folders without links in their paths, as git names them. One that can’t be read stays as it is.
pub fn resolved(connection: Option<&SshConnection>, paths: &[String]) -> Result<Vec<String>, FileError> {
    let resolve = |path: &String| {
        let path = quoted(path);
        format!("(cd -- {path} 2>/dev/null && pwd -P || printf '%s\\n' {path}) | tr '\\n' '\\0'\n")
    };
    let output = script::run(connection, &paths.iter().map(resolve).collect::<String>(), LIMIT)?;
    let resolved: Vec<_> = String::from_utf8_lossy(&output).split_terminator('\0').map(String::from).collect();
    if resolved.len() == paths.len() { Ok(resolved) } else { Err(FileError::Malformed) }
}

/// Deletes the folder. Its branch stays.
pub fn remove(connection: Option<&SshConnection>, path: &str, by_force: bool) -> Result<(), FileError> {
    let option = if by_force { "--force" } else { "" };
    run(connection, path, &format!("{REMOVE} {option} -- {}", quoted(path))).map(drop)
}

/// Makes one worktree for each branch, or none if one of them can’t be made.
pub fn add_all(
    connection: Option<&SshConnection>,
    directory: &str,
    branches: &[String],
) -> Result<Vec<Worktree>, FileError> {
    let mut made = Vec::new();
    for branch in branches {
        match add(connection, directory, branch) {
            Ok(worktree) => made.push(worktree),
            Err(error) => {
                undo(connection, &made);
                return Err(error);
            }
        }
    }
    Ok(made)
}

/// Takes back what `add_all` has made, except where something has changed. If that fails, there is an unused folder or
/// branch, and nowhere left to say so.
pub fn undo(connection: Option<&SshConnection>, worktrees: &[Worktree]) {
    for Worktree { path, branch, start } in worktrees {
        // Only if nothing was committed on it.
        let reference = quoted(&format!("refs/heads/{branch}"));
        let script = format!("{REMOVE} -- {} && git update-ref -d {reference} {}", quoted(path), quoted(start));
        let _ = run(connection, path, &script);
    }
}

/// A branch name made of the first words of a request.
pub fn branch_name(request: &str) -> String {
    let mut name = String::new();
    let request = request.replace(['\'', '’'], "");
    for word in request.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()) {
        let length = name.chars().count() + word.chars().count();
        if length >= LONGEST_NAME && !name.is_empty() {
            break;
        }
        if !name.is_empty() {
            name.push('-');
        }
        name.extend(word.chars().take(LONGEST_NAME).flat_map(char::to_lowercase));
    }
    name
}

fn run(connection: Option<&SshConnection>, directory: &str, script: &str) -> Result<Vec<u8>, FileError> {
    let find_git = if connection.is_none() { FIND_GIT } else { "" };
    let script = format!("{find_git}cd -- {} || exit 1\n{script}", quoted(directory));
    script::run(connection, &script, LIMIT)
}
