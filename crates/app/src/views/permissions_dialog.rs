use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::ui;

/// The bits that say who may read, write and run a file. The others, such as "sticky", are kept as they are.
const SHOWN: u32 = 0o777;

type Commit = Box<dyn Fn(u32, &mut Window, &mut App)>;

/// Chooses who may do what with a file or folder.
pub struct PermissionsDialog {
    title: String,
    is_directory: bool,
    permissions: u32,
    focus: FocusHandle,
    commit: Commit,
}

impl EventEmitter<DismissEvent> for PermissionsDialog {}

impl PermissionsDialog {
    pub fn new(
        title: String,
        is_directory: bool,
        permissions: u32,
        commit: Commit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self { title, is_directory, permissions, focus, commit }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        (self.commit)(self.permissions, window, cx);
    }

    fn row(&self, label: &'static str, shift: u32, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let run = if self.is_directory { "Enter" } else { "Run" };
        div()
            .flex()
            .items_center()
            .child(div().w(px(90.0)).text_color(cx.theme().muted_foreground).child(label))
            .children([("Read", 0o4), ("Write", 0o2), (run, 0o1)].map(|(action, bit)| {
                let bit = bit << shift;
                div().w(px(80.0)).child(
                    Checkbox::new(SharedString::from(format!("{label}-{action}")))
                        .label(action)
                        .accessibility_label(format!("{label}: {action}"))
                        .checked(self.permissions & bit != 0)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.permissions ^= bit;
                            cx.notify();
                        })),
                )
            }))
    }
}

impl Render for PermissionsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_3()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| match event.keystroke.key.as_str() {
                // A button that has the keyboard answers Return itself.
                "enter" if this.focus.is_focused(window) => this.submit(window, cx),
                _ => {}
            }))
            .child(ui::dialog_title(self.title.clone()))
            .child(self.row("Owner", 6, cx))
            .child(self.row("Group", 3, cx))
            .child(self.row("Everyone", 0, cx))
            .child(
                div()
                    .mt_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("chmod {:03o}", self.permissions & SHOWN)),
                    )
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
                            .label("Save")
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            );
        ui::dialog(px(380.0), content, cx)
    }
}
