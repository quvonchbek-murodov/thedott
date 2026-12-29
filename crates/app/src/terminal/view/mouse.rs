use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use gpui_kit::*;

use super::super::element::Frame;
use super::super::links::{self, Link, Target};
use super::{TerminalView, TerminalViewEvent};
use crate::settings::Settings;

impl TerminalView {
    /// The cell under a position in the window, and which half of it.
    fn cell_at(&self, position: Point<Pixels>) -> Option<(GridPoint, Side)> {
        let frame = self.frame.as_ref()?;
        let size = self.emulator.as_ref()?.size();
        let offset = position - frame.grid.origin;
        let column = (offset.x / frame.cell.width).max(0.0);
        let row = (offset.y / frame.cell.height).max(0.0) as usize;
        let side = if column.fract() < 0.5 && column < size.columns as f32 { Side::Left } else { Side::Right };
        let column = Column((column as usize).min(size.columns - 1));
        let line = Line(row.min(size.rows - 1) as i32 - frame.display_offset as i32);
        Some((GridPoint::new(line, column), side))
    }

    fn mouse_mode(&self, modifiers: Modifiers) -> Option<TermMode> {
        let mode = *self.emulator.as_ref()?.term.lock().mode();
        // Shift selects text even while a program handles the mouse.
        (mode.intersects(TermMode::MOUSE_MODE) && !modifiers.shift).then_some(mode)
    }

    fn report_mouse(
        &self,
        button: u8,
        is_pressed: bool,
        position: Point<Pixels>,
        modifiers: Modifiers,
        mode: TermMode,
    ) {
        let (Some((point, _)), Some(emulator), Some(frame)) = (self.cell_at(position), &self.emulator, &self.frame)
        else {
            return;
        };
        let button = button + 8 * modifiers.alt as u8 + 16 * modifiers.control as u8;
        let (column, row) = (point.column.0 + 1, point.line.0 + frame.display_offset as i32 + 1);
        if mode.contains(TermMode::SGR_MOUSE) {
            emulator.write(format!("\x1b[<{button};{column};{row}{}", if is_pressed { 'M' } else { 'm' }));
        } else if column <= 223 && row <= 223 {
            let button = if is_pressed { button } else { 3 };
            emulator.write(vec![0x1b, b'[', b'M', 32 + button, 32 + column as u8, 32 + row as u8]);
        }
    }

    pub(super) fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.stop_picking(cx);
        let Some(frame) = &self.frame else { return };
        if let Some((_, prompt)) = frame.header.filter(|(area, _)| area.contains(&event.position)) {
            return self.scroll_to_prompt(prompt, cx);
        }
        if event.position.x < frame.grid.left()
            && let Some(prompt) = frame.block_at(event.position)
        {
            return self.select_output(prompt, cx);
        }
        if event.modifiers.platform && event.button == MouseButton::Left {
            return self.open_link(event.position, cx);
        }
        if let (Some(mode), Some(button)) = (self.mouse_mode(event.modifiers), button_code(event.button)) {
            self.pressed_button = Some(event.button);
            self.reported_cell = self.cell_at(event.position).map(|(cell, _)| cell);
            return self.report_mouse(button, true, event.position, event.modifiers, mode);
        }
        let (Some((point, side)), Some(emulator)) = (self.cell_at(event.position), &self.emulator) else { return };
        if event.button != MouseButton::Left {
            return;
        }
        let mut term = emulator.term.lock();
        if event.modifiers.shift
            && let Some(selection) = &mut term.selection
        {
            selection.update(point, side);
        } else {
            let kind = match event.click_count {
                1 if event.modifiers.alt => SelectionType::Block,
                1 => SelectionType::Simple,
                2 => SelectionType::Semantic,
                _ => SelectionType::Lines,
            };
            term.selection = Some(Selection::new(kind, point, side));
        }
        self.is_selecting = true;
        cx.notify();
    }

    /// Follows the pointer everywhere, so that a selection can continue outside the terminal.
    pub(in crate::terminal) fn mouse_move(&mut self, event: &MouseMoveEvent, is_inside: bool, cx: &mut Context<Self>) {
        self.mouse = is_inside.then_some(event.position);
        if is_inside {
            self.block_with_pointer_on_actions = None;
        }
        if self.is_selecting {
            let (Some((mut point, side)), Some(frame), Some(emulator)) =
                (self.cell_at(event.position), &self.frame, &self.emulator)
            else {
                return;
            };
            let mut term = emulator.term.lock();
            if event.position.y < frame.grid.top() {
                term.scroll_display(Scroll::Delta(1));
            } else if event.position.y > frame.grid.bottom() {
                term.scroll_display(Scroll::Delta(-1));
            }
            // The row that has just appeared belongs to the selection too.
            point.line = point.line + frame.display_offset - term.grid().display_offset();
            if let Some(selection) = &mut term.selection {
                selection.update(point, side);
            }
            return cx.notify();
        }
        if let Some(mode) = self.mouse_mode(event.modifiers)
            && (is_inside || self.pressed_button.is_some())
        {
            let pressed = self.pressed_button.and_then(button_code);
            if mode.contains(TermMode::MOUSE_MOTION) || (mode.contains(TermMode::MOUSE_DRAG) && pressed.is_some()) {
                // The pointer moves many times within a cell, and programs may draw everything again each time.
                let cell = self.cell_at(event.position).map(|(cell, _)| cell);
                if std::mem::replace(&mut self.reported_cell, cell) != cell {
                    self.report_mouse(32 + pressed.unwrap_or(3), true, event.position, event.modifiers, mode);
                }
            }
        }
        self.update_hover(event.modifiers, cx);
    }

    pub(super) fn update_hover(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        let link = self.mouse.filter(|_| modifiers.platform).and_then(|position| self.link_at(position));
        let block = self.frame.as_ref().and_then(|frame| self.hovered_block(frame));
        let hovered = self.frame.as_ref().and_then(|frame| frame.hovered_block);
        if link != self.hovered_link || block != hovered {
            self.hovered_link = link;
            cx.notify();
        }
    }

    pub(in crate::terminal) fn mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.is_selecting) {
            let Some(emulator) = &self.emulator else { return };
            let mut term = emulator.term.lock();
            if term.selection.as_ref().is_some_and(Selection::is_empty) {
                term.selection = None;
            }
            drop(term);
            if Settings::get(cx).copies_on_select {
                self.copy_selection(cx);
            }
            return cx.notify();
        }
        if let Some(button) = self.pressed_button.take_if(|button| *button == event.button).and_then(button_code)
            // The program was told of the press, so it needs the end of it even if Shift is down by now.
            && let Some(mode) = self.mouse_mode(Modifiers::default())
        {
            self.report_mouse(button, false, event.position, event.modifiers, mode);
        }
    }

    pub(super) fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (Some(frame), Some(emulator)) = (&self.frame, &self.emulator) else { return };
        let height = frame.cell.height;
        self.scroll_remainder += event.delta.pixel_delta(height).y;
        let lines = (self.scroll_remainder / height) as i32;
        if lines == 0 {
            return;
        }
        self.scroll_remainder -= height * lines as f32;
        let mode = *emulator.term.lock().mode();
        if self.mouse_mode(event.modifiers).is_some() {
            let button = if lines > 0 { 64 } else { 65 };
            for _ in 0..lines.abs() {
                self.report_mouse(button, true, event.position, event.modifiers, mode);
            }
        } else if mode.contains(TermMode::ALT_SCREEN) {
            // Pagers and editors without mouse support scroll with the arrow keys.
            if mode.contains(TermMode::ALTERNATE_SCROLL) {
                let prefix = if mode.contains(TermMode::APP_CURSOR) { "\x1bO" } else { "\x1b[" };
                let arrow = format!("{prefix}{}", if lines > 0 { 'A' } else { 'B' });
                emulator.write(arrow.repeat(lines.unsigned_abs() as usize));
            }
        } else {
            emulator.term.lock().scroll_display(Scroll::Delta(lines));
            self.update_picks();
            cx.notify();
        }
    }

    fn link_at(&self, position: Point<Pixels>) -> Option<Link> {
        let (point, _) = self.cell_at(position)?;
        let term = self.emulator.as_ref()?.term.lock();
        // Old lines may have been cleared since the last frame.
        (point.line >= term.topmost_line()).then(|| links::at(&term, point)).flatten()
    }

    fn open_link(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        match self.link_at(position).map(|link| link.target) {
            Some(Target::Url(url)) => cx.open_url(&url),
            Some(Target::Path(path)) => cx.emit(TerminalViewEvent::OpenPath(path)),
            None => {}
        }
    }

    pub(in crate::terminal) fn hovered_block(&self, frame: &Frame) -> Option<u64> {
        if self.is_selecting {
            return None;
        }
        let is_shown = |prompt: &u64| frame.blocks.iter().any(|block| block.prompt == *prompt);
        let block = self.block_with_pointer_on_actions.filter(is_shown);
        block.or_else(|| self.mouse.and_then(|position| frame.block_at(position)))
    }
}

fn button_code(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        _ => None,
    }
}
