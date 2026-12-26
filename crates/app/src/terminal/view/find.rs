use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Boundary, Direction, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::search::RegexSearch;
use gpui_kit::base::input::Search;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::super::find_bar::{FindBar, FindEvent};
use super::TerminalView;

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
                self.look_for(text, Direction::Left, cx);
            }
            FindEvent::Continue(text, direction) => self.look_for(text, *direction, cx),
            FindEvent::Close => {
                self.find_bar = None;
                window.focus(&self.focus, cx);
                cx.notify();
            }
        }
    }

    pub fn find_again(&mut self, direction: Direction, cx: &mut Context<Self>) {
        if let Some(bar) = &self.find_bar {
            let text = bar.read(cx).text(cx);
            self.look_for(&text, direction, cx);
        }
    }

    fn look_for(&mut self, text: &str, direction: Direction, cx: &mut Context<Self>) {
        let is_missing = !text.is_empty() && !self.find(text, direction);
        if let Some(bar) = &self.find_bar {
            bar.update(cx, |bar, cx| bar.show_missing(is_missing, cx));
        }
        cx.notify();
    }

    fn clear_selection(&self) {
        if let Some(emulator) = &self.emulator {
            emulator.term.lock().selection = None;
        }
    }

    /// Selects the next match, if there is one.
    fn find(&mut self, text: &str, direction: Direction) -> bool {
        let Some(emulator) = &self.emulator else { return false };
        let mut term = emulator.term.lock();
        let selected = term.selection.as_ref().and_then(|selection| selection.to_range(&term));
        term.selection = None;
        // With a backslash, these two would stand for the edge of a word.
        let is_special = |c: char| c.is_ascii_punctuation() && !matches!(c, '<' | '>');
        let pattern: String = text.chars().flat_map(|c| [is_special(c).then_some('\\'), Some(c)]).flatten().collect();
        let Ok(mut search) = RegexSearch::new(&pattern) else { return false };
        let bottom = GridPoint::new(term.bottommost_line(), term.last_column());
        // Continue past the last match, or start from the newest output.
        let origin = match (selected, direction) {
            (Some(range), Direction::Left) => range.start.sub(&*term, Boundary::None, 1),
            (Some(range), Direction::Right) => range.end.add(&*term, Boundary::None, 1),
            (None, _) => bottom,
        };
        let side = if direction == Direction::Left { Side::Right } else { Side::Left };
        let Some(found) = term.search_next(&mut search, origin, direction, side, None) else { return false };
        let mut selection = Selection::new(SelectionType::Simple, *found.start(), Side::Left);
        selection.update(*found.end(), Side::Right);
        term.selection = Some(selection);
        term.scroll_to_point(*found.start());
        true
    }
}
