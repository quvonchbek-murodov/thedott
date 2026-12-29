use std::ops::Range;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::file_item::{file_name, join, parent};
use thedott_core::models::{Bookmark, FileItem, HostColor, SshHost};
use thedott_core::services::file_comparison::Computer;
use thedott_core::services::{FileError, FileService, app_paths, shell_integration};

use super::name_dialog::NameQuestion;
use super::review_pane::kind_letter;
use super::sidebar::dragged_row;
use super::workspace::Workspace;
use crate::actions::{ShowTerminal, ToggleHiddenFiles};
use crate::session::{Row, Session, SessionStatus, Transfer};
use crate::settings::Settings;
use crate::stores::Stores;
use crate::ui::{empty_state, icon_button};
use crate::{app, prompt, theme};

actions!(
    files,
    [PreviousFile, NextFile, CloseFolder, OpenFolder, OpenFile, InsertPath, RenameFile, DeleteFile, LeaveFiles]
);

pub fn bind_keys(cx: &mut App) {
    let context = Some("Files");
    cx.bind_keys([
        KeyBinding::new("up", PreviousFile, context),
        KeyBinding::new("down", NextFile, context),
        KeyBinding::new("left", CloseFolder, context),
        KeyBinding::new("right", OpenFolder, context),
        KeyBinding::new("enter", OpenFile, context),
        KeyBinding::new("cmd-enter", InsertPath, context),
        KeyBinding::new("f2", RenameFile, context),
        KeyBinding::new("cmd-backspace", DeleteFile, context),
        KeyBinding::new("escape", LeaveFiles, context),
    ]);
}

/// The files of the terminal in front.
pub struct FilesPanel {
    workspace: WeakEntity<Workspace>,
    stores: Stores,
    session: Option<Entity<Session>>,
    rows: Vec<Row>,
    /// The item under the pointer when the menu opened, or `None` for the folder itself.
    menu_item: Option<FileItem>,
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    shown_root: Option<String>,
    focus: FocusHandle,
    /// The selected file is to be scrolled to once its folder has been read.
    is_revealing: bool,
    _subscriptions: Vec<Subscription>,
}

/// A file or folder while it is dragged to a terminal or another folder.
#[derive(Clone)]
pub struct DraggedFile {
    pub path: String,
    /// The server it is on, or `None` for this Mac.
    pub host: Option<SshHost>,
}

impl DraggedFile {
    /// Whether its path means the same file on this computer.
    pub fn is_on(&self, host: Option<&SshHost>) -> bool {
        Bookmark { host: self.host.clone(), path: String::new() }.is_on(host)
    }
}

impl Render for DraggedFile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        dragged_row(file_name(&self.path).to_string(), cx)
    }
}

/// Where files are changed, which stays the same if the user goes to another terminal before they answer a question.
#[derive(Clone)]
struct Place {
    session: Entity<Session>,
    files: Arc<dyn FileService>,
    server: Option<String>,
}

impl Place {
    /// Tells the files that are open in any terminal where they are now.
    fn moved(
        &self,
        path: String,
        destination: String,
    ) -> impl FnOnce(&mut Session, &mut Window, &mut Context<Session>) + use<> {
        let server = self.server.clone();
        // One of the terminals is the one being changed.
        move |_, _, cx| {
            cx.defer(move |cx| {
                for (session, _) in app::sessions(cx) {
                    session.update(cx, |session, cx| session.moved(server.as_deref(), &path, &destination, cx));
                }
            });
        }
    }

    /// Changes files in the background, then shows the result in the list.
    fn change(
        self,
        failure_title: String,
        action: impl FnOnce(&dyn FileService) -> Result<(), FileError> + Send + 'static,
        then: impl FnOnce(&mut Session, &mut Window, &mut Context<Session>) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Self { session, files, .. } = self;
        let changing = window.spawn(cx, async move |cx| {
            let result = cx.background_executor().spawn(async move { action(&*files) }).await;
            // Fails only if the window has closed.
            let _ = session.update_in(cx, |session, window, cx| {
                match result {
                    Ok(()) => then(session, window, cx),
                    Err(error) => prompt::show_error(&failure_title, &error.to_string(), window, cx),
                }
                session.tree.update(cx, |tree, cx| tree.refresh(cx));
                session.mark_changed_files(cx);
            });
        });
        changing.detach();
    }
}

impl FilesPanel {
    pub fn new(workspace: WeakEntity<Workspace>, stores: Stores, cx: &mut Context<Self>) -> Self {
        Self {
            workspace,
            stores,
            session: None,
            rows: Vec::new(),
            menu_item: None,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            shown_root: None,
            focus: cx.focus_handle(),
            is_revealing: false,
            _subscriptions: Vec::new(),
        }
    }

    pub fn show(&mut self, session: Entity<Session>, cx: &mut Context<Self>) {
        if self.session.as_ref() == Some(&session) {
            return;
        }
        let tree = session.read(cx).tree.clone();
        self._subscriptions = vec![
            cx.observe(&session, |_, _, cx| cx.notify()),
            cx.observe(&tree, |this, tree, cx| {
                let root = tree.read(cx).root().map(String::from);
                if this.shown_root != root {
                    this.shown_root = root;
                    this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
                this.update_rows(cx);
            }),
            cx.observe_global::<Settings>(|this, cx| {
                this.update_rows(cx);
                // Nobody has looked while the panel was closed.
                this.mark_changed_files(cx);
            }),
        ];
        self.shown_root = tree.read(cx).root().map(String::from);
        self.session = Some(session);
        self.update_rows(cx);
        self.mark_changed_files(cx);
    }

    fn update_rows(&mut self, cx: &mut Context<Self>) {
        let tree = self.session.as_ref().map(|session| session.read(cx).tree.read(cx));
        self.rows = tree.map(|tree| tree.rows(Settings::get(cx).shows_hidden_files)).unwrap_or_default();
        if self.is_revealing
            && let Some(index) = self.selected_index()
        {
            self.is_revealing = false;
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn header(&self, root: String, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let panel = cx.weak_entity();
        let folder = root.clone();
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_0p5()
            .pl_3()
            .pr_1p5()
            .py_1p5()
            .child(
                div()
                    .id("folder")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(file_name(&root).to_string())
                    .tooltip({
                        let root = root.clone();
                        move |window, cx| gpui_kit::component::tooltip::Tooltip::new(root.clone()).build(window, cx)
                    }),
            )
            .child(
                icon_button("enclosing-folder", IconName::ArrowUp, "Enclosing folder").disabled(root == "/").on_click(
                    cx.listener(move |this, _, _, cx| {
                        let Some(session) = &this.session else { return };
                        let (tree, files) = (session.read(cx).tree.clone(), session.read(cx).files().cloned());
                        tree.update(cx, |tree, cx| tree.show(parent(&root).into(), files, cx));
                    }),
                ),
            )
            .child(self.bookmarks(cx))
            .child(icon_button("refresh", IconName::RefreshCw, "Refresh").on_click(cx.listener(|this, _, _, cx| {
                this.refresh(cx);
            })))
            .child(
                icon_button("add", IconName::Plus, "New file or folder")
                    .dropdown_menu(move |menu, _, cx| Self::new_items(menu, &panel, folder.clone(), cx)),
            )
    }

    /// The bookmarked folders on this computer, behind a button that shows whether this folder is one.
    fn bookmarks(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let current = self.session.as_ref().zip(self.shown_root.clone());
        let current = current.map(|(session, root)| session.read(cx).bookmark(root));
        let store = self.stores.bookmarks.read(cx);
        let is_marked = current.as_ref().is_some_and(|current| store.contains(current));
        let host = current.as_ref().and_then(|current| current.host.as_ref());
        let saved: Vec<Bookmark> = store.on(host).cloned().collect();
        let workspace = self.workspace.clone();
        let (panel, color) = (cx.weak_entity(), if is_marked { cx.theme().link } else { cx.theme().muted_foreground });
        icon_button("bookmarks", Icon::new(IconName::Bookmark).text_color(color), "Bookmarks").dropdown_menu(
            move |menu, _, _| {
                let menu = saved.iter().fold(menu, |menu, bookmark| {
                    let (workspace, label) = (workspace.clone(), bookmark.path.clone());
                    let label = if bookmark.host.is_none() { app_paths::abbreviate_home(&label) } else { label };
                    let bookmark = bookmark.clone();
                    menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        // Fails only if the window has closed.
                        let _ = workspace.update(cx, |this, cx| this.open_bookmark(bookmark.clone(), window, cx));
                    }))
                });
                let label = if is_marked { "Remove this bookmark" } else { "Bookmark this folder" };
                menu.when(!saved.is_empty(), |menu| menu.separator()).item(Self::item(
                    label,
                    &panel,
                    |this, window, cx| this.toggle_bookmark(window, cx),
                ))
            },
        )
    }

    /// Adds or removes a bookmark for the folder shown.
    pub fn toggle_bookmark(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((session, root)) = self.session.as_ref().zip(self.shown_root.clone()) else { return };
        let bookmark = session.read(cx).bookmark(root);
        let result = self.stores.bookmarks.update(cx, |store, cx| {
            cx.notify();
            store.toggle(bookmark)
        });
        if let Err(error) = result {
            prompt::show_error("The bookmark couldn’t be saved", &error.to_string(), window, cx);
        }
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            let tree = session.read(cx).tree.clone();
            tree.update(cx, |tree, cx| tree.refresh(cx));
        }
        if let Some(session) = &self.session {
            session.update(cx, |session, _| session.retry_file_marks());
        }
        self.mark_changed_files(cx);
    }

    fn mark_changed_files(&self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.update(cx, |session, cx| session.mark_changed_files(cx));
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// Goes to the files from the keyboard, and there to the one that is open in front.
    pub fn show_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path =
            self.session.clone().and_then(|session| session.update(cx, |session, cx| session.reveal_document(cx)));
        if path.is_some() {
            self.selected = path;
            self.is_revealing = true;
            self.update_rows(cx);
        }
        self.take_keyboard(window, cx);
    }

    /// Shows the files, and lets the keyboard move among them.
    pub fn take_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Settings::update(cx, |settings| settings.shows_files = true);
        if self.selected_index().is_none() && !self.is_revealing {
            self.select(0, cx);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.rows.iter().position(|row| matches!(row, Row::Item { item, .. } if item.path == *selected))
    }

    fn selected_item(&self) -> Option<FileItem> {
        match self.rows.get(self.selected_index()?)? {
            Row::Item { item, .. } => Some(item.clone()),
            Row::Error { .. } => None,
        }
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(Row::Item { item, .. }) = self.rows.get(index) {
            self.selected = Some(item.path.clone());
            self.is_revealing = false;
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    /// Selects what is beside a file that is gone, if it was selected.
    fn leave(&mut self, gone: &str) {
        let Some(index) = self.selected_index().filter(|_| self.selected.as_deref() == Some(gone)) else { return };
        let inside = format!("{gone}/");
        let path = |row: &Row| match row {
            Row::Item { item, .. } if !item.path.starts_with(&inside) => Some(item.path.clone()),
            _ => None,
        };
        let below = self.rows[index + 1..].iter().find_map(path);
        self.selected = below.or_else(|| self.rows[..index].iter().rev().find_map(path));
    }

    /// Selects the nearest row above or below. What says that a folder can’t be read is passed over.
    fn step(&mut self, is_down: bool, cx: &mut Context<Self>) {
        let is_item = |index: &usize| matches!(self.rows[*index], Row::Item { .. });
        let next = match self.selected_index() {
            None => (0..self.rows.len()).find(is_item),
            Some(current) if is_down => (current + 1..self.rows.len()).find(is_item),
            Some(current) => (0..current).rev().find(is_item),
        };
        if let Some(next) = next {
            self.select(next, cx);
        }
    }

    /// Opens or closes the selected folder. Moves into it, or to the folder around it, if it already is.
    fn turn(&mut self, opens: bool, cx: &mut Context<Self>) {
        let Some(index) = self.selected_index() else { return self.step(true, cx) };
        let Some(Row::Item { item, is_expanded, .. }) = self.rows.get(index).cloned() else { return };
        if item.is_directory && is_expanded != opens {
            self.toggle(&item.path, cx);
        } else if opens && item.is_directory {
            self.step(true, cx);
        } else if !opens {
            let folder = parent(&item.path);
            let above = self.rows.iter().position(|row| matches!(row, Row::Item { item, .. } if item.path == folder));
            if let Some(above) = above {
                self.select(above, cx);
            }
        }
    }

    fn toggle(&self, folder: &str, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            let tree = session.read(cx).tree.clone();
            tree.update(cx, |tree, cx| tree.toggle(folder, cx));
        }
    }

    fn insert_path(&self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.update(cx, |session, cx| session.insert_path(path, window, cx));
        }
    }

    fn open(&mut self, item: &FileItem, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(item.path.clone());
        if item.is_directory {
            self.toggle(&item.path, cx);
        } else if let Some(session) = &self.session {
            session.update(cx, |session, cx| session.open(item.path.clone(), None, window, cx));
        }
        cx.notify();
    }

    fn rows(&mut self, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let has_keyboard = self.focus.is_focused(window);
        range.filter_map(|index| Some(self.row(index, self.rows.get(index)?.clone(), has_keyboard, cx))).collect()
    }

    fn row(&self, index: usize, row: Row, has_keyboard: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (hover, active, muted, ring) = (theme.list_hover, theme.list_active, theme.muted_foreground, theme.ring);
        // The list gives each row the width of its text, unless the row asks for all of it.
        let slot = |row: AnyElement| div().w_full().h(px(26.0)).px_1p5().child(row).into_any_element();
        let line =
            |depth: usize| div().size_full().pr_2().pl(px(6.0 + 14.0 * depth as f32)).flex().items_center().gap_1p5();
        let (item, depth, is_expanded) = match row {
            Row::Error { text, depth } => {
                return slot(line(depth).text_color(muted).child(div().truncate().child(text)).into_any_element());
            }
            Row::Item { item, depth, is_expanded } => (item, depth, is_expanded),
        };
        let chevron = if is_expanded { IconName::ChevronDown } else { IconName::ChevronRight };
        let is_selected = self.selected.as_ref() == Some(&item.path);
        // Files dropped on a file go beside it.
        let target = if item.is_directory { item.path.clone() } else { parent(&item.path).to_string() };
        let host = self.session.as_ref().and_then(|session| session.read(cx).host().cloned());
        let dragged = DraggedFile { path: item.path.clone(), host };
        let folder = target.clone();
        let row = line(depth)
            .id(index)
            .rounded(px(6.0))
            .border_1()
            .border_color(if is_selected && has_keyboard { ring } else { transparent_black() })
            .when(is_selected, |row| row.bg(active))
            .when(!is_selected, |row| row.hover(|style| style.bg(hover)))
            .when(item.name().starts_with('.'), |row| row.text_color(muted))
            .when(item.is_directory, |row| row.drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(active)))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                this.upload(paths, target.clone(), window, cx);
            }))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .when(item.is_directory, |row| row.drag_over::<DraggedFile>(move |style, _, _, _| style.bg(active)))
            .on_drop(cx.listener(move |this, dragged: &DraggedFile, window, cx| {
                this.move_file(dragged, folder.clone(), window, cx);
            }))
            .child(
                div()
                    .size_3()
                    .flex_none()
                    .children(item.is_directory.then(|| Icon::new(chevron).size_3().text_color(muted))),
            )
            .child(Icon::new(icon(&item, is_expanded)).size_4().flex_none().text_color(muted))
            .child(div().flex_1().min_w_0().truncate().child(item.name().to_string()))
            .children(self.mark(&item, cx))
            .on_mouse_down(MouseButton::Right, {
                let item = item.clone();
                cx.listener(move |this, _, _, cx| {
                    this.menu_item = Some(item.clone());
                    this.selected = Some(item.path.clone());
                    cx.notify();
                })
            })
            .on_click(cx.listener(move |this, _, window, cx| this.open(&item, window, cx)));
        slot(row.into_any_element())
    }

    /// Says that a file, or something in a folder, isn’t as in the last commit.
    fn mark(&self, item: &FileItem, cx: &App) -> Option<AnyElement> {
        let changed = self.session.as_ref()?.read(cx).changed_files();
        if item.is_directory && changed.is_inside(&item.path) {
            let color = theme::host_color(HostColor::Orange, cx);
            return Some(div().flex_none().size_1p5().mr_0p5().rounded_full().bg(color).into_any_element());
        }
        Some(kind_letter(changed.kind(&item.path)?, cx).into_any_element())
    }

    fn upload(&mut self, paths: &ExternalPaths, directory: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = self.session.clone() {
            session.update(cx, |session, cx| session.upload(paths.paths().to_vec(), directory, window, cx));
        }
    }

    /// Lets the user pick files and folders on this Mac to copy to a folder on the server.
    fn choose_upload(&mut self, directory: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let Some(files) = session.read(cx).files().cloned() else { return };
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("Upload".into()),
        });
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            // Fails only if the window has closed.
            let _ = session.update_in(cx, |session, window, cx| {
                // The terminal may have left the server in the meantime.
                if session.files().is_some_and(|current| Arc::ptr_eq(current, &files)) {
                    session.upload(paths, directory, window, cx);
                }
            });
        })
        .detach();
    }

    fn is_on_server(&self, cx: &App) -> bool {
        let files = self.session.as_ref().and_then(|session| session.read(cx).files());
        files.is_some_and(|files| !files.is_local())
    }

    // Menus

    fn item(
        label: &'static str,
        panel: &WeakEntity<Self>,
        choice: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> PopupMenuItem {
        let panel = panel.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            // Fails only if the window has closed.
            let _ = panel.update(cx, |this, cx| choice(this, window, cx));
        })
    }

    fn new_items(menu: PopupMenu, panel: &WeakEntity<Self>, directory: String, cx: &App) -> PopupMenu {
        let is_on_server = panel.upgrade().is_some_and(|panel| panel.read(cx).is_on_server(cx));
        let (folder, target) = (directory.clone(), directory.clone());
        menu.item(Self::item("New file…", panel, move |this, window, cx| {
            this.create(directory.clone(), false, window, cx)
        }))
        .item(Self::item("New folder…", panel, move |this, window, cx| this.create(folder.clone(), true, window, cx)))
        .when(is_on_server, |menu| {
            menu.item(Self::item("Upload…", panel, move |this, window, cx| {
                this.choose_upload(target.clone(), window, cx);
            }))
        })
    }

    fn hidden_files_item(menu: PopupMenu, cx: &App) -> PopupMenu {
        let is_on = Settings::get(cx).shows_hidden_files;
        menu.menu_with_check("Show hidden files", is_on, Box::new(ToggleHiddenFiles))
    }

    /// This computer and the others that have a terminal in this window, each once.
    fn computers(&self, cx: &App) -> Option<(Computer, Vec<Computer>)> {
        let here = self.session.as_ref()?.read(cx).computer(cx)?;
        let mut others: Vec<Computer> = Vec::new();
        let workspace = self.workspace.upgrade()?;
        // A server that doesn’t answer would keep the user waiting.
        let sessions = workspace.read(cx).sessions.iter().map(|session| session.read(cx));
        for computer in sessions.filter(|session| !session.is_silent()).filter_map(|session| session.computer(cx)) {
            if !others.iter().chain([&here]).any(|known| known.is_same_computer(&computer)) {
                others.push(computer);
            }
        }
        Some((here, others))
    }

    fn menu(menu: PopupMenu, panel: &WeakEntity<Self>, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
        let Some(this) = panel.upgrade() else { return menu };
        let this = this.read(cx);
        let Some(item) = this.menu_item.clone() else {
            return match this.shown_root.clone() {
                Some(root) => Self::hidden_files_item(Self::new_items(menu, panel, root, cx).separator(), cx),
                None => menu,
            };
        };
        let is_on_server = this.is_on_server(cx);
        let menu = if item.is_directory {
            let path = item.path.clone();
            let go = Self::item("Go to folder", panel, move |this, _, cx| {
                if let Some(session) = this.session.clone() {
                    session.update(cx, |session, cx| session.go_to(path.clone(), cx));
                }
            });
            Self::new_items(menu.item(go).separator(), panel, item.path.clone(), cx)
        } else {
            let (path, followed) = (item.path.clone(), item.path.clone());
            let is_at_prompt = this.session.as_ref().is_some_and(|session| session.read(cx).is_at_prompt(cx));
            let is_compressed = shell_integration::decompressor(&item.path).is_some();
            let label = if is_compressed { "Show end in terminal" } else { "Follow in terminal" };
            let follow = Self::item(label, panel, move |this, window, cx| {
                if let Some(session) = this.session.clone() {
                    session.update(cx, |session, cx| session.follow(&followed, window, cx));
                }
            });
            let (workspace, compared) = (this.workspace.clone(), item.path.clone());
            let places = this.computers(cx).filter(|(_, others)| !others.is_empty());
            let menu = menu
                .item(Self::item("Open", panel, move |this, window, cx| {
                    if let Some(session) = this.session.clone() {
                        session.update(cx, |session, cx| session.open(path.clone(), None, window, cx));
                    }
                }))
                .item(follow.disabled(!is_at_prompt));
            match places {
                Some((here, others)) => menu.submenu("Compare with", window, cx, move |menu, _, _| {
                    others.iter().fold(menu, |menu, there| {
                        let label = there.host().map_or("This Mac", SshHost::display_name).to_string();
                        let (workspace, path) = (workspace.clone(), compared.clone());
                        let (here, there) = (here.clone(), there.clone());
                        menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                            // Fails only if the window has closed.
                            let _ = workspace.update(cx, |this, cx| {
                                this.compare(path.clone(), here.clone(), there.clone(), window, cx);
                            });
                        }))
                    })
                }),
                None => menu,
            }
        };
        let (path, inserted) = (item.path.clone(), item.path.clone());
        let (renamed, downloaded, shown) = (item.clone(), item.clone(), item.clone());
        let menu = menu
            .when(is_on_server, |menu| {
                menu.item(Self::item("Download", panel, move |this, window, cx| {
                    if let Some(session) = this.session.clone() {
                        session.update(cx, |session, cx| session.download(downloaded.clone(), window, cx));
                    }
                }))
            })
            .separator()
            .item(Self::item("Insert path in terminal", panel, move |this, window, cx| {
                this.insert_path(inserted.clone(), window, cx);
            }))
            .item(Self::item("Copy path", panel, move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
            }))
            .item(Self::item("Rename…", panel, move |this, window, cx| this.rename(renamed.clone(), window, cx)))
            .item(Self::item("Permissions…", panel, move |this, window, cx| {
                this.change_permissions(shown.clone(), window, cx);
            }))
            .separator();
        Self::hidden_files_item(menu, cx)
            .separator()
            .item(Self::item("Delete…", panel, move |this, window, cx| this.delete(item.clone(), window, cx)).danger())
    }

    fn ask_name(
        &self,
        question: NameQuestion,
        commit: impl Fn(String, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Fails only if the window has closed.
        let _ = self.workspace.update(cx, |workspace, cx| workspace.ask_name(question, commit, window, cx));
    }

    fn place(&self, cx: &App) -> Option<Place> {
        let session = self.session.clone()?;
        let files = session.read(cx).files().cloned()?;
        let server = session.read(cx).server().map(String::from);
        Some(Place { session, files, server })
    }

    fn create(&mut self, directory: String, is_folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let title = if is_folder { "New folder" } else { "New file" };
        let Some(place) = self.place(cx) else { return };
        let commit = move |name: String, window: &mut Window, cx: &mut App| {
            let (place, path) = (place.clone(), join(&directory, &name));
            let created = path.clone();
            let create = move |files: &dyn FileService| {
                files.create_directories_above(&created)?;
                if is_folder { files.create_directory(&created) } else { files.create_file(&created) }
            };
            let show = move |session: &mut Session, window: &mut Window, cx: &mut Context<Session>| {
                session.tree.update(cx, |tree, _| tree.open_above(&path));
                if !is_folder {
                    session.open(path, None, window, cx);
                }
            };
            let failure = if is_folder { "The folder couldn’t be created" } else { "The file couldn’t be created" };
            place.change(failure.into(), create, show, window, cx);
        };
        let question = NameQuestion {
            title: title.into(),
            button: "Create",
            hint: "Name",
            name: String::new(),
            check: wrong_path,
        };
        self.ask_name(question, commit, window, cx);
    }

    fn rename(&mut self, item: FileItem, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.place(cx) else { return };
        let (name, panel) = (item.name().to_string(), cx.weak_entity());
        let commit = move |name: String, window: &mut Window, cx: &mut App| {
            if name == item.name() {
                return;
            }
            let (path, destination) = (item.path.clone(), join(parent(&item.path), &name));
            let (from, to) = (path.clone(), destination.clone());
            let (moved, panel) = (place.moved(path, destination.clone()), panel.clone());
            let then = move |session: &mut Session, window: &mut Window, cx: &mut Context<Session>| {
                moved(session, window, cx);
                // Fails only if the window has closed.
                let _ = panel.update(cx, |this, _| this.selected = Some(destination));
            };
            place.clone().change(
                format!("“{}” couldn’t be renamed", item.name()),
                move |files| files.rename(&from, &to),
                then,
                window,
                cx,
            );
        };
        let title = format!("Rename “{name}”");
        self.ask_name(
            NameQuestion { title, button: "Rename", hint: "Name", name, check: wrong_name },
            commit,
            window,
            cx,
        );
    }

    /// Moves a file or folder after asking, since a drag is easily let go in the wrong place.
    fn move_file(&mut self, dragged: &DraggedFile, folder: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.place(cx) else { return };
        let path = dragged.path.clone();
        let is_inside_itself = folder == path || folder.starts_with(&format!("{path}/"));
        if !dragged.is_on(place.session.read(cx).host()) || parent(&path) == folder || is_inside_itself {
            return;
        }
        let name = file_name(&path).to_string();
        let answer = window.prompt(
            PromptLevel::Info,
            &format!("Move “{name}” to “{}”?", file_name(&folder)),
            Some(&folder),
            &[PromptButton::ok("Move"), PromptButton::cancel("Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |_, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let destination = join(&folder, &name);
            let (from, to) = (path.clone(), destination.clone());
            let moved = place.moved(path, destination);
            // Fails only if the window has closed.
            let _ = cx.update(|window, cx| {
                place.change(
                    format!("“{name}” couldn’t be moved"),
                    move |files| files.rename(&from, &to),
                    moved,
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    fn change_permissions(&mut self, item: FileItem, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.place(cx) else { return };
        let current = cx.background_executor().spawn({
            let (files, path) = (place.files.clone(), item.path.clone());
            async move { files.permissions(&path) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let current = current.await;
            // Fails only if the window has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                let failure = format!("The permissions of “{}” couldn’t be changed", item.name());
                let current = match current {
                    Ok(current) => current,
                    Err(error) => return prompt::show_error(&failure, &error.to_string(), window, cx),
                };
                let (title, is_directory) = (format!("Permissions of “{}”", item.name()), item.is_directory);
                let commit = move |permissions: u32, window: &mut Window, cx: &mut App| {
                    let path = item.path.clone();
                    let change = move |files: &dyn FileService| files.set_permissions(&path, permissions);
                    place.clone().change(failure.clone(), change, |_, _, _| {}, window, cx);
                };
                let _ = this.workspace.update(cx, |workspace, cx| {
                    workspace.ask_permissions(title, is_directory, current, commit, window, cx);
                });
            });
        })
        .detach();
    }

    fn delete(&mut self, item: FileItem, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.place(cx) else { return };
        let detail = if place.files.is_local() {
            "It will be moved to the Trash."
        } else {
            "It will be deleted from the server. You can’t undo this."
        };
        let answer = window.prompt(
            PromptLevel::Critical,
            &format!("Delete “{}”?", item.name()),
            Some(detail),
            &[PromptButton::new("Delete"), PromptButton::cancel("Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |panel, cx| {
            if answer.await != Ok(0) {
                return;
            }
            // Fails only if the window has closed, also below.
            let _ = cx.update(|window, cx| {
                let title = format!("“{}” couldn’t be deleted", item.name());
                let path = item.path.clone();
                let then = move |_: &mut Session, _: &mut Window, cx: &mut Context<Session>| {
                    let _ = panel.update(cx, |this, _| this.leave(&path));
                };
                place.change(title, move |files| files.delete(&item), then, window, cx);
            });
        })
        .detach();
    }
}

impl Render for FilesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(entity) = &self.session else { return div().into_any_element() };
        let session = entity.read(cx);
        let root = session.tree.read(cx).root().filter(|_| session.files().is_some()).map(String::from);
        let Some(root) = root else {
            return if session.status() == SessionStatus::Ended {
                empty_state(IconName::Unplug, "Not connected", "Reconnect to browse files.", cx).into_any_element()
            } else if let Some(error) = session.files_error() {
                empty_state(IconName::FolderX, "No file access", error, cx).into_any_element()
            } else {
                let detail = "Files appear after you log in. Check the terminal for a password or key prompt.";
                empty_state(IconName::Network, "Waiting to connect", detail, cx).into_any_element()
            };
        };
        let transfers: Vec<_> = session.transfers().iter().map(|transfer| transfer_row(entity, transfer, cx)).collect();
        let panel = cx.weak_entity();
        let (target, folder, highlight) = (root.clone(), root.clone(), cx.theme().list_hover);
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_size(theme::TEXT)
            .child(self.header(root, cx))
            .child(
                div()
                    .id("files")
                    .flex_1()
                    .min_h_0()
                    // Runs before a row's own handler, which then names the item.
                    .capture_any_mouse_down(cx.listener(|this, _, window, _| {
                        this.menu_item = None;
                        // The keyboard stays where it is, which is mostly the terminal.
                        window.prevent_default();
                    }))
                    .track_focus(&self.focus)
                    .key_context("Files")
                    .on_action(cx.listener(|this, _: &PreviousFile, _, cx| this.step(false, cx)))
                    .on_action(cx.listener(|this, _: &NextFile, _, cx| this.step(true, cx)))
                    .on_action(cx.listener(|this, _: &CloseFolder, _, cx| this.turn(false, cx)))
                    .on_action(cx.listener(|this, _: &OpenFolder, _, cx| this.turn(true, cx)))
                    .on_action(cx.listener(|this, _: &OpenFile, window, cx| {
                        if let Some(item) = this.selected_item() {
                            this.open(&item, window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &InsertPath, window, cx| {
                        if let Some(item) = this.selected_item() {
                            this.insert_path(item.path, window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &RenameFile, window, cx| {
                        if let Some(item) = this.selected_item() {
                            this.rename(item, window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &DeleteFile, window, cx| {
                        if let Some(item) = this.selected_item() {
                            this.delete(item, window, cx);
                        }
                    }))
                    .on_action(|_: &LeaveFiles, window, cx| window.dispatch_action(Box::new(ShowTerminal), cx))
                    .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(highlight))
                    // A row under the pointer takes the files first.
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                        this.upload(paths, target.clone(), window, cx);
                    }))
                    .on_drop(cx.listener(move |this, dragged: &DraggedFile, window, cx| {
                        this.move_file(dragged, folder.clone(), window, cx);
                    }))
                    .child(
                        uniform_list("file-rows", self.rows.len(), cx.processor(Self::rows))
                            .track_scroll(&self.scroll)
                            .size_full(),
                    )
                    .context_menu(move |menu, window, cx| Self::menu(menu, &panel, window, cx)),
            )
            .children(transfers)
            .into_any_element()
    }
}

fn icon(item: &FileItem, is_expanded: bool) -> IconName {
    if item.is_directory {
        return if is_expanded { IconName::FolderOpen } else { IconName::Folder };
    }
    let name = item.name().to_lowercase();
    match name.rsplit_once('.').map(|(_, extension)| extension).unwrap_or_default() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico" => IconName::FileImage,
        "zip" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "tar" | "7z" => IconName::FileArchive,
        "sh" | "bash" | "zsh" | "fish" => IconName::FileTerminal,
        "json" | "yml" | "yaml" | "toml" | "ini" | "conf" | "cfg" | "env" => IconName::FileCog,
        "md" | "txt" | "log" | "" => IconName::FileText,
        _ => IconName::FileCode,
    }
}

/// A copy that is running, or a finished download that can be shown in the Finder.
pub(super) fn transfer_row(session: &Entity<Session>, transfer: &Transfer, cx: &App) -> impl IntoElement + use<> {
    let (id, progress) = (transfer.id, transfer.progress.clone());
    let session = session.clone();
    let is_running = transfer.result.is_none();
    let label = if is_running { "Stop" } else { "Dismiss" };
    let show = transfer.result.clone().map(|path| {
        Button::new(("show-download", id)).small().label("Show in Finder").on_click(move |_, _, cx| {
            cx.reveal_path(&path);
        })
    });
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_1p5()
        .pl_3()
        .pr_1p5()
        .py_2()
        .border_t_1()
        .border_color(cx.theme().border)
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().flex_1().min_w_0().truncate().child(transfer.label.clone()))
                .child(icon_button(("end-transfer", id), IconName::X, label).on_click(move |_, _, cx| {
                    if is_running {
                        progress.cancel();
                    } else {
                        session.update(cx, |session, cx| session.dismiss_transfer(id, cx));
                    }
                })),
        )
        .children(
            is_running.then(|| {
                div().pr_1p5().child(Progress::new(("transfer", id)).value(transfer.progress.fraction() * 100.0))
            }),
        )
        .children(show.map(|show| div().flex().child(show)))
}

/// Folders may go before the name of something new. Those that are missing are created too.
fn wrong_path(path: &str) -> Option<&'static str> {
    path.split('/').find_map(|name| match name {
        "" => Some("A name is missing before or after “/”."),
        name => wrong_name(name),
    })
}

fn wrong_name(name: &str) -> Option<&'static str> {
    match name {
        "." | ".." => Some("This name is reserved. Choose another one."),
        _ if name.contains('/') => Some("A name can’t contain “/”."),
        _ => None,
    }
}
