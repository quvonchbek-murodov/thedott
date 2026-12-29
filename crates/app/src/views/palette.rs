use std::ops::Range;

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

/// A text field over a list of what it finds. `hint` says what the keys do with the selected row, if there is one.
pub fn panel(input: &Entity<InputState>, list: impl IntoElement, hint: Option<&str>, cx: &App) -> Div {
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
        .child(list)
        .children(hint.map(|hint| {
            div()
                .flex_none()
                .px_4()
                .py_2()
                .border_t_1()
                .border_color(theme.border)
                .text_size(theme::SMALL_TEXT)
                .text_color(theme.muted_foreground)
                .child(hint.to_string())
        }))
}

pub fn list(scroll: &ScrollHandle, rows: Vec<AnyElement>) -> impl IntoElement {
    div()
        .id("matches")
        .flex_1()
        .min_h_0()
        .p_1p5()
        .flex()
        .flex_col()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .children(rows)
}

/// Rows of the same height, of which only those in sight are drawn. Without any, `empty` takes their place.
pub fn long_list<T: 'static>(
    count: usize,
    scroll: &UniformListScrollHandle,
    row: fn(&T, usize, &mut Context<T>) -> Option<AnyElement>,
    empty: AnyElement,
    cx: &mut Context<T>,
) -> AnyElement {
    if count == 0 {
        return div().p_1p5().child(empty).into_any_element();
    }
    let rows = cx.processor(move |this: &mut T, range: Range<usize>, _, cx| {
        range.filter_map(|index| row(this, index, cx)).collect::<Vec<_>>()
    });
    uniform_list("matches", count, rows)
        .track_scroll(scroll)
        .with_sizing_behavior(ListSizingBehavior::Infer)
        .flex_1()
        .min_h_0()
        .p_1p5()
        .into_any_element()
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
        .w_full()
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
