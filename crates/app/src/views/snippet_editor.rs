use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::Snippet;
use thedott_core::services::{SnippetStore, secrets};

use crate::ui;

/// Changes a command or message that the user keeps, or adds one.
pub struct SnippetEditor {
    /// The one that is changed.
    old: Option<Snippet>,
    store: Entity<SnippetStore>,
    name: Entity<InputState>,
    text: Entity<TextareaState>,
    is_message: bool,
    error: Option<String>,
}

impl EventEmitter<DismissEvent> for SnippetEditor {}

impl SnippetEditor {
    /// `draft` is what a new one starts from.
    pub fn new(
        old: Option<Snippet>,
        draft: Snippet,
        store: Entity<SnippetStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Snippet { name, text, is_message } = old.clone().unwrap_or(draft);
        let name =
            cx.new(|cx| InputState::new(window, cx).placeholder("Name, such as Logs of a pod").default_value(name));
        let text = cx.new(|cx| {
            let example = "kubectl logs -f {{pod}} -n {{namespace=default}}";
            TextareaState::new(window, cx).auto_grow(3, 12).placeholder(example).default_value(text)
        });
        cx.subscribe_in(&name, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.text.update(cx, |input, cx| input.focus(window, cx)),
            InputEvent::Change => this.clear_error(cx),
            _ => {}
        })
        .detach();
        cx.subscribe(&text, |this, _, event: &InputEvent, cx| match event {
            // Return alone starts a new line.
            InputEvent::PressEnter { secondary: true, .. } => this.save(cx),
            InputEvent::Change => this.clear_error(cx),
            _ => {}
        })
        .detach();
        name.update(cx, |input, cx| input.focus(window, cx));
        Self { old, store, name, text, is_message, error: None }
    }

    fn clear_error(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let text = self.text.read(cx).value().trim().to_string();
        let snippet = Snippet {
            name: self.name.read(cx).value().trim().into(),
            // Commands are often copied with lines that go on in the next one.
            text: if self.is_message { text } else { text.replace("\\\n", " ") },
            is_message: self.is_message,
        };
        if let Some(problem) = snippet.problem() {
            self.error = Some(problem.into());
            return cx.notify();
        }
        self.change(|store, old| store.save(old, snippet), cx);
    }

    fn change(
        &mut self,
        change: impl FnOnce(&mut SnippetStore, Option<&Snippet>) -> std::io::Result<()>,
        cx: &mut Context<Self>,
    ) {
        match self.store.update(cx, |store, _| change(store, self.old.as_ref())) {
            Ok(()) => cx.emit(DismissEvent),
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.old.clone() else { return };
        let answers = [PromptButton::new("Delete"), PromptButton::cancel("Cancel")];
        let answer = window.prompt(PromptLevel::Critical, &format!("Delete “{}”?", old.name), None, &answers, cx);
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                // Fails only if the dialog has closed.
                let _ = this.update(cx, |this, cx| this.change(|store, _| store.delete(&old), cx));
            }
        })
        .detach();
    }

    fn kind(&self, cx: &mut Context<Self>) -> Div {
        let choices = [("For the prompt", false), ("For an agent", true)].map(|(label, is_message)| {
            ui::segment(label, self.is_message == is_message, cx)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.is_message = is_message;
                    this.clear_error(cx);
                }))
                .into_any_element()
        });
        div().flex().child(ui::segments(choices.into(), cx))
    }
}

impl Render for SnippetEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_secret = !secrets::find(&self.text.read(cx).value()).is_empty();
        let (note, color) = match &self.error {
            Some(error) => (error.clone(), cx.theme().danger),
            None if has_secret => {
                let warning = "This seems to hold a password or key, and it would be saved as it is. Leave a blank for \
                               it, such as {{token}}.";
                (warning.into(), cx.theme().warning)
            }
            None => {
                let help = "{{pod}} leaves a blank that is asked for each time. {{namespace=default}} starts from a \
                            value.";
                (help.into(), cx.theme().muted_foreground)
            }
        };
        let title = if self.old.is_some() { "Edit command or message" } else { "New command or message" };
        let delete = self.old.is_some().then(|| {
            Button::new("delete")
                .small()
                .ghost()
                .label("Delete…")
                .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx)))
        });
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::dialog_title(title))
            .child(self.kind(cx))
            .child(Input::new(&self.name))
            .child(Textarea::new(&self.text).font_family(cx.theme().mono_font_family.clone()))
            .child(ui::small(cx).text_color(color).child(note))
            .child(
                div()
                    .mt_1()
                    .flex()
                    .gap_2()
                    .children(delete)
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel")
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("save")
                            .small()
                            .primary()
                            .label("Save  ⌘↩")
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            );
        ui::dialog(px(520.0), content, cx)
    }
}
