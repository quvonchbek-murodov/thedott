//! Lets the program that runs an agent’s command ask the user in the app, and waits for the answer. The question is over
//! when either side closes the connection.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use std::{fs, thread};

use serde::{Deserialize, Serialize};

use super::{LentRights, LentServer};
use crate::services::app_paths;
use crate::services::plain_text::without_disguises;

const YES: u8 = b'y';
const NO: u8 = b'n';
/// Nobody could read more before answering.
pub(super) const LONGEST_QUESTION: usize = 4000;
/// In bytes, with what JSON adds.
const LONGEST_MESSAGE: u64 = 64 * 1024;
const MOST_QUESTIONS: usize = 20;
/// Until a program that has connected says what it wants.
const PATIENCE: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
struct Message {
    id: String,
    command: String,
}

/// A command that waits until the user allows it.
pub struct Question {
    pub number: u64,
    /// The name of the server.
    pub server: String,
    pub command: String,
    connection: UnixStream,
}

impl Question {
    pub fn answer(self, is_allowed: bool) {
        // Fails only if the agent has stopped waiting.
        let _ = (&self.connection).write_all(&[if is_allowed { YES } else { NO }]);
        let _ = self.connection.shutdown(Shutdown::Both);
    }
}

pub enum QuestionEvent {
    Asked(Question),
    /// The question with this number has been answered, or the agent has stopped waiting.
    Gone(u64),
}

pub(super) enum Answer {
    Yes,
    No,
    /// The app isn’t open, or has too many questions already.
    Nobody,
}

/// Whether a command looks like what it is. Others can’t be shown to the user.
pub(super) fn is_readable(command: &str) -> bool {
    let plain = command.replace(['\n', '\t'], " ");
    command.chars().count() <= LONGEST_QUESTION && without_disguises(&plain) == plain
}

/// Blocks until the user answers.
pub(super) fn ask(id: &str, command: &str) -> Answer {
    let message = Message { id: id.into(), command: command.into() };
    let answer = || -> io::Result<u8> {
        let mut connection = UnixStream::connect(socket(app_paths::sockets()))?;
        let mut line = serde_json::to_vec(&message)?;
        line.push(b'\n');
        connection.write_all(&line)?;
        let mut answer = [0];
        connection.read_exact(&mut answer)?;
        Ok(answer[0])
    };
    match answer() {
        Ok(YES) => Answer::Yes,
        Ok(_) => Answer::No,
        Err(_) => Answer::Nobody,
    }
}

/// Passes on questions as long as this program runs. While another copy of the app is open, that one gets them.
pub fn listen(on_event: impl Fn(QuestionEvent) + Send + Sync + 'static) {
    let on_event = Arc::new(on_event);
    let open = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        let listener = loop {
            match bind() {
                Ok(listener) => break listener,
                // Until then, agents are told that nobody can be asked.
                Err(_) => thread::sleep(RETRY),
            }
        };
        for connection in listener.incoming() {
            let Ok(connection) = connection else {
                // There may be too many open files, which passes.
                thread::sleep(RETRY);
                continue;
            };
            if open.load(Ordering::Relaxed) >= MOST_QUESTIONS {
                continue;
            }
            open.fetch_add(1, Ordering::Relaxed);
            let (on_event, open) = (on_event.clone(), open.clone());
            thread::spawn(move || {
                // Whoever asked gets no answer then, which counts as a no.
                let _ = follow(connection, &*on_event);
                open.fetch_sub(1, Ordering::Relaxed);
            });
        }
    });
}

fn bind() -> io::Result<UnixListener> {
    let socket = socket(app_paths::create_sockets()?);
    if UnixStream::connect(&socket).is_ok() {
        return Err(ErrorKind::AddrInUse.into());
    }
    match fs::remove_file(&socket) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => UnixListener::bind(socket),
    }
}

fn follow(connection: UnixStream, on_event: &impl Fn(QuestionEvent)) -> io::Result<()> {
    static LAST: AtomicU64 = AtomicU64::new(0);
    connection.set_read_timeout(Some(PATIENCE))?;
    let mut line = String::new();
    BufReader::new((&connection).take(LONGEST_MESSAGE)).read_line(&mut line)?;
    let Message { id, command } = serde_json::from_str(&line)?;
    // What the user is told comes from what was lent, and not from who asks.
    let Some(server) = LentServer::find(&id).filter(|server| server.rights == LentRights::Ask) else { return Ok(()) };
    if !is_readable(&command) {
        return Ok(());
    }
    connection.set_read_timeout(None)?;
    let number = LAST.fetch_add(1, Ordering::Relaxed);
    let asked = connection.try_clone()?;
    on_event(QuestionEvent::Asked(Question { number, server: server.name, command, connection: asked }));
    // Nothing more is sent, so this waits for the end.
    let _ = (&connection).read(&mut [0]);
    on_event(QuestionEvent::Gone(number));
    Ok(())
}

/// Each support folder has its own, because the servers that were lent are kept there.
fn socket(folder: PathBuf) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    app_paths::support().hash(&mut hasher);
    folder.join(format!("ask-{:08x}", hasher.finish() as u32))
}
