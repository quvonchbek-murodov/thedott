use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::Snippet;

use super::palette::{self, SelectNext, SelectPrevious};
use super::sidebar::dragged_row;
use crate::theme;
use crate::ui::icon_button;

pub enum SnippetSearchEvent {
    Use(Snippet),
    /// The user wants to change one, or to write a new one.
    Edit(Option<Snippet>),
    /// One was dragged to the place of another.
    Place {
        snippet: Snippet,
        target: Snippet,
    },
    Dismiss,
}

/// A command or message while it is dragged to another place.
#[derive(Clone)]
struct DraggedSnippet {
    index: usize,
    snippet: Snippet,
}

impl Render for DraggedSnippet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        dragged_row(self.snippet.name.clone(), cx)
    }
}

/// Finds a command or message that the user has kept.
pub struct SnippetSearch {
    snippets: Vec<Snippet>,
    input: Entity<InputState>,
    matches: Vec<Snippet>,
    /// After the matches comes the row for a new one.
    selected: usize,
    scroll: ScrollHandle,
}

impl EventEmitter<SnippetSearchEvent> for SnippetSearch {}

impl SnippetSearch {
    pub fn new(snippets: Vec<Snippet>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search your commands and messages"));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.update_matches(cx),
            InputEvent::PressEnter { secondary, .. } => this.choose(this.selected, *secondary, cx),
            _ => {}
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        Self { matches: snippets.clone(), snippets, input, selected: 0, scroll: ScrollHandle::new() }
    }

    fn update_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_lowercase();
        let finds = |snippet: &&Snippet| {
            let text = format!("{} {}", snippet.name, snippet.text).to_lowercase();
            query.split_whitespace().all(|word| text.contains(word))
        };
        self.matches = self.snippets.iter().filter(finds).cloned().collect();
        self.select(0, cx);
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn choose(&mut self, index: usize, edits: bool, cx: &mut Context<Self>) {
        let chosen = self.matches.get(index).cloned();
        cx.emit(match chosen {
            Some(snippet) if !edits => SnippetSearchEvent::Use(snippet),
            chosen => SnippetSearchEvent::Edit(chosen),
        });
    }

    fn place(&mut self, dragged: &DraggedSnippet, index: usize, cx: &mut Context<Self>) {
        if dragged.index != index {
            let (snippet, target) = (dragged.snippet.clone(), self.snippets[index].clone());
            self.snippets.remove(dragged.index);
            self.snippets.insert(index, snippet.clone());
            self.update_matches(cx);
            self.select(index, cx);
            cx.emit(SnippetSearchEvent::Place { snippet, target });
        }
    }

    fn row(&self, index: usize, snippet: &Snippet, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let highlight = theme.list_active;
        // Among the results of a search, a place means nothing.
        let is_complete = self.matches.len() == self.snippets.len();
        let icon = if snippet.is_message { IconName::Bot } else { IconName::SquareTerminal };
        palette::row(index, index == self.selected, cx)
            .group("row")
            .child(Icon::new(icon).small().text_color(theme.muted_foreground))
            .child(div().flex_none().max_w(px(260.0)).truncate().child(snippet.name.clone()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(theme::SMALL_TEXT)
                    .text_color(theme.muted_foreground)
                    .child(snippet.text.replace('\n', " ")),
            )
            .child(div().flex_none().opacity(0.0).group_hover("row", |style| style.opacity(1.0)).child(
                icon_button(("edit", index), IconName::Pencil, "Edit").on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.choose(index, true, cx);
                })),
            ))
            .on_click(cx.listener(move |this, _, _, cx| this.choose(index, false, cx)))
            .when(is_complete, |row| {
                row.on_drag(DraggedSnippet { index, snippet: snippet.clone() }, |dragged, _, _, cx| {
                    cx.new(|_| dragged.clone())
                })
                .drag_over::<DraggedSnippet>(move |style, _, _, _| style.bg(highlight))
                .on_drop(cx.listener(move |this, dragged: &DraggedSnippet, _, cx| this.place(dragged, index, cx)))
            })
            .into_any_element()
    }
}

impl Render for SnippetSearch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let new = self.matches.len();
        let mut rows: Vec<_> =
            self.matches.iter().enumerate().map(|(index, snippet)| self.row(index, snippet, cx)).collect();
        rows.push(
            palette::row(new, self.selected == new, cx)
                .child(Icon::new(IconName::Plus).small().text_color(cx.theme().muted_foreground))
                .child("New command or message…")
                .on_click(cx.listener(move |this, _, _, cx| this.choose(new, true, cx)))
                .into_any_element(),
        );
        let hint = if self.selected == new { "↩ Add" } else { "↩ Use     ⌘↩ Edit" };
        palette::backdrop(cx)
            .key_context(palette::CONTEXT)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(SnippetSearchEvent::Dismiss)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select(this.selected.saturating_sub(1), cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.select((this.selected + 1).min(this.matches.len()), cx);
            }))
            .child(palette::panel(&self.input, palette::list(&self.scroll, rows), Some(hint), cx))
    }
}
