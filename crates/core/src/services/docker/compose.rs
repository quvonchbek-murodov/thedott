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
  settings=$("$tool" compose "$@" config 2>/dev/null) || return 0
  # A variable that isn’t in the files with variables could have had any value in the user’s shell. The others could too,
  # but rarely have.
  if raw=$("$tool" compose "$@" config --no-interpolate 2>/dev/null); then
    printf '%s\n' "$raw" | awk '/^[^ ]/ { inside = /^services:/ } inside && /^  [^ ].*:$/ { service = $1; sub(/:$/, "", service) }
      inside { gsub(/\$\$/, ""); while (match($0, /\$\{?[A-Za-z_][A-Za-z0-9_]*/)) {
        name = substr($0, RSTART, RLENGTH); gsub(/[${]/, "", name); print service, name; $0 = substr($0, RSTART + RLENGTH) } }' |
      sort -u | while read -r service variable; do
        variables | grep -q "^[[:space:]]*\(export[[:space:]][[:space:]]*\)\{0,1\}$variable[[:space:]]*=" && echo "~ $service" || echo "? $service"
      done
  else echo '?'; fi
  printf '%s\n' "$settings" | awk '{ place = match($0, /[^ ]/) } /^  [^ ].*:$/ { service = $1; sub(/:$/, "", service) }
    inside && place && place <= outer { inside = 0 } /^ *environment:$/ { inside = 1; outer = place }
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
    /// The same, unless a variable had another value in the shell that started them.
    pub(super) perhaps_changed: HashSet<String>,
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

pub(super) fn script(project: &Project) -> String {
    let (name, folder) = (quoted(&project.name), quoted(project.folder()));
    let variables: String = project.variables().iter().map(|file| format!(" {}", quoted(file))).collect();
    format!(
        "{START}variables() {{ cat --{variables} 2>/dev/null; }}\ncompare {name} {folder} {}\nreturn 0",
        project.options()
    )
}

impl Comparison {
    /// Adds what the script has printed about a project.
    pub(super) fn add(&mut self, found: &Containers, project: &Project, output: &str) {
        let (version, output) = output.split_once('\n').unwrap_or_default();
        let version = short_version(version);
        let mut numbers = version.split('.').map(|number| number.parse().unwrap_or(0));
        let lists_all = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0)) >= KNOWS_ALL_PROFILES;
        let services: HashMap<_, _> = output
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(name, _)| !["?", "~"].contains(name))
            .collect();
        if services.is_empty() {
            return;
        }
        // Told for one service, or for all of them.
        let is_uncertain = |name: &str| {
            output.lines().any(|line| line == "?" || line.strip_prefix("? ").is_some_and(|other| other == name))
        };
        for container in found.containers.iter().filter(|container| container.project.as_ref() == Some(project)) {
            let Some(service) = container.service.as_ref().filter(|_| container.is_up()) else { continue };
            match services.get(service.name.as_str()) {
                None if lists_all => {
                    self.left_over.insert(container.id.clone());
                }
                // Another version may write the same settings down differently.
                Some(settings)
                    if !is_uncertain(&service.name)
                        && short_version(&service.version) == version
                        && **settings != service.settings =>
                {
                    let has_variable = output.lines().any(|line| line.strip_prefix("~ ") == Some(&service.name));
                    let changed = if has_variable { &mut self.perhaps_changed } else { &mut self.changed };
                    changed.insert(container.id.clone());
                }
                _ => {}
            }
        }
    }
}

/// Without what a packager has added.
fn short_version(version: &str) -> &str {
    version.trim().trim_start_matches('v').split(['-', '+', '~']).next().unwrap_or_default()
}
