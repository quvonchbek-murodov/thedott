use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Selectable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::services::log_lines::{Entry, Level};
use thedott_core::services::plain_text::without_disguises;

use crate::session::{Log, LogTimeline, Session, SessionEvent};
use crate::theme;
use crate::ui::{self, icon_button};

const TIME_WIDTH: Pixels = px(92.0);
const COUNT_WIDTH: Pixels = px(44.0);
const TIMELINE_HEIGHT: f32 = 20.0;
const MOST_VALUES: usize = 200;
/// Of what belongs to one message. All of it is drawn at once.
const MOST_LINES: usize = 200;

/// What a command prints, as a log. Clicking a message shows all that belongs to it.
#[derive(IntoElement)]
pub struct LogPane {
    session: Entity<Session>,
    log: Entity<Log>,
}

impl LogPane {
    pub fn new(session: Entity<Session>, log: Entity<Log>) -> Self {
        Self { session, log }
    }

    fn header(&self, cx: &App) -> impl IntoElement + use<> {
        let log = self.log.read(cx);
        let levels = [("All", None), ("Warnings", Some(Level::Warning)), ("Errors", Some(Level::Error))];
        let levels = levels.map(|(label, level)| {
            let (is_chosen, log) = (log.level() == level, self.log.clone());
            ui::segment(label, is_chosen, cx)
                .on_click(move |_, _, cx| log.update(cx, |log, cx| log.set_level(level, cx)))
                .into_any_element()
        });
        let (count, errors) = log.counts();
        let messages = if count == 1 { "1 message".into() } else { format!("{count} messages") };
        let errors = match errors {
            0 => String::new(),
            1 => ", 1 error".into(),
            count => format!(", {count} errors"),
        };
        let state = if log.is_running(cx) { ", live" } else { "" };
        let (grouped, sent, sender) = (self.log.clone(), self.log.clone(), self.session.clone());
        let (session, watched) = (self.session.clone(), self.log.clone());
        let choices = div()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(230.0)).min_w(px(80.0)).child(Input::new(&log.filter).small().cleanable(true)))
            .child(ui::segments(levels.into(), cx))
            .child(
                Checkbox::new("group-similar")
                    .label("Group similar")
                    .checked(log.is_grouped())
                    .on_click(move |_, _, cx| grouped.update(cx, |log, cx| log.toggle_groups(cx))),
            );
        let actions = div()
            .flex_auto()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::SMALL_TEXT)
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{messages}{errors}{state}")),
            )
            .child(
                Button::new("watch-log")
                    .small()
                    .ghost()
                    .icon(IconName::Bell)
                    .label("Tell me")
                    .tooltip("Notifies you when another message fits this filter")
                    .selected(log.is_watched())
                    .on_click(move |_, _, cx| watched.update(cx, |log, cx| log.toggle_watch(cx))),
            )
            .child(
                Button::new("send-log")
                    .small()
                    .ghost()
                    .icon(IconName::Bot)
                    .label("Send to agent")
                    .tooltip("Sends what is shown, similar messages only once")
                    .disabled(count == 0)
                    .on_click(move |_, _, cx| {
                        let text = sent.read(cx).summary(cx);
                        sender.update(cx, |_, cx| cx.emit(SessionEvent::Send(text)));
                    }),
            )
            .child(icon_button("close-log", IconName::X, "Close").on_click(move |_, window, cx| {
                session.update(cx, |session, cx| session.toggle_log(window, cx));
            }));
        // In a narrow pane, they take two rows.
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .p_1p5()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(choices)
            .child(actions)
    }
}

impl LogPane {
    /// What the messages are narrowed down to, and when they came. `None` if there is nothing to tell.
    fn tools(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let log = self.log.read(cx);
        let has_menu = !log.names().is_empty() || log.counted().is_some();
        if !has_menu && log.conditions().is_empty() && log.timeline().is_none() {
            return None;
        }
        let conditions = log.conditions().iter().enumerate().map(|(index, (name, value))| {
            let log = self.log.clone();
            chip(("condition", index), format!("{name}: {}", without_disguises(value)), cx)
                .on_click(move |_, _, cx| log.update(cx, |log, cx| log.drop_condition(index, cx)))
        });
        let period = log.period().map(|(from, to)| {
            let log = self.log.clone();
            chip(("period", 0), format!("{} to {}", clock(from), clock(to)), cx)
                .on_click(move |_, _, cx| log.update(cx, |log, cx| log.set_period(None, cx)))
        });
        let row = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .px_1p5()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .when(has_menu, |row| row.child(self.count_menu(cx)))
            .children(conditions)
            .children(period)
            .child(div().flex_1())
            .children(log.timeline().map(|timeline| self.timeline(timeline, cx)));
        Some(row)
    }

    fn count_menu(&self, cx: &App) -> impl IntoElement + use<> {
        let shown = self.log.read(cx);
        let counted = shown.counted().map(|(name, _)| name.clone());
        let names: Vec<_> = shown.names().to_vec();
        let label = counted.as_ref().map_or("Count by".into(), |name| format!("Count by {name}"));
        let log = self.log.clone();
        Button::new("count-by")
            .small()
            .ghost()
            .label(label)
            .tooltip("Shows how often each value of a field comes")
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let item = |label: SharedString, name: Option<String>| {
                    let (log, is_chosen) = (log.clone(), name == counted);
                    PopupMenuItem::new(label).checked(is_chosen).on_click(move |_, _, cx| {
                        log.update(cx, |log, cx| log.count(name.clone(), cx));
                    })
                };
                let menu = menu.item(item("Show messages".into(), None)).separator();
                names.iter().fold(menu, |menu, name| menu.item(item(name.clone().into(), Some(name.clone()))))
            })
    }

    /// Bars of how many messages came when, with the errors in red. Clicking one shows only those.
    fn timeline(&self, timeline: &LogTimeline, cx: &App) -> impl IntoElement + use<> {
        let most = timeline.steps.iter().map(|(all, _)| *all).max().unwrap_or_default().max(1);
        let height = |count: usize| px(count as f32 / most as f32 * TIMELINE_HEIGHT).max(px(1.0));
        let period = self.log.read(cx).period();
        let (danger, muted, hover) = (cx.theme().danger, cx.theme().muted_foreground, cx.theme().list_hover);
        let bars = timeline.steps.iter().enumerate().map(|(index, (all, errors))| {
            let from = timeline.start + index as u32 * timeline.step;
            let part = (from, from + timeline.step);
            // While the log grows, its parts get longer.
            let is_left_out = period.is_some_and(|(from, to)| part.1 <= from || to <= part.0);
            let errors_text = if *errors > 0 { format!(", {errors} of them errors") } else { String::new() };
            let tooltip = format!("{all} from {} to {}{errors_text}", clock(part.0), clock(part.1));
            let (log, is_empty) = (self.log.clone(), *all == 0);
            div()
                .id(("log-step", index))
                .h_full()
                .w(px(4.0))
                .flex()
                .flex_col()
                .justify_end()
                .hover(|bar| bar.bg(hover))
                .when(is_left_out, |bar| bar.opacity(0.4))
                .when(all > errors, |bar| bar.child(div().h(height(all - errors)).bg(muted)))
                .when(*errors > 0, |bar| bar.child(div().h(height(*errors)).bg(danger)))
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                .on_click(move |_, _, cx| {
                    let period = (period != Some(part) && !is_empty).then_some(part);
                    log.update(cx, |log, cx| log.set_period(period, cx));
                })
        });
        let end = timeline.start + timeline.steps.len() as u32 * timeline.step;
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .child(ui::small(cx).child(clock(timeline.start)))
            .child(div().h(px(TIMELINE_HEIGHT)).flex().gap(px(1.0)).children(bars.collect::<Vec<_>>()))
            .child(ui::small(cx).child(clock(end)))
    }

    /// How often each value of a field comes. Clicking one shows its messages.
    fn values(&self, name: &str, values: &[(String, usize)], cx: &App) -> impl IntoElement + use<> {
        let most = values.first().map_or(1, |(_, count)| *count);
        let hover = cx.theme().list_hover;
        let rows = values.iter().take(MOST_VALUES).enumerate().map(|(index, (value, count))| {
            let (log, chosen) = (self.log.clone(), (name.to_string(), value.clone()));
            let part = *count as f32 / most as f32;
            let shown = if value.is_empty() { "(empty)".into() } else { without_disguises(value) };
            div()
                .id(("log-value", index))
                .flex_none()
                .px_3()
                .py_0p5()
                .flex()
                .items_center()
                .gap_3()
                .hover(|row| row.bg(hover))
                .on_click(move |_, _, cx| log.update(cx, |log, cx| log.require(chosen.clone(), cx)))
                .child(div().w(COUNT_WIDTH).flex_none().text_right().child(count.to_string()))
                .child(
                    div()
                        .w(px(120.0))
                        .h(px(6.0))
                        .flex_none()
                        .child(div().h_full().w(relative(part)).min_w(px(2.0)).rounded_full().bg(cx.theme().link)),
                )
                .child(div().flex_1().min_w_0().truncate().child(shown))
        });
        let rows: Vec<_> = rows.collect();
        let left_out = values.len().saturating_sub(MOST_VALUES);
        div()
            .id("log-values")
            .flex_1()
            .min_h_0()
            .py_1()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(theme::SMALL_TEXT)
            .children(rows)
            .children(
                (left_out > 0).then(|| ui::small(cx).px_3().child(format!("{left_out} rarer ones aren’t shown."))),
            )
    }
}

/// A part of the filter that goes away when it is clicked.
fn chip(id: (&'static str, usize), text: String, cx: &App) -> Stateful<Div> {
    let tooltip = text.clone();
    div()
        .id(id)
        .max_w(px(260.0))
        .px_2()
        .py_0p5()
        .flex()
        .items_center()
        .gap_1()
        .rounded(theme::CONTROL_RADIUS)
        .bg(cx.theme().muted)
        .text_size(theme::SMALL_TEXT)
        .child(div().min_w_0().truncate().child(text))
        .child(Icon::new(IconName::X).size_3().flex_none())
        .tooltip(move |window, cx| Tooltip::new(format!("{tooltip}\nClick to remove")).build(window, cx))
}

/// Seconds since the start of a day as a time of the day.
fn clock(moment: u32) -> String {
    format!("{:02}:{:02}:{:02}", moment / 3600 % 24, moment / 60 % 60, moment % 60)
}

impl RenderOnce for LogPane {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        self.log.update(cx, |log, cx| log.drawn(cx));
        let log = self.log.read(cx);
        let is_empty = log.counts().0 == 0;
        let values =
            log.counted().filter(|_| !is_empty).map(|(name, values)| self.values(name, values, cx).into_any_element());
        let rows = {
            let log = self.log.clone();
            move |index: usize, _: &mut Window, cx: &mut App| row(&log, index, cx)
        };
        div().size_full().flex().flex_col().child(self.header(cx)).children(self.tools(cx)).child(
            if let Some(values) = values {
                values
            } else if is_empty {
                let title = if log.is_running(cx) { "Nothing yet" } else { "Nothing found" };
                ui::empty_state(IconName::Search, title, log.command().to_string(), cx).into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .py_1()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(theme::SMALL_TEXT)
                    .child(list(log.list.clone(), rows).size_full())
                    .into_any_element()
            },
        )
    }
}

fn row(log: &Entity<Log>, index: usize, cx: &App) -> AnyElement {
    let shown = log.read(cx);
    let Some((entry, row)) = shown.row(index) else { return Empty.into_any_element() };
    let muted = cx.theme().muted_foreground;
    let (hover, is_opened, is_grouped) = (cx.theme().list_hover, shown.is_opened(entry), shown.is_grouped());
    let color = match entry.level {
        Some(Level::Error) => Some(cx.theme().danger),
        Some(Level::Warning) => Some(theme::host_color(HostColor::Orange, cx)),
        _ => None,
    };
    let toggled = log.clone();
    let line = div()
        .id(("log-row", index))
        .px_3()
        .py_0p5()
        .flex()
        .gap_3()
        .hover(|line| line.bg(hover))
        .on_click(move |_, _, cx| toggled.update(cx, |log, cx| log.toggle(index, cx)))
        .children(
            is_grouped.then(|| div().w(COUNT_WIDTH).flex_none().text_color(muted).child(format!("{}×", row.count))),
        )
        .children(entry.time.clone().map(|time| div().w(TIME_WIDTH).flex_none().text_color(muted).child(time)))
        .children(
            entry
                .source
                .clone()
                .map(|source| div().max_w(px(160.0)).flex_none().truncate().text_color(muted).child(source)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .when(!is_opened, |message| message.truncate())
                .when_some(color, |message, color| message.text_color(color))
                .child(entry.message.clone()),
        )
        .children((!is_opened && !entry.more.is_empty()).then(|| {
            div().flex_none().text_color(muted).child(match entry.more.len() {
                1 => "+1 line".to_string(),
                count => format!("+{count} lines"),
            })
        }));
    div()
        .w_full()
        .child(line)
        .children(is_opened.then(|| div().id(("log-details", index)).child(details(entry, log, cx))))
        .into_any_element()
}

fn details(entry: &Entry, log: &Entity<Log>, cx: &App) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    let hover = cx.theme().list_hover;
    let fields = entry.fields.iter().enumerate().map(|(index, (name, value))| {
        let (log, condition) = (log.clone(), (name.clone(), value.clone()));
        div()
            .id(("log-field", index))
            .flex()
            .gap_3()
            .rounded(px(4.0))
            .hover(|row| row.bg(hover))
            .tooltip(|window, cx| Tooltip::new("Show only messages with this").build(window, cx))
            .on_click(move |_, _, cx| log.update(cx, |log, cx| log.require(condition.clone(), cx)))
            .child(div().w(px(140.0)).flex_none().truncate().text_color(muted).child(name.clone()))
            .child(div().flex_1().min_w_0().child(without_disguises(value)))
    });
    let copied = std::iter::once(&entry.text).chain(&entry.more).cloned().collect::<Vec<_>>().join("\n");
    div()
        .mx_3()
        .my_1()
        .p_2()
        .rounded(theme::CONTROL_RADIUS)
        .bg(cx.theme().muted)
        .flex()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_0p5()
                // The fields of JSON are all there is. Elsewhere, something can stand between or after them.
                .children((!entry.text.ends_with('}')).then(|| div().child(entry.text.clone())))
                .children(fields)
                .children(entry.more.iter().take(MOST_LINES).map(|line| div().child(line.clone())))
                .children((entry.more.len() > MOST_LINES).then(|| {
                    let left_out = entry.more.len() - MOST_LINES;
                    div().text_color(muted).child(format!("{left_out} more lines. Copy gets all of them."))
                })),
        )
        .child(icon_button("copy-entry", IconName::Copy, "Copy").on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
        }))
}
