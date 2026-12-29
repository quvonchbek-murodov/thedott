use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui_kit::*;
use thedott_core::services::docker::{Comparison, Containers, Docker, Storage, Usage};
use thedott_core::services::kubectl::Environment;
use thedott_core::services::user_tool::Problem;

use super::Session;
use super::monitor::{open_port, pause};

const INTERVAL: Duration = Duration::from_secs(5);
/// Docker may be starting. If it isn’t installed, asking takes longer.
const INTERVAL_AFTER_PROBLEM: Duration = Duration::from_secs(20);

/// Keeps looking at the containers that the shell works with, as long as they are on screen.
pub struct DockerMonitor {
    docker: Docker,
    found: Option<Containers>,
    usage: HashMap<String, Usage>,
    /// `None` until it is found out again.
    comparison: Option<Comparison>,
    storage: Option<Storage>,
    problem: Option<Problem>,
    is_looking: bool,
    is_measuring: bool,
    last_drawn: Instant,
    last_look: Option<Instant>,
    _looking: Task<()>,
    _measuring: Task<()>,
    _comparing: Task<()>,
}

impl DockerMonitor {
    fn new(docker: Docker, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, _| this.docker.is_cancelled.store(true, Ordering::Relaxed)).detach();
        let mut this = Self {
            docker,
            found: None,
            usage: HashMap::new(),
            comparison: None,
            storage: None,
            problem: None,
            is_looking: false,
            is_measuring: false,
            last_drawn: Instant::now(),
            last_look: None,
            _looking: Task::ready(()),
            _measuring: Task::ready(()),
            _comparing: Task::ready(()),
        };
        this.refresh(cx);
        this
    }

    /// Looks again at everything, also at what takes up space, which is only done then.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.docker.is_cancelled.store(true, Ordering::Relaxed);
        self.docker.is_cancelled = Arc::default();
        (self.is_looking, self.is_measuring) = (true, true);
        self.comparison = None;
        self._comparing = Task::ready(());
        self.start_looking(cx);
        let docker = self.docker.clone();
        self._measuring = cx.spawn(async move |this, cx| {
            let storage = cx.background_executor().spawn(async move { docker.storage() }).await;
            // Fails only if it isn’t shown any more.
            let _ = this.update(cx, |this, cx| {
                this.is_measuring = false;
                // The list tells why Docker doesn’t answer.
                this.storage = storage.ok();
                cx.notify();
            });
        });
        cx.notify();
    }

    fn start_looking(&mut self, cx: &mut Context<Self>) {
        self._looking = cx.spawn(async move |this, cx| {
            // An error means that it isn’t shown any more.
            let _ = Self::keep_looking(this, cx).await;
        });
    }

    async fn keep_looking(this: WeakEntity<Self>, cx: &mut AsyncApp) -> anyhow::Result<()> {
        loop {
            let (docker, is_shown) = this.read_with(cx, |this, _| (this.docker.clone(), this.is_shown()))?;
            let mut interval = INTERVAL;
            if is_shown {
                let looking = docker.clone();
                let found = cx.background_executor().spawn(async move { looking.look() }).await;
                let is_running = this.update(cx, |this, cx| {
                    this.last_look = Some(Instant::now());
                    this.is_looking = false;
                    (this.problem, this.found) = match found {
                        Ok(found) => (None, Some(found)),
                        Err(problem) => (Some(problem), None),
                    };
                    cx.notify();
                    this.found.as_ref().is_some_and(|found| found.containers.iter().any(|container| container.is_up()))
                })?;
                this.update(cx, Self::compare)?;
                if is_running {
                    let usage = cx.background_executor().spawn(async move { docker.usage() }).await;
                    this.update(cx, |this, cx| {
                        this.usage = usage;
                        cx.notify();
                    })?;
                } else if this.read_with(cx, |this, _| this.problem.is_some())? {
                    interval = INTERVAL_AFTER_PROBLEM;
                }
            }
            pause(interval, cx).await;
        }
    }

    /// Looks once for differences to the Compose files, which hardly change while nothing is done here.
    fn compare(&mut self, cx: &mut Context<Self>) {
        let Some(found) = self.found.clone().filter(|_| self.comparison.is_none()) else { return };
        self.comparison = Some(Comparison::default());
        let docker = self.docker.clone();
        self._comparing = cx.spawn(async move |this, cx| {
            let comparison = cx.background_executor().spawn(async move { docker.compare(&found) }).await;
            // Fails only if it isn’t shown any more.
            let _ = this.update(cx, |this, cx| {
                this.comparison = Some(comparison);
                cx.notify();
            });
        });
    }

    pub fn found(&self) -> Option<&Containers> {
        self.found.as_ref()
    }

    pub fn comparison(&self) -> Option<&Comparison> {
        self.comparison.as_ref()
    }

    pub fn usage(&self, id: &str) -> Option<&Usage> {
        self.usage.get(id)
    }

    pub fn storage(&self) -> Option<&Storage> {
        self.storage.as_ref()
    }

    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    pub fn is_looking(&self) -> bool {
        self.is_looking
    }

    pub fn is_measuring(&self) -> bool {
        self.is_measuring
    }

    /// Which Docker it looks at.
    pub fn environment(&self) -> &Environment {
        &self.docker.environment
    }

    pub fn is_on_server(&self) -> bool {
        self.docker.connection.is_some()
    }

    /// Drawing follows each look, so if that hasn’t happened, it is out of sight.
    fn is_shown(&self) -> bool {
        self.last_look.is_none_or(|look| self.last_drawn >= look)
    }

    /// Has to be called whenever it is drawn, or it stops looking.
    pub fn mark_drawn(&mut self) {
        self.last_drawn = Instant::now();
    }

    pub fn open_port(&self, port: u16, window: &mut Window, cx: &mut Context<Self>) {
        open_port(self.docker.connection.clone(), port, window, cx);
    }
}

impl Session {
    pub fn docker(&self) -> Option<&Entity<DockerMonitor>> {
        self.docker.as_ref()
    }

    /// Shows the containers that the shell works with, or hides them.
    pub fn toggle_docker(&mut self, cx: &mut Context<Self>) {
        if self.docker.take().is_none() {
            self.close_panes(cx);
            let Some(kubectl) = self.kubectl() else { return };
            let docker =
                Docker { connection: kubectl.connection, environment: kubectl.environment, ..Default::default() };
            let docker = cx.new(|cx| DockerMonitor::new(docker, cx));
            cx.observe(&docker, |_, _, cx| cx.notify()).detach();
            self.docker = Some(docker);
        }
        cx.notify();
    }

    /// Looks again after a command that may have changed something, such as what takes up space.
    pub(super) fn docker_command_finished(&mut self, command: &str, cx: &mut Context<Self>) {
        const ONLY_SHOW: [&str; 10] =
            ["ps", "logs", "inspect", "stats", "top", "images", "port", "events", "info", "version"];
        let is_docker = |word: &&str| matches!(*word, "docker" | "docker-compose" | "podman");
        let words: Vec<_> = command.split_whitespace().collect();
        let count = words.iter().filter(|word| is_docker(word)).count();
        let Some(docker) = self.docker.as_ref().filter(|_| count > 0) else { return };
        let mut arguments = words.iter().skip_while(|word| !is_docker(word)).skip(1);
        let action = arguments.find(|word| !word.starts_with('-') && !matches!(**word, "compose" | "container"));
        // Measuring takes Docker a while, and what only shows something takes up no space.
        let is_harmless = count == 1 && action.is_some_and(|action| ONLY_SHOW.contains(action));
        docker.update(cx, |this, cx| if is_harmless { this.start_looking(cx) } else { this.refresh(cx) });
    }

    /// Follows the shell to another Docker once it is at its prompt again.
    pub(super) fn update_docker(&mut self, cx: &mut Context<Self>) {
        let Some((docker, kubectl)) = self.docker.as_ref().zip(self.kubectl()) else { return };
        docker.update(cx, |this, cx| {
            let (now, before) = (kubectl.environment, &this.docker.environment);
            if !now.has_same_docker(before) {
                this.docker.environment = now;
                (this.found, this.storage, this.problem) = (None, None, None);
                this.usage.clear();
                this.refresh(cx);
            } else if now.directory != before.directory {
                // Another folder can have another Compose file.
                this.docker.environment = now;
                if let Some(found) = &mut this.found {
                    found.compose_file = None;
                }
                this.start_looking(cx);
            }
        });
    }
}
