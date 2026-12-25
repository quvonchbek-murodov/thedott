use std::cmp::Reverse;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::models::file_item::{file_name, join};
use crate::services::code_changes::FIND_GIT;
use crate::services::shell_integration::quoted;
use crate::services::{FileError, SshConnection, app_paths, script};

const LIMIT: usize = 4 * 1024 * 1024;
/// A disk with millions of files takes minutes.
const TIME: Duration = Duration::from_secs(15 * 60);
const SHOWN: usize = 300;
const SEPARATOR: char = '\u{1}';

/// Adds up what is directly in a folder, without leaving its disk. Other programs go first.
const LOOK: &str = r#"
gently="nice -n 19"; ! command -v ionice >/dev/null 2>&1 || gently="$gently ionice -c 3"
exec 3>&1
denied=$($gently du -xk -d 1 "$@" . 2>&1 >&3 3>&- | grep -c .)
printf '\001'
find . -maxdepth 1 ! -type d -exec du -k {} + 2>/dev/null
printf '\001%s\n' "$denied"
"#;

/// The system would ask the user whether this app may see the data of others.
const SKIP_OTHER_APPS: &str = "set -- -I Containers -I 'Group Containers' -I '*.photoslibrary'\n";

/// Finds folders that a tool makes again when it is used next. That is only sure if git leaves the folder out but not the
/// file beside it that the tool reads. Extensions of editors, for example, have such folders too, but need them, also if
/// the home folder is a repository that ignores all it isn’t told about. A repository in such a folder is the user’s own.
const FIND_REBUILDABLE: &str = r#"
gently="nice -n 19"; ! command -v ionice >/dev/null 2>&1 || gently="$gently ionice -c 3"
is_ignored() { git -c core.fsmonitor=false -C "$parent" check-ignore -q -- "$1" 2>/dev/null </dev/null; }
has_repository() {
  # Swift itself keeps the packages it has loaded as repositories.
  [ "${path##*/}" != .build ] && find "$path" -xdev -maxdepth 3 -name .git 2>/dev/null </dev/null | grep -q .
}
$gently find . -xdev -maxdepth 7 \( -path "$library" -o -name .git -o -name .Trash \) -prune -o -type d \( \
  -name node_modules -o -name .next -o -name .nuxt -o -name .svelte-kit -o -name .angular -o -name .turbo -o \
  -name .parcel-cache -o -name target -o -name .venv -o -name venv -o -name .gradle -o -name build -o -name .build \
  \) -prune -print 2>/dev/null | head -n 1000 | while IFS= read -r path; do
  parent=${path%/*}
  case ${path##*/} in
    target) set -- Cargo.toml pom.xml ;;
    .venv | venv) set -- pyproject.toml requirements.txt Pipfile setup.py ;;
    .gradle | build) set -- build.gradle build.gradle.kts settings.gradle settings.gradle.kts ;;
    .build) set -- Package.swift ;;
    node_modules | .next | .nuxt | .svelte-kit | .angular | .turbo | .parcel-cache) set -- package.json ;;
    # Part of a name with a line break.
    *) continue ;;
  esac
  for file; do
    [ -f "$parent/$file" ] || continue
    is_ignored "${path##*/}" && ! is_ignored "$file" && ! has_repository &&
      $gently du -xsk "$path" 2>/dev/null </dev/null
    break
  done
done
"#;

/// Something on a disk with the room it takes up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsedSpace {
    pub path: String,
    /// In bytes.
    pub size: u64,
    pub is_folder: bool,
}

/// What is in a folder, the largest first.
#[derive(Clone, Debug)]
pub struct FolderSpace {
    pub items: Vec<UsedSpace>,
    /// In bytes, with what isn’t listed.
    pub total: u64,
    /// Some of it couldn’t be read, so there may be more.
    pub is_incomplete: bool,
}

/// Blocks until all of it is added up.
pub fn look(
    connection: Option<&SshConnection>,
    folder: &str,
    is_cancelled: &AtomicBool,
) -> Result<FolderSpace, FileError> {
    let home = app_paths::home();
    let has_other_apps = connection.is_none() && (home.starts_with(folder) || home.join("Library") == *folder);
    let start = if has_other_apps { SKIP_OTHER_APPS } else { "set --\n" };
    let answer = run(connection, folder, &format!("{start}{LOOK}"), is_cancelled)?;
    let mut parts = answer.split(SEPARATOR);
    let (folders, files) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    let denied = parts.next().ok_or(FileError::Malformed)?;
    // What is said about the folder itself is everything in it.
    let total = folders.lines().filter_map(|line| line.split_once('\t')).find(|(_, path)| *path == ".");
    let total = total.and_then(|(size, _)| Some(size.trim().parse::<u64>().ok()?.saturating_mul(1024)));
    let total = total.ok_or_else(|| {
        FileError::Message("The sizes couldn’t be added up. The du command here may be too old for that.".into())
    })?;
    let mut items = items(folders, folder, true);
    items.extend(self::items(files, folder, false));
    Ok(FolderSpace { items: largest(items), total, is_incomplete: has_other_apps || denied.trim() != "0" })
}

/// Folders below this one with results that are made again when they are needed, the largest first. Blocks until done.
pub fn rebuildable(
    connection: Option<&SshConnection>,
    folder: &str,
    is_cancelled: &AtomicBool,
) -> Result<Vec<UsedSpace>, FileError> {
    let find_git = if connection.is_none() { FIND_GIT } else { "" };
    // The data of other apps is in there.
    let library = app_paths::home().join("Library");
    let library = library.strip_prefix(folder).ok().filter(|_| connection.is_none());
    let library = library.map(|path| match path.as_os_str().is_empty() {
        true => ".".into(),
        false => format!("./{}", path.to_string_lossy()),
    });
    let script = format!("{find_git}library={}\n{FIND_REBUILDABLE}", quoted(&library.unwrap_or_default()));
    let answer = run(connection, folder, &script, is_cancelled)?;
    Ok(largest(items(&answer, folder, true)))
}

/// The command that deletes something for good, for the user to check and run.
pub fn delete_command(path: &str) -> String {
    format!("rm -rf {}", quoted(path))
}

fn run(
    connection: Option<&SshConnection>,
    folder: &str,
    script: &str,
    is_cancelled: &AtomicBool,
) -> Result<String, FileError> {
    let script = format!(
        "cd -- {} 2>/dev/null || {{ echo 'This folder can’t be opened.' >&2; exit 1; }}\n{script}",
        quoted(folder)
    );
    let answer = script::run_within(connection, &script, LIMIT, TIME, is_cancelled)?;
    let answer = answer.ok_or_else(|| FileError::Message("It took too long, so it was stopped.".into()))?;
    Ok(String::from_utf8_lossy(&answer).into_owned())
}

/// Reads what `du` prints: a size in kilobytes and a path. The folder itself is left out.
fn items(answer: &str, folder: &str, is_folder: bool) -> Vec<UsedSpace> {
    let items = answer.lines().filter_map(|line| {
        let (size, path) = line.split_once('\t')?;
        let path = path.strip_prefix("./").filter(|path| !file_name(path).is_empty())?;
        let size = size.trim().parse::<u64>().ok()?.saturating_mul(1024);
        // A name that isn’t valid text would lead to another file.
        let is_sure = !path.contains(char::REPLACEMENT_CHARACTER) && !path.contains(char::is_control);
        (size > 0 && is_sure).then(|| UsedSpace { path: join(folder, path), size, is_folder })
    });
    items.collect()
}

fn largest(mut items: Vec<UsedSpace>) -> Vec<UsedSpace> {
    items.sort_by_key(|item| Reverse(item.size));
    items.truncate(SHOWN);
    items
}
