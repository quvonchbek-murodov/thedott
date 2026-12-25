use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::models::file_item::file_name;
use thedott_core::services::agent_sessions::limits::{self, Limit};
use thedott_core::services::agent_usage::{self, Tokens, Usage};
use thedott_core::services::app_paths;

use crate::theme;
use crate::ui;

/// The days that can be chosen, today included.
const PERIODS: [(&str, i32); 3] = [("Today", 1), ("Last 7 days", 7), ("Last 30 days", 30)];

/// Shows how many tokens coding agents used on this Mac.
pub struct UsageDialog {
    /// The place in `PERIODS`.
    period: usize,
    /// What was counted so far, for each period.
    counted: [Option<Usage>; PERIODS.len()],
    /// How much of its plan each agent has used.
    limits: Vec<(&'static str, Vec<Limit>)>,
    is_cancelled: Arc<AtomicBool>,
    focus: FocusHandle,
    _counting: Task<()>,
}

impl EventEmitter<DismissEvent> for UsageDialog {}

impl UsageDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.on_release(|this, _| this.is_cancelled.store(true, Ordering::Relaxed)).detach();
        let reading = cx.background_executor().spawn(async { limits::all() });
        cx.spawn(async move |this, cx| {
            let limits = reading.await;
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                this.limits = limits;
                cx.notify();
            });
        })
        .detach();
        let mut this = Self {
            period: 0,
            counted: Default::default(),
            limits: Vec::new(),
            is_cancelled: Arc::default(),
            focus,
            _counting: Task::ready(()),
        };
        this.choose(0, cx);
        this
    }

    fn choose(&mut self, period: usize, cx: &mut Context<Self>) {
        self.period = period;
        cx.notify();
        self.is_cancelled.store(true, Ordering::Relaxed);
        if self.counted[period].is_some() {
            return;
        }
        self.is_cancelled = Arc::default();
        let (is_cancelled, days) = (self.is_cancelled.clone(), PERIODS[period].1);
        let counting = cx.background_executor().spawn(async move { agent_usage::count(days, &is_cancelled) });
        self._counting = cx.spawn(async move |this, cx| {
            let usage = counting.await;
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                this.counted[period] = usage;
                cx.notify();
            });
        });
    }

    fn periods(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let choices = PERIODS.iter().enumerate().map(|(index, (label, _))| {
            ui::segment(label, index == self.period, cx)
                .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)))
                .into_any_element()
        });
        ui::segments(choices.collect(), cx)
    }

    /// Nothing if no agent has told its limits, or if all have been reset since.
    fn limits(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let agents = self.limits.iter().flat_map(|(agent, limits)| limits.iter().map(move |limit| (agent, limit)));
        let rows: Vec<_> =
            agents.filter(|(_, limit)| limit.is_current()).map(|(agent, limit)| limit_row(agent, limit, cx)).collect();
        let title = div().h_7().flex().items_center().font_weight(FontWeight::MEDIUM).child("Limits of your plans");
        (!rows.is_empty()).then(|| div().flex().flex_col().child(title).children(rows))
    }

    fn content(&self, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let Some(usage) = &self.counted[self.period] else {
            return div().text_color(muted).child("Counting…").into_any_element();
        };
        if usage.projects.is_empty() {
            let detail = "Claude Code, Codex, Gemini CLI, OpenCode and Qwen Code recorded no tokens in this period.";
            return ui::empty_state(IconName::Bot, "No usage", detail, cx).into_any_element();
        }
        let all = usage.total.total();
        let projects = usage.projects.iter().enumerate().map(|(index, (path, tokens))| {
            let detail: SharedString = app_paths::abbreviate_home(path).into();
            row(file_name(path).to_string(), tokens, all, cx)
                .id(("project", index))
                .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
        });
        let agents = usage.agents.iter().map(|(agent, tokens)| row(agent.clone(), tokens, all, cx));
        let models = usage.models.iter().map(|(model, tokens)| row(model.clone(), tokens, all, cx));
        div()
            .id(("usage", self.period))
            .size_full()
            .flex()
            .flex_col()
            .gap_5()
            .overflow_y_scroll()
            // One alone would only repeat the total.
            .children((usage.agents.len() > 1).then(|| section("Agents", cx).children(agents)))
            .child(section("Projects", cx).children(projects))
            .child(section("Models", cx).children(models))
            .into_any_element()
    }
}

impl Render for UsageDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let total = self.counted[self.period].as_ref().map(|usage| format!("{} tokens", short(usage.total.total())));
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::dialog_header("Agent usage", cx.listener(|_, _, _, cx| cx.emit(DismissEvent))))
            .children(self.limits(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(self.periods(cx))
                    .child(div().text_size(px(16.0)).font_weight(FontWeight::MEDIUM).children(total)),
            )
            // The dialog stays as high as it is while something else is counted.
            .child(div().h(px(380.0)).child(self.content(cx)))
            .child(div().text_size(theme::SMALL_TEXT).text_color(muted).child(
                "Counted from the files of Claude Code, Codex, Gemini CLI, OpenCode and Qwen Code on this Mac. Old conversations \
                         that Codex has compressed are left out.",
            ));
        ui::dialog(px(680.0), content, cx)
    }
}

/// A title with the names of the columns.
fn section(title: &'static str, cx: &App) -> Div {
    let names = ["Input", "Output", "Cache written", "Cache read", "Total"];
    div().flex_none().flex().flex_col().child(
        div()
            .h_7()
            .flex()
            .items_center()
            .child(div().flex_1().font_weight(FontWeight::MEDIUM).child(title))
            .children(names.map(|name| column(name.into()).text_color(cx.theme().muted_foreground))),
    )
}

fn row(name: String, tokens: &Tokens, all: u64, cx: &App) -> Div {
    let counts = [tokens.input, tokens.output, tokens.cache_written, tokens.cache_read, tokens.total()];
    let part = tokens.total() as f32 / all as f32;
    div()
        .py_1p5()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .child(div().flex_1().min_w_0().truncate().child(name))
                .children(counts.map(|count| column(short(count)))),
        )
        .child(bar(part, None, cx))
}

fn limit_row(agent: &str, limit: &Limit, cx: &App) -> Div {
    let color = theme::limit_color(limit.percent, cx);
    let used = div().w(px(88.0)).flex_none().text_right().child(format!("{}% used", limit.percent));
    div()
        .py_1p5()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .child(div().flex_1().min_w_0().truncate().child(format!("{agent}, {}", limit.period())))
                .child(
                    div()
                        .flex_none()
                        .text_size(theme::SMALL_TEXT)
                        .text_color(cx.theme().muted_foreground)
                        .child(limit.reset()),
                )
                .child(used.text_size(theme::SMALL_TEXT).when_some(color, |used, color| used.text_color(color))),
        )
        .child(bar(f32::from(limit.percent.min(100)) / 100.0, color, cx))
}

/// `None` stands for the usual color.
fn bar(part: f32, color: Option<Hsla>, cx: &App) -> Div {
    let color = color.unwrap_or_else(|| theme::host_color(HostColor::Blue, cx));
    div()
        .h(px(3.0))
        .rounded_full()
        .bg(cx.theme().muted)
        .child(div().h_full().w(relative(part)).rounded_full().bg(color))
}

fn column(text: String) -> Div {
    div().w(px(88.0)).flex_none().text_size(theme::SMALL_TEXT).text_right().child(text)
}

/// With as many digits as say something.
fn short(count: u64) -> String {
    let mut number = count as f64;
    let mut unit = "";
    for next in ["K", "M", "B"] {
        // From here on it would be rounded to 1000.
        if number < 999.5 {
            break;
        }
        number /= 1000.0;
        unit = next;
    }
    let digits = usize::from(number < 99.95 && !unit.is_empty());
    format!("{number:.digits$}{unit}")
}
