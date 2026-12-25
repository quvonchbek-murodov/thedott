use std::io::{self, PipeReader, Read};
use std::os::fd::IntoRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::output::Output;
use super::{MOST_HOSTS, Route, file};
use crate::services::host_command::{CONNECTION_FAILED, PRINT_STARTED, STARTED, is_lost, readable, reason};
use crate::services::shell_integration::quoted;
use crate::services::{SshConnection, app_paths};

/// Runs a command on a server until the connection ends. Without a terminal, the server would leave it running until it
/// next prints something, which for a quiet log can take days. The whole group is ended, which only exists by this number if it belongs to the command.
const UNTIL_LEFT: &str =
    r#"{ (cat; kill -TERM -$$ || kill $$) >/dev/null 2>&1 <&3 & } 3<&0; exec "${SHELL:-sh}" -c "$1" </dev/null"#;
/// Between two logins. A jump host turns some away if too many come at once.
const PAUSE: Duration = Duration::from_millis(50);
/// What `ssh` may say before the command starts.
const GREETING_LIMIT: usize = 64 * 1024;
/// Control-C also reaches `ssh`, and may do so first.
const STOP_DELAY: Duration = Duration::from_millis(100);
/// For `ssh` to end by itself.
const PATIENCE: Duration = Duration::from_secs(1);
const INTERRUPTED: i32 = 130;

/// The running `ssh` processes, or `None` once all have been told to stop.
static RUNNING: Mutex<Option<Vec<Child>>> = Mutex::new(Some(Vec::new()));

/// Runs a command on hosts and prints each line with the name of its host, until all have ended or the user presses
/// Control-C. The arguments are the command and the names. Returns the exit status.
pub fn run(arguments: &[String]) -> i32 {
    let Some((command, names)) = arguments.split_first().filter(|(_, names)| !names.is_empty()) else {
        eprintln!("Use “Run on several hosts” in thedott.dev to get this command.");
        return 2;
    };
    if names.len() > MOST_HOSTS {
        eprintln!("At most {MOST_HOSTS} hosts can be followed at once.");
        return 2;
    }
    if let Err(error) = stop_on_signals() {
        eprintln!("The hosts can’t be followed: {error}");
        return 1;
    }
    let routes: Vec<Route> = app_paths::read_json(&file());
    let has_failed = thread::scope(|scope| {
        let hosts: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(place, name)| {
                if place > 0 {
                    thread::sleep(PAUSE);
                }
                let route = routes.iter().find(|route| route.name == *name);
                scope.spawn(move || {
                    let mut output = Output::new(name, place);
                    let (note, is_fine) = match route.map(|route| follow(route, command, &mut output)) {
                        Some(Ok(end)) => end,
                        Some(Err(error)) => (format!("Error: {error}"), false),
                        None => ("Error: Not followed. No saved host has this name any more.".into(), false),
                    };
                    thread::sleep(STOP_DELAY);
                    if running().is_some() && output.finish(&note).is_err() {
                        stop();
                    }
                    !is_fine
                })
            })
            .collect();
        hosts.into_iter().map(|host| host.join().unwrap_or(true)).fold(false, |any, failed| any | failed)
    });
    i32::from(has_failed)
}

fn running() -> MutexGuard<'static, Option<Vec<Child>>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Prints what the command prints on one host. Returns how it ended, and whether that is fine.
fn follow(route: &Route, command: &str, output: &mut Output) -> io::Result<(String, bool)> {
    let Some((process, mut reader)) = start(route, command)? else { return Ok((String::new(), true)) };
    let mut buffer = vec![0; 64 * 1024];
    // Until the command starts, only `ssh` and the login have something to say.
    let mut greeting = Some(Vec::new());
    let mut last = Vec::new();
    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let mut bytes = &buffer[..count];
        let begun;
        if let Some(said) = &mut greeting {
            said.extend_from_slice(bytes);
            let start = said.windows(STARTED.len()).position(|part| part == STARTED.as_bytes());
            if start.is_none() && said.len() < GREETING_LIMIT {
                continue;
            }
            begun = said.split_off(start.map_or(0, |start| start + STARTED.len()));
            bytes = &begun;
            greeting = None;
        }
        last.extend_from_slice(bytes);
        last.drain(..last.len().saturating_sub(1024));
        // Nobody reads any more, for example after `| head`.
        if output.add(bytes).is_err() {
            stop();
        }
    }
    let status = {
        let mut running = running();
        let Some(processes) = running.as_mut() else { return Ok((String::new(), true)) };
        let Some(index) = processes.iter().position(|other| other.id() == process) else {
            return Ok((String::new(), true));
        };
        processes.swap_remove(index)
    }
    .wait()?
    .code();
    let has_started = greeting.is_none();
    if let Some(said) = greeting {
        if status == Some(CONNECTION_FAILED) {
            let reason = reason(&readable(&String::from_utf8_lossy(&said)));
            return Ok((format!("Error: Not followed. {reason}"), false));
        }
        output.add(&said)?;
    }
    Ok(match status {
        Some(0) => ("The command has ended.".into(), true),
        Some(CONNECTION_FAILED) if has_started && is_lost(&readable(&String::from_utf8_lossy(&last))) => {
            ("Error: The connection was lost.".into(), false)
        }
        Some(CONNECTION_FAILED) | None => ("Error: A signal has ended the command.".into(), false),
        Some(status) => (format!("Error: The command has ended with exit status {status}."), false),
    })
}

/// Starts `ssh`, unless all have been told to stop.
fn start(route: &Route, command: &str) -> io::Result<Option<(u32, PipeReader)>> {
    // Both end up in one text, in the order they were printed.
    let (reader, writer) = io::pipe()?;
    let mut ssh = Command::new(SshConnection::EXECUTABLE);
    let command = format!("{PRINT_STARTED}exec sh -c {} sh {}", quoted(UNTIL_LEFT), quoted(command));
    ssh.args(&route.arguments).arg(command);
    // It stays open for as long as this program runs, which is how the server learns that it has ended.
    ssh.stdin(Stdio::piped()).stdout(writer.try_clone()?).stderr(writer);
    let mut running = running();
    let Some(processes) = running.as_mut() else { return Ok(None) };
    let process = ssh.spawn()?;
    let number = process.id();
    processes.push(process);
    Ok(Some((number, reader)))
}

/// Where `signalled` writes to.
static SIGNALS: AtomicI32 = AtomicI32::new(-1);

/// Ends all `ssh` processes and then this one, when the user presses Control-C or closes the terminal.
fn stop_on_signals() -> io::Result<()> {
    let (mut reader, writer) = io::pipe()?;
    // It stays open for as long as this program runs.
    SIGNALS.store(writer.into_raw_fd(), Ordering::Relaxed);
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        // Blocking the signals instead would also block them for `ssh`, which then wouldn’t end.
        // SAFETY: the handler only does what is allowed in one.
        if unsafe { libc::signal(signal, signalled as *const () as libc::sighandler_t) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    thread::spawn(move || {
        if reader.read_exact(&mut [0]).is_ok() {
            stop();
        }
    });
    Ok(())
}

/// Little is allowed while a signal is handled, so this only wakes up the thread that waits for it.
extern "C" fn signalled(_: libc::c_int) {
    // SAFETY: `write` may be called here, and the byte lives long enough.
    unsafe { libc::write(SIGNALS.load(Ordering::Relaxed), [0_u8].as_ptr().cast(), 1) };
}

fn stop() -> ! {
    // Nothing can be started or printed after this.
    let processes = running().take();
    let mut processes = processes.unwrap_or_default();
    for process in &processes {
        // SAFETY: this only sends a signal. The process hasn’t been waited for, so its number can’t belong to another.
        unsafe { libc::kill(process.id().cast_signed(), libc::SIGTERM) };
    }
    let end = Instant::now() + PATIENCE;
    for process in &mut processes {
        while matches!(process.try_wait(), Ok(None)) {
            if Instant::now() > end {
                // It may have ended already.
                let _ = process.kill();
                let _ = process.wait();
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    std::process::exit(INTERRUPTED)
}
