use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::services::SshConnection;
use crate::services::kubectl::Environment;
use crate::services::overview::LIMITED;
use crate::services::plain_text::one_line;
use crate::services::shell_integration::quoted;
use crate::services::user_tool::{self, Failure, Problem, Question};

mod compose;
mod containers;
mod findings;
mod storage;

pub use compose::Comparison;
pub use containers::{Container, Port, Project, Usage};
pub use findings::{Finding, findings};
pub use storage::{Image, Kind, Space, Storage, Volume};

/// In the order in which Compose looks for them.
const COMPOSE_FILES: &str = "compose.yaml compose.yml docker-compose.yml docker-compose.yaml";
const LIMIT: usize = 16 * 1024 * 1024;
/// More are hardly read by anybody, and each has to be asked about.
const MAX_CONTAINERS: usize = 300;
/// Measuring takes about two seconds on its own.
const PATIENCE: Duration = Duration::from_secs(20);
/// For the files of one project, which can be on a drive that doesn’t answer.
const COMPOSE_PATIENCE: Duration = Duration::from_secs(10);
/// Docker adds up the size of every file for this.
const STORAGE_PATIENCE: Duration = Duration::from_secs(60);
pub(super) const TEXT_LENGTH: usize = 400;

/// The environment of a container often holds passwords, so only what is needed is asked for. Podman knows `.Id` only when
/// it stands alone.
const DETAILS: &str = concat!(
    r#"{"id":"{{.Id}}","image":{{json .Image}},"image_name":{{json .Config.Image}},"state":{{json .State}},"restarts":{{json .RestartCount}},"#,
    r#""ports":{{json .NetworkSettings.Ports}},"mounts":{{json .Mounts}},"policy":{{json .HostConfig.RestartPolicy}},"#,
    r#""log":{{json .HostConfig.LogConfig}},"is_removed":{{json .HostConfig.AutoRemove}},"#,
    r#""project":{{json (index .Config.Labels "com.docker.compose.project")}},"#,
    r#""files":{{json (index .Config.Labels "com.docker.compose.project.config_files")}},"#,
    r#""folder":{{json (index .Config.Labels "com.docker.compose.project.working_dir")}},"#,
    r#""variables":{{json (index .Config.Labels "com.docker.compose.project.environment_file")}},"#,
    r#""service":{{json (index .Config.Labels "com.docker.compose.service")}},"#,
    r#""settings":{{json (index .Config.Labels "com.docker.compose.config-hash")}},"#,
    r#""version":{{json (index .Config.Labels "com.docker.compose.version")}},"#,
    r#""is_extra":{{json (index .Config.Labels "com.docker.compose.oneoff")}}}"#
);

/// Takes Podman if only that answers, like the overview, but not in place of a Docker that the user has chosen. If neither
/// does, Docker tells why.
const CHOOSE: &str = r#"
if [ $# -gt 1 ] && [ -z "$DOCKER_HOST$DOCKER_CONTEXT" ] &&
  ! limited "$1" ps >/dev/null 2>&1 && limited "$2" ps >/dev/null 2>&1; then tool=$2; fi
"#;

/// Reads from Docker or Podman with the program of this Mac or a server, as in the user’s shell there. It never changes
/// anything.
#[derive(Clone, Default)]
pub struct Docker {
    pub connection: Option<Arc<SshConnection>>,
    pub environment: Environment,
    /// Stops what it is asked at the moment.
    pub is_cancelled: Arc<AtomicBool>,
}

/// What runs, without what takes long to find out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Containers {
    /// `docker` or `podman`.
    pub tool: String,
    /// Which Docker it is, if there are several.
    pub context: String,
    /// Whether it is on another computer than the shell, where the ports of the containers are too.
    pub is_elsewhere: bool,
    /// Those that belong together follow each other, and those with a problem come first.
    pub containers: Vec<Container>,
    pub images: Vec<Image>,
    pub is_cut: bool,
    /// The Compose file in the folder of the shell, if nothing of it is here yet.
    pub compose_file: Option<String>,
}

/// Whether an address such as `ssh://admin@web` is on another computer.
fn is_elsewhere(address: &str) -> bool {
    let (kind, rest) = address.split_once("://").unwrap_or(("tcp", address));
    if !["tcp", "ssh", "http", "https"].contains(&kind) {
        return false;
    }
    let host = rest.split('/').next().unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or_default();
    let host = match host.strip_prefix('[') {
        Some(host) => host.split(']').next(),
        None => host.split(':').next(),
    };
    let host = host.unwrap_or_default().to_lowercase();
    !(["", "localhost", "::1", "0.0.0.0"].contains(&&*host) || host.starts_with("127."))
}

impl Docker {
    /// Lists containers and images. Blocks until done.
    pub fn look(&self) -> Result<Containers, Problem> {
        let script = format!(
            "list=$(\"$tool\" ps -a --no-trunc --format '{{{{.ID}}}}\t{{{{.Names}}}}\t{{{{.Image}}}}\t{{{{.Status}}}}') || return 1\n\
             printf '%s\\n%s\\n%s\\n\\002\\n%s\\n\\002\\n' \"${{tool##*/}}\" \"$(\"$tool\" context show 2>/dev/null)\" \
             \"$(\"$tool\" context inspect --format '{{{{.Endpoints.docker.Host}}}}' 2>/dev/null)\" \"$list\"\n\
             ids=$(printf '%s\\n' \"$list\" | head -n {MAX_CONTAINERS} | cut -f 1)\n\
             [ -z \"$ids\" ] || \"$tool\" container inspect --format '{DETAILS}' $ids 2>/dev/null\n\
             printf '\\002\\n'\n\
             \"$tool\" images --no-trunc --format '{}' 2>/dev/null\n\
             printf '\\002\\n'\n\
             cd -- {} 2>/dev/null && for name in {COMPOSE_FILES}; do\n\
             [ -f \"$name\" ] && printf '%s\\n%s\\n%s\\n' \"$name\" \"$PWD/$name\" \"$(pwd -P)/$name\" && break\n\
             done; return 0",
            storage::IMAGE,
            quoted(self.environment.directory.as_deref().unwrap_or("/")),
        );
        let output = self.ask(&script, PATIENCE)?;
        let mut parts = output.split("\u{2}\n");
        let mut part = || parts.next().unwrap_or_default();
        let (start, list, details, images, compose) = (part(), part(), part(), part(), part());
        let mut start = start.lines().map(|line| one_line(line, TEXT_LENGTH));
        let tool = start.next().filter(|tool| tool == "podman").unwrap_or_else(|| "docker".into());
        let images = storage::images(images);
        let containers = containers::containers(&tool, list, details);
        // Its path can lead through a link.
        let mut compose = compose.lines();
        let compose_file = compose.next().map(|name| one_line(name, TEXT_LENGTH));
        let is_known = containers.iter().flat_map(|container| &container.project).any(|project| {
            let mut paths = compose.clone();
            paths.any(|path| project.starts_with_file(path))
        });
        let context = start.next().unwrap_or_default();
        // Older versions and Podman don’t tell.
        let address = start.next().filter(|address| address.contains("://"));
        let is_elsewhere = match address {
            Some(address) => is_elsewhere(&address),
            None => tool == "docker" && is_elsewhere(self.environment.docker_host.as_deref().unwrap_or_default()),
        };
        Ok(Containers {
            context,
            is_elsewhere,
            containers,
            compose_file: compose_file.filter(|_| !is_known),
            is_cut: list.lines().count() > MAX_CONTAINERS,
            images,
            tool,
        })
    }

    /// What the running containers use, by their id. Takes about two seconds.
    pub fn usage(&self) -> HashMap<String, Usage> {
        let script =
            r#""$tool" stats --no-stream --no-trunc --format '{{.ID}}	{{.CPUPerc}}	{{.MemUsage}}	{{.MemPerc}}'"#;
        // Without it, everything else is still worth showing.
        self.ask(script, PATIENCE).map(|output| containers::usage(&output)).unwrap_or_default()
    }

    /// How the containers differ from their Compose files. Only the files are read for it.
    pub fn compare(&self, found: &Containers) -> Comparison {
        let mut comparison = Comparison::default();
        for project in compose::projects(found) {
            // One whose files can’t be read says nothing about the others.
            if let Ok(output) = self.ask(&compose::script(project), COMPOSE_PATIENCE) {
                comparison.add(found, project, &output);
            }
        }
        comparison
    }

    /// What takes up space. It can take long.
    pub fn storage(&self) -> Result<Storage, Problem> {
        let output = self.ask(storage::SCRIPT, STORAGE_PATIENCE)?;
        Ok(storage::storage(&output))
    }

    fn ask(&self, script: &str, time: Duration) -> Result<String, Problem> {
        let question = Question {
            connection: self.connection.as_deref(),
            folder: "/",
            programs: &["docker", "podman"],
            script: &format!("{}{LIMITED}{CHOOSE}{script}", self.environment.docker_script()),
            limit: LIMIT,
            time,
            is_cancelled: &self.is_cancelled,
        };
        let output = question.ask(|_| false).map_err(|failure| self.problem(failure))?;
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    fn problem(&self, failure: Failure) -> Problem {
        let is_local = self.connection.is_none();
        let text = match failure {
            Failure::Missing => {
                let detail = match is_local {
                    true => "Neither docker nor podman was found on this Mac.",
                    false => "Neither docker nor podman was found on this server.",
                };
                return Problem::new("Docker isn’t installed", detail, None);
            }
            Failure::Other(error) => return Problem::new("Docker doesn’t answer", error.to_string(), None),
            Failure::Said { text, .. } => text,
        };
        let lower = text.to_lowercase();
        if lower.contains("permission denied") {
            let detail = "This user may not use Docker here. Only administrators and members of the group “docker” may. \
                          Being in that group is as good as being an administrator.";
            return Problem::new("Docker doesn’t let this user in", detail, Some("sudo docker ps".into()));
        }
        // It says this in several ways, and all of them name the daemon or its socket.
        if ["cannot connect", "failed to connect", "is the docker daemon running", "connection refused"]
            .iter()
            .any(|sign| lower.contains(sign))
        {
            let is_elsewhere = [&self.environment.docker_host, &self.environment.docker_context]
                .iter()
                .any(|value| value.as_deref().is_some_and(|value| !value.is_empty()));
            let command = match is_local {
                _ if is_elsewhere => None,
                true => Some("open -a Docker"),
                false => Some("sudo systemctl start docker"),
            };
            return Problem::new("Docker isn’t running", user_tool::message(&text), command.map(String::from));
        }
        Problem::new("Docker doesn’t answer", user_tool::message(&text), None)
    }
}
