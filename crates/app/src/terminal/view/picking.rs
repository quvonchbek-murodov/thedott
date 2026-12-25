use std::collections::HashMap;

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point as GridPoint};
use alacritty_terminal::term::cell::Flags;
use gpui_kit::component::ActiveTheme;
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::{screen_picks, shell_integration};

use super::super::emulator::Listener;
use super::super::links::{self, Target};
use super::{TerminalView, TerminalViewEvent};
use crate::{theme, ui};

/// Those under the fingers come first.
const LETTERS: &str = "asdfghjklqwertyuiopzxcvbnm";

/// Parts of the screen that can be taken by typing the letters shown at them.
pub(super) struct Picking {
    picks: Vec<Pick>,
    /// The letters of each text, which stay the same while the output moves.
    labels: HashMap<String, String>,
    unused: std::vec::IntoIter<String>,
    typed: String,
}

struct Pick {
    text: String,
    start: GridPoint,
    /// How many cells it takes up in its first row.
    length: usize,
}

impl Picking {
    fn update(&mut self, picks: Vec<Pick>) {
        for pick in &picks {
            if !self.labels.contains_key(&pick.text)
                && let Some(label) = self.unused.next()
            {
                self.labels.insert(pick.text.clone(), label);
            }
        }
        self.picks = picks;
    }
}

impl TerminalView {
    /// Shows letters at everything on the screen that is worth copying.
    pub fn start_picking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(emulator) = &self.emulator else { return };
        window.focus(&self.focus, cx);
        let picks = picks(&emulator.term.lock());
        let letters = || LETTERS.chars().map(String::from);
        // One label must not be the start of another.
        let labels: Vec<String> = if picks.len() <= LETTERS.len() {
            letters().collect()
        } else {
            letters().flat_map(|first| letters().map(move |second| format!("{first}{second}"))).collect()
        };
        let mut picking =
            Picking { picks: Vec::new(), labels: HashMap::new(), unused: labels.into_iter(), typed: String::new() };
        picking.update(picks);
        self.picking = Some(picking);
        cx.notify();
    }

    pub(super) fn stop_picking(&mut self, cx: &mut Context<Self>) {
        if self.picking.take().is_some() {
            cx.notify();
        }
    }

    /// Follows the output, which goes on in the meantime.
    pub(super) fn update_picks(&mut self) {
        if let (Some(picking), Some(emulator)) = (&mut self.picking, &self.emulator) {
            picking.update(picks(&emulator.term.lock()));
        }
    }

    /// Takes a key while letters are shown. Returns whether there were any.
    pub(super) fn pick_with(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(picking) = &mut self.picking else { return false };
        cx.notify();
        let modifiers = keystroke.modifiers;
        let letter = Some(&*keystroke.key).filter(|key| LETTERS.contains(key) && key.len() == 1);
        let Some(letter) = letter.filter(|_| !modifiers.control && !modifiers.platform) else {
            if keystroke.key != "backspace" || picking.typed.pop().is_none() {
                self.picking = None;
            }
            return true;
        };
        picking.typed.push_str(letter);
        let typed = &picking.typed;
        let is_chosen = |pick: &&Pick| picking.labels.get(&pick.text) == Some(typed);
        let Some(pick) = picking.picks.iter().find(is_chosen) else {
            if !picking.picks.iter().any(|pick| label_starts_with(&picking.labels, pick, typed)) {
                picking.typed.clear();
            }
            return true;
        };
        let (text, start) = (pick.text.clone(), pick.start);
        self.picking = None;
        if modifiers.alt {
            let link = self.emulator.as_ref().and_then(|emulator| links::at(&emulator.term.lock(), start));
            match link.map(|link| link.target) {
                Some(Target::Url(url)) => cx.open_url(&url),
                Some(Target::Path(_)) => cx.emit(TerminalViewEvent::OpenPath(text)),
                None => {}
            }
        } else if modifiers.shift {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        } else if self.is_at_prompt() {
            self.paste_text(&as_word(&text), cx);
        } else {
            self.paste_text(&text, cx);
        }
        true
    }

    pub(super) fn pick_labels(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (Some(picking), Some(frame)) = (&self.picking, &self.frame) else { return Vec::new() };
        let origin = frame.grid.origin - frame.bounds.origin;
        let place = |pick: &Pick| {
            let row = pick.start.line.0 + frame.display_offset as i32;
            origin + point(frame.cell.width * pick.start.column.0 as f32, frame.cell.height * row as f32)
        };
        let shown = picking.picks.iter().filter(|pick| label_starts_with(&picking.labels, pick, &picking.typed));
        let labels = shown.filter_map(|pick| {
            let (at, label) = (place(pick), picking.labels.get(&pick.text)?);
            let area = div()
                .absolute()
                .left(at.x)
                .top(at.y)
                .w(frame.cell.width * pick.length as f32)
                .h(frame.cell.height)
                .rounded_sm()
                .bg(cx.theme().link.opacity(0.15))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .h_full()
                        .rounded_sm()
                        .bg(cx.theme().link)
                        .text_color(cx.theme().background)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(cx.theme().mono_font_size)
                        .line_height(frame.cell.height)
                        .child(label[picking.typed.len()..].to_string()),
                );
            Some(area.into_any_element())
        });
        let text = if picking.picks.is_empty() {
            "There is nothing to pick on the screen"
        } else {
            "Type the letters to add the text at the cursor. ⇧ copies it, ⌥ opens it."
        };
        let hint = ui::small(cx)
            .absolute()
            .top_2()
            .right_3()
            .px_3()
            .py_1p5()
            .rounded(theme::CONTROL_RADIUS)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .shadow_md()
            .child(text);
        labels.chain([hint.into_any_element()]).collect()
    }
}

fn label_starts_with(labels: &HashMap<String, String>, pick: &Pick, typed: &str) -> bool {
    labels.get(&pick.text).is_some_and(|label| label.starts_with(typed))
}

/// Text for the prompt of a shell, in quotes only if it needs them.
fn as_word(text: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || "/._-:@+%,".contains(c);
    match text.strip_prefix("~/").unwrap_or(text).chars().all(is_plain) {
        true => text.into(),
        false => shell_integration::quoted(text),
    }
}

/// What can be picked on the visible part of the screen, the lowest first, and each text only once.
fn picks(term: &Term<Listener>) -> Vec<Pick> {
    let grid = term.grid();
    let first = -(grid.display_offset() as i32);
    let mut text = String::new();
    // Where each character of the text is, by its first byte.
    let mut places: Vec<(usize, GridPoint)> = Vec::new();
    for line in (first..first + grid.screen_lines() as i32).map(Line) {
        for column in (0..grid.columns()).map(Column) {
            let cell = &grid[line][column];
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            places.push((text.len(), GridPoint::new(line, column)));
            text.push(if cell.c.is_control() { ' ' } else { cell.c });
        }
        if !grid[line][Column(grid.columns() - 1)].flags.contains(Flags::WRAPLINE) {
            text.push('\n');
        }
    }
    let mut picks: Vec<Pick> = Vec::new();
    for range in screen_picks::find(&text).into_iter().rev() {
        let from = places.partition_point(|(byte, _)| *byte < range.start);
        let to = places.partition_point(|(byte, _)| *byte < range.end);
        let Some((_, start)) = places.get(from).copied() else { continue };
        let end = places[from..to].iter().rfind(|(_, place)| place.line == start.line).map_or(start, |(_, end)| *end);
        let is_wide = grid[end].flags.contains(Flags::WIDE_CHAR);
        let length = end.column.0 + 1 + usize::from(is_wide) - start.column.0;
        let text = &text[range];
        if !picks.iter().any(|pick| pick.text == text) {
            picks.push(Pick { text: text.into(), start, length });
        }
    }
    picks
}
