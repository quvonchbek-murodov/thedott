use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;

use crate::services::cluster::{clean, now, place, read};
use crate::services::cluster_commands::{Place, show_login};
use crate::services::cluster_objects::{Condition, List, Metadata, Selector};
use crate::services::kubectl::Parts;
use crate::services::overview::FEW_DAYS;
use crate::services::timestamp::seconds;

const DAY: i64 = 24 * 60 * 60;
/// Things that were only just made may still get what they need, in seconds.
const START: i64 = 10 * 60;
/// Renewing a certificate may take this long, in seconds.
const RENEWAL: i64 = 60 * 60;

/// Labels that only a single pod of a stateful set has.
const ONE_POD: [&str; 2] = ["statefulset.kubernetes.io/pod-name", "apps.kubernetes.io/pod-index"];

/// Something that hardly anybody notices, because no pod has a problem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// Whether something doesn’t work, or will soon stop to.
    pub is_failing: bool,
    pub namespace: String,
    pub name: String,
    /// As `kubectl` takes it, such as `service/web`. `None` if it is about the user’s own login.
    pub object: Option<String>,
    pub text: String,
}

impl Finding {
    fn place(&self, context: &str) -> Place {
        Place { context: context.into(), namespace: self.namespace.clone() }
    }

    /// What shows more about it, and what to call that.
    pub fn show_command(&self, context: &str) -> (&'static str, String) {
        match &self.object {
            Some(object) => ("Describe", self.place(context).describe(object)),
            None => ("Show login", show_login(context)),
        }
    }

    /// The command that runs it once, if it is a cron job.
    pub fn run_command(&self, context: &str) -> Option<String> {
        self.object.as_ref()?.starts_with("cronjob/").then(|| self.place(context).run_now(&self.name, now()))
    }

    /// What an agent has to know to look into it.
    pub fn message(&self, context: &str) -> String {
        let Self { object, namespace, text, .. } = self;
        match object {
            Some(object) => format!("About {object} in the namespace {namespace} of the cluster {context}: {text}\n"),
            None => format!(
                "About my client certificate in the kubeconfig for the cluster {context}: {text} Find out how I get a new one, without reading or showing private keys.\n"
            ),
        }
    }
}

/// The labels of pods that aren’t running, by namespace, where that is meant or a problem of its own.
pub(super) type Resting = Vec<(String, BTreeMap<String, String>)>;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Service {
    metadata: Metadata,
    spec: ServiceSpec,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ServiceSpec {
    selector: Option<BTreeMap<String, String>>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// Some of the addresses that a service leads to.
#[derive(Default, Deserialize)]
#[serde(default)]
struct EndpointSlice {
    metadata: Metadata,
    endpoints: Option<Vec<serde::de::IgnoredAny>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CronJob {
    metadata: Metadata,
    spec: CronJobSpec,
    status: CronJobStatus,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CronJobSpec {
    suspend: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CronJobStatus {
    active: Option<Vec<serde::de::IgnoredAny>>,
    last_schedule_time: Option<String>,
    last_successful_time: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Autoscaler {
    metadata: Metadata,
    spec: AutoscalerSpec,
    status: AutoscalerStatus,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AutoscalerSpec {
    max_replicas: u32,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AutoscalerStatus {
    conditions: Option<Vec<Condition>>,
}

/// How many pods have to stay when a node is emptied.
#[derive(Default, Deserialize)]
#[serde(default)]
struct DisruptionBudget {
    metadata: Metadata,
    spec: BudgetSpec,
    status: BudgetStatus,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct BudgetSpec {
    selector: Option<Selector>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct BudgetStatus {
    disruptions_allowed: u32,
    current_healthy: u32,
    expected_pods: u32,
}

/// Of cert-manager.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Certificate {
    metadata: Metadata,
    status: CertificateStatus,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CertificateStatus {
    conditions: Option<Vec<Condition>>,
    not_after: Option<String>,
    renewal_time: Option<String>,
}

/// What to ask for in a part of the address space, such as `/namespaces/shop`.
pub(super) fn requests(within: &str, limit: usize, has_certificates: bool) -> Vec<(&'static str, String)> {
    let mut requests = vec![
        ("services", format!("/api/v1{within}/services?limit={limit}")),
        ("endpointslices", format!("/apis/discovery.k8s.io/v1{within}/endpointslices?limit={limit}")),
        ("cronjobs", format!("/apis/batch/v1{within}/cronjobs?limit={limit}")),
        ("autoscalers", format!("/apis/autoscaling/v2{within}/horizontalpodautoscalers?limit={limit}")),
        ("budgets", format!("/apis/policy/v1{within}/poddisruptionbudgets?limit={limit}")),
    ];
    if has_certificates {
        requests.push(("certificates", format!("/apis/cert-manager.io/v1{within}/certificates?limit={limit}")));
    }
    requests
}

/// What fails first. Without knowing all that rest, services can’t be checked. The names of what couldn’t be read, or not all of it, come second.
pub(super) fn findings(parts: &Parts, resting: Option<&Resting>, now: i64) -> (Vec<Finding>, Vec<&'static str>) {
    let mut missing = Vec::new();
    let mut findings = services(parts, resting, now, &mut missing);
    let mut add = |found: Vec<Finding>| findings.extend(found);
    add(list(parts, "cronjobs", "cron jobs", &mut missing).iter().filter_map(|it| cron_job(it, now)).collect());
    add(list(parts, "autoscalers", "autoscalers", &mut missing).iter().filter_map(|it| autoscaler(it, now)).collect());
    add(list(parts, "budgets", "disruption budgets", &mut missing).iter().filter_map(budget).collect());
    if parts.has("certificates") {
        let certificates = list(parts, "certificates", "certificates", &mut missing);
        add(certificates.iter().filter_map(|it| certificate(it, now)).collect());
    }
    findings.sort_by(|a, b| (!a.is_failing, &a.namespace, &a.object).cmp(&(!b.is_failing, &b.namespace, &b.object)));
    (findings, missing)
}

fn list<T: for<'de> Deserialize<'de>>(
    parts: &Parts,
    name: &str,
    shown: &'static str,
    missing: &mut Vec<&'static str>,
) -> Vec<T> {
    let list = parts.answer(name).and_then(read::<List<T>>);
    if list.as_ref().map_or(true, |list| list.metadata.next.as_ref().is_some_and(|next| !next.is_empty())) {
        missing.push(shown);
    }
    list.ok().and_then(|list| list.items).unwrap_or_default()
}

fn finding(kind: &str, metadata: &Metadata, is_failing: bool, text: String) -> Option<Finding> {
    let (namespace, name) = place(metadata)?;
    Some(Finding { is_failing, namespace, object: Some(format!("{kind}/{name}")), name, text })
}

/// Services that lead nowhere. If their pods only aren’t ready, these have a problem of their own.
fn services(parts: &Parts, resting: Option<&Resting>, now: i64, missing: &mut Vec<&'static str>) -> Vec<Finding> {
    let Some(resting) = resting else {
        missing.push("services");
        return Vec::new();
    };
    let services: Vec<Service> = list(parts, "services", "services", missing);
    let known = missing.len();
    let slices: Vec<EndpointSlice> = list(parts, "endpointslices", "endpoints", missing);
    // With some of them missing, any service could be a good one.
    if missing.len() > known {
        return Vec::new();
    }
    let led: HashSet<_> = slices
        .iter()
        .filter(|slice| slice.endpoints.as_ref().is_some_and(|endpoints| !endpoints.is_empty()))
        .filter_map(|slice| {
            let labels = slice.metadata.labels.as_ref()?;
            Some((slice.metadata.namespace.as_deref()?, labels.get("kubernetes.io/service-name")?.as_str()))
        })
        .collect();
    let check = |service: &Service| {
        let selector = service.spec.selector.as_ref().filter(|selector| !selector.is_empty())?;
        let (namespace, name) = place(&service.metadata)?;
        let is_outside = service.spec.kind.as_deref() == Some("ExternalName");
        // How many pods there are decides which of these are there.
        let is_for_one = ONE_POD.iter().any(|label| selector.contains_key(*label));
        let is_meant = resting.iter().any(|(other, labels)| {
            *other == namespace && selector.iter().all(|(key, value)| labels.get(key) == Some(value))
        });
        if is_outside
            || is_for_one
            || is_meant
            || is_new(&service.metadata, now)
            || led.contains(&(&*namespace, &*name))
        {
            return None;
        }
        // Such as the one for the copies of a database that has none.
        let is_related = |other: &Service| {
            let is_led = place(&other.metadata)
                .is_some_and(|(space, name)| space == namespace && led.contains(&(&*space, &*name)));
            is_led && other.spec.selector.iter().flatten().any(|(key, value)| selector.get(key) == Some(value))
        };
        let is_failing = !services.iter().any(is_related);
        let selector = selector.iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>().join(", ");
        let text = clean(&format!("It leads nowhere: no running pod has {selector}."));
        finding("service", &service.metadata, is_failing, text)
    };
    services.iter().filter_map(check).collect()
}

fn is_new(metadata: &Metadata, now: i64) -> bool {
    is_recent(metadata.creation_timestamp.as_deref(), now)
}

fn is_recent(time: Option<&str>, now: i64) -> bool {
    time.and_then(seconds).is_some_and(|time| now.saturating_sub(time) < START)
}

fn cron_job(job: &CronJob, now: i64) -> Option<Finding> {
    let CronJobStatus { active, last_schedule_time, last_successful_time } = &job.status;
    let is_running = active.as_ref().is_some_and(|active| !active.is_empty());
    let last = seconds(last_schedule_time.as_deref()?)?;
    let successful = last_successful_time.as_deref().and_then(seconds);
    if is_running || job.spec.suspend == Some(true) || successful.is_some_and(|time| time >= last) {
        return None;
    }
    let text = match successful {
        Some(time) => format!("Its last run didn’t succeed. The last successful one ended {} ago.", span(now - time)),
        None => "No run has succeeded so far.".into(),
    };
    finding("cronjob", &job.metadata, true, text)
}

fn autoscaler(autoscaler: &Autoscaler, now: i64) -> Option<Finding> {
    let conditions = || autoscaler.status.conditions.iter().flatten();
    let has = |condition: &Condition, name: &str, status: &str| condition.name == name && condition.status == status;
    // It rests if its workload is meant to have no pods.
    let blind = conditions().find(|condition| {
        (has(condition, "ScalingActive", "False") || has(condition, "AbleToScale", "False"))
            && condition.reason.as_deref() != Some("ScalingDisabled")
            // While pods start, nothing is known about them yet.
            && !is_recent(condition.last_transition_time.as_deref(), now)
    });
    if let Some(condition) = blind {
        let message = condition.message.as_deref().or(condition.reason.as_deref()).unwrap_or_default();
        return finding("hpa", &autoscaler.metadata, true, clean(&format!("It can’t scale: {message}")));
    }
    let is_full = |condition: &Condition| {
        has(condition, "ScalingLimited", "True") && condition.reason.as_deref() == Some("TooManyReplicas")
    };
    let most = autoscaler.spec.max_replicas;
    let text = format!("It would like more pods than its maximum of {most}.");
    conditions().any(is_full).then(|| finding("hpa", &autoscaler.metadata, false, text))?
}

/// A budget that never lets a pod go, even when all are well.
fn budget(budget: &DisruptionBudget) -> Option<Finding> {
    let BudgetStatus { disruptions_allowed, current_healthy, expected_pods } = budget.status;
    if disruptions_allowed > 0
        || expected_pods == 0
        || current_healthy < expected_pods
        || budget.spec.selector.is_none()
    {
        return None;
    }
    let pods = if expected_pods == 1 { "its only pod has".into() } else { format!("all {expected_pods} pods have") };
    finding("pdb", &budget.metadata, false, format!("Nodes can’t be emptied, because {pods} to stay."))
}

fn certificate(certificate: &Certificate, now: i64) -> Option<Finding> {
    let CertificateStatus { conditions, not_after, renewal_time } = &certificate.status;
    let time = |time: &Option<String>| time.as_deref().and_then(seconds);
    let (end, renewal) = (time(not_after), time(renewal_time));
    let is_late = renewal.is_some_and(|time| time.saturating_add(RENEWAL) < now);
    let ready = conditions.iter().flatten().find(|condition| condition.name == "Ready");
    // It says nothing at all if cert-manager doesn’t run.
    let is_ready = ready.is_some_and(|condition| condition.status == "True");
    let ends = match end {
        Some(end) if end <= now => format!("{}.", expiry(end, now)),
        Some(end) if is_late => format!("{}, because it wasn’t renewed in time.", expiry(end, now)),
        Some(end) if end - now < FEW_DAYS * DAY && renewal.is_none_or(|time| time >= end) => {
            format!("{}, and no renewal is planned before.", expiry(end, now))
        }
        _ if !is_ready && !is_new(&certificate.metadata, now) => "It isn’t ready.".into(),
        _ => return None,
    };
    let message = ready.filter(|_| !is_ready).and_then(|condition| condition.message.as_deref()).unwrap_or_default();
    // Other systems have certificates too.
    finding("certificates.cert-manager.io", &certificate.metadata, true, clean(format!("{ends} {message}").trim_end()))
}

/// Such as `Expires in 5 days` or `Expired 2 days ago`.
pub(super) fn expiry(end: i64, now: i64) -> String {
    if end > now { format!("Expires in {}", span(end - now)) } else { format!("Expired {} ago", span(now - end)) }
}

fn span(seconds: i64) -> String {
    let (count, unit) = match seconds {
        DAY.. => (seconds / DAY, "day"),
        3600.. => (seconds / 3600, "hour"),
        _ => (seconds.max(60) / 60, "minute"),
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}
