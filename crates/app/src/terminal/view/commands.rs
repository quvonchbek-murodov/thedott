use std::time::{Duration, Instant, SystemTime};

use alacritty_terminal::Term;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Direction, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Disableable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::coding_agents;
use thedott_core::services::runbook::{self, PastStep};
use thedott_core::services::shell_events::ShellEvent;

use super::super::emulator::{Emulator, Listener, prompt_at};
use super::{TerminalView, TerminalViewEvent};
use crate::theme;
use crate::ui::icon_button;

/// How much output is passed on to an agent.
const TRANSCRIPT_LINES: usize = 200;

/// A command the shell ran, or is running, from one prompt.
#[derive(Clone, Default)]
pub struct CommandRecord {
    pub command: Option<String>,
    /// Whether the shell told the command itself, and not just the last one in its history.
    pub is_exact: bool,
    /// The server and folder it was run in.
    pub place: (String, String),
    pub started: Option<Instant>,
    /// The same by the clock, which goes on while the Mac sleeps.
    pub started_at: Option<SystemTime>,
    pub duration: Option<Duration>,
    pub exit_status: Option<i32>,
}

/// A command that has just ended.
#[derive(Clone)]
pub struct FinishedCommand {
    pub command: String,
    pub is_exact: bool,
    /// The server and folder it was run in.
    pub place: (String, String),
    pub started_at: Option<SystemTime>,
    pub duration: Duration,
    pub exit_status: Option<i32>,
}

impl CommandRecord {
    pub fn is_running(&self) -> bool {
        self.started.is_some() && self.duration.is_none()
    }

    fn finished(&self) -> Option<FinishedCommand> {
        Some(FinishedCommand {
            command: self.command.clone()?,
            is_exact: self.is_exact,
            place: self.place.clone(),
            started_at: self.started_at,
            duration: self.duration?,
            exit_status: self.exit_status,
        })
    }
}

impl TerminalView {
    /// Whether the shell waits for a command. Without the shell's reports there is no telling.
    pub fn is_at_prompt(&self) -> bool {
        // Some shells can't report that a command has started, but a full-screen program is easy to notice.
        self.awaits_command && !self.has_submitted && !self.is_covered()
    }

    /// Whether a full-screen program is in front.
    pub(super) fn is_covered(&self) -> bool {
        let is_covered = |emulator: &Emulator| emulator.term.lock().mode().contains(TermMode::ALT_SCREEN);
        self.emulator.as_ref().is_some_and(is_covered)
    }

    pub fn is_at_prompt_on(&self, is_server: bool) -> bool {
        self.is_prompt_on_server == is_server && self.is_at_prompt()
    }

    pub fn running_command(&self) -> Option<&str> {
        self.records.values().next_back().filter(|record| record.is_running())?.command.as_deref()
    }

    /// How long the running command has been at it.
    pub fn running_time(&self) -> Option<Duration> {
        Some(self.records.values().next_back().filter(|record| record.is_running())?.started?.elapsed())
    }

    pub fn front_process(&self) -> Option<i32> {
        self.emulator.as_ref()?.front_process()
    }

    /// Ends the running command, for example because its connection was lost, and returns it.
    pub(super) fn end_command(&mut self) -> Option<FinishedCommand> {
        let mut last = self.records.last_entry().filter(|last| last.get().is_running())?;
        let last = last.get_mut();
        last.duration = last.started.map(|started| started.elapsed());
        last.finished()
    }

    /// Returns the command that the event ends.
    pub(super) fn record(&mut self, event: &ShellEvent, prompt: u64) -> Option<FinishedCommand> {
        let mut finished = None;
        match event {
            ShellEvent::Prompt { exit_status } => {
                self.awaits_command = true;
                if let Some(mut last) = self.records.last_entry()
                    && last.get().is_running()
                {
                    let last = last.get_mut();
                    last.duration = last.started.map(|started| started.elapsed());
                    last.exit_status = *exit_status;
                    finished = last.finished();
                }
                self.records.insert(prompt, CommandRecord::default());
                // More prompts than lines are kept can't be on screen.
                if self.records.len() > 10_000 {
                    self.records.pop_first();
                }
            }
            ShellEvent::Execute { command, is_exact } => {
                self.awaits_command = false;
                if let Some(record) = self.records.get_mut(&prompt) {
                    record.command = Some(command.clone());
                    record.is_exact = *is_exact;
                    record.place = self.place.clone();
                    record.started = Some(Instant::now());
                    record.started_at = Some(SystemTime::now());
                }
            }
            _ => {}
        }
        finished
    }

    pub fn scroll_to_command(&mut self, direction: Direction, cx: &mut Context<Self>) {
        let Some(emulator) = &self.emulator else { return };
        let mut term = emulator.term.lock();
        let top = Line(-(term.grid().display_offset() as i32));
        let starts_block = |line: Line| {
            let prompt = prompt_at(&term, line);
            prompt.is_some() && (line == term.topmost_line() || prompt_at(&term, line - 1) != prompt)
        };
        let line = match direction {
            Direction::Left => (term.topmost_line().0..top.0).rev().map(Line).find(|line| starts_block(*line)),
            Direction::Right => (top.0 + 1..=term.bottommost_line().0).map(Line).find(|line| starts_block(*line)),
        };
        if let Some(line) = line {
            term.scroll_display(Scroll::Delta(top.0 - line.0));
        }
        cx.notify();
    }

    pub(super) fn scroll_to_prompt(&mut self, prompt: u64, cx: &mut Context<Self>) {
        let Some(emulator) = &self.emulator else { return };
        let mut term = emulator.term.lock();
        let top = -(term.grid().display_offset() as i32);
        let line = (term.topmost_line().0..=top).map(Line).find(|line| prompt_at(&term, *line) == Some(prompt));
        if let Some(line) = line {
            term.scroll_display(Scroll::Delta(top - line.0));
        }
        cx.notify();
    }

    pub fn scroll_to_latest(&mut self, cx: &mut Context<Self>) {
        let Some(emulator) = &self.emulator else { return };
        emulator.term.lock().scroll_display(Scroll::Bottom);
        cx.notify();
    }

    /// The way back to the newest output, while scrolled away from it.
    pub(super) fn latest_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let is_scrolled = self.emulator.as_ref()?.term.lock().grid().display_offset() > 0;
        is_scrolled.then(|| {
            let button = icon_button("latest-output", IconName::ArrowDown, "Latest output")
                .on_click(cx.listener(|this, _, _, cx| this.scroll_to_latest(cx)));
            let frame = div()
                .p_0p5()
                .rounded(theme::CONTROL_RADIUS)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().popover)
                .occlude()
                .child(button);
            div().absolute().bottom_3().left_0().right_0().flex().justify_center().child(frame)
        })
    }

    /// The rows of what the command printed, as far as they are kept.
    fn output_rows(&self, term: &Term<Listener>, prompt: u64) -> Option<(Line, Line)> {
        let (top, bottom) = (term.topmost_line().0, term.bottommost_line().0);
        let last_prompt_row = (top..=bottom).rev().map(Line).find(|line| prompt_at(term, *line) == Some(prompt));
        let start = last_prompt_row.map_or(Line(top), |line| line + 1);
        let next = (start.0..=bottom).map(Line).find(|line| prompt_at(term, *line).is_some());
        if last_prompt_row.is_none() {
            // The prompt was dropped with old lines. What is above the one after it still belongs to this command.
            let following = self.records.range(prompt + 1..).next().map(|(prompt, _)| *prompt);
            if next.and_then(|line| prompt_at(term, line)) != following {
                return None;
            }
        }
        let end = next.map_or(term.grid().cursor.point.line, |line| line - 1);
        (start <= end).then_some((start, end))
    }

    pub fn output(&self, prompt: u64) -> Option<String> {
        let term = self.emulator.as_ref()?.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let (start, end) = self.output_rows(&term, prompt)?;
        let text = term.bounds_to_string(GridPoint::new(start, Column(0)), GridPoint::new(end, term.last_column()));
        let text = text.trim_end();
        (!text.is_empty()).then(|| text.into())
    }

    /// About as many lines as fit on the screen, from the end of the output.
    pub fn end_of_output(&self) -> String {
        let Some(emulator) = &self.emulator else { return String::new() };
        let term = emulator.term.lock();
        let bottom = term.bottommost_line();
        let top = (bottom - term.screen_lines()).max(term.topmost_line());
        term.bounds_to_string(GridPoint::new(top, Column(0)), GridPoint::new(bottom, term.last_column()))
    }

    /// Whether the last thing on screen is that `ssh` got no answer from the server, so that it didn’t try to log in.
    pub fn shows_unreachable(&self) -> bool {
        let text = self.end_of_output();
        // With a jump host, a second `ssh` adds this.
        let mut lines = text
            .lines()
            .rev()
            .filter(|line| !line.trim().is_empty() && !line.starts_with("Connection closed by UNKNOWN"));
        lines.next().is_some_and(|line| {
            line.starts_with("ssh: connect to host ") || line.starts_with("ssh: Could not resolve hostname ")
        })
    }

    /// Whether there is any output of a command on screen. This is asked for each frame, so it only looks there.
    fn has_output(&self, prompt: u64) -> bool {
        let Some(emulator) = &self.emulator else { return false };
        let term = emulator.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return false;
        }
        let offset = term.grid().display_offset() as i32;
        let (first, last) = (-offset, term.screen_lines() as i32 - 1 - offset);
        let own = (first..=last).rev().find(|line| prompt_at(&term, Line(*line)) == Some(prompt));
        // What is left of a command that has begun further up is its output.
        let Some(own) = own else { return true };
        let next = (own + 1..=last).find(|line| prompt_at(&term, Line(*line)).is_some());
        let mut rows = (own + 1..next.unwrap_or(last + 1)).map(|line| &term.grid()[Line(line)]);
        let goes_on_below = next.is_none() && offset > 0;
        goes_on_below || rows.any(|row| (0..term.columns()).any(|column| !row[Column(column)].c.is_whitespace()))
    }

    /// Like `output`, without a last line that is still being printed.
    pub fn whole_output(&self, prompt: u64) -> Option<String> {
        let mut output = self.output(prompt)?;
        let is_running = self.command_at(prompt).is_some_and(|(_, is_running)| is_running);
        let is_printing = || self.emulator.as_ref().is_some_and(|it| it.term.lock().grid().cursor.point.column.0 > 0);
        if is_running && is_printing() {
            output.truncate(output.rfind('\n').unwrap_or(0));
        }
        Some(output)
    }

    /// The command from this prompt, and whether it still runs.
    pub fn command_at(&self, prompt: u64) -> Option<(&str, bool)> {
        let record = self.records.get(&prompt)?;
        Some((record.command.as_deref()?, record.is_running()))
    }

    /// The prompt of the last command, also while it runs.
    pub fn last_command(&self) -> Option<u64> {
        self.records.iter().rev().find(|(_, record)| record.command.is_some()).map(|(prompt, _)| *prompt)
    }

    /// The last command that has ended, with what it printed.
    pub fn last_output(&self) -> Option<String> {
        let (prompt, record) = self.records.iter().rev().find(|(_, record)| record.duration.is_some())?;
        Some(self.transcript(*prompt, record))
    }

    /// A command and what it printed, as text for an agent.
    fn transcript(&self, prompt: u64, record: &CommandRecord) -> String {
        let output = self.output(prompt).unwrap_or_default();
        // The end says most about what went wrong.
        let skipped = output.lines().count().saturating_sub(TRANSCRIPT_LINES);
        let start = if skipped > 0 { format!("… {skipped} lines left out\n") } else { String::new() };
        let output: Vec<_> = output.lines().skip(skipped).collect();
        let status = match record.exit_status {
            Some(status) if status != 0 => format!("\nIt failed with exit status {status}."),
            _ => String::new(),
        };
        let command = record.command.as_deref().unwrap_or_default();
        format!("```\n$ {command}\n{start}{}\n```{status}\n", output.join("\n"))
    }

    /// Copies the commands of this terminal as Markdown.
    pub fn copy_runbook(&self, cx: &mut Context<Self>) {
        let done = self.records.values().filter(|record| record.duration.is_some());
        let steps: Vec<_> = done
            .filter_map(|record| {
                let (place, directory) = record.place.clone();
                let command = record.command.as_ref()?;
                Some(PastStep {
                    command: record.is_exact.then(|| command.clone()),
                    place,
                    directory,
                    exit_status: record.exit_status,
                })
            })
            .collect();
        if !steps.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(runbook::from_steps(&steps)));
        }
    }

    pub fn copy_last_output(&self, cx: &mut Context<Self>) {
        if let Some(text) = self.last_command().and_then(|prompt| self.output(prompt)) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        use alacritty_terminal::vte::ansi::{ClearMode, Handler};
        let Some(emulator) = &self.emulator else { return };
        // Most programs don’t read Control-L, and the shell would clear what they have printed once they end.
        let only_prints = self.running_command().is_some_and(|command| coding_agents::agent_in(command).is_none());
        if only_prints && !self.is_covered() {
            let mut term = emulator.term.lock();
            // Its last line may be a question, or still be printed.
            let cursor = term.grid().cursor.point;
            let rows = Line(0)..Line(term.screen_lines() as i32);
            term.grid_mut().scroll_up(&rows, cursor.line.0 as usize);
            term.goto(0, cursor.column.0);
            term.clear_screen(ClearMode::Saved);
            // It would stay in its place, over other text.
            term.selection = None;
            return cx.notify();
        }
        {
            let mut term = emulator.term.lock();
            term.clear_screen(ClearMode::All);
            term.clear_screen(ClearMode::Saved);
            term.goto(0, 0);
        }
        // Control-L asks the shell to draw its prompt again.
        emulator.write([0x0c]);
        cx.notify();
    }

    pub(super) fn select_output(&mut self, prompt: u64, cx: &mut Context<Self>) {
        let Some(emulator) = &self.emulator else { return };
        let mut term = emulator.term.lock();
        if let Some((start, end)) = self.output_rows(&term, prompt) {
            let mut selection = Selection::new(SelectionType::Lines, GridPoint::new(start, Column(0)), Side::Left);
            selection.update(GridPoint::new(end, term.last_column()), Side::Right);
            term.selection = Some(selection);
            cx.notify();
        }
    }

    /// The hovered command's buttons, at its top right corner.
    pub(super) fn block_actions(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let frame = self.frame.as_ref()?;
        let prompt = frame.hovered_block?;
        let command = self.records.get(&prompt)?.command.clone()?;
        let top = frame.blocks.iter().find(|block| block.prompt == prompt)?.top;
        let has_output = self.has_output(prompt);
        let is_at_prompt = self.is_at_prompt();
        Some(
            div()
                .id("block-actions")
                .absolute()
                .right_3()
                .top((top - frame.bounds.top()).max(px(4.0)))
                .flex()
                .gap_0p5()
                .p_0p5()
                .rounded(theme::CONTROL_RADIUS)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().popover)
                .occlude()
                .on_hover(cx.listener(move |this, is_hovered: &bool, _, cx| {
                    this.block_with_pointer_on_actions = is_hovered.then_some(prompt);
                    cx.notify();
                }))
                .child(icon_button("copy-command", IconName::Terminal, "Copy command").on_click({
                    let command = command.clone();
                    move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(command.clone()))
                }))
                .child(icon_button("copy-output", IconName::Copy, "Copy output").disabled(!has_output).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if let Some(text) = this.output(prompt) {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    }),
                ))
                .child(
                    icon_button("read-output", IconName::Search, "Filter output")
                        .disabled(!has_output)
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(TerminalViewEvent::ReadOutput(prompt)))),
                )
                .child(icon_button("send-output", IconName::Bot, "Send to agent").on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(record) = this.records.get(&prompt) {
                            cx.emit(TerminalViewEvent::Send(this.transcript(prompt, record)));
                        }
                    },
                )))
                .child(
                    // Placed on the prompt but not run, so the user can check it first.
                    icon_button("insert-command", IconName::CornerDownLeft, "Put at the prompt")
                        .disabled(!is_at_prompt)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            window.focus(&this.focus, cx);
                            this.insert(&command, cx);
                        })),
                ),
        )
    }
}
