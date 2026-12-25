use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use gpui_kit::assets::AllAssets;
use gpui_kit::component::TitleBar;
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::code_changes;
use url::Url;

use crate::actions::*;
use crate::saved_state::{self, SavedWindow};
use crate::settings::Settings;
use crate::stores::Stores;
use crate::views::{Workspace, palette};
use crate::{actions, global_shortcut, menus, prompt, terminal, theme};

/// How long the app may take to come to the front.
const UNTIL_SHOWN: Duration = Duration::from_millis(400);

/// Every open window, and what they share.
struct Windows {
    stores: Stores,
    open: Vec<(AnyWindowHandle, WeakEntity<Workspace>)>,
    /// What was last written for the next launch.
    saved: Vec<SavedWindow>,
    /// Counts what was to be written.
    saves: u64,
    is_quitting: bool,
}

impl Global for Windows {}

pub fn run() {
    let application = application().with_assets(AllAssets);
    application.on_reopen(|cx| {
        if cx.windows().is_empty() {
            open_saved_windows(cx);
        }
    });
    let (sender, opened) = unbounded();
    application.on_open_urls(move |urls| {
        for url in urls {
            // Fails only while the app quits.
            let _ = sender.unbounded_send(url);
        }
    });
    application.run(|cx| {
        gpui_kit::init(cx);
        Settings::load(cx);
        theme::init(cx);
        prompt::init(cx);
        terminal::bind_keys(cx);
        palette::bind_keys(cx);
        let stores = Stores::new(cx);
        cx.set_global(Windows { stores, open: Vec::new(), saved: Vec::new(), saves: 0, is_quitting: false });
        actions::bind_keys(cx);
        handle_actions(cx);
        menus::set_menus(cx);
        open_saved_windows(cx);
        keep_saved(cx);
        remove_old_copies(cx);
        open_folders(opened, cx);
        follow_global_shortcut(cx);
        cx.on_system_notification_response(|response, cx| show_terminal(response.tag, cx));
        cx.activate(true);
    });
}

/// Opens what was open last time, or a new terminal.
fn open_saved_windows(cx: &mut App) {
    let windows = saved_state::load();
    if windows.is_empty() {
        return open_window(None, cx);
    }
    for window in windows {
        open_window(Some(window), cx);
    }
}

/// Opens a terminal in each folder that is dropped on the app’s icon or opened with it.
fn open_folders(mut opened: UnboundedReceiver<String>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Some(url) = opened.next().await {
            let path = Url::parse(&url).ok().and_then(|url| url.to_file_path().ok()).filter(|path| path.is_dir());
            let Some(path) = path.and_then(|path| path.into_os_string().into_string().ok()) else { continue };
            // At launch, the windows from last time are still opening.
            for _ in 0..50 {
                if cx.update(|cx| open_folder(&path, cx)) {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(100)).await;
            }
        }
    })
    .detach();
}

/// Opens a terminal in the folder, in the window that was used last. Returns whether there was one.
fn open_folder(path: &str, cx: &mut App) -> bool {
    if cx.windows().is_empty() {
        open_saved_windows(cx);
    }
    // From front to back. It is empty if all are minimized.
    let front = cx.window_stack().unwrap_or_default();
    let open = cx.global::<Windows>().open.iter().filter(|(_, workspace)| workspace.is_upgradable());
    let place =
        |(window, _): &&(AnyWindowHandle, WeakEntity<Workspace>)| front.iter().position(|other| other == window);
    let Some((window, workspace)) = open.min_by_key(|open| place(open).unwrap_or(usize::MAX)).cloned() else {
        return false;
    };
    let shown = window.update(cx, |_, window, cx| {
        window.activate_window();
        workspace.update(cx, |workspace, cx| workspace.open_folder(path.into(), window, cx)).is_ok()
    });
    cx.activate(true);
    shown.unwrap_or(false)
}

/// Shows the app when the user presses the keys they chose for that, or hides it if it is in front already.
fn follow_global_shortcut(cx: &mut App) {
    let mut presses = global_shortcut::presses();
    // Whoever chose the keys sees in the settings if they don’t work.
    Settings::get(cx).global_shortcut.apply();
    cx.spawn(async move |cx| {
        while presses.next().await.is_some() {
            let is_hiding = cx.update(|cx| {
                if cx.active_window().is_some() {
                    cx.hide();
                    return true;
                }
                if cx.windows().is_empty() {
                    open_saved_windows(cx);
                }
                cx.activate(true);
                false
            });
            if is_hiding {
                continue;
            }
            // Minimized windows stay so when the app comes to the front, and only then can they be told from hidden ones.
            cx.background_executor().timer(UNTIL_SHOWN).await;
            cx.update(|cx| {
                let windows = cx.windows();
                let is_shown = |window: &AnyWindowHandle, cx: &mut App| {
                    window.update(cx, |_, window, _| window.visibility().is_visible()).unwrap_or(false)
                };
                if cx.active_window().is_none()
                    && !windows.iter().any(|window| is_shown(window, cx))
                    && let Some(window) = windows.first()
                {
                    // Fails only if the window has closed.
                    let _ = window.update(cx, |_, window, _| window.activate_window());
                }
            });
        }
    })
    .detach();
}

/// Shows the terminal that a notification is about.
fn show_terminal(tag: SharedString, cx: &mut App) {
    for (window, workspace) in cx.global::<Windows>().open.clone() {
        // Fails only if the window has closed.
        let _ = window
            .update(cx, |_, window, cx| workspace.update(cx, |workspace, cx| workspace.show_tagged(&tag, window, cx)));
    }
    cx.activate(true);
}

/// Saves what is open and the commands that were run from time to time, so that both survive a crash,
/// and when the app quits.
fn keep_saved(cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            // Writing waits for the disk, which would make typing stutter.
            let changed = cx.update(|cx| {
                let windows = open_windows(cx);
                // Closing the last window doesn't forget it, so quitting afterwards still brings it back.
                let is_changed = !windows.is_empty() && windows != cx.global::<Windows>().saved;
                is_changed.then(|| (windows, next_save(cx)))
            });
            if let Some((windows, number)) = changed {
                let saving = cx.background_executor().spawn(async move {
                    // Tried again the next time if it fails.
                    saved_state::save(&windows, number).ok().map(|()| windows)
                });
                if let Some(windows) = saving.await {
                    cx.update(|cx| cx.global_mut::<Windows>().saved = windows);
                }
            }
            let history = cx.update(|cx| cx.global::<Windows>().stores.history.clone());
            let Some(unsaved) = history.read_with(cx, |history, _| history.unsaved()) else { continue };
            let saving = cx.background_executor().spawn(async move { unsaved.save().map(|()| unsaved) });
            // Tried again the next time if it fails.
            if let Ok(saved) = saving.await {
                history.update(cx, |history, _| history.mark_saved(&saved));
            }
        }
    })
    .detach();
    cx.on_app_quit(|cx| {
        // `quit` has already saved what was open before it closed files.
        if !cx.global::<Windows>().is_quitting {
            save_windows(open_windows(cx), cx);
        }
        save_history(cx);
        code_changes::remove_old_copies(true);
        async {}
    })
    .detach();
}

/// Removes what a crash has left behind.
fn remove_old_copies(cx: &mut App) {
    cx.background_executor()
        .spawn({
            // Launching comes first. The app may also have quit while files were still being put back.
            let waiting = cx.background_executor().timer(Duration::from_secs(60));
            async move {
                waiting.await;
                code_changes::remove_old_copies(false);
            }
        })
        .detach();
}

fn save_history(cx: &mut App) {
    let stores = cx.global::<Windows>().stores.clone();
    // Without this the next launch only knows the commands saved before.
    let _ = stores.save_history(cx);
}

fn open_windows(cx: &App) -> Vec<SavedWindow> {
    let workspaces = cx.global::<Windows>().open.iter().filter_map(|(_, workspace)| workspace.upgrade());
    workspaces.map(|workspace| workspace.read(cx).saved(cx)).filter(|window| !window.terminals.is_empty()).collect()
}

fn next_save(cx: &mut App) -> u64 {
    let state = cx.global_mut::<Windows>();
    state.saves += 1;
    state.saves
}

/// Writes what is open before the app quits, also if it seems to be saved, because a write may still be running.
fn save_windows(windows: Vec<SavedWindow>, cx: &mut App) {
    // As above, the last window stays saved.
    if !windows.is_empty() {
        // Without this the next launch brings back what was open a few seconds ago.
        if saved_state::save(&windows, next_save(cx)).is_ok() {
            cx.global_mut::<Windows>().saved = windows;
        }
    }
}

/// Writes what is open in a window that is about to close, if it is the last one, because that one is brought back.
pub fn save_last_window(window: SavedWindow, cx: &mut App) {
    let open = cx.global::<Windows>().open.iter().filter(|(_, workspace)| workspace.is_upgradable());
    if open.count() == 1 && !window.terminals.is_empty() {
        save_windows(vec![window], cx);
    }
}

fn open_window(saved: Option<SavedWindow>, cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(1240.0), px(760.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(640.0), px(360.0))),
        titlebar: Some(TitlebarOptions {
            title: Some("thedott.dev".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(16.0), px(15.0))),
        }),
        // The desktop shows softly through the sidebar.
        window_background: WindowBackgroundAppearance::Blurred,
        ..TitleBar::window_options()
    };
    let stores = cx.global::<Windows>().stores.clone();
    let opening =
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Workspace::new(saved, stores, window, cx)));
    cx.spawn(async move |cx| {
        let (window, workspace) = opening.await?;
        cx.update(|cx| {
            let windows = cx.global_mut::<Windows>();
            windows.open.retain(|(_, workspace)| workspace.is_upgradable());
            windows.open.push((window, workspace.downgrade()));
        });
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

fn quit(cx: &mut App) {
    let windows = cx.global::<Windows>().open.clone();
    // Answering the questions below closes files.
    let open = open_windows(cx);
    cx.spawn(async move |cx| {
        for (window, workspace) in windows {
            // A window that has closed has nothing to confirm.
            let confirming = window.update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| workspace.confirm_close(window, cx)).ok()
            });
            if let Ok(Some(confirming)) = confirming
                && !confirming.await
            {
                return;
            }
        }
        cx.update(|cx| {
            save_windows(open, cx);
            cx.global_mut::<Windows>().is_quitting = true;
            cx.quit();
        });
    })
    .detach();
}

fn handle_actions(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| quit(cx));
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &NewWindow, cx| open_window(None, cx));
    cx.on_action(|_: &NewTerminal, cx| {
        // Windows handle this themselves; it reaches here when none is open.
        if cx.windows().is_empty() {
            open_window(None, cx);
        }
    });
    cx.on_action(|_: &ToggleSidebar, cx| Settings::update(cx, |settings| settings.shows_sidebar ^= true));
    cx.on_action(|_: &ToggleFiles, cx| Settings::update(cx, |settings| settings.shows_files ^= true));
    cx.on_action(|_: &ToggleHiddenFiles, cx| Settings::update(cx, |settings| settings.shows_hidden_files ^= true));
    cx.on_action(|_: &BiggerText, cx| change_text_size(cx, |size| size + 1.0));
    cx.on_action(|_: &SmallerText, cx| change_text_size(cx, |size| size - 1.0));
    cx.on_action(|_: &DefaultTextSize, cx| change_text_size(cx, |_| Settings::default().font_size));
}

fn change_text_size(cx: &mut App, change: impl FnOnce(f32) -> f32) {
    Settings::update(cx, |settings| settings.font_size = change(settings.font_size));
    theme::sync(None, cx);
}
