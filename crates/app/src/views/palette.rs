use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::{theme, ui};

actions!(palette, [SelectPrevious, SelectNext]);

/// Set as the key context of a view that shows a palette.
pub const CONTEXT: &str = "Palette";

pub fn bind_keys(cx: &mut App) {
    // The text field would use these to move its cursor.
    let context = Some("Palette > Input");
    cx.bind_keys([
        KeyBinding::new("up", SelectPrevious, context),
        KeyBinding::new("down", SelectNext, context),
        KeyBinding::new("ctrl-p", SelectPrevious, context),
        KeyBinding::new("ctrl-n", SelectNext, context),
    ]);
}

/// A text field over a list of what it finds.
pub fn panel(input: &Entity<InputState>, scroll: &ScrollHandle, rows: Vec<AnyElement>, hint: &str, cx: &App) -> Div {
    let theme = cx.theme();
    ui::popup(cx)
        .w(px(600.0))
        .max_w_full()
        .min_h_0()
        .max_h(px(440.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex_none()
                .p_1p5()
                .border_b_1()
                .border_color(theme.border)
                .child(Input::new(input).appearance(false)),
        )
        .child(
            div()
                .id("matches")
                .flex_1()
                .min_h_0()
                .p_1p5()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .children(rows),
        )
        .child(
            div()
                .flex_none()
                .px_4()
                .py_2()
                .border_t_1()
                .border_color(theme.border)
                .text_size(theme::SMALL_TEXT)
                .text_color(theme.muted_foreground)
                .child(hint.to_string()),
        )
}

/// Dims the window behind a palette.
pub fn backdrop(cx: &App) -> Div {
    div()
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .items_center()
        .pt(px(88.0))
        .px_4()
        .pb_4()
        .bg(cx.theme().overlay)
        .occlude()
}

pub fn row(index: usize, is_selected: bool, cx: &App) -> Stateful<Div> {
    let (active, hover) = (cx.theme().list_active, cx.theme().list_hover);
    div()
        .id(index)
        .flex_none()
        .h(px(32.0))
        .px_2()
        .flex()
        .items_center()
        .gap_2()
        .rounded(theme::CONTROL_RADIUS)
        .when(is_selected, |row| row.bg(active))
        .when(!is_selected, |row| row.hover(|style| style.bg(hover)))
}

pub fn empty(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div().px_2().py_1p5().text_color(cx.theme().muted_foreground).child(text.into()).into_any_element()
}
