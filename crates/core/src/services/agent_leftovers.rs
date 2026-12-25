use std::path::Path;
use std::time::{Duration, SystemTime};

use super::coding_agents::launched;
use super::terminal_memory::{children, memory_from};
use super::{processes, script, timestamp};

const LIMIT: usize = 1024 * 1024;
const MOST: usize = 20;
/// With these, agents work on their own and end by themselves. One may have been meant to go on without its terminal,
/// but not for longer than this.
const ON_ITS_OWN: [&str; 7] = ["-p", "--print", "exec", "e", "review", "run", "--prompt"];
const LONGEST_ON_ITS_OWN: Duration = Duration::from_secs(24 * 60 * 60);
/// The commands that open an agent in the terminal. Others may be meant to go on without one, such as `serve`.
const INTERACTIVE: [&str; 4] = ["resume", "fork", "session", "chat"];
/// Parts of the background service of Claude Code, and servers of agents, also behind other options.
const SERVICES: [&str; 14] = [
    "daemon",
    "--daemon",
    "bg-pty-host",
    "--bg-pty-host",
    "bg-spare",
    "--bg-spare",
    "--bg",
    "--background",
    "app-server",
    "mcp-server",
    "serve",
    "remote-control",
    "acp",
    "--acp",
];
/// Apps bring agents of their own, and end them themselves.
const APPS: [&str; 5] = ["/Applications/", "/Library/", "/System/", "/extensions/", "/usr/libexec/"];

/// A coding agent whose terminal is gone, but that still runs on this Mac.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leftover {
    pub agent: &'static str,
    pub process: i32,
    pub running: Duration,
    /// In bytes, with everything that it has started.
    pub memory: u64,
    pub folder: Option<String>,
    /// The time of the day at which it has started.
    clock: String,
}

impl Leftover {
    /// Ends it, unless its number belongs to a process by now that has started at another time.
    pub fn stop_command(&self) -> String {
        format!("ps -o lstart= -p {0} | grep -q {1} && kill {0}", self.process, self.clock)
    }
}

/// Finds the agents that nobody can reach any more, the largest first. Blocks until done.
pub fn look() -> Vec<Leftover> {
    let mut found: Vec<_> = processes::all().into_iter().filter_map(leftover).collect();
    if found.is_empty() {
        return found;
    }
    // What launchd has started has the same parent, but nobody has left it behind.
    let Ok(started) = script::run(None, "launchctl list", LIMIT) else { return Vec::new() };
    let started = String::from_utf8_lossy(&started);
    let started: Vec<i32> = started.lines().filter_map(|line| line.split('\t').next()?.parse().ok()).collect();
    found.retain(|leftover| !started.contains(&leftover.process));
    let children = children();
    for leftover in &mut found {
        leftover.memory = memory_from(leftover.process, String::new(), &children).total;
    }
    found.sort_by_key(|leftover| std::cmp::Reverse(leftover.memory));
    found.truncate(MOST);
    found
}

fn leftover(process: i32) -> Option<Leftover> {
    let running = processes::running(process).filter(|running| running.parent == 1 && !running.has_terminal)?;
    let is_of_app = |path: &str| APPS.iter().any(|part| path.contains(part));
    // Most are parts of the system, whose arguments aren’t worth asking for.
    if is_of_app(&processes::program(process)?.to_string_lossy()) {
        return None;
    }
    let words = processes::arguments(process)?;
    let (agent, length) = launched(&words)?;
    let (launcher, arguments) = words.split_at(length);
    let started = timestamp::system_time(running.started.try_into().ok()?)?;
    let age = SystemTime::now().duration_since(started).unwrap_or_default();
    if launcher.iter().any(|word| is_of_app(word)) || !is_forgotten(arguments, age) {
        return None;
    }
    let folder = processes::folder(process).filter(|folder| folder != Path::new("/"));
    Some(Leftover {
        agent: agent.name,
        process,
        running: age,
        memory: 0,
        folder: folder.map(|folder| folder.to_string_lossy().into_owned()),
        clock: timestamp::exact_clock(started)?,
    })
}

/// Whether an agent with these arguments was used in a terminal, or has worked on its own for too long.
fn is_forgotten(arguments: &[String], age: Duration) -> bool {
    let has = |names: &[&str]| arguments.iter().any(|word| names.contains(&&**word));
    if has(&SERVICES) {
        return false;
    }
    if has(&ON_ITS_OWN) {
        return age > LONGEST_ON_ITS_OWN;
    }
    // Anything longer than one word is a request.
    arguments.first().is_none_or(|word| {
        word.starts_with('-') || word.contains(char::is_whitespace) || INTERACTIVE.contains(&word.as_str())
    })
}
