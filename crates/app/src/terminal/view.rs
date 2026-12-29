mod blinking;
mod commands;
mod find;
mod input;
pub mod keeping;
mod mouse;
mod picking;
mod suggestion;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use alacritty_terminal::index::Point as GridPoint;
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use futures::{FutureExt, StreamExt};
use gpui_kit::base::input::{Copy, Paste, Search, SelectAll};
use gpui_kit::component::Theme;
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::program_resume::{ResumeCommand, ResumeReports, TOKEN_VARIABLE};
use thedott_core::services::shell_events::ShellEvent;
use thedott_core::services::{CommandHistory, ProgramState, ProgramStatus, ProgramStatuses, coding_agents};

pub use commands::{CommandRecord, FinishedCommand};
use picking::Picking;

use self::blinking::Blinking;
use self::find::Finding;
use super::element::{Frame, TerminalElement};
use super::emulator::{Emulator, EmulatorEvent, Process};
use super::find_bar::FindBar;
use super::links::Link;
use super::palette::Palette;
use crate::settings::Settings;

/// The window has to be able to draw and to take keys between many events.
const TURN: Duration = Duration::from_millis(8);

pub enum TerminalViewEvent {
    /// What a program printed is there to be read.
    Printed,
    Shell {
        event: ShellEvent,
        is_server: bool,
    },
    /// The user clicked a path, such as `src/main.go:42`.
    OpenPath(String),
    Finished(FinishedCommand),
    /// What a program says it is doing has changed. This is the state before.
    StatusChanged(Option<ProgramState>),
    /// Escape or Control-C was pressed, which stops most agents.
    Interrupted,
    /// The user has taken back what was begun in the input of the program in front.
    DraftCleared,
    /// Return or a letter was pressed while a program waits for an answer.
    Answered,
    /// A program wants the user to read this, or to look if there is no text.
    Notified(Option<String>),
    /// A picture was pasted, which a program can only take as a file.
    PastedImage(Image),
    PastedFiles(Vec<PathBuf>),
    /// To be passed on to an agent.
    Send(String),
    /// What the command from this prompt prints is to be shown as a log.
    ReadOutput(u64),
    /// Return was pressed on a command that could break something. It only runs once `submit` is called.
    Risky {
        command: String,
        risk: &'static str,
    },
    /// The shell or `ssh` has ended with this status, and with it the command that was running.
    Exited {
        status: u32,
        command: Option<FinishedCommand>,
    },
}

const TITLE_LIMIT: usize = 200;

pub struct TerminalView {
    pub(super) focus: FocusHandle,
    pub(super) emulator: Option<Emulator>,
    pub(super) records: BTreeMap<u64, CommandRecord>,
    /// Whether it was drawn since it last asked for that.
    pub(super) is_drawn: bool,
    /// Text being composed, for example an accent waiting for its letter.
    pub(super) composing: String,
    pub(super) hovered_link: Option<Link>,
    /// The command whose buttons are under the pointer. They cover the terminal, which then doesn’t see the pointer.
    block_with_pointer_on_actions: Option<u64>,
    /// What the last frame drew, to find what is under the pointer.
    pub(super) frame: Option<Frame>,
    mouse: Option<Point<Pixels>>,
    is_selecting: bool,
    pressed_button: Option<MouseButton>,
    /// Where the program was last told that the pointer is.
    reported_cell: Option<GridPoint>,
    scroll_remainder: Pixels,
    find_bar: Option<Entity<FindBar>>,
    pub(super) finding: Option<Finding>,
    picking: Option<Picking>,
    history: Entity<CommandHistory>,
    statuses: ProgramStatuses,
    resume_reports: ResumeReports,
    program_title: String,
    /// The same as the program wrote it.
    window_title: String,
    /// The computer and folder the shell is in, to find commands that fit.
    pub place: (String, String),
    /// Whether something was sent that the screen may not show yet.
    awaits_echo: bool,
    /// What was typed since then or since the last key that isn’t plain text.
    typed: String,
    /// Whether the shell has shown a prompt and no command has started since.
    awaits_command: bool,
    /// Whether Return was pressed since the last prompt. The shell may then be reading the rest of a command, or be
    /// about to run one.
    has_submitted: bool,
    /// How many characters were typed into the program in front and not sent yet, or `None` if that can’t be told.
    draft: Option<usize>,
    /// A backslash was typed last, after which Return only starts a new line in most agents.
    continues_line: bool,
    /// Whether the last prompt came from a server.
    is_prompt_on_server: bool,
    /// Typing sets this to `None`, after which the cursor blinks anew.
    blinking: Option<Blinking>,
    _reader: Option<Task<()>>,
}

impl EventEmitter<TerminalViewEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

pub fn bind_keys(cx: &mut App) {
    let context = Some("Terminal");
    cx.bind_keys([
        KeyBinding::new("cmd-c", Copy, context),
        KeyBinding::new("cmd-v", Paste, context),
        KeyBinding::new("cmd-a", SelectAll, context),
        KeyBinding::new("cmd-f", Search, context),
    ]);
    // The window uses these to move between buttons and open menus. In a terminal they belong to the shell.
    let shell = Some("Terminal && !FindBar");
    cx.bind_keys(["tab", "shift-tab", "shift-f10"].map(|keys| KeyBinding::new(keys, NoAction {}, shell)));
}

impl TerminalView {
    pub fn new(history: Entity<CommandHistory>, cx: &mut Context<Self>) -> Self {
        cx.observe_global::<Theme>(|this, cx| {
            if let Some(emulator) = &this.emulator {
                emulator.set_palette(Palette::new(cx));
            }
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            emulator: None,
            records: BTreeMap::new(),
            is_drawn: false,
            composing: String::new(),
            hovered_link: None,
            block_with_pointer_on_actions: None,
            frame: None,
            mouse: None,
            is_selecting: false,
            pressed_button: None,
            reported_cell: None,
            scroll_remainder: px(0.0),
            find_bar: None,
            finding: None,
            picking: None,
            history,
            statuses: ProgramStatuses::default(),
            resume_reports: ResumeReports::default(),
            program_title: String::new(),
            window_title: String::new(),
            place: Default::default(),
            awaits_echo: false,
            typed: String::new(),
            awaits_command: false,
            has_submitted: false,
            draft: Some(0),
            continues_line: false,
            is_prompt_on_server: false,
            blinking: None,
            _reader: None,
        }
    }

    /// Runs a program below what is on screen already.
    pub fn start(&mut self, process: Process, cx: &mut Context<Self>) -> anyhow::Result<()> {
        let (sender, events) = unbounded();
        let last_prompt = self.records.keys().next_back().copied().unwrap_or(0);
        let scrollback = Settings::get(cx).scrollback;
        self.resume_reports = ResumeReports::new(process.environment.get(TOKEN_VARIABLE).cloned());
        let palette = Palette::new(cx);
        self.emulator = Some(Emulator::start(process, self.emulator.take(), last_prompt, scrollback, palette, sender)?);
        self.hovered_link = None;
        self.awaits_command = false;
        self.update_statuses(ProgramStatuses::program_ended, cx);
        self.follow(events, cx);
        Ok(())
    }

    fn follow(&mut self, mut events: UnboundedReceiver<EmulatorEvent>, cx: &mut Context<Self>) {
        self._reader = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let start = Instant::now();
                let mut next = Some(event);
                while let Some(event) = next {
                    if this.update(cx, |this, cx| this.handle(event, cx)).is_err() {
                        return;
                    }
                    if start.elapsed() > TURN {
                        cx.background_executor().timer(Duration::from_millis(1)).await;
                        break;
                    }
                    next = events.next().now_or_never().flatten();
                }
            }
        }));
        cx.notify();
    }

    /// The command that ends with the terminal. A program that was handed over goes on.
    pub fn cut_off(&mut self) -> Option<FinishedCommand> {
        self.emulator.as_ref()?;
        self.end_command()
    }

    pub fn stop(&mut self) {
        self._reader = None;
        self.emulator = None;
    }

    fn handle(&mut self, event: EmulatorEvent, cx: &mut Context<Self>) {
        let Some(emulator) = &self.emulator else { return };
        match event {
            EmulatorEvent::Wakeup => {
                emulator.acknowledge_wakeup();
                self.awaits_echo = false;
                self.update_picks();
                self.update_matches(cx);
                cx.emit(TerminalViewEvent::Printed);
                // The whole window is drawn again for this, also if nobody can see the terminal.
                if std::mem::take(&mut self.is_drawn) {
                    cx.notify();
                }
            }
            EmulatorEvent::Status(report) => self.update_statuses(|statuses| statuses.apply(report), cx),
            EmulatorEvent::Resume(report) => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
                self.resume_reports.apply(&report, now);
            }
            EmulatorEvent::Notification(text) => cx.emit(TerminalViewEvent::Notified(text)),
            EmulatorEvent::Title(title) => {
                let running = self.running_command().unwrap_or_default();
                let inferred = coding_agents::state_in_title(running, &title, self.reports_status());
                let task = inferred.map_or_else(|| coding_agents::task_in_title(running, &title), |(_, task)| task);
                if let Some((state, _)) = inferred {
                    self.update_statuses(|statuses| statuses.infer_from_title(state), cx);
                }
                // Agents put a sign for their state in front, which the status shows already.
                let task = task.trim_start_matches(|c: char| !c.is_alphanumeric());
                let task = task.chars().filter(|c| !c.is_control()).take(TITLE_LIMIT).collect();
                self.window_title = title.chars().take(TITLE_LIMIT).collect();
                if self.program_title != task {
                    self.program_title = task;
                    cx.notify();
                }
            }
            EmulatorEvent::Reset => self.update_statuses(ProgramStatuses::reset, cx),
            EmulatorEvent::Copy(text) if !text.is_empty() => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            EmulatorEvent::Copy(_) => {}
            // Only a program that prints reports of its own starts a command while another one runs.
            EmulatorEvent::Shell { event: ShellEvent::Execute { .. }, .. } if !self.awaits_command => {}
            EmulatorEvent::Shell { event, is_server, prompt } => {
                if matches!(event, ShellEvent::Prompt { .. }) {
                    self.has_submitted = false;
                    self.draft = Some(0);
                    self.typed.clear();
                    self.is_prompt_on_server = is_server;
                    self.program_title.clear();
                    self.window_title.clear();
                    self.update_statuses(ProgramStatuses::program_ended, cx);
                }
                let finished = self.record(&event, prompt);
                if let Some(finished) = finished {
                    cx.emit(TerminalViewEvent::Finished(finished));
                }
                cx.emit(TerminalViewEvent::Shell { event, is_server });
                cx.notify();
            }
            EmulatorEvent::Exited(status) => {
                self.awaits_command = false;
                let command = self.end_command();
                self.update_statuses(ProgramStatuses::program_ended, cx);
                cx.emit(TerminalViewEvent::Exited { status, command });
            }
        }
    }

    /// What the program in the terminal says it is doing.
    pub fn program_status(&self) -> Option<&ProgramStatus> {
        self.statuses.main()
    }

    /// Takes what is known about a program that doesn’t report its status.
    pub fn infer_status(&mut self, state: ProgramState, cx: &mut Context<Self>) {
        self.update_statuses(|statuses| statuses.infer(state), cx);
    }

    /// Whether the program in front has said what it is doing, and not only one before it.
    pub fn reports_status(&self) -> bool {
        self.statuses.has_program()
    }

    pub fn is_working(&self) -> bool {
        self.statuses.is_working()
    }

    /// The names of what the program does in the background while it is ready for the user.
    pub fn background_work(&self) -> Vec<String> {
        let name = |part: &ProgramStatus| part.title.clone().or_else(|| part.message.clone());
        self.statuses.background().map(|part| name(part).unwrap_or_else(|| "Without a name".into())).collect()
    }

    /// What the program calls its window, which is the task in some agents. Empty if it hasn’t said.
    pub fn program_title(&self) -> &str {
        &self.program_title
    }

    pub fn window_title(&self) -> &str {
        &self.window_title
    }

    /// Whether programs in this terminal have this secret.
    pub fn knows(&self, token: &str) -> bool {
        self.resume_reports.knows(token)
    }

    /// How the program that reported last says it can be brought back.
    pub fn program_resume(&self) -> Option<&ResumeCommand> {
        self.resume_reports.command()
    }

    fn update_statuses(&mut self, change: impl FnOnce(&mut ProgramStatuses), cx: &mut Context<Self>) {
        let (previous, background) = (self.program_status().cloned(), self.background_work());
        let was_working = self.is_working();
        change(&mut self.statuses);
        let is_same = self.program_status() == previous.as_ref() && self.background_work() == background;
        // The Mac stays awake until the last part is done, also if the program itself has failed or asks something.
        if !is_same || self.is_working() != was_working {
            cx.emit(TerminalViewEvent::StatusChanged(previous.map(|status| status.state)));
            cx.notify();
        }
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::show_find))
            .on_key_down(cx.listener(Self::key_down))
            .on_any_mouse_down(cx.listener(Self::mouse_down))
            .on_scroll(cx.listener(Self::scroll))
            .on_modifiers_changed(
                cx.listener(|this, event: &ModifiersChangedEvent, _, cx| this.update_hover(event.modifiers, cx)),
            )
            .child(TerminalElement::new(cx.entity()))
            .children(self.block_actions(cx))
            .children(self.latest_button(cx))
            .children(self.pick_labels(cx))
            .children(self.find_bar.clone())
    }
}
