use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Editor, EditorState, Position};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;

use crate::session::{CheckState, Session};
use crate::settings::Settings;
use crate::{theme, ui};

pub enum CheckDialogEvent {
    Close,
    /// Another command is to be entered.
    Change,
}

/// Shows how the check of the project went.
pub struct CheckDialog {
    session: Entity<Session>,
    /// Missing while there is nothing to show.
    output: Option<Entity<EditorState>>,
    focus: FocusHandle,
}

impl EventEmitter<CheckDialogEvent> for CheckDialog {}

impl CheckDialog {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.observe_in(&session, window, |this, _, window, cx| this.update_output(window, cx)).detach();
        let mut this = Self { session, output: None, focus };
        this.update_output(window, cx);
        this
    }

    fn update_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let output = match self.session.read(cx).check().map(|check| &check.state) {
            Some(CheckState::Done { result, .. }) if !result.output.is_empty() => Some(result.output.clone()),
            _ => None,
        };
        let shown = self.output.as_ref().map(|output| output.read(cx).value().to_string());
        if shown != output {
            self.output = output.map(|output| {
                cx.new(|cx| {
                    let mut editor =
                        EditorState::new(window, cx).line_number(false).soft_wrap(true).default_value(output.clone());
                    // The end says most about what went wrong.
                    let last = Position::new(output.lines().count().saturating_sub(1) as u32, 0);
                    editor.set_cursor_position(last, window, cx);
                    editor
                })
            });
        }
        cx.notify();
    }

    /// Doesn’t check this project any more.
    fn turn_off(&mut self, cx: &mut Context<Self>) {
        if let Some(project) = self.session.read(cx).checked_project() {
            Settings::update(cx, |settings| {
                settings.check_commands.remove(&project);
            });
        }
        self.session.update(cx, |session, cx| session.stop_check(cx));
        cx.emit(CheckDialogEvent::Close);
    }

    fn summary(&self, cx: &App) -> (String, Hsla) {
        let muted = cx.theme().muted_foreground;
        let session = self.session.read(cx);
        match session.check() {
            None => ("Runs whenever an agent has changed files in this project.".into(), muted),
            Some(check) => match &check.state {
                CheckState::Running => ("Running…".into(), cx.theme().link),
                CheckState::Done { result, duration } => {
                    let seconds = duration.as_secs().max(1);
                    let time = if seconds < 60 { format!("{seconds} s") } else { format!("{} min", seconds / 60) };
                    match &result.failure {
                        Some(failure) => (format!("{failure}, after {time}"), cx.theme().danger),
                        None => (format!("Passed in {time}"), theme::host_color(HostColor::Green, cx)),
                    }
                }
            },
        }
    }
}

impl Render for CheckDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (summary, color) = self.summary(cx);
        let session = self.session.read(cx);
        let command = session.check_command(cx).unwrap_or_default();
        let is_running = session.check().is_some_and(|check| check.is_running());
        let has_failed = session.check().is_some_and(|check| check.has_failed());
        let button = |id: &'static str, label: &'static str| Button::new(id).small().label(label);
        let run = if is_running {
            button("stop-check", "Stop")
                .on_click(cx.listener(|this, _, _, cx| this.session.update(cx, |session, cx| session.stop_check(cx))))
        } else {
            button("run-check", if session.check().is_some() { "Run again" } else { "Run now" })
                .on_click(cx.listener(|this, _, _, cx| this.session.update(cx, |session, cx| session.run_check(cx))))
        };
        let send = has_failed.then(|| {
            button("send-check", "Send to agent").primary().on_click(cx.listener(|this, _, _, cx| {
                cx.emit(CheckDialogEvent::Close);
                this.session.update(cx, |session, cx| session.send_check(cx));
            }))
        });
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::dialog_header("Check", cx.listener(|_, _, _, cx| cx.emit(CheckDialogEvent::Close))))
            .child(
                div()
                    .child(div().font_family(cx.theme().mono_font_family.clone()).child(command))
                    .child(div().mt_1().text_size(theme::SMALL_TEXT).text_color(color).child(summary)),
            )
            .children(self.output.as_ref().map(|output| {
                div()
                    .h(px(360.0))
                    .overflow_hidden()
                    .rounded(theme::CONTROL_RADIUS)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(Editor::new(output).h(relative(1.0)).appearance(false).bordered(false).readonly(true))
            }))
            .child(
                div()
                    .mt_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        button("change-check", "Change…")
                            .ghost()
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(CheckDialogEvent::Change))),
                    )
                    .child(
                        button("no-check", "Turn off")
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| this.turn_off(cx))),
                    )
                    .child(div().flex_1())
                    .child(run)
                    .children(send),
            );
        ui::dialog(px(720.0), content, cx)
    }
}
