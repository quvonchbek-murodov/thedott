use alacritty_terminal::index::Direction;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::theme;
use crate::ui::icon_button;

pub enum FindEvent {
    /// The text changed, so the search starts over from the newest output.
    Start(String),
    Continue(Direction),
    Close,
}

/// Looks for text in the terminal's output, newest first.
pub struct FindBar {
    input: Entity<InputState>,
    /// Which match is selected and how many there are.
    result: Option<SharedString>,
}

impl EventEmitter<FindEvent> for FindBar {}

impl FindBar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in output"));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => cx.emit(FindEvent::Start(this.text(cx))),
            InputEvent::PressEnter { shift, .. } => {
                this.find(if *shift { Direction::Right } else { Direction::Left }, cx);
            }
            _ => {}
        })
        .detach();
        Self { input, result: None }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    pub fn show_result(&mut self, result: Option<String>, cx: &mut Context<Self>) {
        self.result = result.map(SharedString::from);
        cx.notify();
    }

    fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().into()
    }

    fn find(&self, direction: Direction, cx: &mut Context<Self>) {
        cx.emit(FindEvent::Continue(direction));
    }
}

impl Render for FindBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("FindBar")
            .absolute()
            .top_2()
            .right_3()
            .w(px(320.0))
            .flex()
            .items_center()
            .gap_0p5()
            .p_1()
            .rounded(theme::CONTROL_RADIUS)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .shadow_md()
            .occlude()
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.emit(FindEvent::Close);
                }
            }))
            .child(Input::new(&self.input).small().appearance(false))
            .children(self.result.clone().map(|result| {
                let color = cx.theme().muted_foreground;
                div().flex_none().px_1().text_size(theme::SMALL_TEXT).text_color(color).child(result)
            }))
            .child(
                icon_button("find-previous", IconName::ChevronUp, "Previous")
                    .on_click(cx.listener(|this, _, _, cx| this.find(Direction::Left, cx))),
            )
            .child(
                icon_button("find-next", IconName::ChevronDown, "Next")
                    .on_click(cx.listener(|this, _, _, cx| this.find(Direction::Right, cx))),
            )
            .child(
                icon_button("find-close", IconName::X, "Close")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::Close))),
            )
    }
}
