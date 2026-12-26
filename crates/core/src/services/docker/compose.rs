use std::collections::{HashMap, HashSet};

use super::Containers;
use super::containers::Project;
use crate::services::shell_integration::quoted;

/// More would take long, and hardly anybody has as many on one computer.
const MOST_PROJECTS: usize = 20;
/// Older ones may not know the sign for all profiles, and would leave out services that are only started on demand.
const KNOWS_ALL_PROFILES: (u32, u32) = (2, 24);
/// Compose puts the files with variables into the settings before it makes a container. It only counts them if it gets its
/// own output again. Files from the internet aren’t loaded for this.
const START: &str = r#"
COMPOSE_PROFILES='*' COMPOSE_EXPERIMENTAL_GIT_REMOTE=false COMPOSE_EXPERIMENTAL_OCI_REMOTE=false
export COMPOSE_PROFILES COMPOSE_EXPERIMENTAL_GIT_REMOTE COMPOSE_EXPERIMENTAL_OCI_REMOTE
"$tool" compose version --short 2>/dev/null || return 0
compare() {
  name=$1 folder=$2; shift 2
  printf '\002\n'
  settings=$("$tool" compose "$@" config 2>/dev/null) || return 0
  "$tool" compose "$@" config -q 2>&1 | grep -q 'variable is not set' && echo '?'
  printf '%s\n' "$settings" | awk '{ place = match($0, /[^ ]/) } /^  [^ ].*:$/ { service = $1; sub(/:$/, "", service) }
    inside && place <= outer { inside = 0 } /^ *environment:$/ { inside = 1; outer = place }
    inside && /: null$/ { print "? " service }'
  printf '%s\n' "$settings" | "$tool" compose -p "$name" --project-directory "$folder" -f - config --hash '*' 2>/dev/null
}
"#;

/// The service that Compose has started a container for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub(super) name: String,
    /// The checksum of its settings at that time, and the Compose that made it.
    pub(super) settings: String,
    pub(super) version: String,
}

/// How containers differ from their Compose files, by the ids of the containers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Comparison {
    /// The file has other settings for them now.
    pub(super) changed: HashSet<String>,
    /// Their service isn’t in the file any more.
    pub(super) left_over: HashSet<String>,
}

/// The projects whose files can be found, without Podman, which has its own Compose.
pub(super) fn projects(found: &Containers) -> Vec<&Project> {
    let mut projects: Vec<&Project> = Vec::new();
    for project in found.containers.iter().filter_map(|container| container.project.as_ref()) {
        if found.tool == "docker" && project.has_files() && !projects.contains(&project) {
            projects.push(project);
        }
    }
    projects.truncate(MOST_PROJECTS);
    projects
}

pub(super) fn script(projects: &[&Project]) -> String {
    let mut script = String::from(START);
    for project in projects {
        script += &format!("compare {} {} {}\n", quoted(&project.name), quoted(project.folder()), project.options());
    }
    script + "return 0"
}

pub(super) fn comparison(found: &Containers, projects: &[&Project], output: &str) -> Comparison {
    let mut parts = output.split("\u{2}\n");
    let version = parts.next().map(short_version).unwrap_or_default();
    let mut numbers = version.split('.').map(|number| number.parse().unwrap_or(0));
    let lists_all = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0)) >= KNOWS_ALL_PROFILES;
    let mut comparison = Comparison::default();
    for (project, part) in projects.iter().zip(parts) {
        let services: HashMap<_, _> =
            part.lines().filter_map(|line| line.split_once(' ')).filter(|(name, _)| *name != "?").collect();
        // Variables that were only set in the shell of the user change the settings too. They are told by the service, or
        // for all of them.
        let is_uncertain = |name: &str| {
            part.lines().any(|line| line == "?" || line.strip_prefix("? ").is_some_and(|other| other == name))
        };
        if services.is_empty() {
            continue;
        }
        for container in found.containers.iter().filter(|container| container.project.as_ref() == Some(project)) {
            let Some(service) = container.service.as_ref().filter(|_| container.is_up()) else { continue };
            match services.get(service.name.as_str()) {
                None if lists_all => {
                    comparison.left_over.insert(container.id.clone());
                }
                // Another version may write the same settings down differently.
                Some(settings)
                    if !is_uncertain(&service.name)
                        && short_version(&service.version) == version
                        && **settings != service.settings =>
                {
                    comparison.changed.insert(container.id.clone());
                }
                _ => {}
            }
        }
    }
    comparison
}

/// Without what a packager has added.
fn short_version(version: &str) -> &str {
    version.trim().trim_start_matches('v').split(['-', '+', '~']).next().unwrap_or_default()
}
