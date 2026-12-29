use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::{HostColor, SshHost};
use thedott_core::services::agent_leftovers::Leftover;
use thedott_core::services::app_paths;
use thedott_core::services::broken_programs::BrokenProgram;
use thedott_core::services::cron::CronJob;
use thedott_core::services::overview::{
    self, Certificate, ContainerState, ListeningPort, Overview, Process, SAVE_STATE_COMMAND, Service, Space, Timer,
};
use thedott_core::services::plain_text::without_disguises;
use thedott_core::services::server_checks::{self, Finding};
use thedott_core::services::tmux::TmuxSession;

use crate::actions::ShowDocker;
use crate::session::{Monitor, Session};
use crate::theme;
use crate::ui::{self, icon_button};
use crate::views::workspace::Workspace;

/// From here on something needs a look, and from here on it is urgent.
const HIGH: f32 = 0.8;
const CRITICAL: f32 = 0.92;
const MAX_DISKS: usize = 3;
const MAX_PROCESSES: usize = 40;
const MAX_SERVICES: usize = 40;
const MAX_CONTAINERS: usize = 40;
const MAX_TIMERS: usize = 40;
const MAX_CRON_JOBS: usize = 40;
const MAX_CERTIFICATES: usize = 10;
const MAX_TMUX_SESSIONS: usize = 40;
/// A shell that waits takes up less.
const LITTLE_MEMORY: u64 = 20 * 1024 * 1024;
const GRAPH_HEIGHT: f32 = 22.0;
/// The status gives way before the name does.
const CONTAINER_NAME_WIDTH: Pixels = px(170.0);
const PORT_NAME_WIDTH: Pixels = px(80.0);

/// How a computer is doing. Its buttons only put commands at the prompt, so nothing happens that the user hasn’t seen.
#[derive(IntoElement)]
pub struct MonitorPane {
    session: Entity<Session>,
    monitor: Entity<Monitor>,
    /// All of this window.
    terminals: Vec<Entity<Session>>,
    workspace: WeakEntity<Workspace>,
}

impl MonitorPane {
    pub fn new(
        session: Entity<Session>,
        monitor: Entity<Monitor>,
        terminals: Vec<Entity<Session>>,
        workspace: WeakEntity<Workspace>,
    ) -> Self {
        Self { session, monitor, terminals, workspace }
    }

    fn header(&self, cx: &App) -> impl IntoElement + use<> {
        let monitor = self.monitor.read(cx);
        let overview = monitor.overview();
        let uptime = overview.and_then(|overview| overview.uptime).map(|uptime| format!("Up {}", duration(uptime)));
        let note = monitor.error().map(String::from).or(uptime);
        let session = self.session.clone();
        let save = (!monitor.is_local()).then(|| {
            let tooltip = "Puts a command at the prompt that writes processes, connections, containers and the last \
                           messages to a file on the server. They are gone after a restart";
            self.command_button("Save state", ("save-state", 0), SAVE_STATE_COMMAND.into(), cx).tooltip(tooltip)
        });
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
            .child(div().flex_none().font_weight(FontWeight::MEDIUM).child("Overview"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::SMALL_TEXT)
                    .text_color(if monitor.error().is_some() { cx.theme().danger } else { cx.theme().muted_foreground })
                    .children(note),
            )
            .children(save)
            .child(icon_button("close-overview", IconName::X, "Close").on_click(move |_, window, cx| {
                session.update(cx, |session, cx| {
                    session.toggle_monitor(cx);
                    session.focus_terminal(window, cx);
                });
            }))
    }

    fn meters(&self, overview: &Overview, cx: &App) -> impl IntoElement + use<> {
        let load = overview.load.map(|[one, five, fifteen]| format!("Load {one:.2}, {five:.2}, {fifteen:.2}"));
        let cores = if overview.processors == 1 { "1 core".into() } else { format!("{} cores", overview.processors) };
        let detail = load.map_or_else(|| cores.clone(), |load| format!("{cores}. {load}"));
        let processor_use = overview.processor_use;
        let value = processor_use.map_or_else(|| "–".into(), |part| format!("{:.0}%", part * 100.0));
        let processor = meter("Processor", value, detail, cx).child(self.graph(cx));
        let memory = overview.memory.map(|memory| space_meter("Memory".into(), memory, cx));
        let disks = overview.disks.iter().take(MAX_DISKS);
        let disks = disks.enumerate().map(|(index, disk)| {
            let (workspace, path) = (self.workspace.clone(), disk.path.clone());
            space_meter(format!("Disk {}", disk.path), disk.space, cx)
                .id(("disk", index))
                .cursor_pointer()
                .hover(|meter| meter.opacity(0.7))
                .tooltip(|window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new("Shows what takes up space").build(window, cx)
                })
                .on_click(move |_, window, cx| {
                    let path = path.clone();
                    // Fails only if the window has closed.
                    let _ = workspace.update(cx, |workspace, cx| workspace.show_space_of(Some(path), window, cx));
                })
        });
        div().flex_none().flex().flex_wrap().gap_x_6().gap_y_4().child(processor).children(memory).children(disks)
    }

    /// The use of the processors over the last minutes, the latest on the right.
    fn graph(&self, cx: &App) -> impl IntoElement + use<> {
        let bars = self.monitor.read(cx).history().map(|part| {
            let height = px((part * GRAPH_HEIGHT).max(1.0));
            div().w(px(2.0)).flex_none().h(height).rounded_t(px(1.0)).bg(level_color(part, cx))
        });
        div()
            .h(px(GRAPH_HEIGHT))
            .flex()
            .items_end()
            .justify_end()
            .gap(px(1.0))
            .overflow_hidden()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(bars.collect::<Vec<_>>())
    }

    fn processes(&self, processes: &[Process], cx: &App) -> impl IntoElement + use<> {
        let sorts_by_memory = self.monitor.read(cx).sorts_by_memory();
        let order = [("Processor", false), ("Memory", true)].map(|(label, by_memory)| {
            let monitor = self.monitor.clone();
            ui::segment(label, sorts_by_memory == by_memory, cx)
                .on_click(move |_, _, cx| monitor.update(cx, |monitor, cx| monitor.sort_by_memory(by_memory, cx)))
                .into_any_element()
        });
        let rows = processes.iter().take(MAX_PROCESSES).map(|process| {
            let command = format!("kill {}", process.id);
            row(("process", process.id as usize), format!("{}: {}", process.user, process.command), cx)
                .child(div().flex_1().min_w_0().truncate().child(process.name().to_string()))
                .child(number(format!("{:.1}%", process.processor_use)))
                .child(number(size(process.memory)))
                .child(self.command_button("End", ("end", process.id as usize), command, cx))
        });
        section("Processes", Some(ui::segments(order.into(), cx).into_any_element()), cx).children(rows)
    }

    /// What each terminal takes up with everything that was started in it, the largest first.
    fn terminals(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let monitor = self.monitor.read(cx);
        let measured =
            |session: &Entity<Session>| Some((session.clone(), monitor.terminal_memory(session.entity_id())?));
        let mut terminals: Vec<_> = self.terminals.iter().filter_map(measured).collect();
        terminals.retain(|(_, memory)| memory.total >= LITTLE_MEMORY);
        terminals.sort_by_key(|(_, memory)| std::cmp::Reverse(memory.total));
        let rows = terminals.into_iter().enumerate().map(|(index, (session, memory))| {
            let programs = memory.programs.iter().map(|(name, count, bytes)| {
                let count = if *count > 1 { format!(" ×{count}") } else { String::new() };
                format!("{name}{count} {}", size(*bytes))
            });
            let (title, workspace) = (session.read(cx).label(cx), self.workspace.clone());
            row(("terminal", index), programs.collect::<Vec<_>>().join(", "), cx)
                .cursor_pointer()
                .child(div().flex_1().min_w_0().truncate().child(title))
                .child(number(size(memory.total)).pr_1p5())
                .on_click(move |_, window, cx| {
                    // Fails only if the window has closed.
                    let _ = workspace.update(cx, |workspace, cx| workspace.show_session(&session, window, cx));
                })
        });
        let rows: Vec<_> = rows.collect();
        (!rows.is_empty()).then(|| section("Memory of your terminals", None, cx).children(rows))
    }

    /// Agents that go on after their terminal has closed, and take up memory without anybody noticing.
    fn leftovers(&self, leftovers: &[Leftover], cx: &App) -> impl IntoElement + use<> {
        let rows = leftovers.iter().enumerate().map(|(index, leftover)| {
            let folder = leftover.folder.as_deref().map(|path| without_disguises(&app_paths::abbreviate_home(path)));
            let place = folder.as_ref().map(|folder| format!(" in {folder}")).unwrap_or_default();
            let running = duration(leftover.running);
            let detail = format!("Runs{place} for {running}. Its terminal is gone, so nobody can use it");
            row(("leftover", index), detail, cx)
                .child(div().flex_none().child(leftover.agent))
                // The end tells which folder it is.
                .child(small(folder.unwrap_or_default(), cx).flex_1().min_w_0().truncate().text_ellipsis_start())
                .child(small(running, cx))
                .child(number(size(leftover.memory)))
                .child(self.command_button("End", ("end-leftover", index), leftover.stop_command(), cx))
        });
        section("Left behind by agents", None, cx).children(rows)
    }

    fn ports(&self, ports: &[ListeningPort], cx: &App) -> impl IntoElement + use<> {
        let monitor = self.monitor.read(cx);
        let rows = ports.iter().enumerate().map(|(index, port)| {
            let number = port.port;
            let forward = monitor.forward(number);
            let opened = self.monitor.clone();
            let label = if port.is_private {
                "Only programs on this computer can connect"
            } else {
                "Other computers can connect"
            };
            let place = forward.as_ref().map(|forward| format!("localhost:{}", forward.local_port));
            let place = place.unwrap_or_else(|| if port.is_private { "Private".into() } else { "Public".into() });
            let close = forward.filter(|forward| monitor.is_added(forward)).map(|forward| {
                let monitor = self.monitor.clone();
                let id = ("close-port", index);
                icon_button(id, IconName::X, "Stop forwarding to this Mac").on_click(move |_, _, cx| {
                    monitor.update(cx, |monitor, cx| monitor.close_port(forward.clone(), cx));
                })
            });
            let server = port.server.as_ref();
            let detail = server.map(|server| {
                let folder = without_disguises(&app_paths::abbreviate_home(&server.folder));
                let ending = if server.is_left_over { ". Its terminal is closed, but it still runs" } else { "" };
                format!("{label}. Runs in {folder} for {}{ending}", duration(server.running))
            });
            let program = port.program.clone().unwrap_or_default();
            let name = server.map_or_else(|| program.clone(), |server| format!("{}, {program}", server.project()));
            let state = server.and_then(|server| {
                // What is new has been running for zero minutes.
                let running = (server.running.as_secs() >= 60).then(|| duration(server.running));
                let is_left_over = server.is_left_over;
                let text = match running {
                    Some(running) if is_left_over => format!("Left over, {running}"),
                    Some(running) => running,
                    None if is_left_over => "Left over".into(),
                    None => return None,
                };
                let state = small(text, cx)
                    .flex_shrink(1.0)
                    .min_w_0()
                    .truncate()
                    .when(is_left_over, |state| state.text_color(theme::host_color(HostColor::Orange, cx)));
                Some(state)
            });
            let stop =
                server.map(|server| self.command_button("Stop", ("stop-port", index), server.stop_command(), cx));
            row(("port", index), detail.unwrap_or_else(|| label.into()), cx)
                .child(div().w(px(48.0)).flex_none().child(number.to_string()))
                .child(div().flex_1().min_w(PORT_NAME_WIDTH).truncate().child(name))
                .children(state)
                .child(small(place, cx))
                .children(close)
                .children(stop)
                .child(action("Open", ("open-port", index)).on_click(move |_, window, cx| {
                    opened.update(cx, |monitor, cx| monitor.open_port(number, window, cx));
                }))
        });
        section("Listening ports", None, cx).children(rows)
    }

    fn containers(&self, overview: &Overview, cx: &App) -> impl IntoElement + use<> {
        let containers = &overview.containers;
        let rows = containers.iter().take(MAX_CONTAINERS).enumerate().map(|(index, container)| {
            let (start, start_command) = container.start_command();
            row(("container", index), format!("{}, {}: {}", container.name, container.image, container.status), cx)
                .child(div().size_1p5().flex_none().rounded_full().bg(container_color(container.state(), cx)))
                .child(container_name(&container.name))
                .child(small(container.status.clone(), cx).flex_1().min_w_0().truncate().text_right())
                .child(self.command_button("Log", ("container-log", index), container.log_command(), cx))
                .child(if container.is_up() {
                    self.command_button("Shell", ("container-shell", index), container.shell_command(), cx)
                } else {
                    self.command_button(start, ("container-start", index), start_command.clone(), cx)
                })
                .children(
                    (container.state() == ContainerState::Failing).then(|| {
                        self.send_button(("container-send", index), BrokenProgram::Container(container.clone()))
                    }),
                )
                .children(container.is_up().then(|| {
                    let commands = [(start, start_command), ("Stop", container.command("stop"))];
                    let commands = commands.map(|(label, command)| (label, self.session.read(cx).for_user(command)));
                    more_button(&self.session, ("container-more", index), commands.into())
                }))
        });
        let more = action("Images, volumes and more", "show-docker")
            .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowDocker), cx));
        let is_cut = containers.len() > MAX_CONTAINERS;
        let count = is_cut.then(|| small(format!("{MAX_CONTAINERS} of {}", containers.len()), cx));
        let note = div().flex().gap_2().children(count).child(more).into_any_element();
        let silence =
            overview.is_docker_silent.then(|| small("The Docker that this terminal uses doesn’t answer.".into(), cx));
        section("Containers", Some(note), cx).children(silence).children(rows)
    }

    fn tmux_sessions(&self, sessions: &[TmuxSession], cx: &App) -> impl IntoElement + use<> {
        let rows = sessions.iter().take(MAX_TMUX_SESSIONS).enumerate().map(|(index, session)| {
            let windows = if session.windows == 1 { "1 window".into() } else { format!("{} windows", session.windows) };
            let state = match session.idle {
                _ if session.is_attached => Some("Attached".into()),
                Some(idle) if idle.as_secs() < 60 => Some("Used just now".into()),
                idle => idle.map(|idle| format!("Used {} ago", duration(idle))),
            };
            let detail = state.map_or_else(|| windows.clone(), |state| format!("{windows}. {state}"));
            row(("tmux", index), session.name.clone(), cx)
                .child(div().flex_1().min_w_0().truncate().child(session.name.clone()))
                .child(small(detail, cx))
                .child(self.command_button("Attach", ("tmux-attach", index), session.attach_command(), cx))
        });
        let is_cut = sessions.len() > MAX_TMUX_SESSIONS;
        let note = is_cut.then(|| small(format!("{MAX_TMUX_SESSIONS} of {}", sessions.len()), cx).into_any_element());
        section("tmux sessions", note, cx).children(rows)
    }

    fn failed_units(&self, units: &[String], cx: &App) -> impl IntoElement + use<> {
        let rows = units.iter().enumerate().map(|(index, unit)| {
            row(("unit", index), unit.clone(), cx)
                .child(div().size_1p5().flex_none().rounded_full().bg(cx.theme().danger))
                .child(div().flex_1().min_w_0().truncate().child(unit.clone()))
                .children(self.unit_buttons(index, unit, cx))
                .child(self.send_button(("unit-send", index), BrokenProgram::Unit(unit.clone())))
        });
        section("Failed services", None, cx).children(rows)
    }

    /// What nobody notices until it hurts.
    fn findings(&self, findings: &[Finding], cx: &App) -> impl IntoElement + use<> {
        let rows = findings.iter().enumerate().map(|(index, finding)| {
            let color = if finding.is_urgent { cx.theme().danger } else { theme::host_color(HostColor::Orange, cx) };
            let command = finding.command.clone();
            finding_row(("finding", index), &finding.text, color, cx).children(
                command.map(|(label, command)| self.command_button(label, ("finding-show", index), command, cx)),
            )
        });
        let session = self.session.read(cx);
        let message = server_checks::message(session.host().map(SshHost::display_name), findings);
        let session = self.session.clone();
        let send = action("Send to agent", "findings-send").on_click(move |_, _, cx| {
            session.update(cx, |session, cx| session.send_problem(message.clone(), cx));
        });
        section("Easily missed", Some(send.into_any_element()), cx).children(rows)
    }

    fn services(&self, services: &[Service], cx: &App) -> impl IntoElement + use<> {
        let rows = services.iter().take(MAX_SERVICES).enumerate().map(|(index, service)| {
            let name = service.unit.trim_end_matches(".service").to_string();
            row(("service", index), format!("{}: {}", service.unit, service.description), cx)
                .child(div().flex_1().min_w_0().truncate().child(name))
                .children(self.unit_buttons(index, &service.unit, cx))
        });
        let is_cut = services.len() > MAX_SERVICES;
        let note = is_cut.then(|| small(format!("{MAX_SERVICES} of {}", services.len()), cx).into_any_element());
        section("Services", note, cx).children(rows)
    }

    fn timers(&self, timers: &[Timer], cx: &App) -> impl IntoElement + use<> {
        let rows = timers.iter().take(MAX_TIMERS).enumerate().map(|(index, timer)| {
            let name = timer.name.trim_end_matches(".timer").to_string();
            let last =
                timer.last.map_or("Not run since the server started".into(), |last| format!("{} ago", duration(last)));
            let next = timer.next.map_or("won’t run again".into(), |next| format!("in {}", duration(next)));
            row(("timer", index), format!("Starts {}", timer.unit), cx)
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(small(format!("{last}, {next}"), cx))
                .children(self.timer_buttons(index, &timer.unit, cx))
        });
        section("Timers", None, cx).children(rows)
    }

    fn cron_jobs(&self, jobs: &[CronJob], cx: &App) -> impl IntoElement + use<> {
        let rows = jobs.iter().take(MAX_CRON_JOBS).enumerate().map(|(index, job)| {
            let run = job.run_command.clone();
            let user = job.user.as_ref().map(|user| format!("As {user}: ")).unwrap_or_default();
            row(("cron", index), format!("{user}{}", job.command), cx)
                .child(div().flex_1().min_w_0().truncate().child(job.command.clone()))
                .child(small(job.schedule.clone(), cx))
                .children(run.map(|command| self.command_button("Run now", ("cron-run", index), command, cx)))
        });
        let is_cut = jobs.len() > MAX_CRON_JOBS;
        let note = is_cut.then(|| small(format!("{MAX_CRON_JOBS} of {}", jobs.len()), cx).into_any_element());
        section("Cron jobs", note, cx).children(rows)
    }

    fn timer_buttons(&self, index: usize, unit: &str, cx: &App) -> [Button; 2] {
        [
            self.command_button("Log", ("timer-log", index), overview::log_command(unit), cx),
            self.command_button("Run now", ("timer-run", index), overview::start_command(unit), cx),
        ]
    }

    fn unit_buttons(&self, index: usize, unit: &str, cx: &App) -> [Button; 2] {
        [
            self.command_button("Log", ("unit-log", index), overview::log_command(unit), cx),
            self.command_button("Restart", ("unit-restart", index), overview::restart_command(unit), cx),
        ]
    }

    fn certificates(&self, certificates: &[Certificate], cx: &App) -> impl IntoElement + use<> {
        let rows = certificates.iter().take(MAX_CERTIFICATES).enumerate().map(|(index, certificate)| {
            let (label, color) = match certificate.days_left {
                ..0 => ("Expired".into(), cx.theme().danger),
                0 => ("Less than a day left".into(), theme::host_color(HostColor::Orange, cx)),
                1 => ("1 day left".into(), theme::host_color(HostColor::Orange, cx)),
                days if days < overview::FEW_DAYS => {
                    (format!("{days} days left"), theme::host_color(HostColor::Orange, cx))
                }
                days => (format!("{days} days left"), cx.theme().muted_foreground),
            };
            row(("certificate", index), certificate.path.clone(), cx)
                .pr_2()
                .child(div().flex_1().min_w_0().truncate().child(certificate.name().to_string()))
                .child(small(label, cx).text_color(color))
        });
        section("Certificates", None, cx).children(rows)
    }

    fn send_button(&self, id: (&'static str, usize), program: BrokenProgram) -> Button {
        let (session, monitor) = (self.session.clone(), self.monitor.clone());
        send_icon(id).on_click(move |_, _, cx| {
            let environment = monitor.read(cx).environment().clone();
            session.update(cx, |session, cx| session.send_broken(program.clone(), environment, cx));
        })
    }

    fn command_button(&self, label: &'static str, id: (&'static str, usize), command: String, cx: &App) -> Button {
        let session = self.session.clone();
        let command = session.read(cx).for_user(command);
        action(label, id).tooltip(format!("Puts “{command}” at the prompt")).on_click(move |_, window, cx| {
            session.update(cx, |session, cx| session.suggest(&command, window, cx));
        })
    }
}

impl RenderOnce for MonitorPane {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let is_local = self.monitor.read(cx).is_local();
        let terminals = self.terminals.iter().filter(|session| is_local && session.read(cx).is_on_this_mac());
        let processes = terminals
            .filter_map(|session| Some((session.entity_id(), session.read(cx).terminal.read(cx).front_process()?)));
        let processes = processes.collect();
        self.monitor.update(cx, |monitor, _| monitor.mark_drawn(processes));
        let header = self.header(cx);
        let monitor = self.monitor.read(cx);
        let content = monitor.overview().map(|overview| {
            let services = div()
                .flex_1()
                // Room for all the buttons of a container.
                .min_w(px(320.0))
                .flex()
                .flex_col()
                .gap_5()
                .when(!overview.failed_units.is_empty(), |list| {
                    list.child(self.failed_units(&overview.failed_units, cx))
                })
                .when(!overview.findings.is_empty(), |list| list.child(self.findings(&overview.findings, cx)))
                .children(self.terminals(cx))
                .when(!monitor.leftovers().is_empty(), |list| list.child(self.leftovers(monitor.leftovers(), cx)))
                .when(!overview.tmux_sessions.is_empty(), |list| {
                    list.child(self.tmux_sessions(&overview.tmux_sessions, cx))
                })
                .when(!overview.containers.is_empty() || overview.is_docker_silent, |list| {
                    list.child(self.containers(overview, cx))
                })
                .when(!overview.timers.is_empty(), |list| list.child(self.timers(&overview.timers, cx)))
                .when(!overview.cron_jobs.is_empty(), |list| list.child(self.cron_jobs(&overview.cron_jobs, cx)))
                .when(!overview.certificates.is_empty(), |list| {
                    list.child(self.certificates(&overview.certificates, cx))
                })
                .when(!overview.ports.is_empty(), |list| list.child(self.ports(&overview.ports, cx)))
                .when(!overview.services.is_empty(), |list| list.child(self.services(&overview.services, cx)));
            div()
                .id("overview")
                .flex_1()
                .min_h_0()
                .p_3()
                .flex()
                .flex_col()
                .gap_5()
                .overflow_y_scroll()
                .child(self.meters(overview, cx))
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_wrap()
                        .items_start()
                        .gap_6()
                        .child(services)
                        .child(div().flex_1().min_w(px(320.0)).child(self.processes(&overview.processes, cx))),
                )
        });
        let is_waiting = content.is_none() && monitor.error().is_none();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .children(content)
            .when(is_waiting, |pane| pane.child(div().p_3().child(small("Looking…".into(), cx))))
    }
}

pub(super) fn section(title: &'static str, control: Option<AnyElement>, cx: &App) -> Div {
    div().flex().flex_col().child(
        div()
            .h_7()
            .mb_1()
            .flex()
            .items_center()
            .justify_between()
            .child(div().font_weight(FontWeight::MEDIUM).child(title))
            .text_color(cx.theme().foreground)
            .children(control),
    )
}

pub(super) fn row(id: impl Into<ElementId>, detail: String, cx: &App) -> Stateful<Div> {
    let hover = cx.theme().list_hover;
    div()
        .id(id)
        .h_7()
        .pl_2()
        .pr_0p5()
        // The first column lines up with the title.
        .mx(px(-8.0))
        .flex()
        .items_center()
        .gap_2()
        .rounded(theme::CONTROL_RADIUS)
        .hover(move |style| style.bg(hover))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(detail.clone()).build(window, cx))
}

/// A sentence of a few lines with a dot at the first.
pub(super) fn finding_row(id: impl Into<ElementId>, text: &str, color: Hsla, cx: &App) -> Stateful<Div> {
    row(id, text.to_string(), cx)
        .h_auto()
        .min_h_7()
        .py_1()
        .child(div().self_start().mt(px(7.0)).size_1p5().flex_none().rounded_full().bg(color))
        .child(div().flex_1().min_w_0().line_clamp(3).child(text.to_string()))
}

pub(super) fn small(text: String, cx: &App) -> Div {
    div().flex_none().text_size(theme::SMALL_TEXT).text_color(cx.theme().muted_foreground).child(text)
}

fn number(text: String) -> Div {
    div().w(px(64.0)).flex_none().text_size(theme::SMALL_TEXT).text_right().child(text)
}

pub(super) fn action(label: impl Into<SharedString>, id: impl Into<ElementId>) -> Button {
    Button::new(id).xsmall().ghost().label(label)
}

fn meter(label: impl Into<SharedString>, value: String, detail: String, cx: &App) -> Div {
    div()
        .flex_1()
        .min_w(px(170.0))
        .max_w(px(320.0))
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_baseline()
                .justify_between()
                .gap_2()
                .child(div().min_w_0().truncate().child(label.into()))
                .child(div().flex_none().text_size(px(16.0)).font_weight(FontWeight::MEDIUM).child(value)),
        )
        .child(small(detail, cx).truncate())
}

fn space_meter(label: String, space: Space, cx: &App) -> Div {
    let part = space.fraction();
    let detail = format!("{} of {}", size(space.used), size(space.total));
    let bar = div()
        .mt_2()
        .h(px(6.0))
        .rounded_full()
        .bg(cx.theme().muted)
        .child(div().h_full().w(relative(part.clamp(0.0, 1.0))).rounded_full().bg(level_color(part, cx)));
    meter(label, format!("{:.0}%", part * 100.0), detail, cx).child(bar)
}

pub(super) fn level_color(part: f32, cx: &App) -> Hsla {
    match part {
        part if part >= CRITICAL => cx.theme().danger,
        part if part >= HIGH => theme::host_color(HostColor::Orange, cx),
        _ => theme::host_color(HostColor::Blue, cx),
    }
}

/// Gives way only when there is no room left for its buttons.
/// What is needed less often. All of it goes to the prompt too.
pub(super) fn more_button(
    session: &Entity<Session>,
    id: impl Into<ElementId>,
    commands: Vec<(&'static str, String)>,
) -> impl IntoElement {
    let session = session.clone();
    let button = Button::new(id.into()).xsmall().ghost().icon(IconName::Ellipsis).tooltip("More commands");
    button.dropdown_menu(move |menu, _, _| {
        commands.iter().cloned().fold(menu, |menu, (label, command)| {
            let session = session.clone();
            menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                session.update(cx, |session, cx| session.suggest(&command, window, cx));
            }))
        })
    })
}

/// As an icon, so that there is room to say what is wrong.
pub(super) fn send_icon(id: impl Into<ElementId>) -> Button {
    icon_button(id, IconName::Bot, "Send its state and the end of its log to an agent").xsmall()
}

pub(super) fn container_name(name: &str) -> Div {
    div().flex_shrink(1.0).min_w_0().max_w(CONTAINER_NAME_WIDTH).truncate().child(name.to_string())
}

pub(super) fn container_color(state: ContainerState, cx: &App) -> Hsla {
    match state {
        ContainerState::Failing => cx.theme().danger,
        ContainerState::Killed => theme::host_color(HostColor::Orange, cx),
        ContainerState::Running => theme::host_color(HostColor::Green, cx),
        ContainerState::Ended => cx.theme().muted_foreground.opacity(0.4),
    }
}

/// With as many digits as say something.
pub(super) fn size(bytes: u64) -> String {
    let mut number = bytes as f64 / 1024.0;
    let mut units = ["KB", "MB", "GB", "TB"].into_iter();
    let mut unit = units.next();
    while number >= 1000.0
        && let Some(next) = units.next()
    {
        number /= 1024.0;
        unit = Some(next);
    }
    let digits = usize::from(number < 10.0 && unit != Some("KB"));
    format!("{number:.digits$} {}", unit.unwrap_or_default())
}

fn duration(duration: Duration) -> String {
    let minutes = duration.as_secs() / 60;
    let (days, hours) = (minutes / (24 * 60), minutes / 60);
    let count = |number: u64, unit: &str| format!("{number} {unit}{}", if number == 1 { "" } else { "s" });
    match (days, hours) {
        (0, 0) => count(minutes, "minute"),
        (0, _) => count(hours, "hour"),
        _ => count(days, "day"),
    }
}
