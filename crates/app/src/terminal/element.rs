use std::sync::{Arc, PoisonError};
use std::time::Duration;

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point as GridPoint};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};
use gpui_kit::component::ActiveTheme;
use gpui_kit::*;
use thedott_core::models::HostColor;

use super::box_drawing;
use super::emulator::{GridSize, Listener, prompt_at};
use super::palette::{Palette, VISIBLE, readable};
use super::pictures::joined;
use super::view::{CommandRecord, TerminalView};
use crate::theme::host_color;

/// Space on the left for the marks beside each command.
pub const GUTTER: Pixels = px(22.0);
pub const INSET: Pixels = px(8.0);
const LINE_HEIGHT: f32 = 1.3;

/// Whether it is a part of a drawing, or of a prompt that continues the background of the text beside it. Its color has to
/// stay the same as that of the parts around it.
fn is_shape(character: char) -> bool {
    matches!(character, '\u{2500}'..='\u{259f}' | '\u{e0b0}'..='\u{e0d7}' | '\u{1fb00}'..='\u{1fbaf}')
}

/// Whether it fills an area, unlike a line, and so has to match the backgrounds beside it.
fn is_solid(character: char) -> bool {
    match character {
        // The thin separators between parts of a prompt.
        '\u{e0b1}' | '\u{e0b3}' | '\u{e0b5}' | '\u{e0b7}' | '\u{e0b9}' | '\u{e0bb}' | '\u{e0bd}' | '\u{e0bf}' => false,
        '\u{2500}'..='\u{257f}' => false,
        _ => is_shape(character),
    }
}

pub struct Block {
    pub prompt: u64,
    pub top: Pixels,
    pub bottom: Pixels,
    /// Whether the prompt itself is on screen.
    shows_prompt: bool,
    /// Columns left empty at the end of the prompt line.
    free_columns: usize,
}

/// Where the last frame drew things.
pub struct Frame {
    pub bounds: Bounds<Pixels>,
    pub grid: Bounds<Pixels>,
    pub cell: Size<Pixels>,
    pub display_offset: usize,
    pub cursor: Bounds<Pixels>,
    pub blocks: Vec<Block>,
    pub hovered_block: Option<u64>,
    /// The command whose output fills the top of the screen, named there while its prompt is out of sight.
    pub header: Option<(Bounds<Pixels>, u64)>,
}

impl Frame {
    pub fn block_at(&self, position: Point<Pixels>) -> Option<u64> {
        if !self.bounds.contains(&position) {
            return None;
        }
        self.blocks.iter().find(|block| block.top <= position.y && position.y < block.bottom).map(|block| block.prompt)
    }
}

/// Neighboring characters that look the same.
struct Run {
    origin: Point<Pixels>,
    text: String,
    /// How many characters the text has.
    length: usize,
    style: TextStyleKey,
    /// False for text the font must space itself, such as wide characters.
    is_fixed: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct TextStyleKey {
    color: Hsla,
    is_bold: bool,
    is_italic: bool,
    underline: Option<(Hsla, Underline)>,
    is_struck: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Underline {
    Single,
    Double,
    Wavy,
    Dotted,
    Dashed,
}

impl Underline {
    fn of(flags: Flags) -> Self {
        [
            (Flags::DOUBLE_UNDERLINE, Self::Double),
            (Flags::UNDERCURL, Self::Wavy),
            (Flags::DOTTED_UNDERLINE, Self::Dotted),
            (Flags::DASHED_UNDERLINE, Self::Dashed),
        ]
        .into_iter()
        .find_map(|(flag, underline)| flags.contains(flag).then_some(underline))
        .unwrap_or(Self::Single)
    }

    /// The parts of one cell that are drawn, as start and width, and how far below the usual line. They fit those of the
    /// next cell.
    fn parts(self, cell: Pixels) -> Vec<(Pixels, Pixels, Pixels)> {
        let zero = px(0.0);
        match self {
            // The text draws these itself.
            Self::Single | Self::Wavy => Vec::new(),
            Self::Double => vec![(zero, cell, px(-1.0)), (zero, cell, px(1.0))],
            Self::Dotted => (0..2).map(|part| (cell * (part as f32 / 2.0), px(1.5), zero)).collect(),
            Self::Dashed => vec![(cell * 0.2, cell * 0.6, zero)],
        }
    }
}

#[derive(Default)]
pub struct Drawing {
    fills: Vec<PaintQuad>,
    boxes: Vec<(char, Bounds<Pixels>, Hsla)>,
    /// What is visible of each picture, and where all of it would be.
    pictures: Vec<(Bounds<Pixels>, Bounds<Pixels>, Arc<RenderImage>)>,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    cursor: Vec<PaintQuad>,
    cursor_lines: Vec<(Point<Pixels>, ShapedLine)>,
    /// Drawn over everything else.
    header: Option<(Vec<PaintQuad>, Point<Pixels>, ShapedLine)>,
    row_height: Pixels,
}

pub struct TerminalElement {
    view: Entity<TerminalView>,
}

impl TerminalElement {
    pub fn new(view: Entity<TerminalView>) -> Self {
        Self { view }
    }
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = (Drawing, Hitbox);

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style { size: size(relative(1.0).into(), relative(1.0).into()), ..Style::default() };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let palette = Palette::new(cx);
        let drawing = self.view.update(cx, |view, cx| draw(view, bounds, &palette, window, cx));
        (drawing.unwrap_or_default(), hitbox)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        (drawing, hitbox): &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.view.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.view.clone()), cx);
        let has_link = self.view.read(cx).hovered_link.is_some();
        window.set_cursor_style(if has_link { CursorStyle::PointingHand } else { CursorStyle::IBeam }, hitbox);

        window.on_mouse_event({
            let (view, hitbox) = (self.view.clone(), hitbox.clone());
            move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    let is_inside = hitbox.is_hovered(window);
                    view.update(cx, |view, cx| view.mouse_move(event, is_inside, cx));
                }
            }
        });
        window.on_mouse_event({
            let view = self.view.clone();
            move |event: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble {
                    view.update(cx, |view, cx| view.mouse_up(event, cx));
                }
            }
        });

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for fill in drawing.fills.drain(..) {
                window.paint_quad(fill);
            }
            for (character, bounds, color) in drawing.boxes.drain(..) {
                box_drawing::paint(character, bounds, color, window);
            }
            for (visible, area, picture) in drawing.pictures.drain(..) {
                // One that can’t be drawn leaves its place empty.
                let _ = window.paint_image(visible, area, Corners::default(), picture, 0, false);
            }
            let row_height = drawing.row_height;
            // A glyph that can't be drawn leaves a gap; the rest of the screen is still useful.
            for (origin, line) in drawing.lines.drain(..) {
                let _ = line.paint(origin, row_height, TextAlign::Left, None, window, cx);
            }
            for quad in drawing.cursor.drain(..) {
                window.paint_quad(quad);
            }
            for (origin, line) in drawing.cursor_lines.drain(..) {
                let _ = line.paint(origin, row_height, TextAlign::Left, None, window, cx);
            }
            if let Some((quads, origin, line)) = drawing.header.take() {
                window.paint_layer(|window| {
                    for quad in quads {
                        window.paint_quad(quad);
                    }
                    let _ = line.paint(origin, row_height, TextAlign::Left, None, window, cx);
                });
            }
        });
    }
}

fn draw(
    view: &mut TerminalView,
    bounds: Bounds<Pixels>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut Context<TerminalView>,
) -> Option<Drawing> {
    view.is_drawn = true;
    let base_font = font(cx.theme().mono_font_family.clone());
    let font_size = cx.theme().mono_font_size;
    let text_system = window.text_system().clone();
    let font_id = text_system.resolve_font(&base_font);
    let scale = window.scale_factor();
    // Whole device pixels keep rows and columns from drifting apart.
    let snap = |value: Pixels| px((value.as_f32() * scale).round() / scale);
    let cell = size(
        snap(text_system.ch_advance(font_id, font_size).unwrap_or(font_size * 0.6)),
        snap(font_size * LINE_HEIGHT),
    );
    let area = Bounds::from_corners(
        point(bounds.left() + GUTTER, bounds.top() + INSET),
        point(bounds.right() - INSET, bounds.bottom() - INSET),
    );
    let grid_size = GridSize {
        columns: ((area.size.width / cell.width) as usize).max(2),
        rows: ((area.size.height / cell.height) as usize).max(1),
        cell_width: cell.width.as_f32() as u16,
        cell_height: cell.height.as_f32() as u16,
    };
    let grid =
        Bounds::new(area.origin, size(cell.width * grid_size.columns as f32, cell.height * grid_size.rows as f32));

    view.emulator.as_ref()?.resize(grid_size);
    let is_focused = view.focus.is_focused(window);
    let suggestion = is_focused.then(|| view.suggestion(cx)).flatten();
    let emulator = view.emulator.as_ref()?;
    let term = emulator.term.lock();
    let pictures = emulator.pictures.lock().unwrap_or_else(PoisonError::into_inner);
    let mut slices = Vec::new();
    let matches = view.finding.as_mut().map(|finding| finding.on_screen(&term)).unwrap_or_default();
    let mut matches = matches.into_iter().peekable();
    let content = term.renderable_content();
    let display_offset = content.display_offset;
    let mode = content.mode;
    let (selection_color, match_color) = (cx.theme().selection, host_color(HostColor::Orange, cx).opacity(0.35));

    let mut drawing = Drawing { row_height: cell.height, ..Drawing::default() };
    let mut runs: Vec<Run> = Vec::new();
    let mut cursor_character = (' ', Flags::empty());
    let position = |point: GridPoint| {
        let row = point.line.0 + display_offset as i32;
        gpui_kit::point(grid.left() + cell.width * point.column.0 as f32, grid.top() + cell.height * row as f32)
    };
    // The fill being extended along its row.
    let mut fill_run: Option<(Bounds<Pixels>, Hsla)> = None;
    // Cells beside each other mostly have the same colors.
    let mut last_colors = ((palette.foreground, palette.background, 0.0), palette.foreground);

    for indexed in content.display_iter {
        let (at, content_cell) = (indexed.point, indexed.cell);
        let flags = content_cell.flags;
        if at == content.cursor.point {
            cursor_character = (content_cell.c, flags);
        }
        // Swapped colors stay as they are: dark text on a light color reads well.
        let is_inverse = flags.contains(Flags::INVERSE);
        let resolve = |color, is_fill: bool| {
            if is_fill && !is_inverse {
                palette.resolve_fill(color, content.colors)
            } else {
                palette.resolve(color, content.colors)
            }
        };
        let mut foreground = resolve(content_cell.fg, is_solid(content_cell.c));
        let mut background = resolve(content_cell.bg, true);
        if is_inverse {
            std::mem::swap(&mut foreground, &mut background);
        }
        if flags.contains(Flags::DIM) {
            foreground = foreground.opacity(0.6);
        }
        let origin = position(at);

        let is_selected = content.selection.is_some_and(|selection| selection.contains(at));
        while matches.next_if(|found| *found.end() < at).is_some() {}
        let is_match = matches.peek().is_some_and(|found| found.contains(&at));
        let fill_color = if is_selected {
            Some(selection_color)
        } else if is_match {
            Some(match_color)
        } else {
            (background != palette.background).then_some(background)
        };
        fill_run = match (fill_run.take(), fill_color) {
            (Some((area, color)), Some(next)) if color == next && area.origin.y == origin.y => {
                Some((Bounds::from_corners(area.origin, origin + gpui_kit::point(cell.width, cell.height)), color))
            }
            (finished, next) => {
                drawing.fills.extend(finished.map(|(area, color)| fill(area, color)));
                next.map(|color| (Bounds::new(origin, cell), color))
            }
        };

        if pictures.covers(content_cell, at.column.0, origin, &mut slices)
            || flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN)
        {
            continue;
        }
        // Some hide text this way. A color of the 256 is only the same as the usual background by chance.
        let is_hidden = foreground == background
            && !matches!((content_cell.fg, content_cell.bg), (Color::Indexed(_), Color::Named(NamedColor::Background)));
        let has_text = !is_solid(content_cell.c) && !content_cell.c.is_whitespace();
        if has_text && !is_hidden && !flags.contains(Flags::DIM) {
            let needed = if is_shape(content_cell.c) { VISIBLE } else { Palette::needed_contrast(content_cell.bg) };
            let colors = (foreground, background, needed);
            if last_colors.0 != colors {
                last_colors = (colors, readable(foreground, background, needed));
            }
            foreground = last_colors.1;
        }
        let is_link = view.hovered_link.as_ref().is_some_and(|link| link.start <= at && at <= link.end);
        let underline = (flags.intersects(Flags::ALL_UNDERLINES) || is_link)
            .then(|| content_cell.underline_color().map_or(foreground, |color| palette.resolve(color, content.colors)))
            .map(|color| (color, Underline::of(flags)));
        let style = TextStyleKey {
            color: foreground,
            is_bold: flags.contains(Flags::BOLD),
            is_italic: flags.contains(Flags::ITALIC),
            underline,
            is_struck: flags.contains(Flags::STRIKEOUT),
        };
        let character = if content_cell.c.is_control() { ' ' } else { content_cell.c };
        if character == ' ' && underline.is_none() && !style.is_struck {
            continue;
        }
        if box_drawing::is_drawn(character) {
            drawing.boxes.push((character, Bounds::new(origin, cell), foreground));
            continue;
        }
        let extra = content_cell.zerowidth().unwrap_or_default();
        let is_fixed = !flags.contains(Flags::WIDE_CHAR) && extra.is_empty();
        match runs.last_mut() {
            Some(run)
                if is_fixed
                    && run.is_fixed
                    && run.style == style
                    && run.origin.y == origin.y
                    && run.origin.x + cell.width * run.length as f32 == origin.x =>
            {
                run.text.push(character);
                run.length += 1;
            }
            _ => runs.push(Run {
                origin,
                text: std::iter::once(character).chain(extra.iter().copied()).collect(),
                length: 1,
                style,
                is_fixed,
            }),
        }
    }
    drawing.fills.extend(fill_run.map(|(area, color)| fill(area, color)));
    drawing.pictures = joined(slices, cell.height).iter().filter_map(|slice| pictures.drawing(slice, cell)).collect();
    drop(pictures);

    let shape = |text: String, style: TextStyleKey, width: Option<Pixels>| {
        let run = TextRun {
            len: text.len(),
            font: Font {
                weight: if style.is_bold { FontWeight::BOLD } else { FontWeight::NORMAL },
                style: if style.is_italic { FontStyle::Italic } else { FontStyle::Normal },
                ..base_font.clone()
            },
            color: style.color,
            background_color: None,
            underline: style.underline.filter(|(_, kind)| matches!(kind, Underline::Single | Underline::Wavy)).map(
                |(color, kind)| UnderlineStyle {
                    color: Some(color),
                    thickness: px(1.0),
                    wavy: kind == Underline::Wavy,
                },
            ),
            strikethrough: style.is_struck.then(|| StrikethroughStyle { color: Some(style.color), thickness: px(1.0) }),
        };
        text_system.shape_line(text.into(), font_size, &[run], width)
    };
    for run in runs {
        let width = run.is_fixed.then_some(cell.width);
        let (origin, length, underline) = (run.origin, run.length, run.style.underline);
        let line = shape(run.text, run.style, width);
        if let Some((color, kind)) = underline {
            // Where the text would have its own line.
            let y = origin.y + (cell.height + line.ascent - line.descent) / 2.0 + line.descent * 0.618;
            let columns = if run.is_fixed { length } else { (line.width() / cell.width).round() as usize };
            for column in 0..columns {
                let start = origin.x + cell.width * column as f32;
                drawing.fills.extend(kind.parts(cell.width).into_iter().map(|(x, width, below)| {
                    fill(Bounds::new(point(start + x, y + below), size(width, px(1.0))), color)
                }));
            }
        }
        drawing.lines.push((origin, line));
    }

    // Cursor
    let cursor_origin = position(content.cursor.point);
    let cursor_width = if cursor_character.1.contains(Flags::WIDE_CHAR) { cell.width * 2.0 } else { cell.width };
    let cursor_bounds = Bounds::new(cursor_origin, size(cursor_width, cell.height));
    let plain = |color| TextStyleKey { color, is_bold: false, is_italic: false, underline: None, is_struck: false };
    let is_visible = grid.contains(&cursor_bounds.origin);
    let blinks = term.cursor_style().blinking
        && content.cursor.shape != CursorShape::Hidden
        && is_visible
        && is_focused
        && window.is_window_active()
        && view.composing.is_empty()
        && !cx.reduce_motion();
    let cursor_shape = if blinks && view.is_cursor_hidden() { CursorShape::Hidden } else { content.cursor.shape };
    if let Some((rest, free)) = suggestion {
        let mut rest: String = if rest.chars().count() > free {
            rest.chars().take(free.saturating_sub(1)).chain(['…']).collect()
        } else {
            rest
        };
        let mut origin = cursor_origin;
        // Only a block covers the first letter and draws it itself.
        if cursor_shape == CursorShape::Block
            && let Some(first) = rest.chars().next()
        {
            cursor_character.0 = first;
            rest.remove(0);
            origin.x += cell.width;
        }
        drawing.lines.push((origin, shape(rest, plain(palette.foreground.opacity(0.4)), None)));
    }
    if !view.composing.is_empty() && is_visible {
        let line = shape(
            view.composing.clone(),
            TextStyleKey { underline: Some((palette.foreground, Underline::Single)), ..plain(palette.foreground) },
            None,
        );
        let area = Bounds::new(cursor_origin, size(line.width(), cell.height));
        drawing.cursor.push(fill(area, palette.background));
        drawing.cursor_lines.push((cursor_origin, line));
    } else if is_visible {
        let color = palette.at(NamedColor::Cursor as usize, content.colors);
        match cursor_shape {
            CursorShape::Hidden => {}
            CursorShape::Block if is_focused => {
                drawing.cursor.push(fill(cursor_bounds, color));
                if !cursor_character.0.is_control() && cursor_character.0 != ' ' {
                    let line = shape(cursor_character.0.to_string(), plain(palette.background), None);
                    drawing.cursor_lines.push((cursor_origin, line));
                }
            }
            CursorShape::Beam if is_focused => {
                drawing.cursor.push(fill(Bounds::new(cursor_origin, size(px(2.0), cell.height)), color));
            }
            CursorShape::Underline if is_focused => {
                let origin = cursor_origin + point(px(0.0), cell.height - px(2.0));
                drawing.cursor.push(fill(Bounds::new(origin, size(cursor_width, px(2.0))), color));
            }
            _ => drawing.cursor.push(outline(cursor_bounds, color.opacity(0.6), BorderStyle::Solid)),
        }
    }

    // Commands
    let blocks = if mode.contains(TermMode::ALT_SCREEN) {
        Vec::new()
    } else {
        visible_blocks(&term, &view.records, grid, cell, display_offset)
    };
    let history = term.history_size();
    drop(term);
    view.set_blinking(blinks, cx);
    let mut frame =
        Frame { bounds, grid, cell, display_offset, cursor: cursor_bounds, blocks, hovered_block: None, header: None };
    frame.hovered_block = view.hovered_block(&frame);

    let mut marks = Vec::new();
    for block in &frame.blocks {
        let Some(record) = view.records.get(&block.prompt) else { continue };
        let is_hovered = frame.hovered_block == Some(block.prompt);
        if is_hovered {
            let area = Bounds::from_corners(
                point(bounds.left() + px(4.0), block.top),
                point(bounds.right() - px(4.0), block.bottom),
            );
            marks.push(fill(area, palette.foreground.opacity(0.03)).corner_radii(px(8.0)));
        }
        let failed = record.exit_status.is_some_and(|status| status != 0);
        let color = if record.is_running() {
            cx.theme().link
        } else if failed {
            cx.theme().danger
        } else {
            palette.foreground.opacity(0.18)
        };
        let width = px(3.0);
        let bar = Bounds::from_corners(
            point(bounds.left() + px(11.0) - width / 2.0, block.top + px(2.0)),
            point(bounds.left() + px(11.0) + width / 2.0, (block.bottom - px(2.0)).max(block.top + px(2.0))),
        );
        marks.push(fill(bar, color).corner_radii(width / 2.0));

        // The hovered command shows its buttons in this place.
        if let Some(text) = result_text(record).filter(|_| block.shows_prompt && !is_hovered) {
            let columns = text.chars().count();
            if block.free_columns > columns + 3 {
                let color = if failed { cx.theme().danger } else { cx.theme().muted_foreground };
                let line = shape(text, plain(color), Some(cell.width));
                let origin = point(grid.right() - cell.width * columns as f32 - px(6.0), block.top);
                drawing.lines.push((origin, line));
            }
        }
    }
    drawing.fills.splice(0..0, marks);

    let top_block = frame.blocks.first().filter(|block| display_offset > 0 && !block.shows_prompt);
    if let Some(block) = top_block
        && let Some(command) = view.records.get(&block.prompt).and_then(|record| record.command.as_deref())
    {
        let area = Bounds::new(bounds.origin, size(bounds.size.width, cell.height + px(12.0)));
        let columns = grid_size.columns.saturating_sub(2);
        let is_cut = command.chars().count() > columns;
        let text = command.chars().take(columns).chain(is_cut.then_some('…')).collect();
        let edge = Bounds::new(point(area.left(), area.bottom() - px(1.0)), size(area.size.width, px(1.0)));
        let quads = vec![fill(area, palette.background), fill(edge, cx.theme().border)];
        let line = shape(text, plain(cx.theme().muted_foreground), None);
        drawing.header = Some((quads, point(grid.left(), bounds.top() + px(6.0)), line));
        frame.header = Some((area, block.prompt));
    }

    // Position in the output, while scrolled back.
    if display_offset > 0 {
        let total = (history + grid_size.rows) as f32;
        let height = (bounds.size.height * (grid_size.rows as f32 / total)).max(px(24.0));
        let progress = 1.0 - display_offset as f32 / history as f32;
        let top = bounds.top() + (bounds.size.height - height) * progress;
        let thumb = Bounds::new(point(bounds.right() - px(6.0), top), size(px(4.0), height));
        drawing.cursor.push(fill(thumb, cx.theme().scrollbar_thumb).corner_radii(px(2.0)));
    }

    view.frame = Some(frame);
    Some(drawing)
}

/// The commands on screen: each reaches from its prompt to the next one.
fn visible_blocks(
    term: &Term<Listener>,
    records: &std::collections::BTreeMap<u64, CommandRecord>,
    grid: Bounds<Pixels>,
    cell: Size<Pixels>,
    display_offset: usize,
) -> Vec<Block> {
    let first = -(display_offset as i32);
    let last = first + term.screen_lines() as i32 - 1;
    let used_to = term.grid().cursor.point.line.0.min(last);
    let y = |line: i32| grid.top() + cell.height * (line - first) as f32;

    let mut starts: Vec<(u64, i32)> = Vec::new();
    for line in first..=last {
        if let Some(prompt) = prompt_at(term, Line(line))
            && starts.last().is_none_or(|(last, _)| *last != prompt)
        {
            starts.push((prompt, line));
        }
    }
    let mut shows_first_prompt = true;
    if starts.first().is_none_or(|(_, line)| *line > first) || prompt_at(term, Line(first)).is_some() {
        // The command at the top may have started above the screen.
        let mut lines_above = (term.topmost_line().0..first).rev().map(Line);
        let above = match starts.first() {
            Some((next, _)) if lines_above.next().and_then(|line| prompt_at(term, line)) == Some(*next) => Some(*next),
            // Looking through long output for its prompt takes too long to do it each time.
            Some((next, _)) => records.range(..next).next_back().map(|(prompt, _)| *prompt),
            None if display_offset == 0 => records.keys().next_back().copied(),
            None => lines_above.find_map(|line| prompt_at(term, line)),
        };
        match (above, starts.first()) {
            (Some(prompt), Some((next, _))) if prompt == *next => shows_first_prompt = false,
            (Some(prompt), next) if next.is_none_or(|(_, line)| *line > first) => {
                starts.insert(0, (prompt, first));
                shows_first_prompt = false;
            }
            _ => {}
        }
    }

    let mut blocks = Vec::new();
    for (index, (prompt, line)) in starts.iter().enumerate() {
        if records.get(prompt).is_none_or(|record| record.command.is_none()) {
            continue;
        }
        let end = starts.get(index + 1).map_or(used_to, |(_, next)| next - 1);
        if end < *line {
            continue;
        }
        let row = &term.grid()[Line(*line)];
        let used =
            (0..term.columns()).rev().find(|column| row[Column(*column)].c != ' ').map_or(0, |column| column + 1);
        blocks.push(Block {
            prompt: *prompt,
            top: y(*line),
            bottom: y(end + 1),
            shows_prompt: index > 0 || shows_first_prompt,
            free_columns: term.columns() - used,
        });
    }
    blocks
}

/// The exit status and duration, when they are worth showing.
fn result_text(record: &CommandRecord) -> Option<String> {
    let (duration, status) = (record.duration?, record.exit_status?);
    let mut parts = Vec::new();
    if status != 0 {
        parts.push(format!("Exit {status}"));
    }
    if duration >= Duration::from_secs(1) {
        let seconds = duration.as_secs();
        parts.push(match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
            (0, 0, seconds) => format!("{seconds}s"),
            (0, minutes, seconds) => format!("{minutes}m {seconds}s"),
            (hours, minutes, seconds) => format!("{hours}h {minutes}m {seconds}s"),
        });
    }
    (!parts.is_empty()).then(|| parts.join("  "))
}
