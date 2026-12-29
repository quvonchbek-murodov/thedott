use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::models::file_item::{file_name, parent};
use thedott_core::services::code_changes::{Base, ChangedFile};
use thedott_core::services::{FileError, Repository, SshConnection};

use crate::session::{Attempt, Session};
use crate::{theme, ui};

/// Longer lists don’t help to choose.
const MOST_FILES: usize = 200;
const NAME_WIDTH: Pixels = px(200.0);

pub enum AttemptsDialogEvent {
    Close,
    Show(Entity<Session>),
    Review(Entity<Session>),
    /// The command to merge this attempt is to be put at the prompt.
    Merge(Entity<Session>),
}

/// What an agent has done so far.
struct Outcome {
    /// Lines added and removed, by file.
    files: BTreeMap<String, (usize, usize)>,
    /// Whether some of it isn’t committed yet, so that a merge would leave it out.
    has_uncommitted: bool,
}

struct Column {
    session: Entity<Session>,
    attempt: Attempt,
    outcome: Option<Result<Outcome, String>>,
}

impl Column {
    /// Whether its terminal is still in the worktree. Reviews and checks are about the folder of the terminal.
    fn is_at_home(&self, cx: &App) -> bool {
        let session = self.session.read(cx);
        session.directory().is_some_and(|directory| Path::new(directory).starts_with(&self.attempt.path))
    }
}

/// Puts the work of several agents on the same task side by side.
pub struct AttemptsDialog {
    columns: Vec<Column>,
    focus: FocusHandle,
    looking: Task<()>,
}

impl EventEmitter<AttemptsDialogEvent> for AttemptsDialog {}

impl AttemptsDialog {
    pub fn new(attempts: Vec<(Entity<Session>, Attempt)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        for (session, _) in &attempts {
            cx.observe(session, |_, _, cx| cx.notify()).detach();
        }
        let columns = attempts.into_iter().map(|(session, attempt)| Column { session, attempt, outcome: None });
        let mut this = Self { columns: columns.collect(), focus, looking: Task::ready(()) };
        this.look(cx);
        this
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        let places: Vec<_> = self
            .columns
            .iter()
            .map(|column| {
                let session = column.session.read(cx);
                let is_reachable = session.is_reachable();
                (is_reachable, session.connection().cloned(), column.attempt.clone())
            })
            .collect();
        self.looking = cx.spawn(async move |this, cx| {
            for (index, (is_reachable, connection, attempt)) in places.into_iter().enumerate() {
                let outcome = if is_reachable {
                    let looking = cx.background_executor().spawn(async move { outcome(connection, &attempt) });
                    looking.await.map_err(|error| error.to_string())
                } else {
                    Err("Its server isn’t connected.".into())
                };
                // Fails only if the dialog has closed.
                let _ = this.update(cx, |this, cx| {
                    this.columns[index].outcome = Some(outcome);
                    cx.notify();
                });
            }
        });
    }

    fn run_checks(&self, cx: &mut Context<Self>) {
        for column in &self.columns {
            if column.is_at_home(cx) {
                column.session.update(cx, |session, cx| session.run_check(cx));
            }
        }
    }

    fn head(&self, index: usize, column: &Column, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let session = column.session.read(cx);
        let muted = cx.theme().muted_foreground;
        let name = column.attempt.branch.strip_suffix(&column.attempt.task).unwrap_or(&column.attempt.branch);
        let status = session.program_status(cx).map(|status| status.summary(""));
        let status = status.unwrap_or_else(|| if session.runs_agent(cx) { "Running".into() } else { "Ended".into() });
        let is_at_home = column.is_at_home(cx);
        let check =
            session.check().filter(|_| is_at_home).map(|check| match (check.is_running(), check.has_failed()) {
                (true, _) => ("Checking…", cx.theme().link),
                (_, true) => ("Check failed", cx.theme().danger),
                _ => ("Check passed", theme::host_color(HostColor::Green, cx)),
            });
        let (summary, color) = match &column.outcome {
            None => ("Looking…".into(), muted),
            Some(Err(error)) => (error.clone(), cx.theme().danger),
            Some(Ok(outcome)) if outcome.files.is_empty() => ("No changes".into(), muted),
            Some(Ok(outcome)) => {
                let (added, removed) =
                    outcome.files.values().fold((0, 0), |(added, removed), file| (added + file.0, removed + file.1));
                let files = outcome.files.len();
                let files = if files == 1 { "1 file".into() } else { format!("{files} files") };
                let removed = if removed > 0 { format!(" −{removed}") } else { String::new() };
                (format!("{files}, +{added}{removed}"), muted)
            }
        };
        let check = check.or((!is_at_home).then_some(("Its terminal is in another folder", muted)));
        let done = column.outcome.as_ref().and_then(|outcome| outcome.as_ref().ok());
        let done = done.filter(|outcome| !outcome.files.is_empty());
        let has_uncommitted = done.is_some_and(|outcome| outcome.has_uncommitted);
        let button = |id: &'static str, label: &'static str| Button::new((id, index)).small().label(label);
        let (shown, reviewed, merged) = (column.session.clone(), column.session.clone(), column.session.clone());
        let merge = button("merge-attempt", if has_uncommitted { "Commit…" } else { "Merge" })
            .when(!has_uncommitted, |merge| {
                merge.tooltip("Puts git merge at the prompt. Press Return there to run it.")
            });
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name.trim_end_matches('/').to_string()))
            .child(div().text_size(theme::SMALL_TEXT).text_color(muted).child(status))
            .child(div().text_size(theme::SMALL_TEXT).text_color(color).child(summary))
            .child(
                div()
                    .h(px(18.0))
                    .text_size(theme::SMALL_TEXT)
                    .children(check.map(|(text, color)| div().text_color(color).child(text))),
            )
            .child(
                div()
                    .mt_1()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        button("show-attempt", "Show").on_click(
                            cx.listener(move |_, _, _, cx| cx.emit(AttemptsDialogEvent::Show(shown.clone()))),
                        ),
                    )
                    .child(button("review-attempt", "Review").disabled(!is_at_home).on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(AttemptsDialogEvent::Review(reviewed.clone()))),
                    ))
                    .child(merge.disabled(done.is_none() || (has_uncommitted && !is_at_home)).on_click(cx.listener(
                        move |_, _, _, cx| {
                            // A merge takes only what is committed, and that happens in the review.
                            cx.emit(match has_uncommitted {
                                true => AttemptsDialogEvent::Review(merged.clone()),
                                false => AttemptsDialogEvent::Merge(merged.clone()),
                            });
                        },
                    ))),
            )
    }

    /// All files that any of the agents has changed, and how much each of them did.
    fn files(&self, cx: &App) -> impl IntoElement + use<> {
        let outcomes: Vec<_> = self
            .columns
            .iter()
            .map(|column| column.outcome.as_ref().and_then(|outcome| outcome.as_ref().ok()).map(|done| &done.files))
            .collect();
        let mut names: Vec<&String> = outcomes.iter().flatten().flat_map(|files| files.keys()).collect();
        names.sort();
        names.dedup();
        let left_out = names.len().saturating_sub(MOST_FILES);
        let (green, red) = (theme::host_color(HostColor::Green, cx), cx.theme().danger);
        let muted = cx.theme().muted_foreground;
        let rows: Vec<_> =
            names
                .into_iter()
                .take(MOST_FILES)
                .map(|name| {
                    let counts =
                        outcomes.iter().map(|files| {
                            let count = files.and_then(|files| files.get(name));
                            div().flex_1().min_w_0().flex().gap_1().children(count.map(|(added, removed)| {
                                div().flex().gap_1().child(div().text_color(green).child(format!("+{added}"))).children(
                                    (*removed > 0).then(|| div().text_color(red).child(format!("−{removed}"))),
                                )
                            }))
                        });
                    div()
                        .flex_none()
                        .h_7()
                        .flex()
                        .items_center()
                        .gap_3()
                        .text_size(theme::SMALL_TEXT)
                        .child(
                            div()
                                .w(NAME_WIDTH)
                                .flex_none()
                                .flex()
                                .gap_2()
                                .child(div().flex_none().max_w_full().truncate().child(file_name(name).to_string()))
                                .children(name.contains('/').then(|| {
                                    div().min_w_0().truncate().text_color(muted).child(parent(name).to_string())
                                })),
                        )
                        .children(counts)
                })
                .collect();
        div().id("files").max_h(px(280.0)).overflow_y_scroll().flex().flex_col().children(rows).children(
            (left_out > 0).then(|| {
                div()
                    .text_size(theme::SMALL_TEXT)
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{left_out} more files"))
            }),
        )
    }
}

fn outcome(connection: Option<Arc<SshConnection>>, attempt: &Attempt) -> Result<Outcome, FileError> {
    let repository = Repository::new(connection, attempt.path.clone());
    let changes = repository.changes(&Base::Snapshot(attempt.start.clone()))?;
    let uncommitted = repository.changes(&Base::LastCommit)?;
    let has_uncommitted = !uncommitted.files.is_empty() || !uncommitted.too_large.is_empty();
    let count = |file: ChangedFile| (file.path, (file.added, file.removed));
    Ok(Outcome { files: changes.files.into_iter().map(count).collect(), has_uncommitted })
}

impl Render for AttemptsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let can_check = self.columns.iter().any(|column| column.session.read(cx).check_command(cx).is_some());
        let heads: Vec<_> = self
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| self.head(index, column, cx).into_any_element())
            .collect();
        let task = self.columns.first().map(|column| column.attempt.task.clone()).unwrap_or_default();
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::dialog_header(
                "Compare attempts",
                cx.listener(|_, _, _, cx| cx.emit(AttemptsDialogEvent::Close)),
            ))
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .w(NAME_WIDTH)
                            .flex_none()
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap_2()
                            .child(div().w_full().truncate().text_color(cx.theme().muted_foreground).child(task))
                            .child(
                                Button::new("look-again")
                                    .small()
                                    .icon(IconName::RefreshCw)
                                    .label("Refresh")
                                    .on_click(cx.listener(|this, _, _, cx| this.look(cx))),
                            )
                            .children(can_check.then(|| {
                                Button::new("check-all")
                                    .small()
                                    .label("Run the check in all")
                                    .on_click(cx.listener(|this, _, _, cx| this.run_checks(cx)))
                            })),
                    )
                    .children(heads),
            )
            .child(div().border_t_1().border_color(cx.theme().border).pt_2().child(self.files(cx)));
        ui::dialog(px(760.0), content, cx)
    }
}
