use std::fs::File;
use std::io::Read;

use serde_json::Value;

use super::agent_sessions::codex;
use super::coding_agents::start_in;
use super::processes;

/// Where Codex notes the number of the process: `codex-rs/app-server-daemon/src/lib.rs`. It uses the second name if the
/// process belongs to an older installation.
const NOTES: [&str; 2] = ["daemon.pid", "app-server.pid"];
/// Far more than a number and two times take.
const LONGEST_NOTE: u64 = 16 * 1024;
/// With one of these, Codex works on its own: `codex-rs/tui/src/daemon_startup.rs`. Some settings given with `-c` can
/// be shared, but then nothing is said rather than something wrong.
const APART: [&str; 10] = [
    "--no-daemon",
    "--remote",
    "--cloud",
    "-p",
    "--profile",
    "-c",
    "--config",
    "--strict-config",
    "--dangerously-bypass-hook-trust",
    "exec",
];
/// The commands that open Codex in the terminal. The others do something else.
const INTERACTIVE: [&str; 3] = ["resume", "fork", "agents"];

/// Whether a command starts a Codex that lets the shared background process do its work, as Codex does by itself since
/// version 0.157. The commands that it runs then get the environment that this process was once started with.
pub fn is_shared(command: &str) -> bool {
    let Some(start) = start_in(command).filter(|start| start.agent.command == "codex") else { return false };
    let is_apart = |word: &String| APART.contains(&word.split('=').next().unwrap_or(word));
    // Anything longer than one word is a request.
    let is_interactive = |word: &String| {
        word.starts_with('-') || word.contains(char::is_whitespace) || INTERACTIVE.contains(&word.as_str())
    };
    start.arguments.first().is_none_or(is_interactive) && !start.arguments.iter().any(is_apart)
}

/// Whether the environment of the shared process is from before the terminal in which this process is. Only the ages are
/// compared, because an environment holds secrets.
pub fn is_older_than_terminal(process: i32) -> bool {
    // SAFETY: This only asks the system about a number.
    let shell = unsafe { libc::getsid(process) };
    let terminal = (shell > 0).then(|| processes::running(shell)).flatten();
    let started = NOTES.iter().find_map(|note| environment_time(note));
    terminal.zip(started).is_some_and(|(terminal, started)| started < terminal.started)
}

/// When the environment of the shared process was made, in seconds since 1970, or `None` if it isn’t running.
fn environment_time(note: &str) -> Option<i64> {
    let mut contents = Vec::new();
    let file = File::open(codex::folder().join("app-server-daemon").join(note)).ok()?;
    file.take(LONGEST_NOTE).read_to_end(&mut contents).ok()?;
    let note: Value = serde_json::from_slice(&contents).ok()?;
    let process = i32::try_from(note.get("pid")?.as_i64()?).ok().filter(|process| *process > 1)?;
    let running = codex_process(process)?;
    // After a crash the note stays, and the number can be given to another process.
    let noted = note.get("processIdentity").and_then(|identity| identity.get("startSeconds")).and_then(Value::as_i64);
    if noted.is_some_and(|noted| noted != running.started) {
        return None;
    }
    // After an update, the process is started again by the one that looks for updates, which passes on its own older
    // environment.
    let parent = codex_process(running.parent).map(|parent| parent.started);
    Some(parent.map_or(running.started, |parent| parent.min(running.started)))
}

fn codex_process(process: i32) -> Option<processes::Running> {
    processes::running(process).filter(|running| running.name == "codex")
}
