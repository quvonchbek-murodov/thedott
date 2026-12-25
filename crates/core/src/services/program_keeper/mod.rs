//! Lets programs go on while the app is closed. When the app quits, it hands its open terminals to this program, which
//! runs again without a window. It reads what they print, because they would stop otherwise, and gives them back when the
//! app opens the next time. All of it stays in memory, because terminals can show secrets.

mod descriptor;
mod run;

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::services::{app_paths, processes};

pub use run::run;

/// The first argument, with which this program keeps others instead of opening a window.
pub const ARGUMENT: &str = "keep";
const PREFIX: &str = "keeper-";
/// Nobody should wait for long if something is wrong with the other side.
const PATIENCE: Duration = Duration::from_secs(5);
/// Far more than a terminal can hold.
const LONGEST: u64 = 256 * 1024 * 1024;

/// Where a program is kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    keeper: String,
    number: usize,
}

/// A program that went on without the app.
pub struct Kept {
    pub terminal: OwnedFd,
    /// What the app gave with it.
    pub state: Vec<u8>,
    /// What it has printed since.
    pub output: Vec<u8>,
    /// Whether that was too much, so that the start is missing.
    pub is_cut: bool,
}

#[derive(Serialize, Deserialize)]
enum Request {
    /// The terminal comes along, and then this many bytes.
    Keep {
        state: u64,
    },
    Take {
        number: usize,
    },
    /// Nobody will ask for the others.
    End,
}

#[derive(Serialize, Deserialize)]
struct Answer {
    number: usize,
    state: u64,
    output: u64,
    is_cut: bool,
}

/// A process that programs can be given to. It ends when it has none left.
pub struct Keeper {
    name: String,
}

impl Keeper {
    /// Blocks until it is ready.
    pub fn start() -> io::Result<Self> {
        let name = format!("{PREFIX}{}", &Uuid::new_v4().simple().to_string()[..8]);
        let mut command = processes::command(std::env::current_exe()?);
        command.args([ARGUMENT, &name]).current_dir("/");
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        // SAFETY: `setsid` may be called between fork and exec, and only takes the process out of the app’s group.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut process = command.spawn()?;
        let mut ready = String::new();
        if let Some(output) = process.stdout.take() {
            // It says so or ends.
            BufReader::new(output).read_line(&mut ready)?;
        }
        if ready.is_empty() {
            return Err(io::Error::other("The process that keeps programs running couldn’t start."));
        }
        Ok(Self { name })
    }

    /// Hands over the program in this terminal, which the app must not read from any more.
    pub fn keep(&self, terminal: &OwnedFd, state: &[u8]) -> io::Result<Place> {
        let mut socket = connect(&self.name)?;
        send(&mut socket, &Request::Keep { state: state.len() as u64 })?;
        descriptor::send(&socket, terminal)?;
        socket.write_all(state)?;
        let answer: Answer = receive(&mut socket)?;
        Ok(Place { keeper: self.name.clone(), number: answer.number })
    }

    /// Ends the programs that nobody has taken back.
    pub fn end(self) {
        let ended = connect(&self.name).and_then(|mut socket| send(&mut socket, &Request::End));
        if ended.is_err_and(|error| error.kind() == io::ErrorKind::ConnectionRefused) {
            // It is gone already. A file that stays does no harm.
            let _ = std::fs::remove_file(file(&self.name));
        }
    }
}

/// Takes a program back. Blocks briefly.
pub fn take(place: &Place) -> io::Result<Kept> {
    let mut socket = connect(&place.keeper)?;
    send(&mut socket, &Request::Take { number: place.number })?;
    let answer: Answer = receive(&mut socket)?;
    let terminal = descriptor::receive(&socket)?;
    let kept = Kept {
        terminal,
        state: bytes(&mut socket, answer.state)?,
        output: bytes(&mut socket, answer.output)?,
        is_cut: answer.is_cut,
    };
    // Only now does the keeper forget it.
    socket.write_all(b"\n")?;
    Ok(kept)
}

/// The processes that keep programs now, for `end`.
pub fn keepers() -> Vec<Keeper> {
    let Ok(files) = std::fs::read_dir(app_paths::support()) else { return Vec::new() };
    let names = files.flatten().filter_map(|file| file.file_name().into_string().ok());
    names.filter(|name| name.starts_with(PREFIX)).map(|name| Keeper { name }).collect()
}

fn file(name: &str) -> PathBuf {
    app_paths::support().join(name)
}

fn connect(name: &str) -> io::Result<UnixStream> {
    if !name.starts_with(PREFIX) || name.contains('/') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let socket = UnixStream::connect(file(name))?;
    limit(&socket)?;
    Ok(socket)
}

fn limit(socket: &UnixStream) -> io::Result<()> {
    socket.set_read_timeout(Some(PATIENCE))?;
    socket.set_write_timeout(Some(PATIENCE))
}

/// Messages are one line each.
fn send(socket: &mut UnixStream, message: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    socket.write_all(&line)
}

fn receive<T: for<'a> Deserialize<'a>>(socket: &mut UnixStream) -> io::Result<T> {
    let mut line = Vec::new();
    let mut byte = [0];
    // One at a time, because a terminal may come along with what follows. Messages are short.
    while line.len() < 1024 {
        socket.read_exact(&mut byte)?;
        if byte == *b"\n" {
            return Ok(serde_json::from_slice(&line)?);
        }
        line.extend(byte);
    }
    Err(io::ErrorKind::InvalidData.into())
}

fn bytes(socket: &mut UnixStream, count: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    socket.take(count.min(LONGEST)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 == count { Ok(bytes) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
}
