use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::services::FileError;
use crate::services::cluster::{Owner, clean, image_parts, read};
use crate::services::cluster_objects::{List, Metadata};
use crate::services::kubectl::{Parts, is_name};
use crate::services::timestamp::seconds;

/// How far back rollouts are news, in seconds.
const RECENTLY: i64 = 24 * 60 * 60;
/// How many changes of one rollout are named.
const SHOWN_CHANGES: usize = 6;
const REVISION: &str = "deployment.kubernetes.io/revision";
/// Only there if a version was used before and somebody went back to it.
const EARLIER_REVISIONS: &str = "deployment.kubernetes.io/revision-history";
/// What `kubectl rollout restart` writes into the template.
const RESTARTED: &str = "kubectl.kubernetes.io/restartedAt";
const OTHER: &str = "other settings";

/// The last change of a deployment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rollout {
    pub namespace: String,
    pub owner: Owner,
    /// In seconds since 1970.
    pub time: i64,
    /// In a few words, such as `1.4.1 → 1.4.2`. Values of variables are left out, because they can be passwords.
    pub changes: String,
    /// Whether there is an earlier version to go back to.
    pub has_earlier: bool,
}

/// A replica set, which is a version of a deployment.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Version {
    metadata: Metadata,
    spec: VersionSpec,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct VersionSpec {
    template: Template,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Template {
    metadata: TemplateMetadata,
    spec: Map<String, Value>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct TemplateMetadata {
    annotations: Option<BTreeMap<String, String>>,
    labels: Option<BTreeMap<String, String>>,
}

/// The versions of deployments, as far as they were read.
#[derive(Default)]
pub(super) struct Versions {
    items: Vec<Version>,
    /// Where the next page starts.
    pub next: Option<String>,
}

impl Versions {
    /// Adds a page.
    pub fn add(&mut self, parts: &Parts) -> Result<(), FileError> {
        let list: List<Version> = read(parts.answer("replicasets")?)?;
        self.next = list.metadata.next.filter(|next| !next.is_empty());
        self.items.extend(list.items.unwrap_or_default());
        Ok(())
    }
}

/// The deployments that were changed in the last day, the latest first. `updated` holds when each one last got further,
/// by namespace and name.
pub(super) fn rollouts(versions: Versions, updated: &HashMap<(String, String), i64>, now: i64) -> Vec<Rollout> {
    let Versions { items, next } = versions;
    // They come by name, so others of the last deployment may be missing.
    let last =
        items.last().filter(|_| next.is_some()).map(|item| (namespace(&item.metadata), item.metadata.name.clone()));
    let mut versions: HashMap<(String, String), Vec<Version>> = HashMap::new();
    for version in items {
        let owner = version.metadata.owner_references.iter().flatten().find(|owner| owner.kind == "Deployment");
        let Some(name) = owner.map(|owner| owner.name.clone()) else { continue };
        let namespace = namespace(&version.metadata);
        let may_miss = last.as_ref().is_some_and(|(place, last)| *place == namespace && last.starts_with(&name));
        if is_name(&namespace) && is_name(&name) && !may_miss {
            versions.entry((namespace, name)).or_default().push(version);
        }
    }
    let rollouts = versions.into_iter().filter_map(|(place, mut versions)| {
        versions.sort_by_key(|version| std::cmp::Reverse(revision(version)));
        let mut versions = versions.into_iter();
        let (current, before) = (versions.next()?, versions.next());
        let went_back = annotation(&current, EARLIER_REVISIONS).is_some();
        // A version that was gone back to is as old as when it was first made.
        let time = match went_back {
            true => updated.get(&place).copied()?,
            false => current.metadata.creation_timestamp.as_deref().and_then(seconds)?,
        };
        if now.saturating_sub(time) > RECENTLY {
            return None;
        }
        // Going back and then on again also leads to a version that was there before.
        let is_older = |before: &Version| current.metadata.creation_timestamp < before.metadata.creation_timestamp;
        let changes = match &before {
            Some(before) => {
                described(&changes(&before.spec.template, &current.spec.template), went_back && is_older(before))
            }
            None if revision(&current) == Some(1) => "New".into(),
            // Kubernetes was told not to keep it.
            None => "Changed, but the version before isn’t kept".into(),
        };
        let (namespace, name) = place;
        let owner = Owner { kind: "deployment".into(), name };
        Some(Rollout { namespace, owner, time, changes: clean(&changes), has_earlier: before.is_some() })
    });
    let mut rollouts: Vec<_> = rollouts.collect();
    rollouts.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| (&a.namespace, &a.owner).cmp(&(&b.namespace, &b.owner))));
    rollouts
}

fn namespace(metadata: &Metadata) -> String {
    metadata.namespace.clone().unwrap_or_else(|| "default".into())
}

fn annotation<'a>(version: &'a Version, name: &str) -> Option<&'a str> {
    version.metadata.annotations.as_ref()?.get(name).map(String::as_str).filter(|text| !text.is_empty())
}

fn revision(version: &Version) -> Option<u64> {
    annotation(version, REVISION)?.parse().ok()
}

fn described(changes: &[String], went_back: bool) -> String {
    let more = changes.len().saturating_sub(SHOWN_CHANGES);
    let mut text = changes.iter().take(SHOWN_CHANGES).cloned().collect::<Vec<_>>().join(", ");
    if more > 0 {
        text += &format!(" and {more} more");
    }
    match (went_back, text.is_empty()) {
        (true, true) => "Went back to an earlier version".into(),
        (true, false) => format!("Went back: {text}"),
        (false, true) => "Restarted".into(),
        (false, false) => text,
    }
}

/// What differs between two versions, with the images first.
fn changes(before: &Template, after: &Template) -> Vec<String> {
    let (mut images, mut others) = (Vec::new(), Vec::new());
    for list in ["initContainers", "containers"] {
        let (old, new) = (named(before.spec.get(list)), named(after.spec.get(list)));
        let is_only = list == "containers" && new.len() == 1;
        for (name, container) in &new {
            let prefix = if is_only { String::new() } else { format!("{name}: ") };
            match old.get(name) {
                Some(old) => {
                    images.extend(image_change(old, container).map(|change| format!("{prefix}{change}")));
                    others.extend(container_changes(old, container).into_iter().map(|it| format!("{prefix}{it}")));
                }
                None => others.push(format!("container {name} added")),
            }
        }
        let gone = old.keys().filter(|name| !new.contains_key(*name));
        others.extend(gone.map(|name| format!("container {name} removed")));
    }
    let without_containers = |template: &Template| {
        let mut spec = template.spec.clone();
        spec.remove("containers");
        spec.remove("initContainers");
        spec
    };
    let notes = |template: &Template| {
        let mut notes = template.metadata.annotations.clone().unwrap_or_default();
        notes.remove(RESTARTED);
        notes
    };
    // Charts write a checksum of the configuration there, so that a change of it starts new pods.
    let (old, new) = (notes(before), notes(after));
    let mut keys = old.keys().chain(new.keys());
    if keys.any(|key| key.contains("checksum") && old.get(key) != new.get(key)) {
        others.push("configuration".into());
    }
    let is_other = |key: &&String| !key.contains("checksum") && old.get(*key) != new.get(*key);
    let labels = |template: &Template| {
        let mut labels = template.metadata.labels.clone().unwrap_or_default();
        labels.remove("pod-template-hash");
        labels
    };
    let restarted = |template: &Template| template.metadata.annotations.as_ref()?.get(RESTARTED).cloned();
    let has_others = without_containers(before) != without_containers(after)
        || labels(before) != labels(after)
        || old.keys().chain(new.keys()).any(|key| is_other(&key));
    images.append(&mut others);
    if has_others || images.is_empty() && restarted(before) == restarted(after) {
        images.push(OTHER.into());
    }
    images
}

/// Things of a list by their names.
fn named(list: Option<&Value>) -> BTreeMap<&str, &Value> {
    let items = list.and_then(Value::as_array).into_iter().flatten();
    items.filter_map(|item| Some((item.get("name")?.as_str()?, item))).collect()
}

fn image_change(before: &Value, after: &Value) -> Option<String> {
    let image = |container: &Value| container.get("image").and_then(Value::as_str).unwrap_or_default().to_string();
    let (before, after) = (image(before), image(after));
    if before == after {
        return None;
    }
    let ((old_name, old), (new_name, new)) = (image_parts(&before), image_parts(&after));
    Some(match (old_name == new_name, old == new) {
        (true, false) => format!("{old} → {new}"),
        // Without a checksum, both can be the same.
        (true, true) if before.contains('@') && after.contains('@') => format!("another build of {new}"),
        _ => format!("{before} → {after}"),
    })
}

fn container_changes(before: &Value, after: &Value) -> Vec<String> {
    let mut changes = Vec::new();
    let (old, new) = (named(before.get("env")), named(after.get("env")));
    for (name, value) in &new {
        match old.get(name) {
            Some(before) if before == value => {}
            Some(_) => changes.push(format!("{name} changed")),
            None => changes.push(format!("{name} added")),
        }
    }
    changes.extend(old.keys().filter(|name| !new.contains_key(*name)).map(|name| format!("{name} removed")));
    let differs = |key: &str| before.get(key) != after.get(key);
    for (kind, name) in [("limits", "limit"), ("requests", "request")] {
        for resource in ["memory", "cpu"] {
            let amount =
                |container: &Value| container.get("resources")?.get(kind)?.get(resource)?.as_str().map(String::from);
            let (old, new) = (amount(before), amount(after));
            if old != new {
                let words = |amount: Option<String>| amount.unwrap_or_else(|| "none".into());
                changes.push(format!("{resource} {name} {} → {}", words(old), words(new)));
            }
        }
    }
    let without_known = |container: &Value| {
        let mut resources = container.get("resources").cloned().unwrap_or_default();
        for kind in ["limits", "requests"] {
            if let Some(amounts) = resources.get_mut(kind).and_then(Value::as_object_mut) {
                amounts.retain(|name, _| name != "memory" && name != "cpu");
            }
        }
        // An empty list says the same as none.
        if let Some(resources) = resources.as_object_mut() {
            resources.retain(|_, amounts| amounts.as_object().is_none_or(|amounts| !amounts.is_empty()));
        }
        if resources.as_object().is_some_and(Map::is_empty) { Value::Null } else { resources }
    };
    // Such as the order of the variables, which can matter.
    let has_unnamed = without_known(before) != without_known(after) || differs("env") && changes.is_empty();
    if differs("command") || differs("args") {
        changes.push("command".into());
    }
    if ["livenessProbe", "readinessProbe", "startupProbe"].into_iter().any(differs) {
        changes.push("health checks".into());
    }
    let known =
        ["name", "image", "env", "resources", "command", "args", "livenessProbe", "readinessProbe", "startupProbe"];
    let keys = |container: &Value| container.as_object().into_iter().flat_map(Map::keys).cloned().collect::<Vec<_>>();
    let has_others = keys(before).iter().chain(&keys(after)).any(|key| !known.contains(&key.as_str()) && differs(key));
    if has_others || has_unnamed {
        changes.push(OTHER.into());
    }
    changes
}
