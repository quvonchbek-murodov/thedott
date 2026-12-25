//! Lets programs that ask for an editor, such as `git commit` or Claude Code, use the one in the app. They run this
//! program as `$EDITOR`, which has the app open the file and ends when the user is done with it.

use std::io::{self, ErrorKind, IsTerminal, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{self, Path};
use std::process::Command;
use std::time::Duration;
use std::{env, thread};

use crate::services::app_requests::{self, Message};
use crate::services::program_resume::TOKEN_VARIABLE;

/// The first argument, with which this program waits for a file instead of opening a window.
pub const ARGUMENT: &str = "edit";
/// Where the app can’t help, such as in a terminal of another one. Every Mac has it.
const OTHER_EDITOR: &str = "vi";
const OPENED: u8 = b'o';
const DONE: u8 = b'y';
const FAILED: u8 = b'n';
/// Between two attempts to reach the app after it has quit.
const PAUSE: Duration = Duration::from_secs(1);
/// How often the app may say that it doesn’t know the terminal, because it brings that back only a while after its start.
const MOST_REFUSALS: usize = 30;

/// A file that a program waits for. If this goes away without being done, the program is told that editing failed.
pub struct FileToEdit {
    pub number: u64,
    /// The secret of the terminal that the program runs in.
    pub terminal: String,
    pub path: String,
    pub line: Option<usize>,
    connection: UnixStream,
    is_answered: bool,
}

impl FileToEdit {
    pub(super) fn new(
        number: u64,
        terminal: String,
        path: String,
        line: Option<usize>,
        connection: UnixStream,
    ) -> Self {
        Self { number, terminal, path, line, connection, is_answered: false }
    }

    /// Until this is called, the program may still use another editor.
    pub fn accept(&self) {
        self.tell(OPENED);
    }

    pub fn finish(mut self) {
        self.tell(DONE);
        self.is_answered = true;
    }

    /// Lets the program go on waiting, for the next start of the app.
    pub fn leave(mut self) {
        self.is_answered = true;
    }

    fn tell(&self, answer: u8) {
        // Fails only if the program has stopped waiting.
        let _ = (&self.connection).write_all(&[answer]);
    }
}

impl Drop for FileToEdit {
    fn drop(&mut self) {
        if !self.is_answered {
            self.tell(FAILED);
        }
        let _ = self.connection.shutdown(Shutdown::Both);
    }
}

/// What to set `EDITOR` to: a script in the app, see there. `None` if this program isn’t in one, or if there is a space
/// in the path, because many programs would take what follows for an argument.
pub fn command() -> Option<String> {
    let script = env::current_exe().ok()?.parent()?.parent()?.join("Resources/edit");
    let path = script.to_str().filter(|path| !path.contains(char::is_whitespace))?;
    script.is_file().then(|| path.into())
}

/// Opens files in the app and waits until the user is done with all of them. Returns the exit status.
pub fn run(arguments: &[String]) -> i32 {
    let mut line = None;
    let mut waiting = Vec::new();
    for argument in arguments {
        // Like in `vi`, the number of a line stands before the file.
        if let Some(number) = argument.strip_prefix('+').and_then(|number| number.parse().ok()) {
            line = Some(number);
            continue;
        }
        match message(argument, line.take()).and_then(|message| Ok((open(&message)?, message))) {
            Ok(opened) => waiting.push(opened),
            Err(_) if waiting.is_empty() => {
                let error = Command::new(OTHER_EDITOR).args(arguments).exec();
                eprintln!("thedott.dev can’t be reached, and {OTHER_EDITOR} didn’t start: {error}");
                return 1;
            }
            Err(_) => return 1,
        }
    }
    if waiting.into_iter().all(|(connection, message)| is_done(connection, &message)) {
        return 0;
    }
    eprintln!("The file wasn’t finished in thedott.dev.");
    1
}

/// Waits for the user, also while the app is closed and opened again.
fn is_done(mut connection: UnixStream, message: &Message) -> bool {
    let mut refusals = 0;
    loop {
        let mut answer = [0];
        if connection.read_exact(&mut answer).is_ok() {
            return answer[0] == DONE;
        }
        connection = loop {
            thread::sleep(PAUSE);
            match open(message) {
                Ok(connection) => break connection,
                Err(error) if error.kind() == ErrorKind::PermissionDenied => refusals += 1,
                Err(_) => {}
            }
            if refusals > MOST_REFUSALS {
                return false;
            }
        };
    }
}

fn message(file: &str, line: Option<usize>) -> io::Result<Message> {
    // An agent that runs a command by itself would wait for a user who doesn’t know of it.
    if !io::stdin().is_terminal() {
        return Err(ErrorKind::Unsupported.into());
    }
    let terminal = env::var(TOKEN_VARIABLE).map_err(io::Error::other)?;
    // The app only opens files that are there.
    if !Path::new(file).is_file() {
        return Err(ErrorKind::NotFound.into());
    }
    Ok(Message::File { terminal, path: path::absolute(file)?.to_string_lossy().into_owned(), line })
}

fn open(message: &Message) -> io::Result<UnixStream> {
    let mut connection = app_requests::send(message)?;
    let mut answer = [0];
    connection.read_exact(&mut answer)?;
    if answer[0] == OPENED { Ok(connection) } else { Err(ErrorKind::PermissionDenied.into()) }
}
