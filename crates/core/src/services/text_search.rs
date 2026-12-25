use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

use crate::services::file_finder::folders_to_skip;
use crate::services::shell_integration::quoted;
use crate::services::{FileError, SshConnection, processes, script};

/// Longer lines are cut, since they are rarely written by hand.
const LINE_LIMIT: usize = 300;
/// How many bytes of a line are read. A file without line breaks, such as a data dump, can be larger than the memory.
const READ_LIMIT: u64 = 64 * 1024;
/// A single file must not crowd out the others.
const LINES_PER_FILE: &str = "--max-count=20";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundLine {
    pub path: String,
    /// Counted from 1.
    pub number: usize,
    pub text: String,
}

/// Looks for text inside the files of a folder with `grep`, on this Mac or on a server.
/// Dropping it ends the search.
pub struct TextSearch {
    process: Arc<Mutex<Child>>,
}

impl TextSearch {
    /// Also returns what reads the results, for another thread.
    pub fn start(
        connection: Option<&SshConnection>,
        directory: &str,
        query: &str,
    ) -> Result<(Self, FoundLines), FileError> {
        let arguments = arguments(directory, query, connection.is_none());
        let mut command = match connection {
            Some(connection) => connection.command(&remote_command(&arguments)),
            None => {
                let mut command = processes::command("/usr/bin/grep");
                command.args(arguments);
                command
            }
        };
        // The server stops searching once its end of the input closes.
        let mut process = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let output = process.stdout.take().ok_or(FileError::Malformed)?;
        let process = Arc::new(Mutex::new(process));
        let lines = FoundLines { process: process.clone(), output: BufReader::new(output), found: 0 };
        Ok((Self { process }, lines))
    }
}

impl Drop for TextSearch {
    fn drop(&mut self) {
        // It is locked, or can't be ended, only when it is already ending.
        if let Ok(mut process) = self.process.try_lock() {
            let _ = process.kill();
        }
    }
}

pub struct FoundLines {
    process: Arc<Mutex<Child>>,
    output: BufReader<ChildStdout>,
    found: usize,
}

impl FoundLines {
    /// The next line, or `None` at the end. Blocks until there is one.
    pub fn next_line(&mut self) -> Result<Option<FoundLine>, FileError> {
        let mut line = Vec::new();
        loop {
            line.clear();
            if self.output.by_ref().take(READ_LIMIT).read_until(b'\n', &mut line)? == 0 {
                return self.end().map(|()| None);
            }
            if line.last() != Some(&b'\n') {
                self.output.skip_until(b'\n')?;
            }
            if let Some(found) = parse(&line) {
                self.found += 1;
                return Ok(Some(found));
            }
        }
    }

    fn end(&mut self) -> Result<(), FileError> {
        let mut process = self.process.lock().unwrap_or_else(PoisonError::into_inner);
        let mut problem = String::new();
        if let Some(errors) = &mut process.stderr {
            errors.take(2000).read_to_string(&mut problem)?;
        }
        // 1 means that nothing was found. Files that can't be read also count as an error, but say nothing.
        let has_failed = process.wait()?.code().is_some_and(|code| code > 1);
        match problem.trim() {
            problem if has_failed && self.found == 0 && !problem.is_empty() => {
                Err(FileError::Message(problem.lines().last().unwrap_or_default().into()))
            }
            _ => Ok(()),
        }
    }
}

fn arguments(directory: &str, query: &str, is_local: bool) -> Vec<String> {
    let options = ["--recursive", "--line-number", "--null", "--binary-files=without-match", "--fixed-strings"];
    let mut arguments: Vec<String> =
        options.into_iter().chain(["--no-messages", "--devices=skip", LINES_PER_FILE]).map(String::from).collect();
    // Capital letters are only typed when they matter.
    if !query.chars().any(char::is_uppercase) {
        arguments.push("--ignore-case".into());
    }
    arguments.extend(folders_to_skip(directory, is_local).into_iter().map(|name| format!("--exclude-dir={name}")));
    arguments.extend(["-e".into(), query.into(), "--".into(), directory.into()]);
    arguments
}

/// Encoded so that any login shell can pass it on.
fn remote_command(arguments: &[String]) -> String {
    let quoted: Vec<_> = arguments.iter().map(|argument| quoted(argument)).collect();
    let script = format!(
        "exec 3<&0\ngrep {} & search=$!\n(cat <&3 >/dev/null 2>&1; kill $search 2>/dev/null) >/dev/null 2>&1 &\n\
         wait $search",
        quoted.join(" ")
    );
    script::encoded(&script)
}

/// Reads "path, zero byte, number, colon, text".
fn parse(line: &[u8]) -> Option<FoundLine> {
    let line = String::from_utf8_lossy(line);
    let (path, rest) = line.split_once('\0')?;
    let (number, text) = rest.split_once(':')?;
    Some(FoundLine {
        path: path.into(),
        number: number.parse().ok()?,
        text: text.trim().chars().take(LINE_LIMIT).collect(),
    })
}
