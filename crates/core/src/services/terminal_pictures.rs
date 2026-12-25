use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{Cursor, Read};

use base64::Engine;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use flate2::read::ZlibDecoder;
use image::{ImageReader, Limits, RgbaImage};

/// How the reports of pictures begin, as programs for kitty and for iTerm2 print them. The first is
/// <https://sw.kovidgoyal.net/kitty/graphics-protocol/>, the others <https://iterm2.com/documentation-images.html>.
pub(super) const REPORTS: [&str; 5] =
    ["\x1b_G", "\x1b]1337;File=", "\x1b]1337;MultipartFile=", "\x1b]1337;FilePart=", "\x1b]1337;FileEnd"];
/// What a program may send for one picture.
pub(super) const LIMIT: usize = 64 * 1024 * 1024;
const LONGEST_SIDE: u32 = 10_000;
/// Once unpacked, with four bytes for each point.
const LARGEST: usize = 200_000_000;
/// The numbers that are given to pictures without one, far from those that programs choose.
const FIRST_OWN_ID: u32 = 0x7000_0000;

pub(super) const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Length {
    #[default]
    Auto,
    Cells(u32),
    Pixels(u32),
    /// Of the terminal.
    Percent(u32),
}

/// How a picture is shown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    /// Tells several of the same picture apart. The next with the same number takes the place of this one.
    pub number: Option<u32>,
    pub width: Length,
    pub height: Length,
    pub is_stretched: bool,
    /// The part that is shown, as left, top, width and height.
    pub part: Option<[u32; 4]>,
    pub keeps_cursor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    /// All that are on the screen.
    Shown,
    Picture {
        id: u32,
        placement: Option<u32>,
    },
    /// Those under the cursor.
    AtCursor,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PictureEvent {
    /// It takes the place of an earlier one with the same id.
    Received { id: u32, picture: RgbaImage },
    /// Shows one that was received, at the cursor.
    Show { id: u32, placement: Placement, answer: Answer },
    /// Whether its data isn’t needed any more either.
    Remove { removal: Removal, is_final: bool },
    /// Goes back to the program.
    Reply(String),
}

/// Tells a program that wants to know how it went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    /// Nothing is said about a picture without one.
    subject: Option<String>,
    quiet: u32,
}

impl Answer {
    pub fn success(&self) -> Option<String> {
        (self.quiet == 0).then(|| self.text("OK")).flatten()
    }

    pub fn missing(&self) -> Option<String> {
        self.failure("ENOENT:There is no such picture")
    }

    fn failure(&self, reason: &str) -> Option<String> {
        (self.quiet < 2).then(|| self.text(reason)).flatten()
    }

    fn text(&self, result: &str) -> Option<String> {
        self.subject.as_ref().map(|subject| format!("\x1b_G{subject};{result}\x1b\\"))
    }
}

/// Puts pictures together from what programs print, which is in parts when they are large.
#[derive(Default)]
pub struct PictureReader {
    /// The first request with what came so far.
    unfinished: Option<(Request, Vec<u8>)>,
    /// Those of a file in parts.
    file: Option<(String, Vec<u8>)>,
    /// The ids of pictures to which programs gave only a number.
    numbers: HashMap<u32, u32>,
    count: u32,
}

/// The keys of a request, each a letter with a value.
#[derive(Clone, Debug, Default)]
struct Request(HashMap<char, String>);

impl Request {
    fn read(text: &str) -> Self {
        let pair = |pair: &str| pair.split_once('=').and_then(|(key, value)| Some((key.parse().ok()?, value.into())));
        Self(text.split(',').filter_map(pair).collect())
    }

    fn text(&self, key: char) -> Option<&str> {
        self.0.get(&key).map(String::as_str)
    }

    /// Zero counts as not given.
    fn number(&self, key: char) -> Option<u32> {
        self.text(key)?.parse().ok().filter(|number| *number > 0)
    }
}

impl PictureReader {
    /// Reads one report, without the escape at the start and what ends it.
    pub fn read(&mut self, report: &str) -> Vec<PictureEvent> {
        if let Some(request) = report.strip_prefix("_G") {
            return self.request(request);
        }
        let Some(report) = report.strip_prefix("]1337;") else { return Vec::new() };
        if report == "FileEnd" {
            return self.file.take().map(|(keys, data)| self.show_file(&keys, &data)).unwrap_or_default();
        }
        if let Some(keys) = report.strip_prefix("MultipartFile=") {
            self.file = Some((keys.into(), Vec::new()));
        } else if let Some(part) = report.strip_prefix("FilePart=") {
            let is_kept = self.file.as_mut().is_some_and(|(_, data)| add(data, part).is_ok());
            if !is_kept {
                self.file = None;
            }
        } else if let Some((keys, contents)) = report.strip_prefix("File=").and_then(|file| file.split_once(':')) {
            let mut data = Vec::new();
            if add(&mut data, contents).is_ok() {
                return self.show_file(keys, &data);
            }
        }
        Vec::new()
    }

    /// What comes next is not a part of what came so far.
    pub fn forget_unfinished(&mut self) {
        self.unfinished = None;
        self.file = None;
    }

    fn show_file(&mut self, keys: &str, data: &[u8]) -> Vec<PictureEvent> {
        let keys: HashMap<_, _> = keys.split(';').filter_map(|pair| pair.split_once('=')).collect();
        // Others are meant to be saved, which nobody has agreed to.
        let picture = (keys.get("inline") == Some(&"1")).then(|| unpack(data).ok()).flatten();
        let Some(picture) = picture else { return Vec::new() };
        let length = |key| keys.get(key).map_or(Length::Auto, |text| length(text));
        let placement = Placement {
            width: length("width"),
            height: length("height"),
            is_stretched: keys.get("preserveAspectRatio") == Some(&"0"),
            ..Placement::default()
        };
        let id = self.own_id();
        vec![PictureEvent::Received { id, picture }, PictureEvent::Show { id, placement, answer: Answer::default() }]
    }

    fn own_id(&mut self) -> u32 {
        self.count = (self.count + 1) % FIRST_OWN_ID;
        FIRST_OWN_ID + self.count
    }

    fn request(&mut self, text: &str) -> Vec<PictureEvent> {
        let (keys, data) = text.split_once(';').unwrap_or((text, ""));
        let request = Request::read(keys);
        let has_more = request.text('m') == Some("1");
        let is_removal = request.text('a') == Some("d");
        // The parts after the first only say whether more come.
        let (request, mut contents) = self.unfinished.take().filter(|_| !is_removal).unwrap_or((request, Vec::new()));
        let action = request.text('a').unwrap_or("t");
        let (id, answer) = self.subject(&request);
        let failed = |reason: &str| answer.failure(reason).map(PictureEvent::Reply).into_iter().collect();
        match action {
            "t" | "T" | "q" => {}
            "p" => {
                // Placeholders in the text aren’t supported.
                return match id {
                    Some(id) if request.text('U') != Some("1") => {
                        vec![PictureEvent::Show { id, placement: placement(&request), answer }]
                    }
                    _ => failed("EINVAL:This is not supported"),
                };
            }
            "d" => return removal(&request, id).into_iter().collect(),
            _ => return failed("EINVAL:This is not supported"),
        }
        if !matches!(request.text('t'), None | Some("d")) || request.text('U') == Some("1") {
            // A program on a server doesn’t mean files of this Mac, and none should be read because of some output.
            return failed("EINVAL:Only pictures in the output itself are supported");
        }
        if let Err(reason) = add(&mut contents, data) {
            return failed(reason);
        }
        if has_more {
            self.unfinished = Some((request, contents));
            return Vec::new();
        }
        let picture = match picture(&request, &contents) {
            Ok(picture) => picture,
            Err(reason) => return failed(reason),
        };
        let success = || answer.success().map(PictureEvent::Reply);
        if action == "q" {
            return success().into_iter().collect();
        }
        let id = id.unwrap_or_else(|| self.own_id());
        let next = match action {
            "T" => Some(PictureEvent::Show { id, placement: placement(&request), answer }),
            _ => success(),
        };
        [Some(PictureEvent::Received { id, picture }), next].into_iter().flatten().collect()
    }

    /// Which picture a request is about.
    fn subject(&mut self, request: &Request) -> (Option<u32>, Answer) {
        let mut id = request.number('i');
        let mut subject = id.map(|id| format!("i={id}"));
        if let (None, Some(number)) = (id, request.number('I')) {
            let is_new = matches!(request.text('a').unwrap_or("t"), "t" | "T");
            if is_new {
                // A program that never stops counting must not fill the memory.
                if self.numbers.len() > 1000 {
                    self.numbers.clear();
                }
                let own = self.own_id();
                self.numbers.insert(number, own);
            }
            id = self.numbers.get(&number).copied();
            subject = Some(format!("i={},I={number}", id.unwrap_or_default()));
        }
        if let (Some(subject), Some(placement)) = (&mut subject, request.number('p')) {
            subject.push_str(&format!(",p={placement}"));
        }
        (id, Answer { subject, quiet: request.number('q').unwrap_or_default() })
    }
}

fn length(text: &str) -> Length {
    let number = |text: &str| text.parse().ok().filter(|number| *number > 0);
    let length = if let Some(pixels) = text.strip_suffix("px") {
        number(pixels).map(Length::Pixels)
    } else if let Some(percent) = text.strip_suffix('%') {
        number(percent).map(Length::Percent)
    } else {
        number(text).map(Length::Cells)
    };
    length.unwrap_or_default()
}

fn placement(request: &Request) -> Placement {
    let cells = |key| request.number(key).map_or(Length::Auto, Length::Cells);
    let part = ['x', 'y', 'w', 'h'].map(|key| request.number(key).unwrap_or_default());
    Placement {
        number: request.number('p'),
        width: cells('c'),
        height: cells('r'),
        is_stretched: false,
        part: (part != [0; 4]).then_some(part),
        keeps_cursor: request.text('C') == Some("1"),
    }
}

fn removal(request: &Request, id: Option<u32>) -> Option<PictureEvent> {
    let what = request.text('d').unwrap_or("a");
    let removal = match what {
        "a" | "A" => Removal::Shown,
        "i" | "I" | "n" | "N" => Removal::Picture { id: id?, placement: request.number('p') },
        "c" | "C" => Removal::AtCursor,
        _ => return None,
    };
    Some(PictureEvent::Remove { removal, is_final: what.starts_with(char::is_uppercase) })
}

fn add(contents: &mut Vec<u8>, data: &str) -> Result<(), &'static str> {
    let data = match data.contains(char::is_whitespace) {
        true => Cow::Owned(data.split_whitespace().collect()),
        false => Cow::Borrowed(data),
    };
    if contents.len() + data.len() / 4 * 3 > LIMIT {
        return Err("EFBIG:The picture is too large");
    }
    BASE64.decode_vec(&*data, contents).map_err(|_| "EINVAL:The data is not base64")
}

fn picture(request: &Request, contents: &[u8]) -> Result<RgbaImage, &'static str> {
    let mut contents = Cow::Borrowed(contents);
    if request.text('o') == Some("z") {
        let mut unpacked = Vec::new();
        let read = ZlibDecoder::new(&*contents).take(LARGEST as u64).read_to_end(&mut unpacked);
        read.map_err(|_| "EINVAL:The data could not be unpacked")?;
        contents = Cow::Owned(unpacked);
    }
    let bytes = match request.text('f') {
        Some("100") => return unpack(&contents),
        Some("24") => 3,
        None | Some("32") => 4,
        Some(_) => return Err("EINVAL:This format is not supported"),
    };
    let (width, height) = (request.number('s').unwrap_or_default(), request.number('v').unwrap_or_default());
    if width == 0 || height == 0 || width > LONGEST_SIDE || height > LONGEST_SIDE {
        return Err("EINVAL:The size is missing or too large");
    }
    let length = width as usize * height as usize * bytes;
    if length / bytes * 4 > LARGEST {
        return Err("EFBIG:The picture is too large");
    }
    let points = contents.get(..length).ok_or("ENODATA:Data is missing")?;
    let points = match bytes {
        3 => points.as_chunks().0.iter().flat_map(|[red, green, blue]| [*red, *green, *blue, u8::MAX]).collect(),
        _ => points.to_vec(),
    };
    RgbaImage::from_raw(width, height, points).ok_or("ENODATA:Data is missing")
}

/// Reads a picture file of any common format. Of a moving one, this is the first picture.
fn unpack(contents: &[u8]) -> Result<RgbaImage, &'static str> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(LONGEST_SIDE);
    limits.max_image_height = Some(LONGEST_SIDE);
    limits.max_alloc = Some(LARGEST as u64);
    let reader = ImageReader::new(Cursor::new(contents)).with_guessed_format();
    let mut reader = reader.map_err(|_| "EINVAL:The picture could not be read")?;
    reader.limits(limits);
    let picture = reader.decode().map_err(|_| "EINVAL:The picture could not be read")?;
    if picture.width() as usize * picture.height() as usize * 4 > LARGEST {
        return Err("EFBIG:The picture is too large");
    }
    Ok(picture.into_rgba8())
}
