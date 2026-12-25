use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Point as GridPoint};
use alacritty_terminal::term::cell::{Cell, Hyperlink};
use alacritty_terminal::vte::ansi::{Color, Handler, Rgb};
use gpui_kit::{Bounds, Pixels, Point, RenderImage, Size, point, size};
use image::imageops;
use image::{Frame, RgbaImage};
use thedott_core::services::terminal_pictures::{Length, PictureEvent, Placement, Removal};

use super::emulator::{GridSize, Listener};

/// Marks the cells that a picture covers, as a link that no program uses. This way it scrolls with the text and goes
/// when something else is printed there. The number of the picture, the row in it and the column where it starts follow.
const PICTURE_LINK: &str = "thedott-picture:";
/// The oldest pictures of a terminal go when all together need more.
const MOST_MEMORY: usize = 128 * 1024 * 1024;
/// Also of very small ones, because all are looked through for each new one.
const MOST_PICTURES: usize = 1000;
/// Points of the screen for each one that a picture is measured in, on all but old displays.
const SCALE: u32 = 2;

/// The pictures in the output of one terminal.
pub struct Pictures {
    /// Those that a program may show again, by the id it gave them.
    received: HashMap<u32, Arc<RenderImage>>,
    shown: BTreeMap<u64, Shown>,
    next: u64,
}

struct Shown {
    image: Arc<RenderImage>,
    id: u32,
    placement: Option<u32>,
    columns: u32,
    rows: u32,
    is_stretched: bool,
}

/// A part of a picture that is visible, in cells.
pub struct Slice {
    key: u64,
    row: u32,
    column: u32,
    rows: u32,
    columns: u32,
    origin: Point<Pixels>,
}

impl Default for Pictures {
    fn default() -> Self {
        // Text that is kept while the app restarts still has the marks of pictures, which aren’t kept.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        Self { received: HashMap::new(), shown: BTreeMap::new(), next: now.as_micros() as u64 }
    }
}

impl Pictures {
    /// Does what a program asked for, and returns what to answer.
    pub fn handle(&mut self, event: PictureEvent, term: &mut Term<Listener>, cell: GridSize) -> Option<String> {
        match event {
            PictureEvent::Received { id, picture } => {
                self.remove(Removal::Picture { id, placement: None }, true, term);
                self.received.insert(id, Arc::new(render_image(picture)));
                self.make_room(id, None);
                None
            }
            PictureEvent::Show { id, placement, answer } => {
                let Some(image) = self.received.get(&id).cloned() else { return answer.missing() };
                self.show(id, image, &placement, term, cell);
                answer.success()
            }
            PictureEvent::Remove { removal, is_final } => {
                self.remove(removal, is_final, term);
                None
            }
            PictureEvent::Reply(text) => Some(text),
        }
    }

    fn show(
        &mut self,
        id: u32,
        image: Arc<RenderImage>,
        placement: &Placement,
        term: &mut Term<Listener>,
        cell: GridSize,
    ) {
        if placement.number.is_some() {
            self.shown.retain(|_, shown| shown.id != id || shown.placement != placement.number);
        }
        let image = placement.part.and_then(|part| cut(&image, part)).map_or(image, Arc::new);
        let start = term.grid().cursor.point.column.0;
        let (columns, rows) = fit(&image, placement, cell, (term.columns() - start) as u32);
        let image = sharp(&image, columns, rows, cell).map_or(image, Arc::new);
        let key = self.next;
        self.next += 1;
        let is_stretched = placement.is_stretched;
        self.shown.insert(key, Shown { image, id, placement: placement.number, columns, rows, is_stretched });
        // A part of a picture, or a smaller copy, takes up memory of its own.
        self.make_room(id, Some(key));

        let cursor = term.grid().cursor.point;
        for row in 0..rows {
            let line = match placement.keeps_cursor {
                true => cursor.line + row as i32,
                false => term.grid().cursor.point.line,
            };
            if line > term.bottommost_line() {
                break;
            }
            let uri = format!("{PICTURE_LINK}{key}:{row}:{start}");
            let link = Hyperlink::new(Some(uri.clone()), uri);
            for column in start..start + columns as usize {
                mark(&mut term.grid_mut()[line][Column(column)], &link);
            }
            if !placement.keeps_cursor && row + 1 < rows {
                term.linefeed();
            }
        }
        if !placement.keeps_cursor {
            term.goto_col((start + columns as usize).min(term.columns() - 1));
        }
    }

    fn remove(&mut self, removal: Removal, is_final: bool, term: &Term<Listener>) {
        let cells: Vec<GridPoint> = match removal {
            Removal::Picture { id, placement } => {
                self.shown.retain(|_, shown| shown.id != id || placement.is_some_and(|it| shown.placement != Some(it)));
                if is_final && placement.is_none() {
                    self.received.remove(&id);
                }
                return;
            }
            Removal::AtCursor => vec![term.grid().cursor.point],
            Removal::Shown => {
                let lines = 0..term.screen_lines() as i32;
                lines
                    .flat_map(|line| (0..term.columns()).map(move |column| GridPoint::new(line.into(), Column(column))))
                    .collect()
            }
        };
        for cell in cells {
            let Some((key, ..)) = place(&term.grid()[cell]) else { continue };
            let Some(shown) = self.shown.remove(&key) else { continue };
            if is_final && !self.shown.values().any(|other| other.id == shown.id) {
                self.received.remove(&shown.id);
            }
        }
    }

    /// Lets the oldest go if there are too many, but not the one that has just come, or was just shown with this key.
    fn make_room(&mut self, newest: u32, newest_shown: Option<u64>) {
        let mut memory = 0;
        // The same picture can be shown several times.
        let mut uses = HashMap::<_, usize>::new();
        for image in self.shown.values().map(|shown| &shown.image).chain(self.received.values()) {
            let count = uses.entry(image.id).or_default();
            *count += 1;
            if *count == 1 {
                memory += bytes(image);
            }
        }
        while memory > MOST_MEMORY || self.shown.len() + self.received.len() > MOST_PICTURES {
            let oldest = self.shown.first_entry().filter(|oldest| Some(*oldest.key()) != newest_shown);
            let image = if let Some(oldest) = oldest {
                oldest.remove().image
            } else {
                let id = self.received.keys().copied().filter(|id| *id != newest).min();
                let Some(image) = id.and_then(|id| self.received.remove(&id)) else { break };
                image
            };
            if let Some(count) = uses.get_mut(&image.id) {
                *count -= 1;
                if *count == 0 {
                    memory -= bytes(&image);
                }
            }
        }
    }

    /// Where the picture and its visible part are, and what it looks like.
    pub fn drawing(
        &self,
        slice: &Slice,
        cell: Size<Pixels>,
    ) -> Option<(Bounds<Pixels>, Bounds<Pixels>, Arc<RenderImage>)> {
        let shown = self.shown.get(&slice.key)?;
        let origin = slice.origin - point(cell.width * slice.column as f32, cell.height * slice.row as f32);
        let mut area = size(cell.width * shown.columns as f32, cell.height * shown.rows as f32);
        if !shown.is_stretched {
            let (width, height) = dimensions(&shown.image);
            let scale = (area.width / width as f32).min(area.height / height as f32);
            area = size(scale * width as f32, scale * height as f32);
        }
        let visible = size(cell.width * slice.columns as f32, cell.height * slice.rows as f32);
        Some((Bounds::new(slice.origin, visible), Bounds::new(origin, area), shown.image.clone()))
    }

    /// Whether a picture covers the cell. If so, it is added to the slices, which grow as long as they can.
    pub fn covers(&self, cell: &Cell, column: usize, origin: Point<Pixels>, slices: &mut Vec<Slice>) -> bool {
        let Some((key, row, start)) = place(cell).filter(|(key, ..)| self.shown.contains_key(key)) else {
            return false;
        };
        // The text may have been moved since, so that some of it is missing.
        let Some(column) = (column as u32).checked_sub(start) else { return false };
        match slices.last_mut() {
            Some(last)
                if (last.key, last.row, last.column + last.columns) == (key, row, column)
                    && last.origin.y == origin.y =>
            {
                last.columns += 1;
            }
            _ => slices.push(Slice { key, row, column, rows: 1, columns: 1, origin }),
        }
        true
    }
}

/// Puts rows of the same picture that follow each other together, so that no gaps show between them.
pub fn joined(slices: Vec<Slice>, cell_height: Pixels) -> Vec<Slice> {
    let mut joined: Vec<Slice> = Vec::new();
    for slice in slices {
        let above = joined.iter_mut().rev().find(|above| above.key == slice.key && above.column == slice.column);
        match above {
            Some(above)
                if above.columns == slice.columns
                    && above.row + above.rows == slice.row
                    && above.origin.x == slice.origin.x
                    && above.origin.y + cell_height * above.rows as f32 == slice.origin.y =>
            {
                above.rows += 1;
            }
            _ => joined.push(slice),
        }
    }
    joined
}

/// The number of the picture on a cell, the row in it, and the column where it starts.
fn place(cell: &Cell) -> Option<(u64, u32, u32)> {
    let link = cell.hyperlink()?;
    let mut parts = link.uri().strip_prefix(PICTURE_LINK)?.split(':');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn mark(cell: &mut Cell, link: &Hyperlink) {
    cell.set_hyperlink(Some(link.clone()));
    // A blank cell in the usual colors counts as unused, and would not be kept when the screen is cleared.
    if cell.c == ' ' {
        cell.fg = Color::Spec(Rgb::default());
    }
}

/// How many columns and rows a picture takes up. Only what is given decides, and the other side follows from the shape.
fn fit(image: &RenderImage, placement: &Placement, cell: GridSize, free_columns: u32) -> (u32, u32) {
    let (width, height) = dimensions(image);
    let (width, height) = (width as f32, height as f32);
    let (cell_width, cell_height) = (f32::from(cell.cell_width.max(1)), f32::from(cell.cell_height.max(1)));
    let length = |length, cell: f32, cells: usize| match length {
        Length::Auto => None,
        Length::Cells(count) => Some(count as f32 * cell),
        Length::Pixels(count) => Some(count as f32),
        Length::Percent(percent) => Some(cells as f32 * cell * percent as f32 / 100.0),
    };
    let wanted_width = length(placement.width, cell_width, cell.columns);
    let wanted_height = length(placement.height, cell_height, cell.rows);
    let (mut shown_width, mut shown_height) = match (wanted_width, wanted_height) {
        (Some(wide), Some(high)) => (wide, high),
        (Some(wide), None) => (wide, wide * height / width),
        (None, Some(high)) => (high * width / height, high),
        (None, None) => (width, height),
    };
    let widest = free_columns as f32 * cell_width;
    if shown_width > widest {
        shown_height *= widest / shown_width;
        shown_width = widest;
    }
    // Rounding must not add a column or a row for nothing.
    let cells = |length: f32, cell: f32| ((length / cell - 0.01).ceil() as u32).max(1);
    // One that is longer than this isn’t meant to be looked at in a terminal.
    (cells(shown_width, cell_width).min(free_columns.max(1)), cells(shown_height, cell_height).min(1000))
}

/// The picture with fewer points, if it has many more than are shown. The graphics card would leave most of them out.
fn sharp(image: &RenderImage, columns: u32, rows: u32, cell: GridSize) -> Option<RenderImage> {
    let (width, height) = dimensions(image);
    let most = (columns * u32::from(cell.cell_width) * SCALE).max(1);
    let highest = (rows * u32::from(cell.cell_height) * SCALE).max(1);
    let scale = (most as f32 / width as f32).max(highest as f32 / height as f32);
    if scale > 0.6 {
        return None;
    }
    let size = |length: u32| ((length as f32 * scale) as u32).max(1);
    let points = imageops::thumbnail(&points(image)?, size(width), size(height));
    Some(RenderImage::new(vec![Frame::new(points)]))
}

fn cut(image: &RenderImage, [left, top, width, height]: [u32; 4]) -> Option<RenderImage> {
    let (all_width, all_height) = dimensions(image);
    let rest = |start: u32, length: u32, all: u32| {
        let rest = all.checked_sub(start)?;
        (rest > 0).then_some(if length == 0 { rest } else { length.min(rest) })
    };
    let (width, height) = (rest(left, width, all_width)?, rest(top, height, all_height)?);
    let part = imageops::crop_imm(&points(image)?, left, top, width, height).to_image();
    Some(RenderImage::new(vec![Frame::new(part)]))
}

fn points(image: &RenderImage) -> Option<RgbaImage> {
    let (width, height) = dimensions(image);
    RgbaImage::from_raw(width, height, image.as_bytes(0)?.to_vec())
}

/// It is drawn with blue first.
fn render_image(mut picture: RgbaImage) -> RenderImage {
    for point in picture.pixels_mut() {
        point.0.swap(0, 2);
    }
    RenderImage::new(vec![Frame::new(picture)])
}

fn dimensions(image: &RenderImage) -> (u32, u32) {
    let size = image.size(0);
    (size.width.0.max(1) as u32, size.height.0.max(1) as u32)
}

fn bytes(image: &RenderImage) -> usize {
    image.as_bytes(0).map_or(0, <[u8]>::len)
}
