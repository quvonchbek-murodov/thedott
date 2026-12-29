use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::{HostColor, SshHost};
use thedott_core::services::host_command::{self, Outcome};
use thedott_core::services::risky_commands::{self, may_reach};
use thedott_core::services::{SshConnection, cloud_commands, cluster_commands, host_follow};

use crate::settings::Settings;
use crate::ui::{self, icon_button};
use crate::{prompt, theme};

/// How many hosts are asked at the same time.
const WORKERS: usize = 8;
const NO_FOLDER: &str = "Other hosts";

/// A host with the login of an open terminal, if there is one.
pub struct Target {
    pub host: SshHost,
    pub login: Option<Arc<SshConnection>>,
    pub is_chosen: bool,
}

enum Progress {
    Running,
    Done(Outcome),
}

/// A command is to be put at the prompt of a new terminal on this Mac. It follows the hosts when the user runs it.
pub struct Follow(pub String);

/// There are no hosts yet, and the user wants to save one.
pub struct AddHost;

/// Runs a command on several hosts, and puts together those that answer the same.
pub struct HostCommandDialog {
    targets: Vec<Target>,
    command: Entity<InputState>,
    /// The places of the hosts in `targets`, with how far they are.
    progress: Vec<(usize, Progress)>,
    is_cancelled: Arc<AtomicBool>,
    workers: Vec<Task<()>>,
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for HostCommandDialog {}
impl EventEmitter<Follow> for HostCommandDialog {}
impl EventEmitter<AddHost> for HostCommandDialog {}

impl HostCommandDialog {
    pub fn new(targets: Vec<Target>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let command = cx.new(|cx| InputState::new(window, cx).placeholder("Command, such as uptime"));
        cx.subscribe_in(&command, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.confirm(Self::start, window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        })
        .detach();
        let focus = cx.focus_handle();
        // Without hosts the field isn’t shown.
        if targets.is_empty() {
            focus.focus(window, cx);
        } else {
            command.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.on_release(|this, _| this.is_cancelled.store(true, Ordering::Relaxed)).detach();
        Self { targets, command, progress: Vec::new(), is_cancelled: Arc::default(), workers: Vec::new(), focus }
    }

    fn is_running(&self) -> bool {
        self.progress.iter().any(|(_, progress)| matches!(progress, Progress::Running))
    }

    fn chosen(&self) -> Vec<usize> {
        (0..self.targets.len()).filter(|index| self.targets[*index].is_chosen).collect()
    }

    /// Goes on with the command and the chosen hosts, after a question if it is risky on one of them.
    fn confirm(
        &mut self,
        go_on: fn(&mut Self, String, Vec<usize>, &mut Window, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let command = self.command.read(cx).value().trim().to_string();
        let chosen = self.chosen();
        if command.is_empty() || chosen.is_empty() || self.is_running() {
            return;
        }
        let (risks, aws_risks) = (cluster_commands::risks(&command), cloud_commands::aws_risks(&command));
        let settings = Settings::get(cx);
        let is_protected = |host: &SshHost| {
            let (contexts, profiles) =
                (settings.protected_contexts.get(&host.summary()), settings.protected_profiles.get(&host.summary()));
            host.is_protected
                || contexts.is_some_and(|contexts| may_reach(&risks, contexts))
                || profiles.is_some_and(|profiles| may_reach(&aws_risks, profiles))
        };
        let protected = chosen.iter().filter(|index| is_protected(&self.targets[**index].host)).count();
        let Some(risk) = risky_commands::risk(&command).filter(|_| protected > 0) else {
            return go_on(self, command, chosen, window, cx);
        };
        let question = if chosen.len() == 1 {
            format!("Run this on {}?", self.targets[chosen[0]].host.display_name())
        } else {
            format!("Run this on {} hosts?", chosen.len())
        };
        // As at the prompt, Return cancels.
        let answers = [PromptButton::cancel("Cancel"), PromptButton::new("Run")];
        let detail = format!("{risk}\n\n{command}");
        let answer = window.prompt(PromptLevel::Warning, &question, Some(&detail), &answers, cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                // Fails only if the dialog has closed.
                let _ = this.update_in(cx, |this, window, cx| go_on(this, command, chosen, window, cx));
            }
        })
        .detach();
    }

    fn follow(&mut self, command: String, chosen: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let hosts: Vec<_> = self.targets.iter().map(|target| (target.host.clone(), target.login.clone())).collect();
        let prepared = cx.background_executor().spawn(async move { host_follow::prepare(&hosts, &chosen, &command) });
        cx.spawn_in(window, async move |this, cx| {
            let prepared = prepared.await;
            // Fails only if the dialog has closed.
            let _ = this.update_in(cx, |_, window, cx| match prepared {
                Ok(command) => cx.emit(Follow(command)),
                Err(error) => prompt::show_error("The hosts can’t be followed", &error.to_string(), window, cx),
            });
        })
        .detach();
    }

    fn start(&mut self, command: String, chosen: Vec<usize>, _: &mut Window, cx: &mut Context<Self>) {
        self.is_cancelled = Arc::default();
        self.progress = chosen.iter().map(|index| (*index, Progress::Running)).collect();
        let count = WORKERS.min(chosen.len());
        // Shared, so that a host that doesn’t answer holds up no other.
        let waiting = Rc::new(RefCell::new(VecDeque::from(chosen)));
        let workers = (0..count).map(|_| {
            let (command, is_cancelled, waiting) = (command.clone(), self.is_cancelled.clone(), waiting.clone());
            cx.spawn(async move |this, cx| {
                loop {
                    let Some(index) = waiting.borrow_mut().pop_front() else { return };
                    let Ok((host, login)) = this.read_with(cx, |this, _| {
                        let target = &this.targets[index];
                        (target.host.clone(), target.login.clone())
                    }) else {
                        return;
                    };
                    let (command, is_cancelled) = (command.clone(), is_cancelled.clone());
                    let outcome = cx.background_executor().spawn(async move {
                        if is_cancelled.load(Ordering::Relaxed) {
                            return Outcome::Unreachable("It was stopped.".into());
                        }
                        host_command::run(&host, login.as_ref(), &command, &is_cancelled)
                            .unwrap_or_else(|error| Outcome::Unreachable(error.to_string()))
                    });
                    let outcome = outcome.await;
                    let shown = this.update(cx, |this, cx| {
                        if let Some((_, progress)) = this.progress.iter_mut().find(|(place, _)| *place == index) {
                            *progress = Progress::Done(outcome);
                        }
                        cx.notify();
                    });
                    if shown.is_err() {
                        return;
                    }
                }
            })
        });
        self.workers = workers.collect();
        cx.notify();
    }

    /// The outcomes with the hosts that had them, those of most hosts first.
    fn groups(&self) -> Vec<(&Outcome, Vec<usize>)> {
        let mut groups: Vec<(&Outcome, Vec<usize>)> = Vec::new();
        for (index, progress) in &self.progress {
            let Progress::Done(outcome) = progress else { continue };
            match groups.iter_mut().find(|(known, _)| *known == outcome) {
                Some((_, hosts)) => hosts.push(*index),
                None => groups.push((outcome, vec![*index])),
            }
        }
        groups.sort_by_key(|(_, hosts)| std::cmp::Reverse(hosts.len()));
        groups
    }

    fn choose(&mut self, indexes: &[usize], is_chosen: bool, cx: &mut Context<Self>) {
        for index in indexes {
            self.targets[*index].is_chosen = is_chosen;
        }
        cx.notify();
    }

    fn hosts(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut folders: Vec<(&str, Vec<usize>)> = Vec::new();
        for (index, target) in self.targets.iter().enumerate() {
            let folder = target.host.folder.as_str();
            match folders.iter_mut().find(|(name, _)| *name == folder) {
                Some((_, hosts)) => hosts.push(index),
                None => folders.push((folder, vec![index])),
            }
        }
        // Hosts without a folder come last.
        folders.sort_by_key(|(name, _)| name.is_empty());
        let muted = cx.theme().muted_foreground;
        let lists = folders.into_iter().enumerate().map(|(place, (name, indexes))| {
            let are_all_chosen = indexes.iter().all(|index| self.targets[*index].is_chosen);
            let name = if name.is_empty() { NO_FOLDER.to_string() } else { name.to_string() };
            let hosts = indexes.iter().map(|index| {
                let (index, target) = (*index, &self.targets[*index]);
                Checkbox::new(("host", index))
                    .label(target.host.display_name().to_string())
                    .checked(target.is_chosen)
                    .on_click(cx.listener(move |this, is_on: &bool, _, cx| this.choose(&[index], *is_on, cx)))
            });
            let hosts: Vec<_> = hosts.collect();
            let folder = Checkbox::new(("folder", place))
                .label(name)
                .text_color(muted)
                .checked(are_all_chosen)
                .on_click(cx.listener(move |this, is_on: &bool, _, cx| this.choose(&indexes, *is_on, cx)));
            div().flex().flex_col().gap_2().child(folder).child(div().pl_5().flex().flex_col().gap_2().children(hosts))
        });
        div()
            .id("hosts")
            .w(px(200.0))
            .flex_none()
            .h_full()
            .pr_3()
            .flex()
            .flex_col()
            .gap_4()
            .overflow_y_scroll()
            .children(lists.collect::<Vec<_>>())
    }

    fn results(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let names = |indexes: &[usize]| {
            let names: Vec<_> = indexes.iter().map(|index| self.targets[*index].host.display_name()).collect();
            names.join(", ")
        };
        let groups = self.groups().into_iter().enumerate().map(|(place, (outcome, indexes))| {
            let (result, color, output) = match outcome {
                Outcome::Finished { status: Some(0), output } => ("Done".into(), HostColor::Green, output),
                Outcome::Finished { status: Some(status), output } => {
                    (format!("Exit status {status}"), HostColor::Red, output)
                }
                Outcome::Finished { status: None, output } => ("Ended by a signal".into(), HostColor::Red, output),
                Outcome::Interrupted(text) => ("Interrupted".into(), HostColor::Orange, text),
                Outcome::Unreachable(reason) => ("Not run".into(), HostColor::Orange, reason),
            };
            let copied = output.clone();
            let is_text = matches!(outcome, Outcome::Unreachable(_));
            let body = if output.is_empty() { "No output".to_string() } else { output.clone() };
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().size_1p5().flex_none().rounded_full().bg(theme::host_color(color, cx)))
                        .child(div().flex_1().min_w_0().font_weight(FontWeight::MEDIUM).child(names(&indexes)))
                        .child(div().flex_none().text_size(theme::SMALL_TEXT).text_color(muted).child(result))
                        .child(
                            icon_button(("copy-output", place), IconName::Copy, "Copy output")
                                .disabled(output.is_empty())
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                                }),
                        ),
                )
                .child(
                    div()
                        .id(("output", place))
                        .max_h(px(220.0))
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .rounded(theme::CONTROL_RADIUS)
                        .bg(cx.theme().muted)
                        .text_size(theme::SMALL_TEXT)
                        .when(!is_text, |output| output.font_family(cx.theme().mono_font_family.clone()))
                        .when(output.is_empty(), |output| output.text_color(muted))
                        .child(body),
                )
        });
        let groups: Vec<_> = groups.collect();
        let waiting: Vec<usize> = self
            .progress
            .iter()
            .filter(|(_, progress)| matches!(progress, Progress::Running))
            .map(|(index, _)| *index)
            .collect();
        let hint = "Hosts with the same answer are shown together. Each host needs a key, or a terminal that is connected to it.";
        div()
            .id("results")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_4()
            .overflow_y_scroll()
            .children(groups)
            .when(!waiting.is_empty(), |list| {
                list.child(div().flex_none().text_color(muted).child(format!("Running on {}…", names(&waiting))))
            })
            .when(self.progress.is_empty(), |list| list.child(div().text_color(muted).child(hint)))
    }
}

impl Focusable for HostCommandDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for HostCommandDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.chosen().len();
        let is_running = self.is_running();
        let can_run = count > 0 && !self.command.read(cx).value().trim().is_empty();
        let label = match count {
            0 => "Run".into(),
            1 => "Run on 1 host".into(),
            _ => format!("Run on {count} hosts"),
        };
        let run = if is_running {
            Button::new("stop").label("Stop").on_click(cx.listener(|this, _, _, cx| {
                this.is_cancelled.store(true, Ordering::Relaxed);
                cx.notify();
            }))
        } else {
            let run = Button::new("run").primary().label(label).disabled(!can_run);
            run.on_click(cx.listener(|this, _, window, cx| this.confirm(Self::start, window, cx)))
        };
        let is_too_many = count > host_follow::MOST_HOSTS;
        let follow = Button::new("follow")
            .label("Follow in a terminal")
            .tooltip(if is_too_many {
                format!("Choose at most {} hosts", host_follow::MOST_HOSTS)
            } else {
                "For commands that don’t end, such as tail -F. You press Return to start it.".into()
            })
            .disabled(!can_run || is_running || is_too_many)
            .on_click(cx.listener(|this, _, window, cx| this.confirm(Self::follow, window, cx)));
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::dialog_header("Run on several hosts", cx.listener(|_, _, _, cx| cx.emit(DismissEvent))));
        if self.targets.is_empty() {
            let add =
                Button::new("add-host").label("Add a host…").on_click(cx.listener(|_, _, _, cx| cx.emit(AddHost)));
            let detail = "Those in your SSH config are found by themselves.";
            let state = ui::empty_state(IconName::Server, "No hosts", detail, cx);
            let state = div().flex().flex_col().items_center().py_6().child(state).child(add);
            return ui::dialog(px(480.0), content.child(state), cx).into_any_element();
        }
        let content = content
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(Input::new(&self.command)),
                    )
                    .child(follow)
                    .child(run),
            )
            .child(div().h(px(420.0)).flex().gap_4().child(self.hosts(cx)).child(self.results(cx)));
        ui::dialog(px(820.0), content, cx).into_any_element()
    }
}
