use super::{Comparison, Container, Containers, Project, compose};
use crate::services::overview::ContainerState;
use crate::services::shell_integration::quoted;

/// From here on it isn’t only the start of what it depends on that took longer.
const MANY_RESTARTS: u32 = 5;
/// More names would only make the text longer.
const MOST_NAMES: usize = 4;
/// Something that nobody notices until it hurts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub text: String,
    pub is_urgent: bool,
    /// What helps, with the label for its button.
    pub command: Option<(&'static str, String)>,
}

/// What is easily missed. On a server, that also is what only matters there.
pub fn findings(found: &Containers, comparison: &Comparison, is_server: bool) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut add = |is_urgent, text, command| findings.push(Finding { text, is_urgent, command });
    for container in &found.containers {
        let name = &container.name;
        let is_running = container.is_up();
        if container.was_out_of_memory {
            add(true, format!("{name} was ended because it had no memory left."), None);
        }
        if let Some(said) = &container.failed_check {
            let said = if said.is_empty() { ".".into() } else { format!(": {said}") };
            add(true, format!("{name} fails its health check{said}"), None);
        }
        if container.restarts >= MANY_RESTARTS {
            let log = ("Log", container.log_command());
            add(!is_running, format!("{name} was started again {} times.", container.restarts), Some(log));
        }
        for port in container.ports.iter().filter(|port| is_server && is_running && port.is_open && port.is_tcp) {
            if let Some(program) = port.private_program() {
                // Podman without administrator rights opens its ports like any other program.
                let firewall = if found.tool == "podman" { "" } else { " The firewall ufw doesn’t stop them." };
                let text = format!(
                    "Other computers may reach {program} in {name} on port {}.{firewall} \
                     Publish it as 127.0.0.1:{}:{} if only this server needs it.",
                    port.number, port.number, port.inside
                );
                add(true, text, None);
            }
        }
        if let Some(image) = newer_image(container, found).filter(|_| is_running) {
            let command = container.project.as_ref().filter(|project| project.has_files());
            let command = command.map(|project| ("Start anew", start_anew(&found.tool, project, &[container])));
            add(false, format!("{name} still runs an older {image} than the one that is here."), command);
        }
    }
    for project in compose::projects(found) {
        let own = || found.containers.iter().filter(|container| container.project.as_ref() == Some(project));
        let changed: Vec<_> = own().filter(|container| comparison.changed.contains(&container.id)).collect();
        if !changed.is_empty() {
            let text = format!("The Compose file has other settings now than {} runs with.", names(&changed));
            add(false, text, Some(("Start anew", start_anew(&found.tool, project, &changed))));
        }
        let changed: Vec<_> = own().filter(|container| comparison.perhaps_changed.contains(&container.id)).collect();
        if !changed.is_empty() {
            // Starting them anew could bring back an old version.
            let text = format!(
                "The Compose file or its variables have other settings now than {} runs with, unless a variable was set \
                 only for that start.",
                names(&changed)
            );
            add(false, text, None);
        }
        let left: Vec<_> = own().filter(|container| comparison.left_over.contains(&container.id)).collect();
        if !left.is_empty() {
            let quoted: Vec<_> = left.iter().map(|container| quoted(&container.name)).collect();
            let text = format!("Still running, but no longer in the Compose file: {}.", names(&left));
            add(false, text, Some(("Stop", format!("{} stop {}", found.tool, quoted.join(" ")))));
        }
    }
    if is_server {
        let running = || found.containers.iter().filter(|container| container.state() == ContainerState::Running);
        let lost: Vec<_> = running().filter(|container| !container.comes_back && !container.is_temporary).collect();
        // Podman leaves this to systemd, which isn’t told in the container.
        if !lost.is_empty() && found.tool == "docker" {
            let quoted: Vec<_> = lost.iter().map(|container| quoted(&container.name)).collect();
            let command = format!("{} update --restart unless-stopped {}", found.tool, quoted.join(" "));
            let text = format!("After a restart of the server, nothing starts {} again.", names(&lost));
            add(false, text, Some(("Always start", command)));
        }
        let endless: Vec<_> = running().filter(|container| container.has_endless_log).collect();
        if !endless.is_empty() {
            let text = format!("Nothing limits the logs of {}, so they can fill the disk.", names(&endless));
            add(false, format!("{text} The option max-size does."), None);
        }
    }
    findings.sort_by_key(|finding| !finding.is_urgent);
    findings
}

/// The image of a container, if another one has its name by now.
fn newer_image<'a>(container: &'a Container, found: &Containers) -> Option<&'a str> {
    let image = container.image.as_str();
    let has_tag = image.rsplit('/').next().is_some_and(|name| name.contains(':'));
    let full = if has_tag { image.to_string() } else { format!("{image}:latest") };
    let current = found.images.iter().find(|image| image.name.as_deref() == Some(&full))?;
    (!container.image_id.is_empty() && !container.uses(current)).then_some(image)
}

/// Names the services, or others would be started too, and those that are only started on demand would be left out.
fn start_anew(tool: &str, project: &Project, containers: &[&Container]) -> String {
    let mut services: Vec<_> =
        containers.iter().filter_map(|container| container.service.as_ref()).map(|service| &service.name).collect();
    services.dedup();
    let names: String = services.into_iter().map(|name| format!(" {}", quoted(name))).collect();
    project.command(tool, &format!("up -d{names}"))
}

fn names(containers: &[&Container]) -> String {
    let names: Vec<_> = containers.iter().take(MOST_NAMES).map(|container| container.name.as_str()).collect();
    let names = names.join(", ");
    match containers.len().saturating_sub(MOST_NAMES) {
        0 => names,
        more => format!("{names} and {more} more"),
    }
}
