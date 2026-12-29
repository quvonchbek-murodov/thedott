use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;

use crate::services::{FileError, SshConnection, processes};

/// Reads a script and runs it if all of it has arrived. As an argument it could be too long, also for a shared login.
const RECEIVE: &str = "exec sh -c 'S=$(cat); case $S in *\"#received\") eval \"$S\";; *) exit 2;; esac'";
const END: &str = "\n#received";
const ERRORS_LIMIT: usize = 16 * 1024;
const CHECK_INTERVAL: Duration = Duration::from_millis(20);
/// For what a script has to say after it has ended. What it leaves running may keep the output open.
const LAST_WORDS: Duration = Duration::from_millis(500);

/// Runs a shell script on this Mac, or on the server of the connection, and returns what it prints. Blocks until done.
/// A script that fails is an error with the last thing it said.
pub(crate) fn run(connection: Option<&SshConnection>, script: &str, limit: usize) -> Result<Vec<u8>, FileError> {
    let command = match connection {
        Some(connection) => connection.command(RECEIVE),
        None => {
            let mut command = processes::command("/bin/sh");
            command.args(["-c", RECEIVE]);
            command
        }
    };
    output(command, &format!("{script}{END}"), limit)
}

fn output(mut command: Command, input: &str, limit: usize) -> Result<Vec<u8>, FileError> {
    let mut process = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let errors = process.stderr.take().ok_or(FileError::Malformed)?;
    // Read at the same time, because a full pipe would stop the script.
    let reading = thread::spawn(move || {
        let mut errors = errors;
        let mut text = Vec::new();
        // What was read until an error is still worth showing.
        let _ = errors.by_ref().take(ERRORS_LIMIT as u64).read_to_end(&mut text);
        let _ = std::io::copy(&mut errors, &mut std::io::sink());
        text
    });
    // If the program ended without reading it, its status tells why.
    let _ = process.stdin.take().ok_or(FileError::Malformed)?.write_all(input.as_bytes());
    let mut output = Vec::new();
    let result = process.stdout.take().ok_or(FileError::Malformed)?.take(limit as u64 + 1).read_to_end(&mut output);
    if output.len() > limit || result.is_err() {
        // It may have ended already.
        let _ = process.kill();
        process.wait()?;
        result?;
        return Err(too_long());
    }
    let status = process.wait()?;
    let errors = reading.join().unwrap_or_default();
    if status.success() { Ok(output) } else { Err(failure(&errors)) }
}

/// Like `run`, for a script that may never end. After this long, or when it is cancelled, it is stopped with all it has
/// started on this Mac. `None` means that this has happened.
pub(crate) fn run_within(
    connection: Option<&SshConnection>,
    script: &str,
    limit: usize,
    patience: Duration,
    is_cancelled: &AtomicBool,
) -> Result<Option<Vec<u8>>, FileError> {
    let end = Instant::now() + patience;
    let (mut command, input) = match connection {
        Some(connection) => (connection.command(RECEIVE), format!("{script}{END}")),
        None => {
            let mut command = processes::command("/bin/sh");
            command.args(["-c", script]);
            (command, String::new())
        }
    };
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    let mut process = command.spawn()?;
    let group = -i32::try_from(process.id()).map_err(std::io::Error::other)?;
    let output = Reading::start(process.stdout.take().ok_or(FileError::Malformed)?, limit + 1, false);
    // A full pipe would stop the script, and a closed one would end it.
    let errors = Reading::start(process.stderr.take().ok_or(FileError::Malformed)?, ERRORS_LIMIT, true);
    let mut to_script = process.stdin.take().ok_or(FileError::Malformed)?;
    // The login may never read it. If the program ended without reading it, its status tells why.
    thread::spawn(move || to_script.write_all(input.as_bytes()));
    let status = loop {
        // What the script has left running may keep the output open, so its end isn’t waited for.
        if let Some(status) = process.try_wait()? {
            break status;
        }
        let is_too_long = output.length() > limit;
        if is_too_long || Instant::now() > end || is_cancelled.load(Ordering::Relaxed) {
            // SAFETY: this only sends a signal. The process hasn’t been waited for, so its number can’t belong to
            // another.
            unsafe { libc::kill(group, libc::SIGKILL) };
            process.wait()?;
            return if is_too_long { Err(too_long()) } else { Ok(None) };
        }
        thread::sleep(CHECK_INTERVAL);
    };
    let output = output.finish();
    if output.len() > limit {
        return Err(too_long());
    }
    if status.success() { Ok(Some(output)) } else { Err(failure(&errors.finish())) }
}

/// Text that is read while something else goes on.
struct Reading {
    text: Arc<Mutex<Vec<u8>>>,
    ended: mpsc::Receiver<()>,
}

impl Reading {
    /// Keeps the text up to a limit. The rest is only read if it `drains` the source.
    fn start(mut source: impl Read + Send + 'static, limit: usize, drains: bool) -> Self {
        let text = Arc::<Mutex<Vec<u8>>>::default();
        let (sender, ended) = mpsc::channel();
        let kept = text.clone();
        thread::spawn(move || {
            let mut part = vec![0; 64 * 1024];
            let mut room = limit;
            // What was read until an error is still worth showing.
            while let Ok(length @ 1..) = source.read(&mut part) {
                let length = length.min(room);
                kept.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(&part[..length]);
                room -= length;
                if room == 0 && !drains {
                    break;
                }
            }
            // Nobody may listen any more.
            let _ = sender.send(());
        });
        Self { text, ended }
    }

    fn length(&self) -> usize {
        self.text.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// What was read by the end, or shortly after the script has ended.
    fn finish(self) -> Vec<u8> {
        // Something else may keep it open.
        let _ = self.ended.recv_timeout(LAST_WORDS);
        std::mem::take(&mut *self.text.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

fn too_long() -> FileError {
    FileError::Message("There is too much to show here.".into())
}

/// The last thing that a script said.
fn failure(errors: &[u8]) -> FileError {
    let errors = String::from_utf8_lossy(errors);
    let mut lines = errors.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with("hint:"));
    // What git says after its reason is only advice.
    let reason = lines.clone().find(|line| line.starts_with("fatal: ")).or_else(|| lines.next_back());
    FileError::Message(match reason {
        Some(reason) => {
            let reason = reason.trim_start_matches("fatal: ").trim_start_matches("error: ");
            in_plain_words(reason).unwrap_or(reason).into()
        }
        None => "The command failed without saying why.".into(),
    })
}

/// A script as a command that any login shell can pass on.
pub(crate) fn encoded(script: &str) -> String {
    format!("exec sh -c 'S=$(printf %s {} | base64 -d) || exit 2; eval \"$S\"'", BASE64_STANDARD.encode(script))
}

/// What Git says most often, for people who don’t know its words.
fn in_plain_words(reason: &str) -> Option<&'static str> {
    if reason.starts_with("not a git repository") {
        Some("This folder isn’t part of a Git project.")
    } else if reason.starts_with("detected dubious ownership") {
        Some(
            "This project belongs to another user, so Git doesn’t trust it. Run “git status” in the terminal to see the \
             command that changes this.",
        )
    } else if reason.ends_with("git: not found") || reason.ends_with("git: command not found") {
        Some("Git isn’t installed here.")
    } else {
        None
    }
}
