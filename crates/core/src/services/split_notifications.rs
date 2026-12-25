use std::collections::VecDeque;

use base64::Engine;

use crate::services::shell_events::{Piece, notification};
use crate::services::terminal_pictures::BASE64;

/// How many notifications a program may leave unfinished.
const LARGEST_COUNT: usize = 16;
/// Of a title or a text, in bytes. Only the start of them is shown.
const LIMIT: usize = 4096;
const LONGEST_NAME: usize = 100;

/// Puts notifications together that come in parts, as programs for kitty print them:
/// <https://sw.kovidgoyal.net/kitty/desktop-notifications/>
#[derive(Default)]
pub(super) struct NotificationReader {
    /// By the names that programs give them, the oldest first.
    unfinished: VecDeque<(String, Unfinished)>,
}

#[derive(Default)]
struct Unfinished {
    title: Text,
    body: Text,
}

#[derive(Default)]
struct Text {
    bytes: Vec<u8>,
    /// Base64 whose group of four isn’t complete, because it may be cut anywhere.
    encoded: Vec<u8>,
}

impl NotificationReader {
    /// Reads one part: keys with values, and what they are about.
    pub fn read(&mut self, report: &str) -> Option<Piece> {
        let (keys, contents) = report.split_once(';')?;
        let value = |key: &str| keys.split(':').find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='));
        // The name goes back to the program, so nothing in it may press keys.
        let is_plain = |c: &char| c.is_ascii_alphanumeric() || "_-+.".contains(*c);
        let name: String = value("i").unwrap_or_default().chars().filter(is_plain).take(LONGEST_NAME).collect();
        let kind = value("p").unwrap_or("title");
        match kind {
            "?" => {
                let name = if name.is_empty() { "0" } else { &name };
                // A click shows the terminal. Buttons, icons, sounds and reports of clicks aren’t there.
                let abilities = "a=focus:o=always:p=title,body,?";
                return Some(Piece::Answer(format!("\x1b]99;i={name}:p=?;{abilities}\x1b\\")));
            }
            // About one that is shown already, which nobody can tell.
            "close" | "alive" => return None,
            _ => {}
        }
        let known = self.unfinished.iter().position(|(known, _)| *known == name);
        let mut parts =
            known.and_then(|index| self.unfinished.remove(index)).map(|(_, parts)| parts).unwrap_or_default();
        let is_encoded = value("e") == Some("1");
        match kind {
            "title" => parts.title.add(contents, is_encoded),
            "body" => parts.body.add(contents, is_encoded),
            _ => {}
        }
        if value("d") == Some("0") {
            if self.unfinished.len() >= LARGEST_COUNT {
                self.unfinished.pop_front();
            }
            self.unfinished.push_back((name, parts));
            return None;
        }
        let (title, body) = (parts.title.finish(), parts.body.finish());
        let is_both = !title.trim().is_empty() && !body.trim().is_empty();
        notification(&if is_both { format!("{}: {body}", title.trim()) } else { title + &body })
    }
}

impl Text {
    fn add(&mut self, contents: &str, is_encoded: bool) {
        if !is_encoded {
            self.decode_rest();
            self.push(contents.as_bytes());
            return;
        }
        // Each part may have been encoded on its own, so there can be padding in the middle.
        for byte in contents.bytes().filter(|byte| !byte.is_ascii_whitespace()) {
            self.encoded.push(byte);
            if self.encoded.len() == 4 {
                self.decode_rest();
            }
        }
    }

    /// Leaves out what isn’t base64.
    fn decode_rest(&mut self) {
        if let Ok(bytes) = BASE64.decode(std::mem::take(&mut self.encoded)) {
            self.push(&bytes);
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let free = LIMIT - self.bytes.len();
        self.bytes.extend_from_slice(&bytes[..bytes.len().min(free)]);
    }

    fn finish(mut self) -> String {
        self.decode_rest();
        // A text may have several lines, and is shown in one.
        String::from_utf8_lossy(&self.bytes).replace(char::is_control, " ")
    }
}
