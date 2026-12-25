//! Lets an agent on this Mac run commands on a server through a login that is open in the app. The agent gets a short
//! command that runs this program without a window. It passes the agent’s command on and writes down what was run.

mod asking;
mod only_reads;
mod run;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::services::plain_text::without_disguises;
use crate::services::shell_integration::quoted;
use crate::services::{FileError, SshConnection, app_paths};

pub use asking::{Question, QuestionEvent, listen};
pub use only_reads::only_reads;
pub use run::run;

/// The first argument, with which this program runs a command instead of opening a window.
pub const ARGUMENT: &str = "on-server";
const KEPT: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// More of one log isn’t read.
const LONGEST_LOG: u64 = 4 * 1024 * 1024;

/// What an agent may do on a server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LentRights {
    /// Run commands that only read. Others are refused.
    #[default]
    Look,
    /// The same, but the user is asked about the others.
    Ask,
    Everything,
}

/// What an agent was allowed to use.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct LentServer {
    name: String,
    /// The file that leads to the open login.
    socket: PathBuf,
    /// For `ssh`, up to the address.
    arguments: Vec<String>,
    /// Files from before version 0.9.2 don’t say it in this way.
    #[serde(default)]
    rights: LentRights,
}

impl LentServer {
    fn find(id: &str) -> Option<Self> {
        // It is part of the name of a file.
        let is_id = !id.is_empty() && id.chars().all(|character| character.is_ascii_alphanumeric());
        let contents = fs::read(folder().join(format!("{id}.json"))).ok().filter(|_| is_id)?;
        serde_json::from_slice(&contents).ok()
    }
}

/// A command that an agent has run, or wanted to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LentRun {
    /// The name of the server.
    #[serde(skip)]
    pub server: String,
    /// Without passwords and keys, as far as they can be told.
    pub command: String,
    /// In seconds since 1970.
    pub started: u64,
    pub end: LentEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LentEnd {
    /// It may still be running, or was stopped together with the agent.
    Unknown,
    /// Not allowed, because it could change something.
    Refused,
    /// The user said no.
    NotAllowed,
    /// The user couldn’t be asked, or hasn’t answered while the agent waited.
    Unanswered,
    /// The agent stopped waiting for it. Without a terminal, the server isn’t told, so it may go on there.
    Stopped,
    Exited {
        status: i32,
        seconds: u64,
    },
}

fn folder() -> PathBuf {
    app_paths::support().join("lent-servers")
}

/// Lets an agent use the server until the login ends. Returns the command, which takes the one for the server as its last
/// argument. Blocks briefly.
pub fn lend(connection: &SshConnection, rights: LentRights) -> Result<String, FileError> {
    forget_old();
    let id = Uuid::new_v4().simple().to_string()[..8].to_string();
    let server = LentServer {
        name: without_disguises(connection.host.display_name()),
        socket: connection.socket().into(),
        arguments: connection.lent_arguments(),
        rights,
    };
    let contents = serde_json::to_vec(&server).map_err(std::io::Error::other)?;
    app_paths::replace_file(&folder().join(format!("{id}.json")), &contents)?;
    let program = std::env::current_exe()?;
    Ok(format!("{} {ARGUMENT} {id}", quoted(&program.to_string_lossy())))
}

/// Everything that agents did on servers in the last 30 days, the latest first. Blocks until read.
pub fn log() -> Vec<LentRun> {
    let mut runs = Vec::new();
    for entry in fs::read_dir(folder()).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let server = fs::read(&path).ok().and_then(|contents| serde_json::from_slice::<LentServer>(&contents).ok());
        if let Some(server) = server {
            runs.extend(
                run::read_log(&path.with_extension("log"))
                    .into_iter()
                    .map(|(_, run)| LentRun { server: server.name.clone(), ..run }),
            );
        }
    }
    // Of those in the same second, the later one is first too.
    runs.reverse();
    runs.sort_by_key(|run| std::cmp::Reverse(run.started));
    runs
}

fn forget_old() {
    let is_old = |file: &Path| {
        let changed = fs::metadata(file).and_then(|metadata| metadata.modified());
        changed.is_ok_and(|changed| changed.elapsed().is_ok_and(|age| age > KEPT))
    };
    for entry in fs::read_dir(folder()).into_iter().flatten().flatten() {
        // One that is still in use has a log that was changed lately.
        let (file, log) = (entry.path().with_extension("json"), entry.path().with_extension("log"));
        if is_old(&file) && (is_old(&log) || !log.exists()) {
            // If this fails, the next time tries again.
            let _ = fs::remove_file(&log);
            let _ = fs::remove_file(&file);
        }
    }
}

/// In seconds since 1970.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}
