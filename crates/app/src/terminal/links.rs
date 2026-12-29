use alacritty_terminal::Term;
use alacritty_terminal::index::{Boundary, Point};
use alacritty_terminal::term::cell::Flags;

use super::emulator::{Listener, is_prompt_link};

/// Something in the output that can be opened with a click.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub target: Target,
    pub start: Point,
    pub end: Point,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Url(String),
    /// A path, possibly with a line, such as `src/main.go:42`.
    Path(String),
}

const DELIMITERS: &str = " \t\"'`<>()[]{}|,;│";
/// What can’t be in an address. It can have some of the others.
const ADDRESS_DELIMITERS: &str = " \t\"'`<>|│";
/// On each side of the pointer. A file without line breaks is one line of a million characters.
const REACH: usize = 4096;
const SCHEMES: [&str; 3] = ["https://", "http://", "mailto:"];

pub fn at(term: &Term<Listener>, point: Point) -> Option<Link> {
    let grid = term.grid();
    if let Some(link) = grid[point].hyperlink()
        && !is_prompt_link(link.uri())
        // Only addresses that open in a browser or mail app: the output may come from an untrusted server. Of others, such
        // as those of files, what is shown counts, like without a link.
        && SCHEMES.iter().any(|scheme| link.uri().starts_with(scheme))
    {
        return Some(Link { target: Target::Url(link.uri().to_string()), start: point, end: point });
    }

    let mut text = Vec::new();
    let (start, end) = (term.line_search_left(point), term.line_search_right(point));
    let start = start.max(point.sub(term, Boundary::Grid, REACH));
    let end = end.min(point.add(term, Boundary::Grid, REACH));
    for cell in grid.iter_from(start).take_while(|cell| cell.point <= end) {
        text.push((cell.point, cell.c));
    }
    // `iter_from` starts after the point it is given.
    text.insert(0, (start, grid[start].c));

    let is_spacer =
        |point: Point| grid[point].flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
    let index = text.iter().position(|(position, _)| *position == point)?;
    let cells: Vec<_> = text.iter().map(|&(point, c)| if is_spacer(point) { None } else { Some(c) }).collect();
    if let Some((first, last)) = address(&cells, index) {
        let target = Target::Url(cells[first..last].iter().flatten().collect());
        return Some(Link { target, start: text[first].0, end: text[last - 1].0 });
    }
    let is_part = |&(point, character): &(Point, char)| is_spacer(point) || !DELIMITERS.contains(character);
    if !is_part(&text[index]) {
        return None;
    }
    let first = text[..index].iter().rposition(|part| !is_part(part)).map_or(0, |index| index + 1);
    let mut last = text[index..].iter().position(|part| !is_part(part)).map_or(text.len(), |offset| index + offset);
    while last > first && ".:!?".contains(text[last - 1].1) {
        last -= 1;
    }
    if index >= last {
        return None;
    }
    let word: String = text[first..last].iter().filter(|(point, _)| !is_spacer(*point)).map(|(_, c)| c).collect();
    let target = if word.contains(['/', '.']) && word.contains(char::is_alphabetic) && !word.contains("://") {
        Target::Path(word)
    } else {
        return None;
    };
    Some(Link { target, start: text[first].0, end: text[last - 1].0 })
}

/// Where the address around a place starts and ends. The second half of a wide character is `None`.
fn address(cells: &[Option<char>], index: usize) -> Option<(usize, usize)> {
    let is_end = |cell: &Option<char>| cell.is_some_and(|c| ADDRESS_DELIMITERS.contains(c));
    let starts_at = |place: &usize| {
        let is_here = |scheme: &str| scheme.chars().map(Some).eq(cells[*place..].iter().copied().take(scheme.len()));
        SCHEMES.into_iter().any(is_here)
    };
    if is_end(cells.get(index)?) {
        return None;
    }
    let begin = cells[..index].iter().rposition(is_end).map_or(0, |end| end + 1);
    let first = (begin..=index).rev().find(starts_at)?;
    let end = cells[index..].iter().position(is_end).map_or(cells.len(), |offset| index + offset);
    // Several can follow each other, separated by commas.
    let end = (index + 1..end).find(starts_at).unwrap_or(end);
    // A bracket that was opened before it closes behind it.
    let mut closing = Vec::new();
    let closes = |cell: &Option<char>| {
        match cell {
            Some('(') => closing.push(')'),
            Some('[') => closing.push(']'),
            Some('{') => closing.push('}'),
            Some(bracket @ (')' | ']' | '}')) => return closing.pop() != Some(*bracket),
            _ => {}
        }
        false
    };
    let mut last = cells[first..end].iter().position(closes).map_or(end, |length| first + length);
    // What follows the last word of a sentence isn’t part of it.
    while last > first && cells[last - 1].is_some_and(|c| ".:!?,;([{".contains(c)) {
        last -= 1;
    }
    (index < last).then_some((first, last))
}
