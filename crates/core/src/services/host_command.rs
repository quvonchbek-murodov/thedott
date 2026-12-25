use std::io::{self, Read};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::models::SshHost;
use crate::services::{FileError, SshConnection};

const LIMIT: usize = 256 * 1024;
const CHECK_INTERVAL: Duration = Duration::from_millis(50);
/// How `ssh` ends when it didn’t get as far as the command, or lost the connection.
pub(super) const CONNECTION_FAILED: i32 = 255;
/// Printed before the command starts, because only then it can have done something.
pub(super) const STARTED: &str = "\u{1}thedott\u{1}";
pub(super) const PRINT_STARTED: &str = r"printf '\001thedott\001'; ";

/// How a command went on one host.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// The status is missing if a signal ended the command.
    Finished { status: Option<i32>, output: String },
    /// Nobody waits for the command any more, but it may still be running on the host. Says why, and what it printed.
    Interrupted(String),
    /// Why the host couldn’t be reached or logged in to.
    Unreachable(String),
}

/// Runs a command on a host in the user’s shell there, and collects all it prints. Blocks until it has ended or
/// `is_cancelled` is set. Nobody can be asked for a password here, so that has to be done in a terminal first.
pub fn run(
    host: &SshHost,
    login: Option<&Arc<SshConnection>>,
    command: &str,
    is_cancelled: &AtomicBool,
) -> Result<Outcome, FileError> {
    let connection = match login {
        Some(login) => login.clone(),
        None => Arc::new(SshConnection::new(host.clone())?),
    };
    // Both end up in one text, in the order they were printed.
    let (mut reader, writer) = io::pipe()?;
    let mut ssh = connection.command(&format!("{PRINT_STARTED}{command}"));
    let mut process = ssh.stdin(Stdio::null()).stdout(writer.try_clone()?).stderr(writer).spawn()?;
    // It holds the writing ends too, and reading only stops once all are closed.
    drop(ssh);
    let output = Arc::new(Mutex::new(Vec::new()));
    let reading = thread::spawn({
        let output = output.clone();
        move || {
            let mut buffer = [0; 8192];
            // What was read until an error is still worth showing.
            while let Ok(count @ 1..) = reader.read(&mut buffer) {
                let mut output = output.lock().unwrap_or_else(PoisonError::into_inner);
                let left = LIMIT.saturating_sub(output.len());
                output.extend_from_slice(&buffer[..count.min(left)]);
            }
        }
    });
    let status = loop {
        if let Some(status) = process.try_wait()? {
            break Some(status);
        }
        if is_cancelled.load(Ordering::Relaxed) {
            // It may have ended already.
            let _ = process.kill();
            process.wait()?;
            break None;
        }
        thread::sleep(CHECK_INTERVAL);
    };
    // A shared login holds the output open for as long as the command runs, so nobody waits for that after stopping.
    if status.is_some() {
        // Fails only if reading panicked, and then there is still what it read.
        let _ = reading.join();
    }
    let output = std::mem::take(&mut *output.lock().unwrap_or_else(PoisonError::into_inner));
    let is_cut = output.len() == LIMIT;
    let output = String::from_utf8_lossy(&output);
    let has_started = output.contains(STARTED);
    let mut output = readable(&output.replacen(STARTED, "", 1));
    if is_cut {
        output.push_str("\n…");
    }
    let interrupted = |reason: &str| {
        Outcome::Interrupted(format!("{reason} It may still be running on the host.\n\n{output}").trim_end().into())
    };
    Ok(match status.map(|status| status.code()) {
        None if has_started => interrupted("You stopped waiting for it."),
        None => Outcome::Unreachable("It was stopped before the host answered.".into()),
        Some(Some(CONNECTION_FAILED)) if !has_started => Outcome::Unreachable(reason(&output)),
        Some(Some(CONNECTION_FAILED)) if is_lost(&output) => interrupted("The connection was lost."),
        // It also ends like this when a signal has ended the command.
        Some(status) => Outcome::Finished { status: status.filter(|status| *status != CONNECTION_FAILED), output },
    })
}

/// Leaves out colors and other control sequences, and what a line that was drawn again said before.
pub(super) fn readable(output: &str) -> String {
    let output = output.replace("\r\n", "\n");
    let mut text = String::with_capacity(output.len());
    let mut characters = output.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\u{1b}' => match characters.next() {
                Some('[') => while characters.next().is_some_and(|c| !('\u{40}'..='\u{7e}').contains(&c)) {},
                Some(']') => {
                    // It ends with a bell, or with an escape and a backslash.
                    if characters.find(|c| matches!(c, '\u{7}' | '\u{1b}')) == Some('\u{1b}') {
                        characters.next();
                    }
                }
                // Chooses a set of letters, which is the next one.
                Some('(' | ')' | '*' | '+' | '#') => {
                    characters.next();
                }
                _ => {}
            },
            '\r' => text.truncate(text.rfind('\n').map_or(0, |index| index + 1)),
            '\n' | '\t' => text.push(character),
            character if character.is_control() => {}
            character => text.push(character),
        }
    }
    text.truncate(text.trim_end().len());
    text
}

/// Whether `ssh` says at the end that the connection broke while the command ran.
pub(super) fn is_lost(output: &str) -> bool {
    const REASONS: [&str; 6] = [
        "Connection to ",
        "Shared connection to ",
        "client_loop: ",
        "Timeout, server ",
        "Read from remote host ",
        "mux_client_",
    ];
    let last = output.lines().next_back().unwrap_or_default();
    REASONS.iter().any(|start| last.starts_with(start))
}

/// Why `ssh` couldn’t reach the host.
pub(super) fn reason(output: &str) -> String {
    let has = |text: &str| output.contains(text);
    if has("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        return "Its key has changed since last time. Find out why before you connect.".into();
    }
    if has("Host key verification failed") || has("No ED25519 host key is known") {
        return "It isn’t known yet. Connect in a terminal once to accept its key.".into();
    }
    if has("Permission denied") || has("Too many authentication failures") {
        return "It asks for a password. Connect in a terminal first, and leave that open.".into();
    }
    let last = output.lines().map(str::trim).rfind(|line| !line.is_empty());
    last.map_or_else(|| "It can’t be reached.".into(), |line| line.trim_start_matches("ssh: ").into())
}
