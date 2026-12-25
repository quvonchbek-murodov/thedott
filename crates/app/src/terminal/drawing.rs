use std::fmt::Write;

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::COUNT;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};

use super::emulator::Listener;

/// Modes that programs turn on, by the number they do it with.
const MODES: [(TermMode, &str); 10] = [
    (TermMode::APP_CURSOR, "?1"),
    (TermMode::MOUSE_REPORT_CLICK, "?1000"),
    (TermMode::MOUSE_DRAG, "?1002"),
    (TermMode::MOUSE_MOTION, "?1003"),
    (TermMode::FOCUS_IN_OUT, "?1004"),
    (TermMode::UTF8_MOUSE, "?1005"),
    (TermMode::SGR_MOUSE, "?1006"),
    (TermMode::BRACKETED_PASTE, "?2004"),
    (TermMode::LINE_FEED_NEW_LINE, "20"),
    (TermMode::INSERT, "4"),
];
/// Those that are on unless a program turns them off.
const USUAL_MODES: [(TermMode, &str); 3] =
    [(TermMode::LINE_WRAP, "?7"), (TermMode::ALTERNATE_SCROLL, "?1007"), (TermMode::SHOW_CURSOR, "?25")];
const KEY_REPORTS: [(TermMode, u8); 5] = [
    (TermMode::DISAMBIGUATE_ESC_CODES, 1),
    (TermMode::REPORT_EVENT_TYPES, 2),
    (TermMode::REPORT_ALTERNATE_KEYS, 4),
    (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
    (TermMode::REPORT_ASSOCIATED_TEXT, 16),
];

/// Everything on and above the screen, in the form in which a program would print it. A new terminal of the same size
/// that gets this looks and behaves the same. Of the terminal here, only the text above a full-screen program is left.
pub fn draw(term: &mut Term<Listener>) -> String {
    let mode = *term.mode();
    let mut colors = String::new();
    for index in 0..COUNT {
        let Some(color) = term.colors()[index] else { continue };
        let name = match index {
            0..=255 => format!("4;{index}"),
            _ if index == NamedColor::Foreground as usize => "10".into(),
            _ if index == NamedColor::Background as usize => "11".into(),
            _ if index == NamedColor::Cursor as usize => "12".into(),
            _ => continue,
        };
        let _ = write!(colors, "\x1b]{name};#{:02x}{:02x}{:02x}\x07", color.r, color.g, color.b);
    }
    let cursor = term.cursor_style();
    let front = screen(term);
    let mut drawing = colors;
    if mode.contains(TermMode::ALT_SCREEN) {
        term.swap_alt();
        drawing.push_str(&screen(term));
        // It is filled with the color that is set, and the cursor stays where it was on the first screen.
        drawing.push_str("\x1b[0m\x1b]8;;\x07\x1b[?1049h\x1b[H");
    }
    drawing.push_str(&front);
    for (_, number) in MODES.iter().filter(|(on, _)| mode.contains(*on)) {
        let _ = write!(drawing, "\x1b[{number}h");
    }
    for (_, number) in USUAL_MODES.iter().filter(|(on, _)| !mode.contains(*on)) {
        let _ = write!(drawing, "\x1b[{number}l");
    }
    if mode.contains(TermMode::APP_KEYPAD) {
        drawing.push_str("\x1b=");
    }
    let shape = match cursor.shape {
        CursorShape::Underline => 4,
        CursorShape::Beam => 6,
        _ => 2,
    };
    let _ = write!(drawing, "\x1b[{} q", if cursor.blinking { shape - 1 } else { shape });
    drawing
}

/// The lines of one of the two screens, its cursors and how it reports keys.
fn screen(term: &Term<Listener>) -> String {
    let grid = term.grid();
    let mut drawing = String::new();
    let mut style = Cell::default();
    let mut goes_on = false;
    for line in (term.topmost_line().0..=term.bottommost_line().0).map(Line) {
        let row = &grid[line];
        let is_wrapped = row[term.last_column()].flags.contains(Flags::WRAPLINE);
        let is_blank = |column: &usize| {
            let cell = &row[Column(*column)];
            matches!(cell.c, ' ' | '\t') && cell.zerowidth().is_none() && is_same_style(cell, &Cell::default())
        };
        // Going on in a new line fills all of it with the color of what comes first, so nothing is left out there.
        let is_whole = is_wrapped || goes_on;
        let blank = if is_whole { 0 } else { (0..term.columns()).rev().take_while(is_blank).count() };
        goes_on = is_wrapped;
        for column in (0..term.columns() - blank).map(Column) {
            let cell = &row[column];
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            if !is_same_style(cell, &style) {
                set_style(cell, &mut drawing);
                style = cell.clone();
            }
            drawing.push(if cell.c.is_control() { ' ' } else { cell.c });
            drawing.extend(cell.zerowidth().into_iter().flatten());
        }
        if !is_same_style(&style, &Cell::default()) {
            style = Cell::default();
            set_style(&style, &mut drawing);
        }
        if !is_wrapped && line < term.bottommost_line() {
            drawing.push_str("\r\n");
        }
    }
    let go_to = |point: Point| format!("\x1b[{};{}H", point.line.0 + 1, point.column.0 + 1);
    drawing.push_str(&go_to(grid.saved_cursor.point));
    drawing.push_str("\x1b7");
    let mut cursor = grid.cursor.point;
    if grid.cursor.input_needs_wrap {
        // The line is full, and what comes next belongs on a new one. Only printing the last character brings that about.
        if grid[cursor].flags.contains(Flags::WIDE_CHAR_SPACER) {
            cursor.column -= 1;
        }
        let cell = &grid[cursor];
        drawing.push_str(&go_to(cursor));
        set_style(cell, &mut drawing);
        drawing.push(if cell.c.is_control() { ' ' } else { cell.c });
        drawing.extend(cell.zerowidth().into_iter().flatten());
    } else {
        drawing.push_str(&go_to(cursor));
    }
    // What is printed next looks like what came before.
    set_style(&grid.cursor.template, &mut drawing);
    let reports: u8 = KEY_REPORTS.iter().filter(|(on, _)| term.mode().contains(*on)).map(|(_, number)| number).sum();
    if reports > 0 {
        let _ = write!(drawing, "\x1b[>{reports}u");
    }
    drawing
}

fn is_same_style(one: &Cell, other: &Cell) -> bool {
    let not_style = Flags::WRAPLINE | Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
    one.fg == other.fg
        && one.bg == other.bg
        && one.flags - not_style == other.flags - not_style
        && one.underline_color() == other.underline_color()
        && one.hyperlink() == other.hyperlink()
}

fn set_style(cell: &Cell, drawing: &mut String) {
    const LOOKS: [(Flags, &str); 11] = [
        (Flags::BOLD, "1"),
        (Flags::DIM, "2"),
        (Flags::ITALIC, "3"),
        (Flags::UNDERLINE, "4"),
        (Flags::DOUBLE_UNDERLINE, "4:2"),
        (Flags::UNDERCURL, "4:3"),
        (Flags::DOTTED_UNDERLINE, "4:4"),
        (Flags::DASHED_UNDERLINE, "4:5"),
        (Flags::INVERSE, "7"),
        (Flags::HIDDEN, "8"),
        (Flags::STRIKEOUT, "9"),
    ];
    drawing.push_str("\x1b[0");
    for (_, number) in LOOKS.iter().filter(|(look, _)| cell.flags.contains(*look)) {
        let _ = write!(drawing, ";{number}");
    }
    let foreground = Color::Named(NamedColor::Foreground);
    let background = Color::Named(NamedColor::Background);
    let colors = [(cell.fg, 30, foreground), (cell.bg, 40, background)];
    let colors = colors.into_iter().filter(|(color, _, usual)| color != usual);
    let underline = cell.underline_color().map(|color| (color, 50, foreground));
    for (color, first, _) in colors.chain(underline) {
        let _ = match color {
            Color::Spec(rgb) => write!(drawing, ";{};2;{};{};{}", first + 8, rgb.r, rgb.g, rgb.b),
            Color::Indexed(index) => write!(drawing, ";{};5;{index}", first + 8),
            Color::Named(name) => match name as usize {
                index @ 0..=7 if first < 50 => write!(drawing, ";{}", first + index),
                index @ 8..=15 if first < 50 => write!(drawing, ";{}", first + 52 + index),
                index @ 0..=15 => write!(drawing, ";{};5;{index}", first + 8),
                _ => Ok(()),
            },
        };
    }
    drawing.push('m');
    drawing.push_str("\x1b]8;");
    if let Some(link) = cell.hyperlink() {
        // An id with one of these would end early.
        if !link.id().contains([';', ':']) {
            let _ = write!(drawing, "id={}", link.id());
        }
        let _ = write!(drawing, ";{}", link.uri());
    } else {
        drawing.push(';');
    }
    drawing.push('\x07');
}
