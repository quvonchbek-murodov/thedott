use std::io;
use std::time::Instant;

use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::lent_server::Question;
use thedott_core::services::{BookmarkStore, CommandHistory, HostStore, ReadMarks, SnippetStore};

use crate::prompt;

/// What every window shares. All but the last two is kept between launches.
#[derive(Clone)]
pub struct Stores {
    pub hosts: Entity<HostStore>,
    pub bookmarks: Entity<BookmarkStore>,
    pub history: Entity<CommandHistory>,
    pub snippets: Entity<SnippetStore>,
    pub read_marks: Entity<ReadMarks>,
    pub questions: Entity<Questions>,
}

/// Commands of agents for servers that wait until the user allows them, the oldest first.
#[derive(Default)]
pub struct Questions(pub Vec<(Question, Instant)>);

impl Stores {
    pub fn new(cx: &mut App) -> Self {
        Self {
            hosts: cx.new(|_| HostStore::default()),
            bookmarks: cx.new(|_| BookmarkStore::default()),
            history: cx.new(|_| CommandHistory::default()),
            snippets: cx.new(|_| SnippetStore::default()),
            read_marks: cx.new(|_| ReadMarks::default()),
            questions: cx.new(|_| Questions::default()),
        }
    }

    /// Writes the commands that have been run since the last call.
    pub fn save_history(&self, cx: &mut App) -> io::Result<()> {
        let Some(unsaved) = self.history.read(cx).unsaved() else { return Ok(()) };
        unsaved.save()?;
        self.history.update(cx, |history, _| history.mark_saved(&unsaved));
        Ok(())
    }

    /// Changes the saved hosts, or tells the user why that failed.
    pub fn change_hosts(
        &self,
        failure: &str,
        change: impl FnOnce(&mut HostStore) -> io::Result<()>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let result = self.hosts.update(cx, |store, cx| {
            cx.notify();
            change(store)
        });
        if let Err(error) = result {
            prompt::show_error(failure, &error.to_string(), window, cx);
        }
    }
}
