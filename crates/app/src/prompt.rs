use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::ui;

/// Draws questions such as “Do you want to save the changes?” inside the window.
/// Return gives the first answer, or the one that the user went to with Tab. With `PromptLevel::Critical` it can’t be undone, so that takes the Command key too.
pub fn init(cx: &mut App) {
    cx.set_prompt_builder(|level, message, detail, answers, handle, window, cx| {
        let view = cx.new(|cx| PromptView {
            is_critical: matches!(level, PromptLevel::Critical),
            message: message.to_string().into(),
            detail: detail.map(|detail| detail.to_string().into()),
            answers: answers.to_vec(),
            focus: cx.focus_handle(),
        });
        handle.with_view(view, window, cx)
    });
}

/// Tells the user that something failed.
pub fn show_error(title: &str, detail: &str, window: &mut Window, cx: &mut App) {
    // There is one answer, so nothing waits for it.
    drop(window.prompt(PromptLevel::Warning, title, Some(detail), &["OK"], cx));
}

pub fn show_disconnected(window: &mut Window, cx: &mut App) {
    show_error("The server isn’t connected", "Connect to it and try again.", window, cx);
}

/// Text sent to a terminal now would go to the program that is running.
pub fn show_busy(window: &mut Window, cx: &mut App) {
    let detail = "Finish what is running or half typed there, or press Control-C, and try again.";
    show_error("The terminal is busy", detail, window, cx);
}

struct PromptView {
    is_critical: bool,
    message: SharedString,
    detail: Option<SharedString>,
    answers: Vec<PromptButton>,
    focus: FocusHandle,
}

impl EventEmitter<PromptResponse> for PromptView {}

impl Focusable for PromptView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PromptView {
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            // The button presses itself.
            "enter" | "space" if !self.focus.is_focused(window) => return,
            "enter" if self.is_critical && !event.keystroke.modifiers.platform => {}
            "enter" => cx.emit(PromptResponse(0)),
            "escape" => {
                let cancel = self.answers.iter().position(PromptButton::is_cancel);
                if let Some(index) = cancel.or((self.answers.len() == 1).then_some(0)) {
                    cx.emit(PromptResponse(index));
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for PromptView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let buttons = self.answers.iter().enumerate().rev().map(|(index, answer)| {
            let (button, label) = (Button::new(index).small(), answer.label().clone());
            let button = match (index, self.is_critical) {
                (0, true) => button.danger().label(format!("{label}  ⌘↩")),
                (0, false) => button.primary().label(label),
                _ => button.label(label),
            };
            button.on_click(cx.listener(move |_, _, _, cx| cx.emit(PromptResponse(index))))
        });
        let content = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(ui::dialog_title(self.message.clone()))
            .children(self.detail.clone().map(|detail| div().text_color(cx.theme().muted_foreground).child(detail)))
            .child(div().mt_3().flex().justify_end().gap_2().children(buttons));
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .font_family(cx.theme().font_family.clone())
            .child(ui::dialog(px(420.0), content, cx))
    }
}
