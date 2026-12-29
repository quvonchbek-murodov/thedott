use std::ffi::CString;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::UNIX_EPOCH;

use uuid::Uuid;

use crate::models::file_item::{file_name, join, parent, sort_for_display};
use crate::models::{FileInfo, FileItem};
use crate::services::sftp_client::{Attributes, OpenFlags, SftpClient, status};
use crate::services::ssh_connection::SshConnection;
use crate::services::{app_paths, file_saving};

pub const SIZE_LIMIT: usize = 10 * 1024 * 1024;
/// Leaves out the kind of file, which is kept in the same number.
const PERMISSION_BITS: u32 = 0o7777;
/// Who may do what with a file that only the app needs.
const PRIVATE: u32 = 0o600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileError {
    Message(String),
    /// This Mac refused, because the file belongs to someone else.
    Denied,
    Missing,
    /// A failure the server reported for one request.
    Status {
        code: u32,
        message: String,
    },
    Disconnected,
    Malformed,
    TooLarge,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(message) => f.write_str(message),
            Self::Missing => f.write_str("The file doesn’t exist."),
            Self::Denied => f.write_str("You don’t have permission to do that."),
            Self::Status { code: status::NO_SUCH_FILE, .. } => f.write_str("The file doesn’t exist on the server."),
            Self::Status { code: status::PERMISSION_DENIED, .. } => {
                f.write_str("You don’t have permission to do that on the server.")
            }
            Self::Status { code: 6 | 7, .. } | Self::Disconnected => {
                f.write_str("The connection to the server was lost.")
            }
            Self::Status { code, message } if message.is_empty() => write!(f, "The server reported an error ({code})."),
            Self::Status { message, .. } => write!(f, "The server reported: {message}."),
            Self::Malformed => f.write_str("The server sent a reply that couldn’t be understood."),
            Self::TooLarge => f.write_str(
                "This file is larger than 10 MB, so it can’t be opened in the editor. To read the end of a log, \
                 right-click it and choose “Follow in terminal”.",
            ),
        }
    }
}

impl FileError {
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing | Self::Status { code: status::NO_SUCH_FILE, .. })
    }

    pub fn is_denied(&self) -> bool {
        matches!(self, Self::Denied | Self::Status { code: status::PERMISSION_DENIED, .. })
    }
}

impl std::error::Error for FileError {}

impl From<io::Error> for FileError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::PermissionDenied => return Self::Denied,
            io::ErrorKind::NotFound => return Self::Missing,
            _ => {}
        }
        Self::Message(match error.kind() {
            io::ErrorKind::StorageFull => "The disk is full.".into(),
            _ => error.to_string(),
        })
    }
}

type Result<T> = std::result::Result<T, FileError>;

/// The file operations the browser and editor need, on this Mac or on a server. Every call may block.
pub trait FileService: Send + Sync {
    /// Whether the files are on this Mac, where deleted ones go to the Trash.
    fn is_local(&self) -> bool;
    fn home_directory(&self) -> Result<String>;
    fn list(&self, directory: &str) -> Result<Vec<FileItem>>;
    fn info(&self, path: &str) -> Result<FileInfo>;
    fn read(&self, path: &str) -> Result<Vec<u8>>;
    fn write(&self, path: &str, contents: &[u8]) -> Result<()>;
    /// Copies a file of any size into `output`.
    fn send(&self, path: &str, output: &mut dyn Write) -> Result<()>;
    /// Creates a file of any size, replacing one at `path` once all of it has arrived. That one’s permissions stay, and
    /// so does a link to it.
    fn receive(&self, path: &str, contents: &mut dyn Read, permissions: u32) -> Result<()>;
    /// Fails if something already exists at `path`.
    fn create_file(&self, path: &str) -> Result<()>;
    fn create_directory(&self, path: &str) -> Result<()>;
    /// Creates the folders above `path` that are missing.
    fn create_directories_above(&self, path: &str) -> Result<()> {
        let directory = parent(path);
        match self.info(directory) {
            Err(error) if error.is_missing() && directory != path => {
                self.create_directories_above(directory)?;
                self.create_directory(directory)
            }
            Ok(info) if !info.is_directory => {
                Err(FileError::Message(format!("“{}” is a file, so nothing can be put into it.", file_name(directory))))
            }
            // Whatever else is wrong stops the creation too.
            _ => Ok(()),
        }
    }
    /// Fails if something already exists at `destination`.
    fn rename(&self, path: &str, destination: &str) -> Result<()>;
    /// Who may do what, as `chmod` takes it.
    fn permissions(&self, path: &str) -> Result<u32>;
    fn set_permissions(&self, path: &str, permissions: u32) -> Result<()>;
    /// Folders must be empty unless they go to the Trash.
    fn delete(&self, item: &FileItem) -> Result<()>;
    /// Removes a file that the app itself made, without the Trash.
    fn discard(&self, path: &str) -> Result<()>;
    fn close(&self);
}

pub(crate) fn already_exists(path: &str) -> FileError {
    FileError::Message(format!("“{}” already exists.", file_name(path)))
}

/// Where a file is kept until all of it has arrived. One that a lost connection leaves behind says what made it.
fn unfinished(path: &str) -> String {
    join(parent(path), &format!(".thedott-{}.part", Uuid::new_v4().simple()))
}

/// The old file may be half overwritten, so the new one stays.
fn incomplete(path: &str, temporary: &str, error: &FileError) -> FileError {
    FileError::Message(format!(
        "“{}” may be incomplete now. The new file is beside it as “{}”. {error}",
        file_name(path),
        file_name(temporary)
    ))
}

pub struct LocalFileService;

impl LocalFileService {
    fn explain(error: io::Error, path: &str) -> FileError {
        if error.kind() == io::ErrorKind::AlreadyExists { already_exists(path) } else { error.into() }
    }
}

impl FileService for LocalFileService {
    fn is_local(&self) -> bool {
        true
    }

    fn home_directory(&self) -> Result<String> {
        Ok(app_paths::home().to_string_lossy().into())
    }

    fn list(&self, directory: &str) -> Result<Vec<FileItem>> {
        let mut items = Vec::new();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = join(directory, &entry.file_name().to_string_lossy());
            let is_symlink = entry.file_type().is_ok_and(|kind| kind.is_symlink());
            // Follows links. A broken link shows as a file.
            let info = fs::metadata(&path).ok();
            let is_directory = info.as_ref().is_some_and(|info| info.is_dir());
            let is_special = info.as_ref().is_some_and(|info| !info.is_dir() && !info.is_file());
            let size = info.map_or(0, |info| info.len());
            items.push(FileItem { path, size, is_directory, is_symlink, is_special });
        }
        sort_for_display(&mut items);
        Ok(items)
    }

    fn info(&self, path: &str) -> Result<FileInfo> {
        let info = fs::metadata(path)?;
        let modified = info.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default();
        Ok(FileInfo {
            size: info.len(),
            modified: modified.as_secs().try_into().unwrap_or(u32::MAX),
            nanoseconds: modified.subsec_nanos(),
            is_directory: info.is_dir(),
            is_special: !info.is_dir() && !info.is_file(),
            permissions: info.mode() & PERMISSION_BITS,
        })
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        if self.info(path)?.size > SIZE_LIMIT as u64 {
            return Err(FileError::TooLarge);
        }
        Ok(fs::read(path)?)
    }

    fn write(&self, path: &str, contents: &[u8]) -> Result<()> {
        match file_saving::save(Path::new(path), contents) {
            // It was deleted after it was opened, and what is written here may be all that is left of it.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok(fs::File::create_new(path)?.write_all(contents)?)
            }
            result => Ok(result?),
        }
    }

    fn send(&self, path: &str, output: &mut dyn Write) -> Result<()> {
        io::copy(&mut fs::File::open(path)?, output)?;
        Ok(())
    }

    fn receive(&self, path: &str, contents: &mut dyn Read, permissions: u32) -> Result<()> {
        let existing = fs::metadata(path).ok().filter(fs::Metadata::is_file);
        let target =
            if existing.is_some() { fs::canonicalize(path)?.to_string_lossy().into() } else { path.to_string() };
        let temporary = unfinished(&target);
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(permissions).open(&temporary)?;
        let kept = existing.map_or(Ok(()), |existing| file.set_permissions(existing.permissions()));
        let result = kept.and_then(|()| io::copy(contents, &mut file)).and_then(|_| fs::rename(&temporary, &target));
        if result.is_err() {
            // What went wrong first is the error worth reporting.
            let _ = fs::remove_file(&temporary);
        }
        Ok(result?)
    }

    fn create_file(&self, path: &str) -> Result<()> {
        fs::File::create_new(path).map(drop).map_err(|error| Self::explain(error, path))
    }

    fn create_directory(&self, path: &str) -> Result<()> {
        fs::create_dir(path).map_err(|error| Self::explain(error, path))
    }

    fn rename(&self, path: &str, destination: &str) -> Result<()> {
        // On a disk that ignores case, changing only the case of a name finds the same file at the destination.
        let is_same_file = match (fs::symlink_metadata(path), fs::symlink_metadata(destination)) {
            (Ok(from), Ok(to)) => from.ino() == to.ino() && from.dev() == to.dev(),
            _ => false,
        };
        if is_same_file {
            return Ok(fs::rename(path, destination)?);
        }
        let name = |path: &str| CString::new(path).map_err(|_| FileError::Message("That name can’t be used.".into()));
        let (from, to) = (name(path)?, name(destination)?);
        // SAFETY: both are valid, null-terminated strings that outlive the call.
        if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } != 0 {
            return Err(Self::explain(io::Error::last_os_error(), destination));
        }
        Ok(())
    }

    fn permissions(&self, path: &str) -> Result<u32> {
        Ok(fs::metadata(path)?.mode() & PERMISSION_BITS)
    }

    fn set_permissions(&self, path: &str, permissions: u32) -> Result<()> {
        Ok(fs::set_permissions(path, fs::Permissions::from_mode(permissions))?)
    }

    fn delete(&self, item: &FileItem) -> Result<()> {
        trash::delete(&item.path).map_err(|error| FileError::Message(error.to_string()))
    }

    fn discard(&self, path: &str) -> Result<()> {
        Ok(fs::remove_file(path)?)
    }

    fn close(&self) {}
}

pub struct RemoteFileService {
    client: SftpClient,
}

impl RemoteFileService {
    pub fn connect(connection: &SshConnection) -> Result<Self> {
        Ok(Self { client: SftpClient::start(connection.sftp_command())? })
    }

    /// Sends the contents to a file beside the one at `path` first, so that a lost connection or a full disk
    /// doesn’t leave half of it. `None` if there is nothing to lose, or the file can’t be changed anyway.
    fn write_safely(&self, path: &str, contents: &[u8]) -> Option<Result<()>> {
        let is_file = |file: Attributes| file.is_file() && file.size > 0;
        if contents.is_empty() || !self.client.attributes(path).is_ok_and(is_file) {
            return None;
        }
        if !self.client.can_copy() && !self.client.can_write(path) {
            return None;
        }
        let temporary = unfinished(path);
        let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUSIVE;
        let sent = self.client.write(&temporary, &mut &*contents, flags, Some(PRIVATE));
        let result = match sent {
            Ok(()) => {
                let send_again = || {
                    let flags = OpenFlags::WRITE | OpenFlags::TRUNCATE;
                    self.client.write(path, &mut &*contents, flags, None)
                };
                let written = match self.client.can_copy() {
                    true => match self.client.overwrite(path, &temporary, contents.len() as u64) {
                        Err(error @ FileError::Status { .. }) if !error.is_denied() => send_again(),
                        written => written,
                    },
                    // Older servers can’t copy.
                    false => send_again(),
                };
                match written {
                    // The file beside it may be the only whole one now.
                    Err(error) if !error.is_denied() => return Some(Err(incomplete(path, &temporary, &error))),
                    written => written,
                }
            }
            // A folder that is closed to the user says so, and then the file itself may still be open to them.
            Err(FileError::Status { code: status::FAILURE, .. }) => Err(FileError::Message(
                "The server didn’t take all of the text, so the file is as it was. Its disk may be full.".into(),
            )),
            Err(error) => Err(error),
        };
        // There may be none.
        let _ = self.client.remove_file(&temporary);
        Some(result)
    }

    /// Gives a new file the owner, group and permissions of the one it replaces. If that can’t be done, the old file is
    /// overwritten instead, and what came of it is returned.
    fn take_place(&self, temporary: &str, target: &str, existing: Attributes) -> Result<Option<Result<()>>> {
        let new = self.client.attributes(temporary)?;
        let give = |owner| new.owner == Some(owner) || self.client.set_owner(temporary, owner).is_ok();
        let mut permissions = existing.permissions & PERMISSION_BITS;
        // Only root may give a file to somebody else.
        if !existing.owner.is_none_or(give) {
            if self.client.can_copy() && self.client.can_write(target) {
                return Ok(Some(self.client.overwrite(target, temporary, new.size)));
            }
            // A program must not run with the rights of another user than before.
            permissions &= 0o1777;
            // Others may still give it to a group of theirs.
            let owners = new.owner.zip(existing.owner);
            if !owners.is_some_and(|((user, _), (_, group))| give((user, group))) {
                // It has another group now, and those of the old one count as everybody else.
                permissions = permissions & 0o1700 | permissions >> 3 & permissions & 0o7;
            }
        }
        match self.client.set_permissions(temporary, permissions) {
            // Some servers have no permissions, or don’t let anybody change them.
            Ok(()) | Err(FileError::Status { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// SFTP reports an existing file only as "Failure", so look for one and say so.
    fn explaining_conflict(&self, path: &str, result: Result<()>) -> Result<()> {
        match result {
            Err(FileError::Status { code: status::FAILURE, .. }) if self.client.attributes(path).is_ok() => {
                Err(already_exists(path))
            }
            result => result,
        }
    }
}

impl FileService for RemoteFileService {
    fn is_local(&self) -> bool {
        false
    }

    fn home_directory(&self) -> Result<String> {
        self.client.real_path(".")
    }

    fn list(&self, directory: &str) -> Result<Vec<FileItem>> {
        let entries = self.client.list(directory)?;
        let paths: Vec<String> = entries.iter().map(|entry| join(directory, &entry.name)).collect();
        // The listing describes each link itself. A broken link shows as a file.
        let links: Vec<&str> = entries
            .iter()
            .zip(&paths)
            .filter(|(entry, _)| entry.attributes.is_symlink())
            .map(|(_, path)| &**path)
            .collect();
        let mut targets = self.client.all_attributes(&links)?.into_iter();
        let mut items: Vec<FileItem> = entries
            .iter()
            .zip(&paths)
            .map(|(entry, path)| {
                let is_symlink = entry.attributes.is_symlink();
                let target = if is_symlink { targets.next().flatten() } else { Some(entry.attributes) };
                FileItem {
                    path: path.clone(),
                    size: target.map_or(0, |target| target.size),
                    is_directory: target.is_some_and(|target| target.is_directory()),
                    is_symlink,
                    is_special: target.is_some_and(|target| target.is_special()),
                }
            })
            .collect();
        sort_for_display(&mut items);
        Ok(items)
    }

    fn info(&self, path: &str) -> Result<FileInfo> {
        let attributes = self.client.attributes(path)?;
        Ok(FileInfo {
            size: attributes.size,
            modified: attributes.modified,
            nanoseconds: 0,
            is_directory: attributes.is_directory(),
            is_special: attributes.is_special(),
            permissions: attributes.permissions & PERMISSION_BITS,
        })
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        // The size is checked while reading, because files such as those in /proc report 0.
        self.client.read(path, SIZE_LIMIT)
    }

    fn write(&self, path: &str, contents: &[u8]) -> Result<()> {
        match self.write_safely(path, contents) {
            None | Some(Err(FileError::Status { .. })) => {}
            Some(result) => return result,
        }
        let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE;
        self.client.write(path, &mut &*contents, flags, None)
    }

    fn send(&self, path: &str, output: &mut dyn Write) -> Result<()> {
        self.client.read_chunks(path, |data| Ok(output.write_all(data)?))
    }

    fn receive(&self, path: &str, contents: &mut dyn Read, permissions: u32) -> Result<()> {
        let existing = self.client.attributes(path).ok().filter(Attributes::is_file);
        let target = if existing.is_some() { self.client.real_path(path)? } else { path.into() };
        let temporary = unfinished(&target);
        let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUSIVE;
        // Until it has the owner and the permissions of the file it replaces, its group may be another one.
        let first = existing.map_or(permissions, |existing| existing.permissions & 0o707);
        let sent = self.client.write(&temporary, contents, flags, Some(first));
        let copied = sent.and_then(|()| match existing {
            Some(existing) => self.take_place(&temporary, &target, existing),
            None => Ok(None),
        });
        let result = match copied {
            Ok(None) => self.client.replace(&temporary, &target),
            Ok(Some(Err(error))) => {
                return Err(incomplete(&target, &temporary, &error));
            }
            Ok(Some(Ok(()))) => {
                let _ = self.client.remove_file(&temporary);
                return Ok(());
            }
            Err(error) => Err(error),
        };
        if result.is_err() {
            // What went wrong first is the error worth reporting.
            let _ = self.client.remove_file(&temporary);
        }
        result
    }

    fn create_file(&self, path: &str) -> Result<()> {
        let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUSIVE;
        self.explaining_conflict(path, self.client.write(path, &mut io::empty(), flags, None))
    }

    fn create_directory(&self, path: &str) -> Result<()> {
        self.explaining_conflict(path, self.client.make_directory(path))
    }

    fn rename(&self, path: &str, destination: &str) -> Result<()> {
        self.explaining_conflict(destination, self.client.rename(path, destination))
    }

    fn permissions(&self, path: &str) -> Result<u32> {
        match self.client.attributes(path)?.permissions {
            // The kind of file is part of it, so 0 means that the server left it out.
            0 => Err(FileError::Message("The server doesn’t say who may use this file.".into())),
            permissions => Ok(permissions & PERMISSION_BITS),
        }
    }

    fn set_permissions(&self, path: &str, permissions: u32) -> Result<()> {
        self.client.set_permissions(path, permissions)
    }

    fn delete(&self, item: &FileItem) -> Result<()> {
        if !item.is_directory || item.is_symlink {
            return self.client.remove_file(&item.path);
        }
        if !self.client.list(&item.path)?.is_empty() {
            return Err(FileError::Message(format!(
                "“{}” isn’t empty. Delete its contents first, or use rm -r in the terminal.",
                item.name()
            )));
        }
        self.client.remove_directory(&item.path)
    }

    fn discard(&self, path: &str) -> Result<()> {
        self.client.remove_file(path)
    }

    fn close(&self) {
        self.client.shut_down();
    }
}
