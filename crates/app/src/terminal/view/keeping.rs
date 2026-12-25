use std::os::fd::OwnedFd;
use std::time::{Duration, Instant, SystemTime};

use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use thedott_core::services::ProgramStatuses;
use thedott_core::services::program_resume::ResumeReports;

use super::super::emulator::{Emulator, EmulatorEvent, KeptEmulator};
use super::super::palette::Palette;
use super::{CommandRecord, TerminalView};

/// What a terminal needs to go on with its program after the app was closed.
#[derive(Serialize, Deserialize)]
pub struct KeptTerminal {
    emulator: KeptEmulator,
    view: KeptView,
}

#[derive(Serialize, Deserialize)]
struct KeptView {
    commands: Vec<(u64, KeptCommand)>,
    statuses: ProgramStatuses,
    resume_reports: ResumeReports,
    program_title: String,
    window_title: String,
    place: (String, String),
    awaits_command: bool,
    has_submitted: bool,
    has_draft: bool,
    is_prompt_on_server: bool,
}

/// As in `CommandRecord`, with times that still mean something in another process.
#[derive(Serialize, Deserialize)]
struct KeptCommand {
    command: Option<String>,
    is_exact: bool,
    place: (String, String),
    started: Option<SystemTime>,
    duration: Option<Duration>,
    exit_status: Option<i32>,
}

/// A terminal whose screen has been drawn again, ready to be shown.
pub struct ResumedTerminal {
    emulator: Emulator,
    events: UnboundedReceiver<EmulatorEvent>,
    view: KeptView,
}

impl KeptTerminal {
    /// Draws what the program had shown and what it has printed since. Takes a moment if that is much.
    pub fn resume(
        self,
        terminal: OwnedFd,
        output: &[u8],
        is_cut: bool,
        scrollback: usize,
        palette: Palette,
    ) -> anyhow::Result<ResumedTerminal> {
        let (sender, events) = unbounded();
        let emulator = Emulator::resume(terminal, self.emulator, output, is_cut, scrollback, palette, sender)?;
        Ok(ResumedTerminal { emulator, events, view: self.view })
    }
}

impl TerminalView {
    /// Gives the program away without ending it. `None` if there is none any more.
    pub fn hand_over(&mut self) -> Option<(OwnedFd, KeptTerminal)> {
        let (terminal, emulator) = self.emulator.take()?.hand_over()?;
        self._reader = None;
        let commands = self.records.iter().map(|(prompt, record)| {
            let kept = KeptCommand {
                command: record.command.clone(),
                is_exact: record.is_exact,
                place: record.place.clone(),
                started: record.started.and_then(|started| SystemTime::now().checked_sub(started.elapsed())),
                duration: record.duration,
                exit_status: record.exit_status,
            };
            (*prompt, kept)
        });
        let view = KeptView {
            commands: commands.collect(),
            statuses: self.statuses.clone(),
            resume_reports: self.resume_reports.clone(),
            program_title: self.program_title.clone(),
            window_title: self.window_title.clone(),
            place: self.place.clone(),
            awaits_command: self.awaits_command,
            has_submitted: self.has_submitted,
            has_draft: self.has_draft,
            is_prompt_on_server: self.is_prompt_on_server,
        };
        Some((terminal, KeptTerminal { emulator, view }))
    }

    /// Goes on with a program that was given away before.
    pub fn take_back(&mut self, resumed: ResumedTerminal, cx: &mut Context<Self>) {
        let ResumedTerminal { emulator, events, view } = resumed;
        // The look may have changed since the screen was drawn.
        emulator.set_palette(Palette::new(cx));
        self.emulator = Some(emulator);
        self.records = view.commands.into_iter().map(|(prompt, kept)| (prompt, kept.record())).collect();
        self.statuses = view.statuses;
        self.resume_reports = view.resume_reports;
        self.program_title = view.program_title;
        self.window_title = view.window_title;
        self.place = view.place;
        self.awaits_command = view.awaits_command;
        self.has_submitted = view.has_submitted;
        self.has_draft = view.has_draft;
        self.is_prompt_on_server = view.is_prompt_on_server;
        self.follow(events, cx);
    }
}

impl KeptCommand {
    fn record(self) -> CommandRecord {
        // The Mac may have been started since, and then there is no such moment.
        let started = self.started.map(|started| {
            let age = started.elapsed().unwrap_or_default();
            Instant::now().checked_sub(age).unwrap_or_else(Instant::now)
        });
        CommandRecord {
            command: self.command,
            is_exact: self.is_exact,
            place: self.place,
            started,
            duration: self.duration,
            exit_status: self.exit_status,
        }
    }
}
