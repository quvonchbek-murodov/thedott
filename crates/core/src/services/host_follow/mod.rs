//! Follows a command that doesn’t end, such as `tail -F`, on several hosts in one terminal. The app only writes the
//! command. When the user runs it, this program runs again in the terminal, without a window.

mod output;
mod run;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::models::SshHost;
use crate::services::plain_text::without_disguises;
use crate::services::shell_integration::quoted;
use crate::services::{FileError, SshConnection, app_paths};

pub use run::run;

/// The first argument, with which this program follows hosts instead of opening a window.
pub const ARGUMENT: &str = "follow";
/// Each takes a process, and more output could hardly be read.
pub const MOST_HOSTS: usize = 50;

/// How to reach a host by the name that the command has for it.
#[derive(Serialize, Deserialize)]
struct Route {
    name: String,
    /// For `ssh`, up to the address.
    arguments: Vec<String>,
}

fn file() -> PathBuf {
    app_paths::support().join("followed-hosts.json")
}

/// Writes down how to reach all of these hosts, because that would make the command too long to read. Returns the
/// command for those that are chosen, by their places. A command in the history finds the hosts here later, too.
pub fn prepare(
    hosts: &[(SshHost, Option<Arc<SshConnection>>)],
    chosen: &[usize],
    command: &str,
) -> Result<String, FileError> {
    let names = names(hosts.iter().map(|(host, _)| host));
    let mut routes = Vec::new();
    for (index, (host, login)) in hosts.iter().enumerate() {
        let connection = match login {
            Some(login) => Ok(login.clone()),
            None => SshConnection::new(host.clone()).map(Arc::new),
        };
        match connection {
            Ok(connection) => {
                routes.push(Route { name: names[index].clone(), arguments: connection.follow_arguments() });
            }
            Err(error) if chosen.contains(&index) => {
                return Err(FileError::Message(format!("{}: {error}", host.display_name())));
            }
            Err(_) => {}
        }
    }
    let routes = serde_json::to_vec(&routes).map_err(std::io::Error::other)?;
    app_paths::replace_file(&file(), &routes)?;
    let program = std::env::current_exe()?;
    let command = if command.contains('\'') && !command.contains(['"', '$', '`', '\\', '!']) {
        // Easier to read, and just as safe without these.
        format!("\"{command}\"")
    } else {
        // In fish, a backslash also means something inside quotes, so it stands outside of them.
        command.split('\\').map(quoted).collect::<Vec<_>>().join(r"\\")
    };
    let chosen: Vec<_> = chosen.iter().map(|index| names[*index].as_str()).collect();
    Ok(format!("{} {ARGUMENT} {command} {}", quoted(&program.to_string_lossy()), chosen.join(" ")))
}

/// A different name for each host. They only have letters that mean nothing to a shell, and that the log pane expects in
/// front of a line.
fn names<'a>(hosts: impl Iterator<Item = &'a SshHost> + Clone) -> Vec<String> {
    let plain = |text: &str| {
        let text = without_disguises(text);
        let parts = text.split(|c: char| !c.is_alphabetic() && !c.is_ascii_digit() && !"._-".contains(c));
        let text = parts.filter(|part| !part.is_empty()).collect::<Vec<_>>().join("-");
        let text = text.trim_matches('-');
        if text.is_empty() { "host".to_string() } else { text.to_string() }
    };
    let mut counts: HashMap<String, usize> = HashMap::new();
    for host in hosts.clone() {
        *counts.entry(plain(host.display_name())).or_default() += 1;
    }
    let mut taken: Vec<String> = Vec::new();
    for host in hosts {
        let name = plain(host.display_name());
        let name = if counts[&name] > 1 { format!("{name}-{}", plain(&host.summary())) } else { name };
        let is_free = |name: &String| !taken.contains(name);
        let numbered = (2..).map(|number| format!("{name}-{number}"));
        let free = std::iter::once(name.clone()).chain(numbered).find(is_free);
        taken.push(free.unwrap_or(name));
    }
    taken
}
