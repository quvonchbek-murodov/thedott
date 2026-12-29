use std::ops::Range;

use gpui_kit::*;
use thedott_core::services::code_changes::{ChangedFile, Contents};
use thedott_core::services::read_marks::{ReadFolder, ReadState};

use super::{Outcome, Review, Row};

/// Which files the user has read. The marks are shared by all terminals and windows.
#[derive(Default)]
pub(super) struct Reading {
    /// For each file in the list.
    states: Vec<ReadState>,
    read: usize,
    /// The path of the file that the user is at.
    current: Option<String>,
    /// A file with only what has changed since it had these contents.
    since: Option<(Contents, ChangedFile)>,
    comparing: Option<Task<()>>,
}

impl Review {
    /// An old commit is only looked at. Its files would seem to have changed since they were read.
    pub fn can_mark(&self) -> bool {
        self.history.is_none()
    }

    pub fn read_state(&self, file: usize) -> &ReadState {
        self.reading.states.get(file).unwrap_or(&ReadState::Unread)
    }

    pub fn read_count(&self) -> usize {
        self.reading.read
    }

    /// Whether this is the file that the keys for “Mark as read” are about.
    pub fn is_current(&self, file: &ChangedFile) -> bool {
        self.can_mark() && self.reading.current.as_ref() == Some(&file.path)
    }

    fn read_folder(&self) -> Option<ReadFolder> {
        let root = self.changes.as_ref()?.root.clone();
        Some(ReadFolder { server: self.repository.server(), root })
    }

    /// Call when the files or the marks have changed.
    pub(super) fn update_read(&mut self, cx: &App) {
        self.reading.states = match self.read_folder().filter(|_| self.can_mark()) {
            Some(folder) => self.marks.read(cx).states(&folder, self.files()),
            None => Vec::new(),
        };
        self.reading.read = self.reading.states.iter().filter(|state| **state == ReadState::Read).count();
        let is_outdated = self.reading.since.as_ref().is_some_and(|(from, since)| {
            let index = self.files().iter().position(|file| file.path == since.path);
            index.is_none_or(|index| {
                self.files()[index].contents != since.contents
                    || *self.read_state(index) != ReadState::Changed(from.clone())
            })
        });
        if is_outdated {
            self.reading.since = None;
            self.update_rows();
        }
    }

    /// Finds the file that the user is at after the files were read. The first time, that is the first unread one.
    pub(super) fn find_current(&mut self, is_first: bool, cx: &mut Context<Self>) {
        let is_unread = |state: &ReadState| *state != ReadState::Read;
        if is_first && let Some(file) = self.reading.states.iter().position(is_unread).filter(|file| *file > 0) {
            return self.scroll_to_file(file, cx);
        }
        let is_listed = self.files().iter().any(|file| Some(&file.path) == self.reading.current.as_ref());
        if is_first || !is_listed {
            self.set_current_row(self.list.logical_scroll_top().item_ix);
        }
    }

    /// The user has scrolled, and these rows are in sight.
    pub(super) fn scrolled_to(&mut self, rows: Range<usize>, cx: &mut Context<Self>) {
        // The last files never reach the top, so the first one in sight may not be the one that was gone to.
        let is_current = |row: &Row| match row {
            Row::File(file) => self.files().get(*file).is_some_and(|file| self.is_current(file)),
            _ => false,
        };
        if self.rows.get(rows.clone()).is_some_and(|rows| rows.iter().any(is_current)) {
            return;
        }
        let before = self.reading.current.clone();
        self.set_current_row(rows.start);
        if self.reading.current != before {
            cx.notify();
        }
    }

    fn set_current_row(&mut self, row: usize) {
        let file = |row: &Row| match row {
            Row::File(file) | Row::NoLines(file) | Row::Line(file, _) => Some(*file),
            Row::Comment(_) | Row::Draft | Row::MoreFiles(_) | Row::TooLarge => None,
        };
        let (above, below) = self.rows.split_at(self.rows.len().min(row + 1));
        let file = above.iter().rev().find_map(file).or_else(|| below.iter().find_map(file));
        self.reading.current = file.and_then(|file| self.files().get(file)).map(|file| file.path.clone());
    }

    /// Shows a file from its start.
    pub fn scroll_to_file(&mut self, file: usize, cx: &mut Context<Self>) {
        let Some(path) = self.files().get(file).map(|file| file.path.clone()) else { return };
        // It was folded when it was read, and is to be read again.
        if matches!(self.read_state(file), ReadState::Changed(_)) && self.folded.remove(&path) {
            self.update_rows();
        }
        self.reading.current = Some(path);
        if let Some(index) = self.rows.iter().position(|row| *row == Row::File(file)) {
            self.list.scroll_to(ListOffset { item_ix: index, offset_in_item: px(0.0) });
        }
        self.file_scroll.scroll_to_item(file, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Marks the file that the user is at as read, and goes on to the next unread one.
    pub fn read_current(&mut self, cx: &mut Context<Self>) {
        let current = self.files().iter().position(|file| self.is_current(file));
        if let Some(current) = current {
            self.mark_as_read(current, cx);
        }
    }

    pub fn toggle_read(&mut self, file: usize, cx: &mut Context<Self>) {
        if *self.read_state(file) != ReadState::Read {
            return self.mark_as_read(file, cx);
        }
        let (Some(folder), Some(path)) = (self.read_folder(), self.files().get(file).map(|file| file.path.clone()))
        else {
            return;
        };
        self.marks.update(cx, |marks, cx| {
            marks.unmark(&folder, &path);
            cx.notify();
        });
        self.update_read(cx);
        self.folded.remove(&path);
        self.update_rows();
        self.scroll_to_file(file, cx);
    }

    fn mark_as_read(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(folder), Some(file)) = (self.read_folder().filter(|_| self.can_mark()), self.files().get(index))
        else {
            return;
        };
        let file = file.clone();
        self.marks.update(cx, |marks, cx| {
            marks.mark(folder, &file);
            cx.notify();
        });
        self.update_read(cx);
        self.folded.insert(file.path);
        self.update_rows();
        // After the last one, those that were skipped are next.
        let states = &self.reading.states;
        let next = (index + 1..states.len()).chain(0..index).find(|index| states[*index] != ReadState::Read);
        self.scroll_to_file(next.unwrap_or(index), cx);
    }

    // Only what is new

    /// The file as it is shown, which may be only what has changed since it was read.
    pub fn shown(&self, file: usize) -> Option<&ChangedFile> {
        let file = self.files().get(file)?;
        let since = self.reading.since.as_ref().map(|(_, since)| since);
        Some(since.filter(|since| since.path == file.path).unwrap_or(file))
    }

    pub fn shows_only_new(&self, file: &ChangedFile) -> bool {
        self.reading.since.as_ref().is_some_and(|(_, since)| since.path == file.path)
    }

    /// Shows only what has changed in a file since it was read, or everything again.
    pub fn toggle_only_new(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(file) = self.files().get(index).cloned() else { return };
        self.reading.comparing = None;
        if self.shows_only_new(&file) {
            self.reading.since = None;
            self.update_rows();
            return self.scroll_to_file(index, cx);
        }
        let ReadState::Changed(contents) = self.read_state(index).clone() else { return };
        self.outcome = None;
        let repository = self.repository.clone();
        self.reading.comparing = Some(cx.spawn(async move |this, cx| {
            let compared = cx.background_executor().spawn(async move {
                let since = repository.changes_since(&contents, &file);
                (contents, since)
            });
            let (contents, since) = compared.await;
            // Fails only if this view has gone away.
            let _ = this.update(cx, |this, cx| {
                this.reading.comparing = None;
                match since {
                    Ok(mut since) => {
                        // They count the lines of what was read, and a comment would end up at another line.
                        since.lines.iter_mut().for_each(|line| line.old_number = None);
                        let index = this.files().iter().position(|file| file.path == since.path);
                        this.reading.since = Some((contents, since));
                        // It may have changed again in the meantime.
                        this.update_read(cx);
                        this.update_rows();
                        if let Some(index) = index {
                            this.scroll_to_file(index, cx);
                        }
                    }
                    Err(error) => this.outcome = Some(Outcome::NotCompared(error.to_string())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}
