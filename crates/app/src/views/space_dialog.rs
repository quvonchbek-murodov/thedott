use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::models::file_item::{file_name, parent};
use thedott_core::services::SshConnection;
use thedott_core::services::old_versions::{self, OldVersions};
use thedott_core::services::plain_text::without_disguises;
use thedott_core::services::shell_integration::quoted;
use thedott_core::services::used_space::{self, FolderSpace, UsedSpace};

use super::monitor_pane::size;
use crate::{theme, ui};

pub enum SpaceDialogEvent {
    Close,
    /// To put a command at the prompt.
    Propose(String),
}

/// Shows what takes up the room on a disk, folder by folder, and what can be deleted without a loss.
pub struct SpaceDialog {
    connection: Option<Arc<SshConnection>>,
    folder: String,
    /// The folders that were looked at. Going back to one doesn’t take time again.
    known: HashMap<String, Result<FolderSpace, String>>,
    /// Where to look for what can be built again.
    start: String,
    rebuildable: Option<Result<Vec<UsedSpace>, String>>,
    /// Of coding agents, which are only looked for on this Mac.
    old_versions: Vec<OldVersions>,
    shows_rebuildable: bool,
    focus: FocusHandle,
    /// Stops adding up when another folder is chosen or the dialog closes.
    is_cancelled: Arc<AtomicBool>,
    looking: Task<()>,
    is_searching_cancelled: Arc<AtomicBool>,
    searching: Option<[Task<()>; 2]>,
}

impl EventEmitter<SpaceDialogEvent> for SpaceDialog {}

impl SpaceDialog {
    pub fn new(
        connection: Option<Arc<SshConnection>>,
        folder: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.on_release(|this, _| {
            this.is_cancelled.store(true, Ordering::Relaxed);
            this.is_searching_cancelled.store(true, Ordering::Relaxed);
        })
        .detach();
        let mut this = Self {
            connection,
            folder: folder.clone(),
            known: HashMap::new(),
            start: folder,
            rebuildable: None,
            old_versions: Vec::new(),
            shows_rebuildable: false,
            focus,
            is_cancelled: Arc::default(),
            looking: Task::ready(()),
            is_searching_cancelled: Arc::default(),
            searching: None,
        };
        this.look(cx);
        this
    }

    fn go_to(&mut self, folder: String, cx: &mut Context<Self>) {
        self.folder = folder;
        self.look(cx);
        cx.notify();
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        self.is_cancelled.store(true, Ordering::Relaxed);
        self.looking = Task::ready(());
        if self.known.contains_key(&self.folder) {
            return;
        }
        let is_cancelled = Arc::<AtomicBool>::default();
        self.is_cancelled = is_cancelled.clone();
        let (connection, folder) = (self.connection.clone(), self.folder.clone());
        let adding = cx.background_executor().spawn({
            let folder = folder.clone();
            async move { used_space::look(connection.as_deref(), &folder, &is_cancelled) }
        });
        self.looking = cx.spawn(async move |this, cx| {
            let found = adding.await.map_err(|error| error.to_string());
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                this.known.insert(folder, found);
                cx.notify();
            });
        });
    }

    /// Goes through many folders, so this only begins when the user wants to see them.
    fn show_rebuildable(&mut self, cx: &mut Context<Self>) {
        self.shows_rebuildable = true;
        cx.notify();
        if self.searching.is_some() {
            return;
        }
        let (connection, folder) = (self.connection.clone(), self.start.clone());
        let is_cancelled = self.is_searching_cancelled.clone();
        let versions = cx.background_executor().spawn({
            let (is_local, is_cancelled) = (connection.is_none(), is_cancelled.clone());
            async move { if is_local { old_versions::find(&is_cancelled) } else { Vec::new() } }
        });
        let finding_versions = cx.spawn(async move |this, cx| {
            let found = versions.await;
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                this.old_versions = found;
                cx.notify();
            });
        });
        let searching = cx
            .background_executor()
            .spawn(async move { used_space::rebuildable(connection.as_deref(), &folder, &is_cancelled) });
        let searching = cx.spawn(async move |this, cx| {
            let found = searching.await.map_err(|error| error.to_string());
            // Fails only if the dialog has closed.
            let _ = this.update(cx, |this, cx| {
                this.rebuildable = Some(found);
                cx.notify();
            });
        });
        self.searching = Some([searching, finding_versions]);
    }

    fn row(&self, index: usize, item: &UsedSpace, largest: u64, cx: &mut Context<Self>) -> AnyElement {
        let name = if self.shows_rebuildable {
            let inside = item.path.strip_prefix(self.start.trim_end_matches('/')).unwrap_or(&item.path);
            inside.trim_start_matches('/')
        } else {
            file_name(&item.path)
        };
        let button = match (self.shows_rebuildable, item.is_folder) {
            (true, _) => Some(button(("delete-space", index), "Delete", used_space::delete_command(&item.path), cx)),
            (false, true) => Some(button(("go-to-space", index), "Go there", format!("cd {}", quoted(&item.path)), cx)),
            (false, false) => None,
        };
        let opens = (!self.shows_rebuildable && item.is_folder).then(|| item.path.clone());
        let icon = if item.is_folder { IconName::Folder } else { IconName::File };
        line(("space", index), icon, without_disguises(name), (item.size, largest), button, cx)
            .when_some(opens, |row, path| {
                row.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.go_to(path.clone(), cx)))
            })
            .into_any_element()
    }

    fn rows(&self, items: &[UsedSpace], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let largest = items.first().map_or(0, |item| item.size);
        items.iter().enumerate().map(|(index, item)| self.row(index, item, largest, cx)).collect()
    }

    fn version_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let largest = self.old_versions.first().map_or(0, |versions| versions.size);
        let rows = self.old_versions.iter().enumerate().map(|(index, versions)| {
            let count = versions.count;
            let name = format!("{}, {count} old version{}", versions.agent, if count == 1 { "" } else { "s" });
            let button = button(("delete-versions", index), "Delete", versions.delete_command(), cx);
            line(("versions", index), IconName::Folder, name, (versions.size, largest), Some(button), cx)
                .into_any_element()
        });
        rows.collect()
    }

    /// Where the list is, with the way up.
    fn place(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_top = self.shows_rebuildable || self.folder == "/";
        let folder = if self.shows_rebuildable { &self.start } else { &self.folder };
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ui::icon_button("folder-up", IconName::ArrowUp, "Folder above")
                    .disabled(is_top)
                    .on_click(cx.listener(|this, _, _, cx| this.go_to(parent(&this.folder).to_string(), cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    // The end tells which folder it is.
                    .text_ellipsis_start()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(theme::SMALL_TEXT)
                    .child(without_disguises(folder)),
            )
            .child(ui::segments(
                vec![
                    ui::segment("This folder", !self.shows_rebuildable, cx)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.shows_rebuildable = false;
                            cx.notify();
                        }))
                        .into_any_element(),
                    ui::segment("Can be built again", self.shows_rebuildable, cx)
                        .on_click(cx.listener(|this, _, _, cx| this.show_rebuildable(cx)))
                        .into_any_element(),
                ],
                cx,
            ))
    }
}

/// Puts a command at the prompt.
fn button(id: (&'static str, usize), label: &'static str, command: String, cx: &mut Context<SpaceDialog>) -> Button {
    Button::new(id).xsmall().label(label).tooltip(format!("Puts “{command}” at the prompt")).on_click(cx.listener(
        move |_, _, _, cx| {
            cx.stop_propagation();
            cx.emit(SpaceDialogEvent::Propose(command.clone()));
        },
    ))
}

/// A row with a size beside the largest one.
fn line(
    id: (&'static str, usize),
    icon: IconName,
    name: String,
    (used, largest): (u64, u64),
    button: Option<Button>,
    cx: &App,
) -> Stateful<Div> {
    let part = used as f32 / largest.max(1) as f32;
    let hover = cx.theme().list_hover;
    div()
        .id(id)
        .group("row")
        .flex_none()
        .h(px(30.0))
        .px_2()
        .rounded(theme::CONTROL_RADIUS)
        .hover(|row| row.bg(hover))
        .flex()
        .items_center()
        .gap_3()
        .child(Icon::new(icon).flex_none().size_4().text_color(cx.theme().muted_foreground))
        .child(div().flex_1().min_w_0().truncate().child(name))
        .children(
            button.map(|button| {
                div().flex_none().opacity(0.0).group_hover("row", |style| style.opacity(1.0)).child(button)
            }),
        )
        .child(div().flex_none().w(px(90.0)).h(px(4.0)).rounded_full().bg(cx.theme().muted).child(
            div().h_full().w(relative(part.clamp(0.0, 1.0))).rounded_full().bg(theme::host_color(HostColor::Blue, cx)),
        ))
        .child(ui::small(cx).flex_none().w(px(64.0)).text_right().child(size(used)))
}

impl Render for SpaceDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let note = |text: &str, cx: &App| vec![ui::small(cx).px_2().child(text.to_string()).into_any_element()];
        let (list, summary) = if self.shows_rebuildable {
            let hint = "Folders with packages and build results that git leaves out. The next build or install makes \
                        them again. Stop programs that use them first.";
            let (found, total) = match &self.rebuildable {
                None => (note("Looking for them. This can take a few minutes…", cx), None),
                Some(Err(error)) => (note(error, cx), None),
                Some(Ok(items)) if items.is_empty() => {
                    (note("No packages or build results below this folder.", cx), None)
                }
                Some(Ok(items)) => (self.rows(items, cx), Some(items.iter().map(|item| item.size).sum::<u64>())),
            };
            let mut rows = self.version_rows(cx);
            let versions = if rows.is_empty() {
                ""
            } else {
                " Of old versions of agents, the one in use and the newest are kept."
            };
            rows.extend(found);
            let old: u64 = self.old_versions.iter().map(|versions| versions.size).sum();
            let total = total.map(|total| format!("{} in all. ", size(total + old))).unwrap_or_default();
            (rows, format!("{total}{hint}{versions}"))
        } else {
            match self.known.get(&self.folder) {
                None => (note("Adding up. This can take a few minutes…", cx), String::new()),
                Some(Err(error)) => (note(error, cx), String::new()),
                Some(Ok(found)) => {
                    let more =
                        if found.is_incomplete { " Some of it can’t be read, so there may be more." } else { "" };
                    let rows = match self.rows(&found.items, cx) {
                        rows if rows.is_empty() => note("Nothing here takes up space.", cx),
                        rows => rows,
                    };
                    (rows, format!("{} in all, without other disks.{more}", size(found.total)))
                }
            }
        };
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_3()
            .child(ui::dialog_header(
                "What takes up space",
                cx.listener(|_, _, _, cx| cx.emit(SpaceDialogEvent::Close)),
            ))
            .child(self.place(cx))
            // The dialog doesn’t jump once they are found.
            .child(
                div()
                    .id(SharedString::from(self.folder.clone()))
                    .h(px(360.0))
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .children(list),
            )
            .child(ui::small(cx).min_h(px(36.0)).child(summary));
        ui::dialog(px(680.0), content, cx)
    }
}
