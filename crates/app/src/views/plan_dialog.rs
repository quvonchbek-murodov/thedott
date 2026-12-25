use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::services::SshConnection;
use thedott_core::services::saved_plan::{self, PlanFile, Plans};
use thedott_core::services::terraform_plan::{AttributeChange, PlanKind, PlannedChange, TerraformPlan};
use thedott_core::services::user_tool::Problem;

use super::problem_notice::problem_notice;
use crate::session::{Session, SessionEvent};
use crate::theme;
use crate::ui;

const HEIGHT: Pixels = px(440.0);
/// More than this makes the list slow, and the dangerous changes come first.
const MAX_CHANGES: usize = 200;
/// How many attributes of a change are shown until the user wants all of them.
const ATTRIBUTES: usize = 6;

pub enum PlanDialogEvent {
    Close,
    /// Puts a command at the prompt.
    Propose(String),
}

/// Shows what a saved Terraform plan would do, the most dangerous first.
pub struct PlanDialog {
    session: Entity<Session>,
    /// `None` for this Mac.
    connection: Option<Arc<SshConnection>>,
    folder: String,
    /// Missing while they are looked for.
    plans: Option<Result<Plans, Problem>>,
    chosen: Option<PlanFile>,
    /// The plan and the program that has read it. Missing while it is read.
    plan: Option<Result<(TerraformPlan, &'static str), Problem>>,
    /// The places of the changes that are shown in full.
    expanded: HashSet<usize>,
    /// What has happened since the user opened it.
    notice: Option<&'static str>,
    is_cancelled: Arc<AtomicBool>,
    focus: FocusHandle,
    _reading: Task<()>,
}

impl EventEmitter<PlanDialogEvent> for PlanDialog {}

impl PlanDialog {
    pub fn new(
        session: Entity<Session>,
        connection: Option<Arc<SshConnection>>,
        folder: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.on_release(|this, _| this.is_cancelled.store(true, Ordering::Relaxed)).detach();
        let is_cancelled = Arc::<AtomicBool>::default();
        let looking = cx.background_executor().spawn({
            let (connection, folder, is_cancelled) = (connection.clone(), folder.clone(), is_cancelled.clone());
            async move { saved_plan::find(connection.as_deref(), &folder, &is_cancelled) }
        });
        let reading = cx.spawn(async move |this, cx| {
            let plans = looking.await;
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                let latest = plans.as_ref().ok().and_then(|plans| plans.files.first().cloned());
                this.plans = Some(plans);
                if let Some(latest) = latest {
                    this.choose(latest, cx);
                }
                cx.notify();
            });
        });
        Self {
            session,
            connection,
            folder,
            plans: None,
            chosen: None,
            plan: None,
            expanded: HashSet::new(),
            notice: None,
            is_cancelled,
            focus,
            _reading: reading,
        }
    }

    fn choose(&mut self, file: PlanFile, cx: &mut Context<Self>) {
        self.is_cancelled.store(true, Ordering::Relaxed);
        self.is_cancelled = Arc::default();
        self.expanded.clear();
        self.notice = None;
        self.plan = None;
        self.chosen = Some(file.clone());
        cx.notify();
        if file.is_remote {
            // Reading it would go online with the user’s login.
            self.plan = Some(Err(Problem {
                title: "This plan is kept in HCP Terraform".into(),
                detail: "The file only says where it is. Read it in the terminal, where Terraform can fetch it.".into(),
                command: Some(saved_plan::show_command("terraform", &file.name)),
            }));
            return;
        }
        let (connection, folder, is_cancelled) =
            (self.connection.clone(), self.folder.clone(), self.is_cancelled.clone());
        let reading = cx
            .background_executor()
            .spawn(async move { saved_plan::read(connection.as_deref(), &folder, &file.name, &is_cancelled) });
        self._reading = cx.spawn(async move |this, cx| {
            let plan = reading.await;
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                this.plan = Some(plan);
                cx.notify();
            });
        });
    }

    /// Puts the command at the prompt if the file still holds the plan that is shown. An agent may have made another one.
    fn apply(&mut self, command: String, cx: &mut Context<Self>) {
        let (connection, folder, is_cancelled) =
            (self.connection.clone(), self.folder.clone(), self.is_cancelled.clone());
        let looking = cx
            .background_executor()
            .spawn(async move { saved_plan::find(connection.as_deref(), &folder, &is_cancelled) });
        self._reading = cx.spawn(async move |this, cx| {
            let plans = looking.await;
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                let shown = this.chosen.clone();
                let now = plans.as_ref().ok().and_then(|plans| {
                    plans.files.iter().find(|file| shown.as_ref().is_some_and(|shown| shown.name == file.name)).cloned()
                });
                if now.is_some() && now == shown {
                    return cx.emit(PlanDialogEvent::Propose(command));
                }
                this.plans = Some(plans);
                if let Some(now) = now {
                    this.choose(now, cx);
                    this.notice = Some("The file or the configuration has changed. Read the plan again.");
                } else {
                    (this.chosen, this.plan) = (None, None);
                }
                cx.notify();
            });
        });
    }

    fn send(&self, cx: &mut Context<Self>) {
        if let Some(Ok((plan, _))) = &self.plan {
            let message = plan.message();
            cx.emit(PlanDialogEvent::Close);
            self.session.update(cx, |_, cx| cx.emit(SessionEvent::Send(message)));
        }
    }

    fn files(&self, plans: &Plans, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let files = plans.files.iter().enumerate().map(|(index, file)| {
            let is_chosen = self.chosen.as_ref() == Some(file);
            let label = format!("{}  {}", file.name, ui::age(file.changed));
            let file = file.clone();
            Button::new(("plan-file", index))
                .xsmall()
                .label(label)
                .when(!is_chosen, |button| button.ghost())
                .on_click(cx.listener(move |this, _, _, cx| this.choose(file.clone(), cx)))
        });
        div().flex_none().flex().flex_wrap().gap_1().children(files.collect::<Vec<_>>())
    }

    fn change(&self, index: usize, change: &PlannedChange, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_expanded = self.expanded.contains(&index);
        let count = if is_expanded { usize::MAX } else { ATTRIBUTES };
        let attributes: Vec<_> = change.attributes.iter().take(count).map(|change| attribute(change, cx)).collect();
        let is_cut = change.attributes.len() > ATTRIBUTES;
        let toggle = is_cut.then(|| {
            let label = if is_expanded { "Show less".into() } else { format!("Show all {}", change.attributes.len()) };
            div().flex().child(Button::new(("toggle-change", index)).xsmall().ghost().label(label).on_click(
                cx.listener(move |this, _, _, cx| {
                    if !this.expanded.remove(&index) {
                        this.expanded.insert(index);
                    }
                    cx.notify();
                }),
            ))
        });
        let left_out = (change.left_out > 0 && (is_expanded || !is_cut))
            .then(|| ui::small(cx).child(format!("{} more attributes change", change.left_out)));
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_0p5()
            .py_1p5()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_baseline()
                    .gap_x_2()
                    .child(mono(cx).min_w_0().child(change.address.clone()))
                    .children(change.reason.clone().map(|reason| ui::small(cx).child(reason))),
            )
            .children(attributes)
            .children(toggle)
            .children(left_out)
    }

    fn plan(&self, plan: &TerraformPlan, cx: &mut Context<Self>) -> AnyElement {
        let mut sections: Vec<Div> = Vec::new();
        let mut last = None;
        for (index, change) in plan.changes.iter().enumerate().take(MAX_CHANGES) {
            if last != Some(change.kind) {
                last = Some(change.kind);
                sections.push(section(change.kind.title(), plan.count(change.kind), kind_color(change.kind, cx)));
            }
            let row = self.change(index, change, cx);
            if let Some(section) = sections.pop() {
                sections.push(section.child(row));
            }
        }
        let hidden = plan.changes.len().saturating_sub(MAX_CHANGES);
        let outputs = (!plan.outputs.is_empty()).then(|| {
            let outputs = plan.outputs.iter().take(MAX_CHANGES).map(|output| attribute(output, cx));
            section("Outputs", plan.outputs.len(), cx.theme().foreground).children(outputs.collect::<Vec<_>>())
        });
        let outdated = self.chosen.as_ref().is_some_and(|file| file.is_outdated).then(|| {
            div()
                .text_color(theme::host_color(HostColor::Orange, cx))
                .child("The configuration was changed after this plan was made.")
        });
        div()
            .id("plan")
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .overflow_y_scroll()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .child(div().font_weight(FontWeight::MEDIUM).child(plan.summary()))
                    .children(outdated)
                    .children(plan.notes.iter().map(|note| ui::small(cx).child(note.clone()))),
            )
            .children(sections)
            .when(hidden > 0, |list| {
                list.child(ui::small(cx).flex_none().child(format!("{hidden} more aren’t shown.")))
            })
            .children(outputs)
            .into_any_element()
    }

    /// What to show if there is no plan to read.
    fn no_plan(&self, plans: &Plans) -> Problem {
        if plans.has_configuration {
            Problem {
                title: "There is no saved plan in this folder".into(),
                detail: "Save one, and open this again when it is done.".into(),
                command: Some(saved_plan::plan_command(plans.tool)),
            }
        } else {
            Problem {
                title: "There is no Terraform configuration in this folder".into(),
                detail: "Go to the folder with your .tf files first.".into(),
                command: None,
            }
        }
    }

    fn content(&self, cx: &mut Context<Self>) -> AnyElement {
        let problem = match (&self.plans, &self.plan) {
            (Some(Err(problem)), _) | (_, Some(Err(problem))) => problem.clone(),
            (Some(Ok(plans)), _) if plans.files.is_empty() => self.no_plan(plans),
            (_, Some(Ok((plan, _)))) => return self.plan(plan, cx),
            (plans, None) => {
                let text = if plans.is_some() { "Reading the plan…" } else { "Looking for saved plans…" };
                return ui::small(cx).child(text).into_any_element();
            }
        };
        let this = cx.weak_entity();
        let propose = move |command: &str, _: &mut Window, cx: &mut App| {
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |_, cx| cx.emit(PlanDialogEvent::Propose(command.into())));
        };
        problem_notice(&problem, propose, cx).into_any_element()
    }

    fn buttons(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (Some(Ok((plan, tool))), Some(file)) = (&self.plan, &self.chosen) else { return None };
        let command = saved_plan::apply_command(tool, &file.name);
        let apply = plan.can_apply.then(|| {
            Button::new("apply-plan")
                .small()
                .label("Apply this plan")
                .tooltip(format!("Puts “{command}” at the prompt"))
                .on_click(cx.listener(move |this, _, _, cx| this.apply(command.clone(), cx)))
        });
        let send = Button::new("send-plan")
            .small()
            .label("Send to agent")
            .tooltip("Sends what changes, without the values")
            .on_click(cx.listener(|this, _, _, cx| this.send(cx)));
        Some(div().flex_none().flex().justify_end().gap_2().child(send).children(apply))
    }
}

impl Render for PlanDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let files = match &self.plans {
            Some(Ok(plans)) if !plans.files.is_empty() => Some(self.files(plans, cx)),
            _ => None,
        };
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::dialog_header(
                "Review Terraform plan",
                cx.listener(|_, _, _, cx| cx.emit(PlanDialogEvent::Close)),
            ))
            .children(files)
            .children(
                self.notice.map(|notice| div().text_color(theme::host_color(HostColor::Orange, cx)).child(notice)),
            )
            .child(div().when(matches!(self.plan, Some(Ok(_))), |area| area.h(HEIGHT)).child(self.content(cx)))
            .children(self.buttons(cx));
        ui::dialog(px(760.0), content, cx)
    }
}

/// An attribute with its old and new value.
fn attribute(change: &AttributeChange, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let forces = change
        .forces_replacement
        .then(|| div().flex_none().text_color(cx.theme().danger).child("forces the replacement"));
    div()
        .flex_none()
        .pl_3()
        .flex()
        .flex_wrap()
        .gap_x_2()
        .text_size(theme::SMALL_TEXT)
        .child(mono(cx).min_w_0().child(change.path.clone()))
        .child(mono(cx).min_w_0().text_color(muted).child(change.old.clone()))
        .child(div().flex_none().text_color(muted).child("→"))
        .child(mono(cx).min_w_0().child(change.new.clone()))
        .children(forces)
}

fn section(title: &'static str, count: usize, color: Hsla) -> Div {
    let title = format!("{title} ({count})");
    div()
        .flex_none()
        .flex()
        .flex_col()
        .child(div().h_7().flex().items_center().font_weight(FontWeight::MEDIUM).text_color(color).child(title))
}

fn kind_color(kind: PlanKind, cx: &App) -> Hsla {
    match kind {
        kind if kind.is_dangerous() => cx.theme().danger,
        PlanKind::Forget | PlanKind::Update => theme::host_color(HostColor::Orange, cx),
        PlanKind::Create => theme::host_color(HostColor::Green, cx),
        _ => cx.theme().foreground,
    }
}

fn mono(cx: &App) -> Div {
    div().font_family(cx.theme().mono_font_family.clone()).text_size(theme::SMALL_TEXT)
}
