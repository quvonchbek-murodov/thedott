use std::borrow::Cow;
use std::sync::Arc;

use futures::lock::Mutex;
use gpui_kit::component::input::{EditorState, InputEvent, Position, RopeExt};
use gpui_kit::component::text::TextViewState;
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::FileInfo;
use thedott_core::models::file_item::file_name;
use thedott_core::services::config_syntax::{self, SyntaxProblem};
use thedott_core::services::file_to_edit::FileToEdit;
use thedott_core::services::service_settings::{self, NextStep};
use thedott_core::services::{FileError, FileService, runbook, shell_integration, unsaved_changes};

use super::language;
use crate::saved_state::Draft;
use crate::{prompt, ui};

/// How many lines to keep in sight above and below the cursor.
const LINES_AROUND: usize = 5;
/// Longer texts take too long to lay out for reading.
const MAX_READABLE: usize = 256 * 1024;
/// Longer unsaved text isn’t kept for the next start, because it is written every few seconds while it changes.
const LONGEST_DRAFT: usize = 1024 * 1024;

/// An open file: text with the editor that changes it, or a picture.
pub struct Document {
    pub path: String,
    /// The server the file is on, or `None` for this Mac.
    pub server: Option<String>,
    pub info: FileInfo,
    pub editor: Entity<EditorState>,
    pub language_name: &'static str,
    /// Shown instead of the editor.
    pub picture: Option<Arc<Image>>,
    /// How the program that this file belongs to can be told of the saved version.
    pub next_step: Option<NextStep>,
    /// Programs that go on when the file is closed.
    pub waiting: Vec<FileToEdit>,
    /// What a save would change, shown instead of the editor.
    pub changes: Option<Entity<EditorState>>,
    /// Shown instead of the editor.
    pub reading: Option<Reading>,
    /// Checks the text before it is shown for reading.
    checking: Option<Task<()>>,
    /// The text as it is in the file.
    saved_text: SharedString,
    /// Another program has deleted the file, so this may be the only copy.
    pub is_deleted: bool,
    /// The text was typed before a newer version of the file was opened.
    is_outdated: bool,
    is_latin1: bool,
    /// Its lines end as on Windows. The editor doesn’t type that.
    has_crlf: bool,
    /// One save at a time, or the second would take the file that the first has just written for a newer version.
    pub saving: Arc<Mutex<()>>,
    /// Counts changes, to notice typing that happens while a save is running.
    revision: usize,
    saved_revision: usize,
    /// The one that the user doesn’t want to save, while a terminal is being closed.
    discarded_revision: Option<usize>,
    /// The user has asked to close it, and nothing can be seen until it is saved.
    pub(super) is_closing: bool,
}

/// A text to read rather than change.
#[derive(Clone)]
pub struct Reading {
    pub text: SharedString,
    pub view: Entity<TextViewState>,
}

/// The contents to write to a file.
pub struct Unsaved {
    pub contents: Vec<u8>,
    /// What the file held when it was opened or last saved. `None` if that isn’t what the text was made from.
    opened: Option<Vec<u8>>,
    /// The same as text.
    opened_text: Option<SharedString>,
    text: SharedString,
    revision: usize,
}

impl Unsaved {
    /// Whether nobody else has changed a file with these contents. Its time also changes when a save was cut off after
    /// the last byte, or when a branch is switched there and back.
    pub fn is_unchanged(&self, current: &[u8]) -> bool {
        self.opened.as_deref() == Some(current) || current == self.contents
    }

    /// A newer version of the file with the unsaved changes in it, if they are in different places than what is new.
    pub fn merged_into(&self, newer: &[u8]) -> Option<String> {
        let newer = decoded(newer.to_vec()).0;
        // Which lines end in which way would be forgotten.
        if newer.contains("\r\n") && !has_crlf(&newer) {
            return None;
        }
        // Lines typed in the editor end differently than the others.
        let unified = |text: &str| text.replace("\r\n", "\n");
        let merged =
            unsaved_changes::merged(&unified(self.opened_text.as_ref()?), &unified(&self.text), &unified(&newer))?;
        Some(if has_crlf(&newer) { merged.replace('\n', "\r\n") } else { merged })
    }
}

impl Document {
    pub fn new(
        path: String,
        server: Option<String>,
        contents: Vec<u8>,
        info: FileInfo,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, FileError> {
        let (contents, picture) = match picture_format(&path) {
            Some(format) => (Vec::new(), Some(Arc::new(Image::from_bytes(format, contents)))),
            None => (contents, None),
        };
        if !Self::is_text(&contents) {
            let mut message = String::from("This isn’t a text file, so it can’t be opened in the editor.");
            if shell_integration::decompressor(&path).is_some() {
                message += " To read the end of a compressed log, right-click it and choose “Show end in terminal”.";
            }
            return Err(FileError::Message(message));
        }
        let (text, is_latin1) = decoded(contents);
        let has_crlf = has_crlf(&text);
        let text = SharedString::from(text);
        let (language, language_name) = match picture {
            Some(_) => ("text", "Picture"),
            None => language::detect(&path, &text),
        };
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .soft_wrap(language == "markdown")
                .cursor_surrounding_lines(Some(LINES_AROUND))
                .default_value(text.clone())
        });
        Ok(cx.new(|cx| {
            cx.subscribe(&editor, |this: &mut Self, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.revision += 1;
                    cx.notify();
                }
            })
            .detach();
            // The status line shows where the cursor is.
            cx.observe(&editor, |_, _, cx| cx.notify()).detach();
            Self {
                path,
                server,
                info,
                editor,
                language_name,
                picture,
                next_step: None,
                waiting: Vec::new(),
                changes: None,
                reading: None,
                checking: None,
                saved_text: text,
                is_deleted: false,
                is_outdated: false,
                is_latin1,
                has_crlf,
                saving: Arc::default(),
                revision: 0,
                saved_revision: 0,
                discarded_revision: None,
                is_closing: false,
            }
        }))
    }

    pub fn name(&self) -> &str {
        file_name(&self.path)
    }

    pub fn is_text(contents: &[u8]) -> bool {
        !contents[..contents.len().min(8192)].contains(&0)
    }

    pub fn location(&self) -> String {
        match &self.server {
            Some(server) => format!("{server}:{}", self.path),
            None => self.path.clone(),
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    /// What the user has typed and not saved, to have it again after a crash or a restart of the Mac.
    pub fn draft(&self, cx: &App) -> Option<Draft> {
        let editor = self.editor.read(cx);
        // Programs such as `kubectl edit secret` have files changed that must not stay anywhere.
        let is_kept = self.is_dirty() && self.waiting.is_empty() && editor.text().len() <= LONGEST_DRAFT;
        is_kept.then(|| Draft {
            text: editor.value(),
            info: self.info,
            is_latin1: self.is_latin1,
            has_crlf: self.has_crlf,
        })
    }

    pub fn restore(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        if self.picture.is_some() || draft.text == self.saved_text {
            return;
        }
        // The file is gone or can’t be read, so it doesn’t say how it was written.
        if self.saved_text.is_empty() {
            (self.is_latin1, self.has_crlf) = (draft.is_latin1, draft.has_crlf);
        }
        // Saving asks first then.
        self.is_outdated = self.info != draft.info;
        self.info = draft.info;
        self.editor.update(cx, |editor, cx| editor.set_value(draft.text, window, cx));
        self.revision += 1;
        cx.notify();
    }

    /// Whether the user has to say what becomes of the changes before the file is closed.
    pub fn is_saving(&self) -> bool {
        self.saving.try_lock().is_none()
    }

    pub fn is_undecided(&self) -> bool {
        self.is_dirty() && self.discarded_revision != Some(self.revision)
    }

    pub fn discard(&mut self) {
        self.discarded_revision = Some(self.revision);
    }

    pub fn forget_decision(&mut self) {
        self.discarded_revision = None;
    }

    pub fn unsaved(&self, cx: &App) -> Result<Unsaved, FileError> {
        let text = self.editor.read(cx).value();
        let contents = self.encoded(&text)?;
        let opened = if self.is_outdated { None } else { Some(self.encoded(&self.saved_text)?) };
        let opened_text = opened.is_some().then(|| self.saved_text.clone());
        Ok(Unsaved { contents, opened, opened_text, text, revision: self.revision })
    }

    fn encoded(&self, text: &str) -> Result<Vec<u8>, FileError> {
        let text =
            if self.has_crlf { Cow::from(text.replace("\r\n", "\n").replace('\n', "\r\n")) } else { Cow::from(text) };
        if !self.is_latin1 {
            return Ok(text.as_bytes().to_vec());
        }
        text.chars().map(|character| u8::try_from(character as u32)).collect::<Result<_, _>>().map_err(|_| {
            FileError::Message(
                "This file uses the Latin-1 encoding, which can’t store some of the characters you typed.".into(),
            )
        })
    }

    /// Looks for a mistake that a save would bring into the file.
    pub fn new_problem(&self, unsaved: &Unsaved, cx: &App) -> Task<Option<SyntaxProblem>> {
        let (path, saved, text) = (self.path.clone(), self.saved_text.clone(), unsaved.text.clone());
        cx.background_executor().spawn(async move { config_syntax::new_problem(&path, &saved, &text) })
    }

    pub fn mark_saved(&mut self, saved: Unsaved, info: FileInfo, window: &mut Window, cx: &mut Context<Self>) {
        self.info = info;
        self.next_step = None;
        self.is_deleted = false;
        self.saved_text = saved.text;
        self.is_outdated = false;
        self.saved_revision = saved.revision;
        self.hide_changes(window, cx);
        cx.notify();
    }

    /// Finds out what usually comes after saving this file. That takes a moment on a server.
    pub fn look_for_next_step(&mut self, files: Arc<dyn FileService>, user: Option<String>, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let looking = cx.background_executor().spawn({
            let path = path.clone();
            async move { service_settings::next_step(&path, user.as_deref(), &*files) }
        });
        cx.spawn(async move |this, cx| {
            let next_step = looking.await;
            // Fails only if the file has been closed.
            let _ = this.update(cx, |this, cx| {
                // It may have been renamed in the meantime.
                if this.path == path {
                    this.next_step = next_step;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn can_be_read(&self, cx: &App) -> bool {
        self.language_name == "Markdown" && self.editor.read(cx).text().len() <= MAX_READABLE
    }

    pub fn is_checking(&self) -> bool {
        self.checking.is_some()
    }

    pub fn toggle_reading(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.reading.is_some() {
            self.stop_reading();
        } else {
            self.read(self.editor.read(cx).value(), window, cx);
        }
        // The button may have taken the keyboard.
        self.editor.update(cx, |editor, cx| editor.focus(window, cx));
        cx.notify();
    }

    fn read(&mut self, text: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let revision = self.revision;
        self.checking = Some(cx.spawn_in(window, async move |this, cx| {
            let checked = text.to_string();
            let can_be_shown = cx.background_executor().spawn(async move { runbook::can_be_laid_out(checked) }).await;
            // Fails only if the window or the file has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                this.checking = None;
                if !can_be_shown {
                    this.reading = None;
                    let title = format!("“{}” can’t be shown for reading", this.name());
                    prompt::show_error(&title, "Its text is nested too deeply.", window, cx);
                } else if this.revision == revision {
                    let shown = this.reading.take().map(|reading| reading.view);
                    let view = shown.unwrap_or_else(|| cx.new(|cx| TextViewState::markdown("", cx)));
                    this.changes = None;
                    this.reading = Some(Reading { text, view });
                }
                cx.notify();
            });
        }));
    }

    fn stop_reading(&mut self) {
        self.reading = None;
        self.checking = None;
    }

    pub fn toggle_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_reading();
        if self.changes.take().is_none() {
            let changes = unsaved_changes::list(&self.saved_text, &self.editor.read(cx).value());
            self.changes = Some(ui::changes_view(changes, window, cx));
        }
        // The button may have taken the keyboard.
        self.editor.update(cx, |editor, cx| editor.focus(window, cx));
        cx.notify();
    }

    /// Shows what a save would change in the version that is in the file now.
    pub fn compare_with(&mut self, newer: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_reading();
        let (newer, mine) = (decoded(newer).0, self.editor.read(cx).value());
        let changes = unsaved_changes::between(&newer, &mine, "In the file now", "Not saved yet");
        self.changes = Some(ui::changes_view(changes, window, cx));
        cx.notify();
    }

    /// Goes on with the newer version of the file and the unsaved changes in it, and shows what a save would change.
    pub fn keep_both(&mut self, newer: Vec<u8>, info: FileInfo, window: &mut Window, cx: &mut Context<Self>) {
        // Something may have been typed since this was offered.
        let merged = self.unsaved(cx).ok().and_then(|unsaved| unsaved.merged_into(&newer));
        let Some(merged) = merged else { return self.compare_with(newer, window, cx) };
        let cursor = self.editor.read(cx).cursor_position();
        self.reload(newer, info, window, cx);
        self.set_text(merged.into(), window, cx);
        // Its line may be shorter in the newer version.
        self.editor.update(cx, |editor, cx| editor.set_cursor_position(cursor, window, cx));
        self.toggle_changes(window, cx);
    }

    fn hide_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The keyboard would be left without a place otherwise.
        if self.changes.take().is_some_and(|changes| changes.focus_handle(cx).is_focused(window)) {
            self.editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    /// Shows what another program has written to the file, without moving the view or taking the keyboard.
    pub fn reload(&mut self, contents: Vec<u8>, info: FileInfo, window: &mut Window, cx: &mut Context<Self>) {
        self.info = info;
        if let Some(picture) = &mut self.picture {
            // The decoded old one would stay in memory otherwise.
            picture.clone().remove_asset(cx);
            *picture = Arc::new(Image::from_bytes(picture.format(), contents));
        } else {
            let (text, is_latin1) = decoded(contents);
            self.has_crlf = has_crlf(&text);
            let text = SharedString::from(text);
            self.is_latin1 = is_latin1;
            self.saved_text = text.clone();
            self.is_outdated = false;
            self.changes = None;
            if self.reading.is_none() || text.len() > MAX_READABLE {
                self.stop_reading();
            } else {
                self.read(text.clone(), window, cx);
            }
            self.set_text(text, window, cx);
        }
        cx.notify();
    }

    fn set_text(&self, text: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let focused = window.focused(cx);
        self.editor.update(cx, |editor, cx| {
            let (cursor, offset) = (editor.cursor_position(), editor.scroll_offset());
            editor.set_value(text, window, cx);
            editor.set_cursor_position(cursor, window, cx);
            editor.set_scroll_offset(offset, cx);
        });
        if let Some(focused) = focused {
            window.focus(&focused, cx);
        }
    }

    /// Moves the text after the cursor to a line of its own, with the indentation it had. The editor itself would take the
    /// indentation of the line below if that is deeper, which changes what a YAML file means. Returns whether it did.
    pub fn break_line(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // The field for searching has the keyboard while it is open.
        if !self.editor.focus_handle(cx).is_focused(window) {
            return false;
        }
        self.editor.update(cx, |editor, cx| {
            let (cursor, text) = (editor.cursor(), editor.text());
            let row = text.offset_to_point(cursor).row;
            let (start, end) = (text.line_start_offset(row), text.line_end_offset(row));
            let before = text.slice(start..cursor).to_string();
            let after = text.slice(cursor..end).to_string();
            // Around these, the editor knows better.
            let is_block =
                before.trim_end().ends_with(['{', '(', '[', ':']) || after.trim().starts_with(['}', ')', ']']);
            if after.trim().is_empty()
                || is_block
                || editor.selections().len() != 1
                || !editor.selected_range().is_empty()
            {
                return false;
            }
            let indentation: String = before.chars().take_while(|character| character.is_whitespace()).collect();
            editor.insert(format!("\n{indentation}"), window, cx);
            true
        })
    }

    /// The line the cursor is on, counted from 1.
    pub fn line(&self, cx: &App) -> usize {
        self.editor.read(cx).cursor_position().line as usize + 1
    }

    /// The selected lines with where they are, or only that if nothing is selected.
    pub fn excerpt(&self, cx: &App) -> String {
        if let Some(changes) = &self.changes {
            let selected = changes.read(cx).selected_text().to_string();
            if !selected.trim().is_empty() {
                return format!("{}, not saved yet:\n```diff\n{}\n```\n", self.path, selected.trim_end_matches('\n'));
            }
        }
        if let Some(reading) = &self.reading {
            let selected = reading.view.read(cx).selected_text();
            return match selected.trim() {
                "" => format!("{} ", self.path),
                selected => format!("{}\n```\n{selected}\n```\n", self.path),
            };
        }
        let editor = self.editor.read(cx);
        let selected = editor.selected_text().to_string();
        if selected.trim().is_empty() {
            return format!("{}:{} ", self.path, self.line(cx));
        }
        let first = editor.value()[..editor.selected_range().start].matches('\n').count() + 1;
        let last = first + selected.trim_end_matches('\n').matches('\n').count();
        let selected = selected.trim_end_matches('\n');
        format!("{}:{first}-{last}\n```\n{selected}\n```\n", self.path)
    }

    /// Moves the cursor to a line, counted from 1.
    pub fn go_to(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.hide_changes(window, cx);
        self.stop_reading();
        self.editor.update(cx, |editor, cx| {
            editor.set_cursor_position(Position::new(line.saturating_sub(1) as u32, 0), window, cx);
        });
    }
}

/// Whether every line ends as on Windows.
fn has_crlf(text: &str) -> bool {
    text.contains('\n') && text.matches('\n').count() == text.matches("\r\n").count()
}

/// The text, and whether it is Latin-1. That maps every byte to a character, so files in other encodings survive
/// a save unchanged.
fn decoded(contents: Vec<u8>) -> (String, bool) {
    match String::from_utf8(contents) {
        Ok(text) => (text, false),
        Err(error) => (error.as_bytes().iter().map(|byte| *byte as char).collect(), true),
    }
}

/// Pictures that can be shown. SVG files open as text, because that is how they are edited.
fn picture_format(path: &str) -> Option<ImageFormat> {
    let (_, extension) = file_name(path).rsplit_once('.')?;
    Some(match extension.to_lowercase().as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        _ => return None,
    })
}
