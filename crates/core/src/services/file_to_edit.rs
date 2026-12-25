//! Lets programs that ask for an editor, such as `git commit` or Claude Code, use the one in the app. They run this
//! program as `$EDITOR`, which has the app open the file and ends when the user is done with it.

use std::fs::Permissions;
use std::io::{self, IsTerminal, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{self, Path};
use std::process::Command;
use std::{env, fs};

use crate::services::app_paths;
use crate::services::app_requests::{self, Message};
use crate::services::program_resume::TOKEN_VARIABLE;
use crate::services::shell_integration::quoted;

/// The first argument, with which this program waits for a file instead of opening a window.
pub const ARGUMENT: &str = "edit";
/// Where the app can’t help, such as in a terminal of another one. Every Mac has it.
const OTHER_EDITOR: &str = "vi";
const OPENED: u8 = b'o';
const DONE: u8 = b'y';

/// A file that a program waits for. If this goes away without being done, the program is told that editing failed.
pub struct FileToEdit {
    pub number: u64,
    /// The secret of the terminal that the program runs in.
    pub terminal: String,
    pub path: String,
    pub line: Option<usize>,
    connection: UnixStream,
}

impl FileToEdit {
    pub(super) fn new(
        number: u64,
        terminal: String,
        path: String,
        line: Option<usize>,
        connection: UnixStream,
    ) -> Self {
        Self { number, terminal, path, line, connection }
    }

    /// Until this is called, the program may still use another editor.
    pub fn accept(&self) {
        self.tell(OPENED);
    }

    pub fn finish(self) {
        self.tell(DONE);
    }

    fn tell(&self, answer: u8) {
        // Fails only if the program has stopped waiting.
        let _ = (&self.connection).write_all(&[answer]);
    }
}

impl Drop for FileToEdit {
    fn drop(&mut self) {
        let _ = self.connection.shutdown(Shutdown::Both);
    }
}

/// What to set `EDITOR` to. Many programs, and zsh, take that for the name of a program without arguments, so this is a
/// script. Its path has no spaces, which others would split.
pub fn command() -> io::Result<String> {
    let script = app_paths::create_sockets()?.join("edit");
    fs::write(
        &script,
        format!("#!/bin/sh\nexec {} {ARGUMENT} \"$@\"\n", quoted(&env::current_exe()?.to_string_lossy())),
    )?;
    fs::set_permissions(&script, Permissions::from_mode(0o700))?;
    Ok(script.to_string_lossy().into_owned())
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
        match open(argument, line.take()) {
            Ok(connection) => waiting.push(connection),
            Err(_) if waiting.is_empty() => {
                let error = Command::new(OTHER_EDITOR).args(arguments).exec();
                eprintln!("thedott.dev can’t be reached, and {OTHER_EDITOR} didn’t start: {error}");
                return 1;
            }
            Err(_) => return 1,
        }
    }
    let is_done = |mut connection: UnixStream| {
        let mut answer = [0];
        connection.read_exact(&mut answer).is_ok() && answer[0] == DONE
    };
    if waiting.into_iter().all(is_done) {
        return 0;
    }
    eprintln!("The file wasn’t finished in thedott.dev.");
    1
}

fn open(file: &str, line: Option<usize>) -> io::Result<UnixStream> {
    // An agent that runs a command by itself would wait for a user who doesn’t know of it.
    if !io::stdin().is_terminal() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let terminal = env::var(TOKEN_VARIABLE).map_err(io::Error::other)?;
    // The app only opens files that are there.
    if !Path::new(file).is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let path = path::absolute(file)?.to_string_lossy().into_owned();
    let mut connection = app_requests::send(&Message::File { terminal, path, line })?;
    let mut answer = [0];
    connection.read_exact(&mut answer)?;
    Ok(connection)
}
