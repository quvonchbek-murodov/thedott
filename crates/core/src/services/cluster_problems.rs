use crate::services::cluster::{Owner, Pod, clean, now};
use crate::services::cluster_commands::Place;
use crate::services::cluster_objects::{Condition, ContainerStatus, PodObject, Terminated};
use crate::services::rollouts::Rollout;
use crate::services::timestamp::seconds;

/// Starting a pod may take this long before it is a problem, in seconds like the others.
const START: i64 = 2 * 60;
/// Restarts and memory limits from before that are no news.
const RECENTLY: i64 = 60 * 60;
/// Pods that have failed stay around until somebody deletes them.
const FAILED_RECENTLY: i64 = 24 * 60 * 60;
const MANY_RESTARTS: u32 = 5;
const SENT_NODES: usize = 10;
/// How many of its warnings go to an agent.
const SENT_EVENTS: usize = 5;

/// How bad it is, the worst first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// It doesn’t work.
    Broken,
    /// It waits for something and may still get it.
    Waiting,
    /// It works, but not well.
    Unsteady,
}

/// Something that is wrong with a pod, or with several pods of one workload in the same way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub severity: Severity,
    pub namespace: String,
    /// `None` for a pod that stands alone.
    pub owner: Option<Owner>,
    /// One of the pods, or `None` if the workload can’t make any.
    pub pod: Option<Pod>,
    /// How many pods have it.
    pub count: usize,
    /// Where these pods run, each once.
    pub nodes: Vec<String>,
    /// As Kubernetes calls it, such as `CrashLoopBackOff`.
    pub reason: String,
    pub detail: String,
    /// The one it is about, if it is about one.
    pub container: Option<String>,
    /// Whether the log of the time before is the one to read.
    pub has_crashed: bool,
    /// What the cluster has said about it, the latest first.
    pub events: Vec<String>,
    /// The last change of its workload, if that was lately.
    pub rollout: Option<Rollout>,
}

impl Problem {
    /// The workload if there is one, and otherwise the pod.
    pub fn name(&self) -> &str {
        let pod = || self.pod.as_ref().map(|pod| pod.name.as_str());
        self.owner.as_ref().map(|owner| owner.name.as_str()).or_else(pod).unwrap_or_default()
    }

    /// Such as `pod/web-1` or `deployment/web`.
    pub fn object(&self) -> String {
        match (&self.pod, &self.owner) {
            (Some(pod), _) => format!("pod/{}", pod.name),
            (None, Some(owner)) => owner.object(),
            (None, None) => String::new(),
        }
    }

    pub fn log_command(&self, context: &str) -> Option<String> {
        let pod = self.pod.as_ref().filter(|pod| pod.has_started)?;
        let container = self.container.as_deref().or(pod.container.as_deref());
        Some(self.place(context).log(&format!("pod/{}", pod.name), container, self.has_crashed))
    }

    pub fn place(&self, context: &str) -> Place {
        Place { context: context.into(), namespace: self.namespace.clone() }
    }

    /// What an agent has to know to look into it.
    pub fn message(&self, context: &str) -> String {
        let Self { namespace, reason, detail, .. } = self;
        let object = self.object();
        let mut text =
            format!("{object} in the namespace {namespace} of the cluster {context} has a problem: {reason}.");
        if !detail.is_empty() {
            text += &format!(" {detail}");
        }
        if let Some(container) = &self.container {
            text += &format!("\nContainer: {container}");
        }
        if let Some(owner) = self.owner.as_ref().filter(|_| self.pod.is_some()) {
            text += &format!("\nPart of: {}", owner.object());
        }
        if self.count > 1 {
            text += &format!("\n{} pods have the same problem.", self.count);
        }
        if !self.nodes.is_empty() {
            text += &format!("\nOn: {}", self.nodes.iter().take(SENT_NODES).cloned().collect::<Vec<_>>().join(", "));
        }
        if let Some(rollout) = &self.rollout {
            let minutes = now().saturating_sub(rollout.time) / 60;
            text += &format!("\nLast rollout, {minutes} minutes ago: {}", rollout.changes);
        }
        if !self.events.is_empty() {
            text += "\n\nThe last warnings of the cluster about it:\n";
            text.extend(self.events.iter().take(SENT_EVENTS).map(|event| format!("- {event}\n")));
        }
        text.trim_end().to_string() + "\n"
    }
}

/// What is wrong with a pod, if anything is.
pub(super) fn problem_of(object: &PodObject, pod: Pod, now: i64) -> Option<Problem> {
    let status = &object.status;
    let time = |text: &Option<String>| text.as_deref().and_then(seconds);
    // Without a time it is taken as old, because then nothing says that it only takes a moment.
    let age = |text: &Option<String>| time(text).map_or(i64::MAX, |time| now.saturating_sub(time));
    let pod_age = age(&object.metadata.creation_timestamp);
    let phase = status.phase.as_deref().unwrap_or_default();
    let mut problem = Problem {
        severity: Severity::Broken,
        namespace: pod.namespace.clone(),
        owner: pod.owner.clone(),
        nodes: pod.node.iter().cloned().collect(),
        pod: Some(pod),
        count: 1,
        reason: String::new(),
        detail: String::new(),
        container: None,
        has_crashed: false,
        events: Vec::new(),
        rollout: None,
    };
    let mut found = |severity, reason: &str, detail: String| {
        (problem.severity, problem.reason, problem.detail) = (severity, clean(reason), clean(&detail));
        Some(problem.clone())
    };
    if object.metadata.deletion_timestamp.is_some() {
        let is_stuck = age(&object.metadata.deletion_timestamp) > START;
        return is_stuck.then(|| found(Severity::Waiting, "Terminating", "It should be gone by now.".into())).flatten();
    }
    if phase == "Succeeded" {
        return None;
    }
    let main = status.container_statuses.as_deref().unwrap_or_default();
    let first = status.init_container_statuses.as_deref().unwrap_or_default();
    if phase == "Failed" {
        let ended = main.iter().chain(first).find_map(|container| {
            let ended = container.state.as_ref()?.terminated.as_ref()?;
            (ended.exit_code != 0).then_some((container, ended))
        });
        let since = ended.and_then(|(_, ended)| time(&ended.finished_at));
        if since.map_or(pod_age, |since| now.saturating_sub(since)) > FAILED_RECENTLY {
            return None;
        }
        let reason = status.reason.as_deref().or_else(|| ended?.1.reason.as_deref()).unwrap_or("Failed");
        let detail = status.message.clone().unwrap_or_else(|| ended.map(|(_, ended)| exit(ended)).unwrap_or_default());
        let mut failed = found(Severity::Broken, reason, detail)?;
        failed.container = ended.map(|(container, _)| container.name.clone());
        return Some(failed);
    }
    // One that crashes says more than one that waits for it.
    let waiting = first.iter().chain(main).filter_map(|container| {
        let waiting = container.state.as_ref()?.waiting.as_ref()?;
        let reason = waiting.reason.as_deref().unwrap_or("Waiting");
        let is_starting = matches!(reason, "ContainerCreating" | "PodInitializing" | "Waiting");
        Some((is_starting, reason, container, waiting))
    });
    let waiting = waiting.min_by_key(|(is_starting, ..)| *is_starting);
    if let Some((false, reason, container, waiting)) = waiting {
        let last = container.last_state.as_ref().and_then(|state| state.terminated.as_ref());
        let is_out_of_memory = last.is_some_and(is_out_of_memory);
        let mut parts = Vec::new();
        parts.extend(is_out_of_memory.then(|| reason.to_string()));
        parts.extend(last.filter(|_| !is_out_of_memory).map(exit));
        match last {
            Some(_) => parts.push(restarts(container.restart_count)),
            // For images and settings, this names what is missing.
            None => parts.extend(waiting.message.clone()),
        }
        let mut broken =
            found(Severity::Broken, if is_out_of_memory { "OOMKilled" } else { reason }, parts.join(", "))?;
        broken.container = Some(container.name.clone());
        broken.has_crashed = last.is_some();
        return Some(broken);
    }
    let condition = |name: &str| {
        let mut conditions = status.conditions.iter().flatten();
        conditions.find(|condition| condition.name == name && condition.status == "False")
    };
    if let Some(unscheduled) = condition("PodScheduled") {
        let reason = unscheduled.reason.as_deref().unwrap_or("Pending");
        return found(Severity::Waiting, reason, unscheduled.message.clone().unwrap_or_default());
    }
    if phase == "Unknown" {
        return found(Severity::Broken, "Unknown", "Its node doesn’t answer.".into());
    }
    let restarted = main.iter().chain(first).filter_map(|container| {
        let last = container.last_state.as_ref()?.terminated.as_ref()?;
        (age(&last.finished_at) <= RECENTLY).then_some((container, last))
    });
    let restarted = restarted.max_by_key(|(container, last)| (is_out_of_memory(last), container.restart_count));
    if let Some((container, last)) = restarted {
        let is_out_of_memory = is_out_of_memory(last);
        if is_out_of_memory || container.restart_count >= MANY_RESTARTS {
            let minutes = age(&last.finished_at).max(0) / 60;
            let when = if minutes == 0 { "just now".into() } else { format!("{minutes} min ago") };
            let count = restarts(container.restart_count);
            let detail = if is_out_of_memory { count } else { format!("{}, {count}", exit(last)) };
            let severity = if container.ready { Severity::Unsteady } else { Severity::Broken };
            let reason = if is_out_of_memory { "OOMKilled" } else { "Restarting" };
            let mut unsteady = found(severity, reason, format!("{detail}, the last {when}"))?;
            unsteady.container = Some(container.name.clone());
            unsteady.has_crashed = true;
            return Some(unsteady);
        }
    }
    if let Some((_, reason, container, waiting)) = waiting {
        let detail = waiting.message.clone().unwrap_or_else(|| format!("Container {}", container.name));
        return (pod_age > START).then(|| found(Severity::Waiting, reason, detail)).flatten();
    }
    if phase == "Pending" {
        return (pod_age > START).then(|| found(Severity::Waiting, "Pending", String::new())).flatten();
    }
    let unready = condition("Ready")?;
    if age(&unready.last_transition_time) <= START {
        return None;
    }
    let mut problem = found(Severity::Broken, "Not ready", unready_detail(unready, main))?;
    problem.container = main.iter().find(|container| !container.ready).map(|container| container.name.clone());
    Some(problem)
}

fn unready_detail(unready: &Condition, containers: &[ContainerStatus]) -> String {
    let count = containers.iter().filter(|container| container.ready).count();
    let ready = format!("{count} of {} containers ready", containers.len());
    match &unready.message {
        Some(message) if !message.is_empty() => format!("{ready}: {message}"),
        _ => ready,
    }
}

fn is_out_of_memory(ended: &Terminated) -> bool {
    ended.reason.as_deref() == Some("OOMKilled")
}

fn exit(ended: &Terminated) -> String {
    let status = format!("Exit status {}", ended.exit_code);
    match ended.message.as_deref().and_then(|message| message.lines().rfind(|line| !line.trim().is_empty())) {
        Some(message) => format!("{status}: {}", message.trim()),
        None => status,
    }
}

fn restarts(count: u32) -> String {
    if count == 1 { "1 restart".into() } else { format!("{count} restarts") }
}
