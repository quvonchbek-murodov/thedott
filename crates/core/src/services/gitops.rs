use serde::Deserialize;

use crate::services::cluster::{clean, place, read};
use crate::services::cluster_commands::Place;
use crate::services::cluster_objects::{Condition, List, Metadata};
use crate::services::kubectl::Parts;

/// How many are asked for. Argo CD keeps a long history in each.
const PAGE: usize = 200;
/// How much of the name of a commit is shown, as `git` does.
const COMMIT_LENGTH: usize = 7;

/// Where Argo CD and Flux write down what they take from git into the cluster: the group, and what it is called there.
const KINDS: [(&str, &str); 3] = [
    ("argoproj.io", "applications"),
    ("kustomize.toolkit.fluxcd.io", "kustomizations"),
    ("helm.toolkit.fluxcd.io", "helmreleases"),
];

/// Whether the cluster is as git says, the worst first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeliveryState {
    Failed,
    /// Something is still to come, or the cluster was changed by hand.
    Differs,
    /// Somebody has told the tool to leave it alone.
    Paused,
    InSync,
}

/// Something that Argo CD or Flux takes from git into the cluster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivery {
    pub name: String,
    pub namespace: String,
    /// As `kubectl` calls it, such as `applications.argoproj.io/shop`.
    pub object: String,
    pub state: DeliveryState,
    /// In the words of the tool, such as `OutOfSync, Degraded`.
    pub status: String,
    pub detail: String,
    /// The commit or the version of the chart.
    pub revision: Option<String>,
    /// Where Flux gets it from, with the namespace that is in.
    source: Option<(String, String)>,
}

impl Delivery {
    /// The command that makes the tool look at git again now, instead of in some minutes. Flux does nothing with what is
    /// suspended.
    pub fn refresh_command(&self, context: &str) -> Option<String> {
        const REQUESTED: &str = r#"reconcile.fluxcd.io/requestedAt="$(date +%s)""#;
        if self.object.starts_with("applications.") {
            return Some(self.place(context).annotate(&self.object, "argocd.argoproj.io/refresh=normal"));
        }
        let own = self.place(context).annotate(&self.object, REQUESTED);
        // Otherwise it would only apply again what it already has.
        let source = self.source.as_ref().map(|(object, namespace)| {
            let place = Place { namespace: namespace.clone(), ..self.place(context) };
            place.annotate(object, REQUESTED) + " && "
        });
        (self.state != DeliveryState::Paused).then(|| source.unwrap_or_default() + &own)
    }

    pub fn place(&self, context: &str) -> Place {
        Place { context: context.into(), namespace: self.namespace.clone() }
    }

    /// What an agent has to know to look into it.
    pub fn message(&self, context: &str) -> String {
        let Self { object, namespace, status, detail, .. } = self;
        let revision = self.revision.as_ref().map(|name| format!(" The revision is {name}.")).unwrap_or_default();
        let text = format!(
            "{object} in the namespace {namespace} of the cluster {context} isn’t as git says: {status}.{revision} {detail}"
        );
        text.trim_end().to_string() + "\n"
    }
}

/// The groups of things that a cluster knows.
#[derive(Deserialize)]
struct Groups {
    groups: Option<Vec<Group>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Group {
    name: String,
    preferred_version: Version,
}

#[derive(Deserialize)]
struct Version {
    version: String,
}

/// What a cluster has besides Kubernetes itself, as far as it matters here.
pub(super) struct Extensions(Vec<Group>);

impl Extensions {
    pub fn read(json: &str) -> Option<Self> {
        read::<Groups>(json).ok()?.groups.map(Self)
    }

    pub fn measures_usage(&self) -> bool {
        self.0.iter().any(|group| group.name == "metrics.k8s.io")
    }

    pub fn has_certificates(&self) -> bool {
        self.0.iter().any(|group| group.name == "cert-manager.io")
    }

    /// What to ask to learn about deliveries. They are often kept in another namespace than what they are about.
    pub fn requests(&self) -> Vec<(&'static str, String)> {
        let request = |(name, kind): (&str, &'static str)| {
            let group = self.0.iter().find(|group| group.name == name)?;
            let version = &group.preferred_version.version;
            let is_version = version.bytes().all(|byte| byte.is_ascii_alphanumeric());
            is_version.then(|| (kind, format!("/apis/{name}/{version}/{kind}?limit={PAGE}")))
        };
        KINDS.into_iter().filter_map(request).collect()
    }
}

/// An `Application` of Argo CD, or a `Kustomization` or `HelmRelease` of Flux.
#[derive(Default, Deserialize)]
#[serde(default)]
struct DeliveryObject {
    metadata: Metadata,
    spec: Spec,
    status: Status,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Spec {
    destination: Destination,
    target_namespace: Option<String>,
    suspend: Option<bool>,
    source_ref: Option<SourceRef>,
    chart: Option<Chart>,
    chart_ref: Option<SourceRef>,
}

/// What the chart of a `HelmRelease` is made from.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Chart {
    spec: ChartSpec,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ChartSpec {
    source_ref: Option<SourceRef>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SourceRef {
    kind: String,
    name: String,
    namespace: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Destination {
    namespace: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Status {
    sync: Sync,
    health: Health,
    operation_state: Option<Operation>,
    conditions: Option<Vec<Condition>>,
    last_applied_revision: Option<String>,
    history: Option<Vec<Release>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Sync {
    status: Option<String>,
    revision: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Health {
    status: Option<String>,
    message: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Operation {
    phase: String,
    message: Option<String>,
}

/// The history of Argo CD has other fields, which don’t matter here.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Release {
    chart_version: Option<String>,
}

/// All deliveries that have to do with a namespace, or simply all, the worst first. Also tells whether there are more
/// that weren’t looked at.
pub(super) fn deliveries(parts: &Parts, asked: &[&str], namespace: Option<&str>) -> (Vec<Delivery>, bool) {
    let mut deliveries = Vec::new();
    let mut is_cut = false;
    for (group, kind) in KINDS {
        let list = parts.answer(kind).and_then(read::<List<DeliveryObject>>);
        let has_more = |list: &List<_>| list.metadata.next.as_ref().is_some_and(|next| !next.is_empty());
        is_cut |= asked.contains(&kind) && list.as_ref().map_or(true, has_more);
        let objects = list.ok().and_then(|list| list.items).unwrap_or_default();
        let is_about = |object: &DeliveryObject, namespace: &str| {
            let places =
                [&object.metadata.namespace, &object.spec.target_namespace, &object.spec.destination.namespace];
            places.into_iter().any(|place| place.as_deref() == Some(namespace))
        };
        let objects = objects.iter().filter(|object| namespace.is_none_or(|name| is_about(object, name)));
        deliveries.extend(objects.filter_map(|object| {
            let (namespace, name) = place(&object.metadata)?;
            let (state, status, detail) = if kind == "applications" { argo(object) } else { flux(object) };
            Some(Delivery {
                object: format!("{kind}.{group}/{name}"),
                source: source(&object.spec, &namespace),
                name,
                namespace,
                state,
                status: clean(&status),
                detail: clean(&detail),
                revision: revision(&object.status),
            })
        }));
    }
    deliveries.sort_by(|a, b| (a.state, &a.namespace, &a.name).cmp(&(b.state, &b.namespace, &b.name)));
    (deliveries, is_cut)
}

/// What Flux looks at to notice a change, which can be in another namespace.
fn source(spec: &Spec, namespace: &str) -> Option<(String, String)> {
    let in_chart = || spec.chart.as_ref()?.spec.source_ref.as_ref();
    let source = spec.source_ref.as_ref().or(spec.chart_ref.as_ref()).or_else(in_chart)?;
    let kind = match &*source.kind {
        "GitRepository" => "gitrepositories",
        "OCIRepository" => "ocirepositories",
        "HelmRepository" => "helmrepositories",
        "HelmChart" => "helmcharts",
        "Bucket" => "buckets",
        _ => return None,
    };
    let namespace = source.namespace.as_deref().unwrap_or(namespace);
    let is_name =
        |name: &str| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b));
    let object = format!("{kind}.source.toolkit.fluxcd.io/{}", source.name);
    (is_name(&source.name) && is_name(namespace)).then(|| (object, namespace.into()))
}

fn argo(object: &DeliveryObject) -> (DeliveryState, String, String) {
    let Status { sync, health, operation_state, conditions, .. } = &object.status;
    let sync = sync.status.as_deref().unwrap_or("Unknown");
    let health_status = health.status.as_deref().unwrap_or("Unknown");
    let error = conditions.iter().flatten().find(|condition| condition.name.ends_with("Error"));
    let operation = operation_state.as_ref().filter(|operation| ["Failed", "Error"].contains(&&*operation.phase));
    let state = if error.is_some() || operation.is_some() || matches!(health_status, "Degraded" | "Missing") {
        DeliveryState::Failed
    } else if health_status == "Suspended" {
        DeliveryState::Paused
    } else if sync == "Synced" && health_status == "Healthy" {
        DeliveryState::InSync
    } else {
        DeliveryState::Differs
    };
    let failed = operation.map(|_| "Sync failed");
    let status = [Some(sync), Some(health_status).filter(|status| *status != "Healthy"), failed];
    let status = status.into_iter().flatten().collect::<Vec<_>>().join(", ");
    let detail = error.and_then(|error| error.message.as_ref());
    let detail = detail.or_else(|| operation?.message.as_ref()).or(health.message.as_ref());
    (state, status, detail.cloned().unwrap_or_default())
}

fn flux(object: &DeliveryObject) -> (DeliveryState, String, String) {
    let ready = object.status.conditions.iter().flatten().find(|condition| condition.name == "Ready");
    let reason = ready.and_then(|ready| ready.reason.clone()).unwrap_or_else(|| "Unknown".into());
    let detail = ready.and_then(|ready| ready.message.clone()).unwrap_or_default();
    if object.spec.suspend == Some(true) {
        return (DeliveryState::Paused, "Suspended".into(), detail);
    }
    match ready.map(|ready| ready.status.as_str()) {
        Some("True") => (DeliveryState::InSync, reason, detail),
        Some("False") if !matches!(&*reason, "Progressing" | "DependencyNotReady") => {
            (DeliveryState::Failed, reason, detail)
        }
        _ => (DeliveryState::Differs, reason, detail),
    }
}

fn revision(status: &Status) -> Option<String> {
    let chart = || status.history.as_ref()?.first()?.chart_version.clone();
    let revision = status.sync.revision.clone().or_else(|| status.last_applied_revision.clone()).or_else(chart)?;
    // Flux writes `main@sha1:…`.
    let (branch, commit) = revision.split_once('@').map_or(("", &*revision), |(branch, commit)| (branch, commit));
    let commit = commit.rsplit(':').next().unwrap_or(commit);
    let is_commit = commit.len() >= 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit());
    let short = if is_commit { &commit[..COMMIT_LENGTH] } else { commit };
    let text = if branch.is_empty() { short.to_string() } else { format!("{branch} {short}") };
    Some(clean(&text)).filter(|text| !text.is_empty())
}
