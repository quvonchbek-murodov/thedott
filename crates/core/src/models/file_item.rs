use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileItem {
    pub path: String,
    pub size: u64,
    pub is_directory: bool,
    pub is_symlink: bool,
    /// Such as a pipe or a socket, which has no contents to copy.
    pub is_special: bool,
}

impl FileItem {
    pub fn name(&self) -> &str {
        file_name(&self.path)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileInfo {
    pub size: u64,
    /// In seconds.
    pub modified: u32,
    /// The part below a second, which SFTP version 3 doesn’t report.
    pub nanoseconds: u32,
    pub is_directory: bool,
    /// A pipe, a socket or a device, which has no end that reading would come to.
    pub is_special: bool,
}

pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().filter(|name| !name.is_empty()).unwrap_or(path)
}

pub fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(index) => &path[..index],
    }
}

pub fn join(directory: &str, name: &str) -> String {
    format!("{}/{name}", directory.trim_end_matches('/'))
}

/// Folders first, then by name with numbers in order.
pub(crate) fn sort_for_display(items: &mut [FileItem]) {
    items.sort_by(|a, b| match b.is_directory.cmp(&a.is_directory) {
        Ordering::Equal => natord::compare_ignore_case(a.name(), b.name()),
        order => order,
    });
}
