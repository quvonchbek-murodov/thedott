use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::coding_agents::CodingAgent;
use thedott_core::services::command_history::is_private;
use thedott_core::services::{SshConnection, coding_agents, worktree_ports, worktrees};

use crate::session::Attempt;
use crate::settings::{DEFAULT_AGENT, Settings};
use crate::{theme, ui};

pub enum AgentDialogEvent {
    Close,
    /// Agents are to be started, each in a new terminal.
    Start(Vec<NewAgent>),
    /// This has been written so far.
    Write(String),
}

pub struct NewAgent {
    pub directory: String,
    pub command: String,
    /// For the terminal, if the folder is new.
    pub name: Option<String>,
    /// If others get the same task.
    pub attempt: Option<Attempt>,
}

/// More could hardly be compared, and all of them work at the same time.
const MOST_AGENTS: usize = 5;

/// Where the agent is to work.
pub struct Place {
    pub connection: Option<Arc<SshConnection>>,
    pub directory: String,
    /// The repository, if it is in one.
    pub project: Option<String>,
    /// The agent that is at work there already.
    pub running: Option<&'static CodingAgent>,
}

/// What the agent is started for. The later ones come with a request, which the user can change.
pub enum Purpose {
    /// With what the user wrote before closing the dialog.
    Task(String),
    /// To do something about what is shown in the app, such as problems of a server.
    Sent(String),
    /// To look at the work of another agent.
    Review(String),
    /// To go on with the work of another agent.
    HandOver(String),
}

/// Asks what an agent should do, and starts it in a folder of its own if the user wants that.
pub struct AgentDialog {
    place: Place,
    request: Entity<TextareaState>,
    command: Entity<InputState>,
    /// The commands of further agents that get the same task.
    others: Vec<String>,
    branch: Entity<InputState>,
    /// What has to run in a new folder before the agent starts.
    setup: Entity<InputState>,
    title: &'static str,
    /// It has to do with the work of another agent, so it needs the same folder.
    follows_other: bool,
    has_own_folder: bool,
    /// Its programs are told to use ports that no other worktree has.
    has_own_port: bool,
    error: Option<String>,
    is_creating: bool,
}

impl EventEmitter<AgentDialogEvent> for AgentDialog {}

impl AgentDialog {
    pub fn new(place: Place, purpose: Purpose, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = Settings::get(cx);
        let follows_other = matches!(purpose, Purpose::Review(_) | Purpose::HandOver(_));
        // A copy would only have what is committed.
        let has_own_folder = place.project.is_some() && matches!(purpose, Purpose::Task(_));
        let is_task = matches!(purpose, Purpose::Task(_));
        let has_own_port = place.project.as_ref().is_some_and(|project| settings.port_projects.contains(project));
        let (title, text, command) = match purpose {
            Purpose::Task(request) | Purpose::Sent(request) => {
                ("New agent task", request, settings.agent_command.clone())
            }
            Purpose::Review(request) => ("Second opinion", request, settings.reviewer_command.clone()),
            Purpose::HandOver(request) => {
                let command = other_command(&settings.reviewer_command, place.running);
                ("Go on with another agent", request, command)
            }
        };
        let request = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 10)
                .placeholder("What should it do? You can also tell it later.")
                .default_value(text.clone())
        });
        let command = cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_AGENT).default_value(command));
        let branch = cx.new(|cx| InputState::new(window, cx).placeholder("Name of the new branch"));
        let setup = place.project.as_ref().and_then(|project| Settings::get(cx).setup_commands.get(project));
        let setup = setup.cloned().unwrap_or_default();
        let setup =
            cx.new(|cx| InputState::new(window, cx).placeholder("Run first, such as npm install").default_value(setup));
        cx.subscribe_in(&request, window, move |this, input, event: &InputEvent, window, cx| match event {
            // Return alone starts a new line.
            InputEvent::PressEnter { secondary: true, .. } => this.start(cx),
            InputEvent::Change => {
                this.suggest_branch(window, cx);
                this.forget_error(cx);
                if is_task {
                    cx.emit(AgentDialogEvent::Write(input.read(cx).value().to_string()));
                }
            }
            _ => {}
        })
        .detach();
        for input in [&command, &branch, &setup] {
            cx.subscribe_in(input, window, |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::PressEnter { .. } => this.start(cx),
                InputEvent::Change => this.forget_error(cx),
                _ => {}
            })
            .detach();
        }
        request.update(cx, |input, cx| {
            input.focus(window, cx);
            if is_task {
                input.set_cursor_position(ui::end_of(&text), window, cx);
            }
        });
        let mut this = Self {
            place,
            request,
            command,
            others: Vec::new(),
            branch,
            setup,
            title,
            follows_other,
            has_own_folder,
            has_own_port,
            error: None,
            is_creating: false,
        };
        this.suggest_branch(window, cx);
        this
    }

    fn suggest_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = worktrees::branch_name(&self.request.read(cx).value());
        let hint = if name.is_empty() { "Name of the new branch".into() } else { name };
        self.branch.update(cx, |input, cx| input.set_placeholder(hint, window, cx));
    }

    fn forget_error(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.is_creating {
            return;
        }
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let request = self.request.read(cx).value().trim().to_string();
        let (mut command, mut branch, setup) = (text(&self.command), text(&self.branch), text(&self.setup));
        if command.is_empty() {
            command = DEFAULT_AGENT.into();
        }
        // Settings are kept as plain text, like the history of commands.
        if !is_private(&command) {
            let follows_other = self.follows_other;
            Settings::update(cx, |settings| match follows_other {
                true => settings.reviewer_command = command.clone(),
                false => settings.agent_command = command.clone(),
            });
        }
        let mut commands = vec![command];
        if self.has_own_folder {
            commands.extend(self.others.iter().cloned());
        }
        if !request.is_empty() && !commands.iter().all(|command| coding_agents::takes_request(command)) {
            cx.write_to_clipboard(ClipboardItem::new_string(request.clone()));
        }
        let directory = self.place.directory.clone();
        if !self.has_own_folder {
            let command = coding_agents::start_command(&commands[0], &request);
            return cx.emit(AgentDialogEvent::Start(vec![NewAgent { directory, command, name: None, attempt: None }]));
        }
        if branch.is_empty() {
            branch = worktrees::branch_name(&request);
        }
        if branch.is_empty() {
            self.error = Some("Say what to do, or give the branch a name.".into());
            return cx.notify();
        }
        if let Some(project) = self.place.project.clone().filter(|_| !is_private(&setup)) {
            Settings::update(cx, |settings| {
                if setup.is_empty() {
                    settings.setup_commands.remove(&project);
                } else {
                    settings.setup_commands.insert(project, setup.clone());
                }
            });
        }
        let has_own_port = self.has_own_port && self.can_have_port();
        if let Some(project) = self.place.project.clone().filter(|_| self.can_have_port())
            && has_own_port != Settings::get(cx).port_projects.contains(&project)
        {
            Settings::update(cx, |settings| {
                if has_own_port {
                    settings.port_projects.insert(project);
                } else {
                    settings.port_projects.remove(&project);
                }
            });
        }
        // The agent comes first, because the ends of long names are cut off in the sidebar.
        let branches = match commands.len() {
            1 => vec![branch.clone()],
            _ => coding_agents::distinct_names(&commands).iter().map(|name| format!("{name}/{branch}")).collect(),
        };
        let start = move |command: &String| {
            let command = coding_agents::start_command(command, &request);
            // The agent only starts if this has worked.
            if setup.is_empty() { command } else { format!("{setup} && {command}") }
        };
        let commands: Vec<_> = commands.iter().map(start).collect();
        let connection = self.place.connection.clone();
        self.is_creating = true;
        cx.spawn(async move |this, cx| {
            let added = cx.background_executor().spawn({
                let (connection, directory) = (connection.clone(), directory.clone());
                async move { worktrees::add_all(connection.as_deref(), &directory, &branches) }
            });
            let added = added.await;
            let made = added.as_ref().ok().cloned();
            let paths = made.iter().flatten().map(|worktree| worktree.path.clone()).collect::<Vec<_>>();
            let ports = match has_own_port && !paths.is_empty() {
                true => {
                    // Making the worktrees takes a while, and another window may have made some too.
                    let known_ports = cx.update(|cx| Settings::get(cx).worktree_ports.clone());
                    let assigning = async move { worktree_ports::assigned(&known_ports, &paths) };
                    Some(cx.background_executor().spawn(assigning).await)
                }
                false => None,
            };
            let shown = this.update(cx, |this, cx| {
                this.is_creating = false;
                match added {
                    Ok(worktrees) => {
                        // The terminals look there when they start.
                        if let Some(ports) = ports {
                            Settings::update(cx, |settings| settings.worktree_ports = ports);
                        } else if worktrees.iter().any(|new| Settings::get(cx).worktree_ports.contains_key(&new.path)) {
                            // An earlier worktree in the same folder had one.
                            Settings::update(cx, |settings| {
                                settings.worktree_ports.retain(|path, _| worktrees.iter().all(|new| new.path != *path));
                            });
                        }
                        let has_others = worktrees.len() > 1;
                        let agents = worktrees.into_iter().zip(commands).map(|(worktree, command)| {
                            let attempt = has_others.then(|| Attempt {
                                task: branch.clone(),
                                path: worktree.path.clone(),
                                branch: worktree.branch.clone(),
                                start: worktree.start,
                                origin: directory.clone(),
                            });
                            NewAgent { directory: worktree.path, command, name: Some(worktree.branch), attempt }
                        });
                        cx.emit(AgentDialogEvent::Start(agents.collect()));
                    }
                    Err(error) => this.error = Some(error.to_string()),
                }
                cx.notify();
            });
            // The user has closed the dialog in the meantime.
            if let (Err(_), Some(made)) = (shown, made) {
                let background = cx.background_executor().clone();
                background.spawn(async move { worktrees::undo(connection.as_deref(), &made) }).await;
            }
        })
        .detach();
        cx.notify();
    }

    /// Only a terminal on this Mac can be told.
    fn can_have_port(&self) -> bool {
        self.has_own_folder && self.place.connection.is_none()
    }

    fn agents(&self) -> impl IntoElement + use<> {
        let command = self.command.clone();
        Button::new("agents").label("Agents").dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            coding_agents::AGENTS.iter().fold(menu, |menu, agent| {
                let command = command.clone();
                menu.item(PopupMenuItem::new(agent.name).on_click(move |_, window, cx| {
                    command.update(cx, |input, cx| input.set_value(agent.command, window, cx));
                }))
            })
        })
    }

    /// Further agents for the same task, whose results can be compared.
    fn others(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let add = Button::new("add-agent").small().label("Give it to another agent too").dropdown_caret(true);
        let add = add.disabled(self.others.len() + 1 >= MOST_AGENTS).dropdown_menu(move |menu, _, _| {
            coding_agents::AGENTS.iter().fold(menu, |menu, agent| {
                let this = this.clone();
                menu.item(PopupMenuItem::new(agent.name).on_click(move |_, _, cx| {
                    // Fails only if the dialog has closed.
                    let _ = this.update(cx, |this, cx| {
                        this.others.push(agent.command.into());
                        cx.notify();
                    });
                }))
            })
        });
        let chosen = self.others.iter().enumerate().map(|(index, command)| {
            div()
                .flex()
                .items_center()
                .pl_2()
                .rounded(theme::CONTROL_RADIUS)
                .border_1()
                .border_color(cx.theme().border)
                .text_size(theme::SMALL_TEXT)
                .child(command.clone())
                .child(ui::icon_button(("drop-agent", index), IconName::X, "Remove").on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.others.remove(index);
                        cx.notify();
                    },
                )))
        });
        div().flex().flex_wrap().items_center().gap_2().children(chosen).child(add)
    }

    fn note(&self, cx: &App) -> Option<&'static str> {
        let command = self.command.read(cx).value().to_string();
        let others = self.others.iter().filter(|_| self.has_own_folder);
        let mut commands = std::iter::once(&command).chain(others).filter(|command| !command.is_empty());
        if !self.request.read(cx).value().trim().is_empty()
            && !commands.all(|command| coding_agents::takes_request(command))
        {
            return Some("Not every agent can start with a request, so it is copied for you to paste.");
        }
        (self.has_own_folder && !self.others.is_empty()).then_some(
            "Each agent does the whole task in its own copy. Compare the results with Agent › Compare Attempts.",
        )
    }
}

/// `preferred`, or another one if that is the agent that is `running`, which may have reached its limit.
fn other_command(preferred: &str, running: Option<&CodingAgent>) -> String {
    let is_running = |agent: &CodingAgent| running.is_some_and(|running| running.command == agent.command);
    match coding_agents::agent_in(preferred) {
        Some(agent) if is_running(agent) => {
            let mut others = coding_agents::AGENTS.iter().filter(|agent| !is_running(agent));
            others.next().map_or(preferred, |agent| agent.command).into()
        }
        _ => preferred.into(),
    }
}

impl Render for AgentDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let (is_busy, is_repository) = (self.is_creating, self.place.project.is_some());
        let explanation = if is_repository {
            "A new branch from the last commit, in a folder beside this one, with your .env files."
        } else {
            "This needs a folder in a git repository."
        };
        let message = self.error.clone().map(|error| (error, cx.theme().danger));
        let message = message.or_else(|| self.note(cx).map(|note| (note.into(), muted)));
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::dialog_title(self.title))
            .child(Textarea::new(&self.request))
            .child(div().flex().gap_2().child(Input::new(&self.command)).child(self.agents()))
            .children(self.has_own_folder.then(|| self.others(cx)))
            .children((!self.follows_other).then(|| {
                div()
                    .mt_1()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child("Work in its own copy")
                            .child(div().text_size(theme::SMALL_TEXT).text_color(muted).child(explanation)),
                    )
                    .child(ui::switch("own-folder").checked(self.has_own_folder).disabled(!is_repository).on_click(
                        cx.listener(|this, is_on: &bool, _, cx| {
                            this.has_own_folder = *is_on;
                            cx.notify();
                        }),
                    ))
            }))
            .children(
                self.has_own_folder
                    .then(|| div().flex().gap_2().child(Input::new(&self.branch)).child(Input::new(&self.setup))),
            )
            .children(self.can_have_port().then(|| {
                let explanation = "Sets PORT in its terminal, so that its dev server doesn’t clash with others.";
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child("Use its own port")
                            .child(div().text_size(theme::SMALL_TEXT).text_color(muted).child(explanation)),
                    )
                    .child(ui::switch("own-port").checked(self.has_own_port).on_click(cx.listener(
                        |this, is_on: &bool, _, cx| {
                            this.has_own_port = *is_on;
                            cx.notify();
                        },
                    )))
            }))
            .children(message.map(|(text, color)| div().text_size(theme::SMALL_TEXT).text_color(color).child(text)))
            .child(
                div()
                    .mt_1()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel")
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AgentDialogEvent::Close))),
                    )
                    .child(
                        Button::new("start")
                            .small()
                            .primary()
                            .label(if is_busy { "Creating…" } else { "Start  ⌘↩" })
                            .disabled(is_busy)
                            .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                    ),
            );
        ui::dialog(px(520.0), content, cx)
    }
}
