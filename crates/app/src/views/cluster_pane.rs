use std::time::{Duration, SystemTime};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::services::cluster::{Cluster, Node, Pod, Warning, Workload};
use thedott_core::services::cluster_checks::Finding;
use thedott_core::services::cluster_commands::{self, Place};
use thedott_core::services::cluster_problems::{Problem, Severity};
use thedott_core::services::gitops::DeliveryState;
use thedott_core::services::rollouts::Rollout;

use super::monitor_pane::{action, row, section, size, small};
use crate::session::{ClusterMonitor, GlanceState, Scope, Session};
use crate::theme;
use crate::ui::{self, icon_button};

const MAX_PROBLEMS: usize = 40;
const MAX_NODES: usize = 20;
const MAX_FINDINGS: usize = 30;
const MAX_WARNINGS: usize = 30;
const MAX_DELIVERIES: usize = 20;
const MAX_ROLLOUTS: usize = 20;
const MAX_WORKLOADS: usize = 60;
const MAX_PODS: usize = 60;

/// What is wrong in a cluster, and what runs there. Its buttons only put commands at the prompt, so nothing happens that
/// the user hasn’t seen.
#[derive(IntoElement)]
pub struct ClusterPane {
    session: Entity<Session>,
    monitor: Entity<ClusterMonitor>,
}

impl ClusterPane {
    pub fn new(session: Entity<Session>, monitor: Entity<ClusterMonitor>) -> Self {
        Self { session, monitor }
    }

    fn header(&self, cx: &App) -> impl IntoElement + use<> {
        let monitor = self.monitor.read(cx);
        let context = monitor.context().map(|context| context.name.clone());
        let is_protected = context.as_ref().is_some_and(|name| self.session.read(cx).is_context_protected(name, cx));
        let color = if is_protected { protected_color(cx) } else { cx.theme().muted_foreground };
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
            .child(div().flex_none().font_weight(FontWeight::MEDIUM).child("Cluster"))
            .child(div().flex_1().min_w_0().truncate().text_size(theme::SMALL_TEXT).text_color(color).children(context))
            .child(
                icon_button("refresh-cluster", IconName::RefreshCw, "Refresh")
                    .disabled(monitor.is_looking())
                    .on_click(move |_, _, cx| refreshed.update(cx, |monitor, cx| monitor.refresh(cx))),
            )
            .child(icon_button("close-cluster", IconName::X, "Close").on_click(move |_, window, cx| {
                session.update(cx, |session, cx| {
                    session.toggle_cluster(cx);
                    session.focus_terminal(window, cx);
                });
            }))
    }

    fn others_button(&self, cx: &App) -> Option<Button> {
        let monitor = self.monitor.read(cx);
        let toggled = self.monitor.clone();
        monitor.has_others().then(|| {
            Button::new("other-clusters")
                .small()
                .label(if monitor.others().is_some() { "Hide other clusters" } else { "Other clusters" })
                .on_click(move |_, _, cx| toggled.update(cx, |monitor, cx| monitor.toggle_others(cx)))
        })
    }

    /// The other clusters of the kubeconfig, and whether something is broken there.
    fn others(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let monitor = self.monitor.read(cx);
        let rows = monitor.others()?.enumerate().map(|(index, (context, glance))| {
            let is_protected = self.session.read(cx).is_context_protected(&context.name, cx);
            let (color, text) = match glance {
                None => (cx.theme().muted_foreground, String::new()),
                Some(GlanceState::Looking) => (cx.theme().muted_foreground, "Looking…".into()),
                Some(GlanceState::Failed(error)) => (cx.theme().muted_foreground, error.clone()),
                Some(GlanceState::Found(glance)) if glance.broken.is_empty() => {
                    let place = glance.namespace.as_ref().map(|name| format!(" in {name}")).unwrap_or_default();
                    let more = if glance.is_cut { "the first " } else { "" };
                    let text = format!("Nothing is broken{place}. Looked at {more}{} pods", glance.pods);
                    (theme::host_color(HostColor::Green, cx), text)
                }
                Some(GlanceState::Found(glance)) => (cx.theme().danger, {
                    let place =
                        if glance.is_cut { format!(" in the first {} pods", glance.pods) } else { String::new() };
                    format!("{} broken{place}: {}", glance.broken.len(), glance.broken.join(", "))
                }),
            };
            let tooltip = [context.name.as_str(), &text].into_iter().filter(|text| !text.is_empty());
            let tooltip = tooltip.collect::<Vec<_>>().join("\n");
            row(("other-cluster", index), tooltip, cx)
                .child(
                    div()
                        .flex_none()
                        .max_w(px(220.0))
                        .truncate()
                        .when(is_protected, |name| name.text_color(protected_color(cx)))
                        .child(context.short_name().to_string()),
                )
                .child(div().flex_1().min_w_0().truncate().text_size(theme::SMALL_TEXT).text_color(color).child(text))
                .child(self.command_button(
                    "Switch",
                    ("switch-cluster", index),
                    cluster_commands::switch(&context.name),
                ))
        });
        let looked = self.monitor.clone();
        let look = action("Look for problems", "look-at-clusters")
            .disabled(monitor.is_looking_at_others())
            .tooltip("Asks each of these clusters once, with your login")
            .on_click(move |_, _, cx| looked.update(cx, |monitor, cx| monitor.look_at_others(cx)));
        let time = monitor.last_look_at_others().map(|time| small(format!("Looked {}", ui::clock(time)), cx));
        let control = div().flex().items_center().gap_2().children(time).child(look).into_any_element();
        let left_out = match monitor.others_left_out() {
            0 => None,
            count => Some(small(format!("{count} more aren’t shown."), cx)),
        };
        Some(section("Other clusters", Some(control), cx).flex_none().children(rows).children(left_out))
    }

    /// The namespace to look at, and whether to ask before risky commands.
    fn choices(&self, context: &str, cx: &App) -> impl IntoElement + use<> {
        let is_protected = self.session.read(cx).is_context_protected(context, cx);
        let (session, context) = (self.session.clone(), context.to_string());
        let protect = ui::switch("protect-cluster").checked(is_protected).on_click(move |is_on: &bool, _, cx| {
            let is_on = *is_on;
            session.update(cx, |session, cx| {
                session.protect_context(&context, is_on, cx);
                cx.notify();
            });
        });
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_4()
            .gap_y_2()
            .child(self.namespace_menu(cx))
            .children(self.others_button(cx))
            .child(div().flex().items_center().gap_2().child(protect).child("Ask before risky commands"))
    }

    fn namespace_menu(&self, cx: &App) -> impl IntoElement + use<> {
        let monitor = self.monitor.read(cx);
        let usual = monitor.context().and_then(|context| context.namespace.clone()).unwrap_or_else(|| "default".into());
        let current = monitor.scope().clone();
        let label = match &current {
            Scope::Usual => usual.clone(),
            Scope::Namespace(name) => name.clone(),
            Scope::All => "All namespaces".into(),
        };
        let names = monitor.namespaces().iter().filter(|name| **name != usual);
        let mut scopes = vec![(usual.clone(), Scope::Usual), ("All namespaces".into(), Scope::All)];
        scopes.extend(names.map(|name| (name.clone(), Scope::Namespace(name.clone()))));
        let monitor = self.monitor.clone();
        Button::new("namespace").small().label(label).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            let menu = menu.scrollable(true).max_h(px(360.0));
            scopes.iter().cloned().fold(menu, |menu, (label, scope)| {
                let (monitor, is_current) = (monitor.clone(), scope == current);
                menu.item(PopupMenuItem::new(label).checked(is_current).on_click(move |_, _, cx| {
                    monitor.update(cx, |monitor, cx| monitor.show_scope(scope.clone(), cx));
                }))
            })
        })
    }

    /// Shows the namespace of a row if there are several.
    fn namespace(&self, namespace: &str, cx: &App) -> Option<Div> {
        let is_shown = *self.monitor.read(cx).scope() == Scope::All;
        is_shown.then(|| small(namespace.to_string(), cx).max_w(px(160.0)).truncate())
    }

    fn summary(&self, cluster: &Cluster, cx: &App) -> impl IntoElement + use<> {
        let count = |count: usize, name: &str| format!("{count} {name}{}", if count == 1 { "" } else { "s" });
        let counts = [Some(count(cluster.pod_count(), "pod")), cluster.node_count.map(|nodes| count(nodes, "node"))];
        let counts = counts.into_iter().flatten().collect::<Vec<_>>().join(", ");
        let is_well = cluster.problems.is_empty() && cluster.nodes.iter().all(|node| node.problems.is_empty());
        let is_well = is_well && !cluster.findings.iter().any(|finding| finding.is_failing);
        let is_well = is_well && !cluster.deliveries.iter().any(|delivery| delivery.state == DeliveryState::Failed);
        let (icon, color, text) = if !is_well {
            (IconName::TriangleAlert, cx.theme().danger, "Something is wrong")
        } else if cluster.are_deliveries_cut {
            let text = "Nothing is wrong with what was looked at";
            (IconName::CircleCheck, cx.theme().muted_foreground, text)
        } else if cluster.is_cut {
            (IconName::CircleCheck, cx.theme().muted_foreground, "Nothing is wrong with the pods that were looked at")
        } else {
            (IconName::CircleCheck, theme::host_color(HostColor::Green, cx), "Nothing is wrong right now")
        };
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .child(Icon::new(icon).size_4().flex_none().text_color(color))
            .child(div().min_w_0().truncate().child(text))
            .child(small(counts, cx))
    }

    /// What the user has to know about what is shown here.
    fn notes(&self, cluster: Option<&Cluster>, cx: &App) -> Vec<String> {
        let mut notes = Vec::new();
        if !self.monitor.read(cx).is_certain() {
            notes.push(
                "This shell doesn’t report its settings, so its commands may go to another cluster than this one."
                    .into(),
            );
        }
        let Some(cluster) = cluster else { return notes };
        if cluster.is_cut {
            let count = cluster.pod_count();
            let all = cluster.pods_left.map(|left| format!(" of about {}", count as u64 + left)).unwrap_or_default();
            notes.push(format!("Only {count}{all} pods were looked at. Choose a namespace to see the rest."));
        }
        notes.extend(cluster.notes.iter().cloned());
        notes
    }

    fn problems(&self, context: &str, cluster: &Cluster, cx: &App) -> impl IntoElement + use<> {
        let problems = &cluster.problems;
        let rows = problems.iter().take(MAX_PROBLEMS).enumerate().map(|(index, problem)| {
            let color = match problem.severity {
                Severity::Broken => cx.theme().danger,
                Severity::Waiting | Severity::Unsteady => theme::host_color(HostColor::Orange, cx),
            };
            let count = (problem.count > 1).then(|| small(format!("{} pods", problem.count), cx));
            let latest = problem.events.first().cloned();
            let detail = if problem.detail.is_empty() { latest } else { Some(problem.detail.clone()) };
            let rollout = problem.rollout.as_ref().map(|rollout| format!("Last rollout: {}", rollout.changes));
            let tooltip = [problem.object(), problem.detail.clone()].into_iter();
            let tooltip = tooltip.chain(problem.events.first().cloned()).chain(rollout);
            let tooltip = tooltip.filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n");
            div()
                .flex()
                .flex_col()
                .pb_1p5()
                .child(
                    row(("problem", index), tooltip, cx)
                        .child(div().size_1p5().flex_none().rounded_full().bg(color))
                        .child(div().min_w_0().truncate().child(problem.name().to_string()))
                        .children(self.namespace(&problem.namespace, cx))
                        .child(div().flex_none().text_color(color).child(problem.reason.clone()))
                        .children(count),
                )
                .children(detail.map(|detail| {
                    div()
                        .pl_3p5()
                        .min_w_0()
                        .child(small(detail, cx).max_w_full().whitespace_normal().line_clamp(2).text_ellipsis())
                }))
                .children(problem.rollout.as_ref().map(|rollout| {
                    let text = format!("Last rollout: {} ({})", rollout.changes, since(rollout.time));
                    div()
                        .pl_3p5()
                        .min_w_0()
                        .child(small(text, cx).max_w_full().whitespace_normal().line_clamp(2).text_ellipsis())
                }))
                .child(div().pl_1p5().flex().flex_wrap().children(self.problem_buttons(context, index, problem)))
        });
        let note = cut_note(problems.len(), MAX_PROBLEMS, cx);
        let shared = cluster.suspicious_node().map(|(node, count)| {
            let are_placed = cluster.problems.iter().all(|problem| !problem.nodes.is_empty());
            let which = if are_placed { "pods" } else { "pods that have a node" };
            let text = format!("All {count} {which} are on {node}. Look there first.");
            row("shared-node", text.clone(), cx)
                .pb_2()
                .child(div().flex_1().min_w_0().whitespace_normal().child(text))
                .child(self.command_button(
                    "Describe node",
                    ("shared-node-describe", 0),
                    cluster_commands::describe_node(context, node),
                ))
        });
        section("Wrong right now", note, cx).children(shared).children(rows)
    }

    fn problem_buttons(&self, context: &str, index: usize, problem: &Problem) -> Vec<Button> {
        let place = problem.place(context);
        let mut buttons = Vec::new();
        let mut add = |label, id, command| buttons.push(self.command_button(label, (id, index), command));
        if let Some(command) = problem.log_command(context) {
            add(if problem.has_crashed { "Log before the crash" } else { "Log" }, "problem-log", command);
        }
        add("Describe", "problem-describe", place.describe(&problem.object()));
        if let Some(pod) = &problem.pod {
            if let Some(container) = &pod.container {
                add("Shell", "problem-shell", place.shell(&pod.name, container));
            }
            if let Some(port) = pod.port.filter(|_| pod.container.is_some()) {
                add("Forward port", "problem-forward", place.forward(&pod.name, port));
            }
        }
        if let Some(owner) = problem.owner.as_ref().filter(|owner| owner.has_rollouts()) {
            add("Restart", "problem-restart", place.restart(&owner.object()));
            add("Undo rollout", "problem-undo", place.undo(&owner.object()));
        }
        let (session, message) = (self.session.clone(), problem.message(context));
        buttons.push(action("Send to agent", ("problem-send", index)).on_click(move |_, _, cx| {
            session.update(cx, |session, cx| session.send_problem(message.clone(), cx));
        }));
        buttons
    }

    fn nodes(&self, context: &str, nodes: &[Node], cx: &App) -> impl IntoElement + use<> {
        let rows = nodes.iter().take(MAX_NODES).enumerate().map(|(index, node)| {
            let is_wrong = !node.problems.is_empty();
            let color = if is_wrong { cx.theme().danger } else { cx.theme().muted_foreground };
            let cordoned = node.is_cordoned.then(|| "Takes no new pods".to_string());
            let state = node.problems.iter().cloned().chain(cordoned).collect::<Vec<_>>().join(", ");
            let tooltip = if node.detail.is_empty() { node.name.clone() } else { node.detail.clone() };
            row(("node", index), tooltip, cx)
                .child(div().size_1p5().flex_none().rounded_full().bg(color))
                .child(div().flex_1().min_w_0().truncate().child(node.name.clone()))
                .child(small(state, cx).text_color(color))
                .child(self.command_button(
                    "Describe",
                    ("node-describe", index),
                    cluster_commands::describe_node(context, &node.name),
                ))
        });
        section("Nodes", cut_note(nodes.len(), MAX_NODES, cx), cx).children(rows)
    }

    /// What nobody notices until it is needed.
    fn findings(&self, context: &str, findings: &[Finding], cx: &App) -> impl IntoElement + use<> {
        let rows = findings.iter().take(MAX_FINDINGS).enumerate().map(|(index, finding)| {
            let color = match finding.is_failing {
                true => theme::host_color(HostColor::Orange, cx),
                false => cx.theme().muted_foreground,
            };
            let kind = finding.object.as_ref().and_then(|object| object.split(['/', '.']).next());
            let kind = kind.map(|kind| small(kind.trim_end_matches('s').to_string(), cx));
            let namespace = finding.object.as_ref().and_then(|_| self.namespace(&finding.namespace, cx));
            let (session, message) = (self.session.clone(), finding.message(context));
            let send = action("Send to agent", ("finding-send", index)).on_click(move |_, _, cx| {
                session.update(cx, |session, cx| session.send_problem(message.clone(), cx));
            });
            let (label, command) = finding.show_command(context);
            let show = self.command_button(label, ("finding-show", index), command);
            let run = finding.run_command(context);
            let run = run.map(|command| self.command_button("Run now", ("finding-run", index), command));
            let buttons = [Some(show), run, Some(send)].into_iter().flatten();
            let tooltip = format!("{}\n{}", finding.object.as_ref().unwrap_or(&finding.name), finding.text);
            let text = small(finding.text.clone(), cx).max_w_full().whitespace_normal().line_clamp(2).text_ellipsis();
            div()
                .flex()
                .flex_col()
                .pb_1p5()
                .child(
                    row(("finding", index), tooltip, cx)
                        .child(div().size_1p5().flex_none().rounded_full().bg(color))
                        .child(div().min_w_0().truncate().child(finding.name.clone()))
                        .children(kind)
                        .children(namespace),
                )
                .child(div().pl_3p5().min_w_0().child(text))
                .child(div().pl_1p5().flex().flex_wrap().children(buttons))
        });
        section("Easily missed", cut_note(findings.len(), MAX_FINDINGS, cx), cx).children(rows)
    }

    fn warnings(&self, warnings: &[Warning], cx: &App) -> impl IntoElement + use<> {
        let rows = warnings.iter().take(MAX_WARNINGS).enumerate().map(|(index, warning)| {
            let others = if warning.others > 0 { format!(" and {} more", warning.others) } else { String::new() };
            let object = format!("{}{others}", warning.object);
            let time = warning.last.map(since);
            let tooltip = format!("{object}\n{}: {} ({} times)", warning.reason, warning.message, warning.count);
            row(("warning", index), tooltip, cx)
                .pr_2()
                .child(div().flex_none().max_w(px(200.0)).truncate().child(object))
                .children(self.namespace(&warning.namespace, cx))
                .child(small(format!("{}: {}", warning.reason, warning.message), cx).flex_1().min_w_0().truncate())
                .children(time.map(|time| small(time, cx)))
        });
        section("Other warnings", cut_note(warnings.len(), MAX_WARNINGS, cx), cx).children(rows)
    }

    /// What was changed lately, because that is often why something is wrong.
    fn rollouts(&self, context: &str, rollouts: &[Rollout], cx: &App) -> impl IntoElement + use<> {
        let rows = rollouts.iter().take(MAX_ROLLOUTS).enumerate().map(|(index, rollout)| {
            let object = rollout.owner.object();
            let place = Place { context: context.into(), namespace: rollout.namespace.clone() };
            let undo = rollout.has_earlier.then(|| place.undo(&object));
            row(("rollout", index), format!("{object}\n{}", rollout.changes), cx)
                .child(div().flex_none().max_w(px(160.0)).truncate().child(rollout.owner.name.clone()))
                .children(self.namespace(&rollout.namespace, cx))
                .child(small(rollout.changes.clone(), cx).flex_1().min_w_0().truncate())
                .child(small(since(rollout.time), cx))
                .children(undo.map(|command| self.command_button("Undo", ("rollout-undo", index), command)))
        });
        section("Changed in the last 24 hours", cut_note(rollouts.len(), MAX_ROLLOUTS, cx), cx).children(rows)
    }

    /// What differs from git. The rest is only counted, because its workloads are listed anyway.
    fn deliveries(&self, context: &str, cluster: &Cluster, cx: &App) -> impl IntoElement + use<> {
        let deliveries = &cluster.deliveries;
        let differing: Vec<_> = deliveries.iter().filter(|it| it.state != DeliveryState::InSync).collect();
        let in_sync = deliveries.len() - differing.len();
        let rows = differing.iter().take(MAX_DELIVERIES).enumerate().map(|(index, delivery)| {
            let color = match delivery.state {
                DeliveryState::Failed => cx.theme().danger,
                DeliveryState::Differs => theme::host_color(HostColor::Orange, cx),
                DeliveryState::Paused | DeliveryState::InSync => cx.theme().muted_foreground,
            };
            let (session, message) = (self.session.clone(), delivery.message(context));
            let send = action("Send to agent", ("delivery-send", index)).on_click(move |_, _, cx| {
                session.update(cx, |session, cx| session.send_problem(message.clone(), cx));
            });
            let describe = delivery.place(context).describe(&delivery.object);
            let refresh = delivery.refresh_command(context);
            let refresh = refresh.map(|it| self.command_button("Look at git now", ("delivery-refresh", index), it));
            let describe = self.command_button("Describe", ("delivery-describe", index), describe);
            let buttons = [Some(describe), refresh, Some(send)].into_iter().flatten();
            let tooltip = [delivery.object.clone(), delivery.detail.clone()];
            let tooltip = tooltip.into_iter().filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n");
            div()
                .flex()
                .flex_col()
                .pb_1p5()
                .child(
                    row(("delivery", index), tooltip, cx)
                        .child(div().size_1p5().flex_none().rounded_full().bg(color))
                        .child(div().min_w_0().truncate().child(delivery.name.clone()))
                        .children(self.namespace(&delivery.namespace, cx))
                        .child(div().flex_none().text_color(color).child(delivery.status.clone()))
                        .children(delivery.revision.clone().map(|name| small(name, cx).min_w_0().truncate())),
                )
                .when(!delivery.detail.is_empty(), |column| {
                    let detail = small(delivery.detail.clone(), cx)
                        .max_w_full()
                        .whitespace_normal()
                        .line_clamp(2)
                        .text_ellipsis();
                    column.child(div().pl_3p5().min_w_0().child(detail))
                })
                .child(div().pl_1p5().flex().flex_wrap().children(buttons))
        });
        let note = match (cut_note(differing.len(), MAX_DELIVERIES, cx), in_sync) {
            (Some(note), _) => Some(note),
            (None, 0) => None,
            (None, count) => Some(small(format!("{count} in sync"), cx).into_any_element()),
        };
        let is_cut = cluster.are_deliveries_cut;
        let cut =
            is_cut.then(|| small("There are more that weren’t looked at, or couldn’t be read.".into(), cx).pl_1p5());
        section("Argo CD and Flux", note, cx).children(rows).children(cut)
    }

    fn workloads(&self, context: &str, workloads: &[Workload], cx: &App) -> impl IntoElement + use<> {
        let rows = workloads.iter().take(MAX_WORKLOADS).enumerate().map(|(index, workload)| {
            let object = workload.owner.object();
            let place = Place { context: context.into(), namespace: workload.namespace.clone() };
            let ready = small(format!("{} of {}", workload.ready, workload.wanted), cx);
            let color = theme::host_color(HostColor::Orange, cx);
            let version = workload
                .version()
                .map(|version| small(version.to_string(), cx).flex_none().max_w(px(140.0)).truncate());
            let tooltip = std::iter::once(&object).chain(&workload.images).cloned().collect::<Vec<_>>().join("\n");
            row(("workload", index), tooltip, cx)
                .child(div().flex_1().min_w_0().truncate().child(workload.owner.name.clone()))
                .children(self.namespace(&workload.namespace, cx))
                .children(version)
                .child(ready.when(!workload.is_complete(), |ready| ready.text_color(color)))
                .child(self.command_button("Log", ("workload-log", index), place.workload_log(workload)))
                .child(self.command_button("Restart", ("workload-restart", index), place.restart(&object)))
                .child(self.command_button("Undo", ("workload-undo", index), place.undo(&object)))
        });
        section("Workloads", cut_note(workloads.len(), MAX_WORKLOADS, cx), cx).children(rows)
    }

    fn pods(&self, context: &str, pods: &[Pod], cx: &App) -> impl IntoElement + use<> {
        let rows = pods.iter().take(MAX_PODS).enumerate().map(|(index, pod)| {
            let object = format!("pod/{}", pod.name);
            let place = Place { context: context.into(), namespace: pod.namespace.clone() };
            let container = pod.container.as_deref();
            let log = place.log(&object, container, false);
            let shell = container
                .map(|container| self.command_button("Shell", ("pod-shell", index), place.shell(&pod.name, container)));
            let forward = pod
                .port
                .map(|port| self.command_button("Forward", ("pod-forward", index), place.forward(&pod.name, port)));
            let mut tooltip = format!(
                "{}\n{} of {} containers ready, {} restarts",
                pod.name, pod.ready, pod.containers, pod.restarts
            );
            if let Some(part) = pod.usage.and_then(|usage| usage.part_of_limit) {
                tooltip += &format!("\nUses {part}% of its memory limit");
            }
            let usage = pod.usage.map(|usage| {
                let is_near = usage.is_near_limit();
                small(format!("{}m, {}", usage.processor, size(usage.memory)), cx)
                    .when(is_near, |text| text.text_color(theme::host_color(HostColor::Orange, cx)))
            });
            row(("pod", index), tooltip, cx)
                .child(div().flex_1().min_w_0().truncate().child(pod.name.clone()))
                .children(usage)
                .children(self.namespace(&pod.namespace, cx))
                .child(self.command_button("Log", ("pod-log", index), log))
                .children(shell)
                .children(forward)
        });
        section("Pods", cut_note(pods.len(), MAX_PODS, cx), cx).children(rows)
    }

    fn command_button(&self, label: &'static str, id: (&'static str, usize), command: String) -> Button {
        let session = self.session.clone();
        action(label, id).tooltip(format!("Puts “{command}” at the prompt")).on_click(move |_, window, cx| {
            session.update(cx, |session, cx| session.suggest(&command, window, cx));
        })
    }

    fn content(&self, context: &str, cluster: &Cluster, cx: &App) -> impl IntoElement + use<> {
        let wrong = div()
            .flex_1()
            .min_w(px(320.0))
            .flex()
            .flex_col()
            .gap_5()
            .when(!cluster.problems.is_empty(), |list| list.child(self.problems(context, cluster, cx)))
            .when(!cluster.nodes.is_empty(), |list| list.child(self.nodes(context, &cluster.nodes, cx)))
            .when(!cluster.findings.is_empty(), |list| list.child(self.findings(context, &cluster.findings, cx)))
            .when(!cluster.warnings.is_empty(), |list| list.child(self.warnings(&cluster.warnings, cx)));
        let running = div()
            .flex_1()
            .min_w(px(320.0))
            .flex()
            .flex_col()
            .gap_5()
            .when(!cluster.rollouts.is_empty(), |list| list.child(self.rollouts(context, &cluster.rollouts, cx)))
            .when(!cluster.deliveries.is_empty() || cluster.are_deliveries_cut, |list| {
                list.child(self.deliveries(context, cluster, cx))
            })
            .when(!cluster.workloads.is_empty(), |list| list.child(self.workloads(context, &cluster.workloads, cx)))
            .when(!cluster.pods.is_empty(), |list| list.child(self.pods(context, &cluster.pods, cx)));
        let has_wrong = !cluster.problems.is_empty()
            || !cluster.nodes.is_empty()
            || !cluster.findings.is_empty()
            || !cluster.warnings.is_empty();
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_start()
            .gap_6()
            .when(has_wrong, |row| row.child(wrong))
            .child(running)
    }
}

impl RenderOnce for ClusterPane {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        self.monitor.update(cx, |monitor, _| monitor.mark_drawn());
        let header = self.header(cx);
        let monitor = self.monitor.read(cx);
        let context = monitor.context().map(|context| context.name.clone());
        let cluster = monitor.cluster().filter(|_| context.is_some());
        let error = monitor.error().map(|error| {
            let retried = self.monitor.clone();
            div()
                .flex_none()
                .flex()
                .items_start()
                .gap_3()
                .child(div().flex_1().min_w_0().text_color(cx.theme().danger).child(error.to_string()))
                .child(
                    Button::new("retry-cluster")
                        .small()
                        .label("Try again")
                        .on_click(move |_, _, cx| retried.update(cx, |monitor, cx| monitor.refresh(cx))),
                )
        });
        let waiting = match (&context, cluster) {
            _ if error.is_some() => None,
            (_, Some(_)) => None,
            _ if monitor.is_looking() => Some("Looking…"),
            (None, _) => Some("No cluster is chosen. Choose one with “kubectl config use-context”, and refresh."),
            _ => None,
        };
        let notes = self.notes(cluster, cx).into_iter().map(|note| small(note, cx).whitespace_normal());
        div().size_full().flex().flex_col().child(header).child(
            div()
                .id("cluster")
                .flex_1()
                .min_h_0()
                .p_3()
                .flex()
                .flex_col()
                .gap_4()
                .overflow_y_scroll()
                .children(context.as_ref().map(|context| self.choices(context, cx)))
                .when(context.is_none(), |pane| pane.children(self.others_button(cx).map(|button| div().child(button))))
                .children(self.others(cx))
                .children(error)
                .children(cluster.map(|cluster| self.summary(cluster, cx)))
                .children(notes.collect::<Vec<_>>())
                .children(waiting.map(|text| small(text.into(), cx).whitespace_normal()))
                .children(context.as_ref().zip(cluster).map(|(context, cluster)| self.content(context, cluster, cx))),
        )
    }
}

/// How a cluster is marked for which the user wants to be asked.
pub(super) fn protected_color(cx: &App) -> Hsla {
    theme::host_color(HostColor::Orange, cx)
}

/// How long ago this was, which is given in seconds since 1970.
fn since(time: i64) -> String {
    let time = Duration::from_secs(u64::try_from(time).unwrap_or(0));
    ui::age(SystemTime::UNIX_EPOCH.checked_add(time).unwrap_or(SystemTime::UNIX_EPOCH))
}

fn cut_note(count: usize, shown: usize, cx: &App) -> Option<AnyElement> {
    (count > shown).then(|| small(format!("{shown} of {count}"), cx).into_any_element())
}
