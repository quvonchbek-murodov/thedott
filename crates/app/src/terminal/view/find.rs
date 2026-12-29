use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use alacritty_terminal::Term;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};
use gpui_kit::base::input::Search;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::super::emulator::Listener;
use super::super::find_bar::{FindBar, FindEvent};
use super::TerminalView;

/// How many lines are searched at once. In between, the window can draw and the program can print.
const LINES_AT_ONCE: usize = 2000;
/// Nobody goes through more matches than this.
const MOST_COUNTED: usize = 9999;
/// How long to wait at least before counting again while the program prints.
const COUNTING_PAUSE: Duration = Duration::from_millis(500);
/// How many times longer than counting the pause after it is.
const REST: u32 = 10;
/// How far above the screen a line may begin whose end is on it.
const LONGEST_LINE: i32 = 100;

/// The rows at the top that the command and this search can be in front of.
const HIDDEN_ROWS: i32 = 3;

/// A place in the output, as a line counted from the oldest one and a column. It stays the same while output is added.
type Place = (usize, usize);

/// What is looked for in the output.
pub(in crate::terminal) struct Finding {
    pattern: RegexSearch,
    /// Where the matches start, newest first.
    starts: Vec<Place>,
    is_counted: bool,
    counting: Option<Task<()>>,
    /// Whether the program has printed something since counting began.
    is_outdated: bool,
    /// How long to wait before counting again.
    pause: Duration,
}

impl Finding {
    fn new(text: &str) -> Option<Self> {
        // With a backslash, these two would stand for the edge of a word.
        let is_special = |c: char| c.is_ascii_punctuation() && !matches!(c, '<' | '>');
        let pattern: String = text.chars().flat_map(|c| [is_special(c).then_some('\\'), Some(c)]).flatten().collect();
        let pattern = RegexSearch::new(&pattern).ok().filter(|_| !text.is_empty())?;
        Some(Self {
            pattern,
            starts: Vec::new(),
            is_counted: false,
            counting: None,
            is_outdated: false,
            pause: COUNTING_PAUSE,
        })
    }

    /// The matches on the screen, from top to bottom.
    pub(in crate::terminal) fn on_screen(&mut self, term: &Term<Listener>) -> Vec<Match> {
        let top = Line(-(term.grid().display_offset() as i32));
        let bottom = GridPoint::new(top + term.screen_lines() - 1, term.last_column());
        let highest = GridPoint::new((top - LONGEST_LINE).max(term.topmost_line()), Column(0));
        let start = term.line_search_left(GridPoint::new(top, Column(0))).max(highest);
        RegexIter::new(start, bottom, Direction::Right, term, &mut self.pattern).collect()
    }
}

/// Matches in some lines.
struct Found {
    /// Newest first.
    starts: Vec<Place>,
    newest: Option<RangeInclusive<Place>>,
    /// The first of the lines, counted from the oldest one.
    first_line: usize,
}

/// Searches the lines above `end`, which is counted from the oldest line.
fn search_above(term: &Term<Listener>, pattern: &mut RegexSearch, end: usize) -> Found {
    let history = term.history_size();
    let end = end.min(term.total_lines());
    let line = |place: usize| Line(place as i32 - history as i32);
    // A long line continues on the next ones, and a match can be on both.
    let start = term.line_search_left(GridPoint::new(line(end.saturating_sub(LINES_AT_ONCE)), Column(0)));
    let place = |point: &GridPoint| ((point.line.0 + history as i32) as usize, point.column.0);
    let first_line = place(&start).0;
    if end == first_line {
        return Found { starts: Vec::new(), newest: None, first_line };
    }
    let bottom = GridPoint::new(line(end - 1), term.last_column());
    let matches: Vec<Match> = RegexIter::new(start, bottom, Direction::Right, term, pattern).collect();
    let newest = matches.last().map(|found| place(found.start())..=place(found.end()));
    Found { starts: matches.iter().rev().map(|found| place(found.start())).collect(), newest, first_line }
}

impl TerminalView {
    pub(super) fn show_find(&mut self, _: &Search, window: &mut Window, cx: &mut Context<Self>) {
        let bar = match &self.find_bar {
            Some(bar) => bar.clone(),
            None => {
                let bar = cx.new(|cx| FindBar::new(window, cx));
                cx.subscribe_in(&bar, window, Self::find_event).detach();
                self.find_bar = Some(bar.clone());
                bar
            }
        };
        bar.update(cx, |bar, cx| bar.focus(window, cx));
        cx.notify();
    }

    fn find_event(&mut self, _: &Entity<FindBar>, event: &FindEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            FindEvent::Start(text) => {
                self.clear_selection();
                self.finding = Finding::new(text);
                self.count_matches(true, cx);
                self.show_found(cx);
            }
            FindEvent::Continue(direction) => self.find_again(*direction, cx),
            FindEvent::Close => {
                self.find_bar = None;
                self.finding = None;
                window.focus(&self.focus, cx);
                cx.notify();
            }
        }
    }

    pub fn find_again(&mut self, direction: Direction, cx: &mut Context<Self>) {
        self.select_next(direction);
        self.show_found(cx);
    }

    fn clear_selection(&self) {
        if let Some(emulator) = &self.emulator {
            emulator.term.lock().selection = None;
        }
    }

    /// Says which match is selected and how many there are.
    fn show_found(&self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(bar) = &self.find_bar else { return };
        let result = match &self.finding {
            None => None,
            // The old result stays for the moment that this takes.
            Some(finding) if !finding.is_counted => return,
            Some(finding) if finding.starts.is_empty() => Some("Not found".into()),
            Some(finding) => {
                let count = finding.starts.len();
                let more = if count == MOST_COUNTED { "+" } else { "" };
                Some(match self.selected_start() {
                    Some(selected) => {
                        let newer = finding.starts.partition_point(|start| *start > selected);
                        format!("{} of {count}{more}", (newer + 1).min(count))
                    }
                    None => format!("{count}{more}"),
                })
            }
        };
        bar.update(cx, |bar, cx| bar.show_result(result, cx));
    }

    fn selected_start(&self) -> Option<Place> {
        let term = self.emulator.as_ref()?.term.lock();
        let start = term.selection.as_ref()?.to_range(&term)?.start;
        Some(((start.line.0 + term.history_size() as i32) as usize, start.column.0))
    }

    /// Counts again after the program has printed something.
    pub(super) fn update_matches(&mut self, cx: &mut Context<Self>) {
        let Some(finding) = &mut self.finding else { return };
        finding.is_outdated = finding.counting.is_some();
        if !finding.is_outdated {
            self.count_matches(false, cx);
        }
    }

    /// Finds the matches from the newest to the oldest, and selects the first one it finds if it `selects`.
    fn count_matches(&mut self, mut selects: bool, cx: &mut Context<Self>) {
        let (Some(finding), Some(emulator)) = (&mut self.finding, &self.emulator) else { return };
        let (term, mut pattern) = (emulator.term.clone(), finding.pattern.clone());
        let pause = if selects { Duration::ZERO } else { finding.pause };
        finding.counting = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(pause).await;
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, _| this.finding.iter_mut().for_each(|finding| finding.is_outdated = false));
            let started = Instant::now();
            let (mut starts, mut end) = (Vec::new(), usize::MAX);
            while end > 0 && starts.len() < MOST_COUNTED {
                let term = term.clone();
                let searching = cx.background_executor().spawn(async move {
                    let found = search_above(&term.lock(), &mut pattern, end);
                    (found, pattern)
                });
                let found;
                (found, pattern) = searching.await;
                if let Some(newest) = found.newest.filter(|_| std::mem::take(&mut selects)) {
                    // Fails only if the terminal has closed.
                    let _ = this.update(cx, |this, cx| {
                        this.select_match(newest);
                        cx.notify();
                    });
                }
                starts.extend(found.starts);
                end = found.first_line;
            }
            starts.truncate(MOST_COUNTED);
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, cx| {
                if let Some(finding) = &mut this.finding {
                    finding.pause = COUNTING_PAUSE.max(started.elapsed() * REST);
                    (finding.starts, finding.is_counted, finding.counting) = (starts, true, None);
                }
                this.show_found(cx);
                if this.finding.as_ref().is_some_and(|finding| finding.is_outdated) {
                    this.count_matches(false, cx);
                }
            });
        }));
    }

    fn select_match(&self, found: RangeInclusive<Place>) {
        let Some(emulator) = &self.emulator else { return };
        let mut term = emulator.term.lock();
        let history = term.history_size() as i32;
        let point = |(line, column): Place| GridPoint::new(Line(line as i32 - history), Column(column));
        // Lines may have been cleared in the meantime.
        if point(*found.end()).line <= term.bottommost_line() && point(*found.end()).column <= term.last_column() {
            select(&mut term, &(point(*found.start())..=point(*found.end())));
        }
    }

    fn select_next(&mut self, direction: Direction) {
        let (Some(finding), Some(emulator)) = (&mut self.finding, &self.emulator) else { return };
        // Without this, all of the output would be searched for something that isn’t there.
        if finding.is_counted && finding.starts.is_empty() {
            return;
        }
        let mut term = emulator.term.lock();
        let selected = term.selection.as_ref().and_then(|selection| selection.to_range(&term));
        // Continue past the last match, or start from the newest output.
        let origin = match (selected, direction) {
            (Some(range), Direction::Left) => range.start.sub(&*term, Boundary::None, 1),
            (Some(range), Direction::Right) => range.end.add(&*term, Boundary::None, 1),
            (None, _) => GridPoint::new(term.bottommost_line(), term.last_column()),
        };
        let side = if direction == Direction::Left { Side::Right } else { Side::Left };
        if let Some(found) = term.search_next(&mut finding.pattern, origin, direction, side, None) {
            select(&mut term, &found);
        }
    }
}

fn select(term: &mut Term<Listener>, found: &Match) {
    let mut selection = Selection::new(SelectionType::Simple, *found.start(), Side::Left);
    selection.update(*found.end(), Side::Right);
    term.selection = Some(selection);
    let top = -(term.grid().display_offset() as i32);
    let rows = term.screen_lines() as i32;
    let line = found.start().line.0;
    if !(top + HIDDEN_ROWS..top + rows).contains(&line) {
        term.scroll_display(Scroll::Delta(top + rows / 3 - line));
    }
}
