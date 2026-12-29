use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Icon};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::file_item::file_name;
use thedott_core::models::{HostColor, HostFolder, SshHost};
use thedott_core::services::{ProgramState, ProgramStatus};

use super::workspace::Workspace;
use crate::actions::{NewAgentTask, NewTerminal, ShowQuickOpen, ShowSettings};
use crate::session::{Session, SessionKind, SessionStatus};
use crate::theme;
use crate::ui::{self, icon_button};

/// A shorter time only makes the list restless.
const SHOWN_TIME: Duration = Duration::from_secs(60);

/// The open terminals and the known hosts, so that any of them is a click away.
pub fn render(workspace: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement + use<> {
    let store = workspace.stores.hosts.read(cx);
    let config_hosts: Vec<SshHost> = store.config_hosts().cloned().collect();
    let loose_hosts: Vec<SshHost> = store.hosts_in("").cloned().collect();
    let folders: Vec<(HostFolder, Vec<SshHost>)> = store
        .folders()
        .iter()
        .map(|folder| (folder.clone(), store.hosts_in(&folder.name).cloned().collect()))
        .collect();
    let is_empty = store.hosts().is_empty() && folders.is_empty();
    let load_error = store.load_error().map(String::from);
    let muted = cx.theme().muted_foreground;
    let drop_highlight = cx.theme().list_hover;
    let this = cx.weak_entity();

    div()
        .size_full()
        .flex()
        .flex_col()
        .pl_2()
        .child(
            row("new-terminal", IconName::Plus, false, cx)
                .child("New terminal")
                .child(shortcut("⌘T", cx))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(NewTerminal), cx)),
        )
        .child(
            row("new-agent-task", IconName::Bot, false, cx)
                .child("New agent task")
                .child(shortcut("⇧⌘T", cx))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(NewAgentTask), cx)),
        )
        .child(
            row("quick-open", IconName::Search, false, cx)
                .child("Quick open")
                .child(shortcut("⌘P", cx))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowQuickOpen), cx)),
        )
        .child(
            div()
                .id("sidebar-lists")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                // Dropping a host outside the folders takes it out of its folder.
                .on_drop(cx.listener(|this, dragged: &DraggedHost, window, cx| {
                    let id = dragged.0.id;
                    this.change_hosts(|store| store.move_host(id, ""), window, cx);
                }))
                .child(heading("Terminals", cx))
                .children(terminals(workspace, cx))
                .child(
                    heading("Saved hosts", cx)
                        .id("hosts-heading")
                        .rounded(theme::CONTROL_RADIUS)
                        .drag_over::<DraggedHost>(move |style, _, _, _| style.bg(drop_highlight))
                        .child(icon_button("add-host", IconName::Plus, "Add a host or folder").dropdown_menu(
                            move |menu, _, _| {
                                menu.item(choice("New host…", &this, |this, window, cx| {
                                    this.edit_host(SshHost::default(), window, cx);
                                }))
                                .item(choice(
                                    "New folder…",
                                    &this,
                                    |this, window, cx| {
                                        this.add_host_folder(None, window, cx);
                                    },
                                ))
                            },
                        )),
                )
                .children(is_empty.then(|| {
                    match load_error {
                        Some(error) => div().px_2().py_1().text_color(muted).child(error).into_any_element(),
                        None => row("add-first-host", IconName::Server, false, cx)
                            .text_color(muted)
                            .child("Add a host…")
                            .on_click(cx.listener(|this, _, window, cx| this.edit_host(SshHost::default(), window, cx)))
                            .into_any_element(),
                    }
                }))
                .children(folders.iter().map(|(folder, hosts)| host_folder(folder, hosts, workspace, cx)))
                .children(loose_hosts.into_iter().map(|host| saved_host(host, workspace, cx)))
                .when(!config_hosts.is_empty(), |list| {
                    list.child(heading("From SSH config", cx))
                        .children(config_hosts.into_iter().map(|host| config_host(host, cx)))
                }),
        )
        .child(
            row("settings", IconName::Settings, false, cx)
                .child("Settings")
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowSettings), cx)),
        )
}

/// What an agent does, without the title that is shown above it already.
fn without_title(summary: String, title: &str) -> String {
    summary.strip_suffix(title).and_then(|start| start.strip_suffix(": ")).map(String::from).unwrap_or(summary)
}

fn terminals(workspace: &Workspace, cx: &mut Context<Workspace>) -> Vec<AnyElement> {
    let active = workspace.session().map(Entity::entity_id);
    let mut has_local = false;
    let mut rows = Vec::new();
    for (index, session) in workspace.sessions.iter().enumerate() {
        let current = session.read(cx);
        has_local |= current.is_on_this_mac();
        let icon = if current.is_on_this_mac() { IconName::Laptop } else { IconName::Server };
        let title = current.label(cx);
        let is_chat = current.chat_title(cx).is_some();
        // A terminal on this Mac is named after its folder, and one in a worktree usually after its branch.
        let folder = file_name(&current.subtitle()).to_string();
        let folder = if folder == title || folder == title.replace('/', "-") { String::new() } else { folder };
        let is_active = active == Some(session.entity_id());
        let is_beside = !is_active && workspace.shows(session);
        let color = current.color(cx).map(|color| theme::host_color(color, cx));
        let is_busy = current.terminal.read(cx).running_command().is_some();
        let status = current.program_status(cx).filter(|status| status.state != ProgramState::Idle);
        let is_done = status.is_some_and(|status| status.state == ProgramState::Done);
        // Work that is done isn’t in order yet if the check says so.
        let check = current.check().filter(|_| is_done);
        let status = status.map(|status| match check {
            Some(check) if check.is_running() => ("Done, checking…".into(), cx.theme().link),
            Some(check) if check.has_failed() => (format!("Check failed: {}", check.command), cx.theme().danger),
            _ if is_chat => (without_title(status.summary(""), &title), status_color(status, cx)),
            _ => (status.summary(current.task(cx)), status_color(status, cx)),
        });
        let background = current.terminal.read(cx).background_work();
        let status = match status {
            Some((_, color)) if !background.is_empty() && is_done && check.is_none() => {
                Some((format!("Done, {} in background", background.len()), color))
            }
            None if !background.is_empty() => Some((format!("{} in background", background.len()), cx.theme().link)),
            status => status,
        };
        // An agent that has nothing to do still has a conversation open.
        let task = current.task(cx);
        let shows_task = !is_chat && status.is_none() && !task.is_empty() && current.runs_agent(cx);
        let detail = status.clone().or_else(|| shows_task.then(|| (task.to_string(), cx.theme().muted_foreground)));
        // The title of a conversation needs the whole first line.
        let (folder, detail, folder_below) = match detail {
            Some(detail) if is_chat => (String::new(), Some(detail), Some(folder)),
            None if is_chat => (String::new(), Some((folder, cx.theme().muted_foreground)), None),
            detail => (folder, detail, None),
        };
        let since = current.status_since().filter(|since| since.elapsed().is_ok_and(|time| time >= SHOWN_TIME));
        let theme = cx.theme();
        // Says what happened in a terminal that is out of sight.
        let state = match (current.status(), current.unseen_result()) {
            _ if status.is_some() => status.as_ref().map(|(_, color)| *color),
            _ if current.wants_attention() => Some(theme::host_color(HostColor::Orange, cx)),
            (SessionStatus::Lost, _) | (_, Some(false)) => Some(theme.danger),
            (_, Some(true)) => Some(theme::host_color(HostColor::Green, cx)),
            _ if is_busy && !is_active && !is_beside => Some(theme.link),
            _ => None,
        };
        let beside = theme.list_hover;
        let row = colored_row(("terminal", index), icon, is_active, color, cx)
            .when(is_beside, |row| row.bg(beside))
            .when(detail.is_some(), |row| row.h_auto().py_1p5())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().flex().items_center().gap_2().child(div().min_w_0().truncate().child(title)).children(
                        (!folder.is_empty()).then(|| {
                            div()
                                .flex_1()
                                .min_w(px(24.0))
                                .truncate()
                                .text_size(theme::SMALL_TEXT)
                                .text_color(cx.theme().muted_foreground)
                                .child(folder)
                        }),
                    ))
                    // What an agent says it is doing, or what its conversation is about.
                    .children(detail.map(|(text, color)| {
                        div()
                            .id("detail")
                            .flex()
                            .gap_2()
                            .text_size(theme::SMALL_TEXT)
                            .text_color(color)
                            .when(!background.is_empty(), |detail| {
                                let names = format!("In the background:\n{}", background.join("\n"));
                                detail.tooltip(move |window, cx| Tooltip::new(names.clone()).build(window, cx))
                            })
                            // The folder goes to a second line, which is out of sight, if it doesn’t fit beside it.
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(18.0))
                                    .flex()
                                    .flex_wrap()
                                    .gap_x_2()
                                    .overflow_hidden()
                                    .child(div().max_w_full().truncate().child(text))
                                    .children(folder_below.map(|folder| {
                                        div()
                                            .max_w_full()
                                            .truncate()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(folder)
                                    })),
                            )
                            .children(since.map(|since| div().flex_none().child(ui::age(since))))
                    })),
            )
            .children(state.map(|color| div().flex_none().size(px(7.0)).rounded_full().bg(color)))
            .child(
                // The shortcut makes room for the close button under the pointer.
                div()
                    .relative()
                    .flex_none()
                    .w_6()
                    .h_6()
                    .children((index < 9).then(|| {
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_end()
                            .text_size(theme::SMALL_TEXT)
                            .text_color(cx.theme().muted_foreground)
                            .group_hover("row", |style| style.invisible())
                            .child(format!("⌘{}", index + 1))
                    }))
                    .child(
                        div().absolute().inset_0().opacity(0.0).group_hover("row", |style| style.opacity(1.0)).child(
                            icon_button(("close-terminal", index), IconName::X, "Close terminal").on_click(
                                cx.listener({
                                    let session = session.clone();
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.close(session.clone(), window, cx);
                                    }
                                }),
                            ),
                        ),
                    ),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.show(index, window, cx)))
            .on_drag(DraggedTerminal(session.clone()), |dragged, _, _, cx| {
                cx.new(|_| DraggedTerminal(dragged.0.clone()))
            })
            .drag_over::<DraggedTerminal>(move |style, _, _, _| style.bg(beside))
            .on_drop(cx.listener(move |this, dragged: &DraggedTerminal, _, cx| {
                this.move_terminal(&dragged.0, index, cx);
            }))
            .context_menu(terminal_menu(session, is_active || is_beside, cx));
        rows.push(row.into_any_element());
    }
    if !has_local {
        rows.push(
            row("local-shell", IconName::Laptop, false, cx)
                .text_color(cx.theme().muted_foreground)
                .child("Terminal on this Mac")
                .on_click(cx.listener(|this, _, window, cx| this.show_local_shell(window, cx)))
                .into_any_element(),
        );
    }
    rows
}

fn status_color(status: &ProgramStatus, cx: &App) -> Hsla {
    match status.state {
        ProgramState::Blocked => theme::host_color(HostColor::Orange, cx),
        ProgramState::Error => cx.theme().danger,
        ProgramState::Done => theme::host_color(HostColor::Green, cx),
        ProgramState::Working => cx.theme().link,
        ProgramState::Idle => cx.theme().muted_foreground,
    }
}

fn terminal_menu(
    session: &Entity<Session>,
    is_visible: bool,
    cx: &mut Context<Workspace>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
    let (this, session) = (cx.weak_entity(), session.clone());
    move |menu, _, cx| {
        let (renamed, copied, beside) = (session.clone(), session.clone(), session.clone());
        let (reset, closed) = (session.clone(), session.clone());
        menu.item(choice("Rename…", &this, move |this, window, cx| {
            this.rename_terminal(renamed.clone(), window, cx);
        }))
        .when(session.read(cx).has_own_name(), |menu| {
            menu.item(choice("Use standard name", &this, move |_, _, cx| {
                reset.update(cx, |session, cx| session.rename(None, cx));
            }))
        })
        .item(choice("Duplicate", &this, move |this, window, cx| this.duplicate(&copied, window, cx)))
        .when(!is_visible, |menu| {
            menu.item(choice("Show beside", &this, move |this, window, cx| {
                this.put_beside(&beside, window, cx);
            }))
        })
        .when(session.read(cx).connection().is_some(), |menu| {
            let session = session.clone();
            menu.item(choice("Let an agent use this server…", &this, move |this, window, cx| {
                this.lend_server(&session, window, cx);
            }))
        })
        .separator()
        .when(session.read(cx).worktree().is_some(), |menu| {
            let session = session.clone();
            menu.item(choice("Close and delete worktree…", &this, move |this, window, cx| {
                this.delete_worktree(session.clone(), window, cx);
            }))
        })
        .item(choice("Close", &this, move |this, window, cx| this.close(closed.clone(), window, cx)))
    }
}

/// A saved host while it is dragged to another place or folder.
struct DraggedHost(SshHost);

impl Render for DraggedHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        dragged_row(self.0.display_name().to_string(), cx)
    }
}

/// A folder of hosts while it is dragged to another place.
struct DraggedFolder(String);

impl Render for DraggedFolder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        dragged_row(self.0.clone(), cx)
    }
}

/// A terminal while it is dragged to another place in the list, or beside another terminal.
pub struct DraggedTerminal(pub Entity<Session>);

impl Render for DraggedTerminal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        dragged_row(self.0.read(cx).label(cx), cx)
    }
}

pub(super) fn dragged_row(title: String, cx: &App) -> Div {
    div()
        .px_3()
        .py_1p5()
        .rounded(theme::CONTROL_RADIUS)
        .bg(cx.theme().popover)
        .text_color(cx.theme().foreground)
        .text_size(theme::TEXT)
        .child(title)
}

fn choice(
    label: impl Into<SharedString>,
    workspace: &WeakEntity<Workspace>,
    choice: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> PopupMenuItem {
    let workspace = workspace.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        // Fails only if the window has closed.
        let _ = workspace.update(cx, |this, cx| choice(this, window, cx));
    })
}

fn host_folder(
    folder: &HostFolder,
    hosts: &[SshHost],
    workspace: &Workspace,
    cx: &mut Context<Workspace>,
) -> impl IntoElement + use<> {
    let (name, is_collapsed) = (folder.name.clone(), folder.is_collapsed);
    let (chevron, icon) = if is_collapsed {
        (IconName::ChevronRight, IconName::Folder)
    } else {
        (IconName::ChevronDown, IconName::FolderOpen)
    };
    let muted = cx.theme().muted_foreground;
    let (highlight, guide) = (cx.theme().list_active, cx.theme().border);
    let this = cx.weak_entity();
    let hosts: Vec<_> =
        if is_collapsed { &[] } else { hosts }.iter().map(|host| saved_host(host.clone(), workspace, cx)).collect();
    let is_empty = !is_collapsed && hosts.is_empty();
    let count = folder_count(&name, workspace, cx);
    div()
        .flex_none()
        .child(
            row(SharedString::from(format!("folder-{name}")), icon, false, cx)
                .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                .children(
                    (is_collapsed && count > 0).then(|| {
                        div().flex_none().text_size(theme::SMALL_TEXT).text_color(muted).child(count.to_string())
                    }),
                )
                .child(Icon::new(chevron).size_3p5().flex_none().text_color(muted))
                .drag_over::<DraggedHost>(move |style, _, _, _| style.bg(highlight))
                .on_drop(cx.listener({
                    let name = name.clone();
                    move |this, dragged: &DraggedHost, window, cx| {
                        let id = dragged.0.id;
                        this.change_hosts(|store| store.move_host(id, &name), window, cx);
                    }
                }))
                .on_drag(DraggedFolder(name.clone()), |dragged, _, _, cx| cx.new(|_| DraggedFolder(dragged.0.clone())))
                .drag_over::<DraggedFolder>(move |style, _, _, _| style.bg(highlight))
                .on_drop(cx.listener({
                    let name = name.clone();
                    move |this, dragged: &DraggedFolder, window, cx| {
                        this.change_hosts(|store| store.place_folder(&dragged.0, &name), window, cx);
                    }
                }))
                .on_click(cx.listener({
                    let name = name.clone();
                    move |this, _, window, cx| {
                        this.change_hosts(|store| store.set_collapsed(&name, !is_collapsed), window, cx);
                    }
                }))
                .context_menu(move |menu, _, _| {
                    let (new_host, renamed, deleted) = (name.clone(), name.clone(), name.clone());
                    let commanded = name.clone();
                    menu.item(choice("New host…", &this, move |this, window, cx| {
                        this.edit_host(SshHost { folder: new_host.clone(), ..SshHost::default() }, window, cx);
                    }))
                    .item(choice("Run on these hosts…", &this, move |this, window, cx| {
                        this.run_on_hosts(Some(&commanded), window, cx);
                    }))
                    .item(choice("Rename…", &this, move |this, window, cx| {
                        this.rename_host_folder(renamed.clone(), window, cx);
                    }))
                    .separator()
                    .item(choice("Remove folder", &this, move |this, window, cx| {
                        this.change_hosts(|store| store.delete_folder(&deleted), window, cx);
                    }))
                }),
        )
        .child(
            div().ml(px(15.0)).pl_1p5().border_l_1().border_color(guide).children(hosts).children(
                is_empty.then(|| {
                    div().px_2().py_1().text_size(theme::SMALL_TEXT).text_color(muted).child("Drag hosts here")
                }),
            ),
        )
}

fn folder_count(name: &str, workspace: &Workspace, cx: &App) -> usize {
    workspace.stores.hosts.read(cx).hosts_in(name).count()
}

fn saved_host(host: SshHost, workspace: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement + use<> {
    let detail = (!host.name.is_empty()).then(|| host.summary());
    let color = host.color.map(|color| theme::host_color(color, cx));
    let (id, highlight) = (host.id, cx.theme().list_active);
    let folders: Vec<String> =
        workspace.stores.hosts.read(cx).folders().iter().map(|folder| folder.name.clone()).collect();
    let this = cx.weak_entity();
    colored_row(format!("host-{}", host.id), IconName::Server, false, color, cx)
        .h_auto()
        .py_1p5()
        .child(div().flex_1().min_w_0().child(div().truncate().child(host.display_name().to_string())).children(
            detail.map(|detail| {
                div().truncate().text_size(theme::SMALL_TEXT).text_color(cx.theme().muted_foreground).child(detail)
            }),
        ))
        .tooltip(|window, cx| Tooltip::new("Double-click to connect").build(window, cx))
        .on_click(connect(host.clone(), cx))
        .on_drag(DraggedHost(host.clone()), |dragged, _, _, cx| cx.new(|_| DraggedHost(dragged.0.clone())))
        .drag_over::<DraggedHost>(move |style, _, _, _| style.bg(highlight))
        .on_drop(cx.listener(move |this, dragged: &DraggedHost, window, cx| {
            let moved = dragged.0.id;
            this.change_hosts(|store| store.place_host(moved, id), window, cx);
        }))
        .context_menu(move |menu, window, cx| {
            type Choice = fn(&mut Workspace, SshHost, &mut Window, &mut Context<Workspace>);
            let item = |label: &'static str, chosen: Choice| {
                let host = host.clone();
                choice(label, &this, move |this, window, cx| chosen(this, host.clone(), window, cx))
            };
            let (moved, folders, parent) = (host.clone(), folders.clone(), this.clone());
            menu.item(item("Connect", |this, host, window, cx| this.open(SessionKind::Ssh(host), window, cx)))
                .item(item("Edit…", |this, host, window, cx| this.edit_host(host, window, cx)))
                .item(item("Duplicate…", |this, host, window, cx| {
                    let name = format!("{} copy", host.display_name());
                    this.edit_host(SshHost { id: SshHost::default().id, name, ..host }, window, cx);
                }))
                .submenu("Move to", window, cx, move |menu, _, _| {
                    let folders = std::iter::once(String::new()).chain(folders.clone());
                    let menu = folders.fold(menu, |menu, folder| {
                        let (id, is_current) = (moved.id, moved.folder == folder);
                        let label = if folder.is_empty() { "No folder".into() } else { folder.clone() };
                        menu.item(
                            choice(label, &parent, move |this, window, cx| {
                                this.change_hosts(|store| store.move_host(id, &folder), window, cx);
                            })
                            .checked(is_current),
                        )
                    });
                    let host = moved.clone();
                    menu.separator().item(choice("New folder…", &parent, move |this, window, cx| {
                        this.add_host_folder(Some(host.clone()), window, cx);
                    }))
                })
                .separator()
                .item(item("Delete…", |this, host, window, cx| this.delete_host(host, window, cx)).danger())
        })
}

/// A host from `~/.ssh/config`. Saving it gives it a folder, a color and the other choices of a saved host.
fn config_host(host: SshHost, cx: &mut Context<Workspace>) -> impl IntoElement + use<> {
    let this = cx.weak_entity();
    row(format!("config-{}", host.address), IconName::FileText, false, cx)
        .child(div().min_w_0().truncate().child(host.address.clone()))
        .tooltip(|window, cx| Tooltip::new("Double-click to connect").build(window, cx))
        .on_click(connect(host.clone(), cx))
        .context_menu(move |menu, _, _| {
            let (opened, saved) = (host.clone(), host.clone());
            menu.item(choice("Connect", &this, move |this, window, cx| {
                this.open(SessionKind::Ssh(opened.clone()), window, cx);
            }))
            .item(choice("Save as a host…", &this, move |this, window, cx| {
                this.edit_host(saved.clone(), window, cx);
            }))
        })
}

/// Opens the host with a double-click, because a single one is easily made by mistake.
fn connect(host: SshHost, cx: &mut Context<Workspace>) -> impl Fn(&ClickEvent, &mut Window, &mut App) + use<> {
    let workspace = cx.weak_entity();
    move |event, window, cx| {
        // A third click would open it again.
        if event.click_count() == 2 {
            // Fails only if the window has closed.
            let _ = workspace.update(cx, |this, cx| this.open(SessionKind::Ssh(host.clone()), window, cx));
        }
    }
}

fn heading(title: &'static str, cx: &App) -> Div {
    div()
        .h_7()
        .mt_3()
        .pl_2()
        .flex()
        .items_center()
        .justify_between()
        .text_size(theme::SMALL_TEXT)
        .text_color(cx.theme().muted_foreground)
        .child(title)
}

fn shortcut(keys: &'static str, cx: &App) -> impl IntoElement {
    div().ml_auto().text_size(theme::SMALL_TEXT).text_color(cx.theme().muted_foreground).child(keys)
}

fn row(id: impl Into<ElementId>, icon: IconName, is_active: bool, cx: &App) -> Stateful<Div> {
    colored_row(id, icon, is_active, None, cx)
}

fn colored_row(
    id: impl Into<ElementId>,
    icon: IconName,
    is_active: bool,
    color: Option<Hsla>,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let (active, hover) = (theme.sidebar_accent, theme.list_hover);
    div()
        .id(id)
        .group("row")
        .flex_none()
        .h(px(30.0))
        .px_2()
        .flex()
        .items_center()
        .gap_2()
        .rounded(theme::CONTROL_RADIUS)
        .when(is_active, |row| row.bg(active))
        .when(!is_active, |row| row.hover(|style| style.bg(hover)))
        .child(Icon::new(icon).size_4().flex_none().text_color(color.unwrap_or(theme.muted_foreground)))
}
