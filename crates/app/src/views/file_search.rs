use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::file_item::file_name;
use thedott_core::services::text_search::FoundLine;
use thedott_core::services::{SshConnection, TextSearch};

use super::palette::{self, SelectNext, SelectPrevious};
use crate::theme;

const SHOWN: usize = 200;
/// Shorter texts are in almost every file.
const SHORTEST: usize = 2;
/// How long to wait for more typing before searching.
const PAUSE: Duration = Duration::from_millis(300);

pub enum FileSearchEvent {
    /// Shows a line of a file.
    Open(String, usize),
    Dismiss,
}

/// What was looked for, and which match was chosen, to go on with the next one.
#[derive(Clone, Default)]
pub struct LastSearch {
    query: String,
    selected: usize,
}

/// Finds text inside the files of the folder that is shown.
pub struct FileSearch {
    connection: Option<Arc<SshConnection>>,
    root: String,
    input: Entity<InputState>,
    matches: Vec<FoundLine>,
    problem: Option<String>,
    selected: usize,
    /// The match that was chosen the last time, until it is found again.
    last_selected: Option<usize>,
    scroll: UniformListScrollHandle,
    searching: Option<Task<()>>,
}

impl EventEmitter<FileSearchEvent> for FileSearch {}

impl FileSearch {
    /// Searches on the server of the connection, or else on this Mac.
    pub fn new(
        connection: Option<Arc<SshConnection>>,
        root: String,
        last: LastSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = match file_name(&root) {
            "" => "Find text in all files".to_string(),
            folder => format!("Find text in the files of “{folder}”"),
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(last.query));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.last_selected = None;
                this.search(cx);
            }
            InputEvent::PressEnter { .. } => this.choose(this.selected, cx),
            _ => {}
        })
        .detach();
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            // Typing replaces it.
            input.select_all(window, cx);
        });
        let mut this = Self {
            connection,
            root,
            input,
            matches: Vec::new(),
            problem: None,
            selected: 0,
            last_selected: Some(last.selected),
            scroll: UniformListScrollHandle::new(),
            searching: None,
        };
        this.search(cx);
        this
    }

    pub fn last(&self, cx: &App) -> LastSearch {
        LastSearch { query: self.query(cx), selected: self.selected }
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// Starts over with what has been typed. This ends the search before it.
    fn search(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        self.matches.clear();
        self.problem = None;
        self.searching = None;
        self.select(0, cx);
        if query.trim().chars().count() < SHORTEST {
            return;
        }
        let (connection, root) = (self.connection.clone(), self.root.clone());
        self.searching = Some(cx.spawn(async move |this, cx| {
            let background = cx.background_executor().clone();
            background.timer(PAUSE).await;
            let started =
                background.spawn(async move { TextSearch::start(connection.as_deref(), &root, &query) }).await;
            let result = match started {
                Err(error) => Err(error),
                Ok((search, mut lines)) => {
                    let (sender, found) = unbounded();
                    let reading = background.spawn(async move {
                        while let Some(line) = lines.next_line()? {
                            // Goes on to the end when nobody listens any more, so that the program is cleaned up.
                            let _ = sender.unbounded_send(line);
                        }
                        Ok(())
                    });
                    let mut found = found.ready_chunks(SHOWN);
                    let mut is_full = false;
                    while let Some(lines) = found.next().await {
                        let added = this.update(cx, |this, cx| {
                            let room = SHOWN - this.matches.len();
                            this.matches.extend(lines.into_iter().take(room));
                            if let Some(last) = this.last_selected.take_if(|last| *last < this.matches.len()) {
                                this.select(last, cx);
                            }
                            cx.notify();
                            this.matches.len() == SHOWN
                        });
                        is_full = added.unwrap_or(true);
                        if is_full {
                            break;
                        }
                    }
                    drop(search);
                    if is_full {
                        reading.detach();
                        Ok(())
                    } else {
                        reading.await
                    }
                }
            };
            // Fails only if this view has gone away.
            let _ = this.update(cx, |this, cx| {
                this.problem = result.err().map(|error: thedott_core::services::FileError| error.to_string());
                this.searching = None;
                cx.notify();
            });
        }));
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(found) = self.matches.get(index) {
            cx.emit(FileSearchEvent::Open(found.path.clone(), found.number));
        }
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let found = self.matches.get(index)?;
        let theme = cx.theme();
        let highlight = HighlightStyle { color: Some(theme.link), ..HighlightStyle::default() };
        let text = StyledText::new(found.text.clone())
            .with_highlights(found.matched.clone().map(|matched| (matched, highlight)));
        let relative = found.path.strip_prefix(&self.root).unwrap_or(&found.path).trim_start_matches('/');
        let row = palette::row(index, index == self.selected, cx)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(theme::SMALL_TEXT)
                    .child(text),
            )
            .child(
                div()
                    .flex_none()
                    .max_w(px(260.0))
                    .truncate()
                    .text_size(theme::SMALL_TEXT)
                    .text_color(theme.muted_foreground)
                    .child(format!("{relative}:{}", found.number)),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)));
        Some(row.into_any_element())
    }
}

impl Render for FileSearch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = {
            let text = match &self.problem {
                Some(problem) => format!("The search failed: {problem}"),
                None if self.searching.is_some() => "Searching…".into(),
                None if self.query(cx).trim().chars().count() < SHORTEST => "Type two letters or more".into(),
                None => "Nothing matches".into(),
            };
            palette::empty(text, cx)
        };
        let list = palette::long_list(self.matches.len(), &self.scroll, Self::row, empty, cx);
        let hint = match self.matches.len() {
            0 => None,
            SHOWN => Some(format!("↩ Open     First {SHOWN} matches")),
            1 => Some("↩ Open     1 match".to_string()),
            count => Some(format!("↩ Open     {count} matches")),
        };
        palette::backdrop(cx)
            .key_context(palette::CONTEXT)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(FileSearchEvent::Dismiss)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| {
                this.last_selected = None;
                this.select(this.selected.saturating_sub(1), cx);
            }))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.last_selected = None;
                this.select((this.selected + 1).min(this.matches.len().saturating_sub(1)), cx);
            }))
            .child(palette::panel(&self.input, list, hint.as_deref(), cx))
    }
}
