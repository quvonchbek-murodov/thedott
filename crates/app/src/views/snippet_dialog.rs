use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::Snippet;

use crate::{theme, ui};

pub enum SnippetDialogEvent {
    Close,
    /// All blanks of the text are filled in.
    Use(String),
}

struct Field {
    name: String,
    is_optional: bool,
    input: Entity<InputState>,
}

/// Asks for what is missing in a command or message.
pub struct SnippetDialog {
    snippet: Snippet,
    fields: Vec<Field>,
}

impl EventEmitter<SnippetDialogEvent> for SnippetDialog {}

impl SnippetDialog {
    pub fn new(snippet: Snippet, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let fields: Vec<_> = snippet
            .blanks()
            .into_iter()
            .map(|blank| {
                let is_optional = blank.value.as_ref().is_some_and(String::is_empty);
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(if is_optional { "Optional" } else { "" })
                        .default_value(blank.value.unwrap_or_default())
                });
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.go_on(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                })
                .detach();
                Field { name: blank.name, is_optional, input }
            })
            .collect();
        let this = Self { snippet, fields };
        let first = this.missing(cx).or(this.fields.first());
        if let Some(input) = first.map(|field| field.input.clone()) {
            input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        }
        this
    }

    /// The first blank that has to be filled in.
    fn missing(&self, cx: &App) -> Option<&Field> {
        self.fields.iter().find(|field| !field.is_optional && field.input.read(cx).value().trim().is_empty())
    }

    fn text(&self, cx: &App) -> String {
        let values: Vec<_> = self.fields.iter().map(|field| field.input.read(cx).value().trim().to_string()).collect();
        self.snippet.filled(&values)
    }

    /// Goes to what is still missing, or uses the text.
    fn go_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.missing(cx).map(|field| field.input.clone()) {
            Some(input) => input.update(cx, |input, cx| input.focus(window, cx)),
            None => cx.emit(SnippetDialogEvent::Use(self.text(cx))),
        }
    }
}

impl Render for SnippetDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fields = self.fields.iter().map(|field| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(ui::small(cx).w(px(120.0)).flex_none().truncate().child(field.name.clone()))
                .child(div().flex_1().min_w_0().child(Input::new(&field.input)))
        });
        // What is missing shows as it is in the text.
        let values = self.fields.iter().map(|field| {
            let value = field.input.read(cx).value().trim().to_string();
            if value.is_empty() && !field.is_optional { format!("{{{{{}}}}}", field.name) } else { value }
        });
        let preview = self.snippet.filled(&values.collect::<Vec<_>>());
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::dialog_header(
                self.snippet.name.clone(),
                cx.listener(|_, _, _, cx| cx.emit(SnippetDialogEvent::Close)),
            ))
            .children(fields)
            .child(
                div()
                    .id("preview")
                    .max_h(px(160.0))
                    .overflow_y_scroll()
                    .p_2p5()
                    .rounded(theme::CONTROL_RADIUS)
                    .bg(cx.theme().muted)
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(theme::SMALL_TEXT)
                    .child(preview),
            )
            .child(
                div().flex().justify_end().child(
                    Button::new("use")
                        .small()
                        .primary()
                        .label(if self.snippet.is_message {
                            "Type for the agent  ↩"
                        } else {
                            "Put at the prompt  ↩"
                        })
                        .disabled(self.missing(cx).is_some())
                        .on_click(cx.listener(|this, _, window, cx| this.go_on(window, cx))),
                ),
            );
        ui::dialog(px(520.0), content, cx)
    }
}
