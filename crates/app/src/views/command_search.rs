use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Icon};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::file_item::file_name;
use thedott_core::services::CommandHistory;
use thedott_core::services::command_history::PastCommand;

use super::palette::{self, SelectNext, SelectPrevious};
use crate::theme;
use crate::ui::icon_button;

const SHOWN: usize = 100;

pub enum CommandSearchEvent {
    /// Puts the command at the prompt.
    Insert(String),
    Run(String),
    /// The user wants to keep the command under a name.
    Save(String),
    Dismiss,
}

/// Finds a command that was run before, in any terminal.
pub struct CommandSearch {
    history: Entity<CommandHistory>,
    /// Commands from the same computer come first.
    place: String,
    input: Entity<InputState>,
    matches: Vec<PastCommand>,
    selected: usize,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<CommandSearchEvent> for CommandSearch {}

impl CommandSearch {
    pub fn new(history: Entity<CommandHistory>, place: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search the commands you’ve run"));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.update_matches(cx),
            InputEvent::PressEnter { secondary, .. } => this.choose(this.selected, *secondary, cx),
            _ => {}
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        let mut this =
            Self { history, place, input, matches: Vec::new(), selected: 0, scroll: UniformListScrollHandle::new() };
        this.update_matches(cx);
        this
    }

    fn update_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value();
        self.matches = self.history.read(cx).search(&query, &self.place, SHOWN).into_iter().cloned().collect();
        self.select(0, cx);
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn choose(&mut self, index: usize, runs: bool, cx: &mut Context<Self>) {
        if let Some(past) = self.matches.get(index) {
            let command = past.command.clone();
            cx.emit(if runs { CommandSearchEvent::Run(command) } else { CommandSearchEvent::Insert(command) });
        }
    }

    fn toggle_pin(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(past) = self.matches.get(index).cloned() else { return };
        self.history.update(cx, |history, _| history.set_pinned(&past.command, !past.is_pinned));
        self.update_matches(cx);
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let past = self.matches.get(index)?;
        let theme = cx.theme();
        let failed = past.exit_status.is_some_and(|status| status != 0);
        let place = if past.place.is_empty() { "This Mac" } else { &past.place };
        let detail = match file_name(&past.directory) {
            "" => place.to_string(),
            folder if past.place == self.place => folder.to_string(),
            folder => format!("{place}  {folder}"),
        };
        let label = if past.is_pinned { "Unpin" } else { "Pin" };
        let pin = Icon::new(IconName::Pin).text_color(if past.is_pinned { theme.link } else { theme.muted_foreground });
        let command = past.command.clone();
        let save = icon_button(("save", index), IconName::BookmarkPlus, "Save with a name…").on_click(cx.listener(
            move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(CommandSearchEvent::Save(command.clone()));
            },
        ));
        let pin = icon_button(("pin", index), pin, label).on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.toggle_pin(index, cx);
        }));
        let (hovered_pin, lasting_pin) = if past.is_pinned { (None, Some(pin)) } else { (Some(pin), None) };
        let row = palette::row(index, index == self.selected, cx)
            .group("row")
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(theme::SMALL_TEXT)
                    .child(past.command.replace('\n', " ⏎ ")),
            )
            .children(
                failed.then(|| div().flex_none().text_size(theme::SMALL_TEXT).text_color(theme.danger).child("Failed")),
            )
            .child(
                // The buttons take the place of the text, so that commands have the room otherwise.
                div()
                    .relative()
                    .flex_none()
                    .min_w(px(56.0))
                    .flex()
                    .justify_end()
                    .child(
                        div()
                            .max_w(px(220.0))
                            .truncate()
                            .text_size(theme::SMALL_TEXT)
                            .text_color(theme.muted_foreground)
                            .group_hover("row", |style| style.opacity(0.0))
                            .child(detail),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_end()
                            .opacity(0.0)
                            .group_hover("row", |style| style.opacity(1.0))
                            .child(save)
                            .children(hovered_pin),
                    ),
            )
            .children(lasting_pin)
            .on_click(cx.listener(move |this, _, _, cx| this.choose(index, false, cx)));
        Some(row.into_any_element())
    }
}

impl Render for CommandSearch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_new = self.history.read(cx).is_empty();
        let empty = palette::empty(if is_new { "Commands you run appear here" } else { "Nothing matches" }, cx);
        let list = palette::long_list(self.matches.len(), &self.scroll, Self::row, empty, cx);
        palette::backdrop(cx)
            .key_context(palette::CONTEXT)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(CommandSearchEvent::Dismiss)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select(this.selected.saturating_sub(1), cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.select((this.selected + 1).min(this.matches.len().saturating_sub(1)), cx);
            }))
            .child(palette::panel(
                &self.input,
                list,
                (!self.matches.is_empty()).then_some("↩ Put at the prompt     ⌘↩ Run"),
                cx,
            ))
    }
}
