use std::sync::Arc;
use std::sync::atomic::Ordering;

use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{Editor, EditorState, Position};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::ci_log::Log;
use thedott_core::services::pipeline::{self, Check};

use super::{PipelineDialog, small_button};
use crate::ui::icon_button;
use crate::{theme, ui};

/// The log of a failed check that is open in the dialog.
pub(super) struct ShownLog {
    pub name: String,
    pub url: Option<String>,
    /// Missing while it is loaded.
    pub content: Option<Result<(Log, Entity<EditorState>), String>>,
}

impl PipelineDialog {
    pub(super) fn show_log(&mut self, check: &Check, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = check.log.clone() else { return };
        self.log = Some(ShownLog { name: check.name.clone(), url: check.url.clone(), content: None });
        self.is_log_cancelled.store(true, Ordering::Relaxed);
        self.is_log_cancelled = Arc::default();
        cx.notify();
        let (folder, is_cancelled) = (self.folder.clone(), self.is_log_cancelled.clone());
        let loading = cx.background_executor().spawn(async move { pipeline::log(&folder, &place, &is_cancelled) });
        // A newer one replaces it.
        self._loading_log = cx.spawn_in(window, async move |this, cx| {
            let log = loading.await;
            // Fails only if the dialog has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                let content = log.map(|log| {
                    let text = log.shown();
                    let editor = cx.new(|cx| {
                        let mut editor =
                            EditorState::new(window, cx).line_number(false).soft_wrap(true).default_value(text.clone());
                        // Without marked errors, the end says most about what went wrong.
                        if log.errors.is_empty() {
                            let last = Position::new(text.lines().count().saturating_sub(1) as u32, 0);
                            editor.set_cursor_position(last, window, cx);
                        }
                        editor
                    });
                    (log, editor)
                });
                if let Some(shown) = &mut this.log {
                    shown.content = Some(content);
                }
                cx.notify();
            });
        });
    }

    pub(super) fn close_log(&mut self, cx: &mut Context<Self>) {
        self.is_log_cancelled.store(true, Ordering::Relaxed);
        self.log = None;
        cx.notify();
    }

    pub(super) fn send_log(&self, cx: &mut Context<Self>) {
        if let Some(ShownLog { name, content: Some(Ok((log, _))), .. }) = &self.log {
            self.send(log.message(name), cx);
        }
    }

    pub(super) fn log_view(&self, log: &ShownLog, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let step = match &log.content {
            Some(Ok((log, _))) => log.step.clone(),
            _ => None,
        };
        let content = match &log.content {
            None => div().text_color(muted).child("Loading the log…").into_any_element(),
            Some(Err(error)) => div().text_color(muted).child(error.clone()).into_any_element(),
            Some(Ok((_, editor))) => div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .rounded(theme::CONTROL_RADIUS)
                .border_1()
                .border_color(cx.theme().border)
                .child(Editor::new(editor).h(relative(1.0)).appearance(false).bordered(false).readonly(true))
                .into_any_element(),
        };
        let open = log
            .url
            .clone()
            .map(|url| small_button("open-log", "Open in browser").on_click(move |_, _, cx| cx.open_url(&url)));
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        icon_button("close-log", IconName::ChevronLeft, "Back")
                            .on_click(cx.listener(|this, _, _, cx| this.close_log(cx))),
                    )
                    .child(div().flex_none().max_w(relative(0.5)).truncate().child(log.name.clone()))
                    .child(ui::small(cx).flex_1().min_w_0().truncate().children(step))
                    .children(open),
            )
            .child(content)
            .into_any_element()
    }
}
