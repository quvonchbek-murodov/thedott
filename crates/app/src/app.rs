use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use gpui_kit::assets::AllAssets;
use gpui_kit::component::TitleBar;
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::app_requests::{self, AppRequest};
use thedott_core::services::code_changes;
use thedott_core::services::command_history::is_private;
use thedott_core::services::file_to_edit::FileToEdit;
use thedott_core::services::lent_server::Question;
use thedott_core::services::program_keeper::{self, Keeper};
use thedott_core::services::timeline;
use url::Url;

use crate::actions::*;
use crate::saved_state::{self, SavedWindow};
use crate::session::Session;
use crate::settings::Settings;
use crate::stores::Stores;
use crate::views::{Workspace, files_panel, palette};
use crate::window_frame::WindowFrame;
use crate::{actions, global_shortcut, menus, prompt, quit_request, terminal, theme, window_frame};

type OpenWindow = (AnyWindowHandle, WeakEntity<Workspace>);

/// How often the history of commands is saved.
const HISTORY_INTERVAL: Duration = Duration::from_secs(60);

/// How long the app may take to come to the front.
const UNTIL_SHOWN: Duration = Duration::from_millis(400);

/// Every open window, and what they share.
struct Windows {
    stores: Stores,
    open: Vec<OpenWindow>,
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
        files_panel::bind_keys(cx);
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
        follow_quit_requests(cx);
        follow_requests(cx);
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
    let Some((window, workspace)) = activate_front_window(cx) else { return false };
    let shown = window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_folder(path.into(), window, cx)).is_ok()
    });
    shown.unwrap_or(false)
}

/// Brings the window to the front that was used last, or opens those from last time.
fn activate_front_window(cx: &mut App) -> Option<OpenWindow> {
    if cx.windows().is_empty() {
        open_saved_windows(cx);
    }
    // From front to back. It is empty if all are minimized.
    let front = cx.window_stack().unwrap_or_default();
    let open = cx.global::<Windows>().open.iter().filter(|(_, workspace)| workspace.is_upgradable());
    let place = |(window, _): &&OpenWindow| front.iter().position(|other| other == window);
    let open = open.min_by_key(|open| place(open).unwrap_or(usize::MAX)).cloned();
    if let Some((window, _)) = &open {
        // Fails only if the window has closed.
        let _ = window.update(cx, |_, window, _| window.activate_window());
        cx.activate(true);
    }
    open
}

fn follow_quit_requests(cx: &mut App) {
    let mut requests = quit_request::requests();
    cx.spawn(async move |cx| {
        while requests.next().await.is_some() {
            cx.update(|cx| {
                // There may be a question, and another app is in front.
                cx.activate(true);
                quit(cx);
            });
        }
    })
    .detach();
}

const LONGEST_NOTICE: usize = 200;

/// Makes sure that the user can find a question.
fn announce(question: &Question, cx: &mut App) {
    if cx.windows().is_empty() {
        // Nobody could answer otherwise.
        open_saved_windows(cx);
    }
    if cx.active_window().is_some() || !Settings::get(cx).notifies {
        return;
    }
    // Notifications stay on screen and may show while the Mac is locked.
    let body = match is_private(&question.command) {
        true => "The command seems to hold a password or key.".into(),
        false if question.command.chars().count() > LONGEST_NOTICE => {
            question.command.chars().take(LONGEST_NOTICE).chain("… There is more of it.".chars()).collect()
        }
        false => question.command.clone(),
    };
    cx.show_system_notification(SystemNotification {
        tag: question_tag(question.number).into(),
        title: format!("An agent asks to run a command on {}", question.server).into(),
        body: body.into(),
        actions: Vec::new(),
    });
}

fn question_tag(number: u64) -> String {
    format!("question-{number}")
}

/// Collects what agents want to run on servers, for the windows to show, and opens files that programs want edited.
fn follow_requests(cx: &mut App) {
    let (sender, mut requests) = unbounded();
    app_requests::listen(move |request| {
        // Fails only while the app quits.
        let _ = sender.unbounded_send(request);
    });
    let questions = cx.global::<Windows>().stores.questions.clone();
    cx.spawn(async move |cx| {
        while let Some(request) = requests.next().await {
            cx.update(|cx| match request {
                AppRequest::Question(question) => {
                    announce(&question, cx);
                    questions.update(cx, |questions, cx| {
                        questions.0.push(question);
                        cx.notify();
                    });
                }
                AppRequest::File(file) => edit(file, cx),
                AppRequest::Gone(number) => {
                    cx.dismiss_system_notification(&question_tag(number)).detach();
                    questions.update(cx, |questions, cx| {
                        questions.0.retain(|question| question.number != number);
                        cx.notify();
                    });
                    for (session, _) in sessions(cx) {
                        session.update(cx, |session, cx| session.forget_waiting(number, cx));
                    }
                }
            });
        }
    })
    .detach();
}

/// Opens a file beside the terminal of the program that wants it edited. If there is none, the program is told so.
fn edit(file: FileToEdit, cx: &mut App) {
    let asking = sessions(cx).into_iter().find(|(session, _)| session.read(cx).terminal.read(cx).knows(&file.terminal));
    let Some((session, window)) = asking else { return };
    // Fails only if the window has closed.
    let _ = window.update(cx, |_, window, cx| session.update(cx, |session, cx| session.edit(file, window, cx)));
}

/// All terminals, with their windows.
pub fn sessions(cx: &App) -> Vec<(Entity<Session>, AnyWindowHandle)> {
    let open = cx.global::<Windows>().open.iter();
    let open = open.filter_map(|(window, workspace)| Some((*window, workspace.upgrade()?)));
    open.flat_map(|(window, workspace)| {
        let sessions = workspace.read(cx).sessions().to_vec();
        sessions.into_iter().map(move |session| (session, window))
    })
    .collect()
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

/// Shows the terminal that a notification is about. Questions are in every window.
fn show_terminal(tag: SharedString, cx: &mut App) {
    if tag.starts_with("question-") {
        activate_front_window(cx);
        return;
    }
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
        let mut history_saved = Instant::now();
        loop {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            // Writing waits for the disk, which would make typing stutter.
            let changed = cx.update(|cx| {
                let windows = open_windows(cx);
                let state = cx.global::<Windows>();
                // Closing the last window doesn't forget it, so quitting afterwards still brings it back. Once the app
                // quits, only what `quit` has written says where programs go on.
                let is_changed = !windows.is_empty() && !state.is_quitting && windows != state.saved;
                is_changed.then(|| (windows, next_save(cx)))
            });
            if let Some((windows, number)) = changed {
                let saving = cx.background_executor().spawn(async move {
                    // Tried again the next time if it fails.
                    saved_state::save(&windows, number).unwrap_or(false).then_some(windows)
                });
                if let Some(windows) = saving.await {
                    cx.update(|cx| {
                        let state = cx.global_mut::<Windows>();
                        // Something newer may have been written in the meantime.
                        if state.saves == number {
                            state.saved = windows;
                        }
                    });
                }
            }
            // All of it is written again after each command.
            if history_saved.elapsed() < HISTORY_INTERVAL {
                continue;
            }
            history_saved = Instant::now();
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
                // Not those that keep the programs of this launch, which can quit before the time is up.
                let keepers = program_keeper::keepers();
                waiting.await;
                code_changes::remove_old_copies(false);
                // Tried again at the next launch if it fails.
                let _ = timeline::forget_old();
                // Programs that no window has asked for could never be seen again.
                keepers.into_iter().for_each(Keeper::end);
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
    workspaces
        .map(|workspace| workspace.read(cx).saved(true, cx))
        .filter(|window| !window.terminals.is_empty())
        .collect()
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

fn front_frame(cx: &App) -> Option<WindowFrame> {
    let front = cx.active_window();
    let mut open = cx.global::<Windows>().open.iter().rev();
    let workspace = open.clone().find(|(window, _)| Some(*window) == front).or_else(|| open.next())?.1.upgrade()?;
    workspace.read(cx).frame().cloned()
}

fn open_window(saved: Option<SavedWindow>, cx: &mut App) {
    let frame =
        saved.as_ref().and_then(|saved| saved.frame.clone()).or_else(|| front_frame(cx).map(WindowFrame::moved));
    let centered = || (None, Bounds::centered(None, window_frame::DEFAULT_SIZE, cx));
    let (display_id, bounds) = frame.map_or_else(centered, |frame| frame.place(cx));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(window_frame::MIN_SIZE),
        display_id,
        titlebar: Some(TitlebarOptions {
            title: Some("thedott.dev".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(16.0), px(15.0))),
        }),
        // The desktop shows softly through the sidebar.
        window_background: WindowBackgroundAppearance::Blurred,
        // Beside another app, a program that prints a lot doesn’t have to look smooth.
        inactive_frame_interval: Some(Duration::from_millis(100)),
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

/// Asks whether the programs in the terminals should go on without the app. `None` if the user cancelled.
async fn asks_to_keep(windows: &[OpenWindow], cx: &mut AsyncApp) -> Option<bool> {
    let programs: Vec<String> = cx.update(|cx| {
        let workspaces = windows.iter().filter_map(|(_, workspace)| workspace.upgrade());
        let sessions = workspaces.flat_map(|workspace| workspace.read(cx).sessions().to_vec());
        sessions.filter_map(|session| Some(session.read(cx).running_program(cx)?.chars().take(60).collect())).collect()
    });
    let (question, stop) = match &programs[..] {
        [] => return Some(false),
        [program] => (format!("Keep “{program}” running?"), "Stop it"),
        _ => (format!("Keep {} programs running?", programs.len()), "Stop them"),
    };
    let detail = "Your terminals go on without the app and are there again the next time you open thedott.dev. Logging \
                  out or restarting your Mac stops them.";
    let answers = [PromptButton::ok("Keep running"), PromptButton::cancel("Cancel"), PromptButton::new(stop)];
    let front = cx.update(|cx| cx.active_window()).or(windows.first().map(|(window, _)| *window))?;
    let answer = front.update(cx, |_, window, cx| {
        window.activate_window();
        window.prompt(PromptLevel::Info, &question, Some(detail), &answers, cx)
    });
    match answer.ok()?.await {
        Ok(0) => Some(true),
        Ok(2) => Some(false),
        _ => None,
    }
}

/// Lets the programs in the terminals go on, and writes down where.
fn keep_programs(keeper: &Keeper, open: &mut [(Vec<Entity<Session>>, SavedWindow)], cx: &mut App) {
    for (session, saved) in open.iter_mut().flat_map(|(sessions, saved)| sessions.iter().zip(&mut saved.terminals)) {
        let Some((terminal, state)) = session.update(cx, |session, cx| session.hand_over(cx)) else { continue };
        // If this fails, the program ends, and the next launch offers to continue it as after a crash.
        saved.kept = keeper.keep(&terminal, &state).ok();
    }
}

/// Waits until terminals from last time have their programs back, which takes a moment after the launch. A program that
/// is on its way would end with the app.
async fn wait_for_programs(windows: &[OpenWindow], cx: &mut AsyncApp) {
    for _ in 0..100 {
        let is_waiting = cx.update(|cx| {
            let workspaces = windows.iter().filter_map(|(_, workspace)| workspace.upgrade());
            let mut sessions = workspaces.flat_map(|workspace| workspace.read(cx).sessions().to_vec());
            sessions.any(|session| session.read(cx).kept_program().is_some())
        });
        if !is_waiting {
            return;
        }
        cx.background_executor().timer(Duration::from_millis(50)).await;
    }
}

fn quit(cx: &mut App) {
    let mut windows = cx.global::<Windows>().open.clone();
    // Those that have closed can’t show a question.
    windows.retain(|(_, workspace)| workspace.is_upgradable());
    cx.spawn(async move |cx| {
        wait_for_programs(&windows, cx).await;
        let Some(keeps_programs) = asks_to_keep(&windows, cx).await else { return };
        let mut asking = windows.clone();
        while !asking.is_empty() {
            for (window, workspace) in asking {
                // A window that has closed has nothing to confirm.
                let confirming = window.update(cx, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| workspace.confirm_close(false, window, cx)).ok()
                });
                if let Ok(Some(confirming)) = confirming
                    && !confirming.await
                {
                    return cx.update(stay_open);
                }
            }
            // The user can go on typing in one window while another one asks.
            asking = cx.update(|cx| {
                let is_undecided = |workspace: Entity<Workspace>| workspace.read(cx).has_undecided_files(cx);
                let undecided = |(_, workspace): &&OpenWindow| workspace.upgrade().is_some_and(is_undecided);
                windows.iter().filter(undecided).cloned().collect()
            });
        }
        let mut open: Vec<_> = cx.update(|cx| {
            let workspaces = windows.iter().filter_map(|(_, workspace)| workspace.upgrade());
            let open = workspaces.map(|workspace| {
                let workspace = workspace.read(cx);
                (workspace.sessions().to_vec(), workspace.saved(false, cx))
            });
            open.filter(|(sessions, _)| !sessions.is_empty()).collect()
        });
        if keeps_programs {
            match cx.background_executor().spawn(async { Keeper::start() }).await {
                Ok(keeper) => cx.update(|cx| keep_programs(&keeper, &mut open, cx)),
                Err(error) => {
                    cx.update(stay_open);
                    let Some((window, _)) = windows.first() else { return };
                    // Fails only if the window has closed.
                    let _ = window.update(cx, |_, window, cx| {
                        prompt::show_error("The programs can’t go on without the app", &error.to_string(), window, cx);
                    });
                    return;
                }
            }
        }
        cx.update(|cx| {
            save_windows(open.into_iter().map(|(_, saved)| saved).collect(), cx);
            cx.global_mut::<Windows>().is_quitting = true;
            quit_request::allow();
            note_ended(cx);
            cx.quit();
        });
    })
    .detach();
}

fn stay_open(cx: &mut App) {
    for (session, _) in sessions(cx) {
        session.update(cx, |session, cx| session.stay_open(cx));
    }
}

/// Writes down which commands end with the app, and leaves those alone that go on.
fn note_ended(cx: &mut App) {
    for (session, _) in sessions(cx) {
        session.update(cx, |session, cx| session.leave_waiting(cx));
        if let Some(done) = session.update(cx, |session, cx| session.cut_off(cx)) {
            // Like the history, this is worth no message if it fails.
            let _ = timeline::add(done);
        }
    }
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
