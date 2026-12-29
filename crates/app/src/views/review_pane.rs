use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Selectable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::models::file_item::{file_name, parent};
use thedott_core::services::code_changes::{Base, ChangeKind, ChangedFile, ChangedLine, Changes, LineKind};
use thedott_core::services::commit_history::Commit;
use thedott_core::services::plain_text::without_disguises;
use thedott_core::services::read_marks::ReadState;

use crate::actions::MarkAsRead;
use crate::session::{CommitRequested, History, Review, ReviewOutcome, ReviewRow, Session, SessionEvent};
use crate::theme;
use crate::ui::{self, icon_button};

const NUMBER_WIDTH: Pixels = px(44.0);
/// More branches and tags at a commit would leave no room for its title.
const MOST_LABELS: usize = 3;
const CHANGED_SINCE: &str = "Changed since you read it";

/// The changed files with their changed lines. Clicking a line starts a comment for the agent.
#[derive(IntoElement)]
pub struct ReviewPane {
    session: Entity<Session>,
    review: Entity<Review>,
}

/// What the rows need to draw themselves.
#[derive(Clone)]
struct Rows {
    session: Entity<Session>,
    review: Entity<Review>,
}

impl ReviewPane {
    pub fn new(session: Entity<Session>, review: Entity<Review>) -> Self {
        Self { session, review }
    }

    fn bases(&self, cx: &App) -> impl IntoElement + use<> {
        let review = self.review.read(cx);
        let turn = review.turn().map(|turn| ("Last turn", Base::Snapshot(turn.clone())));
        let bases = turn.into_iter().chain([("Last commit", Base::LastCommit), ("Whole branch", Base::Branch)]);
        let choices = bases.map(|(label, base)| {
            let is_chosen = review.history().is_none() && *review.base() == base;
            let review = self.review.clone();
            let choose = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                review.update(cx, |review, cx| review.set_base(base.clone(), cx));
            };
            ui::segment(label, is_chosen, cx).on_click(choose).into_any_element()
        });
        let shown = self.review.clone();
        let history = ui::segment("History", review.history().is_some(), cx)
            .on_click(move |_, _, cx| shown.update(cx, |review, cx| review.show_history(cx)));
        ui::segments(choices.chain([history.into_any_element()]).collect(), cx)
    }

    /// Lets the user compare with how the files were before an earlier turn, and so go back to that.
    fn earlier_turns(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let review = self.review.read(cx);
        let turns: Vec<_> = review.earlier_turns().cloned().collect();
        let chosen = turns.iter().find(|turn| *review.base() == Base::Snapshot(turn.state.clone()));
        let label = chosen.map_or("Earlier turns".into(), |turn| format!("Since {}", ui::clock(turn.began)));
        let review = self.review.clone();
        (!turns.is_empty()).then(|| {
            Button::new("earlier-turns").small().ghost().label(label).dropdown_caret(true).dropdown_menu(
                move |menu, _, _| {
                    turns.iter().fold(menu, |menu, turn| {
                        let (review, base) = (review.clone(), Base::Snapshot(turn.state.clone()));
                        let began = ui::clock(turn.began);
                        let task = without_disguises(&turn.task);
                        let label = if task.is_empty() { began } else { format!("{began}: {task}") };
                        menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                            review.update(cx, |review, cx| review.set_base(base.clone(), cx));
                        }))
                    })
                },
            )
        })
    }

    fn header(&self, cx: &App) -> impl IntoElement + use<> {
        let review = self.review.read(cx);
        let (count, more) = (review.files().len(), review.more_files());
        let read = review.read_count();
        // Commits are only looked at here.
        let (is_in_history, lists_commits) =
            (review.history().is_some(), review.history().is_some_and(|history| history.open.is_none()));
        let (added, removed) =
            review.files().iter().fold((0, 0), |sum, file| (sum.0 + file.added, sum.1 + file.removed));
        let discard = {
            let review = self.review.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| confirm_discard(review.clone(), window, cx)
        };
        let describe = {
            let (review, session) = (self.review.clone(), self.session.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                // The agent’s name for its task is often a good start.
                let session = session.read(cx);
                // Without an agent the title is only that of the shell.
                let task = if session.runs_agent(cx) { session.task(cx).to_string() } else { String::new() };
                review.update(cx, |review, cx| review.start_commit(&task, window, cx));
            }
        };
        let (refreshed, session, asked) = (self.review.clone(), self.session.clone(), self.session.clone());
        let asked_why = self.session.clone();
        // In a narrow window they go below the rest, so that they can still be reached.
        let buttons = div()
            .max_w_full()
            .ml_auto()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap_x_2()
            .children(review.changes().and_then(Changes::question).map(|question| {
                Button::new("ask-why")
                    .small()
                    .ghost()
                    .label("Ask why")
                    .tooltip("Asks the agent why it made the marked changes")
                    .on_click(move |_, _, cx| {
                        asked_why.update(cx, |_, cx| cx.emit(SessionEvent::Send(question.clone())))
                    })
            }))
            .children((!lists_commits).then(|| {
                Button::new("second-opinion")
                    .small()
                    .ghost()
                    .label("Second opinion…")
                    .tooltip("Asks another agent to review these changes")
                    .disabled(count == 0 || review.is_loading())
                    .on_click(move |_, _, cx| asked.update(cx, |_, cx| cx.emit(SessionEvent::SecondOpinion)))
            }))
            .children((!is_in_history).then(|| {
                Button::new("commit")
                    .small()
                    .ghost()
                    .label("Commit…")
                    .disabled(count == 0 || review.is_loading() || review.is_describing())
                    .on_click(describe)
            }))
            .children((!is_in_history).then(|| {
                Button::new("discard-all")
                    .small()
                    .ghost()
                    .label("Discard all…")
                    .disabled(count == 0 || review.is_loading())
                    .on_click(discard)
            }));
        let ends = div()
            .flex_none()
            .flex()
            .gap_2()
            .child(
                icon_button("refresh-changes", IconName::RefreshCw, "Refresh")
                    .on_click(move |_, _, cx| refreshed.update(cx, |review, cx| review.refresh(cx))),
            )
            .child(icon_button("close-changes", IconName::X, "Close").on_click(move |_, window, cx| {
                session.update(cx, |session, cx| {
                    session.toggle_review(window, cx);
                    session.focus_terminal(window, cx);
                });
            }));
        let rest = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .child(self.bases(cx))
            .children(self.earlier_turns(cx))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(theme::SMALL_TEXT)
                    .text_color(cx.theme().muted_foreground)
                    .when(count > 0, |summary| {
                        summary.child(match count {
                            _ if read > 0 => format!("{read} of {} read", count + more),
                            1 => "1 file".into(),
                            _ if more > 0 => format!("{count} of {} files", count + more),
                            _ => format!("{count} files"),
                        })
                    })
                    .child(counts(added, removed, cx)),
            )
            .child(buttons);
        div()
            .flex_none()
            .flex()
            .items_start()
            .gap_2()
            .p_1p5()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(rest)
            .child(ends)
    }

    fn commits(&self, history: &History, cx: &App) -> AnyElement {
        let Some(commits) = &history.commits else {
            return ui::empty_state(IconName::LoaderCircle, "Reading the history…", "", cx).into_any_element();
        };
        if commits.is_empty() {
            let detail = "Nothing has been committed on this branch.";
            return ui::empty_state(IconName::GitBranch, "No commits yet", detail, cx).into_any_element();
        }
        let (review, count) = (self.review.clone(), commits.len());
        let rows = move |range: std::ops::Range<usize>, _: &mut Window, cx: &mut App| {
            let commits = review.read(cx).history().and_then(|history| history.commits.as_ref());
            range
                .map(|index| match commits.and_then(|commits| commits.get(index)) {
                    Some(commit) => commit_row(index, commit, &review, cx).into_any_element(),
                    None => more_commits(&review, cx).into_any_element(),
                })
                .collect::<Vec<_>>()
        };
        uniform_list("commits", count + usize::from(history.has_more()), rows)
            .track_scroll(&history.scroll)
            .size_full()
            .p_1p5()
            .into_any_element()
    }

    /// The message of the commit whose changes are shown, with the way back to the list.
    fn commit(&self, commit: &Commit, cx: &App) -> impl IntoElement + use<> {
        let (muted, review, name) = (cx.theme().muted_foreground, self.review.clone(), commit.name.clone());
        let details: Vec<_> =
            commit.details.lines().map(|line| div().min_h(px(18.0)).child(without_disguises(line))).collect();
        div()
            .flex_none()
            .flex()
            .items_start()
            .gap_2()
            .p_1p5()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                icon_button("back-to-history", IconName::ArrowLeft, "Back to the history")
                    .on_click(move |_, _, cx| review.update(cx, |review, cx| review.show_history(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .py_0p5()
                    .child(div().font_weight(FontWeight::MEDIUM).child(commit_title(commit)))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x_3()
                            .text_size(theme::SMALL_TEXT)
                            .text_color(muted)
                            .child(without_disguises(&commit.author))
                            .child(commit.date.clone())
                            .child(commit.short_name.clone()),
                    )
                    .children((!details.is_empty()).then(|| {
                        div().id("commit-details").mt_1p5().max_h(px(120.0)).overflow_y_scroll().children(details)
                    })),
            )
            .child(
                icon_button("copy-commit", IconName::Copy, "Copy the name of the commit")
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(name.clone()))),
            )
    }

    fn file_list(&self, cx: &App) -> impl IntoElement + use<> {
        let review = self.review.clone();
        let count = review.read(cx).files().len();
        let scroll = review.read(cx).file_scroll.clone();
        // Thousands of files would make every frame slow, so only those in sight are drawn.
        let rows = move |range: std::ops::Range<usize>, _: &mut Window, cx: &mut App| {
            let files = review.read(cx).files();
            range
                .filter_map(|index| Some(listed_file(index, files.get(index)?, &review, cx).into_any_element()))
                .collect::<Vec<_>>()
        };
        div()
            .w(px(220.0))
            .max_w(relative(0.35))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(uniform_list("changed-files", count, rows).track_scroll(&scroll).size_full().p_1p5())
    }

    /// The message of a commit, the comments that wait to be sent, or what was committed or discarded.
    fn footer(&self, cx: &App) -> Option<Div> {
        let review = self.review.read(cx);
        let count = review.comments().len();
        let bar = || {
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .pl_3()
                .pr_1p5()
                .py_1p5()
                .border_t_1()
                .border_color(cx.theme().border)
        };
        if review.is_describing() {
            return Some(self.commit_form(bar(), cx));
        }
        if count > 0 {
            let (session, cleared) = (self.session.clone(), self.review.clone());
            let label = if count == 1 { "1 comment".into() } else { format!("{count} comments") };
            return Some(
                bar()
                    .child(div().flex_1().child(label))
                    .child(
                        Button::new("clear-comments")
                            .small()
                            .ghost()
                            .label("Delete all")
                            .on_click(move |_, window, cx| confirm_clear(count, cleared.clone(), window, cx)),
                    )
                    .child(
                        Button::new("send-comments")
                            .small()
                            .primary()
                            .label("Send to agent")
                            .on_click(move |_, _, cx| session.update(cx, |_, cx| cx.emit(SessionEvent::SendComments))),
                    ),
            );
        }
        if let Some(ReviewOutcome::Committed(name)) = review.outcome() {
            return Some(bar().py_3().child(format!("Committed as {name}")));
        }
        let problem = match review.outcome() {
            Some(ReviewOutcome::NotChanged(problem) | ReviewOutcome::NotCompared(problem)) => {
                Some(div().flex_1().py_1p5().text_color(cx.theme().danger).child(problem.clone()))
            }
            _ => None,
        };
        let discarded = review.discarded();
        let text = problem.or_else(|| Some(div().flex_1().child(discarded?.to_string())))?;
        let restored = self.review.clone();
        let undo = discarded.is_some().then(|| {
            Button::new("undo-discard")
                .small()
                .label("Undo")
                .disabled(review.is_loading())
                .on_click(move |_, _, cx| restored.update(cx, |review, cx| review.undo_discard(cx)))
        });
        Some(bar().child(text).children(undo))
    }
}

impl ReviewPane {
    fn commit_form(&self, bar: Div, cx: &App) -> Div {
        let review = self.review.read(cx);
        let (escaped, cancelled, committed) = (self.review.clone(), self.review.clone(), self.review.clone());
        let is_busy = review.is_loading();
        let count = review.chosen().count();
        let label = match count {
            _ if is_busy => "Committing…".into(),
            0 => "Commit".into(),
            1 => "Commit 1 file".into(),
            _ => format!("Commit {count} files"),
        };
        let failure = match review.outcome() {
            Some(ReviewOutcome::Failed(problem)) => Some(problem.clone()),
            _ => None,
        };
        let form = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().child(Input::new(&review.message).disabled(is_busy)))
            .child(
                Button::new("cancel-commit")
                    .small()
                    .ghost()
                    .label("Cancel")
                    .on_click(move |_, _, cx| cancelled.update(cx, |review, cx| review.cancel_commit(cx))),
            )
            .child(
                Button::new("make-commit")
                    .small()
                    .primary()
                    .label(label)
                    .disabled(is_busy || count == 0 || review.message.read(cx).value().trim().is_empty())
                    .on_click(move |_, _, cx| committed.update(cx, |_, cx| cx.emit(CommitRequested))),
            );
        bar.flex_col()
            .items_stretch()
            .pl_1p5()
            .on_key_down(move |event, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    escaped.update(cx, |review, cx| review.cancel_commit(cx));
                }
            })
            .children(failure.map(|failure| div().px_1p5().text_color(cx.theme().danger).child(failure)))
            .child(form)
    }
}

fn listed_file(index: usize, file: &ChangedFile, review: &Entity<Review>, cx: &App) -> impl IntoElement + use<> {
    let (hover, active, muted) = (cx.theme().list_hover, cx.theme().list_active, cx.theme().muted_foreground);
    let (shown, chosen_review, path) = (review.clone(), review.clone(), file.path.clone());
    let mark = read_button("mark-listed", index, review, cx);
    let review = review.read(cx);
    let checkbox = review.is_describing().then(|| {
        Checkbox::new(("commit-file", index)).checked(review.is_chosen(file)).on_click(move |_, _, cx| {
            cx.stop_propagation();
            chosen_review.update(cx, |review, cx| review.toggle_chosen(index, cx));
        })
    });
    let state = review.read_state(index);
    let is_changed = matches!(state, ReadState::Changed(_));
    div()
        .id(("changed-file", index))
        .group("row")
        .w_full()
        .h_7()
        .pl_2()
        .pr_0p5()
        .flex()
        .items_center()
        .gap_2()
        .rounded(theme::CONTROL_RADIUS)
        .when(review.is_current(file), |row| row.bg(active))
        .hover(move |style| style.bg(hover))
        .tooltip(move |window, cx| {
            let text = if is_changed { format!("{path}\n{CHANGED_SINCE}") } else { path.clone() };
            gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
        })
        .children(checkbox)
        .child(kind_letter(file.kind, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(*state == ReadState::Read, |name| name.text_color(muted))
                .child(file_name(&file.path).to_string()),
        )
        // Stands out from files that were never read, whose names look the same.
        .children(
            is_changed.then(|| div().flex_none().size_1p5().rounded_full().bg(theme::host_color(HostColor::Blue, cx))),
        )
        .children(review.notice(file).map(|notice| notice_mark(("file-list-notice", index), notice, cx)))
        .child(counts(file.added, file.removed, cx))
        .children(mark.map(|mark| {
            let is_quiet = *state != ReadState::Read;
            div()
                .flex_none()
                .when(is_quiet, |mark| mark.opacity(0.0).group_hover("row", |style| style.opacity(1.0)))
                .child(mark)
        }))
        .on_click(move |_, _, cx| shown.update(cx, |review, cx| review.scroll_to_file(index, cx)))
}

/// Marks a file as read or unread, where that is possible.
fn read_button(id: &'static str, index: usize, review: &Entity<Review>, cx: &App) -> Option<Button> {
    let shown = review.read(cx);
    let (icon, label) = match shown.read_state(index) {
        ReadState::Read => (IconName::Check, "Mark as unread"),
        ReadState::Unread | ReadState::Changed(_) => (IconName::Circle, "Mark as read"),
    };
    let review = review.clone();
    let button = || {
        icon_button((id, index), icon, label).on_click(move |_, _, cx| {
            cx.stop_propagation();
            review.update(cx, |review, cx| review.toggle_read(index, cx));
        })
    };
    shown.can_mark().then(button)
}

fn confirm_clear(count: usize, review: Entity<Review>, window: &mut Window, cx: &mut App) {
    let question = if count == 1 { "Delete the comment?".into() } else { format!("Delete {count} comments?") };
    let answers = [PromptButton::new("Delete"), PromptButton::cancel("Cancel")];
    let answer = window.prompt(PromptLevel::Critical, &question, None, &answers, cx);
    cx.spawn(async move |cx| {
        if answer.await == Ok(0) {
            review.update(cx, |review, cx| review.clear_comments(cx));
        }
    })
    .detach();
}

fn commit_title(commit: &Commit) -> String {
    if commit.title.is_empty() { "No message".into() } else { without_disguises(&commit.title) }
}

fn commit_row(index: usize, commit: &Commit, review: &Entity<Review>, cx: &App) -> impl IntoElement + use<> {
    let (hover, muted) = (cx.theme().list_hover, cx.theme().muted_foreground);
    let labels = commit.labels.iter().map(|label| {
        div()
            .flex_none()
            .max_w(px(160.0))
            .truncate()
            .px_1p5()
            .rounded(px(4.0))
            .bg(cx.theme().muted)
            .text_size(theme::SMALL_TEXT)
            .child(without_disguises(label))
    });
    let detail = |width: Pixels| div().flex_none().w(width).truncate().text_size(theme::SMALL_TEXT).text_color(muted);
    let (review, opened) = (review.clone(), commit.clone());
    div()
        .id(("commit", index))
        .w_full()
        .h_8()
        .px_2()
        .flex()
        .items_center()
        .gap_3()
        .rounded(theme::CONTROL_RADIUS)
        .hover(move |style| style.bg(hover))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .child(div().min_w_0().truncate().child(commit_title(commit)))
                .children(labels.take(MOST_LABELS)),
        )
        .child(detail(px(120.0)).child(without_disguises(&commit.author)))
        .child(detail(px(64.0)).child(ui::age(commit.time)))
        .child(detail(px(64.0)).font_family(cx.theme().mono_font_family.clone()).child(commit.short_name.clone()))
        .on_click(move |_, _, cx| review.update(cx, |review, cx| review.open_commit(opened.clone(), cx)))
}

fn more_commits(review: &Entity<Review>, cx: &App) -> impl IntoElement + use<> {
    let (is_loading, review) = (review.read(cx).is_loading(), review.clone());
    div().w_full().h_8().px_2().flex().items_center().child(
        Button::new("more-commits")
            .small()
            .ghost()
            .label("Show older commits")
            .disabled(is_loading)
            .on_click(move |_, _, cx| review.update(cx, |review, cx| review.show_more_commits(cx))),
    )
}

/// Says which new files a commit doesn’t include.
fn left_out(files: &[String]) -> String {
    const SHOWN: usize = 3;
    let names = files.iter().take(SHOWN).map(|file| without_disguises(file)).collect::<Vec<_>>().join(", ");
    let more = if files.len() > SHOWN { " and more" } else { "" };
    format!("Too large to be shown or committed here: {names}{more}. You can add them with git in the terminal.")
}

fn confirm_discard(review: Entity<Review>, window: &mut Window, cx: &mut App) {
    let count = review.read(cx).files().len() + review.read(cx).more_files();
    if count == 0 {
        return;
    }
    let state = |review: &Review| (review.base().clone(), review.changes().map(|changes| changes.state.clone()));
    let asked = state(review.read(cx));
    let question = if count == 1 {
        "Discard the changes in 1 file?".into()
    } else {
        format!("Discard the changes in {count} files?")
    };
    let answers = [PromptButton::new("Discard"), PromptButton::cancel("Cancel")];
    let whose = match review.read(cx).base() {
        Base::Snapshot(_) => "What you changed yourself since then is discarded too. ",
        Base::LastCommit | Base::Branch | Base::Commit(_) => "",
    };
    let detail = format!(
        "{whose}New files are removed. You can undo this until the terminal closes, loses its connection or leaves the \
         project."
    );
    let answer = window.prompt(PromptLevel::Critical, &question, Some(&detail), &answers, cx);
    window
        .spawn(cx, async move |cx| {
            if answer.await != Ok(0) {
                return;
            }
            // Fails only if the window has closed.
            let _ = cx.update(|window, cx| {
                // An agent may have changed the files in the meantime, or begun another turn.
                if state(review.read(cx)) == asked {
                    review.update(cx, |review, cx| review.discard(None, cx));
                } else {
                    confirm_discard(review, window, cx);
                }
            });
        })
        .detach();
}

fn counts(added: usize, removed: usize, cx: &App) -> impl IntoElement + use<> {
    div()
        .flex_none()
        .flex()
        .gap_1p5()
        .text_size(theme::SMALL_TEXT)
        .children(
            (added > 0).then(|| div().text_color(theme::host_color(HostColor::Green, cx)).child(format!("+{added}"))),
        )
        .children((removed > 0).then(|| div().text_color(cx.theme().danger).child(format!("−{removed}"))))
}

/// Warns quietly about something to know before reading a file.
fn notice_mark(id: (&'static str, usize), notice: String, cx: &App) -> impl IntoElement + use<> {
    div()
        .id(id)
        .flex_none()
        .child(Icon::new(IconName::TriangleAlert).size_3().text_color(theme::host_color(HostColor::Orange, cx)))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(notice.clone()).build(window, cx))
}

fn remark_row(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div().px_4().py_2().text_color(cx.theme().muted_foreground).child(text.into()).into_any_element()
}

fn spaced(remark: Div) -> AnyElement {
    div().w_full().flex().px_3().py_1p5().child(remark).into_any_element()
}

fn kind_letter(kind: ChangeKind, cx: &App) -> impl IntoElement + use<> {
    let (letter, color) = match kind {
        ChangeKind::Added => ("A", theme::host_color(HostColor::Green, cx)),
        ChangeKind::Modified => ("M", theme::host_color(HostColor::Orange, cx)),
        ChangeKind::Deleted => ("D", cx.theme().danger),
        ChangeKind::Renamed => ("R", theme::host_color(HostColor::Blue, cx)),
    };
    div().flex_none().w_3().text_size(theme::SMALL_TEXT).text_color(color).child(letter)
}

impl Rows {
    fn row(&self, index: usize, cx: &App) -> AnyElement {
        let review = self.review.read(cx);
        match review.row(index) {
            Some(ReviewRow::File(file)) => match review.files().get(file) {
                Some(changed) => self.file(file, changed, cx).into_any_element(),
                None => div().into_any_element(),
            },
            Some(ReviewRow::NoLines(file)) => {
                let file = review.shown(file);
                let text = match file.map(|file| file.kind) {
                    _ if file.is_some_and(|file| file.is_cut && !file.lines.is_empty()) => {
                        "More has changed in this file than can be shown here"
                    }
                    _ if file.is_some_and(|file| file.is_cut) => "Too much has changed to show the lines of this file",
                    Some(ChangeKind::Renamed) => "Renamed without changes",
                    Some(ChangeKind::Added) => "Empty, very large, or not a text file",
                    _ => "Not a text file, very large, or only its permissions changed",
                };
                remark_row(text, cx)
            }
            Some(ReviewRow::Line(file, line)) => match review.shown(file).and_then(|changed| changed.lines.get(line)) {
                Some(changed) => self.line(index, file, line, changed, cx).into_any_element(),
                None => div().into_any_element(),
            },
            Some(ReviewRow::Comment(comment)) => spaced(self.comment(comment, cx)),
            Some(ReviewRow::Draft) => spaced(self.draft(cx)),
            Some(ReviewRow::MoreFiles(count)) => {
                let files = if count == 1 { "1 more file has".into() } else { format!("{count} more files have") };
                remark_row(format!("{files} changed. That is too much to list here."), cx)
            }
            Some(ReviewRow::TooLarge) => remark_row(left_out(self.review.read(cx).too_large()), cx),
            None => div().into_any_element(),
        }
    }

    fn file(&self, index: usize, file: &ChangedFile, cx: &App) -> impl IntoElement + use<> {
        let review = self.review.read(cx);
        let is_folded = review.is_folded(&file.path);
        let chevron = if is_folded { IconName::ChevronRight } else { IconName::ChevronDown };
        let folder = match &file.old_path {
            Some(old_path) => format!("from {old_path}"),
            None if file.path.contains('/') => parent(&file.path).to_string(),
            None => String::new(),
        };
        let notice = review.notice(file);
        let state = review.read_state(index);
        let shown = review.shown(index).unwrap_or(file);
        let shows_only_new = review.shows_only_new(file);
        let compared = match state {
            ReadState::Changed(contents) => contents.can_be_compared(&file.contents).then(|| self.review.clone()),
            ReadState::Unread | ReadState::Read => None,
        };
        let muted = cx.theme().muted_foreground;
        let (folded, discarded, session) = (self.review.clone(), self.review.clone(), self.session.clone());
        let (path, full_path) = (file.path.clone(), review.full_path(&file.path));
        let first_line = file.lines.iter().find(|line| line.kind == LineKind::Added).and_then(|line| line.new_number);
        div()
            .id(("file", index))
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .pl_2()
            .pr_1p5()
            .py_1()
            .border_t_1()
            .when(!is_folded, |row| row.border_b_1())
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .child(Icon::new(chevron).size_3p5().flex_none().text_color(cx.theme().muted_foreground))
            .child(kind_letter(file.kind, cx))
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.6))
                    .truncate()
                    .when(*state == ReadState::Read, |name| name.text_color(muted))
                    .child(file_name(&file.path).to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .gap_2()
                    .text_size(theme::SMALL_TEXT)
                    .text_color(cx.theme().muted_foreground)
                    .child(div().flex_none().max_w_full().truncate().child(folder))
                    // Only takes the room that the folder leaves.
                    .children(
                        notice.clone().map(|words| div().flex_1().min_w_0().truncate().text_right().child(words)),
                    ),
            )
            .children(notice.map(|notice| notice_mark(("file-notice", index), notice, cx)))
            .children(matches!(state, ReadState::Changed(_)).then(|| {
                let text = if shows_only_new { "Only what changed since you read it" } else { CHANGED_SINCE };
                ui::small(cx).min_w_0().truncate().child(text)
            }))
            .children(compared.map(|review| {
                let label = if shows_only_new { "Show all changes" } else { "Show only what changed since then" };
                icon_button(("only-new", index), IconName::ListFilter, label).selected(shows_only_new).on_click(
                    move |_, _, cx| {
                        cx.stop_propagation();
                        review.update(cx, |review, cx| review.toggle_only_new(index, cx));
                    },
                )
            }))
            .child(counts(shown.added, shown.removed, cx))
            .children((file.kind != ChangeKind::Deleted).then(|| {
                icon_button(("open-changed", index), IconName::FileText, "Open in editor").on_click(
                    move |_, window, cx| {
                        cx.stop_propagation();
                        session.update(cx, |session, cx| {
                            session.open(full_path.clone(), first_line, window, cx);
                            session.toggle_review(window, cx);
                        });
                    },
                )
            }))
            .children(review.history().is_none().then(|| {
                icon_button(("discard-file", index), IconName::Undo2, "Discard changes")
                    .disabled(review.is_loading())
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        discarded.update(cx, |review, cx| review.discard(Some(index), cx));
                    })
            }))
            .children(read_button("mark-file", index, &self.review, cx).map(|button| {
                // The keys are about the file that the user is at.
                let has_keys = *state != ReadState::Read && review.is_current(file);
                button.when(has_keys, |button| button.tooltip_with_action("Mark as read", &MarkAsRead, None))
            }))
            .on_click(move |_, _, cx| folded.update(cx, |review, cx| review.toggle_folded(&path, cx)))
    }

    fn line(
        &self,
        index: usize,
        file: usize,
        line: usize,
        changed: &ChangedLine,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let green = theme::host_color(HostColor::Green, cx);
        let (sign, tint) = match changed.kind {
            LineKind::Added => ("+", Some(green)),
            LineKind::Removed => ("−", Some(theme.danger)),
            LineKind::Context | LineKind::Section => ("", None),
        };
        let is_section = changed.kind == LineKind::Section;
        // Sections have no place, and what was removed since the file was read has none in the changes.
        let has_place = changed.old_number.or(changed.new_number).is_some();
        let number = |number: Option<usize>| {
            div()
                .flex_none()
                .w(NUMBER_WIDTH)
                .pr_2()
                .text_right()
                .text_color(theme.muted_foreground.opacity(0.7))
                .children(number.map(|number| number.to_string()))
        };
        let (hover, review) = (theme.list_hover, self.review.clone());
        let size = theme.mono_font_size;
        div()
            .id(("line", index))
            .w_full()
            .flex()
            .items_start()
            .font_family(theme.mono_font_family.clone())
            .text_size(size)
            .line_height(size * 1.5)
            .when_some(tint, |row, tint| row.bg(tint.opacity(0.1)))
            .when(is_section, |row| row.py_1().text_color(theme.muted_foreground))
            .child(number(changed.old_number))
            .child(number(changed.new_number))
            .child(div().flex_none().w_4().when_some(tint, |sign, tint| sign.text_color(tint)).child(sign))
            .child(div().flex_1().min_w_0().pr_3().whitespace_normal().child(if is_section {
                format!("⋯ {}", changed.text)
            } else {
                changed.text.clone()
            }))
            .when(has_place, |row| {
                row.hover(move |style| style.bg(hover)).on_click(move |_, window, cx| {
                    review.update(cx, |review, cx| review.start_comment(file, line, window, cx));
                })
            })
    }

    fn remark(cx: &App) -> Div {
        div()
            .flex_1()
            .min_w_0()
            .p_2()
            .flex()
            .items_center()
            .gap_2()
            .rounded(theme::CONTROL_RADIUS)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
    }

    fn comment(&self, index: usize, cx: &App) -> Div {
        let Some(comment) = self.review.read(cx).comments().get(index) else { return div() };
        let review = self.review.clone();
        Self::remark(cx)
            .child(
                div().flex_1().min_w_0().child(comment.text.clone()).child(
                    div()
                        .truncate()
                        .text_size(theme::SMALL_TEXT)
                        .text_color(cx.theme().muted_foreground)
                        .child(comment.location()),
                ),
            )
            .child(
                icon_button(("remove-comment", index), IconName::X, "Delete comment")
                    .on_click(move |_, _, cx| review.update(cx, |review, cx| review.remove_comment(index, cx))),
            )
    }

    fn draft(&self, cx: &App) -> Div {
        let input = self.review.read(cx).input.clone();
        let (escaped, cancelled, added) = (self.review.clone(), self.review.clone(), self.review.clone());
        Self::remark(cx)
            .on_key_down(move |event, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    escaped.update(cx, |review, cx| review.cancel_comment(window, cx));
                }
            })
            .child(div().flex_1().min_w_0().child(Input::new(&input)))
            .child(Button::new("cancel-comment").small().ghost().label("Cancel").on_click(move |_, window, cx| {
                cancelled.update(cx, |review, cx| review.cancel_comment(window, cx));
            }))
            .child(
                Button::new("add-comment")
                    .small()
                    .primary()
                    .label("Comment")
                    .on_click(move |_, window, cx| added.update(cx, |review, cx| review.add_comment(window, cx))),
            )
    }
}

impl RenderOnce for ReviewPane {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let review = self.review.read(cx);
        let rows = Rows { session: self.session.clone(), review: self.review.clone() };
        let is_empty = review.files().is_empty() && review.comments().is_empty();
        let history = review.history();
        let commit = history.and_then(|history| history.open.as_ref()).map(|commit| self.commit(commit, cx));
        let content = if let Some(problem) = review.problem() {
            let title = if history.is_some() { "The history can’t be shown" } else { "The changes can’t be shown" };
            ui::empty_state(IconName::TriangleAlert, title, problem.clone(), cx).into_any_element()
        } else if let Some(history) = history.filter(|history| history.open.is_none()) {
            self.commits(history, cx)
        } else if review.changes().is_none() {
            ui::empty_state(IconName::LoaderCircle, "Looking for changes…", "", cx).into_any_element()
        } else if is_empty {
            let detail = match review.base() {
                Base::LastCommit if !review.too_large().is_empty() => &left_out(review.too_large()),
                Base::LastCommit => "Every file is as it was in the last commit. Earlier commits are under History.",
                Base::Branch => "This branch has no changes compared with the main branch.",
                Base::Commit(_) => "This commit changed no files.",
                Base::Snapshot(state) if Some(state) != review.turn() => "Every file is as it was before that turn.",
                Base::Snapshot(_) => "The agent hasn’t changed any files since it last started to work.",
            };
            ui::empty_state(IconName::GitBranch, "No changes", detail, cx).into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .child(self.file_list(cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(list(review.list.clone(), move |index, _, cx| rows.row(index, cx)).size_full()),
                )
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.header(cx))
            .children(commit)
            .child(div().flex_1().min_h_0().child(content))
            .children(self.footer(cx))
    }
}
