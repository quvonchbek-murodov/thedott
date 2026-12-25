use std::fmt;

use serde::{Deserialize, Serialize};

/// Makes a port on the server's side answer on this Mac as `localhost:<local_port>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortForward {
    pub local_port: u16,
    /// As the server knows it. Usually `localhost`, which is the server itself.
    pub address: String,
    pub port: u16,
}

impl PortForward {
    /// Reads `3000`, `8080:80` or `8080:database:5432`, separated by commas or spaces.
    pub fn parse_list(text: &str) -> Result<Vec<Self>, String> {
        let entries = text.split([',', ' ']).filter(|entry| !entry.is_empty());
        entries
            .map(|entry| Self::parse(entry).ok_or_else(|| format!("“{entry}” isn’t a port, such as 3000.")))
            .collect()
    }

    fn parse(entry: &str) -> Option<Self> {
        let port = |text: &str| text.parse::<u16>().ok().filter(|port| *port > 0);
        let parts: Vec<&str> = entry.split(':').collect();
        let (local, address, remote) = match *parts {
            [both] => (both, "localhost", both),
            [local, remote] => (local, "localhost", remote),
            [local, address, remote] => (local, address, remote),
            _ => return None,
        };
        let is_name = |c: char| c.is_ascii_alphanumeric() || ".-_".contains(c);
        let is_valid = !address.is_empty() && !address.starts_with('-') && address.chars().all(is_name);
        is_valid.then_some(Self { local_port: port(local)?, address: address.into(), port: port(remote)? })
    }

    /// The value for `ssh -L`. Naming the loopback address keeps other computers out, whatever the user's config says.
    pub(crate) fn argument(&self) -> String {
        format!("127.0.0.1:{}:{}:{}", self.local_port, self.address, self.port)
    }
}

impl fmt::Display for PortForward {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match (self.address.as_str(), self.local_port == self.port) {
            ("localhost", true) => write!(f, "{}", self.port),
            ("localhost", false) => write!(f, "{}:{}", self.local_port, self.port),
            (address, _) => write!(f, "{}:{address}:{}", self.local_port, self.port),
        }
    }
}
