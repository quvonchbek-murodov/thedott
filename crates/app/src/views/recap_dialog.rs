use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::models::file_item::file_name;
use thedott_core::services::agent_recap::{self, AgentCommand, Recap, Turn};
use thedott_core::services::agent_sessions::RunningAgent;

use crate::theme;
use crate::ui::{self, icon_button};

/// How much of a turn is shown until the user wants all of it.
const REQUEST_LINES: usize = 4;
const ANSWER_LINES: usize = 6;
const FILES: usize = 4;
const RISKY_COMMANDS: usize = 3;
/// A long turn can have hundreds, and nobody reads those here.
const MOST_COMMANDS: usize = 200;
/// About how many letters fit in a line.
const LINE_LENGTH: usize = 95;

/// Shows what was asked and done by the agent in a terminal, to get back into it after a while.
pub struct RecapDialog {
    /// `None` while it is read.
    recap: Option<Recap>,
    /// The places of the turns that are shown in full.
    expanded: HashSet<usize>,
    focus: FocusHandle,
    _reading: Task<()>,
}

/// Another agent is to go on with the work, and gets this request.
pub struct HandOver(pub String);

/// The agent in this terminal is to be told again what it may have forgotten.
pub struct Remind(pub String);

impl EventEmitter<DismissEvent> for RecapDialog {}
impl EventEmitter<HandOver> for RecapDialog {}
impl EventEmitter<Remind> for RecapDialog {}

impl RecapDialog {
    pub fn new(agent: Option<RunningAgent>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let is_cancelled = Arc::new(AtomicBool::new(false));
        let cancel = is_cancelled.clone();
        cx.on_release(move |_, _| cancel.store(true, Ordering::Relaxed)).detach();
        let reading = cx
            .background_executor()
            .spawn(async move { agent.map(|agent| agent_recap::recap(&agent, &is_cancelled)).unwrap_or_default() });
        let reading = cx.spawn(async move |this, cx| {
            let recap = reading.await;
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                this.recap = Some(recap);
                cx.notify();
            });
        });
        Self { recap: None, expanded: HashSet::new(), focus, _reading: reading }
    }

    fn turn(&self, index: usize, turn: &Turn, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let is_expanded = self.expanded.contains(&index);
        let (request, is_request_cut) = shown(&turn.request, REQUEST_LINES, is_expanded);
        let (answer, is_answer_cut) = shown(&turn.answer, ANSWER_LINES, is_expanded);
        let is_cut = is_request_cut || is_answer_cut || turn.files.len() > FILES || !turn.commands.is_empty();
        let questions = turn.questions.iter().map(|question| match &question.answer {
            Some(answer) => format!("Asked: {} → {answer}", question.text),
            None => format!("Asked: {}", question.text),
        });
        let done = done(turn, if is_expanded { usize::MAX } else { FILES });
        // The risky ones are worth a look, even if the rest isn’t.
        let commands: Vec<_> = turn.commands.iter().filter(|command| !command.text.is_empty()).enumerate().collect();
        let is_risky = |(_, command): &&(usize, &AgentCommand)| command.risk.is_some();
        let risky = commands.iter().filter(is_risky).count();
        let most_risky = if is_expanded { MOST_COMMANDS } else { RISKY_COMMANDS };
        // The others get the room that is left.
        let mut room = if is_expanded { MOST_COMMANDS.saturating_sub(risky) } else { 0 };
        let mut risky_room = most_risky;
        let shown_commands = commands.iter().filter(|(_, command)| {
            let room = if command.risk.is_some() { &mut risky_room } else { &mut room };
            let has_room = *room > 0;
            *room = room.saturating_sub(1);
            has_room
        });
        let shown_commands: Vec<_> = shown_commands
            .map(|(place, command)| command_row(index, *place, command, is_expanded, cx).into_any_element())
            .collect();
        let (left, name) = if is_expanded {
            (commands.len() - shown_commands.len(), "commands")
        } else {
            (risky.saturating_sub(RISKY_COMMANDS), "risky ones")
        };
        let quiet = || div().text_size(theme::SMALL_TEXT).text_color(muted);
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .pb_4()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(turn.time.clone().map(|time| quiet().child(time)))
            .when(!request.is_empty(), |row| row.child(div().font_weight(FontWeight::SEMIBOLD).child(request)))
            .when(!answer.is_empty(), |row| row.child(answer))
            .children(questions.map(|question| quiet().child(question)))
            .when(!done.is_empty(), |row| row.child(quiet().child(done)))
            .children(shown_commands)
            .children((left > 0).then(|| quiet().pl(px(20.0)).child(format!("and {left} more {name}"))))
            .when(is_expanded || is_cut, |row| {
                let toggle = Button::new(("toggle-turn", index))
                    .xsmall()
                    .ghost()
                    .label(if is_expanded { "Show less" } else { "Show all" })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded.remove(&index) {
                            this.expanded.insert(index);
                        }
                        cx.notify();
                    }));
                row.child(div().flex().child(toggle))
            })
            .into_any_element()
    }

    /// Stands between what the agent still knows in full and what it only has a summary of.
    fn compaction(&self, reminder: Option<String>, cx: &mut Context<Self>) -> AnyElement {
        let note = "Compacted here. The agent only has a summary of what is below.";
        let remind = reminder.map(|reminder| {
            Button::new("remind")
                .small()
                .label("Remind the agent…")
                .tooltip("Writes what you asked and decided into the agent’s input, and you send it")
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Remind(reminder.clone()))))
        });
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(div().min_w_0().text_size(theme::SMALL_TEXT).text_color(cx.theme().muted_foreground).child(note))
            .children(remind)
            .into_any_element()
    }

    fn content(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let Some(recap) = &self.recap else {
            return div().text_color(muted).child("Reading…").into_any_element();
        };
        if recap.turns.is_empty() {
            let detail = "Start Claude Code, Codex, Gemini CLI, OpenCode or Qwen Code in this terminal on this Mac, and send it a request first.";
            return ui::empty_state(IconName::Bot, "Nothing to recap", detail, cx).into_any_element();
        }
        let last_compacted = recap.turns.iter().rposition(|turn| turn.is_compacted);
        let mut turns = Vec::new();
        for (index, turn) in recap.turns.iter().enumerate().rev() {
            if last_compacted == Some(index) {
                turns.push(self.compaction(recap.reminder(), cx));
            }
            turns.push(self.turn(index, turn, cx));
        }
        div()
            .id("turns")
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .overflow_y_scroll()
            .children(turns)
            .when(recap.is_cut, |list| {
                list.child(div().flex_none().text_color(muted).child("Earlier requests are left out."))
            })
            .into_any_element()
    }
}

impl Render for RecapDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let has_turns = self.recap.as_ref().is_some_and(|recap| !recap.turns.is_empty());
        let copy = Button::new("copy-recap").small().ghost().label("Copy").disabled(!has_turns).on_click(cx.listener(
            |this, _, _, cx| {
                if let Some(recap) = &this.recap {
                    cx.write_to_clipboard(ClipboardItem::new_string(recap.markdown()));
                }
            },
        ));
        let hand_over = Button::new("hand-over")
            .small()
            .label("Go on with another agent…")
            .tooltip("Starts another agent and tells it what was asked and done")
            .disabled(!has_turns)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(recap) = &this.recap {
                    cx.emit(HandOver(recap.handover()));
                }
            }));
        let close =
            icon_button("close-recap", IconName::X, "Close").on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)));
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(ui::dialog_title("Recap of this session"))
                    .child(div().flex().items_center().gap_1().child(copy).child(close)),
            )
            .child(div().h(px(460.0)).child(self.content(cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(theme::SMALL_TEXT)
                    .text_color(muted)
                    .child("The latest request first, from the agent’s own files on this Mac.")
                    .child(hand_over),
            );
        ui::dialog(px(680.0), content, cx)
    }
}

fn command_row(turn: usize, place: usize, command: &AgentCommand, is_expanded: bool, cx: &App) -> impl IntoElement {
    let color = theme::host_color(HostColor::Orange, cx);
    let text = div().min_w_0().font_family(cx.theme().mono_font_family.clone()).child(command.text.clone());
    let mark = Icon::new(IconName::TriangleAlert).size_3p5().text_color(color);
    div()
        .id(SharedString::from(format!("command-{turn}-{place}")))
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(theme::SMALL_TEXT)
        .text_color(cx.theme().muted_foreground)
        // The marks stand in a column of their own.
        .child(div().flex_none().w(px(14.0)).when(command.risk.is_some(), |column| column.child(mark)))
        .child(if is_expanded { text } else { text.truncate() })
        .when_some(command.risk, |row, risk| row.tooltip(move |window, cx| Tooltip::new(risk).build(window, cx)))
}

/// The text as it is shown, and whether it is longer than `lines`.
fn shown(text: &str, lines: usize, is_expanded: bool) -> (String, bool) {
    let (mut line, mut length) = (1, 0);
    let end = text.char_indices().find_map(|(index, character)| {
        if character == '\n' || length == LINE_LENGTH {
            (line, length) = (line + 1, 0);
        }
        length += usize::from(character != '\n');
        (line > lines).then_some(index)
    });
    match end {
        Some(end) if !is_expanded => (format!("{} …", text[..end].trim_end()), true),
        _ => (text.into(), end.is_some()),
    }
}

/// What was done, in one line with the names of at most this many files.
fn done(turn: &Turn, files: usize) -> String {
    let count = |count: usize, one: &str, many: &str| match count {
        0 => None,
        1 => Some(format!("1 {one}")),
        _ => Some(format!("{count} {many}")),
    };
    let changed = count(turn.files.len(), "file", "files").map(|count| {
        let names: Vec<_> = turn.files.iter().take(files).map(|file| file_name(file)).collect();
        let more = if turn.files.len() > files { "…" } else { "" };
        format!("{count} changed: {}{more}", names.join(", "))
    });
    let parts = [
        count(turn.images, "image", "images"),
        changed,
        count(turn.commands.len(), "command", "commands"),
        turn.duration(),
        turn.is_interrupted.then(|| "Interrupted".into()),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}
