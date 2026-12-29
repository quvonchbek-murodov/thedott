use std::rc::Rc;
use std::time::{Duration, SystemTime};

use gpui_kit::assets::IconName;
use gpui_kit::base::{ResizeHandleRenderer, ResizeHandleState};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{EditorState, Position};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::timestamp;

use crate::theme;

const HALF_A_DAY: Duration = Duration::from_secs(12 * 60 * 60);

pub fn icon_button(id: impl Into<ElementId>, icon: impl Into<Icon>, label: &'static str) -> Button {
    Button::new(id).ghost().small().icon(icon.into()).tooltip(label).accessibility_label(label)
}

/// The usual color of a switch that is on hides its thumb in the dark theme.
pub fn switch(id: &'static str) -> Switch {
    Switch::new(id).color(rgb(theme::SWITCH_ON))
}

/// A panel that sits on the window's background.
pub fn card(cx: &App) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(theme::CARD_RADIUS)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
}

/// A dialog in the middle of the window, with everything behind it dimmed.
pub fn dialog(width: Pixels, content: impl IntoElement, cx: &App) -> impl IntoElement {
    // Scrolls in a window that is too low for it.
    overlay(
        popup(cx).id("dialog").w(width).max_w_full().max_h_full().gap_4().p_5().overflow_y_scroll().child(content),
        cx,
    )
}

/// A long dialog, whose buttons stay in view while the rest scrolls.
pub fn dialog_with_buttons(
    width: Pixels,
    content: impl IntoElement,
    buttons: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let content = div().id("dialog").flex_1().min_h_0().p_5().pb_0().overflow_y_scroll().child(content);
    overlay(
        popup(cx)
            .w(width)
            .max_w_full()
            .max_h_full()
            .child(content)
            .child(div().flex_none().px_5().pt_3().pb_5().child(buttons)),
        cx,
    )
}

/// A long dialog, whose title and Close button stay in view while the rest scrolls.
pub fn dialog_with_header(width: Pixels, header: Div, content: impl IntoElement, cx: &App) -> impl IntoElement {
    let content = div().id("dialog").flex_1().min_h_0().px_5().pb_5().overflow_y_scroll().child(content);
    overlay(
        popup(cx).w(width).max_w_full().max_h_full().child(header.flex_none().px_5().pt_5().pb_4()).child(content),
        cx,
    )
}

fn overlay(dialog: impl IntoElement, cx: &App) -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(cx.theme().overlay)
        .occlude()
        .p_4()
        .child(dialog)
}

/// A panel that floats over the window.
pub fn popup(cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .rounded(theme::DIALOG_RADIUS)
        .border_1()
        .border_color(cx.theme().border)
        .bg(if cx.theme().is_dark() { rgb(0x1f1f1f).into() } else { cx.theme().popover })
        .text_color(cx.theme().foreground)
        .text_size(theme::TEXT)
        .shadow_lg()
}

pub fn dialog_title(title: impl Into<SharedString>) -> impl IntoElement {
    div().text_size(px(16.0)).line_height(px(22.0)).font_weight(FontWeight::MEDIUM).child(title.into())
}

/// The keys for an action, as the menus show them.
pub fn shortcut(action: &dyn Action, window: &Window) -> Option<String> {
    // Some only work while the terminal has the keyboard.
    let context = KeyContext::parse("Terminal").ok()?;
    let binding = window.highest_precedence_binding_for_action_in_context(action, context)?;
    Some(binding.keystrokes().iter().map(|keystroke| Kbd::format(keystroke.inner())).collect())
}

/// Where one goes on writing.
pub fn end_of(text: &str) -> Position {
    let last = text.rsplit('\n').next().unwrap_or_default();
    Position::new(text.matches('\n').count() as u32, last.encode_utf16().count() as u32)
}

/// Shows changes in color, one below the other.
pub fn changes_view(changes: String, window: &mut Window, cx: &mut App) -> Entity<EditorState> {
    cx.new(|cx| {
        EditorState::new(window, cx).language("diff").line_number(false).soft_wrap(false).default_value(changes)
    })
}

/// The title of a dialog without a Cancel button.
pub fn dialog_header(
    title: impl Into<SharedString>,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().flex_1().min_w_0().child(dialog_title(title)))
        .child(icon_button("close-dialog", IconName::X, "Close").on_click(on_close))
}

/// One of a few choices beside each other.
pub fn segment(label: &'static str, is_chosen: bool, cx: &App) -> Stateful<Div> {
    div()
        .id(label)
        .px_2p5()
        .py_1()
        .rounded(px(6.0))
        .text_size(theme::SMALL_TEXT)
        .when(is_chosen, |choice| choice.bg(cx.theme().background))
        .when(!is_chosen, |choice| choice.text_color(cx.theme().muted_foreground))
        .child(label)
}

pub fn segments(segments: Vec<AnyElement>, cx: &App) -> Div {
    div().flex_none().flex().gap_0p5().p_0p5().rounded(theme::CONTROL_RADIUS).bg(cx.theme().muted).children(segments)
}

/// Centered text for a panel with nothing to list.
pub fn empty_state(
    icon: impl Into<Icon>,
    title: &'static str,
    detail: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_1()
        .p_6()
        .text_center()
        .child(icon.into().size_5().text_color(cx.theme().muted_foreground))
        .child(div().mt_1().font_weight(FontWeight::MEDIUM).child(title))
        .child(div().text_color(cx.theme().muted_foreground).child(detail.into()))
}

/// The line between two panels, shown only while the pointer is on it. The panels have their own borders.
pub fn resize_line() -> ResizeHandleRenderer {
    Rc::new(|handle, _, cx| {
        let is_idle = handle.state() == ResizeHandleState::Idle;
        Some(div().size_full().when(!is_idle, |line| line.bg(cx.theme().ring)).into_any_element())
    })
}

/// How long ago something was.
pub fn age(time: SystemTime) -> String {
    // A clock that was set back makes it look like the future.
    let minutes = time.elapsed().unwrap_or_default().as_secs() / 60;
    match minutes {
        0 => "Now".into(),
        1..60 => format!("{minutes} min"),
        60..1440 => format!("{} h", minutes / 60),
        1440..2880 => "1 day".into(),
        _ => format!("{} days", minutes / 1440),
    }
}

/// The time of the day, or how long ago it was if that would be ambiguous.
pub fn clock(time: SystemTime) -> String {
    let is_recent = time.elapsed().is_ok_and(|elapsed| elapsed < HALF_A_DAY);
    is_recent.then(|| timestamp::clock(time)).flatten().unwrap_or_else(|| format!("{} ago", age(time)))
}

/// Less important text.
pub fn small(cx: &App) -> Div {
    div().text_size(theme::SMALL_TEXT).text_color(cx.theme().muted_foreground)
}
