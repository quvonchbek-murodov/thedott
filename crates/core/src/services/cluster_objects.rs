//! The parts of what Kubernetes answers that are read here. Go writes `null` for empty lists, so most are optional.

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct List<T> {
    #[serde(default)]
    pub metadata: ListMetadata,
    pub items: Option<Vec<T>>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ListMetadata {
    /// Where the next page starts.
    #[serde(rename = "continue")]
    pub next: Option<String>,
    pub remaining_item_count: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Metadata {
    pub name: String,
    pub namespace: Option<String>,
    pub creation_timestamp: Option<String>,
    /// When it should be gone.
    pub deletion_timestamp: Option<String>,
    pub labels: Option<HashMap<String, String>>,
    pub annotations: Option<HashMap<String, String>>,
    pub owner_references: Option<Vec<Owner>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Owner {
    pub kind: String,
    pub name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Named {
    pub metadata: Metadata,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Condition {
    #[serde(rename = "type")]
    pub name: String,
    pub status: String,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub last_transition_time: Option<String>,
    /// Only for deployments.
    pub last_update_time: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct PodObject {
    pub metadata: Metadata,
    pub spec: PodSpec,
    pub status: PodStatus,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct PodSpec {
    #[serde(rename = "nodeName")]
    pub node_name: Option<String>,
    pub containers: Option<Vec<ContainerSpec>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct ContainerSpec {
    pub name: String,
    pub image: Option<String>,
    pub resources: Option<Resources>,
    pub ports: Option<Vec<Port>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Resources {
    pub limits: Option<Amounts>,
}

/// Amounts as Kubernetes writes them, such as `250m` and `512Mi`.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Amounts {
    pub cpu: Option<String>,
    pub memory: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct PodMetrics {
    pub metadata: Metadata,
    pub containers: Option<Vec<ContainerMetrics>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct ContainerMetrics {
    pub name: String,
    pub usage: Amounts,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Port {
    pub container_port: u16,
    pub protocol: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct PodStatus {
    pub phase: Option<String>,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub conditions: Option<Vec<Condition>>,
    pub container_statuses: Option<Vec<ContainerStatus>>,
    pub init_container_statuses: Option<Vec<ContainerStatus>>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ContainerStatus {
    pub name: String,
    pub ready: bool,
    pub restart_count: u32,
    pub state: Option<ContainerState>,
    pub last_state: Option<ContainerState>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct ContainerState {
    pub waiting: Option<Waiting>,
    pub running: Option<Running>,
    pub terminated: Option<Terminated>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Waiting {
    pub reason: Option<String>,
    pub message: Option<String>,
}

#[derive(Default, Deserialize)]
pub(super) struct Running {}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Terminated {
    pub reason: Option<String>,
    pub message: Option<String>,
    pub exit_code: i32,
    pub finished_at: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct WorkloadObject {
    pub metadata: Metadata,
    pub spec: WorkloadSpec,
    pub status: WorkloadStatus,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct WorkloadSpec {
    pub replicas: Option<u32>,
    pub selector: Option<Selector>,
    pub template: Option<Template>,
}

/// What the pods of a workload are made from.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Template {
    pub metadata: TemplateMetadata,
    pub spec: PodSpec,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct TemplateMetadata {
    pub labels: Option<BTreeMap<String, String>>,
}

/// Which pods belong to a workload.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Selector {
    pub match_labels: Option<BTreeMap<String, String>>,
    pub match_expressions: Option<Vec<serde::de::IgnoredAny>>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct WorkloadStatus {
    pub ready_replicas: Option<u32>,
    /// These two are for daemon sets.
    pub desired_number_scheduled: Option<u32>,
    pub number_ready: Option<u32>,
    pub conditions: Option<Vec<Condition>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct NodeObject {
    pub metadata: Metadata,
    pub spec: NodeSpec,
    pub status: NodeStatus,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct NodeSpec {
    pub unschedulable: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct NodeStatus {
    pub conditions: Option<Vec<Condition>>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct EventObject {
    pub metadata: Metadata,
    pub involved_object: InvolvedObject,
    #[serde(rename = "type")]
    pub level: Option<String>,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub count: Option<u32>,
    pub last_timestamp: Option<String>,
    /// Newer programs only set this one and the series.
    pub event_time: Option<String>,
    pub series: Option<Series>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct InvolvedObject {
    pub kind: Option<String>,
    pub name: Option<String>,
    pub namespace: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Series {
    pub count: Option<u32>,
    pub last_observed_time: Option<String>,
}
