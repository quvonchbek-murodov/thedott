use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::services::broken_programs::BrokenProgram;
use thedott_core::services::docker::{Comparison, Container, Containers, Project, Storage, Usage, findings};
use thedott_core::services::overview::ContainerState;
use thedott_core::services::shell_integration::quoted;

use super::monitor_pane::{
    CONTAINER_NAME_WIDTH, action, container_color, finding_row, level_color, row, section, size, small,
};
use crate::session::{DockerMonitor, Session};
use crate::theme;
use crate::ui::{self, icon_button};

const MAX_CONTAINERS: usize = 100;
const MAX_IMAGES: usize = 30;
const MAX_VOLUMES: usize = 30;
const MAX_FINDINGS: usize = 20;
/// More would push the name out of the row. The rest is in the tooltip.
const MAX_PORTS: usize = 2;
/// How much space something may waste before it is worth a button.
const WORTH_CLEANING: u64 = 1_000_000;

/// What Docker runs and stores. Its buttons only put commands at the prompt, so nothing happens that the user hasn’t
/// seen.
#[derive(IntoElement)]
pub struct DockerPane {
    session: Entity<Session>,
    monitor: Entity<DockerMonitor>,
}

impl DockerPane {
    pub fn new(session: Entity<Session>, monitor: Entity<DockerMonitor>) -> Self {
        Self { session, monitor }
    }

    fn header(&self, cx: &App) -> impl IntoElement + use<> {
        let monitor = self.monitor.read(cx);
        let found = monitor.found();
        let title = if found.is_some_and(|found| found.tool == "podman") { "Podman" } else { "Docker" };
        let note = found.map(|found| {
            let running = found.containers.iter().filter(|container| container.is_up()).count();
            let count = match found.containers.len() {
                0 => "no containers".into(),
                all => format!("{running} of {all} running"),
            };
            // The usual one needs no name.
            let context =
                Some(&found.context).filter(|context| !["", "default", "desktop-linux"].contains(&&***context));
            context.map_or(count.clone(), |context| format!("{context}, {count}"))
        });
        let (session, refreshed) = (self.session.clone(), self.monitor.clone());
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .pl_3()
            .pr_1p5()
            .py_1p5()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(title))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::SMALL_TEXT)
                    .text_color(cx.theme().muted_foreground)
                    .children(note),
            )
            .child(
                icon_button("refresh-docker", IconName::RefreshCw, "Refresh")
                    .disabled(monitor.is_looking() || monitor.is_measuring())
                    .on_click(move |_, _, cx| refreshed.update(cx, |monitor, cx| monitor.refresh(cx))),
            )
            .child(icon_button("close-docker", IconName::X, "Close").on_click(move |_, window, cx| {
                session.update(cx, |session, cx| {
                    session.toggle_docker(cx);
                    session.focus_terminal(window, cx);
                });
            }))
    }

    /// Containers in the order they come, with a line for each project before its own.
    fn containers(&self, found: &Containers, cx: &App) -> impl IntoElement + use<> {
        let shown = &found.containers[..found.containers.len().min(MAX_CONTAINERS)];
        let mut rows = Vec::new();
        rows.extend(
            found.compose_file.as_ref().map(|file| self.compose_file(file, &found.tool, cx).into_any_element()),
        );
        let groups = shown.chunk_by(|a, b| a.project.is_some() && a.project == b.project);
        for (index, group) in groups.enumerate() {
            if let Some(project) = &group[0].project {
                rows.push(self.project(index, project, group, cx).into_any_element());
            }
            rows.extend(group.iter().map(|container| self.container(container, cx).into_any_element()));
        }
        let is_cut = found.is_cut || found.containers.len() > shown.len();
        let note =
            is_cut.then(|| small(format!("{} of {}", shown.len(), found.containers.len()), cx).into_any_element());
        section("Containers", note, cx).children(rows)
    }

    /// What could be started here. The commands take the file, and the one that adds to it, from the folder.
    fn compose_file(&self, file: &str, tool: &str, cx: &App) -> impl IntoElement + use<> {
        let command = |action: &str| format!("{tool} compose {action}");
        let more = vec![
            ("Build and start", command("up -d --build")),
            ("Fetch images", command("pull")),
            ("Check the file", command("config --quiet && echo 'No mistakes found'")),
        ];
        row("compose-file", format!("Starts what {file} in this folder describes"), cx)
            .mt_1()
            .child(div().flex_none().child(file.to_string()))
            .child(small("in this folder".into(), cx).flex_1().min_w_0().truncate())
            .child(self.command_button("Start", "compose-start", command("up -d")))
            .child(self.more_button("compose-more", more))
    }

    fn project(&self, index: usize, project: &Project, containers: &[Container], cx: &App) -> impl IntoElement + use<> {
        let tool = containers[0].tool.clone();
        let running = containers.iter().filter(|container| container.is_up()).count();
        let command = |action: &str| project.command(&tool, action);
        let mut more = vec![("Restart all", command("restart"))];
        if running > 0 {
            more.push(("Stop all", command("stop")));
        }
        if running < containers.len() {
            more.push(("Start all", command("start")));
        }
        if project.has_files() {
            more.push(("Fetch new images", command("pull")));
            more.push(("Apply changes", command("up -d")));
        }
        more.push(("Remove containers", command("down")));
        row(("project", index), format!("Compose project {}", project.name), cx)
            .mt_1()
            .child(
                div().flex_1().min_w_0().truncate().text_color(cx.theme().muted_foreground).child(project.name.clone()),
            )
            .child(small(format!("{running} of {} running", containers.len()), cx))
            .child(self.command_button("Logs", ("project-logs", index), command("logs --tail 50 -f")))
            .child(self.more_button(("project-more", index), more))
    }

    fn container(&self, container: &Container, cx: &App) -> impl IntoElement + use<> {
        let id = |name: &str| ElementId::from(SharedString::from(format!("{name}-{}", container.id)));
        let usage = self.monitor.read(cx).usage(&container.id).filter(|_| container.is_up());
        let (start, start_command) = container.start_command();
        let mut more = vec![(start, start_command.clone())];
        if container.is_up() {
            more.push(("Stop", container.command("stop")));
            more.push(("Show processes", container.command("top")));
            more.push(("Follow use", container.command("stats")));
        }
        more.push(("Show changed files", container.command("diff")));
        more.push(("Inspect", container.command("inspect")));
        if container.state() != ContainerState::Running {
            more.push(("Remove", container.command("rm")));
        }
        let is_failing = matches!(container.state(), ContainerState::Failing | ContainerState::Killed);
        let program = BrokenProgram::Container(container.basics.clone());
        let session = self.session.clone();
        let environment = self.monitor.read(cx).environment().clone();
        let ports = container.ports.iter().map(|port| {
            let kind = if port.is_tcp { "" } else { " UDP" };
            format!("\nPort {}{kind} leads to {}", port.number, port.inside)
        });
        let mut detail =
            format!("{}\n{}\n{}{}", container.name, container.image, container.status, ports.collect::<String>());
        if let Some(usage) = usage {
            detail += &format!("\nUses {:.0}% of the memory it may use", usage.part_of_limit * 100.0);
        }
        row(id("container"), detail, cx)
            .when(container.project.is_some(), |row| row.pl_5())
            .child(div().size_1p5().flex_none().rounded_full().bg(container_color(container.state(), cx)))
            .child(div().flex_none().max_w(CONTAINER_NAME_WIDTH).truncate().child(container.name.clone()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .justify_end()
                    .children(usage.map(|usage| usage_text(usage, cx)))
                    .when(usage.is_none(), |row| {
                        row.child(small(container.status.clone(), cx).flex_shrink(1.0).min_w_0().truncate())
                    }),
            )
            .children(self.ports(container, cx))
            .child(self.command_button("Log", id("log"), container.log_command()))
            .when(container.is_up(), |row| {
                row.child(self.command_button("Shell", id("shell"), container.shell_command()))
            })
            .when(!container.is_up(), |row| row.child(self.command_button(start, id("start"), start_command)))
            .when(is_failing, |row| {
                let send = action("Send to agent", id("send")).tooltip("Sends its state and the end of its log");
                row.child(send.on_click(move |_, _, cx| {
                    session.update(cx, |session, cx| session.send_broken(program.clone(), environment.clone(), cx));
                }))
            })
            .child(self.more_button(id("more"), more))
    }

    /// The ones that a browser may understand. A database is left out by what it listens on inside.
    fn ports(&self, container: &Container, cx: &App) -> Vec<AnyElement> {
        let ports = container.ports.iter().filter(|port| port.is_tcp && container.is_up() && !port.is_database());
        // Podman has another variable for this.
        let is_elsewhere = container.tool == "docker" && self.monitor.read(cx).environment().has_docker_elsewhere();
        let button = |port: u16| {
            // It wouldn’t answer on localhost.
            if is_elsewhere {
                return small(format!(":{port}"), cx).into_any_element();
            }
            let monitor = self.monitor.clone();
            let id = SharedString::from(format!("port-{}-{port}", container.id));
            let button = action(format!(":{port}"), id).tooltip(format!("Opens localhost:{port} in the browser"));
            button
                .on_click(move |_, window, cx| {
                    monitor.update(cx, |monitor, cx| monitor.open_port(port, window, cx));
                })
                .into_any_element()
        };
        ports.take(MAX_PORTS).map(|port| button(port.number)).collect()
    }

    fn findings(&self, found: &Containers, cx: &App) -> Option<impl IntoElement + use<>> {
        let monitor = self.monitor.read(cx);
        let findings = findings(found, monitor.comparison().unwrap_or(&Comparison::default()), monitor.is_on_server());
        if findings.is_empty() {
            return None;
        }
        let is_cut = findings.len() > MAX_FINDINGS;
        let note = is_cut.then(|| small(format!("{MAX_FINDINGS} of {}", findings.len()), cx).into_any_element());
        let rows = findings.into_iter().take(MAX_FINDINGS).enumerate().map(|(index, finding)| {
            let color = if finding.is_urgent { cx.theme().danger } else { theme::host_color(HostColor::Orange, cx) };
            let command = finding.command;
            finding_row(("docker-finding", index), &finding.text, color, cx)
                .children(command.map(|(label, command)| self.command_button(label, ("finding-help", index), command)))
        });
        Some(section("Easily missed", note, cx).children(rows))
    }

    fn storage(&self, found: &Containers, storage: Option<&Storage>, cx: &App) -> impl IntoElement + use<> {
        let is_measuring = self.monitor.read(cx).is_measuring();
        let note = is_measuring.then(|| small("Measuring…".into(), cx).into_any_element());
        let rows = storage.iter().flat_map(|storage| &storage.spaces).enumerate().map(|(index, space)| {
            let unused = match space.unused {
                0 => "all in use".into(),
                unused => format!("{} unused", disk_size(unused)),
            };
            let clean = space.kind.clean_command(&found.tool).filter(|_| space.unused >= WORTH_CLEANING);
            row(("space", index), format!("{}: {}, {unused}", space.kind.name(), disk_size(space.size)), cx)
                .child(div().flex_1().min_w_0().truncate().child(space.kind.name()))
                .child(small(format!("{}, {unused}", disk_size(space.size)), cx))
                .children(clean.map(|command| self.command_button("Clean up", ("clean", index), command)))
        });
        section("Disk space", note, cx).children(rows)
    }

    fn images(&self, found: &Containers, cx: &App) -> impl IntoElement + use<> {
        let rows = found.images.iter().take(MAX_IMAGES).enumerate().map(|(index, image)| {
            let is_used = found.containers.iter().any(|container| container.uses(image));
            let name = image.name.clone().unwrap_or_else(|| "Without a name".into());
            // One image can have several names, and then only this one goes away.
            let target = image.name.clone().unwrap_or_else(|| image.id.clone());
            let command = |action: &str| format!("{} {action} {}", found.tool, quoted(&target));
            let mut more = vec![("Show layers", command("history")), ("Inspect", command("image inspect"))];
            if !is_used {
                more.push(("Remove", command("rmi")));
            }
            row(("image", index), format!("{name}\n{}", image.id), cx)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(image.name.is_none(), |text| text.text_color(cx.theme().muted_foreground))
                        .child(name),
                )
                .when(!is_used, |row| row.child(small("unused".into(), cx)))
                .child(small(disk_size(image.size), cx))
                .child(self.more_button(("image-more", index), more))
        });
        section("Images", cut_note(found.images.len(), MAX_IMAGES, cx), cx).children(rows)
    }

    fn volumes(&self, found: &Containers, storage: &Storage, cx: &App) -> impl IntoElement + use<> {
        let rows = storage.volumes.iter().take(MAX_VOLUMES).enumerate().map(|(index, volume)| {
            let users = found.containers.iter().filter(|container| container.volumes.contains(&volume.name));
            let users: Vec<_> = users.map(|container| container.name.clone()).collect();
            let is_used = !users.is_empty();
            let command = |action: &str| format!("{} volume {action} {}", found.tool, quoted(&volume.name));
            let mut more =
                vec![("Back up to this folder", volume.backup_command(&found.tool)), ("Inspect", command("inspect"))];
            if !is_used {
                more.push(("Remove", command("rm")));
            }
            let detail = if is_used { format!("Used by {}", users.join(", ")) } else { "Not used".into() };
            row(("volume", index), format!("{}\n{detail}", volume.name), cx)
                .child(div().flex_1().min_w_0().truncate().child(volume.name.clone()))
                .child(small(if is_used { users.join(", ") } else { "unused".into() }, cx).max_w(px(160.0)).truncate())
                .children(volume.size.map(|bytes| small(disk_size(bytes), cx)))
                .child(self.more_button(("volume-more", index), more))
        });
        section("Volumes", cut_note(storage.volumes.len(), MAX_VOLUMES, cx), cx).children(rows)
    }

    fn command_button(&self, label: &'static str, id: impl Into<ElementId>, command: String) -> Button {
        let session = self.session.clone();
        action(label, id).tooltip(format!("Puts “{command}” at the prompt")).on_click(move |_, window, cx| {
            session.update(cx, |session, cx| session.suggest(&command, window, cx));
        })
    }

    /// What is needed less often. All of it goes to the prompt too.
    fn more_button(&self, id: impl Into<ElementId>, commands: Vec<(&'static str, String)>) -> impl IntoElement {
        let session = self.session.clone();
        Button::new(id).xsmall().ghost().icon(IconName::Ellipsis).tooltip("More commands").dropdown_menu(
            move |menu, _, _| {
                commands.iter().cloned().fold(menu, |menu, (label, command)| {
                    let session = session.clone();
                    menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        session.update(cx, |session, cx| session.suggest(&command, window, cx));
                    }))
                })
            },
        )
    }

    fn problem(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let monitor = self.monitor.read(cx);
        let problem = monitor.problem()?;
        let (refreshed, session) = (self.monitor.clone(), self.session.clone());
        let help =
            problem.command.clone().map(|command| {
                let command = session.read(cx).for_user(command);
                Button::new("help-docker").small().label("Put at the prompt").tooltip(command.clone()).on_click(
                    move |_, window, cx| session.update(cx, |session, cx| session.suggest(&command, window, cx)),
                )
            });
        Some(
            div()
                .size_full()
                .p_6()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .text_center()
                .child(div().font_weight(FontWeight::MEDIUM).child(problem.title.clone()))
                .child(div().max_w(px(520.0)).text_color(cx.theme().muted_foreground).child(problem.detail.clone()))
                .children(
                    problem
                        .command
                        .clone()
                        .map(|command| div().mt_1().font_family(cx.theme().mono_font_family.clone()).child(command)),
                )
                .child(
                    div().mt_2().flex().gap_2().children(help).child(
                        Button::new("retry-docker")
                            .small()
                            .label("Try again")
                            .loading(monitor.is_looking())
                            .on_click(move |_, _, cx| refreshed.update(cx, |monitor, cx| monitor.refresh(cx))),
                    ),
                ),
        )
    }
}

impl RenderOnce for DockerPane {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        self.monitor.update(cx, |monitor, _| monitor.mark_drawn());
        let header = self.header(cx);
        let monitor = self.monitor.read(cx);
        let column = || div().flex_1().min_w(px(340.0)).flex().flex_col().gap_5();
        let content = if let Some(problem) = self.problem(cx) {
            problem.into_any_element()
        } else if let Some(found) = monitor.found() {
            let storage = monitor.storage();
            let has_containers = !found.containers.is_empty() || found.compose_file.is_some();
            if !has_containers && found.images.is_empty() {
                let detail = "Containers show up here as soon as one is started.";
                ui::empty_state(IconName::Box, "Nothing here yet", detail, cx).into_any_element()
            } else {
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_6()
                    .p_3()
                    .child(
                        column()
                            .children(self.findings(found, cx))
                            .when(has_containers, |column| column.child(self.containers(found, cx))),
                    )
                    .child(
                        column()
                            .when(
                                monitor.is_measuring() || storage.is_some_and(|storage| !storage.spaces.is_empty()),
                                |column| column.child(self.storage(found, storage, cx)),
                            )
                            .children(
                                storage
                                    .filter(|storage| !storage.volumes.is_empty())
                                    .map(|storage| self.volumes(found, storage, cx)),
                            )
                            .when(!found.images.is_empty(), |column| column.child(self.images(found, cx))),
                    )
                    .into_any_element()
            }
        } else {
            ui::empty_state(IconName::LoaderCircle, "Asking Docker…", "", cx).into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().id("docker").flex_1().min_h_0().overflow_y_scroll().child(content))
    }
}

/// Counted like Docker does.
fn disk_size(bytes: u64) -> String {
    let mut number = bytes as f64 / 1e6;
    let mut unit = "MB";
    if number >= 1000.0 {
        (number, unit) = (number / 1000.0, "GB");
    }
    let digits = usize::from(number < 10.0);
    format!("{number:.digits$} {unit}")
}

/// How much of a processor and of the memory a container uses.
fn usage_text(usage: &Usage, cx: &App) -> Div {
    let processor = usage.processor.map(|percent| format!("{percent:.0}%, ")).unwrap_or_default();
    let text = small(format!("{processor}{}", size(usage.memory)), cx);
    // Docker ends one that reaches its limit.
    if usage.is_near_limit() { text.text_color(level_color(usage.part_of_limit, cx)) } else { text }
}

fn cut_note(count: usize, shown: usize, cx: &App) -> Option<AnyElement> {
    (count > shown).then(|| small(format!("{shown} of {count}"), cx).into_any_element())
}
