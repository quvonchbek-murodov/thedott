use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Sizable, TitleBar};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::HostColor;
use thedott_core::services::agent_sessions::context::ContextSize;
use thedott_core::services::agent_sessions::limits::Limit;
use thedott_core::services::aws_sign_in::{SignIn, SignInEnd, SignInWarning};
use thedott_core::services::{ProgramState, timestamp};

use super::Workspace;
use crate::actions::{
    CheckAddress, QueueMessage, ResumeSession, ReviewChanges, RunOnHosts, SearchCommands, SearchFiles, ShowAgentSetup,
    ShowCheck, ShowCluster, ShowDocker, ShowOpenRequests, ShowPipeline, ShowRecentChanges, ShowSnippets, ShowTimeline,
    ShowUsage, ShowUsedSpace, ShowWorktrees, ToggleFiles, ToggleOverview, ToggleSidebar,
};
use crate::session::Session;
use crate::settings::Settings;
use crate::theme;
use crate::ui::icon_button;
use crate::views::cluster_pane::protected_color;

/// Room for the buttons that macOS draws.
const BUTTONS_WIDTH: Pixels = px(84.0);
const END_SPACE: Pixels = px(8.0);
/// The title of a conversation can be long.
const TITLE_WIDTH: Pixels = px(300.0);
/// Below this, there is no reason to think of a limit.
const LIMIT_SHOWN: u16 = 50;

/// Says when the sign-in of the profile ends, if that is known.
fn sign_in_hint(sign_in: &SignIn) -> Option<String> {
    let end = match sign_in.end {
        SignInEnd::At(end) => timestamp::day_and_clock(end)?,
        SignInEnd::Missing => return Some("You aren’t signed in. Click to sign in again.".into()),
        SignInEnd::NotUsed | SignInEnd::Unknown => return None,
    };
    Some(match sign_in.warning() {
        // Programs keep the keys of a role for as long as those are valid.
        Some(SignInWarning::SignedOut) => {
            format!("The sign-in ended {end}. Some commands may still work for a while.")
        }
        _ => format!("The sign-in ends {end}."),
    })
}

/// Shows the profile of AWS that the shell has chosen, with a menu for signing in, asking before risky commands and
/// for others.
fn aws_profile(session: &Entity<Session>, cx: &App) -> Option<impl IntoElement + use<>> {
    let current = session.read(cx);
    let profile = current.aws_profile()?.to_string();
    let is_protected = current.is_profile_protected(&profile, cx);
    let (color, session) =
        (if is_protected { protected_color(cx) } else { cx.theme().muted_foreground }, session.clone());
    let sign_in = current.aws_sign_in();
    let uses_sign_in = sign_in.is_some();
    let warning = sign_in.and_then(SignIn::warning).map(|warning| match warning {
        SignInWarning::MinutesLeft(minutes) => {
            (format!("{minutes} min left"), theme::host_color(HostColor::Orange, cx))
        }
        SignInWarning::SignedOut => ("Signed out".into(), theme::host_color(HostColor::Red, cx)),
    });
    let hint = sign_in.and_then(sign_in_hint).map(|hint| format!("\n{hint}")).unwrap_or_default();
    let button = Button::new("aws-profile")
        .xsmall()
        .ghost()
        .icon(Icon::new(IconName::Cloud).text_color(color))
        .child(div().max_w(px(180.0)).truncate().text_color(color).child(profile.clone()))
        .children(warning.map(|(label, color)| div().flex_none().text_color(color).child(label)))
        .tooltip(format!("AWS profile of this shell{hint}"));
    Some(button.dropdown_menu(move |menu, _, cx| {
        let protect = {
            let (session, profile) = (session.clone(), profile.clone());
            PopupMenuItem::new("Ask before risky commands").checked(is_protected).on_click(move |_, _, cx| {
                session.update(cx, |session, cx| session.protect_profile(&profile, !is_protected, cx));
            })
        };
        let sign_in = uses_sign_in.then(|| {
            let (session, profile) = (session.clone(), profile.clone());
            PopupMenuItem::new("Sign in again").on_click(move |_, window, cx| {
                session.update(cx, |session, cx| session.suggest_aws_sign_in(&profile, window, cx));
            })
        });
        let others = session.read(cx).other_aws_profiles(cx);
        let menu = menu.scrollable(true).max_h(px(360.0));
        let menu = sign_in.into_iter().fold(menu, |menu, sign_in| menu.item(sign_in).separator()).item(protect);
        let menu = if others.is_empty() { menu } else { menu.separator() };
        others.into_iter().fold(menu, |menu, other| {
            let session = session.clone();
            menu.item(PopupMenuItem::new(format!("Switch to {other}…")).on_click(move |_, window, cx| {
                session.update(cx, |session, cx| session.suggest_aws_profile(&other, window, cx));
            }))
        })
    }))
}

/// Shows that git waits to go on with something, with a menu of the ways out.
fn unfinished_git(session: &Entity<Session>, cx: &App) -> Option<impl IntoElement + use<>> {
    let (unfinished, session) = (session.read(cx).unfinished_git()?, session.clone());
    let color = theme::host_color(HostColor::Orange, cx);
    let button = Button::new("unfinished-git")
        .xsmall()
        .ghost()
        .child(div().text_color(color).child(unfinished.title()))
        .tooltip("Git hasn’t finished this here");
    Some(button.dropdown_menu(move |menu, _, _| {
        unfinished.commands().into_iter().fold(menu, |menu, (title, command)| {
            let session = session.clone();
            menu.item(PopupMenuItem::new(title).on_click(move |_, window, cx| {
                session.update(cx, |session, cx| session.suggest(&command, window, cx));
            }))
        })
    }))
}

/// Shows the limit of the plan that is used up the most, once that is worth knowing.
fn plan_limit(limits: &[Limit], cx: &App) -> Option<impl IntoElement + use<>> {
    let most = limits.iter().max_by_key(|limit| limit.percent).filter(|limit| limit.percent >= LIMIT_SHOWN)?;
    let line = |limit: &Limit| format!("{}: {}% used. {}", limit.period(), limit.percent, limit.reset());
    let hint = format!("Limits of your plan\n{}", limits.iter().map(line).collect::<Vec<_>>().join("\n"));
    let hover = cx.theme().list_hover;
    let label = div()
        .id("plan-limit")
        .flex_none()
        .px_1p5()
        .py_0p5()
        .rounded(px(6.0))
        .hover(|style| style.bg(hover))
        .text_size(theme::SMALL_TEXT)
        .text_color(theme::limit_color(most.percent, cx).unwrap_or(cx.theme().muted_foreground))
        .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
        .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowUsage), cx))
        .child(format!("{}: {}%", most.period(), most.percent));
    Some(label)
}

/// Shows how much of the context is used, and until when the agent’s next turn is quick once that ends soon.
fn context_label(size: &ContextSize, is_working: bool, cx: &App) -> impl IntoElement + use<> {
    let color = size.percent().and_then(|percent| theme::limit_color(percent, cx));
    // Each step of the agent makes the cache last longer.
    let ending_cache = size.ending_cache().filter(|_| !is_working).map(|end| format!(", cached until {end}"));
    let share = size.percent().map_or_else(String::new, |percent| format!(", {percent}% of what fits in"));
    let mut hint = format!("Size of the conversation in the agent’s context{share}");
    if let Some(cache) = size.cache_hint().filter(|_| !is_working) {
        hint = format!("{hint}\n{cache}");
    }
    div()
        .id("context-size")
        .flex_none()
        .text_size(theme::SMALL_TEXT)
        .text_color(color.unwrap_or(cx.theme().muted_foreground))
        .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
        .child(format!("{}{}", size.label(), ending_cache.unwrap_or_default()))
}

impl Workspace {
    pub(super) fn title_bar(
        &self,
        session: &Entity<Session>,
        window_width: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let (aws_profile, unfinished_git) = (aws_profile(session, cx), unfinished_git(session, cx));
        let shows_sidebar = Self::shows_sidebar(window_width, cx);
        let session = session.read(cx);
        let (context_size, queued) = (session.context_size(cx), session.queued().len());
        let is_working = session.program_status(cx).is_some_and(|status| status.state == ProgramState::Working);
        let plan_limit = plan_limit(&session.limits(cx), cx);
        let (title, subtitle, is_on_this_mac) = (session.label(cx), session.subtitle(), session.is_on_this_mac());
        // The home folder has no longer path to show.
        let subtitle = if subtitle == title { String::new() } else { subtitle };
        let color = session.color(cx).map(|color| theme::host_color(color, cx));
        let branch = session.branch().map(String::from);
        let (changes, hover) = (session.turn_changes(), cx.theme().list_hover);
        let check = session.check().map(|check| {
            let (icon, color, result) = match (check.is_running(), check.failure()) {
                (true, _) => (IconName::LoaderCircle, cx.theme().link, "Running"),
                (_, Some(_)) => (IconName::CircleX, cx.theme().danger, "Failed"),
                _ => (IconName::CircleCheck, theme::host_color(HostColor::Green, cx), "Passed"),
            };
            (icon, color, format!("{result}: {}", check.command))
        });
        let cluster = session.cluster_context(cx).map(|context| {
            let is_protected = session.is_context_protected(&context.name, cx);
            let namespace = context.namespace.as_ref().map(|name| format!(" / {name}")).unwrap_or_default();
            let hint = if is_protected { "\nAsks before risky commands" } else { "" };
            let color = if is_protected { protected_color(cx) } else { muted };
            (
                color,
                format!("{}{namespace}", context.short_name()),
                format!("Cluster {}{namespace}{hint}", context.name),
            )
        });
        // Ports that answer on this Mac while the terminal is connected.
        let forwards = session.connection().map(|login| login.forwards()).unwrap_or_default();
        let document = session.active_document().cloned();
        let sidebar_label = if shows_sidebar { "Hide sidebar" } else { "Show sidebar" };
        let files_label = if Settings::get(cx).shows_files { "Hide files" } else { "Show files" };
        let content = div()
            // The component would grow with the path of the folder, and push the buttons out of a narrow window.
            .w(window_width - BUTTONS_WIDTH - END_SPACE)
            .flex()
            .items_center()
            .child(
                icon_button("toggle-sidebar", IconName::PanelLeft, sidebar_label)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleSidebar), cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .child(
                        Icon::new(if is_on_this_mac { IconName::Laptop } else { IconName::Server })
                            .size_4()
                            .text_color(color.unwrap_or(muted)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .max_w(TITLE_WIDTH)
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .when_some(color, |title, color| {
                                title.px_1p5().rounded(px(6.0)).bg(color.opacity(0.16)).text_color(color)
                            })
                            .child(title),
                    )
                    .child(div().min_w_0().truncate().text_color(muted).child(subtitle))
                    .children(branch.map(|branch| {
                        div()
                            .id("branch")
                            .flex_none()
                            .max_w(px(260.0))
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(6.0))
                            .hover(|style| style.bg(hover))
                            .tooltip(|window, cx| Tooltip::new("Review changes  ⇧⌘R").build(window, cx))
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(ReviewChanges), cx))
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_color(muted)
                            .child(Icon::new(IconName::GitBranch).size_3p5().flex_none())
                            .child(div().min_w_0().truncate().child(branch))
                            // What the agent has done in its last turn.
                            .children(changes.map(|(added, removed)| {
                                let (green, red) = (theme::host_color(HostColor::Green, cx), cx.theme().danger);
                                div()
                                    .flex_none()
                                    .flex()
                                    .gap_1()
                                    .text_size(theme::SMALL_TEXT)
                                    .child(div().text_color(green).child(format!("+{added}")))
                                    .children((removed > 0).then(|| div().text_color(red).child(format!("−{removed}"))))
                            }))
                    }))
                    .children(unfinished_git)
                    .children(cluster.map(|(color, label, hint)| {
                        div()
                            .id("cluster-context")
                            .flex_none()
                            .max_w(px(260.0))
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(6.0))
                            .hover(|style| style.bg(hover))
                            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowCluster), cx))
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_color(color)
                            .child(Icon::new(IconName::Network).size_3p5().flex_none())
                            .child(div().min_w_0().truncate().child(label))
                    }))
                    .children(aws_profile)
                    .children(check.map(|(icon, color, label)| {
                        div()
                            .id("check")
                            .flex_none()
                            .p_1()
                            .rounded(px(6.0))
                            .hover(|style| style.bg(hover))
                            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowCheck), cx))
                            .child(Icon::new(icon).size_3p5().text_color(color))
                    }))
                    .children((queued > 0).then(|| {
                        div()
                            .id("queued")
                            .flex_none()
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(6.0))
                            .hover(|style| style.bg(hover))
                            .text_size(theme::SMALL_TEXT)
                            .text_color(muted)
                            .tooltip(|window, cx| Tooltip::new("Next messages for the agent").build(window, cx))
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(QueueMessage), cx))
                            .child(format!("{queued} next"))
                    }))
                    .children(context_size.map(|size| context_label(&size, is_working, cx)))
                    .children(plan_limit),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(forwards.into_iter().map(|forward| {
                        let address = format!("http://localhost:{}", forward.local_port);
                        Button::new(("forward", forward.local_port as usize))
                            .small()
                            .ghost()
                            .icon(IconName::Globe)
                            .label(forward.local_port.to_string())
                            .tooltip(format!("Open {address}"))
                            .on_click(move |_, _, cx| cx.open_url(&address))
                    }))
                    .children(document.map(|document| {
                        let can_be_saved = document.read(cx).is_dirty() || document.read(cx).is_deleted;
                        let save = Button::new("save").small().label("Save").disabled(!can_be_saved);
                        let save = if can_be_saved { save.primary() } else { save.ghost() };
                        save.on_click(cx.listener(|this, _, window, cx| this.save(window, cx)))
                    }))
                    .child(tools_button())
                    .child(
                        icon_button("toggle-overview", IconName::Activity, "Overview")
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleOverview), cx)),
                    )
                    .child(
                        icon_button("toggle-files", IconName::PanelRight, files_label)
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleFiles), cx)),
                    ),
            );
        TitleBar::new()
            .h(px(44.0))
            .pl(BUTTONS_WIDTH)
            .pr(END_SPACE)
            // Without this the component draws a gradient over the translucent window.
            .bg(transparent_black())
            .child(content)
    }
}

/// The way to everything that has no place of its own in the window.
fn tools_button() -> impl IntoElement {
    icon_button("tools", IconName::LayoutGrid, "Tools").dropdown_menu(|menu, window, _| {
        // It would use half of the window at most.
        menu.max_h(window.viewport_size().height - px(80.0))
            .menu("Review changes", Box::new(ReviewChanges))
            .menu("Pull request and CI…", Box::new(ShowPipeline))
            .menu("Your pull requests…", Box::new(ShowOpenRequests))
            .menu("Worktrees…", Box::new(ShowWorktrees))
            .separator()
            .menu("Resume session…", Box::new(ResumeSession))
            .menu("Agent usage…", Box::new(ShowUsage))
            .menu("What agents get here…", Box::new(ShowAgentSetup))
            .separator()
            .menu("Overview", Box::new(ToggleOverview))
            .menu("What takes up space…", Box::new(ShowUsedSpace))
            .menu("What has changed here…", Box::new(ShowRecentChanges))
            .menu("Docker", Box::new(ShowDocker))
            .menu("Cluster", Box::new(ShowCluster))
            .menu("Run on several hosts…", Box::new(RunOnHosts))
            .menu("Check an address…", Box::new(CheckAddress))
            .separator()
            .menu("Search commands…", Box::new(SearchCommands))
            .menu("Timeline…", Box::new(ShowTimeline))
            .menu("Saved commands and messages…", Box::new(ShowSnippets))
            .menu("Find in folder…", Box::new(SearchFiles))
    })
}
