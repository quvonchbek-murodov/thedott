//! Lets programs in the terminals reach the open app: commands of agents that wait for the user’s permission, and files
//! to edit. A request is over when either side closes the connection.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use std::{fs, thread};

use serde::{Deserialize, Serialize};

use crate::services::app_paths;
use crate::services::file_to_edit::FileToEdit;
use crate::services::lent_server::Question;

/// In bytes, with what JSON adds.
const LONGEST_MESSAGE: u64 = 64 * 1024;
const MOST_REQUESTS: usize = 40;
/// Until a program that has connected says what it wants.
const PATIENCE: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Message {
    Question { id: String, command: String },
    File { terminal: String, path: String, line: Option<usize> },
}

pub enum AppRequest {
    Question(Question),
    File(FileToEdit),
    /// The request with this number has been answered, or the program has stopped waiting.
    Gone(u64),
}

/// Connects to the open app and says what is wanted.
pub(super) fn send(message: &Message) -> io::Result<UnixStream> {
    let mut connection = UnixStream::connect(socket(app_paths::sockets()))?;
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    connection.write_all(&line)?;
    Ok(connection)
}

/// Passes on requests as long as this program runs. While another copy of the app is open, that one gets them.
pub fn listen(on_request: impl Fn(AppRequest) + Send + Sync + 'static) {
    let on_request = Arc::new(on_request);
    let open = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        let listener = loop {
            match bind() {
                Ok(listener) => break listener,
                // Until then, programs learn that the app can’t be reached.
                Err(_) => thread::sleep(RETRY),
            }
        };
        for connection in listener.incoming() {
            let Ok(connection) = connection else {
                // There may be too many open files, which passes.
                thread::sleep(RETRY);
                continue;
            };
            if open.load(Ordering::Relaxed) >= MOST_REQUESTS {
                continue;
            }
            open.fetch_add(1, Ordering::Relaxed);
            let (on_request, open) = (on_request.clone(), open.clone());
            thread::spawn(move || {
                // Whoever asked gets no answer then, which counts as a no.
                let _ = follow(connection, &*on_request);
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

fn follow(connection: UnixStream, on_request: &impl Fn(AppRequest)) -> io::Result<()> {
    static LAST: AtomicU64 = AtomicU64::new(0);
    connection.set_read_timeout(Some(PATIENCE))?;
    let mut line = String::new();
    BufReader::new((&connection).take(LONGEST_MESSAGE)).read_line(&mut line)?;
    connection.set_read_timeout(None)?;
    let number = LAST.fetch_add(1, Ordering::Relaxed);
    let answered = connection.try_clone()?;
    let request = match serde_json::from_str(&line)? {
        Message::Question { id, command } => Question::new(number, &id, command, answered).map(AppRequest::Question),
        Message::File { terminal, path, line } => {
            Some(AppRequest::File(FileToEdit::new(number, terminal, path, line, answered)))
        }
    };
    let Some(request) = request else { return Ok(()) };
    on_request(request);
    // Nothing more is sent, so this waits for the end.
    let _ = (&connection).read(&mut [0]);
    on_request(AppRequest::Gone(number));
    Ok(())
}

/// Each support folder has its own, because the servers that were lent are kept there.
fn socket(folder: PathBuf) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    app_paths::support().hash(&mut hasher);
    folder.join(format!("ask-{:08x}", hasher.finish() as u32))
}
