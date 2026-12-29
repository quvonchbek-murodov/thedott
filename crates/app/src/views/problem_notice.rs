use gpui_kit::component::ActiveTheme;
use gpui_kit::component::button::Button;
use gpui_kit::component::{Sizable, Size};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::user_tool::Problem;

use crate::theme;

/// What went wrong, with a button for the command that may help.
pub fn problem_notice(
    problem: &Problem,
    on_command: impl Fn(&str, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let command = problem.command.clone().map(|command| {
        let shown = command.clone();
        div()
            .mt_2()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(theme::SMALL_TEXT)
                    .child(shown),
            )
            .child(
                Button::new("problem-command")
                    .with_size(Size::Small)
                    .label("Put at the prompt")
                    .on_click(move |_, window, cx| on_command(&command, window, cx)),
            )
    });
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().font_weight(FontWeight::MEDIUM).child(problem.title.clone()))
        .child(div().text_color(cx.theme().muted_foreground).child(problem.detail.clone()))
        .children(command)
}
