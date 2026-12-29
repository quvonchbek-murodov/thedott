use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::models::file_item::file_name;
use thedott_core::services::SshConnection;
use thedott_core::services::plain_text::without_disguises;
use thedott_core::services::worktrees::{self, Collision, KeptWorktree, MAX_COMPARED, Overview, WorktreeState};

use crate::actions::NewAgentTask;
use crate::{theme, ui};

/// Keeps the columns below each other where there is nothing to press.
const BUTTONS_WIDTH: Pixels = px(107.0);

pub enum WorktreesDialogEvent {
    Close,
    /// Shows a terminal in this folder.
    Open(String),
    /// Asks whether this folder is to be deleted.
    Delete(String),
}

/// Shows the worktrees of a repository, and which of them aren’t needed any more.
pub struct WorktreesDialog {
    connection: Option<Arc<SshConnection>>,
    directory: String,
    /// Missing while they are looked for.
    found: Option<Result<Overview, String>>,
    /// Missing while merges are tried out.
    collisions: Option<Result<Vec<Collision>, String>>,
    focus: FocusHandle,
    looking: Task<()>,
}

impl EventEmitter<WorktreesDialogEvent> for WorktreesDialog {}

impl WorktreesDialog {
    pub fn new(
        connection: Option<Arc<SshConnection>>,
        directory: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut this = Self { connection, directory, found: None, collisions: None, focus, looking: Task::ready(()) };
        this.look(cx);
        this
    }

    /// Looks again. What was found before stays until then.
    pub fn look(&mut self, cx: &mut Context<Self>) {
        // The folder it was opened from may have been deleted here.
        if let Some(Ok(overview)) = &self.found {
            self.directory.clone_from(&overview.main);
        }
        let (connection, directory) = (self.connection.clone(), self.directory.clone());
        let origin = connection.clone();
        let looking = cx.background_executor().spawn(async move { worktrees::overview(origin.as_deref(), &directory) });
        self.looking = cx.spawn(async move |this, cx| {
            let found = looking.await.map_err(|error| error.to_string());
            let overview = found.as_ref().ok().cloned();
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                this.found = Some(found);
                this.collisions = None;
                cx.notify();
            });
            let Some(overview) = overview else { return };
            let trying =
                cx.background_executor().spawn(async move { worktrees::collisions(connection.as_deref(), &overview) });
            let collisions = trying.await.map_err(|error| error.to_string());
            let _ = this.update(cx, |this, cx| {
                this.collisions = Some(collisions);
                cx.notify();
            });
        });
    }

    fn row(
        &self,
        index: usize,
        overview: &Overview,
        worktree: &KeptWorktree,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let main = overview.branch.as_deref().map_or("the main folder".into(), without_disguises);
        let muted = cx.theme().muted_foreground;
        let (state, color) = match worktree.state {
            WorktreeState::Missing => ("The folder is gone".into(), muted),
            WorktreeState::Unreadable => ("Git can’t read it".into(), cx.theme().danger),
            WorktreeState::Incomparable => ("No commits to compare".into(), muted),
            WorktreeState::Changed => {
                ("Changes that aren’t committed".into(), theme::host_color(HostColor::Orange, cx))
            }
            WorktreeState::Ahead(1) => (format!("1 commit not in {main}"), cx.theme().link),
            WorktreeState::Ahead(count) => (format!("{count} commits not in {main}"), cx.theme().link),
            WorktreeState::Merged => (format!("Merged into {main}"), theme::host_color(HostColor::Green, cx)),
            WorktreeState::NothingNew => (format!("Nothing that isn’t in {main}"), muted),
        };
        // Beside the main folder, their paths begin alike.
        let parent = overview.main.rsplit_once('/').map_or("", |(parent, _)| parent);
        let inside = worktree.path.strip_prefix(parent).and_then(|rest| rest.strip_prefix('/'));
        let is_there = worktree.state != WorktreeState::Missing;
        let name = match &worktree.branch {
            Some(branch) => without_disguises(branch),
            None if is_there => "No branch".into(),
            None => without_disguises(file_name(&worktree.path)),
        };
        let button = |id: &'static str, label: &'static str| Button::new((id, index)).xsmall().label(label);
        let collisions = self.collisions(overview, worktree, cx);
        let (opened, deleted) = (worktree.path.clone(), worktree.path.clone());
        let row = div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(name))
                    .child(ui::small(cx).truncate().child(without_disguises(inside.unwrap_or(&worktree.path)))),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(210.0))
                    .child(div().truncate().text_size(theme::SMALL_TEXT).text_color(color).child(state))
                    .children(worktree.used.map(|used| ui::small(cx).child(format!("Last commit: {}", ui::age(used))))),
            )
            .when(!is_there, |row| row.child(div().flex_none().w(BUTTONS_WIDTH)))
            .when(is_there, |row| {
                row.child(
                    button("open-worktree", "Open")
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(WorktreesDialogEvent::Open(opened.clone())))),
                )
                .child(
                    button("delete-worktree", "Delete…").on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(WorktreesDialogEvent::Delete(deleted.clone()))),
                    ),
                )
            });
        div().px_2().py_1p5().flex().flex_col().gap_0p5().child(row).children(collisions)
    }

    /// How far the search for conflicts has come. `None` if there is nothing to add to what is listed.
    fn comparison(&self, overview: &Overview) -> Option<String> {
        let count = overview.to_merge().count();
        match &self.collisions {
            _ if count == 0 => None,
            None => Some("Looking for conflicts…".into()),
            Some(Err(error)) => Some(format!("Conflicts aren’t known. {error}")),
            Some(Ok(_)) if count > MAX_COMPARED => {
                Some(format!("Conflicts are only known for the first {MAX_COMPARED} of {count} that can be merged."))
            }
            Some(Ok(found)) if found.is_empty() => Some("No conflicts were found.".into()),
            Some(Ok(_)) => None,
        }
    }

    /// Tells what would stand in the way of merging this worktree.
    fn collisions(&self, overview: &Overview, worktree: &KeptWorktree, cx: &App) -> Vec<impl IntoElement + use<>> {
        let orange = theme::host_color(HostColor::Orange, cx);
        let name = |path: &String| {
            let other = overview.worktrees.iter().find(|other| other.path == *path);
            without_disguises(other.and_then(|other| other.branch.as_deref()).unwrap_or(file_name(path)))
        };
        let main = overview.branch.as_deref().map_or("the main folder".into(), without_disguises);
        let found = self.collisions.iter().flatten().flatten().enumerate().filter_map(|(index, collision)| {
            let other = match &collision.with {
                None if collision.path == worktree.path => main.clone(),
                Some(with) if collision.path == worktree.path => name(with),
                Some(with) if *with == worktree.path => name(&collision.path),
                _ => return None,
            };
            let files = collision.files.iter().map(|file| without_disguises(file)).collect::<Vec<_>>().join("\n");
            let first = collision.files.first().map_or("", |file| file_name(file));
            let more = if collision.count > 1 { format!(" and {} more", collision.count - 1) } else { String::new() };
            let text = format!("Conflicts with {other} in {}{more}", without_disguises(first));
            let line = ui::small(cx).truncate().text_color(orange).child(text);
            Some(line.id(("collision", index)).tooltip(move |window, cx| Tooltip::new(files.clone()).build(window, cx)))
        });
        found.collect()
    }
}

impl Render for WorktreesDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let note = |text: String, cx: &App| vec![ui::small(cx).px_2().child(text).into_any_element()];
        let list = match &self.found {
            None => note("Looking…".into(), cx),
            Some(Err(error)) => note(error.clone(), cx),
            Some(Ok(overview)) if overview.worktrees.is_empty() => {
                let detail = "To make one, start an agent task that works in its own copy.";
                let start = Button::new("start-task").small().label("New agent task…").on_click(cx.listener(
                    |_, _, window, cx| {
                        cx.emit(WorktreesDialogEvent::Close);
                        // The dialog has to be gone, because the next one takes its place.
                        window.defer(cx, |window, cx| window.dispatch_action(Box::new(NewAgentTask), cx));
                    },
                ));
                let state = div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .my_auto()
                    .child(ui::empty_state(IconName::GitBranch, "No worktrees", detail, cx))
                    .child(start);
                vec![state.into_any_element()]
            }
            Some(Ok(overview)) => overview
                .worktrees
                .iter()
                .enumerate()
                .map(|(index, worktree)| self.row(index, overview, worktree, cx).into_any_element())
                .collect(),
        };
        let overview = self.found.as_ref().and_then(|found| found.as_ref().ok());
        let total = overview.and_then(|overview| Some((overview.worktrees.len(), overview.total?)));
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_4()
            .child(ui::dialog_header("Worktrees", cx.listener(|_, _, _, cx| cx.emit(WorktreesDialogEvent::Close))))
            // The dialog doesn’t jump once they are found.
            .child(div().id("worktrees").h(px(320.0)).flex().flex_col().gap_1().overflow_y_scroll().children(list))
            .children(
                total.map(|(shown, total)| ui::small(cx).child(format!("{shown} of {total} worktrees are shown."))),
            )
            .children(overview.and_then(|overview| self.comparison(overview)).map(|text| ui::small(cx).child(text)))
            .children(overview.is_none_or(|overview| !overview.worktrees.is_empty()).then(|| {
                ui::small(cx).child(
                    "A branch counts as merged if merging it would change nothing, so squashed commits count too. For \
                 conflicts, merges are only tried out, also with changes that aren’t committed. Deleting a worktree \
                 leaves its branch.",
                )
            }));
        ui::dialog(px(680.0), content, cx)
    }
}
