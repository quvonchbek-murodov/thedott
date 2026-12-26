use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::SystemTime;

use serde::Deserialize;

use crate::services::FileError;
use crate::services::cluster_checks::{Finding, Resting, findings};
use crate::services::cluster_objects::{
    Condition, ContainerSpec, ContainerState, EventObject, List, Metadata, Named, NodeObject, PodMetrics, PodObject,
    Selector, WorkloadObject,
};
use crate::services::cluster_problems::{Problem, Severity, problem_of};
use crate::services::gitops::Delivery;
use crate::services::kubectl::{Parts, is_name};
use crate::services::plain_text::one_line;
use crate::services::rollouts::{Rollout, Versions, rollouts};
use crate::services::timestamp::seconds;

/// For a text from the cluster. Some hold whole files.
const TEXT_LENGTH: usize = 400;
/// Older warnings say nothing about now.
const WARNINGS_AGE: i64 = 60 * 60;
/// What happens by chance only once in so many times is worth a word.
const RARE: usize = 8;
/// In percent of the memory that a container may use.
const NEAR_LIMIT: u8 = 90;

/// A deployment, stateful set, daemon set or job.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Owner {
    /// In small letters, such as `deployment`.
    pub kind: String,
    pub name: String,
}

impl Owner {
    pub fn object(&self) -> String {
        format!("{}/{}", self.kind, self.name)
    }

    /// Whether `kubectl rollout` knows it.
    pub fn has_rollouts(&self) -> bool {
        matches!(self.kind.as_str(), "deployment" | "statefulset" | "daemonset")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pod {
    pub name: String,
    pub namespace: String,
    pub owner: Option<Owner>,
    /// `None` until it has a place.
    pub node: Option<String>,
    /// `Running` for most.
    pub phase: String,
    pub ready: usize,
    pub containers: usize,
    pub restarts: u32,
    /// The first one that runs.
    pub container: Option<String>,
    /// Whether any container has run, so that there is a log.
    pub has_started: bool,
    pub port: Option<u16>,
    /// `None` if the cluster doesn’t measure it.
    pub usage: Option<Usage>,
}

/// What the containers of a pod use together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    /// In thousandths of a processor.
    pub processor: u64,
    /// In bytes.
    pub memory: u64,
    /// How much of its limit the container uses that is closest to it, in percent. Kubernetes ends one that reaches it.
    pub part_of_limit: Option<u8>,
}

impl Usage {
    pub fn is_near_limit(&self) -> bool {
        self.part_of_limit.is_some_and(|part| part >= NEAR_LIMIT)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workload {
    pub owner: Owner,
    pub namespace: String,
    pub ready: u32,
    pub wanted: u32,
    /// The labels that all its pods have, such as `app=web`, unless they are chosen in another way.
    pub labels: Option<String>,
    /// What its containers run, such as `ghcr.io/shop/web:1.4.2`. The main one usually comes first.
    pub images: Vec<String>,
}

impl Workload {
    /// The version of the first image, as its tag or the start of its checksum says.
    pub fn version(&self) -> Option<&str> {
        self.images.first().map(|image| image_parts(image).1)
    }

    pub fn is_complete(&self) -> bool {
        self.ready >= self.wanted
    }
}

/// A node that needs a look.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    /// Such as `NotReady`. Empty if it is only closed for new pods.
    pub problems: Vec<String>,
    pub detail: String,
    pub is_cordoned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    pub namespace: String,
    /// Such as `Ingress/web`.
    pub object: String,
    /// How many others the same was said about.
    pub others: usize,
    pub reason: String,
    pub message: String,
    pub count: u32,
    /// In seconds since 1970.
    pub last: Option<i64>,
}

/// What a cluster, or one of its namespaces, looks like now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cluster {
    /// The worst first.
    pub problems: Vec<Problem>,
    /// Those that lack pods first.
    pub workloads: Vec<Workload>,
    /// The ones without problems that are running, with those first that hardly have any memory left.
    pub pods: Vec<Pod>,
    /// Only those that need a look.
    pub nodes: Vec<Node>,
    /// `None` if the user may not see them.
    pub node_count: Option<usize>,
    /// The latest first, without those about the problems.
    pub warnings: Vec<Warning>,
    /// The deployments that were changed in the last day, the latest first.
    pub rollouts: Vec<Rollout>,
    /// What no pod has a problem with, with those first that don’t work.
    pub findings: Vec<Finding>,
    /// What Argo CD and Flux take from git, with those first that didn’t work.
    pub deliveries: Vec<Delivery>,
    /// Whether there are more, or some of them couldn’t be read.
    pub are_deliveries_cut: bool,
    /// Whether there are more pods than were looked at, and how many, if that is known.
    pub is_cut: bool,
    pub pods_left: Option<u64>,
    /// What couldn’t be read, and why.
    pub notes: Vec<String>,
    /// All pods that were looked at, as `namespace/name`, with the place of their problem.
    seen: HashMap<String, Option<usize>>,
    /// Where they run.
    used_nodes: HashSet<String>,
    /// How much memory the containers of a pod may use, in bytes, by the same names.
    memory_limits: HashMap<String, Vec<(String, u64)>>,
    /// When each deployment last got further, by namespace and name, in seconds since 1970.
    updated: HashMap<(String, String), i64>,
    resting: Resting,
    /// Whether all workloads could be read, so that nothing is missing there.
    knows_resting: bool,
}

/// A part of the list of pods.
#[derive(Default)]
pub(super) struct PodPage {
    pods: Vec<PodObject>,
    pub next: Option<String>,
    left: Option<u64>,
}

impl PodPage {
    pub fn read(json: &str) -> Result<Self, FileError> {
        let list: List<PodObject> = read(json)?;
        let next = list.metadata.next.filter(|next| !next.is_empty());
        Ok(Self { pods: list.items.unwrap_or_default(), next, left: list.metadata.remaining_item_count })
    }
}

impl Cluster {
    pub fn pod_count(&self) -> usize {
        self.seen.len()
    }

    /// The node that all pods with a problem are on, and how many they are, if that is hardly by chance.
    pub fn suspicious_node(&self) -> Option<(&str, usize)> {
        let placed: Vec<_> = self.problems.iter().filter(|problem| !problem.nodes.is_empty()).collect();
        let node = placed.first()?.nodes.first()?;
        let count: usize = placed.iter().map(|problem| problem.count).sum();
        let is_alone = placed.iter().all(|problem| problem.nodes.len() == 1 && problem.nodes[0] == *node);
        // How often as many pods would come together on one of these nodes.
        let chance = self.used_nodes.len().saturating_pow(count.saturating_sub(1).try_into().unwrap_or(u32::MAX));
        (is_alone && chance >= RARE).then_some((node, count))
    }

    pub(super) fn add_pods(&mut self, page: PodPage) {
        let now = now();
        self.pods_left = page.left.or(self.pods_left);
        for object in page.pods {
            let Some(pod) = pod(&object) else { continue };
            let key = format!("{}/{}", pod.namespace, pod.name);
            if self.seen.contains_key(&key) {
                continue;
            }
            self.used_nodes.extend(pod.node.clone());
            let problem = problem_of(&object, pod.clone(), now);
            let place = problem.map(|problem| {
                // Pods that stand alone each have their own problem.
                let is_same = |other: &Problem| {
                    problem.owner.is_some()
                        && (&other.namespace, &other.owner, &other.reason, &other.container)
                            == (&problem.namespace, &problem.owner, &problem.reason, &problem.container)
                };
                match self.problems.iter().position(is_same) {
                    Some(index) => {
                        let known = &mut self.problems[index];
                        known.count += 1;
                        for node in problem.nodes {
                            if !known.nodes.contains(&node) {
                                known.nodes.push(node);
                            }
                        }
                        index
                    }
                    None => {
                        self.problems.push(problem);
                        self.problems.len() - 1
                    }
                }
            });
            if place.is_none() && pod.phase == "Running" {
                self.memory_limits.insert(key.clone(), memory_limits(&object));
                self.pods.push(pod);
            }
            // Services don’t lead to these yet.
            if !["Running", "Succeeded", "Failed"].contains(&object.status.phase.as_deref().unwrap_or_default()) {
                let labels = object.metadata.labels.iter().flatten();
                let labels = labels.map(|(name, value)| (name.clone(), value.clone())).collect();
                self.resting.extend(object.metadata.namespace.clone().map(|namespace| (namespace, labels)));
            }
            self.seen.insert(key, place);
        }
    }

    /// Adds everything else once all pods are there.
    pub(super) fn finish(&mut self, parts: &Parts) {
        let notes = self.notes.len();
        for kind in ["deployment", "statefulset", "daemonset"] {
            if let Some(list) = self.part::<WorkloadObject>(parts, &format!("{kind}s")) {
                list.iter().for_each(|object| self.add_workload(kind, object));
            }
        }
        self.knows_resting = self.notes.len() == notes;
        if let Some(list) = self.part::<NodeObject>(parts, "nodes") {
            self.node_count = Some(list.len());
            self.nodes = list.iter().filter_map(node).collect();
            self.nodes.sort_by_key(|node| node.problems.is_empty());
        }
        if let Some(list) = self.part::<EventObject>(parts, "events") {
            self.add_events(list);
        }
        self.problems.sort_by(|a, b| {
            let key = |problem: &Problem| (problem.severity, std::cmp::Reverse(problem.count));
            key(a).cmp(&key(b)).then_with(|| (&a.namespace, a.name()).cmp(&(&b.namespace, b.name())))
        });
        self.workloads.sort_by(|a, b| {
            let key = |workload: &Workload| (workload.is_complete(), workload.wanted == 0);
            key(a).cmp(&key(b)).then_with(|| (&a.namespace, &a.owner.name).cmp(&(&b.namespace, &b.owner.name)))
        });
        self.pods.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    }

    /// Adds what the pods use. The ones that are near their limit then come first.
    pub(super) fn add_usage(&mut self, parts: &Parts) {
        let Ok(list) = parts.answer("usage").and_then(read::<List<PodMetrics>>) else { return };
        let metrics = list.items.unwrap_or_default();
        let metrics: HashMap<_, _> =
            metrics.iter().filter_map(|pod| Some((place(&pod.metadata)?, pod.containers.as_deref()?))).collect();
        for pod in &mut self.pods {
            let Some(containers) = metrics.get(&(pod.namespace.clone(), pod.name.clone())) else { continue };
            let limits = self.memory_limits.get(&format!("{}/{}", pod.namespace, pod.name));
            let mut usage = Usage { processor: 0, memory: 0, part_of_limit: None };
            for container in *containers {
                let processor = container.usage.cpu.as_deref().and_then(amount).unwrap_or(0.0);
                let memory = container.usage.memory.as_deref().and_then(amount).unwrap_or(0.0);
                usage.processor = usage.processor.saturating_add((processor * 1000.0).round() as u64);
                usage.memory = usage.memory.saturating_add(memory as u64);
                let limit = limits.into_iter().flatten().find(|(name, _)| *name == container.name);
                let part = limit.map(|(_, limit)| (memory / *limit as f64 * 100.0).min(100.0) as u8);
                usage.part_of_limit = usage.part_of_limit.max(part);
            }
            pod.usage = Some(usage);
        }
        self.pods.sort_by_key(|pod| !pod.usage.is_some_and(|usage| usage.is_near_limit()));
    }

    /// Adds what is easily missed.
    pub(super) fn add_findings(&mut self, parts: &Parts) {
        let (findings, missing) = findings(parts, self.knows_resting.then_some(&self.resting), now());
        self.findings = findings;
        if !missing.is_empty() {
            self.notes.push(format!("Not all of these could be checked: {}.", missing.join(", ")));
        }
    }

    /// Adds what is wrong with the user’s own login, which matters more than any single thing in the cluster.
    pub(super) fn add_login(&mut self, finding: Finding) {
        let place = if finding.is_failing { 0 } else { self.findings.partition_point(|other| other.is_failing) };
        self.findings.insert(place, finding);
    }

    /// Adds what was changed lately, also to the problems that may come from it.
    pub(super) fn add_rollouts(&mut self, versions: Versions) {
        if versions.next.is_some() {
            self.notes.push("Not all deployments were checked for changes.".into());
        }
        self.rollouts = rollouts(versions, &self.updated, now());
        for problem in &mut self.problems {
            let is_same = |rollout: &&Rollout| {
                rollout.namespace == problem.namespace && problem.owner.as_ref() == Some(&rollout.owner)
            };
            problem.rollout = self.rollouts.iter().find(is_same).cloned();
        }
    }

    /// A list that isn’t needed for the rest, so that not being allowed to see it is only worth a note.
    fn part<T: for<'de> Deserialize<'de>>(&mut self, parts: &Parts, name: &str) -> Option<Vec<T>> {
        match parts.answer(name).and_then(read::<List<T>>) {
            Ok(list) => {
                if list.metadata.next.is_some_and(|next| !next.is_empty()) {
                    self.notes.push(format!("There are more {name} than are shown here."));
                }
                Some(list.items.unwrap_or_default())
            }
            Err(error) => {
                let error = error.to_string();
                let is_forbidden = error.contains("orbidden");
                self.notes.push(match is_forbidden {
                    true => format!("You aren’t allowed to see {name} here."),
                    false => format!("The {name} couldn’t be read. {error}"),
                });
                None
            }
        }
    }

    fn add_workload(&mut self, kind: &str, object: &WorkloadObject) {
        let Some((namespace, name)) = place(&object.metadata) else { return };
        let owner = Owner { kind: kind.into(), name };
        let status = &object.status;
        let progress = status.conditions.iter().flatten().find(|condition| condition.name == "Progressing");
        let updated = progress.and_then(|condition| seconds(condition.last_update_time.as_deref()?));
        self.updated.extend(updated.map(|time| ((namespace.clone(), owner.name.clone()), time)));
        let (ready, wanted) = match kind {
            "daemonset" => (status.number_ready, status.desired_number_scheduled.unwrap_or(0)),
            _ => (status.ready_replicas, object.spec.replicas.unwrap_or(1)),
        };
        if wanted == 0 {
            let labels = object.spec.template.as_ref().and_then(|template| template.metadata.labels.clone());
            self.resting.extend(labels.map(|labels| (namespace.clone(), labels)));
        }
        let images = object.spec.template.iter().flat_map(|template| &template.spec.containers).flatten();
        let workload = Workload {
            owner: owner.clone(),
            namespace: namespace.clone(),
            ready: ready.unwrap_or(0),
            wanted,
            labels: object.spec.selector.as_ref().and_then(labels),
            images: images.filter_map(|container| container.image.as_deref()).map(clean).collect(),
        };
        // If its pods have a problem, that says more.
        let is_known =
            self.problems.iter().any(|other| other.namespace == namespace && other.owner == Some(owner.clone()));
        let stopped = status.conditions.iter().flatten().find(|condition| {
            let is = |name: &str, status: &str| condition.name == name && condition.status == status;
            is("ReplicaFailure", "True") || is("Progressing", "False")
        });
        if let Some(Condition { reason, message, .. }) = stopped.filter(|_| !is_known && !workload.is_complete()) {
            self.problems.push(Problem {
                severity: Severity::Broken,
                namespace,
                owner: Some(owner),
                pod: None,
                count: 0,
                nodes: Vec::new(),
                reason: clean(reason.as_deref().unwrap_or("Stopped")),
                detail: clean(message.as_deref().unwrap_or_default()),
                container: None,
                has_crashed: false,
                events: Vec::new(),
                rollout: None,
            });
        }
        self.workloads.push(workload);
    }

    fn add_events(&mut self, events: Vec<EventObject>) {
        let now = now();
        let mut events: Vec<_> = events.into_iter().filter_map(event).collect();
        events.retain(|event| event.last.is_none_or(|last| now.saturating_sub(last) <= WARNINGS_AGE));
        events.sort_by_key(|event| std::cmp::Reverse(event.last));
        let mut groups: BTreeMap<(String, String, String, String), usize> = BTreeMap::new();
        let mut said = HashSet::new();
        for event in events {
            let (kind, name) = event.object.split_once('/').unwrap_or_default();
            let problem = match kind {
                "Pod" => self.seen.get(&format!("{}/{name}", event.namespace)).copied().flatten(),
                _ => self.problems.iter().position(|problem| {
                    let is_owner = |owner: &Owner| owner.kind.eq_ignore_ascii_case(kind) && owner.name == name;
                    problem.namespace == event.namespace && problem.owner.as_ref().is_some_and(is_owner)
                }),
            };
            if let Some(index) = problem {
                let times = if event.count > 1 { format!(" ({} times)", event.count) } else { String::new() };
                let text = format!("{}: {}{times}", event.reason, event.message);
                if said.insert((index, event.reason.clone(), event.message.clone())) {
                    self.problems[index].events.push(text);
                }
                continue;
            }
            // The same is often said about every pod of a workload.
            let key = (event.namespace.clone(), kind.to_string(), event.reason.clone(), event.message.clone());
            match groups.get(&key) {
                Some(index) => {
                    let group = &mut self.warnings[*index];
                    group.others += usize::from(group.object != event.object);
                    group.count = group.count.saturating_add(event.count);
                }
                None => {
                    groups.insert(key, self.warnings.len());
                    self.warnings.push(event);
                }
            }
        }
    }
}

pub(super) fn namespaces(json: &str) -> Result<Vec<String>, FileError> {
    let list: List<Named> = read(json)?;
    let names = list.items.unwrap_or_default().into_iter().map(|item| item.metadata.name);
    let mut names: Vec<_> = names.filter(|name| is_name(name)).collect();
    names.sort();
    Ok(names)
}

/// The name of an image and its version, which is its tag or the start of its checksum.
pub(super) fn image_parts(image: &str) -> (&str, &str) {
    let (image, checksum) = image.split_once('@').map_or((image, None), |(image, sum)| (image, Some(sum)));
    // A colon before a slash belongs to the port of the registry.
    let start = image.rfind('/').map_or(0, |slash| slash + 1);
    let colon = image[start..].find(':').map(|colon| start + colon);
    let (name, tag) = colon.map_or((image, None), |colon| (&image[..colon], Some(&image[colon + 1..])));
    let checksum = checksum.and_then(|sum| sum.split_once(':')).map(|(_, sum)| sum.get(..12).unwrap_or(sum));
    // This is what Kubernetes takes if there is neither.
    (name, tag.or(checksum).unwrap_or("latest"))
}

/// Text from a cluster in one line, short enough to show.
pub(super) fn clean(text: &str) -> String {
    one_line(text, TEXT_LENGTH)
}

pub(super) fn read<'a, T: Deserialize<'a>>(json: &'a str) -> Result<T, FileError> {
    serde_json::from_str(json).map_err(|_| FileError::Message("The cluster’s answer couldn’t be understood.".into()))
}

pub(super) fn now() -> i64 {
    let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    i64::try_from(time.as_secs()).unwrap_or(i64::MAX)
}

/// The namespace and name, unless they couldn’t be real ones and so mustn’t get into a command.
pub(super) fn place(metadata: &Metadata) -> Option<(String, String)> {
    let namespace = metadata.namespace.as_deref().unwrap_or("default");
    (is_name(namespace) && is_name(&metadata.name)).then(|| (namespace.into(), metadata.name.clone()))
}

fn pod(object: &PodObject) -> Option<Pod> {
    let (namespace, name) = place(&object.metadata)?;
    let containers = object.status.container_statuses.as_deref().unwrap_or_default();
    let first = object.status.init_container_statuses.as_deref().unwrap_or_default();
    let is_running = |state: &Option<_>| state.as_ref().is_some_and(|state: &ContainerState| state.running.is_some());
    let running = containers.iter().find(|container| is_running(&container.state) && is_name(&container.name));
    let has_started = containers.iter().chain(first).any(|container| {
        let has_ended = |state: &Option<ContainerState>| state.as_ref().is_some_and(|state| state.terminated.is_some());
        is_running(&container.state) || has_ended(&container.state) || has_ended(&container.last_state)
    });
    let ports = object.spec.containers.iter().flatten().flat_map(|container| container.ports.iter().flatten());
    let port = ports
        .filter(|port| port.protocol.as_deref().is_none_or(|protocol| protocol == "TCP"))
        .map(|port| port.container_port)
        .find(|port| *port > 0);
    Some(Pod {
        owner: owner(&object.metadata),
        phase: clean(object.status.phase.as_deref().unwrap_or_default()),
        ready: containers.iter().filter(|container| container.ready).count(),
        containers: containers.len(),
        restarts: containers.iter().map(|container| container.restart_count).max().unwrap_or(0),
        container: running.map(|container| container.name.clone()),
        has_started,
        port,
        node: object.spec.node_name.as_deref().filter(|node| is_name(node)).map(String::from),
        usage: None,
        name,
        namespace,
    })
}

fn labels(selector: &Selector) -> Option<String> {
    let has_expressions = selector.match_expressions.as_ref().is_some_and(|expressions| !expressions.is_empty());
    let labels = selector.match_labels.as_ref().filter(|labels| !labels.is_empty() && !has_expressions)?;
    // The part before a slash in a key is a domain.
    let is_key = |key: &str| key.split('/').count() <= 2 && key.split('/').all(is_name);
    let is_valid = labels.iter().all(|(key, value)| is_key(key) && (value.is_empty() || is_name(value)));
    is_valid.then(|| labels.iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>().join(","))
}

fn memory_limits(object: &PodObject) -> Vec<(String, u64)> {
    let limit = |container: &ContainerSpec| {
        let limit = amount(container.resources.as_ref()?.limits.as_ref()?.memory.as_deref()?)? as u64;
        (limit > 0).then(|| (container.name.clone(), limit))
    };
    object.spec.containers.iter().flatten().filter_map(limit).collect()
}

/// Reads an amount such as `250m`, `1536Mi`, `2G`, `1e9` or `3`.
fn amount(text: &str) -> Option<f64> {
    let units = [
        ("Ki", 1024.0),
        ("Mi", 1024.0 * 1024.0),
        ("Gi", 1024.0 * 1024.0 * 1024.0),
        ("Ti", 1024.0 * 1024.0 * 1024.0 * 1024.0),
        ("n", 1e-9),
        ("u", 1e-6),
        ("m", 1e-3),
        ("k", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
    ];
    let with_unit = units.iter().find_map(|(unit, size)| Some((text.strip_suffix(unit)?, *size)));
    let (number, size) = with_unit.unwrap_or((text, 1.0));
    let amount = number.parse::<f64>().ok()? * size;
    (amount.is_finite() && amount >= 0.0).then_some(amount)
}

fn owner(metadata: &Metadata) -> Option<Owner> {
    let owner = metadata.owner_references.as_ref()?.first()?;
    // Static pods belong to their node.
    if owner.kind == "Node" || !is_name(&owner.name) || !is_name(&owner.kind) {
        return None;
    }
    // A deployment makes a replica set for each version, and names it after itself and this label.
    let hash = metadata.labels.as_ref().and_then(|labels| labels.get("pod-template-hash"));
    let deployment = hash.and_then(|hash| owner.name.strip_suffix(hash.as_str())?.strip_suffix('-'));
    Some(match deployment.filter(|name| owner.kind == "ReplicaSet" && is_name(name)) {
        Some(name) => Owner { kind: "deployment".into(), name: name.into() },
        None => Owner { kind: owner.kind.to_lowercase(), name: owner.name.clone() },
    })
}

fn node(object: &NodeObject) -> Option<Node> {
    let name = object.metadata.name.clone();
    let wrong = object.status.conditions.iter().flatten().filter(|condition| match condition.name.as_str() {
        "Ready" => condition.status != "True",
        "MemoryPressure" | "DiskPressure" | "PIDPressure" | "NetworkUnavailable" => condition.status == "True",
        _ => false,
    });
    let wrong: Vec<&Condition> = wrong.collect();
    let is_cordoned = object.spec.unschedulable == Some(true);
    if !is_name(&name) || (wrong.is_empty() && !is_cordoned) {
        return None;
    }
    let problems = wrong.iter().map(|condition| match condition.name.as_str() {
        "Ready" => "NotReady".into(),
        name => name.into(),
    });
    let detail = wrong.iter().find_map(|condition| condition.message.as_deref()).unwrap_or_default();
    Some(Node { problems: problems.collect(), detail: clean(detail), is_cordoned, name })
}

fn event(event: EventObject) -> Option<Warning> {
    // Old versions may not leave out the others.
    if event.level.as_deref() != Some("Warning") {
        return None;
    }
    let object = event.involved_object;
    let series = event.series.unwrap_or_default();
    let times = [series.last_observed_time, event.last_timestamp, event.event_time, event.metadata.creation_timestamp];
    Some(Warning {
        namespace: clean(&object.namespace.or(event.metadata.namespace).unwrap_or_default()),
        object: format!("{}/{}", clean(&object.kind.unwrap_or_default()), clean(&object.name.unwrap_or_default())),
        others: 0,
        reason: clean(&event.reason.unwrap_or_default()),
        message: clean(&event.message.unwrap_or_default()),
        count: series.count.or(event.count).unwrap_or(1),
        last: times.into_iter().flatten().find_map(|time| seconds(&time)),
    })
}
