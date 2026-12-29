use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::ui;

type Commit = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// What name is asked for.
pub struct NameQuestion {
    pub title: String,
    pub button: &'static str,
    /// Shown as long as nothing is typed.
    pub hint: &'static str,
    /// The name to start from.
    pub name: String,
    /// Says what is wrong with a name.
    pub check: fn(&str) -> Option<&'static str>,
}

/// Asks for a name.
pub struct NameDialog {
    question: NameQuestion,
    input: Entity<InputState>,
    error: Option<&'static str>,
    commit: Commit,
}

impl EventEmitter<DismissEvent> for NameDialog {}

impl NameDialog {
    pub fn new(question: NameQuestion, commit: Commit, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = question.name.clone();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(question.hint).default_value(name));
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.submit(window, cx),
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            _ => {}
        })
        .detach();
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        Self { question, input, error: None, commit }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.input.read(cx).value();
        // A name that was there before may have spaces around it.
        let name = if typed == self.question.name { typed.to_string() } else { typed.trim().to_string() };
        if name.is_empty() {
            return;
        }
        self.error = (self.question.check)(&name);
        if self.error.is_some() {
            return cx.notify();
        }
        cx.emit(DismissEvent);
        // Once this is gone and the keyboard is back, so that a message about a failure can take it.
        let commit = self.commit.clone();
        window.defer(cx, move |window, cx| commit(name, window, cx));
    }
}

impl Render for NameDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::dialog_title(self.question.title.clone()))
            .child(Input::new(&self.input))
            .children(self.error.map(|error| div().text_color(cx.theme().danger).child(error)))
            .child(
                div()
                    .mt_1()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel")
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("commit")
                            .small()
                            .primary()
                            .label(self.question.button)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            );
        ui::dialog(px(380.0), content, cx)
    }
}
