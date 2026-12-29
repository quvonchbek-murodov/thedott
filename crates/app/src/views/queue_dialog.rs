use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::session::{Hold, Session};
use crate::views::sidebar::dragged_row;
use crate::{theme, ui};

/// A waiting message while it is dragged to another place.
#[derive(Clone)]
struct DraggedMessage {
    index: usize,
    message: String,
}

impl Render for DraggedMessage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let line = self.message.lines().next().unwrap_or_default().to_string();
        dragged_row(line, cx).max_w(px(360.0)).truncate()
    }
}

pub enum QueueDialogEvent {
    Close,
    /// This is to be typed into the agent’s input now, for the user to send.
    Type {
        index: usize,
        message: String,
    },
}

/// Takes messages for an agent that is still busy with something else.
pub struct QueueDialog {
    session: Entity<Session>,
    message: Entity<TextareaState>,
}

impl EventEmitter<QueueDialogEvent> for QueueDialog {}

impl QueueDialog {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let unsent = session.read(cx).unsent_message().to_string();
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 10)
                .placeholder("What should it do when it is done?")
                .default_value(unsent.clone())
        });
        cx.subscribe_in(&message, window, |this, input, event: &InputEvent, window, cx| match event {
            // Return alone starts a new line.
            InputEvent::PressEnter { secondary: true, .. } => this.add(window, cx),
            InputEvent::Change => {
                let message = input.read(cx).value().to_string();
                this.session.update(cx, |session, _| session.keep_unsent_message(message));
                cx.notify();
            }
            _ => {}
        })
        .detach();
        message.update(cx, |input, cx| {
            input.focus(window, cx);
            input.set_cursor_position(ui::end_of(&unsent), window, cx);
        });
        cx.observe(&session, |_, _, cx| cx.notify()).detach();
        Self { session, message }
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.message.read(cx).value().trim().to_string();
        if !message.is_empty() {
            self.message.update(cx, |input, cx| input.set_value("", window, cx));
            self.session.update(cx, |session, cx| {
                session.keep_unsent_message(String::new());
                session.queue_message(message, cx);
            });
        }
    }

    fn take(&mut self, index: usize, message: &str, cx: &mut Context<Self>) -> Option<String> {
        self.session.update(cx, |session, cx| session.take_queued(index, message, cx))
    }

    fn row(&self, index: usize, message: &str, has_agent: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let line = message.lines().next().unwrap_or_default().to_string();
        let more = message.lines().count().saturating_sub(1);
        let highlight = cx.theme().list_active;
        let (typed, removed) = (message.to_string(), message.to_string());
        div()
            .id(("queued", index))
            .h_8()
            .flex()
            .items_center()
            .gap_2()
            .rounded(theme::CONTROL_RADIUS)
            .on_drag(DraggedMessage { index, message: message.into() }, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<DraggedMessage>(move |style, _, _, _| style.bg(highlight))
            .on_drop(cx.listener(move |this, dragged: &DraggedMessage, _, cx| {
                this.session.update(cx, |session, cx| session.move_queued(&dragged.message, dragged.index, index, cx));
            }))
            .child(div().flex_1().min_w_0().truncate().child(line))
            .children((more > 0).then(|| {
                let text = if more == 1 { "1 more line".into() } else { format!("{more} more lines") };
                div().flex_none().text_size(theme::SMALL_TEXT).text_color(cx.theme().muted_foreground).child(text)
            }))
            .child(
                Button::new(("type-queued", index)).small().ghost().label("Type it now").disabled(!has_agent).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if let Some(message) = this.take(index, &typed, cx) {
                            cx.emit(QueueDialogEvent::Type { index, message });
                        }
                    }),
                ),
            )
            .child(ui::icon_button(("drop-queued", index), IconName::X, "Remove").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.take(index, &removed, cx);
                },
            )))
    }
}

/// What the messages are waiting for.
fn explanation(hold: Option<Hold>) -> &'static str {
    match hold {
        None => "The agent isn’t working, so the message is sent at once.",
        Some(Hold::NoAgent) => "No agent is running in this terminal. Start one first.",
        Some(Hold::UnknownState) => {
            "This agent doesn’t say when it is done, so you have to send the messages yourself."
        }
        Some(Hold::Working) => "Sent one at a time, each when the agent is done.",
        Some(Hold::Asking) => "Waiting for you to answer the agent’s question.",
        Some(Hold::Failed) => "Waiting, because the agent has stopped with an error.",
        Some(Hold::Checking) => "Waiting for the check of the last turn.",
        Some(Hold::CheckFailed) => "Waiting, because the check has failed.",
        Some(Hold::Paused) => "Waiting for the agent’s next turn. Continue with it in the terminal first.",
        Some(Hold::Draft) => "Waiting, because you have begun to write a message in the terminal.",
    }
}

impl Render for QueueDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let (hold, queued) = (session.hold(cx), session.queued().clone());
        let is_empty = self.message.read(cx).value().trim().is_empty();
        let rows: Vec<_> = queued
            .iter()
            .enumerate()
            .map(|(index, message)| self.row(index, message, hold != Some(Hold::NoAgent), cx).into_any_element())
            .collect();
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::dialog_header("Next messages", cx.listener(|_, _, _, cx| cx.emit(QueueDialogEvent::Close))))
            .children(
                (!rows.is_empty())
                    .then(|| div().id("queued").max_h(px(200.0)).overflow_y_scroll().flex().flex_col().children(rows)),
            )
            .child(Textarea::new(&self.message))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::SMALL_TEXT)
                            .text_color(cx.theme().muted_foreground)
                            .child(explanation(hold)),
                    )
                    .child(
                        Button::new("queue")
                            .small()
                            .primary()
                            .label(if hold.is_none() { "Send  ⌘↩" } else { "Add  ⌘↩" })
                            .disabled(is_empty || hold == Some(Hold::NoAgent))
                            .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    ),
            );
        ui::dialog(px(520.0), content, cx)
    }
}
