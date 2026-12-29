use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

const FOLDER: &str = "thedott.dev";

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

pub fn support() -> PathBuf {
    // Lets a development copy keep its own hosts and settings.
    match std::env::var_os("THEDOTT_SUPPORT") {
        Some(folder) => folder.into(),
        None => home().join("Library/Application Support").join(FOLDER),
    }
}

/// Reads what `replace_file` wrote, or starts anew. A file that can't be read or understood is kept beside it, because
/// the next change would replace it.
pub fn read_json<T: DeserializeOwned + Default>(file: &Path) -> T {
    let contents = match fs::read(file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return T::default(),
        contents => contents.unwrap_or_default(),
    };
    if let Ok(content) = serde_json::from_slice(&contents) {
        return content;
    }
    let file = target(file);
    let copy = file.with_extension("json.unreadable");
    // Without this copy, the app still works.
    match serde_json::from_slice(&contents).ok().and_then(readable_part) {
        Some(content) => {
            let _ = fs::copy(&file, copy);
            content
        }
        None => {
            let _ = fs::rename(&file, copy);
            T::default()
        }
    }
}

/// The entries of a list that can be read.
pub fn readable_entries<T: DeserializeOwned>(contents: &[u8]) -> Vec<T> {
    serde_json::from_slice(contents).ok().and_then(readable_part).unwrap_or_default()
}

/// Leaves out single entries that another version of the app wrote, or a mistake by hand, so that not all are lost.
fn readable_part<T: DeserializeOwned>(content: Value) -> Option<T> {
    let is_readable = |part| serde_json::from_value::<T>(part).is_ok();
    let rest = match content {
        Value::Object(entries) => {
            entries.into_iter().filter(|(key, value)| is_readable(json!({ key: value }))).collect()
        }
        Value::Array(items) => items.into_iter().filter(|item| is_readable(json!([item]))).collect(),
        _ => return None,
    };
    serde_json::from_value(rest).ok()
}

/// Writes a file that only the user can read. It is written beside the original and then swapped in,
/// so a crash can't leave half a file.
pub fn replace_file(file: &Path, contents: &[u8]) -> io::Result<()> {
    let file = target(file);
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let temporary = file.with_extension("json.new");
    let mut output = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temporary)?;
    output.write_all(contents)?;
    output.sync_all()?;
    fs::rename(&temporary, file)
}

/// Where a link leads, also if nothing is there yet, because some people keep these files in a folder of their own and
/// link to them. Other files are returned as they are.
fn target(file: &Path) -> PathBuf {
    fs::canonicalize(file).unwrap_or_else(|_| match (fs::read_link(file), file.parent()) {
        (Ok(target), Some(folder)) => folder.join(target),
        _ => file.into(),
    })
}

/// Holds SSH control sockets. The path is short because macOS limits socket paths to 104 bytes.
pub(crate) fn sockets() -> PathBuf {
    home().join("Library/Caches").join(FOLDER)
}

pub(crate) fn create_sockets() -> io::Result<PathBuf> {
    let folder = sockets();
    fs::create_dir_all(&folder)?;
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700))?;
    Ok(folder)
}

/// Replaces a leading `~` with the home folder.
pub fn expand_tilde(path: &str) -> String {
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{}{rest}", home().display()),
        _ => path.into(),
    }
}

/// Replaces the home folder with `~`.
pub fn abbreviate_home(path: &str) -> String {
    match path.strip_prefix(&*home().to_string_lossy()) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
        _ => path.into(),
    }
}
