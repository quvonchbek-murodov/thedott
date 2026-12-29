use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::*;
use thedott_core::models::file_item::file_name;
use thedott_core::services::agent_sessions::RunningAgent;
use thedott_core::services::agent_sessions::context::ContextSize;
use thedott_core::services::agent_sessions::limits::Limit;
use thedott_core::services::program_resume::ResumeCommand;
use thedott_core::services::{KeepAwake, ProgramState, ProgramStatus, Repository, coding_agents};

use super::{CommitRequested, Review, Session, SessionEvent, Turn, pause};
use crate::settings::Settings;

/// A program can report more often than anyone wants to be told.
const NOTICE_PAUSE: Duration = Duration::from_secs(2);
/// An agent may write down its answer just after it reports a new state, and the state can change often.
const CONTEXT_PAUSE: Duration = Duration::from_secs(2);
const CONTEXT_INTERVAL: Duration = Duration::from_secs(15);
/// Times are shown in minutes.
const TIME_INTERVAL: Duration = Duration::from_secs(30);
/// How many turns the user can go back to.
const TURNS_KEPT: usize = 20;

/// Follows what the coding agent or another program in the terminal says about itself.
impl Session {
    /// What the program says it is doing, if it says so.
    pub fn program_status<'a>(&self, cx: &'a App) -> Option<&'a ProgramStatus> {
        self.terminal.read(cx).program_status()
    }

    /// What the agent calls its task, or nothing while that is only its own name.
    pub fn task<'a>(&self, cx: &'a App) -> &'a str {
        let title = self.terminal.read(cx).program_title();
        if coding_agents::AGENTS.iter().any(|agent| title.eq_ignore_ascii_case(agent.name)) { "" } else { title }
    }

    /// The title of the conversation with the agent, where it can stand for the name of the terminal. A server keeps its
    /// name, so that the user always sees where a command would run.
    pub fn chat_title<'a>(&self, cx: &'a App) -> Option<&'a str> {
        if self.has_own_name() || !self.is_on_this_mac() || !self.runs_agent(cx) {
            return None;
        }
        let task = self.task(cx);
        // Before there is a title, it can be the command that the shell has put there, or the name of the folder.
        let is_command = self.terminal.read(cx).running_command().is_some_and(|command| command.starts_with(task));
        let is_folder = self.directory().is_some_and(|directory| file_name(directory) == task);
        (!task.is_empty() && !is_command && !is_folder).then_some(task)
    }

    /// The name to show for the terminal.
    pub fn label(&self, cx: &App) -> String {
        self.chat_title(cx).map_or_else(|| self.title(), String::from)
    }

    /// Whether the user should look at this terminal.
    pub fn needs_user(&self, cx: &App) -> bool {
        self.wants_attention
            || self.program_status(cx).is_some_and(|status| {
                matches!(status.state, ProgramState::Blocked | ProgramState::Error | ProgramState::Done)
            })
    }

    /// Whether the program has asked something and does nothing until it is answered.
    pub fn is_asking(&self, cx: &App) -> bool {
        self.program_status(cx).is_some_and(|status| status.state == ProgramState::Blocked)
    }

    /// Whether the program asked to be looked at without saying why.
    pub fn wants_attention(&self) -> bool {
        self.wants_attention
    }

    pub fn set_wants_attention(&mut self, wants_attention: bool, cx: &mut Context<Self>) {
        if self.wants_attention != wants_attention {
            self.wants_attention = wants_attention;
            cx.notify();
        }
    }

    pub(super) fn status_changed(&mut self, previous: Option<ProgramState>, cx: &mut Context<Self>) {
        let current = self.program_status(cx).cloned();
        let state = current.as_ref().map(|status| status.state);
        self.stay_awake(cx);
        if state == previous {
            return;
        }
        self.measure_context(cx);
        self.count_time(state, SystemTime::now(), cx);
        match (previous, state) {
            // Going on after a question is still the same turn, unless work in the background asked it before the agent
            // got to a new message.
            (Some(ProgramState::Blocked), Some(ProgramState::Working)) if !self.awaits_start() => {}
            (_, Some(ProgramState::Working)) => {
                self.turn_started();
                self.begin_turn(cx);
            }
            // It may also have been told not to go on.
            (Some(ProgramState::Working | ProgramState::Blocked), _) => self.end_turn(cx),
            _ => {}
        }
        if let Some(status) = current
            && matches!(status.state, ProgramState::Blocked | ProgramState::Error | ProgramState::Done)
        {
            if status.state == ProgramState::Error {
                self.pause_queue();
            }
            let is_urgent = status.state != ProgramState::Done;
            // Nothing goes on until the user knows of this.
            if is_urgent {
                self.last_notice = None;
            }
            let summary = status.summary(self.task(cx));
            self.tell_user(summary, cx);
            // The agent may be done soon after the answer, and that is something new.
            if is_urgent {
                self.last_notice = None;
            }
        }
    }

    /// Keeps the Mac awake while a program here is at work, also if only in the background.
    pub(super) fn stay_awake(&mut self, cx: &App) {
        let is_needed = self.terminal.read(cx).is_working() && self.host().is_none() && Settings::get(cx).stays_awake;
        if is_needed != self.keep_awake.is_some() {
            // The Mac sleeps as usual if this fails.
            self.keep_awake = is_needed.then(|| KeepAwake::start().ok()).flatten();
        }
    }

    /// Since when the program has been doing what it says.
    pub fn status_since(&self) -> Option<SystemTime> {
        self.status_since
    }

    /// Shows the time again while it is passing.
    pub(super) fn count_time(&mut self, state: Option<ProgramState>, since: SystemTime, cx: &mut Context<Self>) {
        let is_shown = state.is_some_and(|state| state != ProgramState::Idle);
        self.status_since = is_shown.then_some(since);
        self.counting_time = is_shown.then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(TIME_INTERVAL).await;
                    // An error means that the terminal has closed.
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            })
        });
    }

    /// A notification of the older kind, or a bell, which has no text.
    pub(super) fn program_notified(&mut self, text: Option<&str>, cx: &mut Context<Self>) {
        if self.is_codex_question(text, cx) {
            return;
        }
        let terminal = self.terminal.read(cx);
        // The shell rings the bell while the user is typing, and the status already says more.
        if terminal.running_command().is_some() && terminal.program_status().is_none() {
            self.tell_user(text.unwrap_or("Wants your attention").into(), cx);
            cx.emit(SessionEvent::Attention);
        }
    }

    pub(super) fn tell_user(&mut self, text: String, cx: &mut Context<Self>) {
        if self.last_notice.is_none_or(|last| last.elapsed() >= NOTICE_PAUSE) {
            self.last_notice = Some(Instant::now());
            cx.emit(SessionEvent::Notice(text));
        }
    }

    /// How much of the context the conversation takes up, while the agent it was measured in is in front.
    pub fn context_size(&self, cx: &App) -> Option<ContextSize> {
        let (process, size) = self.context_size?;
        (self.terminal.read(cx).front_process() == Some(process)).then_some(size)
    }

    /// How much is used of the plan of the agent that is in front, without what has been reset since it was read.
    pub fn limits(&self, cx: &App) -> Vec<Limit> {
        let front = self.terminal.read(cx).front_process();
        let limits = self.limits.as_ref().filter(|(process, _)| front == Some(*process));
        limits.into_iter().flat_map(|(_, limits)| limits).copied().filter(Limit::is_current).collect()
    }

    /// What is in front in the terminal, if it runs on this Mac.
    pub fn local_agent(&self, cx: &App) -> Option<RunningAgent> {
        let terminal = self.terminal.read(cx);
        let process = terminal.front_process().filter(|_| self.host().is_none())?;
        let command = terminal.running_command().and_then(coding_agents::agent_in).map(|agent| agent.command);
        let resume_arguments = self.reported_resume(cx).map(|command| command.arguments.clone()).unwrap_or_default();
        let title = terminal.window_title().to_string();
        Some(RunningAgent { command, process, resume_arguments, title })
    }

    /// How the program in front says it can be brought back.
    pub(super) fn reported_resume<'a>(&self, cx: &'a App) -> Option<&'a ResumeCommand> {
        let terminal = self.terminal.read(cx);
        let front = terminal.front_process()?;
        terminal.program_resume().filter(|command| command.is_part_of(front))
    }

    pub(super) fn measure_context(&mut self, cx: &mut Context<Self>) {
        if self.local_agent(cx).is_none() {
            self.context_size = None;
            self.limits = None;
            self.continue_command = None;
            self.measuring = None;
            return;
        }
        // A newer look replaces one that is still waiting.
        self.measuring = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONTEXT_PAUSE).await;
            loop {
                // It may have begun another conversation by now.
                let Ok(Some(agent)) = this.read_with(cx, |this, cx| this.local_agent(cx)) else { return };
                let process = agent.process;
                let looked = cx.background_executor().spawn(async move {
                    let command = agent.continue_command();
                    (agent.context_size(), agent.limits(), command)
                });
                let (size, limits, command) = looked.await;
                let goes_on = this.update(cx, |this, cx| {
                    let before = (this.context_size(cx), this.limits(cx));
                    this.context_size = size.map(|size| (process, size));
                    let is_used_up = limits.iter().any(Limit::is_used_up);
                    let has_reset = !is_used_up && this.has_reset(process);
                    this.limits = Some((process, limits));
                    this.continue_command = command.map(|command| (process, command));
                    if before != (this.context_size(cx), this.limits(cx)) {
                        cx.notify();
                    }
                    let is_working =
                        this.program_status(cx).is_some_and(|status| status.state == ProgramState::Working);
                    if has_reset && !is_working {
                        this.tell_user("The limit of your plan has reset. The agent can go on.".into(), cx);
                    }
                    // The user is told when it can go on.
                    let is_worth_it = is_working || is_used_up || size.is_some();
                    (this.terminal.read(cx).front_process() == Some(process) && is_worth_it).then_some(is_working)
                });
                // It grows during a long turn. Otherwise, only the user can change it, such as with `/clear`.
                match goes_on {
                    Ok(Some(true)) => cx.background_executor().timer(CONTEXT_INTERVAL).await,
                    Ok(Some(false)) => pause(CONTEXT_INTERVAL, cx).await,
                    // An error means that the terminal has closed.
                    Ok(None) | Err(_) => return,
                }
            }
        }));
    }

    /// Whether the plan was used up when it was last looked at, and that time is over.
    fn has_reset(&self, process: i32) -> bool {
        let limits = self.limits.iter().filter(|(before, _)| *before == process).flat_map(|(_, limits)| limits);
        let mut used_up = limits.filter(|limit| limit.is_used_up()).peekable();
        used_up.peek().is_some() && used_up.all(|limit| !limit.is_current())
    }

    // Changes

    /// Whether an agent is running in this terminal, so that it can be sent text.
    pub fn runs_agent(&self, cx: &App) -> bool {
        let terminal = self.terminal.read(cx);
        terminal.running_command().is_some_and(|command| coding_agents::agent_in(command).is_some())
            || (terminal.reports_status() && !terminal.is_at_prompt())
    }

    /// The command that goes on with what the running agent was doing.
    pub(super) fn resume_command(&self, cx: &App) -> Option<String> {
        let terminal = self.terminal.read(cx);
        let command = terminal.running_command()?;
        let agent = coding_agents::agent_in(command)?;
        // Several may be at work in the same folder, so the agent is asked for the very same conversation.
        let reported = || Some(self.reported_resume(cx)?.text(self.local_directory.as_deref()));
        let kept = || {
            let front = terminal.front_process().filter(|_| self.host().is_none())?;
            // Claude Code notes it in a small file, which is quick to read and always up to date.
            let quick = || self.local_agent(cx).filter(|agent| agent.command == Some("claude"))?.continue_command();
            let found = self.continue_command.as_ref().filter(|(process, _)| *process == front);
            quick().or_else(|| found.map(|(_, command)| command.clone()))
        };
        let own = || kept().or_else(|| agent.resume_command.map(String::from));
        reported().or_else(|| Some(coding_agents::as_started(command, &own()?)))
    }

    /// The files around the shell, or `None` while there is no access to them.
    fn repository(&mut self, cx: &mut App) -> Option<Arc<Repository>> {
        // The folder of a server that isn’t logged in to again may exist on this Mac as well.
        if !self.is_reachable() {
            return None;
        }
        let directory = self.directory()?;
        // The same for all folders in the repository.
        let checkout = self.checkout.as_ref().filter(|checkout| Path::new(directory).starts_with(&checkout.root));
        let directory = checkout.map_or(directory, |checkout| &checkout.root).to_string();
        let connection = self.connection().cloned();
        if let Some(repository) = &self.repository
            && repository.directory() == directory
            && repository.is_on(connection.as_ref())
        {
            return Some(repository.clone());
        }
        // The state belongs to the repository it was taken in.
        self.forget_repository(cx);
        self.repository = Some(Arc::new(Repository::new(connection, directory)));
        self.repository.clone()
    }

    pub(super) fn forget_repository(&mut self, cx: &mut App) {
        self.close_review(cx);
        if let Some(review) = self.changing_review.take() {
            self.keep_review(&review, cx);
        }
        self.repository = None;
        self.turn = None;
        self.turns.clear();
        self.turn_changes = None;
        self.remembering = None;
        self.counting = None;
        self.check = None;
        for kept in &mut self.kept_reviews {
            kept.discarded.clear();
        }
    }

    /// Only one of them is shown above the terminal.
    pub(super) fn close_panes(&mut self, cx: &mut App) {
        self.close_review(cx);
        self.monitor = None;
        self.log = None;
        self.cluster = None;
        self.docker = None;
    }

    /// Whether something is shown above the terminal in place of a file.
    pub fn has_pane(&self) -> bool {
        self.review.is_some()
            || self.monitor.is_some()
            || self.log.is_some()
            || self.cluster.is_some()
            || self.docker.is_some()
    }

    /// Closes what is shown above the terminal in place of a file. Returns whether there was anything.
    pub fn close_pane(&mut self, cx: &mut Context<Self>) -> bool {
        let is_open = self.has_pane();
        self.close_panes(cx);
        cx.notify();
        is_open
    }

    pub(super) fn close_review(&mut self, cx: &mut App) {
        if let Some(review) = self.review.take() {
            if review.read(cx).is_changing() {
                self.changing_review = Some(review);
            } else {
                self.keep_review(&review, cx);
            }
        }
    }

    fn keep_review(&mut self, review: &Entity<Review>, cx: &mut App) {
        let kept = review.update(cx, |review, cx| review.take_kept(cx));
        // Remarks about another project are still to be sent once the user is back there.
        if !kept.is_empty() {
            self.kept_reviews.push(kept);
        }
    }

    /// Remembers how the files are before the agent changes them.
    pub(super) fn begin_turn(&mut self, cx: &mut Context<Self>) {
        // Until the files are remembered, there is nothing to compare with. An older turn would count too much.
        self.turn = None;
        self.turn_changes = None;
        // Without a repository there never is.
        if self.checkout.is_none() {
            return;
        }
        let Some(repository) = self.repository(cx) else { return };
        self.is_in_turn = true;
        self.counting = None;
        // It would look at files that are about to change.
        self.check.take_if(|check| check.is_running());
        self.remembering = Some(cx.spawn(async move |this, cx| {
            let state = cx.background_executor().spawn(async move { repository.snapshot() }).await;
            let Ok(state) = state else {
                // Fails only if the terminal has closed.
                let _ = this.update(cx, |this, cx| {
                    this.remembering = None;
                    this.send_next(cx);
                });
                return;
            };
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, cx| {
                this.remembering = None;
                this.turn = Some(state.clone());
                // A turn that changed nothing is none to go back to.
                this.turns.retain(|turn| turn.state != state);
                if this.turns.len() == TURNS_KEPT {
                    this.turns.remove(0);
                }
                this.turns.push(Turn { state, began: SystemTime::now(), task: String::new() });
                // The agent was done before that. One that doesn’t report its status is at work until it ends.
                let is_working = match this.program_status(cx) {
                    Some(status) => status.state == ProgramState::Working,
                    None => this.runs_agent(cx),
                };
                if !is_working {
                    this.end_turn(cx);
                }
                if let Some(review) = &this.review {
                    let turns = this.turns.clone();
                    review.update(cx, |review, cx| review.set_turns(turns, cx));
                }
            });
        }));
    }

    /// Ends the turn of an agent that has quit without reporting that it was done.
    pub(super) fn agent_quit(&mut self, cx: &mut Context<Self>) {
        if self.is_in_turn {
            self.end_turn(cx);
        }
    }

    fn end_turn(&mut self, cx: &mut Context<Self>) {
        self.is_in_turn = false;
        // The shell isn’t there to tell if the agent has switched to another one.
        self.update_branch(cx);
        if Settings::get(cx).shows_files {
            self.tree.update(cx, |tree, cx| tree.look_again(cx));
        }
        // Agents often find a name only while they work.
        let task = self.task(cx).to_string();
        if let Some(turn) = self.turns.last_mut().filter(|turn| Some(&turn.state) == self.turn.as_ref()) {
            turn.task = task;
        }
        self.refresh_review(cx);
        let (Some(repository), Some(turn)) = (self.repository.clone(), self.turn.clone()) else {
            return self.send_next(cx);
        };
        self.counting = Some(cx.spawn(async move |this, cx| {
            let counted = cx.background_executor().spawn(async move { repository.count_since(&turn) });
            let Ok((files, added, removed)) = counted.await else {
                // Fails only if the terminal has closed.
                let _ = this.update(cx, |this, cx| {
                    this.counting = None;
                    this.send_next(cx);
                });
                return;
            };
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, cx| {
                this.counting = None;
                this.turn_changes = (files > 0).then_some((added, removed));
                if this.turn_changes.is_some() {
                    this.check_turn(cx);
                }
                this.send_next(cx);
                cx.notify();
            });
        }));
    }

    /// How many lines the agent has added and removed since it last started to work.
    pub fn turn_changes(&self) -> Option<(usize, usize)> {
        self.turn_changes
    }

    pub fn review(&self) -> Option<&Entity<Review>> {
        self.review.as_ref()
    }

    /// Shows the changes in the files around the shell, or hides them.
    pub fn toggle_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.review.is_some() {
            self.close_review(cx);
        } else if let Some(repository) = self.repository(cx) {
            self.close_panes(cx);
            let (turn, turns) = (self.turn.clone(), self.turns.clone());
            if let Some(review) = self.changing_review.take() {
                review.update(cx, |review, cx| review.set_turns(turns, cx));
                self.review = Some(review);
                return cx.notify();
            }
            let place = self.kept_reviews.iter().position(|kept| kept.is_of(&repository));
            let kept = place.map(|place| self.kept_reviews.remove(place));
            let marks = self.stores.read_marks.clone();
            let review = cx.new(|cx| Review::new(repository, turn, turns, kept, marks, window, cx));
            cx.observe(&review, |_, _, cx| cx.notify()).detach();
            cx.subscribe_in(&review, window, |_, review, _: &CommitRequested, window, cx| {
                confirm_commit(review.clone(), window, cx);
            })
            .detach();
            self.review = Some(review);
        }
        cx.notify();
    }

    pub fn refresh_review(&self, cx: &mut Context<Self>) {
        if let Some(review) = &self.review {
            review.update(cx, |review, cx| review.refresh(cx));
        }
    }
}

/// Commits what is shown, after a question if that would put a password or key into the repository, or if that can’t be
/// told.
pub fn confirm_commit(review: Entity<Review>, window: &mut Window, cx: &mut App) {
    let shown = review.read(cx);
    let (question, detail) = if let Some((path, place)) = shown.exposed_secret() {
        ("This seems to hold a password or key", format!("{path}: {place}"))
    } else if let Some(file) = shown.unsearched().next() {
        let more = match shown.unsearched().count() - 1 {
            0 => String::new(),
            1 => " and 1 more file".into(),
            count => format!(" and {count} more files"),
        };
        let detail = format!("Too much has changed in {}{more} to search all of it.", file.path);
        ("This wasn’t fully checked for passwords and keys", detail)
    } else {
        return review.update(cx, |review, cx| review.commit(window, cx));
    };
    let asked = review.read(cx).changes().map(|changes| changes.state.clone());
    let detail = format!("{detail}\n\nWhat is committed stays in the history, also after you delete it.");
    let answers = [PromptButton::cancel("Cancel"), PromptButton::new("Commit anyway")];
    let answer = window.prompt(PromptLevel::Warning, question, Some(&detail), &answers, cx);
    window
        .spawn(cx, async move |cx| {
            if answer.await != Ok(1) {
                return;
            }
            // Fails only if the window has closed.
            let _ = cx.update(|window, cx| {
                // An agent may have changed the files in the meantime.
                if review.read(cx).changes().map(|changes| &changes.state) == asked.as_ref() {
                    review.update(cx, |review, cx| review.commit(window, cx));
                } else {
                    confirm_commit(review, window, cx);
                }
            });
        })
        .detach();
}
