use std::ops::Range;
use std::time::Duration;

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use gpui_kit::base::input::{Copy, Paste, SelectAll};
use gpui_kit::*;
use thedott_core::services::{ProgramState, ProgramStatuses, risky_commands, shell_integration};

use super::super::emulator::{typed_command, typed_input};
use super::super::keys;
use super::{TerminalView, TerminalViewEvent};
use crate::prompt;

/// A key that the scripts in `core/shell` bind to emptying the line, also while vi commands are expected.
/// It is pressed twice, because a shell that has got an Escape takes the first one for a part of that, and types it.
const EMPTY_LINE: &str = "\x1b[7717~\x1b[7717~";

/// Agents take a Return that follows a paste at once for a part of it.
const PASTE_PAUSE: Duration = Duration::from_millis(400);

/// Makes sure that text can't press keys, such as Return.
pub(super) fn without_controls(text: &str) -> String {
    text.replace(char::is_control, " ")
}

/// Marks text as pasted.
fn bracketed(text: &str) -> String {
    format!("\x1b[200~{text}\x1b[201~")
}

impl TerminalView {
    /// Types text at the prompt, replacing what is there. It isn’t run, so the user can check it first.
    pub fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        self.write(format!("{EMPTY_LINE}{}", without_controls(text)), cx);
    }

    /// Runs a command at the prompt.
    pub fn run(&mut self, command: &str, cx: &mut Context<Self>) {
        self.write(format!("{EMPTY_LINE}{}\r", without_controls(command)), cx);
    }

    /// The command on screen that the shell still waits for. Return may have been pressed already, to choose what
    /// completes it.
    fn shown_command(&self) -> Option<String> {
        if !self.awaits_command || self.is_covered() {
            return None;
        }
        let term = self.emulator.as_ref()?.term.lock();
        // Not every shell tells when it runs a command, but then the cursor isn’t behind the command any more.
        let is_waiting = !self.has_submitted || typed_input(&term).is_some();
        is_waiting.then(|| typed_command(&term)).flatten()
    }

    /// Runs what has been typed, if it is still this command.
    pub fn submit(&mut self, command: &str, cx: &mut Context<Self>) {
        let is_shown = self.shown_command().as_deref() == Some(command);
        if is_shown || (self.awaits_command && self.typed == command) {
            self.write("\r", cx);
        }
    }

    /// The line that Return would send to the shell and why it is risky, if it is.
    fn risky_line(&self) -> Option<(String, &'static str)> {
        // The screen doesn’t show what was typed on a slow connection yet, and further lines of a command have no mark.
        let typed = (self.awaits_command && (self.awaits_echo || self.has_submitted)).then(|| self.typed.clone());
        let mut lines = [self.shown_command(), typed].into_iter().flatten();
        lines.find_map(|line| risky_commands::risk(&line).map(|risk| (line, risk)))
    }

    /// Remembers what is typed at the prompt, as far as it is plain typing.
    fn remember_typing(&mut self, bytes: &[u8]) {
        let bytes = match bytes.strip_prefix(EMPTY_LINE.as_bytes()) {
            Some(rest) => {
                self.typed.clear();
                rest
            }
            None => bytes,
        };
        let text = str::from_utf8(bytes).unwrap_or_default();
        let text = text.strip_prefix("\x1b[200~").and_then(|text| text.strip_suffix("\x1b[201~")).unwrap_or(text);
        if text == "\x7f" {
            self.typed.pop();
        } else if !self.awaits_command || text.contains(|c: char| c.is_control() && c != '\n') {
            self.typed.clear();
        } else {
            self.typed.push_str(text);
        }
    }

    /// Adds the paths of dropped files at the cursor, as a paste, so that programs can tell them from typing.
    pub fn insert_paths(&mut self, paths: impl IntoIterator<Item = String>, cx: &mut Context<Self>) {
        // A path with a line break in it could press Return.
        let paths = paths.into_iter().filter(|path| !path.contains(char::is_control));
        let text: String = paths.map(|path| shell_integration::quoted(&path) + " ").collect();
        if !text.is_empty() {
            self.write(if self.takes_pastes() { bracketed(&text) } else { text }, cx);
        }
    }

    /// Whether the program can tell pasted text from typing.
    fn takes_pastes(&self) -> bool {
        let emulator = self.emulator.as_ref();
        emulator.is_some_and(|emulator| emulator.term.lock().mode().contains(TermMode::BRACKETED_PASTE))
    }

    /// Adds text at the cursor as a paste, for a program that can tell it from typing.
    pub fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let text: String = text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
        // Otherwise each line would be sent on its own.
        self.write(if self.takes_pastes() { bracketed(&text) } else { without_controls(&text) }, cx);
    }

    /// Tells a program that asked for it whether the user is looking at it. Some agents only send notifications if not.
    pub fn report_focus(&mut self, has_focus: bool) {
        // A terminal that is out of sight isn’t drawn, which would end it otherwise.
        self.blinking = None;
        if let Some(emulator) = &self.emulator
            && emulator.term.lock().mode().contains(TermMode::FOCUS_IN_OUT)
        {
            emulator.write(if has_focus { "\x1b[I" } else { "\x1b[O" });
        }
    }

    /// Whether the user has begun to write something in the program in front.
    pub fn has_draft(&self) -> bool {
        self.draft != Some(0)
    }

    fn note_draft(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        // This is for the question. What was written before is still there after it.
        if self.program_status().is_some_and(|status| status.state == ProgramState::Blocked) {
            return;
        }
        let was_continued = std::mem::replace(&mut self.continues_line, bytes == b"\\");
        let had_draft = self.has_draft();
        self.draft = match bytes {
            b"\r" if was_continued => self.draft,
            // Return, Control-C and Control-U, the last two also as newer programs get them.
            b"\r" | [0x03] | [0x15] | b"\x1b[99;5u" | b"\x1b[117;5u" => Some(0),
            // Up, Down, Control-P and Control-N bring back an earlier message. So does what is pasted add to one.
            b"\x1b[A" | b"\x1b[B" | b"\x1bOA" | b"\x1bOB" | [0x10] | [0x0e] => None,
            pasted if pasted.starts_with(b"\x1b[200~") => None,
            // Backspace, also as newer programs get it.
            [0x7f] | b"\x1b[127u" => self.draft.map(|length| length.saturating_sub(1)),
            // Other keys do nothing without a draft, and could have done anything to one.
            typed if typed.starts_with(b"\x1b") || typed.iter().all(u8::is_ascii_control) => {
                self.draft.filter(|length| *length == 0)
            }
            typed => self.draft.map(|length| length + String::from_utf8_lossy(typed).chars().count()),
        };
        if had_draft && !self.has_draft() && bytes != b"\r" {
            cx.emit(TerminalViewEvent::DraftCleared);
        }
    }

    /// Writes a message to the agent in front and sends it.
    pub fn send_message(&mut self, message: &str, cx: &mut Context<Self>) {
        self.paste_text(message, cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PASTE_PAUSE).await;
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, cx| {
                // If the agent has ended, this would run the message in the shell, and it could answer a new question.
                let is_blocked = this.program_status().is_some_and(|status| status.state == ProgramState::Blocked);
                if this.running_command().is_some() && this.has_draft() && !is_blocked {
                    this.write("\r", cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn write(&mut self, bytes: impl Into<Vec<u8>>, cx: &mut Context<Self>) {
        let Some(emulator) = &self.emulator else { return };
        {
            let mut term = emulator.term.lock();
            term.selection = None;
            term.scroll_display(Scroll::Bottom);
        }
        let bytes = bytes.into();
        // Lines pasted in brackets only fill the prompt.
        let is_submitting = !bytes.starts_with(b"\x1b[200~") && bytes.iter().any(|byte| matches!(byte, b'\r' | b'\n'));
        self.has_submitted |= is_submitting;
        emulator.write(bytes.clone());
        self.remember_typing(&bytes);
        self.note_draft(&bytes, cx);
        if matches!(bytes.as_slice(), [0x1b] | [0x03] | b"\x1b[27u" | b"\x1b[99;5u") {
            cx.emit(TerminalViewEvent::Interrupted);
        }
        let is_blocked = self.program_status().is_some_and(|status| status.state == ProgramState::Blocked);
        if is_blocked && matches!(bytes.as_slice(), [b'\r' | b'!'..=b'~']) {
            cx.emit(TerminalViewEvent::Answered);
        }
        self.awaits_echo = true;
        self.blinking = None;
        self.update_statuses(ProgramStatuses::mark_seen, cx);
        cx.notify();
    }

    pub(super) fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Keys pressed in the find bar pass through here too, but aren't for the shell.
        if !self.focus.is_focused(window) {
            return;
        }
        if self.pick_with(&event.keystroke, cx) {
            return cx.stop_propagation();
        }
        let Some(emulator) = &self.emulator else { return };
        let keystroke = &event.keystroke;
        let mode = *emulator.term.lock().mode();
        if keystroke.modifiers.shift && !mode.contains(TermMode::ALT_SCREEN) {
            let scroll = match keystroke.key.as_str() {
                "pageup" => Some(Scroll::PageUp),
                "pagedown" => Some(Scroll::PageDown),
                _ => None,
            };
            if let Some(scroll) = scroll {
                emulator.term.lock().scroll_display(scroll);
                cx.stop_propagation();
                return cx.notify();
            }
        }
        if self.accept_suggestion(keystroke, cx) {
            return cx.stop_propagation();
        }
        let is_typing = !keystroke.modifiers.control && !keystroke.modifiers.platform;
        let held_text = keystroke.key_char.clone().filter(|_| event.is_held && is_typing);
        let types_letter = keys::types_letter(keystroke, cx.keyboard_layout().id());
        if let Some(bytes) = keys::bytes(keystroke, mode).filter(|_| !types_letter) {
            // Shells take Control-J for Return.
            if matches!(&bytes[..], b"\r" | b"\n")
                && let Some((command, risk)) = self.risky_line()
            {
                cx.emit(TerminalViewEvent::Risky { command, risk });
                return cx.stop_propagation();
            }
            self.write(bytes, cx);
            cx.stop_propagation();
        } else if let Some(text) = held_text {
            // The Mac offers accents for a held key instead of repeating it, but editors move with keys such as `j`.
            self.write(text, cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else { return };
        for entry in item.entries() {
            if let ClipboardEntry::ExternalPaths(paths) = entry {
                return cx.emit(TerminalViewEvent::PastedFiles(paths.paths().to_vec()));
            }
        }
        let Some(text) = item.text().filter(|text| !text.is_empty()) else {
            let image = item.into_entries().find_map(|entry| match entry {
                ClipboardEntry::Image(image) => Some(image),
                _ => None,
            });
            return image.into_iter().for_each(|image| cx.emit(TerminalViewEvent::PastedImage(image)));
        };
        let Some(emulator) = &self.emulator else { return };
        let is_bracketed = emulator.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        // Without control characters, pasted text can't press keys or pretend that the paste has ended.
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let text: String = text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
        if !is_bracketed && text.contains('\n') && self.running_command().is_none_or(risky_commands::opens_shell) {
            return self.confirm_paste(text, window, cx);
        }
        let text = if is_bracketed { bracketed(&text) } else { text.replace('\n', "\r") };
        self.write(text, cx);
    }

    /// Older shells run every pasted line at once, so ask before that happens.
    fn confirm_paste(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let count = text.trim_end().lines().count();
        let question =
            if count == 1 { "Paste and run this line?".into() } else { format!("Paste and run {count} lines?") };
        let mut preview: String = text.trim_end().lines().take(4).collect::<Vec<_>>().join("\n");
        if count > 4 || preview.chars().count() > 300 {
            preview = preview.chars().take(300).chain("\n…".chars()).collect();
        }
        let detail = format!("This shell runs each line as soon as it is pasted.\n\n{preview}");
        let answers = [PromptButton::ok("Paste"), PromptButton::cancel("Cancel")];
        let answer = window.prompt(PromptLevel::Info, &question, Some(&detail), &answers, cx);
        let place = (self.is_at_prompt(), self.is_prompt_on_server, self.running_command().map(String::from));
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            // Fails only if the terminal has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                // Something else may have started since the question, or the shell may be another one.
                let now = (this.is_at_prompt(), this.is_prompt_on_server, this.running_command().map(String::from));
                if now == place && !this.takes_pastes() {
                    this.write(text.replace('\n', "\r"), cx);
                } else {
                    let detail = "Something else is in the terminal now. Paste again to send it there.";
                    prompt::show_error("Nothing was pasted", detail, window, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_selection(cx);
    }

    pub fn selected_text(&self) -> Option<String> {
        self.emulator.as_ref()?.term.lock().selection_to_string().filter(|text| !text.is_empty())
    }

    pub(super) fn copy_selection(&self, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        let Some(emulator) = &self.emulator else { return };
        let mut term = emulator.term.lock();
        let start = GridPoint::new(term.topmost_line(), Column(0));
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(GridPoint::new(term.bottommost_line(), term.last_column()), Side::Right);
        term.selection = Some(selection);
        cx.notify();
    }
}

/// Lets the system's text input, such as accents and other languages, type into the terminal.
impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.composing.is_empty()).then(|| 0..self.composing.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.composing.clear();
        cx.notify();
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.composing.clear();
        self.write(text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composing = text.into();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.frame.as_ref().map(|frame| frame.cursor)
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}
