use std::collections::VecDeque;
use std::io::{self, Read};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::models::file_item::join;
use crate::services::{FileService, processes, project_commands};

/// The end says most about what went wrong.
const OUTPUT_LIMIT: usize = 200 * 1024;
const LONGEST: Duration = Duration::from_secs(30 * 60);
const INTERVAL: Duration = Duration::from_millis(100);
/// For the last output of a program that has ended. What it leaves running may keep the output open.
const LAST_OUTPUT: Duration = Duration::from_secs(1);
const STARTED: &[u8] = b"\nthedott-check\n";
/// Startup files may print something and go to another folder, but only they know where the user’s programs are.
///
/// Should the app quit or crash, the part in the background ends the check. The command has a shell of its own so that
/// a `wait` in it doesn’t wait for that part. All on one line for the sake of csh.
const SCRIPT: &str = concat!(
    r#"exec 2>&1; printf '\nthedott-check\n'; cd -- "$THEDOTT_FOLDER" || exit 1; "#,
    r#"(trap '' TERM; while kill -0 "$THEDOTT_APP" && kill -0 $$; do sleep 1; done; kill -KILL 0) >/dev/null 2>&1 & "#,
    r#"(eval "$THEDOTT_COMMAND")"#
);

/// How a check ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckResult {
    /// Why it failed, such as “Exit status 1”.
    pub failure: Option<String>,
    pub output: String,
}

/// Runs a command that tells whether a project is in order, such as `make test`. Blocks until done. Returns nothing if
/// it was cancelled.
pub fn run(command: &str, folder: &str, is_cancelled: &AtomicBool) -> io::Result<Option<CheckResult>> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    // csh takes the option for a login shell only on its own.
    let options = if shell.ends_with("csh") && !shell.ends_with("zsh") { "-ic" } else { "-ilc" };
    let mut process = processes::command(&shell)
        .args([options, "exec /bin/sh -c \"$THEDOTT_SCRIPT\""])
        .env("THEDOTT_SCRIPT", SCRIPT)
        .env("THEDOTT_APP", std::process::id().to_string())
        .env("THEDOTT_FOLDER", folder)
        .env("THEDOTT_COMMAND", command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // So that everything it has started can be stopped with it.
        .process_group(0)
        .spawn()?;
    let group = -i32::try_from(process.id()).map_err(io::Error::other)?;
    let mut stdout = process.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let (sender, parts) = mpsc::channel();
    thread::spawn(move || {
        let mut buffer = [0; 16 * 1024];
        // Nobody listens any more once the result is known.
        while let Ok(length @ 1..) = stdout.read(&mut buffer)
            && sender.send(buffer[..length].to_vec()).is_ok()
        {}
    });
    let mut output = Tail::default();
    let started = Instant::now();
    let status = loop {
        output.extend(parts.try_iter());
        if let Some(status) = process.try_wait()? {
            break Some(status);
        }
        if is_cancelled.load(Ordering::Relaxed) || started.elapsed() > LONGEST {
            break None;
        }
        thread::sleep(INTERVAL);
    };
    // SAFETY: this only sends a signal, and fails if the group has ended.
    unsafe { libc::kill(group, libc::SIGTERM) };
    if status.is_none() {
        thread::sleep(INTERVAL);
        // SAFETY: as above. The process hasn’t been waited for, so its number can’t belong to another one yet.
        unsafe { libc::kill(group, libc::SIGKILL) };
        process.wait()?;
    }
    if is_cancelled.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let end = Instant::now() + LAST_OUTPUT;
    while let Ok(part) = parts.recv_timeout(end.saturating_duration_since(Instant::now())) {
        output.extend([part]);
    }
    let failure = match status {
        None => Some("Stopped after 30 minutes".into()),
        // Startup files can end the shell or change to another one, and that would look like success.
        Some(_) if !output.has_started => Some(format!("{shell} ended before it ran the command")),
        Some(status) if status.success() => None,
        Some(status) => Some(match (status.code(), status.signal()) {
            (Some(code), _) => format!("Exit status {code}"),
            (None, signal) => format!("Ended by signal {}", signal.unwrap_or_default()),
        }),
    };
    Ok(Some(CheckResult { failure, output: output.text() }))
}

/// What the files of a project suggest as its check.
pub fn suggestion(files: &dyn FileService, folder: &str) -> Option<String> {
    let commands = project_commands::find(files, folder);
    let named = |name: &str| {
        let suffix = format!(" {name}");
        commands.iter().map(|command| &command.command).find(|command| command.ends_with(&suffix)).cloned()
    };
    let has = |name: &str| files.info(&join(folder, name)).is_ok();
    ["check", "test"].into_iter().find_map(named).or_else(|| {
        let usual = [("Cargo.toml", "cargo test"), ("go.mod", "go test ./..."), ("pytest.ini", "pytest")];
        usual.into_iter().find(|(file, _)| has(file)).map(|(_, command)| command.into())
    })
}

/// The end of an output, however long it is.
#[derive(Default)]
struct Tail {
    bytes: VecDeque<u8>,
    /// Whether the startup files are done. What they printed is left out.
    has_started: bool,
    is_cut: bool,
}

impl Tail {
    fn extend(&mut self, parts: impl IntoIterator<Item = Vec<u8>>) {
        for part in parts {
            self.bytes.extend(part);
            if !self.has_started
                && let Some(start) =
                    self.bytes.make_contiguous().windows(STARTED.len()).position(|part| part == STARTED)
            {
                self.has_started = true;
                self.bytes.drain(..start + STARTED.len());
            }
            let excess = self.bytes.len().saturating_sub(OUTPUT_LIMIT);
            self.is_cut |= excess > 0;
            self.bytes.drain(..excess);
        }
    }

    fn text(self) -> String {
        let bytes: Vec<u8> = self.bytes.into();
        let text = String::from_utf8_lossy(&bytes);
        if self.is_cut {
            // The first line has most likely lost its start.
            return format!("…\n{}", text.split_once('\n').map_or("", |(_, rest)| rest).trim_end());
        }
        text.trim_end().into()
    }
}
