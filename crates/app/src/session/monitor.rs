use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::*;
use thedott_core::models::PortForward;
use thedott_core::services::SshConnection;
use thedott_core::services::agent_leftovers::{self, Leftover};
use thedott_core::services::broken_programs::BrokenProgram;
use thedott_core::services::kubectl::Environment;
use thedott_core::services::overview::{Observer, Overview};
use thedott_core::services::terminal_memory::{self, TerminalMemory};

use super::Session;
use crate::prompt;

const INTERVAL: Duration = Duration::from_secs(3);
/// How many times longer the pauses are while the user works in another app. Each look costs a server something too.
const TIMES_LONGER: usize = 5;
/// How many looks are remembered, which is five minutes or more.
const HISTORY: usize = 100;

/// Keeps looking at how this Mac or a server is doing, as long as that is on screen.
pub struct Monitor {
    connection: Option<Arc<SshConnection>>,
    /// Says which Docker the shell works with.
    environment: Environment,
    overview: Option<Overview>,
    error: Option<String>,
    /// The use of the processors, the oldest first.
    history: VecDeque<f32>,
    sorts_by_memory: bool,
    /// Those that are open on this Mac, by a process in each, and what was last found out about them.
    terminals: Vec<(EntityId, i32)>,
    terminal_memory: HashMap<EntityId, TerminalMemory>,
    /// Agents that still run on this Mac without a terminal.
    leftovers: Vec<Leftover>,
    last_drawn: Instant,
    last_look: Option<Instant>,
    /// What is only looked at once an hour may have changed.
    looks_at_all: bool,
    _looking: Task<()>,
}

impl Monitor {
    fn new(connection: Option<Arc<SshConnection>>, environment: Environment, cx: &mut Context<Self>) -> Self {
        let mut observer = Observer::new(connection.clone());
        let is_local = connection.is_none();
        let looking = cx.spawn(async move |this, cx| {
            loop {
                let state = this.read_with(cx, |this, _| (this.environment.clone(), this.is_shown()));
                let Ok((environment, is_shown)) = state else { return };
                if is_shown {
                    if this.update(cx, |this, _| std::mem::take(&mut this.looks_at_all)).unwrap_or_default() {
                        observer.look_at_all();
                    }
                    let look = cx.background_executor().spawn(async move {
                        let result = observer.look(&environment);
                        (observer, environment, result)
                    });
                    let (returned, environment, result) = look.await;
                    observer = returned;
                    // They are known once it has been drawn, which is after the first look has begun.
                    let Ok(terminals) = this.read_with(cx, |this, _| this.terminals.clone()) else { return };
                    let look = cx.background_executor().spawn(async move {
                        let (ids, processes): (Vec<_>, Vec<_>) = terminals.into_iter().unzip();
                        let memory = ids.into_iter().zip(terminal_memory::look(&processes)).collect();
                        (memory, if is_local { agent_leftovers::look() } else { Vec::new() })
                    });
                    let (memory, leftovers) = look.await;
                    let shown = this.update(cx, |this, cx| {
                        this.last_look = Some(Instant::now());
                        this.terminal_memory = memory;
                        this.leftovers = leftovers;
                        match result {
                            Ok(mut overview) => {
                                // The shell may have chosen another Docker in the meantime.
                                if !environment.has_same_docker(&this.environment) {
                                    overview.forget_containers();
                                }
                                this.set(overview);
                            }
                            Err(error) => this.error = Some(error.to_string()),
                        }
                        cx.notify();
                    });
                    if shown.is_err() {
                        return;
                    }
                }
                pause(INTERVAL, cx).await;
            }
        });
        Self {
            connection,
            environment,
            overview: None,
            error: None,
            history: VecDeque::new(),
            sorts_by_memory: false,
            terminals: Vec::new(),
            terminal_memory: HashMap::new(),
            leftovers: Vec::new(),
            last_drawn: Instant::now(),
            last_look: None,
            looks_at_all: false,
            _looking: looking,
        }
    }

    pub(super) fn look_at_all(&mut self) {
        self.looks_at_all = true;
    }

    fn set(&mut self, overview: Overview) {
        self.error = None;
        if let Some(processor_use) = overview.processor_use {
            if self.history.len() == HISTORY {
                self.history.pop_front();
            }
            self.history.push_back(processor_use);
        }
        self.overview = Some(overview);
        self.sort();
    }

    fn sort(&mut self) {
        let Some(overview) = &mut self.overview else { return };
        if self.sorts_by_memory {
            overview.processes.sort_by_key(|process| std::cmp::Reverse(process.memory));
        } else {
            overview.processes.sort_by(|a, b| b.processor_use.total_cmp(&a.processor_use));
        }
    }

    pub fn overview(&self) -> Option<&Overview> {
        self.overview.as_ref()
    }

    /// Which Docker its containers are from.
    pub fn environment(&self) -> &Environment {
        &self.environment
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn history(&self) -> impl Iterator<Item = f32> {
        self.history.iter().copied()
    }

    pub fn sorts_by_memory(&self) -> bool {
        self.sorts_by_memory
    }

    pub fn sort_by_memory(&mut self, sorts_by_memory: bool, cx: &mut Context<Self>) {
        self.sorts_by_memory = sorts_by_memory;
        self.sort();
        cx.notify();
    }

    /// Drawing follows each look, so if that hasn’t happened, it is out of sight.
    fn is_shown(&self) -> bool {
        self.last_look.is_none_or(|look| self.last_drawn >= look)
    }

    /// Has to be called whenever it is drawn, or it stops looking. `terminals` are those of this Mac, by a process in
    /// each.
    pub fn mark_drawn(&mut self, terminals: Vec<(EntityId, i32)>) {
        self.last_drawn = Instant::now();
        self.terminals = terminals;
    }

    /// Whether this is about this Mac.
    pub fn is_local(&self) -> bool {
        self.connection.is_none()
    }

    /// What everything that was started in a terminal takes up.
    pub fn terminal_memory(&self, session: EntityId) -> Option<&TerminalMemory> {
        self.terminal_memory.get(&session)
    }

    pub fn leftovers(&self) -> &[Leftover] {
        &self.leftovers
    }

    // Ports

    /// Where a port of the server answers on this Mac.
    pub fn forward(&self, port: u16) -> Option<PortForward> {
        let forwards = self.connection.as_ref()?.forwards();
        forwards.into_iter().find(|forward| forward.port == port && forward.address == "localhost")
    }

    /// Whether the user can close it here, unlike one that belongs to the host.
    pub fn is_added(&self, forward: &PortForward) -> bool {
        self.connection.as_ref().is_some_and(|connection| !connection.host.forwards.contains(forward))
    }

    pub fn open_port(&self, port: u16, window: &mut Window, cx: &mut Context<Self>) {
        open_port(self.connection.clone(), port, window, cx);
    }

    pub fn close_port(&self, forward: PortForward, cx: &mut Context<Self>) {
        let Some(connection) = self.connection.clone() else { return };
        cx.spawn(async move |this, cx| {
            cx.background_executor().spawn(async move { connection.stop_forward(&forward) }).await;
            // Fails only if it isn’t shown any more.
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
}

/// Waits until it is time to look again, which is soon after the user has come back to the app.
pub(super) async fn pause(interval: Duration, cx: &mut AsyncApp) {
    for _ in 0..TIMES_LONGER {
        cx.background_executor().timer(interval).await;
        if cx.update(|cx| cx.active_window().is_some()) {
            return;
        }
    }
}

/// Opens a port in the browser. One on a server first gets a way to this Mac.
pub(super) fn open_port<T: 'static>(
    connection: Option<Arc<SshConnection>>,
    port: u16,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let Some(connection) = connection else {
        return cx.open_url(&format!("http://localhost:{port}"));
    };
    cx.spawn_in(window, async move |this, cx| {
        let opened = cx.background_executor().spawn(async move { connection.forward(port) }).await;
        // Fails only if the window has closed.
        let _ = this.update_in(cx, |_, window, cx| {
            match opened {
                Ok(forward) => cx.open_url(&format!("http://localhost:{}", forward.local_port)),
                Err(error) => {
                    prompt::show_error("The port couldn’t be opened", &error.to_string(), window, cx);
                }
            }
            cx.notify();
        });
    })
    .detach();
}

impl Session {
    pub fn monitor(&self) -> Option<&Entity<Monitor>> {
        self.monitor.as_ref()
    }

    /// Shows how the computer of the shell is doing, or hides it.
    pub fn toggle_monitor(&mut self, cx: &mut Context<Self>) {
        if self.monitor.take().is_none() {
            self.close_panes(cx);
            let connection = self.connection().cloned();
            let environment = self.environment().clone();
            let monitor = cx.new(|cx| Monitor::new(connection, environment, cx));
            cx.observe(&monitor, |_, _, cx| cx.notify()).detach();
            self.monitor = Some(monitor);
        }
        cx.notify();
    }

    /// Follows the shell to another Docker once it is at its prompt again. The next look lists its containers.
    pub(super) fn update_monitor(&mut self, cx: &mut Context<Self>) {
        let Some(monitor) = &self.monitor else { return };
        let environment = self.environment().clone();
        monitor.update(cx, |this, cx| {
            if !environment.has_same_docker(&this.environment) {
                this.environment = environment;
                if let Some(overview) = &mut this.overview {
                    overview.forget_containers();
                }
                cx.notify();
            }
        });
    }

    /// Passes on what is wrong with a service or container, with the end of its log. The environment says which Docker
    /// it was found in.
    pub fn send_broken(&mut self, program: BrokenProgram, environment: Environment, cx: &mut Context<Self>) {
        let connection = self.connection().cloned();
        let server = self.host().map(|host| host.display_name().to_string());
        cx.spawn(async move |this, cx| {
            let reading = async move { program.message(server.as_deref(), connection.as_deref(), &environment) };
            let message = cx.background_executor().spawn(reading).await;
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, cx| this.send_problem(message, cx));
        })
        .detach();
    }

    /// The command as the user of the shell needs it. `root` may do everything, and small servers have no `sudo`.
    pub fn for_user(&self, command: String) -> String {
        let is_root = self.host().is_some_and(|host| host.user == "root");
        match command.strip_prefix("sudo ") {
            Some(rest) if is_root => rest.into(),
            _ => command,
        }
    }

    /// Puts a command at the prompt for the user to check and run.
    pub fn suggest(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_at_prompt(cx) {
            return prompt::show_busy(window, cx);
        }
        self.terminal.update(cx, |terminal, cx| terminal.insert(command, cx));
        self.focus_terminal(window, cx);
    }
}
