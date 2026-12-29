use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use uuid::Uuid;

use crate::models::FileItem;
use crate::models::file_item::{file_name, join, parent};
use crate::services::file_service::{FileError, FileService, LocalFileService, already_exists};
use crate::services::{SshConnection, script};

type Result<T> = std::result::Result<T, FileError>;

/// How far a copy has come, shared between the thread doing it and the window showing it.
#[derive(Default)]
pub struct TransferProgress {
    total: AtomicU64,
    done: AtomicU64,
    is_cancelled: AtomicBool,
}

impl TransferProgress {
    /// From 0 to 1.
    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 { 0.0 } else { (self.done.load(Ordering::Relaxed) as f32 / total as f32).min(1.0) }
    }

    /// Makes the copy fail at its next step.
    pub fn cancel(&self) {
        self.is_cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.is_cancelled.load(Ordering::Relaxed)
    }

    fn check(&self) -> io::Result<()> {
        if self.is_cancelled() { Err(io::Error::other("Cancelled.")) } else { Ok(()) }
    }
}

/// Counts what passes through a file.
struct Counted<'a> {
    file: fs::File,
    progress: &'a TransferProgress,
}

impl Counted<'_> {
    fn count(&self, bytes: usize) -> usize {
        self.progress.done.fetch_add(bytes as u64, Ordering::Relaxed);
        bytes
    }
}

impl Read for Counted<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.progress.check()?;
        self.file.read(buffer).map(|bytes| self.count(bytes))
    }
}

impl Write for Counted<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.progress.check()?;
        self.file.write(buffer).map(|bytes| self.count(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Files and folders on this Mac, to be copied into a folder on a server or on this Mac.
pub struct Upload {
    files: Arc<dyn FileService>,
    items: Vec<FileItem>,
    directory: String,
    conflicts: Vec<String>,
}

impl Upload {
    pub fn new(files: Arc<dyn FileService>, sources: &[PathBuf], directory: String) -> Result<Self> {
        let mut items = Vec::new();
        for source in sources {
            let path = source.to_string_lossy().into_owned();
            let info = LocalFileService.info(&path).map_err(|error| naming(&path, error))?;
            if files.is_local() {
                let (from, to) = (fs::canonicalize(source)?, fs::canonicalize(&directory)?);
                if info.is_directory && to.starts_with(&from) {
                    let message = format!("“{}” can’t be copied into itself.", file_name(&path));
                    return Err(FileError::Message(message));
                }
                // It is already there.
                if from.parent() == Some(&to) {
                    continue;
                }
            }
            items.push(FileItem {
                path,
                size: info.size,
                is_directory: info.is_directory,
                is_symlink: false,
                is_special: false,
            });
        }
        // A link that leads nowhere would be replaced too. Not every folder may be listed.
        let there = files.list(&directory).unwrap_or_default();
        let is_link = |name: &str| there.iter().any(|item| item.is_symlink && item.name() == name);
        // Most disks of a Mac ignore case.
        let is_same =
            |one: &str, other: &str| one == other || files.is_local() && one.to_lowercase() == other.to_lowercase();
        let mut conflicts = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let name = item.name();
            if items[..index].iter().any(|other| is_same(other.name(), name)) {
                let message =
                    format!("Several of these are named “{name}”, and only one of them can be in the folder.");
                return Err(FileError::Message(message));
            }
            match files.info(&join(&directory, name)) {
                Ok(_) => conflicts.push(name.to_string()),
                Err(error) if error.is_missing() => conflicts.extend(is_link(name).then(|| name.to_string())),
                // Something may be there that would be replaced.
                Err(error) => return Err(naming(name, error)),
            }
        }
        Ok(Self { files, items, directory, conflicts })
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// What is already in the folder and would be replaced.
    pub fn conflicts(&self) -> &[String] {
        &self.conflicts
    }

    /// Returns how many links and special files were left out.
    pub fn run(&self, progress: &TransferProgress) -> Result<usize> {
        let mut plan = Plan::default();
        for item in &self.items {
            plan.add(&LocalFileService, item, join(&self.directory, item.name()), progress)?;
        }
        for Step { item, destination } in &plan.steps {
            progress.check()?;
            let result = if item.is_directory {
                self.files.create_directory(destination)
            } else {
                let info = fs::metadata(&item.path);
                // Opening a pipe would wait for something to write to it.
                if info.as_ref().is_ok_and(|info| !info.is_file()) || (info.is_err() && item.is_symlink) {
                    plan.skipped += 1;
                    continue;
                }
                fs::File::open(&item.path).map_err(FileError::from).and_then(|file| {
                    let permissions = file.metadata()?.permissions().mode() & 0o777;
                    self.files.receive(destination, &mut Counted { file, progress }, permissions)
                })
            };
            if let Err(error) = result {
                let is_folder = self.files.info(destination).is_ok_and(|info| info.is_directory);
                match (item.is_directory, is_folder) {
                    // The folder was there before, so the files are added to it.
                    (true, true) => {}
                    (false, true) => return Err(already_exists(destination)),
                    _ => return Err(naming(&item.path, error)),
                }
            }
        }
        Ok(plan.skipped)
    }
}

/// How much of a name is kept while a file is on its way. No disk of a Mac takes more than 255 bytes, and one character
/// can be four.
const LONGEST_START: usize = 60;

/// What a finished download left on this Mac.
pub struct Downloaded {
    pub path: PathBuf,
    /// How many links and special files were left out.
    pub skipped: usize,
}

/// Copies a file or folder into a folder on this Mac, under a new name if its own is taken.
/// Leaves nothing behind if it fails, and if the app ends before it is done, the name says so.
pub fn download(
    files: &dyn FileService,
    item: &FileItem,
    directory: &Path,
    progress: &TransferProgress,
) -> Result<Downloaded> {
    // There has to be room for the ending.
    let start: String = item.name().chars().take(LONGEST_START).collect();
    let unfinished = available_path(directory, &format!("{start}.part"));
    let mut plan = Plan::default();
    plan.add(files, item, unfinished.to_string_lossy().into(), progress)?;
    let mut has_started = false;
    let result: Result<PathBuf> = (|| {
        for Step { item, destination } in &plan.steps {
            progress.check()?;
            if item.is_directory {
                fs::create_dir(destination)?;
                has_started = true;
                continue;
            }
            let is_broken = item.is_symlink && files.info(&item.path).is_err();
            if is_broken {
                // With the connection lost, every link seems to lead nowhere.
                files.info(parent(&item.path))?;
            }
            if item.is_special || is_broken {
                plan.skipped += 1;
                continue;
            }
            let file = fs::File::create_new(destination).map_err(|error| naming(&item.path, error.into()))?;
            has_started = true;
            files.send(&item.path, &mut Counted { file, progress }).map_err(|error| naming(&item.path, error))?;
        }
        let path = available_path(directory, item.name());
        if has_started {
            fs::rename(&unfinished, &path)?;
        }
        Ok(path)
    })();
    if result.is_err() && has_started {
        // The path was free when this began, so everything in it came from this download.
        let _ = if item.is_directory { fs::remove_dir_all(&unfinished) } else { fs::remove_file(&unfinished) };
    }
    Ok(Downloaded { path: result?, skipped: plan.skipped })
}

struct Step {
    item: FileItem,
    destination: String,
}

/// Everything to copy, with each folder before what is in it.
#[derive(Default)]
struct Plan {
    steps: Vec<Step>,
    skipped: usize,
}

impl Plan {
    fn add(
        &mut self,
        files: &dyn FileService,
        item: &FileItem,
        destination: String,
        progress: &TransferProgress,
    ) -> Result<()> {
        let mut waiting = vec![Step { item: item.clone(), destination }];
        while let Some(step) = waiting.pop() {
            progress.check()?;
            if step.item.is_directory {
                let children = files.list(&step.item.path).map_err(|error| naming(&step.item.path, error))?;
                for child in children {
                    // A link to a folder may lead back to one that contains it.
                    if child.is_directory && child.is_symlink {
                        self.skipped += 1;
                        continue;
                    }
                    let destination = join(&step.destination, child.name());
                    waiting.push(Step { item: child, destination });
                }
            } else {
                progress.total.fetch_add(step.item.size, Ordering::Relaxed);
            }
            self.steps.push(step);
        }
        Ok(())
    }
}

/// `name`, or `name 2` and so on if that is taken.
fn available_path(directory: &Path, name: &str) -> PathBuf {
    let (stem, extension) = match name.rfind('.') {
        Some(index) if index > 0 => name.split_at(index),
        _ => (name, ""),
    };
    let names = std::iter::once(name.to_string()).chain((2..).map(|number| format!("{stem} {number}{extension}")));
    let mut paths = names.map(|name| directory.join(name));
    paths.find(|path| fs::symlink_metadata(path).is_err()).unwrap_or_else(|| directory.join(name))
}

fn naming(path: &str, error: FileError) -> FileError {
    FileError::Message(format!("“{}”: {error}", file_name(path)))
}

/// Puts a copy that only the user can read into the folder for temporary files, and returns its path. The path needs no
/// quotes, so that every program can read it.
pub fn temporary_copy(files: &dyn FileService, name: &str, contents: &mut dyn Read) -> Result<String> {
    let folder = if files.is_local() { std::env::temp_dir().to_string_lossy().into_owned() } else { "/tmp".into() };
    let name: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).collect();
    let path = format!("{}/thedott-{}-{name}", folder.trim_end_matches('/'), Uuid::new_v4().simple());
    files.receive(&path, contents, 0o600)?;
    Ok(path)
}

/// Removes temporary copies on a server that are some days old, because nothing there may do it. The Mac does. Blocks
/// until done.
pub fn remove_old_copies(connection: &SshConnection) -> Result<()> {
    const SCRIPT: &str = "find \"${TMPDIR:-/tmp}/\" /tmp/ -maxdepth 1 -user \"$(id -u)\" -mtime +2 \\( \
         -type f -name 'thedott-????????????????????????????????-*' -o -type d -name 'thedott.??????' \\) \
         -exec rm -rf -- {} + 2>/dev/null || true";
    script::run(Some(connection), SCRIPT, 4096).map(drop)
}
