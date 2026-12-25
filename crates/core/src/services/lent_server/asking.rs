//! Lets the program that runs an agent’s command ask the user in the app, and waits for the answer.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;

use super::{LentRights, LentServer};
use crate::services::app_requests::{self, Message};
use crate::services::plain_text::without_disguises;

const YES: u8 = b'y';
const NO: u8 = b'n';
/// Nobody could read more before answering.
pub(super) const LONGEST_QUESTION: usize = 4000;

/// A command that waits until the user allows it.
pub struct Question {
    pub number: u64,
    /// The name of the server.
    pub server: String,
    pub command: String,
    connection: UnixStream,
}

impl Question {
    /// `None` if the user isn’t to be asked about this.
    pub(crate) fn new(number: u64, id: &str, command: String, connection: UnixStream) -> Option<Self> {
        // What the user is told comes from what was lent, and not from who asks.
        let server = LentServer::find(id).filter(|server| server.rights == LentRights::Ask)?;
        is_readable(&command).then_some(Self { number, server: server.name, command, connection })
    }

    pub fn answer(self, is_allowed: bool) {
        // Fails only if the agent has stopped waiting.
        let _ = (&self.connection).write_all(&[if is_allowed { YES } else { NO }]);
        let _ = self.connection.shutdown(Shutdown::Both);
    }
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
    let message = Message::Question { id: id.into(), command: command.into() };
    let answer = || -> io::Result<u8> {
        let mut answer = [0];
        app_requests::send(&message)?.read_exact(&mut answer)?;
        Ok(answer[0])
    };
    match answer() {
        Ok(YES) => Answer::Yes,
        Ok(_) => Answer::No,
        Err(_) => Answer::Nobody,
    }
}
