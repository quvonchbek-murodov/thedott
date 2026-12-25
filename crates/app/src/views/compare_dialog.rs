use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::file_item::file_name;
use thedott_core::services::file_comparison::{Computer, compare};

use crate::theme;
use crate::ui;

enum State {
    Reading,
    Same(&'static str),
    Different(Entity<EditorState>),
    Failed(String),
}

/// Shows how a file differs between two computers.
pub struct CompareDialog {
    title: String,
    /// Says where the other file is, if not at the same path.
    note: Option<String>,
    state: State,
    focus: FocusHandle,
    _reading: Task<()>,
}

impl EventEmitter<DismissEvent> for CompareDialog {}

impl CompareDialog {
    pub fn new(path: String, here: Computer, there: Computer, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let title = format!("{} on {} and {}", file_name(&path), here.name(), there.name());
        let name = there.name().to_string();
        let comparing = cx.background_executor().spawn(async move { compare(&path, &here, &there) });
        let reading = cx.spawn_in(window, async move |this, cx| {
            let result = comparing.await;
            // Fails only if the dialog has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                this.state = match result {
                    Ok(comparison) => {
                        this.note = comparison.found_at.map(|path| format!("On {name}, it’s at {path}."));
                        match comparison.changes {
                            Err(reason) => State::Same(reason),
                            Ok(changes) => State::Different(ui::changes_view(changes, window, cx)),
                        }
                    }
                    Err(error) => State::Failed(error),
                };
                cx.notify();
            });
        });
        Self { title, note: None, state: State::Reading, focus, _reading: reading }
    }
}

impl Render for CompareDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let body = match &self.state {
            State::Reading => div().text_color(muted).child("Reading both files…"),
            State::Same(reason) => div().child(*reason),
            State::Different(changes) => div()
                .h(px(420.0))
                .overflow_hidden()
                .rounded(theme::CONTROL_RADIUS)
                .border_1()
                .border_color(cx.theme().border)
                .child(Editor::new(changes).h(relative(1.0)).appearance(false).bordered(false).readonly(true)),
            State::Failed(error) => div().child(error.clone()),
        };
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::dialog_header(self.title.clone(), cx.listener(|_, _, _, cx| cx.emit(DismissEvent))))
            .children(self.note.clone().map(|note| div().text_color(muted).child(note)))
            .child(body);
        ui::dialog(px(820.0), content, cx)
    }
}
