use serde::{Deserialize, Serialize};

use crate::models::SshHost;

/// A folder the user returns to, on this Mac or a server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    /// The server the folder is on, or `None` for this Mac.
    pub host: Option<SshHost>,
    pub path: String,
}

impl Bookmark {
    pub fn is_same_place(&self, other: &Self) -> bool {
        self.path == other.path && self.is_on(other.host.as_ref())
    }

    pub fn is_on(&self, host: Option<&SshHost>) -> bool {
        match (&self.host, host) {
            (None, None) => true,
            (Some(own), Some(other)) => own.id == other.id || own.is_same_target(other),
            _ => false,
        }
    }
}
