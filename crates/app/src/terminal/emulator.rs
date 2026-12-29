use std::collections::HashMap;
use std::io::{self, PipeWriter, Write};
use std::os::fd::OwnedFd;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{Color, Handler, Hyperlink, NamedColor, Processor, Rgb, StdSyncHandler};
use anyhow::Result;
use futures::channel::mpsc::UnboundedSender;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use thedott_core::services::program_status::{SUPPORT_REPLY, StatusReport};
use thedott_core::services::shell_events::{AppearanceRequest, Piece, ShellEvent, ShellScanner};
use thedott_core::services::terminal_pictures::{PictureEvent, PictureReader};

use super::drawing;
use super::palette::{Palette, rgb_of};
use super::pictures::Pictures;
use super::pty::{Next, Pty};
use super::unfinished::unfinished;

/// Ends what a program may have left on when it crashed or its connection broke: the second screen, reports of the mouse,
/// of keys and of the focus, which the shell would take for typing, a hidden cursor, long lines that are cut off, scrolling
/// only part of the screen, and the character set for drawing lines. The cursor is kept in place, because setting the part
/// that scrolls moves it. Each screen has its own requests to report keys, so they end on both.
const AFTER_PROGRAM: &[u8] =
    b"\x1b[<99u\x1b[?1049l\x1b[?1004l\x1b[<99u\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?25h\x1b[?7h\
      \x1b7\x1b[r\x1b[?6l\x1b8\x1b[?6l\x0f\x1b(B";

/// Takes back every request of programs to report keys.
const FORGET_KEY_REPORTS: &[u8] = b"\x1b[<65535u";

/// Prompts are marked with a link that is never shown, because links stay with
/// their text when it scrolls or wraps differently.
const PROMPT_LINK: &str = "thedott-prompt:";
/// Ends the link of what the user types after the prompt.
const INPUT_SUFFIX: &str = ":input";
/// Undoes what a program may have left behind when it was cut off: the second screen, reports of keys and of the mouse,
/// bracketed paste, a hidden cursor, scrolling only part of the screen, colors and the link of a prompt.
/// The cursor is kept in place, because setting the part that scrolls moves it.
const LEAVE_PROGRAM: &[u8] =
    b"\x1b[?1049l\x1b[<99u\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[?2004l\x1b[?1l\x1b[?25h\
      \x1b7\x1b[r\x1b[?6l\x1b8\x1b[?6l\x0f\x1b(B\x1b[0m\x1b]8;;\x07\r\n";

/// Says which terminal this is, also to programs on a server, which don’t get `TERM_PROGRAM`.
const NAME_REPLY: &str = concat!("\x1bP>|thedott.dev ", env!("CARGO_PKG_VERSION"), "\x1b\\");
/// Nobody tells how a program ended that isn’t a child of the app. For `ssh`, this makes the app look whether the
/// connection is still there.
const UNKNOWN_STATUS: u32 = 255;
/// A file that isn’t text can ring the bell or name the window a million times. The program has to wait then, or the
/// events would fill the memory.
const MOST_WAITING: usize = 1000;

pub enum EmulatorEvent {
    /// What the program calls its window.
    Title(String),
    /// There is new output to draw.
    Wakeup,
    /// `prompt` numbers the prompt the event belongs to.
    Shell {
        event: ShellEvent,
        is_server: bool,
        prompt: u64,
    },
    /// A program says what it is doing.
    Status(StatusReport),
    /// A program says how it can be brought back. Not checked yet.
    Resume(String),
    /// A program wants the user to read this, or to look if there is no text.
    Notification(Option<String>),
    Reset,
    Copy(String),
    /// The program has ended with this status.
    Exited(u32),
}

pub struct Process {
    pub executable: String,
    pub arguments: Vec<String>,
    pub environment: HashMap<String, String>,
    pub directory: std::path::PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridSize {
    pub columns: usize,
    pub rows: usize,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

impl GridSize {
    fn window_size(self) -> WindowSize {
        WindowSize {
            num_lines: self.rows as u16,
            num_cols: self.columns as u16,
            cell_width: self.cell_width,
            cell_height: self.cell_height,
        }
    }

    fn pty_size(self) -> PtySize {
        PtySize {
            rows: self.rows as u16,
            cols: self.columns as u16,
            pixel_width: self.cell_width.saturating_mul(self.columns as u16),
            pixel_height: self.cell_height.saturating_mul(self.rows as u16),
        }
    }
}

/// Where the terminal's answers go. They change when another program takes over the same terminal.
struct Outlets {
    events: UnboundedSender<EmulatorEvent>,
    input: Sender<Vec<u8>>,
    replies: Vec<Reply>,
    /// What programs are told about the colors.
    palette: Palette,
    /// Whether the program wants to know when the app turns dark or light.
    follows_appearance: bool,
    /// Whether this was printed while the app was closed. Whoever asked something then doesn’t expect the answer any
    /// more and would take it for typing.
    is_past: bool,
}

impl Outlets {
    fn answer(&self, bytes: impl Into<Vec<u8>>) {
        if !self.is_past {
            // Fails only after the program has ended.
            drop(self.input.send(bytes.into()));
        }
    }

    fn report_appearance(&self) {
        self.answer(format!("\x1b[?997;{}n", if self.palette.is_dark() { 1 } else { 2 }));
    }
}

/// An answer that waits until the output before it has been handled. Programs often ask for a color and then something
/// that every terminal answers, so an answer that came late would count as none and be taken for typing.
enum Reply {
    Text(String),
    Color(usize, Arc<dyn Fn(Rgb) -> String + Sync + Send>),
}

/// Answers what programs ask the terminal.
pub struct Listener {
    outlets: Arc<Mutex<Outlets>>,
    size: Arc<Mutex<GridSize>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let mut outlets = self.outlets.lock().unwrap_or_else(PoisonError::into_inner);
        match event {
            Event::PtyWrite(text) => outlets.replies.push(Reply::Text(text)),
            Event::TextAreaSizeRequest(format) => {
                let size = *self.size.lock().unwrap_or_else(PoisonError::into_inner);
                outlets.replies.push(Reply::Text(format(size.window_size())));
            }
            Event::Title(title) => drop(outlets.events.unbounded_send(EmulatorEvent::Title(title))),
            Event::ResetTitle => drop(outlets.events.unbounded_send(EmulatorEvent::Title(String::new()))),
            // Reading the clipboard is not answered: a server must not see what was copied elsewhere.
            Event::ClipboardStore(..) if outlets.is_past => {}
            Event::ClipboardStore(_, text) => drop(outlets.events.unbounded_send(EmulatorEvent::Copy(text))),
            Event::Bell => drop(outlets.events.unbounded_send(EmulatorEvent::Notification(None))),
            Event::ColorRequest(index, format) => outlets.replies.push(Reply::Color(index, format)),
            _ => {}
        }
    }
}

pub type SharedTerm = Arc<FairMutex<Term<Listener>>>;

/// A program running in a terminal, and what it has drawn.
pub struct Emulator {
    pub term: SharedTerm,
    /// Locked after `term`.
    pub pictures: Arc<Mutex<Pictures>>,
    outlets: Arc<Mutex<Outlets>>,
    input: Sender<Vec<u8>>,
    size: Arc<Mutex<GridSize>>,
    pty: Arc<Pty>,
    /// Ends when the program does, or earlier when something is written to the pipe.
    reading: Option<(JoinHandle<Stopped>, PipeWriter)>,
    /// Whether the system may have given the number of the program to another one.
    has_exited: Arc<AtomicBool>,
    wakeup_sent: Arc<AtomicBool>,
}

/// What a terminal needs to go on after the app was closed.
#[derive(Serialize, Deserialize)]
pub struct KeptEmulator {
    /// What was on and above the screen, as output that draws it again.
    drawing: String,
    size: GridSize,
    prompt: u64,
    follows_appearance: bool,
    /// See `Stopped`.
    #[serde(default)]
    unfinished: Vec<u8>,
    /// Versions of the app that don’t write this started shells that report without a key.
    #[serde(default = "yes")]
    has_old_shell: bool,
}

fn yes() -> bool {
    true
}

/// Where the reader was when it stopped.
struct Stopped {
    /// The number of the last prompt.
    prompt: u64,
    /// The start of a character or a sequence whose end hasn’t been read. Without it, the end would show as text.
    unfinished: Vec<u8>,
    has_old_shell: bool,
}

impl Emulator {
    /// Runs a program. It goes on below what `previous` has drawn, counting prompts from `prompt`.
    pub fn start(
        process: Process,
        previous: Option<Self>,
        prompt: u64,
        scrollback: usize,
        palette: Palette,
        events: UnboundedSender<EmulatorEvent>,
    ) -> Result<Self> {
        // The first frame corrects this to the space there is.
        let initial = GridSize { columns: 80, rows: 24, cell_width: 8, cell_height: 16 };
        let size = previous.as_ref().map_or(initial, Self::size);
        let pair = native_pty_system().openpty(size.pty_size())?;
        let mut command = CommandBuilder::new(&process.executable);
        command.args(&process.arguments);
        command.cwd(process.directory);
        command.env_clear();
        for (key, value) in &process.environment {
            command.env(key, value);
        }
        let mut child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let descriptor = pair.master.as_raw_fd().ok_or_else(|| io::Error::other("The terminal has no file."))?;
        let pty = Arc::new(Pty::copy(descriptor, child.process_id())?);
        let (input, pending) = channel();
        let current = Outlets {
            events: events.clone(),
            input: input.clone(),
            replies: Vec::new(),
            palette,
            follows_appearance: false,
            is_past: false,
        };
        let (term, outlets, size) = match &previous {
            Some(previous) => {
                *previous.outlets.lock().unwrap_or_else(PoisonError::into_inner) = current;
                Processor::<StdSyncHandler>::new().advance(&mut *previous.term.lock(), LEAVE_PROGRAM);
                (previous.term.clone(), previous.outlets.clone(), previous.size.clone())
            }
            None => Self::screen(current, size, scrollback),
        };

        let pictures = previous.as_ref().map(|previous| previous.pictures.clone()).unwrap_or_default();
        let wakeup_sent = Arc::new(AtomicBool::new(false));
        let output = OutputReader {
            term: term.clone(),
            outlets: outlets.clone(),
            events: events.clone(),
            wakeup_sent: wakeup_sent.clone(),
            processor: Processor::new(),
            scanner: ShellScanner::default(),
            picture_reader: PictureReader::default(),
            pictures: pictures.clone(),
            size: size.clone(),
            prompt,
        };
        let reading = Some(output.start(pty.clone(), false)?);
        let has_exited = Arc::new(AtomicBool::new(false));
        let exited = has_exited.clone();
        thread::Builder::new().name("terminal-exit".into()).spawn(move || {
            let status = child.wait().map_or(1, |status| status.exit_code());
            exited.store(true, Ordering::Release);
            drop(events.unbounded_send(EmulatorEvent::Exited(status)));
        })?;
        write_in_background(pty.clone(), pending)?;
        Ok(Self { term, pictures, outlets, input, size, pty, reading, has_exited, wakeup_sent })
    }

    /// Goes on with a program that was kept running while the app was closed. `output` is what it has printed since.
    /// Takes a moment if that is much.
    pub fn resume(
        terminal: OwnedFd,
        kept: KeptEmulator,
        output: &[u8],
        is_cut: bool,
        scrollback: usize,
        palette: Palette,
        events: UnboundedSender<EmulatorEvent>,
    ) -> Result<Self> {
        let pty = Arc::new(Pty::new(terminal));
        let (input, pending) = channel();
        let current = Outlets {
            events: events.clone(),
            input: input.clone(),
            replies: Vec::new(),
            palette,
            follows_appearance: kept.follows_appearance,
            is_past: true,
        };
        let (term, outlets, size) = Self::screen(current, kept.size, scrollback);
        Processor::<StdSyncHandler>::new().advance(&mut *term.lock(), kept.drawing.as_bytes());
        let pictures = Arc::<Mutex<Pictures>>::default();
        let wakeup_sent = Arc::new(AtomicBool::new(false));
        let mut reader = OutputReader {
            term: term.clone(),
            outlets: outlets.clone(),
            events,
            wakeup_sent: wakeup_sent.clone(),
            processor: Processor::new(),
            scanner: ShellScanner::new(kept.has_old_shell),
            picture_reader: PictureReader::default(),
            pictures: pictures.clone(),
            size: size.clone(),
            prompt: kept.prompt,
        };
        if !is_cut {
            reader.process(&kept.unfinished);
        }
        reader.process(output);
        outlets.lock().unwrap_or_else(PoisonError::into_inner).is_past = false;
        let is_full_screen = term.lock().mode().contains(TermMode::ALT_SCREEN);
        let reading = Some(reader.start(pty.clone(), true)?);
        write_in_background(pty.clone(), pending)?;
        if is_cut || is_full_screen {
            redraw(pty.clone(), size.clone())?;
        }
        Ok(Self { term, pictures, outlets, input, size, pty, reading, has_exited: Arc::default(), wakeup_sent })
    }

    /// Stops reading from the program without ending it, so that it can be kept. `None` if it has ended.
    pub fn hand_over(mut self) -> Option<(OwnedFd, KeptEmulator)> {
        let (reading, stop) = self.reading.take()?;
        if reading.is_finished() {
            return None;
        }
        stop_reading(&stop);
        let Stopped { prompt, unfinished, has_old_shell } = reading.join().ok()?;
        let terminal = self.pty.keep().ok()?;
        let follows_appearance = self.outlets.lock().unwrap_or_else(PoisonError::into_inner).follows_appearance;
        let drawing = drawing::draw(&mut self.term.lock());
        let size = self.size();
        Some((terminal, KeptEmulator { drawing, size, prompt, follows_appearance, unfinished, has_old_shell }))
    }

    fn screen(
        outlets: Outlets,
        size: GridSize,
        scrollback: usize,
    ) -> (SharedTerm, Arc<Mutex<Outlets>>, Arc<Mutex<GridSize>>) {
        let (outlets, shared_size) = (Arc::new(Mutex::new(outlets)), Arc::new(Mutex::new(size)));
        let listener = Listener { outlets: outlets.clone(), size: shared_size.clone() };
        let config = Config { scrolling_history: scrollback, kitty_keyboard: true, ..Config::default() };
        (Arc::new(FairMutex::new(Term::new(config, &size, listener))), outlets, shared_size)
    }

    /// Call when a wakeup arrives, so that later output sends another.
    pub fn acknowledge_wakeup(&self) {
        self.wakeup_sent.store(false, Ordering::Release);
    }

    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        // Fails only after the program has ended.
        drop(self.input.send(bytes.into()));
    }

    pub fn size(&self) -> GridSize {
        *self.size.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_palette(&self, palette: Palette) {
        let mut outlets = self.outlets.lock().unwrap_or_else(PoisonError::into_inner);
        let was_dark = std::mem::replace(&mut outlets.palette, palette).is_dark();
        if outlets.follows_appearance && outlets.palette.is_dark() != was_dark {
            outlets.report_appearance();
        }
    }

    /// The number of the process in front, which is the shell while it waits.
    pub fn front_process(&self) -> Option<i32> {
        self.pty.front_process()
    }

    pub fn resize(&self, size: GridSize) {
        if self.size() == size {
            return;
        }
        *self.size.lock().unwrap_or_else(PoisonError::into_inner) = size;
        self.term.lock().resize(size);
        // Fails only after the program has ended.
        let _ = self.pty.resize(size.pty_size());
    }
}

impl Drop for Emulator {
    fn drop(&mut self) {
        // Without this, the program was handed over and goes on.
        if let Some((_, stop)) = &self.reading {
            stop_reading(stop);
            if !self.has_exited.load(Ordering::Acquire) {
                self.pty.end();
            }
        }
    }
}

/// Closing the pipe isn’t enough: a program that is started at the moment when the pipe is made gets a hold of it too.
fn stop_reading(mut stop: &PipeWriter) {
    // Fails only if the reader has ended.
    let _ = stop.write(b"\n");
}

/// Writing can block while a program is busy, so it has a thread of its own.
fn write_in_background(pty: Arc<Pty>, pending: Receiver<Vec<u8>>) -> io::Result<()> {
    let write = move || {
        for bytes in pending {
            if (&*pty).write_all(&bytes).is_err() {
                break;
            }
        }
    };
    thread::Builder::new().name("terminal-input".into()).spawn(write).map(drop)
}

/// Lets a program draw everything again, which it does when the size changes.
fn redraw(pty: Arc<Pty>, size: Arc<Mutex<GridSize>>) -> io::Result<()> {
    let change = move || {
        // The window may still be finding its size, and programs miss two changes that come at once.
        for shrink in [1, 0] {
            thread::sleep(Duration::from_millis(200));
            let size = size.lock().unwrap_or_else(PoisonError::into_inner);
            let rows = size.rows.saturating_sub(shrink).max(1);
            // Fails only after the program has ended.
            let _ = pty.resize(GridSize { rows, ..*size }.pty_size());
        }
    };
    thread::Builder::new().name("terminal-redraw".into()).spawn(change).map(drop)
}

struct OutputReader {
    term: SharedTerm,
    pictures: Arc<Mutex<Pictures>>,
    picture_reader: PictureReader,
    size: Arc<Mutex<GridSize>>,
    outlets: Arc<Mutex<Outlets>>,
    events: UnboundedSender<EmulatorEvent>,
    wakeup_sent: Arc<AtomicBool>,
    processor: Processor,
    scanner: ShellScanner,
    prompt: u64,
}

impl OutputReader {
    /// Reads until the program ends or something is written to the pipe that this returns. The app is the parent of most
    /// programs and is told how they end. For others, `tells_end` makes this tell that they have.
    fn start(mut self, pty: Arc<Pty>, tells_end: bool) -> io::Result<(JoinHandle<Stopped>, PipeWriter)> {
        let (stopped, stop) = io::pipe()?;
        let run = move || {
            let mut buffer = vec![0; 64 * 1024];
            let mut last = 0;
            loop {
                match pty.next(&stopped, self.processor.sync_timeout().sync_timeout(), &mut buffer) {
                    Next::Output(count) => {
                        self.process(&buffer[..count]);
                        last = count;
                        while self.events.len() > MOST_WAITING && !self.events.is_closed() {
                            if Pty::is_stopped(&stopped, Duration::from_millis(1)) {
                                break;
                            }
                        }
                    }
                    Next::Late => self.finish_late_update(),
                    Next::Stopped => {
                        self.finish_late_update();
                        break;
                    }
                    Next::Ended => {
                        if tells_end {
                            self.send(EmulatorEvent::Exited(UNKNOWN_STATUS));
                        }
                        break;
                    }
                }
            }
            // Both reach to the end of the output, so the longer one includes the other.
            let (held, unfinished) = (self.scanner.held(), unfinished(&buffer[..last]));
            let unfinished = if held.len() > unfinished.len() { held } else { unfinished };
            let has_old_shell = self.scanner.accepts_keyless();
            Stopped { prompt: self.prompt, unfinished: unfinished.to_vec(), has_old_shell }
        };
        Ok((thread::Builder::new().name("terminal-output".into()).spawn(run)?, stop))
    }

    /// Programs can ask to have several changes shown at once. If the end of such an update doesn't come in time, this
    /// shows what has arrived.
    fn finish_late_update(&mut self) {
        let term = self.term.clone();
        let mut term = term.lock();
        self.draw(&mut term, |processor, term| processor.stop_sync(term));
        self.reply(&term);
        drop(term);
        self.wake();
    }

    /// Some nonsense, such as thousands of requests to report keys, makes the library panic. That must not end the terminal.
    fn draw(&mut self, term: &mut Term<Listener>, change: impl FnOnce(&mut Processor, &mut Term<Listener>)) {
        if panic::catch_unwind(AssertUnwindSafe(|| change(&mut self.processor, term))).is_err() {
            self.processor = Processor::new();
            self.processor.advance(term, FORGET_KEY_REPORTS);
        }
    }

    /// Draws what a program has printed as one update without having ended it, because what follows belongs after it.
    fn finish_update(&mut self, term: &mut Term<Listener>) {
        self.draw(term, |processor, term| processor.stop_sync(term));
    }

    fn process(&mut self, bytes: &[u8]) {
        let pieces = self.scanner.scan(bytes);
        let shared = self.term.clone();
        let mut term = shared.lock();
        for piece in pieces {
            match piece {
                Piece::Output(bytes) => {
                    self.draw(&mut term, |processor, term| processor.advance(term, &bytes));
                    self.reply(&term);
                }
                Piece::PromptStart => term.set_hyperlink(Some(self.prompt_link(""))),
                Piece::InputStart => term.set_hyperlink(Some(self.prompt_link(INPUT_SUFFIX))),
                Piece::OutputStart => term.set_hyperlink(None),
                // Answered here, so that the answer comes before those to later questions.
                Piece::Status(StatusReport::Query) => {
                    self.outlets.lock().unwrap_or_else(PoisonError::into_inner).answer(SUPPORT_REPLY);
                }
                Piece::Status(report) => self.send(EmulatorEvent::Status(report)),
                Piece::Resume(report) => self.send(EmulatorEvent::Resume(report)),
                Piece::Notification(text) => self.send(EmulatorEvent::Notification(Some(text))),
                Piece::Appearance(request) => self.answer_appearance(request),
                Piece::Picture(report) => {
                    // Unpacking takes a moment, during which the window has to be able to draw. Only one is unpacked at a
                    // time, because a few bytes can become a very large picture.
                    self.finish_update(&mut term);
                    drop(term);
                    let events = self.picture_reader.read(&report);
                    term = shared.lock();
                    for event in events {
                        self.handle_picture(event, &mut term);
                    }
                }
                Piece::Name => self.outlets.lock().unwrap_or_else(PoisonError::into_inner).answer(NAME_REPLY),
                Piece::Answer(text) => self.outlets.lock().unwrap_or_else(PoisonError::into_inner).answer(text),
                Piece::Reset => {
                    self.answer_appearance(AppearanceRequest::Follow(false));
                    self.send(EmulatorEvent::Reset);
                }
                Piece::Event { event, is_server } => {
                    if matches!(event, ShellEvent::Prompt { .. }) {
                        self.finish_update(&mut term);
                        self.prompt += 1;
                        // The program may have ended in the middle of a picture.
                        self.picture_reader.forget_unfinished();
                        self.processor.advance(&mut *term, AFTER_PROGRAM);
                        // Bash writes its prompt behind a last line without an end, where nothing would find it.
                        if term.grid().cursor.point.column > 0 {
                            self.processor.advance(&mut *term, b"\r\n");
                        }
                        self.answer_appearance(AppearanceRequest::Follow(false));
                    }
                    self.send(EmulatorEvent::Shell { event, is_server, prompt: self.prompt });
                }
            }
        }
        drop(term);
        self.wake();
    }

    fn handle_picture(&self, event: PictureEvent, term: &mut Term<Listener>) {
        let size = *self.size.lock().unwrap_or_else(PoisonError::into_inner);
        let reply = self.pictures.lock().unwrap_or_else(PoisonError::into_inner).handle(event, term, size);
        if let Some(reply) = reply {
            self.outlets.lock().unwrap_or_else(PoisonError::into_inner).answer(reply);
        }
    }

    /// Sends the answers to what the output has asked.
    fn reply(&self, term: &Term<Listener>) {
        let mut outlets = self.outlets.lock().unwrap_or_else(PoisonError::into_inner);
        for reply in std::mem::take(&mut outlets.replies) {
            let text = match reply {
                Reply::Text(text) => text,
                Reply::Color(index, format) => format(rgb_of(outlets.palette.at(index, term.colors()))),
            };
            outlets.answer(text);
        }
    }

    fn answer_appearance(&self, request: AppearanceRequest) {
        let mut outlets = self.outlets.lock().unwrap_or_else(PoisonError::into_inner);
        match request {
            AppearanceRequest::Current => outlets.report_appearance(),
            AppearanceRequest::Support => {
                let state = if outlets.follows_appearance { 1 } else { 2 };
                outlets.answer(format!("\x1b[?2031;{state}$y"));
            }
            AppearanceRequest::Follow(follows) => outlets.follows_appearance = follows,
        }
    }

    fn send(&self, event: EmulatorEvent) {
        // Fails only once the terminal has closed.
        drop(self.events.unbounded_send(event));
    }

    fn prompt_link(&self, suffix: &str) -> Hyperlink {
        let uri = format!("{PROMPT_LINK}{}{suffix}", self.prompt);
        Hyperlink { id: Some(uri.clone()), uri }
    }

    fn wake(&self) {
        // Output can arrive thousands of times a second; one wakeup is enough until it is handled.
        if !self.wakeup_sent.swap(true, Ordering::AcqRel) {
            drop(self.events.unbounded_send(EmulatorEvent::Wakeup));
        }
    }
}

/// The prompt whose text or typed command starts on `line`.
pub fn prompt_at(term: &Term<Listener>, line: Line) -> Option<u64> {
    let link = term.grid()[line][Column(0)].hyperlink()?;
    let link = link.uri().strip_prefix(PROMPT_LINK)?;
    link.strip_suffix(INPUT_SUFFIX).unwrap_or(link).parse().ok()
}

/// What has been typed at the prompt, and how many columns are free after it.
/// `None` unless the cursor is at the end of a command that is being typed.
pub fn typed_input(term: &Term<Listener>) -> Option<(String, usize)> {
    let grid = term.grid();
    let cursor = grid.cursor.point;
    if grid.display_offset() > 0 || grid.cursor.input_needs_wrap || term.mode().contains(TermMode::ALT_SCREEN) {
        return None;
    }
    let row = &grid[cursor.line];
    let free = (cursor.column.0..term.columns()).take_while(|column| row[Column(*column)].c == ' ').count();
    // Text close by is the rest of the command; further away it is a prompt on the right.
    if cursor.column.0 + free < term.columns() && free < 4 {
        return None;
    }
    let is_input = |point: Point| grid[point].hyperlink().is_some_and(|link| link.uri().ends_with(INPUT_SUFFIX));
    let mut typed = Vec::new();
    let mut point = cursor;
    loop {
        if point.column.0 > 0 {
            point.column -= 1;
        } else if point.line > term.topmost_line()
            && grid[Point::new(point.line - 1, term.last_column())].flags.contains(Flags::WRAPLINE)
        {
            point = Point::new(point.line - 1, term.last_column());
        } else {
            break;
        }
        if !is_input(point) {
            break;
        }
        if !grid[point].flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            typed.push(grid[point].c);
        }
    }
    (!typed.is_empty()).then(|| (typed.into_iter().rev().collect(), free))
}

/// All that has been typed at the prompt, wherever the cursor is in it. What the shell only suggests after the cursor isn’t
/// part of it, which plugins show in grey.
pub fn typed_command(term: &Term<Listener>) -> Option<String> {
    let grid = term.grid();
    let link_at = |point: Point| grid[point].hyperlink().filter(|link| is_prompt_link(link.uri()));
    let columns = || (0..term.columns()).map(Column);
    let mut lines = (term.topmost_line().0..=term.bottommost_line().0).rev().map(Line);
    // Each prompt has a link of its own, and the last one is the current one.
    let (bottom, link) =
        lines.find_map(|line| columns().find_map(|column| Some((line, link_at(Point::new(line, column))?))))?;
    let input = format!("{}{INPUT_SUFFIX}", link.uri().trim_end_matches(INPUT_SUFFIX));
    // What was typed begins on the line where the prompt ends.
    let is_prompt =
        |line: Line| columns().any(|column| link_at(Point::new(line, column)).is_some_and(|link| link.uri() != input));
    let top = (term.topmost_line().0..=bottom.0).rev().find(|line| is_prompt(Line(*line))).unwrap_or(bottom.0);
    let mut command = String::new();
    let mut length_before_cursor = 0;
    let mut is_all_grey = true;
    let mut is_joined = true;
    for line in (top..=bottom.0).map(Line) {
        let cells = columns().map(|column| Point::new(line, column));
        let mut cells = cells.filter(|point| link_at(*point).is_some_and(|link| link.uri() == input)).peekable();
        if cells.peek().is_none() {
            continue;
        }
        if !is_joined {
            command.push('\n');
        }
        for point in cells {
            if !grid[point].flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                command.push(grid[point].c);
                let is_blank = grid[point].c == ' ';
                let is_grey = matches!(grid[point].fg, Color::Named(NamedColor::BrightBlack) | Color::Indexed(8));
                if point < grid.cursor.point {
                    length_before_cursor = command.len();
                } else {
                    is_all_grey &= is_grey || is_blank;
                }
            }
        }
        is_joined = grid[Point::new(line, term.last_column())].flags.contains(Flags::WRAPLINE);
    }
    if is_all_grey {
        command.truncate(length_before_cursor);
    }
    (!command.is_empty()).then_some(command)
}

pub fn is_prompt_link(uri: &str) -> bool {
    uri.starts_with(PROMPT_LINK)
}
