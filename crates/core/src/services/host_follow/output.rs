use std::io::{self, IsTerminal, Write};

use crate::services::plain_text::is_hidden;

/// A longer line is shown in parts, so that a program that never ends one can’t fill the memory.
const LONGEST_LINE: usize = 64 * 1024;
/// For the names of the hosts. Red and yellow would look like problems.
const COLORS: [u8; 8] = [36, 35, 34, 32, 96, 95, 94, 92];

/// What one host prints, with its name in front of each line.
pub(super) struct Output {
    prefix: String,
    /// The start of a line that isn’t complete.
    rest: Vec<u8>,
}

impl Output {
    pub fn new(name: &str, place: usize) -> Self {
        let is_colored = io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        let prefix = match is_colored {
            true => format!("\x1b[{}m{name} |\x1b[0m ", COLORS[place % COLORS.len()]),
            false => format!("{name} | "),
        };
        Self { prefix, rest: Vec::new() }
    }

    /// Prints all lines that are complete by now.
    pub fn add(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.rest.extend_from_slice(bytes);
        let mut lines = String::new();
        let mut start = 0;
        while let Some(length) = self.rest[start..].iter().position(|byte| *byte == b'\n') {
            self.push_line(&self.rest[start..start + length], &mut lines);
            start += length + 1;
        }
        self.rest.drain(..start);
        if self.rest.len() > LONGEST_LINE {
            let is_boundary = |index: &usize| self.rest[*index] & 0xc0 != 0x80;
            let end = (LONGEST_LINE - 3..=LONGEST_LINE).rev().find(is_boundary).unwrap_or(LONGEST_LINE);
            let part: Vec<_> = self.rest.drain(..end).collect();
            self.push_line(&part, &mut lines);
        }
        print(&lines)
    }

    /// Prints what is left, and how it ended.
    pub fn finish(&mut self, note: &str) -> io::Result<()> {
        let mut lines = String::new();
        if !self.rest.is_empty() {
            self.push_line(&self.rest, &mut lines);
            self.rest.clear();
        }
        self.push_line(note.as_bytes(), &mut lines);
        print(&lines)
    }

    fn push_line(&self, line: &[u8], lines: &mut String) {
        lines.push_str(&self.prefix);
        lines.push_str(&cleaned(&String::from_utf8_lossy(line)));
        lines.push('\n');
    }
}

/// All of it at once and by one process, so lines of two hosts never mix.
fn print(lines: &str) -> io::Result<()> {
    let mut output = io::stdout().lock();
    output.write_all(lines.as_bytes())?;
    output.flush()
}

/// Keeps colors, but nothing with which a host could write over the lines of another one.
fn cleaned(line: &str) -> String {
    let line = line.trim_end_matches('\r');
    // What was drawn over isn’t worth a line.
    let line = line.rsplit('\r').next().unwrap_or(line);
    let mut text = String::with_capacity(line.len());
    let mut has_colors = false;
    let mut characters = line.chars();
    while let Some(character) = characters.next() {
        match character {
            '\u{1b}' => match characters.next() {
                Some('[') => {
                    let mut numbers = String::new();
                    let end = characters.find(|character| {
                        let is_end = ('\u{40}'..='\u{7e}').contains(character);
                        if !is_end {
                            numbers.push(*character);
                        }
                        is_end
                    });
                    if end == Some('m') && numbers.chars().all(|c| c.is_ascii_digit() || ";:".contains(c)) {
                        text.push_str(&format!("\x1b[{numbers}m"));
                        has_colors = true;
                    }
                }
                Some(']') => {
                    // It ends with a bell, or with an escape and a backslash.
                    if characters.find(|c| matches!(c, '\u{7}' | '\u{1b}')) == Some('\u{1b}') {
                        characters.next();
                    }
                }
                // Chooses a set of letters, which is the next one.
                Some('(' | ')' | '*' | '+' | '#') => {
                    characters.next();
                }
                _ => {}
            },
            character if is_hidden(character) => {}
            character => text.push(character),
        }
    }
    if has_colors {
        text.push_str("\x1b[0m");
    }
    text
}
