use std::collections::HashMap;
use std::time::{Duration, UNIX_EPOCH};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, IconName};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::models::file_item::file_name;
use thedott_core::services::HostStore;
use thedott_core::services::lent_server;
use thedott_core::services::plain_text::without_disguises;
use thedott_core::services::timeline::{self, Entry};
use thedott_core::services::{quick_match, risky_commands, timestamp};

use super::monitor_pane::action;
use super::palette::{self, SelectNext, SelectPrevious};
use crate::{theme, ui};

const SHOWN: usize = 200;

pub struct DismissTimeline;

/// How far back it goes, in hours.
const PERIODS: [(&str, u64); 5] =
    [("Last hour", 1), ("Last 4 hours", 4), ("Last 24 hours", 24), ("Last 7 days", 7 * 24), ("Last 30 days", 30 * 24)];

/// Whose commands are listed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Everybody,
    User,
    Agents,
}

impl Who {
    fn label(self) -> &'static str {
        match self {
            Self::Everybody => "You and agents",
            Self::User => "Only you",
            Self::Agents => "Only agents",
        }
    }
}

/// Lists what was run in all terminals, and by agents on the servers they were lent.
pub struct Timeline {
    who: Who,
    hours: u64,
    /// The servers as commands name them, with the names they were saved under.
    names: HashMap<String, String>,
    /// Missing until read.
    runs: Option<Vec<Entry>>,
    input: Entity<InputState>,
    /// Places in the list.
    matches: Vec<usize>,
    selected: usize,
    scroll: ScrollHandle,
    _loading: Task<()>,
}

impl EventEmitter<DismissTimeline> for Timeline {}

impl Timeline {
    pub fn new(who: Who, hosts: &Entity<HostStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search what was run, or where"));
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
        let reading = cx.background_executor().spawn(async { timeline::entries() });
        let loading = cx.spawn(async move |this, cx| {
            let runs = reading.await;
            // Fails only if the list has closed.
            let _ = this.update(cx, |this, cx| {
                this.runs = Some(runs);
                this.update_matches(cx);
                cx.notify();
            });
        });
        let names =
            hosts.read(cx).hosts().iter().map(|host| (host.summary(), host.display_name().to_string())).collect();
        let hours = if who == Who::Agents { 30 * 24 } else { 24 };
        Self {
            who,
            hours,
            names,
            runs: None,
            input,
            matches: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            _loading: loading,
        }
    }

    fn update_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_lowercase();
        let oldest = lent_server::now().saturating_sub(self.hours * 60 * 60);
        let is_match = |run: &Entry| {
            let is_listed = match self.who {
                Who::Everybody => true,
                Who::User => !run.is_by_agent(),
                Who::Agents => run.is_by_agent(),
            };
            is_listed
                && run.started >= oldest
                && quick_match::rank(&query, &run.command.to_lowercase(), &self.place(run).to_lowercase())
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

    fn run(&self, index: usize) -> Option<&Entry> {
        self.runs.as_ref()?.get(*self.matches.get(index)?)
    }

    fn copy(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(command) = self.run(index).map(|run| run.command.clone()) {
            cx.write_to_clipboard(ClipboardItem::new_string(command));
            cx.emit(DismissTimeline);
        }
    }

    /// The name of the computer, and the folder if it is known.
    fn place(&self, run: &Entry) -> String {
        let name = if run.place.is_empty() { "This Mac" } else { self.names.get(&run.place).unwrap_or(&run.place) };
        match file_name(&run.directory) {
            "" => name.to_string(),
            folder => format!("{name}, {folder}"),
        }
    }

    /// Everything that is found, the first one first.
    fn copy_all(&self, cx: &mut Context<Self>) {
        let runs = (0..self.matches.len()).rev().filter_map(|index| self.run(index)).map(|run| {
            let place = self.names.get(&run.place).unwrap_or(&run.place).clone();
            Entry { place, ..run.clone() }
        });
        cx.write_to_clipboard(ClipboardItem::new_string(timeline::as_markdown(&runs.collect::<Vec<_>>())));
    }

    fn who_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (this, current) = (cx.entity(), self.who);
        action(current.label(), "timeline-who").dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            [Who::Everybody, Who::User, Who::Agents].into_iter().fold(menu, |menu, who| {
                let this = this.clone();
                menu.item(PopupMenuItem::new(who.label()).checked(who == current).on_click(move |_, _, cx| {
                    this.update(cx, |this, cx| {
                        this.who = who;
                        this.update_matches(cx);
                        this.select(0, cx);
                    });
                }))
            })
        })
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let run = self.run(index)?;
        let command = without_disguises(&run.command);
        let (result, is_bad) = run.result();
        let risk = risky_commands::risk(&run.command);
        let warning = risk.map(|_| {
            let color = theme::host_color(HostColor::Orange, cx);
            Icon::new(IconName::TriangleAlert).size_3p5().flex_none().text_color(color)
        });
        let result = div().flex_none().when(is_bad, |result| result.text_color(cx.theme().danger)).child(result);
        let detail =
            ui::small(cx).flex().gap_2().child(result).child(div().min_w_0().truncate().child(self.place(run)));
        let tooltip = risk.map(|risk| format!("{risk}\n{command}")).unwrap_or_else(|| command.clone());
        let time = timestamp::day_and_clock(UNIX_EPOCH + Duration::from_secs(run.started)).unwrap_or_default();
        let agent = run
            .is_by_agent()
            .then(|| Icon::new(IconName::Bot).size_3p5().flex_none().text_color(cx.theme().muted_foreground));
        let row = palette::row(index, index == self.selected, cx)
            .h(px(48.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(command.replace('\n', " ⏎ ")),
                    )
                    .child(detail),
            )
            .children(warning)
            .children(agent)
            .child(ui::small(cx).flex_none().child(time))
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| this.copy(index, cx)));
        Some(row.into_any_element())
    }
}

impl Render for Timeline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows: Vec<_> = (0..self.matches.len().min(SHOWN)).filter_map(|index| self.row(index, cx)).collect();
        if rows.is_empty() {
            rows.push(match &self.runs {
                None => palette::empty("Reading what was run…", cx),
                Some(runs) if runs.is_empty() => {
                    palette::empty("Nothing yet. Commands are listed here once they have ended.", cx)
                }
                Some(_) if self.who == Who::Agents => palette::empty(
                    "Nothing here. Right-click the terminal of a server in the sidebar to let an agent use it.",
                    cx,
                ),
                Some(_) => palette::empty("Nothing matches in this time", cx),
            });
        }
        let copy = action("Copy as Markdown", "copy-timeline")
            .tooltip("Copies everything that is found, for a report")
            .disabled(self.matches.is_empty())
            .on_click(cx.listener(|this, _, _, cx| this.copy_all(cx)));
        let footer = ui::small(cx)
            .flex_none()
            .px_2()
            .py_1p5()
            .border_t_1()
            .border_color(cx.theme().border)
            .flex()
            .items_center()
            .gap_2()
            .child(period_menu(self.hours, cx, |this, hours, cx| {
                this.hours = hours;
                this.update_matches(cx);
                this.select(0, cx);
            }))
            .child(self.who_menu(cx))
            .child(div().flex_1())
            .child(copy);
        palette::backdrop(cx)
            .key_context(palette::CONTEXT)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(DismissTimeline)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select(this.selected.saturating_sub(1), cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.select((this.selected + 1).min(this.matches.len().min(SHOWN).saturating_sub(1)), cx);
            }))
            .child(palette::panel(&self.input, &self.scroll, rows, "↩ Copy the command", cx).child(footer))
    }
}

/// Chooses how many hours are listed.
pub(super) fn period_menu<T: 'static>(
    current: u64,
    cx: &mut Context<T>,
    choose: fn(&mut T, u64, &mut Context<T>),
) -> impl IntoElement + use<T> {
    let this = cx.entity();
    let label = PERIODS.iter().find(|(_, hours)| *hours == current).map_or("", |(label, _)| label);
    action(label, "period").dropdown_caret(true).dropdown_menu(move |menu, _, _| {
        PERIODS.into_iter().fold(menu, |menu, (label, hours)| {
            let this = this.clone();
            menu.item(
                PopupMenuItem::new(label)
                    .checked(hours == current)
                    .on_click(move |_, _, cx| this.update(cx, |this, cx| choose(this, hours, cx))),
            )
        })
    })
}
