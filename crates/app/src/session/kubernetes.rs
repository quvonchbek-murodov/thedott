use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::*;
use thedott_core::services::app_paths;
use thedott_core::services::cluster_commands;
use thedott_core::services::kubectl::{Context as ClusterContext, Environment, Kubectl};
use thedott_core::services::risky_commands::{AimedRisk, Target};

use super::Session;
use crate::settings::Settings;

/// A command that runs for longer than this may be another shell, with a cluster of its own.
const SHORT: Duration = Duration::from_secs(1);
/// On a server, nothing tells that the kubeconfig has changed.
const FRESH: Duration = Duration::from_secs(30);

/// What is known about the clusters that the shell works with.
#[derive(Default)]
pub(super) struct Kubernetes {
    local: Shell,
    server: Shell,
    context: Option<ClusterContext>,
    last_read: Option<Instant>,
    /// When the files of the kubeconfig were changed, on this Mac.
    changed: Vec<Option<SystemTime>>,
    reading: Option<Task<()>>,
    waiting: Option<Task<()>>,
    pub confirming: Option<Task<()>>,
}

#[derive(Default)]
struct Shell {
    /// As the shell reports it.
    environment: Environment,
    has_changed: bool,
    /// Whether the user has worked with a cluster in it. Nothing is read before that.
    uses_cluster: bool,
}

impl Session {
    pub(super) fn set_variable(&mut self, name: &str, value: &str, is_server: bool) {
        let shell = if is_server { &mut self.kubernetes.server } else { &mut self.kubernetes.local };
        shell.environment.set(name, value);
        shell.has_changed = true;
    }

    /// What the shells on this Mac and on the server have reported.
    pub(super) fn environments(&self) -> [Environment; 2] {
        [&self.kubernetes.local, &self.kubernetes.server].map(|shell| shell.environment.clone())
    }

    /// Goes on with what shells that were kept running have reported. They only tell what changes.
    pub(super) fn restore_environments(&mut self, [local, server]: [Environment; 2], cx: &mut Context<Self>) {
        self.kubernetes.local.environment = local;
        self.kubernetes.server.environment = server;
        self.shell_mut().has_changed = true;
        self.update_context(cx);
    }

    /// Takes over what the shell has reported before its prompt.
    pub(super) fn update_context(&mut self, cx: &mut Context<Self>) {
        let has_changed = std::mem::take(&mut self.shell_mut().has_changed);
        if has_changed {
            // It may be for another cluster now.
            self.kubernetes.context = None;
            self.look_at_aws_sign_in(cx);
        }
        let is_reading = self.kubernetes.reading.as_ref().is_some_and(|reading| !reading.is_ready());
        if self.kubernetes.context.is_none() && (has_changed || !is_reading) {
            self.read_context(cx);
        }
        self.update_cluster(cx);
        self.update_docker(cx);
        self.update_monitor(cx);
    }

    pub(super) fn directory_changed(&mut self, cx: &mut Context<Self>) {
        if self.shell().environment.depends_on_directory() {
            self.shell_mut().has_changed = true;
            self.update_context(cx);
        } else if self.terminal.read(cx).is_at_prompt() {
            self.update_docker(cx);
        }
    }

    /// What the shell in front has reported about itself.
    pub fn environment(&self) -> &Environment {
        &self.shell().environment
    }

    /// The shell in front.
    fn shell(&self) -> &Shell {
        if self.connection.is_some() { &self.kubernetes.server } else { &self.kubernetes.local }
    }

    fn shell_mut(&mut self) -> &mut Shell {
        if self.connection.is_some() { &mut self.kubernetes.server } else { &mut self.kubernetes.local }
    }

    /// Forgets the cluster of a server that the shell has left, or of this Mac while it is on a server.
    pub(super) fn forget_cluster(&mut self) {
        self.cluster = None;
        self.docker = None;
        self.kubernetes = Kubernetes { local: std::mem::take(&mut self.kubernetes.local), ..Kubernetes::default() };
    }

    /// Runs `kubectl` as the shell in front would, or `None` while the server isn’t logged in to.
    pub(super) fn kubectl(&self) -> Option<Kubectl> {
        let connection = match &self.connection {
            Some(_) => Some(self.connection()?.clone()),
            None if self.is_reachable() => None,
            None => return None,
        };
        let directory = self.directory().map(String::from);
        Some(Kubectl {
            connection,
            environment: Environment { directory, ..self.shell().environment.clone() },
            is_cancelled: Default::default(),
        })
    }

    /// Looks for the current context after a command that may have changed it.
    pub(super) fn cluster_command_finished(&mut self, command: &str, cx: &mut Context<Self>) {
        let is_old = self.kubernetes.last_read.is_none_or(|read| read.elapsed() > FRESH);
        if cluster_commands::uses_cluster(command) {
            self.shell_mut().uses_cluster = true;
            self.read_context(cx);
            if let Some(cluster) = &self.cluster {
                cluster.update(cx, |cluster, cx| cluster.look_again(cx));
            }
        } else if self.connection.is_some() && is_old {
            self.read_context(cx);
        }
    }

    /// Reads the current context again if another terminal has changed it. On a server that isn’t looked for.
    pub(super) fn look_at_kubeconfig(&mut self, cx: &mut Context<Self>) {
        if !self.shell().uses_cluster || self.connection.is_some() {
            return;
        }
        let Some(kubectl) = self.kubectl() else { return };
        let files = config_files(&kubectl.environment);
        let known = self.kubernetes.changed.clone();
        cx.spawn(async move |this, cx| {
            let changed = cx.background_executor().spawn(async move { change_times(&files) }).await;
            if changed != known {
                // Fails only if the terminal has closed.
                let _ = this.update(cx, |this, cx| {
                    if this.kubernetes.changed == known {
                        this.read_context(cx);
                    }
                });
            }
        })
        .detach();
    }

    fn read_context(&mut self, cx: &mut Context<Self>) {
        let Some(kubectl) = self.kubectl().filter(|kubectl| kubectl.environment.is_known()) else { return };
        if !self.shell().uses_cluster {
            return;
        }
        self.kubernetes.last_read = Some(Instant::now());
        // A newer look replaces one that is still running.
        self.kubernetes.reading = Some(cx.spawn(async move |this, cx| {
            let reading = cx.background_executor().spawn(async move {
                let files = config_files(&kubectl.environment);
                let changed = if kubectl.connection.is_none() { change_times(&files) } else { Vec::new() };
                (kubectl.context(), changed)
            });
            let (context, changed) = reading.await;
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |this, cx| {
                // Rather nothing than what may be wrong.
                this.kubernetes.context = context.ok().flatten();
                this.kubernetes.changed = changed;
                cx.notify();
            });
        }));
    }

    /// The context that a command at the prompt would use, once the user has worked with a cluster here. `None` while
    /// something runs that may have another one.
    pub fn cluster_context(&self, cx: &App) -> Option<&ClusterContext> {
        let terminal = self.terminal.read(cx);
        let is_certain = terminal.running_command().is_none_or(|command| {
            terminal.running_time().is_none_or(|time| time < SHORT) || cluster_commands::uses_cluster(command)
        });
        self.kubernetes.context.as_ref().filter(|_| is_certain)
    }

    /// Makes sure that the context goes out of sight if the command that has just started goes on.
    pub(super) fn cluster_command_started(&mut self, cx: &mut Context<Self>) {
        if self.kubernetes.context.is_none() {
            return;
        }
        self.kubernetes.waiting = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHORT).await;
            // Fails only if the terminal has closed.
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    // Protection

    /// The computer whose kubeconfig counts, as the settings name it.
    pub(super) fn computer_name(&self) -> String {
        self.host().map(|host| host.summary()).unwrap_or_default()
    }

    /// The contexts of this computer for which the user wants to be asked before risky commands.
    pub(super) fn protected_contexts(&self, cx: &App) -> BTreeSet<String> {
        Settings::get(cx).protected_contexts.get(&self.computer_name()).cloned().unwrap_or_default()
    }

    pub fn is_context_protected(&self, context: &str, cx: &App) -> bool {
        let contexts = Settings::get(cx).protected_contexts.get(&self.computer_name());
        contexts.is_some_and(|contexts| contexts.contains(context))
    }

    pub fn protect_context(&self, context: &str, is_protected: bool, cx: &mut App) {
        let computer = self.computer_name();
        Settings::update(cx, |settings| {
            let contexts = settings.protected_contexts.entry(computer.clone()).or_default();
            if is_protected {
                contexts.insert(context.into());
            } else {
                contexts.remove(context);
            }
            if contexts.is_empty() {
                settings.protected_contexts.remove(&computer);
            }
        });
    }
}

/// The first risk for what is protected, with its name. If the current login isn’t known, it could be any of them, and
/// `Some(None)` means that there is none.
pub(super) fn protected_risk(
    risks: &[AimedRisk],
    protected: &BTreeSet<String>,
    current: Option<Option<&str>>,
) -> Option<(&'static str, Option<String>)> {
    if protected.is_empty() {
        return None;
    }
    let mut found = risks.iter().filter_map(|risk| {
        let context = match (&risk.target, current) {
            (Target::Named(name), _) => Some(name.as_str()),
            (Target::Current, Some(current)) => Some(current?),
            (Target::Current, None) | (Target::Unknown, _) => None,
        };
        match context {
            Some(name) => protected.contains(name).then(|| (risk.risk, Some(name.to_string()))),
            None => Some((risk.risk, None)),
        }
    });
    let (risk, first) = found.next()?;
    let mut names = Vec::from_iter(first);
    for (_, name) in found {
        // If one can’t be told, the question must not name only the others.
        let Some(name) = name.filter(|_| !names.is_empty()) else { return Some((risk, None)) };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Some((risk, (!names.is_empty()).then(|| names.join(" and "))))
}

fn config_files(environment: &Environment) -> Vec<PathBuf> {
    let directory = PathBuf::from(environment.directory.as_deref().unwrap_or("/"));
    match environment.config_files() {
        Some(files) => files.map(|file| directory.join(file)).collect(),
        None => vec![app_paths::home().join(".kube/config")],
    }
}

fn change_times(files: &[PathBuf]) -> Vec<Option<SystemTime>> {
    files.iter().map(|file| file.metadata().and_then(|file| file.modified()).ok()).collect()
}
