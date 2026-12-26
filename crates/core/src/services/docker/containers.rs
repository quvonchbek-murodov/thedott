use std::collections::HashMap;
use std::ops::Deref;

use serde::Deserialize;

use super::TEXT_LENGTH;
use super::compose::Service;
use super::storage::{Image, bytes};
use crate::models::file_item::{join, parent};
use crate::services::ci_log::without_codes;
use crate::services::overview::{self, ContainerState};
use crate::services::plain_text::one_line;
use crate::services::shell_integration::quoted;

const NEAR_LIMIT: f32 = 0.9;

/// A container with everything that is known about it. What it has in common with those of the overview comes from there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Container {
    pub id: String,
    pub basics: overview::Container,
    /// The checksum of the image it was made from.
    pub image_id: String,
    pub project: Option<Project>,
    /// `None` for one that was started for a single command.
    pub service: Option<Service>,
    pub ports: Vec<Port>,
    /// The names of the volumes it uses.
    pub volumes: Vec<String>,
    pub restarts: u32,
    pub was_out_of_memory: bool,
    /// What the last check of its health said, if it has failed.
    pub failed_check: Option<String>,
    /// Whether Docker starts it again after a restart of the computer.
    pub comes_back: bool,
    /// Whether it is deleted once it ends.
    pub is_temporary: bool,
    /// Whether nothing limits the size of its log.
    pub has_endless_log: bool,
}

impl Deref for Container {
    type Target = overview::Container;

    fn deref(&self) -> &overview::Container {
        &self.basics
    }
}

impl Container {
    pub fn command(&self, action: &str) -> String {
        format!("{} {action} {}", self.tool, quoted(&self.name))
    }

    pub fn uses(&self, image: &Image) -> bool {
        checksum(&self.image_id) == checksum(&image.id)
    }
}

/// What `docker compose` has started together.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Project {
    pub name: String,
    files: Vec<String>,
    /// Where its paths begin, and its files with variables, if they aren’t the usual ones.
    folder: Option<String>,
    variables: Vec<String>,
}

impl Project {
    /// Without its files, Compose would take those of the folder that the shell is in.
    pub fn command(&self, tool: &str, action: &str) -> String {
        format!("{tool} compose {} {action}", self.options())
    }

    /// Where its paths begin.
    pub(super) fn folder(&self) -> &str {
        self.folder.as_deref().or(self.files.first().map(|file| parent(file))).unwrap_or("/")
    }

    /// The files with variables that Compose reads.
    pub(super) fn variables(&self) -> Vec<String> {
        if self.variables.is_empty() { vec![join(self.folder(), ".env")] } else { self.variables.clone() }
    }

    pub(super) fn options(&self) -> String {
        let usual = self.files.first().map(|file| parent(file));
        let folder = Some(self.folder()).filter(|folder| usual.is_some_and(|usual| usual != *folder));
        let folder = folder.map(|folder| format!(" --project-directory {}", quoted(folder))).unwrap_or_default();
        let variables = self.variables.iter().map(|file| format!(" --env-file {}", quoted(file)));
        let files = self.files.iter().map(|file| format!(" -f {}", quoted(file)));
        format!("-p {}{folder}{}", quoted(&self.name), variables.chain(files).collect::<String>())
    }

    pub(super) fn starts_with_file(&self, path: &str) -> bool {
        self.files.first().is_some_and(|file| file == path)
    }

    /// Whether Compose can make its containers anew.
    pub fn has_files(&self) -> bool {
        !self.files.is_empty()
    }
}

/// A port of the computer that leads into a container.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Port {
    pub number: u16,
    pub inside: u16,
    pub is_tcp: bool,
    /// Whether other computers can reach it.
    pub is_open: bool,
}

/// What usually asks for no password, or is attacked all day.
const DATABASES: [(u16, &str); 13] = [
    (1433, "SQL Server"),
    (2375, "Docker"),
    (2379, "etcd"),
    (3306, "MySQL"),
    (5432, "PostgreSQL"),
    (5672, "RabbitMQ"),
    (5984, "CouchDB"),
    (6379, "Redis"),
    (8123, "ClickHouse"),
    (9042, "Cassandra"),
    (9200, "Elasticsearch"),
    (11211, "Memcached"),
    (27017, "MongoDB"),
];

impl Port {
    /// What usually listens there inside, if it is nothing for other computers.
    pub(super) fn private_program(&self) -> Option<&'static str> {
        DATABASES.iter().find(|(number, _)| *number == self.inside).map(|(_, program)| *program)
    }

    pub fn is_database(&self) -> bool {
        self.private_program().is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Usage {
    /// In percent of one processor. `None` if it isn’t known yet.
    pub processor: Option<f32>,
    pub memory: u64,
    /// How much of the memory it may use, from 0 to 1.
    pub part_of_limit: f32,
}

impl Usage {
    pub fn is_near_limit(&self) -> bool {
        self.part_of_limit >= NEAR_LIMIT
    }
}

/// Podman leaves out the kind of the checksum.
fn checksum(id: &str) -> &str {
    id.trim_start_matches("sha256:")
}

#[derive(Deserialize)]
struct Details {
    id: String,
    image: Option<String>,
    image_name: Option<String>,
    state: Option<State>,
    restarts: Option<u32>,
    ports: Option<HashMap<String, Option<Vec<Binding>>>>,
    mounts: Option<Vec<Mount>>,
    policy: Option<Named>,
    log: Option<Log>,
    is_removed: Option<bool>,
    project: Option<String>,
    files: Option<String>,
    folder: Option<String>,
    variables: Option<String>,
    service: Option<String>,
    settings: Option<String>,
    version: Option<String>,
    is_extra: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct State {
    #[serde(rename = "OOMKilled")]
    was_out_of_memory: Option<bool>,
    /// Older versions of Podman have another name for it.
    #[serde(alias = "Healthcheck")]
    health: Option<Health>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Health {
    status: Option<String>,
    log: Option<Vec<HealthCheck>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct HealthCheck {
    output: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Binding {
    host_ip: Option<String>,
    host_port: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Mount {
    #[serde(rename = "Type")]
    kind: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Named {
    #[serde(rename = "Name")]
    name: Option<String>,
}

#[derive(Deserialize)]
struct Log {
    #[serde(rename = "Type")]
    kind: Option<String>,
    #[serde(rename = "Config")]
    options: Option<HashMap<String, String>>,
}

pub(super) fn containers(tool: &str, list: &str, details: &str) -> Vec<Container> {
    // One that can’t be understood is shown with what the list says.
    let mut details: HashMap<_, _> = details
        .lines()
        .filter_map(|line| serde_json::from_str::<Details>(line).ok())
        .map(|details| (details.id.clone(), details))
        .collect();
    let mut containers: Vec<_> = list.lines().filter_map(|line| container(tool, line, &mut details)).collect();
    // A project is as bad as its worst container.
    let mut worst: HashMap<Option<String>, ContainerState> = HashMap::new();
    for container in &containers {
        let state = container.state();
        let worst = worst.entry(name(container)).or_insert(state);
        *worst = state.min(*worst);
    }
    containers.sort_by_cached_key(|container| {
        let project = name(container);
        (worst.get(&project).copied(), project.is_none(), project, container.state(), container.name.clone())
    });
    containers
}

fn name(container: &Container) -> Option<String> {
    container.project.as_ref().map(|project| project.name.clone())
}

fn container(tool: &str, line: &str, details: &mut HashMap<String, Details>) -> Option<Container> {
    let mut fields = line.split('\t').map(|field| one_line(field, TEXT_LENGTH));
    let (id, name, image, status) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
    // Podman can have several names here.
    let name = name.split(',').next().filter(|name| !name.is_empty())?.to_string();
    let details = details.remove(&id);
    let image_id = details.as_ref().and_then(|details| details.image.clone()).unwrap_or_default();
    // Once its name belongs to a newer one, the list only has the checksum.
    let known_name = details.as_ref().and_then(|details| details.image_name.as_deref());
    let image = match known_name.filter(|name| !name.is_empty() && checksum(&image) == checksum(&image_id)) {
        Some(name) => one_line(name, TEXT_LENGTH),
        None => image,
    };
    let state = details.as_ref().and_then(|details| details.state.as_ref());
    let health =
        state.and_then(|state| state.health.as_ref()).filter(|health| health.status.as_deref() == Some("unhealthy"));
    let last_check = health.and_then(|health| health.log.as_ref()?.last()?.output.as_deref());
    let mounts = details.iter().flat_map(|details| details.mounts.iter().flatten());
    let volumes = mounts.filter(|mount| mount.kind.as_deref() == Some("volume")).filter_map(|mount| mount.name.clone());
    let log = details.as_ref().and_then(|details| details.log.as_ref());
    let policy = details.as_ref().and_then(|details| details.policy.as_ref()?.name.as_deref());
    Some(Container {
        volumes: volumes.collect(),
        was_out_of_memory: state.and_then(|state| state.was_out_of_memory).unwrap_or(false),
        failed_check: health.map(|_| one_line(&without_codes(last_check.unwrap_or_default()), TEXT_LENGTH)),
        image_id,
        project: details.as_ref().and_then(project),
        service: details.as_ref().and_then(service),
        ports: details.as_ref().map(ports).unwrap_or_default(),
        restarts: details.as_ref().and_then(|details| details.restarts).unwrap_or(0),
        // Without details, nothing is claimed.
        comes_back: policy.is_none_or(|policy| !["", "no", "on-failure"].contains(&policy)),
        is_temporary: details.as_ref().and_then(|details| details.is_removed).unwrap_or(false),
        has_endless_log: log.is_some_and(|log| {
            let has_limit = log.options.as_ref().is_some_and(|options| options.contains_key("max-size"));
            log.kind.as_deref() == Some("json-file") && !has_limit
        }),
        id,
        basics: overview::Container { tool: tool.into(), name, image, status },
    })
}

fn project(details: &Details) -> Option<Project> {
    let name = details.project.as_deref().filter(|name| !name.is_empty())?;
    // Others start in a folder that isn’t known here, or came through a pipe.
    let is_whole = |path: &str| path.starts_with('/') && !path.contains(char::is_control);
    let list = |paths: &Option<String>| -> Vec<String> {
        let paths = paths.as_deref().unwrap_or_default().split(',').filter(|path| !path.is_empty());
        paths.map(String::from).collect()
    };
    let (mut files, variables) = (list(&details.files), list(&details.variables));
    if !files.iter().chain(&variables).all(|path| is_whole(path)) {
        files.clear();
    }
    let folder = details.folder.clone().filter(|folder| is_whole(folder));
    Some(Project {
        name: one_line(name, TEXT_LENGTH),
        variables: if files.is_empty() { Vec::new() } else { variables },
        files,
        folder,
    })
}

fn service(details: &Details) -> Option<Service> {
    let is_extra = details.is_extra.as_deref().is_some_and(|text| text.eq_ignore_ascii_case("true"));
    Some(Service {
        name: details.service.clone().filter(|name| !name.is_empty() && !is_extra)?,
        settings: details.settings.clone()?,
        version: details.version.clone().unwrap_or_default(),
    })
}

fn ports(details: &Details) -> Vec<Port> {
    let mut ports: Vec<Port> = Vec::new();
    for (inside, bindings) in details.ports.iter().flatten() {
        let (number, protocol) = inside.split_once('/').unwrap_or((inside, "tcp"));
        let Ok(inside) = number.parse() else { continue };
        for binding in bindings.iter().flatten() {
            let Some(number) = binding.host_port.as_deref().and_then(|port| port.parse().ok()) else { continue };
            let address = binding.host_ip.as_deref().unwrap_or_default();
            let is_open = !(address.starts_with("127.") || address == "::1");
            // The same port is listed for both kinds of addresses.
            match ports.iter_mut().find(|port| port.number == number && port.is_tcp == (protocol == "tcp")) {
                Some(port) => port.is_open |= is_open,
                None => ports.push(Port { number, inside, is_tcp: protocol == "tcp", is_open }),
            }
        }
    }
    ports.sort();
    ports
}

pub(super) fn usage(output: &str) -> HashMap<String, Usage> {
    let percent = |text: &str| text.trim().strip_suffix('%')?.parse::<f32>().ok();
    let usage = output.lines().filter_map(|line| {
        let mut fields = line.split('\t');
        let (id, processor, memory, part) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
        let memory = bytes(memory.split('/').next()?)?;
        let part_of_limit = percent(part).unwrap_or(0.0) / 100.0;
        Some((id.to_string(), Usage { processor: percent(processor), memory, part_of_limit }))
    });
    usage.collect()
}
