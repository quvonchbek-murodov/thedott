mod exposed;

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::services::agent_setup::exposed::{self as secrets, Exposed};
use thedott_core::services::agent_setup::hooks::{self, AgentHooks, Hook};
use thedott_core::services::agent_setup::instructions::{self, InstructionFile, Instructions};
use thedott_core::services::agent_setup::rights::{self, AgentRights, Decision, Rule};
use thedott_core::services::agent_setup::servers::{self, AgentServers, ToolServer};
use thedott_core::services::agent_setup::skills::{self, AgentSkills, Skill};
use thedott_core::services::kubectl::Environment;
use thedott_core::services::{FileService, SshConnection};

use crate::{theme, ui};

pub enum AgentSetupDialogEvent {
    Close,
    /// With the line to go to.
    Open(String, Option<usize>),
    /// Puts a command at the prompt.
    Propose(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Instructions,
    Skills,
    Servers,
    Hooks,
    Rights,
}

impl Part {
    const ALL: [Self; 5] = [Self::Instructions, Self::Skills, Self::Servers, Self::Hooks, Self::Rights];

    fn label(self) -> &'static str {
        match self {
            Self::Instructions => "Instructions",
            Self::Skills => "Skills",
            Self::Servers => "MCP servers",
            Self::Hooks => "Hooks",
            Self::Rights => "Permissions",
        }
    }

    /// Followed by the agents that this is true for.
    fn nothing(self) -> &'static str {
        match self {
            Self::Instructions => "No instructions here for",
            Self::Skills => "No skills here for",
            Self::Servers => "No MCP servers here for",
            Self::Hooks => "No hooks here for",
            Self::Rights => "Nothing set up here, so they start as usual:",
        }
    }

    fn explanation(self) -> &'static str {
        match self {
            Self::Instructions => {
                "What each agent reads by itself when it starts in this folder, in this order. Files further down are \
                 read when the agent works there."
            }
            Self::Skills => {
                "What each agent can look up when it fits a task. Plugins can add others. “Share with” only puts a \
                 command for a link at the prompt."
            }
            Self::Servers => {
                "What gives each agent more tools here. Plugins and accounts can add others. “Add to” only puts a \
                 command at the prompt, with the names of variables instead of their values."
            }
            Self::Hooks => {
                "What each agent runs by itself at certain moments. Plugins can add others. Look at those of a project \
                 you don’t know before you start an agent in it."
            }
            Self::Rights => {
                "What the settings let each agent do without asking you, with what is dangerous first. What you only \
                 allowed for one session, and what your organization sets up online, isn’t known here."
            }
        }
    }
}

struct Found {
    instructions: Vec<Instructions>,
    servers: Vec<AgentServers>,
    hooks: Vec<AgentHooks>,
    rights: Vec<AgentRights>,
    exposed: Vec<Exposed>,
}

/// Shows what coding agents get in a folder: the files that tell them how to work, their skills, their MCP servers, what
/// runs by itself, and what they may do without asking.
pub struct AgentSetupDialog {
    folder: String,
    /// On the computer that the folder is on. Empty while it isn’t known.
    home: String,
    /// Missing while they are looked for.
    found: Option<Found>,
    /// On their own, because there can be many, which takes long on a server.
    skills: Option<Vec<AgentSkills>>,
    shown: Part,
    focus: FocusHandle,
    _finding: [Task<()>; 2],
}

impl EventEmitter<AgentSetupDialogEvent> for AgentSetupDialog {}

impl AgentSetupDialog {
    pub fn new(
        files: Arc<dyn FileService>,
        connection: Option<Arc<SshConnection>>,
        folder: String,
        environment: Environment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let skills = cx.background_executor().spawn({
            let (files, folder, environment) = (files.clone(), folder.clone(), environment.clone());
            async move { skills::find(&*files, &folder, &environment) }
        });
        let finding_skills = cx.spawn(async move |this, cx| {
            let skills = skills.await;
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                this.skills = Some(skills);
                cx.notify();
            });
        });
        let finding = cx.background_executor().spawn({
            let folder = folder.clone();
            async move {
                // Without it, paths are only longer.
                let home = files.home_directory().unwrap_or_default();
                let servers = servers::find(&*files, &folder, &environment);
                let hooks = hooks::find(&*files, &folder, &environment);
                let rights = rights::find(&*files, &folder, &environment);
                let exposed = secrets::collect(connection.as_deref(), &rights, &hooks, &servers);
                let instructions = instructions::find(&*files, &folder, &environment);
                let found = Found { instructions, servers, hooks, rights, exposed };
                (home, found)
            }
        });
        let finding = cx.spawn(async move |this, cx| {
            let (home, found) = finding.await;
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                this.home = home;
                this.found = Some(found);
                cx.notify();
            });
        });
        Self {
            folder,
            home: String::new(),
            found: None,
            skills: None,
            shown: Part::Instructions,
            focus,
            _finding: [finding, finding_skills],
        }
    }

    /// Paths from the folder on, if the file is in there.
    fn short(&self, path: &str) -> String {
        let inside = path.strip_prefix(&*self.folder).and_then(|rest| rest.strip_prefix('/'));
        inside.map_or_else(|| self.abbreviated(path), String::from)
    }

    fn abbreviated(&self, path: &str) -> String {
        let inside = path.strip_prefix(&*self.home).filter(|rest| rest.starts_with('/') && !self.home.is_empty());
        inside.map_or_else(|| path.into(), |rest| format!("~{rest}"))
    }

    fn row(&self, id: (usize, usize), file: &InstructionFile, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let hover = cx.theme().list_hover;
        let detail = match &file.imported_by {
            Some(_) => "Imported",
            None if file.is_for_everything => "All projects",
            None => "",
        };
        let path = file.path.clone();
        div()
            .id(SharedString::from(format!("file-{}-{}", id.0, id.1)))
            .h_7()
            .px_2()
            .flex()
            .items_center()
            .gap_3()
            .rounded(theme::CONTROL_RADIUS)
            .hover(|style| style.bg(hover))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(theme::SMALL_TEXT)
                    .when(file.imported_by.is_some(), |name| name.pl_4())
                    .child(self.short(&file.path)),
            )
            .child(ui::small(cx).flex_none().child(detail))
            .child(ui::small(cx).flex_none().w(px(88.0)).text_right().child(tokens(file.tokens())))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(AgentSetupDialogEvent::Open(path.clone(), None))))
    }

    fn section(&self, index: usize, found: &Instructions, cx: &mut Context<Self>) -> Section {
        if found.files.is_empty() && found.link_command.is_none() && found.notes.is_empty() {
            return Err(found.agent);
        }
        let all = found.files.iter().map(InstructionFile::tokens).sum();
        let link = found.link_command.clone().map(|command| {
            div()
                .px_2()
                .py_1()
                .flex()
                .items_center()
                .gap_3()
                .child(ui::small(cx).flex_1().min_w_0().child("It doesn’t read what other agents get in this project."))
                .child(
                    Button::new(("link", index)).xsmall().label("Link the file…").on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(AgentSetupDialogEvent::Propose(command.clone()))),
                    ),
                )
        });
        let rows: Vec<_> =
            found.files.iter().enumerate().map(|(place, file)| self.row((index, place), file, cx)).collect();
        let section = div()
            .flex_none()
            .flex()
            .flex_col()
            .child(
                div()
                    .h_7()
                    .px_2()
                    .flex()
                    .items_center()
                    .child(div().flex_1().font_weight(FontWeight::MEDIUM).child(found.agent))
                    .children((!found.files.is_empty()).then(|| ui::small(cx).child(tokens(all)))),
            )
            .children(rows)
            .children(self.notes(&found.notes, cx))
            .children(link);
        Ok(section)
    }

    fn server_row(&self, id: (usize, usize), server: &ToolServer, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let hover = cx.theme().list_hover;
        let (path, offers, dialog) = (server.path.clone(), server.offers.clone(), cx.entity());
        let id = |name: &str| SharedString::from(format!("{name}-{}-{}", id.0, id.1));
        let copy = Button::new(id("offers")).xsmall().ghost().label("Add to").dropdown_caret(true);
        let copy = copy.dropdown_menu(move |menu, _, _| {
            offers.iter().cloned().fold(menu, |menu, (agent, command)| {
                let dialog = dialog.clone();
                menu.item(PopupMenuItem::new(format!("{agent}…")).on_click(move |_, _, cx| {
                    dialog.update(cx, |_, cx| cx.emit(AgentSetupDialogEvent::Propose(command.clone())));
                }))
            })
        });
        div()
            .id(id("server"))
            .h_7()
            .px_2()
            .flex()
            .items_center()
            .gap_3()
            .rounded(theme::CONTROL_RADIUS)
            .hover(|style| style.bg(hover))
            .child(
                div()
                    .flex_none()
                    .max_w(px(200.0))
                    .truncate()
                    .when(server.off.is_some(), |name| name.text_color(cx.theme().muted_foreground))
                    .child(server.shown_name()),
            )
            .child(ui::small(cx).flex_1().min_w_0().truncate().child(server.summary()))
            .children(server.off.map(|reason| {
                ui::small(cx).flex_none().text_color(theme::host_color(HostColor::Orange, cx)).child(reason)
            }))
            .child(ui::small(cx).flex_none().child(place(server.is_for_everything)))
            .children((!server.offers.is_empty()).then_some(copy))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(AgentSetupDialogEvent::Open(path.clone(), None))))
    }

    fn servers(&self, index: usize, found: &AgentServers, cx: &mut Context<Self>) -> Section {
        if found.servers.is_empty() && found.notes.is_empty() {
            return Err(found.agent);
        }
        let rows: Vec<_> = found
            .servers
            .iter()
            .enumerate()
            .map(|(place, server)| self.server_row((index, place), server, cx))
            .collect();
        Ok(agent_list(found.agent).children(self.notes(&found.notes, cx)).children(rows))
    }

    fn skill_row(&self, id: (usize, usize), skill: &Skill, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let hover = cx.theme().list_hover;
        let (path, offers, dialog) = (skill.path.clone(), skill.offers.clone(), cx.entity());
        let id = |name: &str| SharedString::from(format!("{name}-{}-{}", id.0, id.1));
        let share = Button::new(id("share")).xsmall().ghost().label("Share with").dropdown_caret(true);
        let share = share.dropdown_menu(move |menu, _, _| {
            offers.iter().cloned().fold(menu, |menu, (agents, command)| {
                let dialog = dialog.clone();
                menu.item(PopupMenuItem::new(format!("{agents}…")).on_click(move |_, _, cx| {
                    dialog.update(cx, |_, cx| cx.emit(AgentSetupDialogEvent::Propose(command.clone())));
                }))
            })
        });
        div()
            .id(id("skill"))
            .h_7()
            .px_2()
            .flex()
            .items_center()
            .gap_3()
            .rounded(theme::CONTROL_RADIUS)
            .hover(|style| style.bg(hover))
            .child(div().flex_none().max_w(px(200.0)).truncate().child(skill.shown_name()))
            .child(ui::small(cx).flex_1().min_w_0().truncate().child(skill.description.clone()))
            .children(skill.is_only_by_hand.then(|| ui::small(cx).flex_none().child("Only by hand")))
            .child(ui::small(cx).flex_none().child(place(skill.is_for_everything)))
            .children((!skill.offers.is_empty()).then_some(share))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(AgentSetupDialogEvent::Open(path.clone(), None))))
    }

    fn skills(&self, index: usize, found: &AgentSkills, cx: &mut Context<Self>) -> Section {
        if found.skills.is_empty() {
            return Err(found.agent);
        }
        let rows: Vec<_> =
            found.skills.iter().enumerate().map(|(place, skill)| self.skill_row((index, place), skill, cx)).collect();
        Ok(agent_list(found.agent).children(rows))
    }

    fn hook_row(&self, id: (usize, usize), hook: &Hook, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let hover = cx.theme().list_hover;
        let orange = theme::host_color(HostColor::Orange, cx);
        let (path, whole) = (hook.path.clone(), hook.action.clone());
        div()
            .id(SharedString::from(format!("hook-{}-{}", id.0, id.1)))
            // The end of a long command matters as much as its start.
            .tooltip(move |window, cx| Tooltip::new(whole.clone()).build(window, cx))
            .h_7()
            .px_2()
            .flex()
            .items_center()
            .gap_3()
            .rounded(theme::CONTROL_RADIUS)
            .hover(|style| style.bg(hover))
            .child(ui::small(cx).flex_none().w(px(150.0)).truncate().child(hook.when.clone()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(theme::SMALL_TEXT)
                    .when(hook.is_off, |action| action.text_color(cx.theme().muted_foreground))
                    .child(hook.action.clone()),
            )
            .children(hook.is_off.then(|| ui::small(cx).flex_none().child("Off")))
            .child(
                ui::small(cx)
                    .flex_none()
                    .when(!hook.is_for_everything && !hook.is_off, |place| place.text_color(orange))
                    .child(place(hook.is_for_everything)),
            )
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(AgentSetupDialogEvent::Open(path.clone(), None))))
    }

    fn hooks(&self, index: usize, found: &AgentHooks, cx: &mut Context<Self>) -> Section {
        if found.hooks.is_empty() && found.notes.is_empty() {
            return Err(found.agent);
        }
        let rows: Vec<_> =
            found.hooks.iter().enumerate().map(|(place, hook)| self.hook_row((index, place), hook, cx)).collect();
        Ok(agent_list(found.agent).children(self.notes(&found.notes, cx)).children(rows))
    }

    fn rule_row(&self, id: (usize, usize), rule: &Rule, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let hover = cx.theme().list_hover;
        let (path, whole) = (rule.path.clone(), rule.text.clone());
        let decision = match rule.decision {
            Decision::Allowed => "Allowed",
            Decision::Asked => "Asks",
            Decision::Forbidden => "Forbidden",
        };
        div()
            .id(SharedString::from(format!("rule-{}-{}", id.0, id.1)))
            .tooltip(move |window, cx| Tooltip::new(whole.clone()).build(window, cx))
            .h_7()
            .px_2()
            .flex()
            .items_center()
            .gap_3()
            .rounded(theme::CONTROL_RADIUS)
            .hover(|style| style.bg(hover))
            .child(ui::small(cx).flex_none().w(px(64.0)).child(decision))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(theme::SMALL_TEXT)
                    .child(rule.text.clone()),
            )
            .children(
                rule.risk.map(|risk| {
                    ui::small(cx).flex_none().text_color(theme::host_color(HostColor::Orange, cx)).child(risk)
                }),
            )
            .child(ui::small(cx).flex_none().child(place(rule.is_for_everything)))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(AgentSetupDialogEvent::Open(path.clone(), None))))
    }

    fn rights(&self, index: usize, found: &AgentRights, cx: &mut Context<Self>) -> Section {
        if found.rules.is_empty() && found.start.is_none() && found.notes.is_empty() {
            return Err(found.agent);
        }
        let rows: Vec<_> =
            found.rules.iter().enumerate().map(|(place, rule)| self.rule_row((index, place), rule, cx)).collect();
        let start = found.start.map(|start| {
            let orange = theme::host_color(HostColor::Orange, cx);
            ui::small(cx).px_2().py_1().when(start.is_risky, |text| text.text_color(orange)).child(start.text)
        });
        Ok(agent_list(found.agent).children(start).children(self.notes(&found.notes, cx)).children(rows))
    }

    fn notes(&self, notes: &[String], cx: &App) -> Vec<Div> {
        let color = theme::host_color(HostColor::Orange, cx);
        notes.iter().map(|note| ui::small(cx).px_2().py_1().text_color(color).child(self.short_note(note))).collect()
    }

    fn short_note(&self, note: &str) -> String {
        note.split(' ').map(|word| self.short(word)).collect::<Vec<_>>().join(" ")
    }
}

/// What one agent gets, or its name if that is nothing.
type Section = Result<Div, &'static str>;

/// The list of what one agent gets, with nothing in it yet.
fn agent_list(agent: &'static str) -> Div {
    let title = div().h_7().px_2().flex().items_center().font_weight(FontWeight::MEDIUM).child(agent);
    div().flex_none().flex().flex_col().child(title)
}

fn place(is_for_everything: bool) -> &'static str {
    if is_for_everything { "All projects" } else { "This project" }
}

fn tokens(count: usize) -> String {
    match count {
        1000.. => format!("≈ {:.1}K tokens", count as f64 / 1000.0),
        1 => "≈ 1 token".into(),
        _ => format!("≈ {count} tokens"),
    }
}

impl Render for AgentSetupDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sections: Option<Vec<Section>> = match (self.shown, &self.found, &self.skills) {
            (Part::Skills, _, skills) => skills
                .as_ref()
                .map(|skills| skills.iter().enumerate().map(|(index, found)| self.skills(index, found, cx)).collect()),
            (_, None, _) => None,
            (Part::Instructions, Some(Found { instructions, .. }), _) => {
                Some(instructions.iter().enumerate().map(|(index, found)| self.section(index, found, cx)).collect())
            }
            (Part::Servers, Some(Found { servers, .. }), _) => {
                Some(servers.iter().enumerate().map(|(index, found)| self.servers(index, found, cx)).collect())
            }
            (Part::Hooks, Some(Found { hooks, .. }), _) => {
                Some(hooks.iter().enumerate().map(|(index, found)| self.hooks(index, found, cx)).collect())
            }
            (Part::Rights, Some(Found { rights, .. }), _) => {
                Some(rights.iter().enumerate().map(|(index, found)| self.rights(index, found, cx)).collect())
            }
        };
        let exposed = self.found.as_ref().and_then(|found| self.exposed(&found.exposed, cx));
        let list = sections.map(|sections| {
            let without: Vec<_> = sections.iter().filter_map(|section| section.as_ref().err().copied()).collect();
            let nothing = format!("{} {}.", self.shown.nothing(), without.join(", "));
            if without.len() == sections.len() && exposed.is_none() {
                let state = ui::empty_state(IconName::Bot, "Nothing here yet", nothing, cx);
                return vec![div().size_full().child(state)];
            }
            let rest = (!without.is_empty()).then(|| ui::small(cx).flex_none().px_2().child(nothing));
            sections.into_iter().flatten().chain(rest).collect()
        });
        let list = list.unwrap_or_else(|| vec![ui::small(cx).px_2().child("Looking…")]);
        let tabs = Part::ALL.map(|part| {
            ui::segment(part.label(), self.shown == part, cx)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.shown = part;
                    cx.notify();
                }))
                .into_any_element()
        });
        let folder = ui::small(cx).font_family(cx.theme().mono_font_family.clone()).flex_1().min_w_0().truncate();
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::dialog_header(
                "What agents get here",
                cx.listener(|_, _, _, cx| cx.emit(AgentSetupDialogEvent::Close)),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(folder.child(self.abbreviated(&self.folder)))
                    .child(ui::segments(tabs.into(), cx)),
            )
            // The dialog doesn’t jump once the files are found.
            .child(
                div()
                    .id(("list", self.shown as usize))
                    .h(px(340.0))
                    .flex()
                    .flex_col()
                    .gap_5()
                    .overflow_y_scroll()
                    .children(exposed)
                    .children(list),
            )
            .child(ui::small(cx).child(self.shown.explanation()));
        ui::dialog(px(680.0), content, cx)
    }
}
