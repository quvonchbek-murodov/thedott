use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Instant;

use super::asking::{self, Answer};
use super::{LONGEST_LOG, LentEnd, LentRights, LentRun, LentServer, folder, now, only_reads};
use crate::services::{SshConnection, script, secrets};

/// As shells report a command that may not be run.
const NOT_ALLOWED: i32 = 126;
/// As `ssh` reports that it couldn’t reach the server.
const NO_LOGIN: i32 = 255;
const LONGEST_COMMAND: usize = 4000;

/// What gets the signals that this program gets.
static CHILD: AtomicI32 = AtomicI32::new(0);
static IS_STOPPED: AtomicBool = AtomicBool::new(false);

/// Runs a command on a server, given after the id of what was lent. Returns the exit status.
pub fn run(arguments: &[String]) -> i32 {
    let Some((id, command)) = arguments.split_first() else { return refuse("Which server?") };
    let Some(server) = LentServer::find(id) else {
        return refuse("This server isn’t shared any more. Ask the user to share it again.");
    };
    let command = command.join(" ");
    if command.trim().is_empty() {
        // Without one, `ssh` would open a shell, and nobody could see what was done in it.
        return refuse("Add the command to run on the server, in quotes.");
    }
    let name = &server.name;
    let log = folder().join(format!("{id}.log"));
    let (key, started) = (std::process::id(), now());
    let note = |end| {
        let command = secrets::hide_in_command(&command).chars().take(LONGEST_COMMAND).collect();
        write(&log, key, &LentRun { server: String::new(), command, started, end });
    };
    let is_reader = only_reads(&command);
    if server.rights == LentRights::Look && !is_reader {
        note(LentEnd::Refused);
        return refuse(&format!(
            "Not run on {name}: the user lets you only look there, and this could change something, or isn’t known to \
             only read. Use plain commands such as ls, cat, grep, find, ps, df, journalctl, systemctl status, docker ps, \
             docker logs or kubectl get, without variables, $(…) or output to files, with ./* instead of * and patterns \
             in quotes. For anything else, tell the user the command."
        ));
    }
    if !server.socket.exists() {
        eprintln!("The login to {name} has ended. Ask the user to connect again and to share the server again.");
        return NO_LOGIN;
    }
    if server.rights == LentRights::Ask && !is_reader {
        if !asking::is_readable(&command) {
            note(LentEnd::Unanswered);
            return refuse("Not run: the command is too long to ask the user about, or has invisible characters.");
        }
        // It stays like this if the agent stops waiting.
        note(LentEnd::Unanswered);
        eprintln!("Waiting until the user allows this in thedott.dev…");
        match asking::ask(id, &command) {
            Answer::Yes => {}
            Answer::No => {
                note(LentEnd::NotAllowed);
                return refuse("Not run: the user didn’t allow it. Don’t try the same in another way, and ask them.");
            }
            Answer::Nobody => {
                return refuse(&format!(
                    "Not run on {name}: this could change something, and the user can’t be asked now, because \
                     thedott.dev isn’t open or shows many questions already. Tell the user the command."
                ));
            }
        }
    }
    note(LentEnd::Unknown);
    let start = Instant::now();
    // What only reads in `sh` could do more in the login shell: `2>&1` makes a file in `csh`.
    let sent =
        if is_reader && server.rights != LentRights::Everything { script::encoded(&command) } else { command.clone() };
    let child = Command::new(SshConnection::EXECUTABLE).args(&server.arguments).arg(sent).spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => return refuse(&format!("ssh couldn’t be started: {error}")),
    };
    CHILD.store(child.id().cast_signed(), Ordering::Release);
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: `pass_on` only does what is allowed in a signal handler.
        unsafe { libc::signal(signal, pass_on as *const () as libc::sighandler_t) };
    }
    let status = match child.wait() {
        Ok(status) => status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or_default()),
        Err(_) => 1,
    };
    note(match IS_STOPPED.load(Ordering::Acquire) {
        true => LentEnd::Stopped,
        false => LentEnd::Exited { status, seconds: start.elapsed().as_secs() },
    });
    status
}

fn refuse(reason: &str) -> i32 {
    eprintln!("{reason}");
    NOT_ALLOWED
}

/// Agents stop a command that takes too long. Without this, it would go on.
extern "C" fn pass_on(signal: libc::c_int) {
    IS_STOPPED.store(true, Ordering::Release);
    // SAFETY: The child has not been waited for as long as this program runs, so the number is still its own.
    unsafe { libc::kill(CHILD.load(Ordering::Acquire), signal) };
}

/// Adds a line. Several commands can run at once, so each line is written in one go and says which one it is about.
fn write(log: &Path, key: u32, run: &LentRun) {
    let Ok(mut line) = serde_json::to_vec(&(key, run)) else { return };
    line.push(b'\n');
    let file = OpenOptions::new().create(true).append(true).mode(0o600).open(log);
    // The agent’s work doesn’t depend on this.
    let _ = file.and_then(|mut file| file.write_all(&line));
}

/// The runs with their keys. How one ended takes the place of its start.
pub(super) fn read_log(log: &Path) -> Vec<(u32, LentRun)> {
    let mut contents = Vec::new();
    if let Ok(mut file) = fs::File::open(log) {
        // Only the end of a long one, so that nothing can push the latest out of sight.
        let length = file.metadata().map_or(0, |metadata| metadata.len());
        let _ = file.seek(SeekFrom::Start(length.saturating_sub(LONGEST_LOG)));
        // What can be read is still of use.
        let _ = file.take(LONGEST_LOG).read_to_end(&mut contents);
    }
    let mut runs: Vec<(u32, LentRun)> = Vec::new();
    let mut places = HashMap::new();
    for line in contents.split(|byte| *byte == b'\n') {
        let Ok((key, run)) = serde_json::from_slice::<(u32, LentRun)>(line) else { continue };
        let place = *places.entry((key, run.started)).or_insert(runs.len());
        match runs.get_mut(place) {
            Some((_, start)) => start.end = run.end,
            None => runs.push((key, run)),
        }
    }
    runs
}
