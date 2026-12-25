mod log;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::services::pipeline::{self, Check, CheckState, Comment, Pipeline, Request, RequestState, Review};
use thedott_core::services::user_tool::Problem;

use self::log::ShownLog;
use super::problem_notice::problem_notice;
use crate::session::{Session, SessionEvent};
use crate::theme;
use crate::ui;

/// Services limit how often they can be asked.
const REFRESH_INTERVAL: Duration = Duration::from_secs(20);
/// What takes long, such as waiting for somebody’s approval, is looked at less and less often.
const LONGEST_INTERVAL: Duration = Duration::from_secs(5 * 60);
const HEIGHT: Pixels = px(420.0);
const MAX_COMMENTS: usize = 50;

pub enum PipelineDialogEvent {
    Close,
    /// Puts a command at the prompt.
    Propose(String),
}

/// Shows the pull request of a branch, its checks and the comments on it. Nothing is asked before this is opened.
pub struct PipelineDialog {
    session: Entity<Session>,
    folder: String,
    /// Missing until the first answer.
    found: Option<Result<Pipeline, Problem>>,
    /// Why what is shown isn’t up to date.
    refresh_error: Option<String>,
    is_loading: bool,
    log: Option<ShownLog>,
    /// Stops the programs that are asked.
    is_cancelled: Arc<AtomicBool>,
    is_log_cancelled: Arc<AtomicBool>,
    focus: FocusHandle,
    _loading: Task<()>,
    _loading_log: Task<()>,
}

impl EventEmitter<PipelineDialogEvent> for PipelineDialog {}

impl PipelineDialog {
    pub fn new(session: Entity<Session>, folder: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.on_release(|this, _| {
            this.is_cancelled.store(true, Ordering::Relaxed);
            this.is_log_cancelled.store(true, Ordering::Relaxed);
        })
        .detach();
        let mut this = Self {
            session,
            folder,
            found: None,
            refresh_error: None,
            is_loading: false,
            log: None,
            is_cancelled: Arc::default(),
            is_log_cancelled: Arc::default(),
            focus,
            _loading: Task::ready(()),
            _loading_log: Task::ready(()),
        };
        this.refresh(cx);
        this
    }

    /// Asks now, and again and again as long as checks are running.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.is_cancelled.store(true, Ordering::Relaxed);
        self.is_cancelled = Arc::default();
        self.is_loading = true;
        cx.notify();
        let (folder, is_cancelled) = (self.folder.clone(), self.is_cancelled.clone());
        self._loading = cx.spawn(async move |this, cx| {
            let mut rest = REFRESH_INTERVAL;
            loop {
                let (folder, is_cancelled) = (folder.clone(), is_cancelled.clone());
                let asking = cx.background_executor().spawn(async move { pipeline::look_up(&folder, &is_cancelled) });
                let found = asking.await;
                let goes_on = this.update(cx, |this, cx| {
                    this.set(found);
                    cx.notify();
                    matches!(&this.found, Some(Ok(pipeline)) if pipeline.is_pending())
                });
                // An error means that the dialog has closed.
                if !goes_on.unwrap_or(false) {
                    return;
                }
                loop {
                    cx.background_executor().timer(rest).await;
                    // Nobody sees it while another app is in front.
                    if cx.update(|cx| cx.active_window().is_some()) {
                        break;
                    }
                }
                rest = LONGEST_INTERVAL.min(rest * 11 / 10);
                let started = this.update(cx, |this, cx| {
                    this.is_loading = true;
                    cx.notify();
                });
                if started.is_err() {
                    return;
                }
            }
        });
    }

    fn set(&mut self, found: Result<Pipeline, Problem>) {
        self.is_loading = false;
        self.refresh_error = None;
        match (found, &self.found) {
            // What was found before is still worth more than an error.
            (Err(problem), Some(Ok(_))) => self.refresh_error = Some(format!("Not refreshed: {}", problem.title)),
            (found, _) => self.found = Some(found),
        }
    }

    fn send(&self, text: String, cx: &mut Context<Self>) {
        cx.emit(PipelineDialogEvent::Close);
        self.session.update(cx, |_, cx| cx.emit(SessionEvent::Send(text)));
    }

    /// Sends the comment with this place in the list, or all of them.
    fn send_comments(&self, index: Option<usize>, cx: &mut Context<Self>) {
        let Some(Ok(pipeline)) = &self.found else { return };
        let comments = match index {
            Some(index) => pipeline.comments.get(index).map(std::slice::from_ref).unwrap_or_default(),
            None => &pipeline.comments,
        };
        if !comments.is_empty() {
            self.send(Pipeline::comments_message(comments), cx);
        }
    }

    fn request(&self, pipeline: &Pipeline, request: &Request, cx: &App) -> impl IntoElement + use<> {
        let (state, color) = match request.state {
            RequestState::Draft => ("Draft", cx.theme().muted_foreground),
            RequestState::Open => ("Open", theme::host_color(HostColor::Green, cx)),
            RequestState::Merged => ("Merged", theme::host_color(HostColor::Purple, cx)),
            RequestState::Closed => ("Closed", cx.theme().danger),
        };
        let review = request.review.map(|review| match review {
            Review::Approved => ("Approved", theme::host_color(HostColor::Green, cx)),
            Review::ChangesRequested => ("Changes requested", cx.theme().danger),
            Review::Required => ("Needs a review", theme::host_color(HostColor::Orange, cx)),
        });
        let conflicts = request.has_conflicts.then(|| ("Has conflicts", cx.theme().danger));
        let from = if request.is_from_fork { "from a fork, " } else { "" };
        let mark = if pipeline.service == pipeline::Service::GitHub { '#' } else { '!' };
        let url = request.url.clone();
        div()
            .flex_none()
            .flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("{mark}{} {}", request.number, request.title)),
                    )
                    .child(
                        ui::small(cx)
                            .flex()
                            .flex_wrap()
                            .gap_x_3()
                            .child(div().text_color(color).child(state))
                            .children(review.map(|(text, color)| div().text_color(color).child(text)))
                            .children(conflicts.map(|(text, color)| div().text_color(color).child(text)))
                            .child(format!("{} {from}into {}", pipeline.branch, request.base)),
                    ),
            )
            .child(small_button("open-request", "Open in browser").on_click(move |_, _, cx| cx.open_url(&url)))
    }

    fn check(&self, index: usize, check: &Check, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let color = match check.state {
            CheckState::Failed => cx.theme().danger,
            CheckState::Pending => theme::host_color(HostColor::Orange, cx),
            CheckState::Passed => theme::host_color(HostColor::Green, cx),
            CheckState::Cancelled | CheckState::Skipped => cx.theme().muted_foreground,
        };
        let log = check.log.is_some().then(|| {
            small_button(("check-log", index), "Show log").on_click(cx.listener(move |this, _, window, cx| {
                let check = match &this.found {
                    Some(Ok(pipeline)) => pipeline.checks.get(index).cloned(),
                    _ => None,
                };
                if let Some(check) = check {
                    this.show_log(&check, window, cx);
                }
            }))
        });
        let open = check
            .url
            .clone()
            .map(|url| small_button(("open-check", index), "Open").on_click(move |_, _, cx| cx.open_url(&url)));
        div()
            .flex_none()
            .h_7()
            .flex()
            .items_center()
            .gap_2()
            .child(div().size_1p5().flex_none().rounded_full().bg(color))
            .child(div().flex_none().max_w(relative(0.45)).truncate().child(check.name.clone()))
            .child(ui::small(cx).flex_1().min_w_0().truncate().child(check.group.clone()))
            .child(ui::small(cx).flex_none().max_w(relative(0.3)).truncate().child(check.detail.clone()))
            .children(log)
            .children(open)
    }

    fn comment(&self, index: usize, comment: &Comment, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let line = comment.line.map(|line| format!(":{line}")).unwrap_or_default();
        let outdated = comment.is_outdated.then_some("The lines have changed since");
        div()
            .flex_none()
            .py_1p5()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::small(cx).min_w_0().truncate().child(format!("{}{line}", comment.path)))
                    .child(ui::small(cx).flex_1().children(outdated))
                    .child(
                        small_button(("send-comment", index), "Send to agent")
                            .on_click(cx.listener(move |this, _, _, cx| this.send_comments(Some(index), cx))),
                    ),
            )
            .child(div().line_clamp(6).child(comment.text.clone()))
    }

    fn pipeline(&self, pipeline: &Pipeline, cx: &mut Context<Self>) -> AnyElement {
        let name = pipeline.service.request_name();
        let request = match &pipeline.request {
            Some(request) => self.request(pipeline, request, cx).into_any_element(),
            None => {
                let command = pipeline.service.create_command();
                let create = (!pipeline.is_default_branch).then(|| {
                    Button::new("create-request")
                        .small()
                        .label(format!("Create {name}"))
                        .tooltip(format!("Puts “{command}” at the prompt"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PipelineDialogEvent::Propose(command.into()))))
                });
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().min_w_0().child(format!("{} has no {name}", pipeline.branch)))
                    .children(create)
                    .into_any_element()
            }
        };
        let checks: Vec<_> = pipeline
            .checks
            .iter()
            .enumerate()
            .map(|(index, check)| self.check(index, check, cx).into_any_element())
            .collect();
        let title = if pipeline.request.is_some() { "Checks" } else { "Last runs" };
        let no_checks = checks.is_empty().then(|| ui::small(cx).child("Nothing has run for this branch."));
        let comments: Vec<_> = pipeline
            .comments
            .iter()
            .enumerate()
            .take(MAX_COMMENTS)
            .map(|(index, comment)| self.comment(index, comment, cx).into_any_element())
            .collect();
        let hidden_comments = pipeline.comments.len().saturating_sub(MAX_COMMENTS);
        let send_all = (pipeline.comments.len() > 1).then(|| {
            small_button("send-comments", "Send all to agent")
                .on_click(cx.listener(|this, _, _, cx| this.send_comments(None, cx)))
                .into_any_element()
        });
        div()
            .id("pipeline")
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .overflow_y_scroll()
            .child(request)
            .children((!pipeline.notes.is_empty()).then(|| {
                ui::small(cx).flex_none().children(pipeline.notes.iter().map(|note| div().child(note.clone())))
            }))
            .child(section(title, None).children(checks).children(no_checks))
            .when(!comments.is_empty(), |list| {
                list.child(
                    section("Unresolved comments", send_all).children(comments).when(hidden_comments > 0, |list| {
                        list.child(ui::small(cx).child(format!("{hidden_comments} more aren’t shown.")))
                    }),
                )
            })
            .into_any_element()
    }

    /// The buttons below, for what is shown.
    fn buttons(&self, cx: &mut Context<Self>) -> Div {
        let row = div().flex_none().flex().items_center().justify_end().gap_2();
        let note = match &self.found {
            _ if self.refresh_error.is_some() => self.refresh_error.clone(),
            Some(Ok(pipeline)) if pipeline.is_pending() => Some("Refreshes while checks are running".into()),
            _ => None,
        };
        let row = row.child(ui::small(cx).flex_1().min_w_0().truncate().children(note));
        if let Some(log) = &self.log {
            let can_send = matches!(log.content, Some(Ok(_)));
            return row.child(
                Button::new("send-log")
                    .small()
                    .primary()
                    .label("Send to agent")
                    .disabled(!can_send)
                    .on_click(cx.listener(|this, _, _, cx| this.send_log(cx))),
            );
        }
        let rerun = match &self.found {
            Some(Ok(pipeline)) => pipeline.rerun_command.clone(),
            _ => None,
        };
        row.children(rerun.map(|command| {
            Button::new("rerun")
                .small()
                .label("Rerun failed jobs")
                .tooltip(format!("Puts “{command}” at the prompt"))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(PipelineDialogEvent::Propose(command.clone()))))
        }))
        .child(
            Button::new("refresh-pipeline")
                .small()
                .label(if self.is_loading { "Refreshing…" } else { "Refresh" })
                .disabled(self.is_loading)
                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
        )
    }
}

impl Render for PipelineDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_problem = self.log.is_none() && matches!(self.found, Some(Err(_)));
        let content = match (&self.log, &self.found) {
            (Some(log), _) => self.log_view(log, cx),
            (None, None) => div().text_color(cx.theme().muted_foreground).child("Looking…").into_any_element(),
            (None, Some(Ok(pipeline))) => self.pipeline(pipeline, cx),
            (None, Some(Err(problem))) => {
                let this = cx.weak_entity();
                let propose = move |command: &str, _: &mut Window, cx: &mut App| {
                    // Fails only if the dialog has closed.
                    let _ = this.update(cx, |_, cx| cx.emit(PipelineDialogEvent::Propose(command.into())));
                };
                problem_notice(problem, propose, cx).into_any_element()
            }
        };
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::dialog_header(
                "Pull request and CI",
                cx.listener(|_, _, _, cx| cx.emit(PipelineDialogEvent::Close)),
            ))
            // The dialog stays as high as it is while something else is loaded.
            .child(div().when(!has_problem, |area| area.h(HEIGHT)).child(content))
            .child(self.buttons(cx));
        ui::dialog(px(720.0), content, cx)
    }
}

fn section(title: &'static str, control: Option<AnyElement>) -> Div {
    div().flex_none().flex().flex_col().child(
        div()
            .h_7()
            .flex()
            .items_center()
            .justify_between()
            .child(div().font_weight(FontWeight::MEDIUM).child(title))
            .children(control),
    )
}

fn small_button(id: impl Into<ElementId>, label: &'static str) -> Button {
    Button::new(id).xsmall().ghost().label(label)
}
