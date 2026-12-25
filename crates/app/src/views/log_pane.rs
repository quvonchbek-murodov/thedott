use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme, Disableable, Selectable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::services::log_lines::{Entry, Level};

use crate::session::{Log, Session, SessionEvent};
use crate::theme;
use crate::ui::{self, icon_button};

const TIME_WIDTH: Pixels = px(92.0);
const COUNT_WIDTH: Pixels = px(44.0);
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
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .p_1p5()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().w(px(230.0)).flex_none().child(Input::new(&log.filter).small().cleanable(true)))
            .child(ui::segments(levels.into(), cx))
            .child(
                Checkbox::new("group-similar")
                    .label("Group similar")
                    .checked(log.is_grouped())
                    .on_click(move |_, _, cx| grouped.update(cx, |log, cx| log.toggle_groups(cx))),
            )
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
            }))
    }
}

impl RenderOnce for LogPane {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        self.log.update(cx, |log, cx| log.drawn(cx));
        let log = self.log.read(cx);
        let is_empty = log.counts().0 == 0;
        let rows = {
            let log = self.log.clone();
            move |index: usize, _: &mut Window, cx: &mut App| row(&log, index, cx)
        };
        div().size_full().flex().flex_col().child(self.header(cx)).child(if is_empty {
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
        })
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
    div().w_full().child(line).children(is_opened.then(|| details(entry, cx))).into_any_element()
}

fn details(entry: &Entry, cx: &App) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    let fields = entry.fields.iter().map(|(name, value)| {
        div()
            .flex()
            .gap_3()
            .child(div().w(px(140.0)).flex_none().truncate().text_color(muted).child(name.clone()))
            .child(div().flex_1().min_w_0().child(value.clone()))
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
                .children(fields)
                .children(entry.more.iter().take(MOST_LINES).map(|line| div().child(line.clone())))
                .children((entry.more.len() > MOST_LINES).then(|| {
                    let left_out = entry.more.len() - MOST_LINES;
                    div().text_color(muted).child(format!("{left_out} more lines. Copy gets all of them."))
                }))
                .children((entry.fields.is_empty() && entry.more.is_empty()).then(|| div().child(entry.text.clone()))),
        )
        .child(icon_button("copy-entry", IconName::Copy, "Copy").on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
        }))
}
