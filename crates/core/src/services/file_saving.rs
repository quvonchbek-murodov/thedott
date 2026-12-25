use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::services::app_paths;

/// Changes the contents of a file on this Mac, so that a full disk or a crash can’t lose both the old and the new ones.
/// It stays the same file, with its owner, permissions, tags and links. A container that was given only this file would
/// not see a new one in its place.
pub(crate) fn save(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    if file.metadata()?.is_file() { overwrite(path, &mut file, contents) } else { file.write_all(contents) }
}

/// Writes over the old contents, of which there is a copy until that is done.
fn overwrite(path: &Path, file: &mut File, contents: &[u8]) -> io::Result<()> {
    let backup = back_up(path, file).map_err(|error| {
        io::Error::other(format!("Nothing was changed, because no copy of the file could be made first: {error}"))
    })?;
    let modified = file.metadata()?.modified()?;
    if let Err(error) = write_over(file, &mut &*contents) {
        if File::open(&backup).and_then(|mut old| write_over(file, &mut old)).is_err() {
            return Err(io::Error::other(format!(
                "Only a part could be written ({error}). The file as it was before is in {}.",
                backup.display()
            )));
        }
        // Otherwise the next try would warn about a newer version. It is only that warning.
        let _ = file.set_modified(modified);
        // It is only a copy now.
        let _ = fs::remove_file(&backup);
        return Err(error);
    }
    // The file is saved, so a copy that stays does no harm.
    let _ = fs::remove_file(&backup);
    Ok(())
}

fn write_over(file: &mut File, contents: &mut dyn Read) -> io::Result<()> {
    file.rewind()?;
    let length = io::copy(contents, file)?;
    file.set_len(length)?;
    // Network drives may not know the thorough way that is used on a Mac, so then the usual one has to do.
    file.sync_all().or_else(|_| {
        // SAFETY: the file is open for as long as it is borrowed.
        if unsafe { libc::fsync(file.as_raw_fd()) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    })
}

/// Copies the file to where the user finds it after a crash.
fn back_up(path: &Path, file: &mut File) -> io::Result<PathBuf> {
    let folder = app_paths::support().join("Backups");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
    let name = path.file_name().unwrap_or(OsStr::new("file")).to_string_lossy();
    // A name may be as long as the disk allows already.
    let name: String = name.chars().take(60).collect();
    let backup = folder.join(format!("{}-{name}", Uuid::new_v4().simple()));
    let mut copy = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&backup)?;
    if let Err(error) = io::copy(file, &mut copy).and_then(|_| copy.sync_all()) {
        // What went wrong first is the error worth reporting.
        let _ = fs::remove_file(&backup);
        return Err(error);
    }
    Ok(backup)
}
