use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::models::PortForward;

/// A label that tells servers apart at a glance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HostColor {
    Red,
    Orange,
    Green,
    Blue,
    Purple,
}

impl HostColor {
    pub const ALL: [Self; 5] = [Self::Red, Self::Orange, Self::Green, Self::Blue, Self::Purple];
}

/// A server the user can connect to. Passwords are never part of this: `ssh` asks for them in the terminal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshHost {
    pub id: Uuid,
    pub name: String,
    /// Host name, IP address, or an alias from `~/.ssh/config`.
    pub address: String,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u32>,
    pub identity_file: String,
    pub jump_host: String,
    /// Loads command tracking into the remote shell. Turn off for routers and restricted shells.
    pub shell_integration: bool,
    /// Where a new terminal starts on the server: an absolute path or one from `~`, or empty for the home folder.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub start_folder: String,
    /// Run in every new terminal on the server, also after a lost connection, such as
    /// `tmux new -A -s main`. Empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub start_command: String,
    /// The name of the folder it is kept in, or empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<HostColor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forwards: Vec<PortForward>,
    /// Asks before a command that could break something is run there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_protected: bool,
    /// Options of a typed `ssh` that a host can't hold, such as `-o Port=2222`. Without them `ssh` may reach
    /// another server, so such a host can only share the login it came from.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub other_options: String,
}

impl Default for SshHost {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            name: String::new(),
            address: String::new(),
            user: String::new(),
            port: None,
            identity_file: String::new(),
            jump_host: String::new(),
            shell_integration: true,
            start_folder: String::new(),
            start_command: String::new(),
            folder: String::new(),
            color: None,
            forwards: Vec::new(),
            is_protected: false,
            other_options: String::new(),
        }
    }
}

impl SshHost {
    pub fn display_name(&self) -> &str {
        if self.name.is_empty() { &self.address } else { &self.name }
    }

    /// `user@address:port`, leaving out what is not set.
    pub fn summary(&self) -> String {
        let user = if self.user.is_empty() { String::new() } else { format!("{}@", self.user) };
        let port = self.port.map(|port| format!(":{port}")).unwrap_or_default();
        format!("{user}{}{port}", self.address)
    }

    /// `summary` and how the server is reached: behind another jump host, the same address is another server.
    pub fn full_name(&self) -> String {
        let mut name = self.summary();
        for (word, value) in [("via", &self.jump_host), ("with", &self.other_options)] {
            if !value.is_empty() {
                name += &format!(" {word} {value}");
            }
        }
        name
    }

    /// Why this host can't be used, or `None` when it can.
    /// A leading "-" would be read by `ssh` as an option, so it is refused in every field passed to it.
    pub fn problem(&self) -> Option<String> {
        if self.address.is_empty() {
            return Some("Enter a server address.".into());
        }
        for (label, value) in [("Address", &self.address), ("User", &self.user), ("Jump host", &self.jump_host)] {
            if value.starts_with('-') {
                return Some(format!("{label} can’t start with “-”."));
            }
            if value.contains(|c: char| c.is_whitespace() || c.is_control()) {
                return Some(format!("{label} can’t contain spaces."));
            }
        }
        let is_full_path = self.start_folder.starts_with('/') || self.start_folder.split('/').next() == Some("~");
        if !self.start_folder.is_empty() && !is_full_path {
            return Some("The folder to start in must begin with “/” or “~”.".into());
        }
        if self.start_folder.contains(char::is_control) {
            return Some("The folder to start in can’t contain line breaks.".into());
        }
        if self.start_command.contains(char::is_control) {
            return Some("The command to run first can’t contain line breaks.".into());
        }
        match self.port {
            Some(port) if !(1..=65535).contains(&port) => Some("Port must be between 1 and 65535.".into()),
            _ => None,
        }
    }

    /// The folder to start in, as the first `cd` of a login shell needs it, or `None` for the home folder.
    pub fn first_directory(&self) -> Option<&str> {
        // The shell starts in the home folder, and a quoted "~" would not be replaced.
        let folder = match self.start_folder.strip_prefix('~') {
            Some(rest) => rest.trim_start_matches('/'),
            None => &self.start_folder,
        };
        (!folder.is_empty()).then_some(folder)
    }

    /// Whether a login to this host gives the other one all it asks for, so that both can use it.
    pub fn can_serve(&self, other: &SshHost) -> bool {
        self.is_same_target(other)
            && self.jump_host == other.jump_host
            && self.identity_file == other.identity_file
            && self.other_options == other.other_options
            && self.shell_integration == other.shell_integration
            && other.forwards.iter().all(|forward| self.forwards.contains(forward))
    }

    pub fn is_same_target(&self, other: &SshHost) -> bool {
        self.address == other.address && self.user == other.user && self.port.unwrap_or(22) == other.port.unwrap_or(22)
    }
}
