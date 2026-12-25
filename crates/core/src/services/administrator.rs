use std::time::{SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use crate::models::file_item::{file_name, join};
use crate::services::shell_integration::quoted;
use crate::services::{FileError, FileService};

const PREFIX: &str = ".thedott-";
/// Added to the name of a staged file once it has been copied.
const SAVED: &str = ".saved";
/// Long enough for the user to have typed a password, in seconds.
const LEFTOVER_AGE: u64 = 24 * 60 * 60;

/// Puts contents that only an administrator may save into a private file in the home folder, and returns its path.
pub fn stage(files: &dyn FileService, mut contents: &[u8]) -> Result<String, FileError> {
    let path = join(&files.home_directory()?, &format!("{PREFIX}{}", Uuid::new_v4().simple()));
    files.receive(&path, &mut contents, 0o600)?;
    Ok(path)
}

/// The command that copies a staged file over another one, which keeps its owner and permissions.
/// It renames the staged file only after that, which shows that it worked.
/// `None` if the path holds characters that can't be typed at a prompt.
pub fn save_command(staged: &str, path: &str) -> Option<String> {
    let is_typeable = |path: &str| !path.contains(char::is_control);
    let (from, to, saved) = (quoted(staged), quoted(path), quoted(&format!("{staged}{SAVED}")));
    // `command` passes over aliases such as `cp -i`.
    (is_typeable(staged) && is_typeable(path))
        .then(|| format!("command sudo cp -- {from} {to} && command mv -f -- {from} {saved}"))
}

/// Whether the command has done its work. Removes the staged file.
pub fn finish(files: &dyn FileService, staged: &str) -> bool {
    let saved = format!("{staged}{SAVED}");
    let is_saved = files.info(&saved).is_ok();
    // `remove_leftovers` gets it later if the connection was lost.
    let _ = files.discard(if is_saved { &saved } else { staged });
    is_saved
}

/// Removes staged files that were left behind when the app quit or the connection was lost.
pub fn remove_leftovers(files: &dyn FileService) -> Result<(), FileError> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
    for item in files.list(&files.home_directory()?)? {
        let name = file_name(&item.path);
        let name = name.strip_suffix(SAVED).unwrap_or(name);
        let is_staged = name.strip_prefix(PREFIX).is_some_and(|id| Uuid::try_parse(id).is_ok());
        if !is_staged || item.is_directory || item.is_symlink {
            continue;
        }
        if u64::from(files.info(&item.path)?.modified) + LEFTOVER_AGE < now {
            files.discard(&item.path)?;
        }
    }
    Ok(())
}
