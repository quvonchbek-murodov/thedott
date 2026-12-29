use std::collections::HashSet;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use thedott_core::services::log_lines::{self, Entry, Level};
use thedott_core::services::plain_text::without_disguises;
use thedott_core::services::secrets;

use super::{Session, SessionEvent};
use crate::prompt;
use crate::terminal::{TerminalView, TerminalViewEvent};

/// Output can come much faster than anyone reads.
const PAUSE: Duration = Duration::from_millis(400);
/// How many times longer than reading the pause is at least, because a long output takes a while each time.
const REST: u32 = 10;
/// After this long without being drawn, it is out of sight.
const HIDDEN_AFTER: Duration = Duration::from_secs(2);
const LONGEST_NOTICE: usize = 200;
const MOST_STEPS: u32 = 60;

/// A row of the list. Similar messages can share one.
#[derive(Clone, Copy, PartialEq)]
pub struct LogRow {
    pub entry: usize,
    pub count: usize,
}

/// How many messages came when.
pub struct LogTimeline {
    pub start: u32,
    /// In seconds.
    pub step: u32,
    /// All messages of each step, and the errors among them.
    pub steps: Vec<(usize, usize)>,
}

impl LogTimeline {
    /// `None` if they came all at once, or don’t say when.
    fn new(entries: &[Entry], moments: &[Option<u32>], chosen: &[usize]) -> Option<Self> {
        // It begins and ends with the whole log, so that a filter doesn’t change what a place stands for.
        let start = *moments.iter().flatten().min()?;
        let length = moments.iter().flatten().max()? - start + 1;
        let step = length.div_ceil(MOST_STEPS);
        let mut steps = vec![(0, 0); length.div_ceil(step) as usize];
        for index in chosen {
            let Some(moment) = moments[*index] else { continue };
            let (all, errors) = &mut steps[((moment - start) / step) as usize];
            *all += 1;
            *errors += usize::from(entries[*index].level == Some(Level::Error));
        }
        (steps.len() > 1).then_some(Self { start, step, steps })
    }
}

/// A new message fits the filter of a log that is being watched.
pub struct LogMatched(String);

/// What a command prints, read as a log that can be filtered while it grows.
pub struct Log {
    terminal: Entity<TerminalView>,
    prompt: u64,
    command: String,
    text: String,
    entries: Vec<Entry>,
    rows: Vec<LogRow>,
    pub list: ListState,
    pub filter: Entity<InputState>,
    level: Option<Level>,
    is_grouped: bool,
    /// Names of fields and the values that messages have to have.
    conditions: Vec<(String, String)>,
    /// What can be counted.
    names: Vec<String>,
    /// The field whose values are counted in place of the messages, and how often each comes.
    counted: Option<(String, Vec<(String, usize)>)>,
    /// When each entry came.
    moments: Vec<Option<u32>>,
    timeline: Option<LogTimeline>,
    /// Only messages from this part of the time are shown.
    period: Option<(u32, u32)>,
    /// Opened entries, by their text or that of their group, because their places change when old output is dropped.
    opened: HashSet<String>,
    is_watched: bool,
    /// How many messages fit the filter, and the latest of them, to notice the next one.
    matched: (usize, Option<String>),
    /// All that the command has printed was read.
    is_complete: bool,
    last_drawn: Instant,
    reading: Option<Task<()>>,
    /// Something was printed while the last look was still going on.
    is_outdated: bool,
}

impl EventEmitter<LogMatched> for Log {}

impl Log {
    fn new(terminal: Entity<TerminalView>, prompt: u64, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter, or -word to leave out"));
        cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.choose(cx);
            }
        })
        .detach();
        cx.observe(&terminal, |this, _, cx| this.read(cx)).detach();
        cx.subscribe(&terminal, |this, _, event: &TerminalViewEvent, cx| {
            if matches!(event, TerminalViewEvent::Printed) {
                this.read(cx);
            }
        })
        .detach();
        let command = terminal.read(cx).command_at(prompt).map(|(command, _)| command.to_string());
        let list = ListState::new(0, ListAlignment::Top, px(400.0));
        list.set_follow_mode(FollowMode::Tail);
        let mut this = Self {
            terminal,
            prompt,
            command: command.unwrap_or_default(),
            text: String::new(),
            entries: Vec::new(),
            rows: Vec::new(),
            list,
            filter,
            level: None,
            is_grouped: false,
            conditions: Vec::new(),
            names: Vec::new(),
            counted: None,
            moments: Vec::new(),
            timeline: None,
            period: None,
            opened: HashSet::new(),
            is_watched: false,
            matched: (0, None),
            is_complete: false,
            last_drawn: Instant::now(),
            reading: None,
            is_outdated: false,
        };
        this.read(cx);
        this
    }

    /// Call while it is on screen.
    pub fn drawn(&mut self, cx: &mut Context<Self>) {
        let was_hidden = self.last_drawn.elapsed() > HIDDEN_AFTER;
        self.last_drawn = Instant::now();
        if was_hidden {
            self.read(cx);
        }
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let is_needed = self.is_watched || self.last_drawn.elapsed() < HIDDEN_AFTER;
        if self.is_complete || !is_needed {
            return;
        }
        if self.reading.is_some() {
            self.is_outdated = true;
            return;
        }
        self.is_outdated = false;
        let start = Instant::now();
        // What was read stays when the terminal is cleared.
        let text = self.terminal.read(cx).whole_output(self.prompt).filter(|text| *text != self.text);
        self.is_complete = !self.is_running(cx);
        self.reading = Some(cx.spawn(async move |this, cx| {
            if let Some(text) = text {
                let reading = cx.background_executor().spawn(async move {
                    let entries = log_lines::read(&text);
                    (log_lines::names(&entries), log_lines::moments(&entries), entries, text)
                });
                let (names, moments, entries, text) = reading.await;
                // Fails only if the pane has closed.
                let _ = this.update(cx, |this, cx| {
                    (this.names, this.moments, this.entries, this.text) = (names, moments, entries, text);
                    let before = this.matched.clone();
                    this.choose(cx);
                    if let Some(text) = this.matched.1.clone().filter(|_| this.is_watched && this.matched != before) {
                        cx.emit(LogMatched(text));
                    }
                });
            }
            cx.background_executor().timer(PAUSE.max(start.elapsed() * REST)).await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                if this.is_outdated {
                    this.read(cx);
                }
            });
        }));
    }

    /// The places of the entries that fit the filter, at any time.
    fn chosen_at_any_time(&self, cx: &App) -> Vec<usize> {
        let filter = self.filter.read(cx).value().to_lowercase();
        let words: Vec<_> = filter.split_whitespace().collect();
        let fits = |entry: &Entry| {
            self.level.is_none_or(|level| entry.level >= Some(level))
                && self.conditions.iter().all(|(name, value)| entry.has(name, value))
                && entry.matches(&words)
        };
        self.entries.iter().enumerate().filter(|(_, entry)| fits(entry)).map(|(index, _)| index).collect()
    }

    /// The places of the entries that are shown.
    fn chosen(&self, cx: &App) -> Vec<usize> {
        self.in_period(self.chosen_at_any_time(cx))
    }

    fn in_period(&self, mut chosen: Vec<usize>) -> Vec<usize> {
        if let Some((from, to)) = self.period {
            chosen.retain(|index| self.moments[*index].is_some_and(|moment| (from..to).contains(&moment)));
        }
        chosen
    }

    fn choose(&mut self, cx: &mut Context<Self>) {
        let chosen = self.chosen_at_any_time(cx);
        self.timeline = LogTimeline::new(&self.entries, &self.moments, &chosen);
        let chosen = self.in_period(chosen);
        if let Some((name, values)) = &mut self.counted {
            *values = log_lines::values(&self.entries, chosen.iter().copied(), name);
        }
        self.matched = (chosen.len(), chosen.last().map(|index| self.entries[*index].text.clone()));
        let chosen = chosen.into_iter();
        let rows: Vec<_> = if self.is_grouped {
            let groups = log_lines::groups(&self.entries, chosen).into_iter();
            groups.map(|group| LogRow { entry: group.example, count: group.count }).collect()
        } else {
            chosen.map(|entry| LogRow { entry, count: 1 }).collect()
        };
        // The last row may have got more lines.
        let same = self.rows.iter().zip(&rows).take_while(|(old, new)| old == new).count().saturating_sub(1);
        self.list.splice(same..self.rows.len(), rows.len() - same);
        self.rows = rows;
        // Lines of several sources are mixed, so an opened message further up may have got more lines, too.
        if !self.opened.is_empty() {
            self.list.remeasure();
        }
        cx.notify();
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn is_running(&self, cx: &App) -> bool {
        self.terminal.read(cx).command_at(self.prompt).is_some_and(|(_, is_running)| is_running)
    }

    pub fn row(&self, index: usize) -> Option<(&Entry, LogRow)> {
        let row = *self.rows.get(index)?;
        Some((self.entries.get(row.entry)?, row))
    }

    /// How many messages are shown, and how many of them are errors.
    pub fn counts(&self) -> (usize, usize) {
        self.rows.iter().fold((0, 0), |(all, errors), row| {
            let is_error = self.entries[row.entry].level == Some(Level::Error);
            (all + row.count, if is_error { errors + row.count } else { errors })
        })
    }

    pub fn level(&self) -> Option<Level> {
        self.level
    }

    pub fn set_level(&mut self, level: Option<Level>, cx: &mut Context<Self>) {
        self.level = level;
        self.choose(cx);
    }

    pub fn is_grouped(&self) -> bool {
        self.is_grouped
    }

    pub fn toggle_groups(&mut self, cx: &mut Context<Self>) {
        self.is_grouped = !self.is_grouped;
        self.choose(cx);
        if self.is_grouped {
            // The most frequent messages are at the top.
            self.list.set_follow_mode(FollowMode::Normal);
            self.list.scroll_to(ListOffset::default());
        } else {
            self.list.set_follow_mode(FollowMode::Tail);
        }
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn counted(&self) -> Option<&(String, Vec<(String, usize)>)> {
        self.counted.as_ref()
    }

    /// Counts the values of a field, or shows the messages again.
    pub fn count(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        self.counted = name.map(|name| (name, Vec::new()));
        self.choose(cx);
    }

    pub fn conditions(&self) -> &[(String, String)] {
        &self.conditions
    }

    /// Shows only messages that have this value in the field of this name.
    pub fn require(&mut self, condition: (String, String), cx: &mut Context<Self>) {
        self.counted = None;
        if !self.conditions.contains(&condition) {
            self.conditions.push(condition);
        }
        self.choose(cx);
    }

    pub fn drop_condition(&mut self, index: usize, cx: &mut Context<Self>) {
        self.conditions.remove(index);
        self.choose(cx);
    }

    pub fn timeline(&self) -> Option<&LogTimeline> {
        self.timeline.as_ref()
    }

    pub fn period(&self) -> Option<(u32, u32)> {
        self.period
    }

    pub fn set_period(&mut self, period: Option<(u32, u32)>, cx: &mut Context<Self>) {
        self.period = period;
        self.choose(cx);
    }

    pub fn is_watched(&self) -> bool {
        self.is_watched
    }

    pub fn toggle_watch(&mut self, cx: &mut Context<Self>) {
        self.is_watched = !self.is_watched;
        cx.notify();
    }

    pub fn is_opened(&self, entry: &Entry) -> bool {
        self.opened.contains(&self.key(entry))
    }

    fn key(&self, entry: &Entry) -> String {
        if self.is_grouped { entry.shape() } else { entry.text.clone() }
    }

    pub fn toggle(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(text) = self.row(index).map(|(entry, _)| self.key(entry)) else { return };
        if !self.opened.remove(&text) {
            self.opened.insert(text);
        }
        self.list.remeasure();
        cx.notify();
    }

    /// What is shown, as short text for an agent.
    pub fn summary(&self, cx: &App) -> String {
        log_lines::summary(&self.command, &self.entries, &self.chosen(cx))
    }
}

impl Session {
    pub fn log(&self) -> Option<&Entity<Log>> {
        self.log.as_ref()
    }

    /// Shows what the last command prints as a log, or hides it.
    pub fn toggle_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.log.is_some() {
            self.log = None;
            self.focus_terminal(window, cx);
            return cx.notify();
        }
        match self.terminal.read(cx).last_command() {
            Some(prompt) => self.show_log(prompt, window, cx),
            None => {
                let detail = "Run a command first, for example one that prints a log.";
                prompt::show_error("There is no output to filter", detail, window, cx);
            }
        }
    }

    pub(super) fn show_log(&mut self, prompt: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.close_panes(cx);
        let terminal = self.terminal.clone();
        let log = cx.new(|cx| Log::new(terminal, prompt, window, cx));
        log.update(cx, |log, cx| log.filter.update(cx, |filter, cx| filter.focus(window, cx)));
        cx.observe(&log, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&log, |this, _, LogMatched(text), cx| {
            let text = without_disguises(&secrets::hide(text));
            this.tell_user(text.chars().take(LONGEST_NOTICE).collect(), cx);
            cx.emit(SessionEvent::Attention);
        })
        .detach();
        self.log = Some(log);
        cx.notify();
    }
}
