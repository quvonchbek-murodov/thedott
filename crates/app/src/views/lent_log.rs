use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, IconName};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::services::lent_server::{self, LentEnd, LentRun};
use thedott_core::services::plain_text::without_disguises;
use thedott_core::services::{quick_match, risky_commands, timestamp};

use super::monitor_pane::action;
use super::palette::{self, SelectNext, SelectPrevious};
use crate::{theme, ui};

const SHOWN: usize = 200;

pub struct DismissLentLog;

/// Lists the commands that agents ran on servers through the logins they were lent.
pub struct LentLog {
    /// Missing until read.
    runs: Option<Vec<LentRun>>,
    input: Entity<InputState>,
    /// Places in the list.
    matches: Vec<usize>,
    selected: usize,
    scroll: ScrollHandle,
    _loading: Task<()>,
}

impl EventEmitter<DismissLentLog> for LentLog {}

impl LentLog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search what agents did on servers"));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.update_matches(cx);
                this.select(0, cx);
            }
            InputEvent::PressEnter { .. } => this.copy(this.selected, cx),
            _ => {}
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        let reading = cx.background_executor().spawn(async { lent_server::log() });
        let loading = cx.spawn(async move |this, cx| {
            let runs = reading.await;
            // Fails only if the list has closed.
            let _ = this.update(cx, |this, cx| {
                this.runs = Some(runs);
                this.update_matches(cx);
                cx.notify();
            });
        });
        Self { runs: None, input, matches: Vec::new(), selected: 0, scroll: ScrollHandle::new(), _loading: loading }
    }

    fn update_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_lowercase();
        let is_match = |run: &LentRun| {
            quick_match::rank(&query, &run.command.to_lowercase(), &run.server.to_lowercase())
                .is_some_and(|rank| rank < 4)
        };
        let runs = self.runs.iter().flatten().enumerate();
        self.matches = runs.filter(|(_, run)| is_match(run)).map(|(index, _)| index).collect();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn run(&self, index: usize) -> Option<&LentRun> {
        self.runs.as_ref()?.get(*self.matches.get(index)?)
    }

    fn copy(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(command) = self.run(index).map(|run| run.command.clone()) {
            cx.write_to_clipboard(ClipboardItem::new_string(command));
            cx.emit(DismissLentLog);
        }
    }

    /// Everything that is found, the first one first.
    fn copy_all(&self, cx: &mut Context<Self>) {
        let runs = (0..self.matches.len()).rev().filter_map(|index| self.run(index));
        let lines = runs.map(|run| {
            let time = timestamp::day_and_clock(started(run)).unwrap_or_default();
            format!("{}, {time}: {}\n    {}\n", run.server, end(run).0, run.command)
        });
        cx.write_to_clipboard(ClipboardItem::new_string(lines.collect()));
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let run = self.run(index)?;
        let command = without_disguises(&run.command);
        let (result, is_bad) = end(run);
        let risk = risky_commands::risk(&run.command);
        let warning = risk.map(|_| {
            let color = theme::host_color(HostColor::Orange, cx);
            Icon::new(IconName::TriangleAlert).size_3p5().flex_none().text_color(color)
        });
        let result = div().flex_none().when(is_bad, |result| result.text_color(cx.theme().danger)).child(result);
        let detail =
            ui::small(cx).flex().gap_2().child(result).child(div().min_w_0().truncate().child(run.server.clone()));
        let tooltip = risk.map(|risk| format!("{risk}\n{command}")).unwrap_or_else(|| command.clone());
        let row = palette::row(index, index == self.selected, cx)
            .h(px(48.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().font_family(cx.theme().mono_font_family.clone()).child(command))
                    .child(detail),
            )
            .children(warning)
            .child(ui::small(cx).flex_none().w(px(64.0)).text_right().child(ui::age(started(run))))
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| this.copy(index, cx)));
        Some(row.into_any_element())
    }
}

impl Render for LentLog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows: Vec<_> = (0..self.matches.len().min(SHOWN)).filter_map(|index| self.row(index, cx)).collect();
        if rows.is_empty() {
            rows.push(match &self.runs {
                None => palette::empty("Reading what was run…", cx),
                Some(runs) if runs.is_empty() => palette::empty(
                    "Nothing yet. Right-click the terminal of a server in the sidebar to let an agent use it.",
                    cx,
                ),
                Some(_) => palette::empty("Nothing matches", cx),
            });
        }
        let copy = action("Copy all", "copy-lent-log")
            .disabled(self.matches.is_empty())
            .on_click(cx.listener(|this, _, _, cx| this.copy_all(cx)));
        let note = "Only what agents ran with the command they got from this app, in the last 30 days";
        let footer = ui::small(cx)
            .flex_none()
            .pl_4()
            .pr_2()
            .py_1p5()
            .border_t_1()
            .border_color(cx.theme().border)
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().child(note))
            .child(copy);
        palette::backdrop(cx)
            .key_context(palette::CONTEXT)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(DismissLentLog)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select(this.selected.saturating_sub(1), cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.select((this.selected + 1).min(this.matches.len().min(SHOWN).saturating_sub(1)), cx);
            }))
            .child(palette::panel(&self.input, &self.scroll, rows, "↩ Copy the command", cx).child(footer))
    }
}

fn started(run: &LentRun) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(run.started)
}

/// How it ended, and whether that deserves a look.
fn end(run: &LentRun) -> (String, bool) {
    match run.end {
        LentEnd::Unknown => ("Not finished".into(), false),
        LentEnd::Stopped => ("Stopped waiting. It may still run there.".into(), true),
        LentEnd::Refused => ("Not run, because it could change something".into(), true),
        LentEnd::NotAllowed => ("Not run, because you didn’t allow it".into(), true),
        LentEnd::Exited { status: 0, seconds: 0 } => ("Done".into(), false),
        LentEnd::Exited { status: 0, seconds } => (format!("Done in {seconds} s"), false),
        LentEnd::Exited { status, .. } => (format!("Exit {status}"), true),
    }
}
