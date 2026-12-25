use std::ffi::c_void;

use base64::Engine;
use base64::alphabet::STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::services::plain_text::without_disguises;
use crate::services::shell_integration::{go_to, quoted};

/// Holds the secret that programs prove their reports with, so that a file or a server can’t make any.
pub const TOKEN_VARIABLE: &str = "OSC7577_TOKEN";

/// How far the time of a report may be from now, in seconds. An older one may have been recorded and sent again.
const TIME_WINDOW: u64 = 60;
/// Far more than a command takes.
const LONGEST_REPORT: usize = 16 * 1024;
const HASH_LENGTH: usize = 32;
const KEYS: [&str; 6] = ["pid", "time", "argv", "cwd", "clear", "need"];
/// With or without the padding.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

unsafe extern "C" {
    /// Part of macOS, so that no library is needed for it.
    fn CC_SHA256(data: *const c_void, length: u32, hash: *mut u8) -> *mut u8;
}

/// How a program says it can be brought back after a restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeCommand {
    pub process: i32,
    pub arguments: Vec<String>,
    pub directory: Option<String>,
}

impl ResumeCommand {
    /// Whether the program was started with this process, which is in front in the terminal.
    pub fn is_part_of(&self, front: i32) -> bool {
        // SAFETY: This only asks the system about a number.
        unsafe { libc::getpgid(self.process) == front }
    }

    /// For the prompt of a shell in this folder.
    pub fn text(&self, directory: Option<&str>) -> String {
        let is_plain = |text: &str| {
            text.starts_with(|c: char| c.is_ascii_alphanumeric() || "/-".contains(c))
                && text.chars().all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
        };
        let word = |text: &String| if is_plain(text) { text.clone() } else { quoted(text) };
        let command = self.arguments.iter().map(word).collect::<Vec<_>>().join(" ");
        match self.directory.as_deref().filter(|own| Some(*own) != directory) {
            Some(own) => format!("{} && {command}", go_to(own)),
            None => command,
        }
    }
}

/// What the programs in one terminal report with OSC 7577, the Program Resume Protocol:
/// <https://www.superlogical.com/rex/docs/build/program-resume>. The last report counts.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ResumeReports {
    /// Without one, nothing is believed.
    token: Option<String>,
    command: Option<ResumeCommand>,
    /// The process and the time of the last report.
    last: Option<(i32, u64)>,
}

/// A secret for one start of a terminal.
pub fn new_token() -> String {
    Uuid::new_v4().simple().to_string()
}

impl ResumeReports {
    pub fn new(token: Option<String>) -> Self {
        Self { token, ..Self::default() }
    }

    /// Whether this is about the terminal with this secret.
    pub fn knows(&self, token: &str) -> bool {
        self.token.as_deref() == Some(token)
    }

    /// The command of the program that reported last. It is only worth something while that still runs.
    pub fn command(&self) -> Option<&ResumeCommand> {
        self.command.as_ref()
    }

    /// Takes the part of a report after `7577;`. `now` is in seconds since 1970.
    pub fn apply(&mut self, report: &str, now: u64) {
        let Some(token) = self.token.as_ref().filter(|_| report.len() <= LONGEST_REPORT) else { return };
        let Some((body, hash)) = report.rsplit_once(":mac=") else { return };
        if hash != sha256(&format!("{body}:{token}")) {
            return;
        }
        let first = |key: &str| body.split(':').find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='));
        let Some(time) = first("time").and_then(|time| time.parse().ok()) else { return };
        let Some(process) = first("pid").and_then(|process| process.parse().ok()) else { return };
        let is_late = self.last.is_some_and(|(last, at)| last == process && time < at);
        if now.abs_diff(time) > TIME_WINDOW || is_late || process <= 0 {
            return;
        }
        match parse(body, process) {
            Some(command) => {
                self.last = Some((process, time));
                match command {
                    Some(command) => self.command = Some(command),
                    None => self.forget(process),
                }
            }
            // The program can’t be brought back as it said before.
            None => self.forget(process),
        }
    }

    fn forget(&mut self, process: i32) {
        self.command.take_if(|command| command.process == process);
    }
}

/// `None` if the report breaks the rules, and `Some(None)` if the program is not to be brought back.
fn parse(body: &str, process: i32) -> Option<Option<ResumeCommand>> {
    let mut seen: Vec<&str> = Vec::new();
    let (mut arguments, mut directory, mut is_clear) = (None, None, false);
    for pair in body.split(':') {
        let (key, value) = pair.split_once('=')?;
        let is_allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"_.,+/=-".contains(&byte);
        let is_key = !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_lowercase());
        if !is_key || seen.contains(&key) || !value.bytes().all(is_allowed) {
            return None;
        }
        seen.push(key);
        match key {
            "argv" => arguments = Some(value.split(',').map(decode).collect::<Option<Vec<_>>>()?),
            "cwd" => directory = Some(decode(value).filter(|directory| directory.starts_with('/'))?),
            "clear" if value == "1" => is_clear = true,
            "clear" => return None,
            "need" if !value.split(',').all(|key| KEYS.contains(&key)) => return None,
            _ => {}
        }
    }
    match arguments {
        None => is_clear.then_some(None),
        Some(arguments) => {
            let program = arguments.first()?;
            let is_name = !program.is_empty() && !program.starts_with('-') && !program.contains(['/', '\\']);
            let is_valid = !is_clear && (is_name || program.starts_with('/'));
            is_valid.then_some(Some(ResumeCommand { process, arguments, directory }))
        }
    }
}

/// The user reads the command before running it, so nothing in it may look like something else.
fn decode(value: &str) -> Option<String> {
    let text = String::from_utf8(BASE64.decode(value).ok()?).ok()?;
    (without_disguises(&text) == text).then_some(text)
}

fn sha256(text: &str) -> String {
    let mut hash = [0; HASH_LENGTH];
    // SAFETY: The text is as long as said, reports are limited in length, and the hash has the space it needs.
    unsafe { CC_SHA256(text.as_ptr().cast(), text.len() as u32, hash.as_mut_ptr()) };
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}
