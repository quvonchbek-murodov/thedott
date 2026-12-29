use crate::services::plain_text::without_disguises;
use crate::services::program_status::{self, StatusReport};
use crate::services::shell_integration::after_key;
use crate::services::split_notifications::NotificationReader;
use crate::services::{terminal_capabilities, terminal_pictures};

/// What the shell reports through its integration script.
///
/// Prompts and output are marked with the common OSC 133 sequences. OSC 7717 is thedott.dev's own:
/// `<scope>;<event>;<key>;<value>`, where the scope is `local` for the shell on this Mac and `server` for one reached by
/// `ssh`. Without the key, a line in a log could say that a login has ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellEvent {
    Prompt {
        exit_status: Option<i32>,
    },
    Execute {
        command: String,
        /// Whether this is exactly what was run. Line breaks are replaced by spaces, and a shell that leaves
        /// a command out of its history reports the one before.
        is_exact: bool,
    },
    Directory(String),
    /// What an exported variable of the shell holds, which is nothing if it isn’t set. Programs are later run with
    /// it.
    Variable {
        name: String,
        value: String,
    },
    Open(String),
    /// The user typed `ssh`, which shares its login through the named socket.
    Login {
        socket_name: String,
        command: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    /// Output for the terminal to draw.
    Output(Vec<u8>),
    /// The next output is a prompt.
    PromptStart,
    /// The next output is what the user types.
    InputStart,
    /// The next output comes from the command.
    OutputStart,
    Event {
        event: ShellEvent,
        is_server: bool,
    },
    /// A program says what it is doing.
    Status(StatusReport),
    /// A program says how it can be brought back. Not checked yet.
    Resume(String),
    /// A program wants the user to read this.
    Notification(String),
    /// A program asks about the dark and the light look.
    Appearance(AppearanceRequest),
    /// About pictures, for a `PictureReader`.
    Picture(String),
    /// A program asks which terminal this is.
    Name,
    /// Goes back to a program that asked something.
    Answer(String),
    /// A program has put the terminal back to how it started. The output before this holds the request.
    Reset,
}

/// What programs ask about the dark and the light look, which the terminal library doesn’t know:
/// <https://contour-terminal.org/vt-extensions/color-palette-update-notifications/>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppearanceRequest {
    /// Which look the app has.
    Current,
    /// Whether changes can be followed.
    Support,
    /// Tell the program about each change, or no longer.
    Follow(bool),
}

const START: &[u8] = b"\x1b]";
/// Longer reports are not ours, so they go to the terminal unread.
const LIMIT: usize = 64 * 1024;
/// Of what is only a few words long.
const SHORT_LIMIT: usize = 4096;

/// How the reports begin that are taken out of the output.
const REPORTS: [&str; 7] = ["\x1b]133;", "\x1b]7717;", "\x1b]7501;", "\x1b]7577;", "\x1b]9;", "\x1b]99;", "\x1b]777;"];
/// Requests that the terminal library doesn’t know.
static REQUESTS: [(&[u8], Piece); 6] = [
    (b"\x1b[?996n", Piece::Appearance(AppearanceRequest::Current)),
    (b"\x1b[?2031$p", Piece::Appearance(AppearanceRequest::Support)),
    (b"\x1b[?2031h", Piece::Appearance(AppearanceRequest::Follow(true))),
    (b"\x1b[?2031l", Piece::Appearance(AppearanceRequest::Follow(false))),
    (b"\x1b[>q", Piece::Name),
    (b"\x1b[>0q", Piece::Name),
];
const RESET: &[u8] = b"\x1bc";
/// How programs in screen and tmux begin to name their window. Some do it everywhere.
const TITLE: &[u8] = b"\x1bk";
/// Notifications show a line or two.
const NOTIFICATION_LIMIT: usize = 300;

/// Takes the shell's reports out of the terminal's output, across reads that split them anywhere.
#[derive(Default)]
pub struct ShellScanner {
    held: Vec<u8>,
    notifications: NotificationReader,
    accepts_keyless: bool,
}

impl ShellScanner {
    /// `accepts_keyless` is for shells that were started by a version of the app before 0.9.7, and still run.
    pub fn new(accepts_keyless: bool) -> Self {
        Self { accepts_keyless, ..Self::default() }
    }

    pub fn accepts_keyless(&self) -> bool {
        self.accepts_keyless
    }

    /// The start of what may be a report, which is not in the output yet.
    pub fn held(&self) -> &[u8] {
        &self.held
    }

    pub fn scan(&mut self, bytes: &[u8]) -> Vec<Piece> {
        let mut pieces = Vec::new();
        let mut output = Vec::with_capacity(bytes.len());
        let mut rest = bytes;
        while !rest.is_empty() {
            if self.held.is_empty() {
                let text = rest.iter().position(|byte| *byte == START[0]).unwrap_or(rest.len());
                output.extend_from_slice(&rest[..text]);
                rest = &rest[text..];
            }
            let Some((&byte, next)) = rest.split_first() else { break };
            let before = std::mem::replace(&mut rest, next);
            self.held.push(byte);
            match self.state() {
                State::Partial => {}
                State::Request(request) => {
                    self.held.clear();
                    if !output.is_empty() {
                        pieces.push(Piece::Output(std::mem::take(&mut output)));
                    }
                    pieces.push(request);
                }
                State::Other => {
                    // An escape may directly follow one that turned out not to be ours.
                    let restarts = self.held.len() > 1 && byte == START[0];
                    let is_reset = self.held == RESET;
                    output.append(&mut self.held);
                    if is_reset {
                        pieces.push(Piece::Output(std::mem::take(&mut output)));
                        pieces.push(Piece::Reset);
                    }
                    if restarts {
                        output.pop();
                        self.held.push(byte);
                    }
                }
                State::Broken => {
                    // The escape begins another sequence, which may be one of ours.
                    self.held.truncate(self.held.len() - 2);
                    output.append(&mut self.held);
                    self.held.push(START[0]);
                    rest = before;
                }
                State::Complete(end) if self.held.starts_with(TITLE) => {
                    // The terminal library would show it as text, but knows another way to say the same.
                    output.extend_from_slice(b"\x1b]2;");
                    output.extend_from_slice(&self.held[TITLE.len()..end]);
                    output.push(b'\x07');
                    self.held.clear();
                }
                State::Complete(end) => {
                    let is_picture = terminal_pictures::REPORTS.iter().any(|it| self.held.starts_with(it.as_bytes()));
                    let start = if is_picture { 1 } else { START.len() };
                    let report = String::from_utf8_lossy(&self.held[start..end]).into_owned();
                    let is_question = self.held.starts_with(terminal_capabilities::QUESTION);
                    self.held.clear();
                    let piece = match () {
                        _ if is_picture => Some(Piece::Picture(report)),
                        _ if is_question => Some(Piece::Answer(terminal_capabilities::answer(&report[2..]))),
                        _ => match report.strip_prefix("99;") {
                            Some(part) => self.notifications.read(part),
                            None => parse(&report, self.accepts_keyless),
                        },
                    };
                    if matches!(piece, Some(Piece::Event { event: ShellEvent::Prompt { .. }, .. })) {
                        // Whatever a program has begun, nobody finishes it any more.
                        self.notifications = NotificationReader::default();
                    }
                    if let Some(piece) = piece {
                        if !output.is_empty() {
                            pieces.push(Piece::Output(std::mem::take(&mut output)));
                        }
                        pieces.push(piece);
                    }
                }
            }
        }
        if !output.is_empty() {
            pieces.push(Piece::Output(output));
        }
        pieces
    }

    fn state(&self) -> State {
        let held = &self.held;
        match held.get(1) {
            None => return State::Partial,
            // Most sequences are about colors and the cursor, and there can be millions of them.
            Some(b'[') if held.get(2).is_some_and(|byte| !matches!(byte, b'?' | b'>')) => return State::Other,
            Some(b'[') => {
                return match REQUESTS.iter().find(|(sequence, _)| sequence.starts_with(held)) {
                    Some((sequence, request)) if held.len() == sequence.len() => State::Request(request.clone()),
                    Some(_) => State::Partial,
                    None => State::Other,
                };
            }
            Some(b']' | b'_') => {}
            Some(b'k') => return short_state(held),
            Some(_) if begins(held, terminal_capabilities::QUESTION) => return short_state(held),
            Some(_) => return State::Other,
        }
        let begins = |prefix: &&str| begins(held, prefix.as_bytes());
        let limit = match () {
            _ if terminal_pictures::REPORTS.iter().any(begins) => terminal_pictures::LIMIT,
            _ if REPORTS.iter().any(begins) => LIMIT,
            _ => return State::Other,
        };
        if held.len() > limit {
            return State::Other;
        }
        if held.ends_with(b"\x07") {
            State::Complete(held.len() - 1)
        } else if held.len() > START.len() && held.ends_with(b"\x1b\\") {
            State::Complete(held.len() - 2)
        } else if held.len() > START.len() + 1 && held[held.len() - 2] == START[0] {
            // Such as after Control-C while a picture was sent. What follows has to show.
            State::Broken
        } else {
            State::Partial
        }
    }
}

/// Whether this is the start of something with this prefix, or already more than the prefix.
fn begins(held: &[u8], prefix: &[u8]) -> bool {
    let shared = held.len().min(prefix.len());
    held[..shared] == prefix[..shared]
}

/// The state of a sequence that holds a few words in one line. Anything else in it means that its end is missing, and
/// what follows has to show.
fn short_state(held: &[u8]) -> State {
    match held {
        [_, _, .., b'\x1b', b'\\'] => State::Complete(held.len() - 2),
        [_, _, .., b'\x1b', _] => State::Broken,
        [_, b'k', .., b'\x07'] => State::Complete(held.len() - 1),
        [_, .., last] if last.is_ascii_control() && *last != START[0] => State::Other,
        _ if held.len() > SHORT_LIMIT => State::Other,
        _ => State::Partial,
    }
}

enum State {
    Partial,
    Other,
    /// Another sequence begins with the last two bytes, before this one has ended.
    Broken,
    Request(Piece),
    /// The report ends before this index.
    Complete(usize),
}

fn parse(report: &str, accepts_keyless: bool) -> Option<Piece> {
    let (code, rest) = report.split_once(';')?;
    match code {
        "133" => {
            return match rest.split(';').next()? {
                "A" => Some(Piece::PromptStart),
                "B" => Some(Piece::InputStart),
                "C" => Some(Piece::OutputStart),
                _ => None,
            };
        }
        "7501" => return program_status::parse(rest).map(Piece::Status),
        "7577" => return Some(Piece::Resume(rest.into())),
        "9" => {
            return match rest.split_once(';') {
                Some(("4", progress)) => program_status::parse_progress(progress).map(Piece::Status),
                // Other numbers stand for requests of one terminal on Windows.
                Some((number, _)) if number.parse::<u8>().is_ok() => None,
                _ => notification(rest),
            };
        }
        "777" => {
            let (title, body) = rest.strip_prefix("notify;")?.split_once(';')?;
            return notification(if body.is_empty() { title } else { body });
        }
        _ => {}
    }
    let mut parts = rest.splitn(3, ';');
    let (scope, name, value) = (parts.next()?, parts.next()?, parts.next()?);
    // The scripts send none. Any program can print a report, and its text may later be typed at the prompt.
    let value = value.replace(char::is_control, " ");
    let value = match after_key(&value, scope == "server") {
        Some(value) => value.to_string(),
        None if accepts_keyless && name != "variable" => value,
        None => return None,
    };
    let event = match name {
        "prompt" => ShellEvent::Prompt { exit_status: value.parse().ok() },
        "exec" | "exec-inexact" => ShellEvent::Execute { command: value, is_exact: name == "exec" },
        "cwd" => ShellEvent::Directory(value),
        "variable" => {
            let (name, value) = value.split_once('=')?;
            ShellEvent::Variable { name: name.into(), value: value.into() }
        }
        "open" => ShellEvent::Open(value),
        "ssh" => {
            let (socket_name, command) = value.split_once(';')?;
            ShellEvent::Login { socket_name: socket_name.into(), command: command.into() }
        }
        _ => return None,
    };
    Some(Piece::Event { event, is_server: scope == "server" })
}

pub(super) fn notification(text: &str) -> Option<Piece> {
    let text: String = without_disguises(text).trim().chars().take(NOTIFICATION_LIMIT).collect();
    (!text.is_empty()).then_some(Piece::Notification(text))
}
