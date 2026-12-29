use std::fs;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Icon, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::file_item::file_name;
use thedott_core::models::{HostColor, SshHost};
use thedott_core::services::login_problems::{Fix, LoginProblem};
use thedott_core::services::{app_paths, risky_commands};

use super::Workspace;
use crate::prompt;
use crate::session::{RECONNECT_ATTEMPTS, Session, SessionStatus, SharedCodexNotice};
use crate::{theme, ui};

/// Shorter than this, nobody has read a question.
const UNTIL_READ: Duration = Duration::from_millis(700);
/// As many lines of a command as have room.
const SHOWN_LINES: usize = 8;

/// The question of an agent that this window shows.
pub(super) struct ShownQuestion {
    number: u64,
    since: Instant,
    scroll: ScrollHandle,
}

impl Workspace {
    /// A short message above the terminal, which moves down for it so that no output is hidden.
    pub(super) fn notice(&self, session: &Entity<Session>, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let entity = session.clone();
        let session = session.read(cx);
        let suggestion = session.suggested_host().map(SshHost::summary);
        let notice = |icon: IconName, text: String| {
            div()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap_2()
                .m_2()
                .pl_3()
                .pr_1p5()
                .py_1p5()
                .rounded(theme::CONTROL_RADIUS)
                .bg(cx.theme().muted)
                .child(Icon::new(icon).size_4().text_color(cx.theme().muted_foreground))
                .child(div().flex_1().min_w(px(200.0)).child(text))
        };
        // In a narrow terminal, they go to the next line together.
        let buttons = || div().flex_none().flex().items_center().gap_2();
        let reconnect = {
            let session = entity.clone();
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.connect(&session, window, cx);
                session.update(cx, |session, cx| session.focus_terminal(window, cx));
            })
        };
        match session.status() {
            SessionStatus::Waiting => {
                return Some(notice(IconName::LoaderCircle, "Waiting for the other terminal to log in…".into()).pr_3());
            }
            SessionStatus::Lost => {
                let text = match session.attempts() {
                    attempts @ ..=RECONNECT_ATTEMPTS => {
                        format!("Connection lost, retrying ({attempts} of {RECONNECT_ATTEMPTS})…")
                    }
                    _ => "The server can’t be reached, retrying every minute…".into(),
                };
                return Some(
                    notice(IconName::Unplug, text).child(
                        buttons()
                            .child(Button::new("stop-reconnecting").small().ghost().label("Stop").on_click(
                                move |_, _, cx| entity.update(cx, |session, cx| session.stop_reconnecting(cx)),
                            ))
                            .child(Button::new("reconnect").small().primary().label("Retry now").on_click(reconnect)),
                    ),
                );
            }
            SessionStatus::Ended => {
                let problem = session.login_problem();
                let text = problem.map_or_else(|| "Session ended".into(), |problem| problem.text.clone());
                let fix = problem.and_then(|problem| self.fix_button(&entity, problem, cx));
                return Some(
                    notice(IconName::Unplug, text).child(
                        buttons()
                            .children(fix)
                            .child(Button::new("close-ended").small().ghost().label("Close").on_click(
                                cx.listener(move |this, _, window, cx| this.close(entity.clone(), window, cx)),
                            ))
                            .child(Button::new("reconnect").small().primary().label("Reconnect").on_click(reconnect)),
                    ),
                );
            }
            _ if session.is_silent() => {
                let text = format!("{} isn’t answering. What you type is sent once it does.", session.title());
                return Some(notice(IconName::TriangleAlert, text).child(
                    buttons().child(Button::new("reconnect").small().ghost().label("Reconnect").on_click(reconnect)),
                ));
            }
            _ => {}
        }
        if let Some(problem) = session.login_problem() {
            let dismissed = entity.clone();
            let dismiss = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                dismissed.update(cx, |session, cx| session.dismiss_login_problem(cx));
            };
            return Some(
                notice(IconName::Unplug, problem.text.clone()).child(
                    buttons()
                        .child(Button::new("dismiss-login-problem").small().ghost().label("Dismiss").on_click(dismiss))
                        .children(self.fix_button(&entity, problem, cx)),
                ),
            );
        }
        if let Some(shared) = session.shared_codex_notice() {
            let dismissed = entity.clone();
            let dismiss = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                dismissed.update(cx, |session, cx| session.dismiss_shared_codex(cx));
            };
            let own_command = session.own_codex_command(cx).unwrap_or_default();
            return Some(match shared {
                SharedCodexNotice::Found(_) => {
                    let text = "Codex shares a background process that is older than this terminal. Commands it runs \
                                may get older variables, such as AWS_PROFILE or KUBECONFIG.";
                    notice(IconName::Info, text.into()).child(
                        buttons()
                            .child(
                                Button::new("dismiss-shared-codex").small().ghost().label("Dismiss").on_click(dismiss),
                            )
                            .child(
                                Button::new("use-own-codex")
                                    .small()
                                    .primary()
                                    .label("Start without it")
                                    .tooltip(format!("Puts “{own_command}” at the prompt"))
                                    .on_click(move |_, window, cx| {
                                        entity.update(cx, |session, cx| session.use_own_codex(window, cx));
                                    }),
                            ),
                    )
                }
                SharedCodexNotice::Waiting => {
                    let text = "Quit Codex, and the command that starts it on its own is put at the prompt.";
                    notice(IconName::Info, text.into()).child(
                        buttons()
                            .child(Button::new("cancel-own-codex").small().ghost().label("Cancel").on_click(dismiss)),
                    )
                }
            });
        }
        if let Some(help) = session.offered_help(cx) {
            let ignored = entity.clone();
            return Some(
                notice(IconName::Wrench, help.text.clone()).child(
                    buttons()
                        .child(Button::new("ignore-help").small().ghost().label("Not now").on_click(move |_, _, cx| {
                            ignored.update(cx, |session, cx| drop(session.take_offered_help(cx)));
                        }))
                        .child(
                            Button::new("use-help")
                                .small()
                                .primary()
                                .label(help.label)
                                .tooltip(format!("Puts “{}” at the prompt", help.command))
                                .on_click(move |_, window, cx| {
                                    entity.update(cx, |session, cx| {
                                        if let Some(help) = session.take_offered_help(cx) {
                                            session.suggest(&help.command, window, cx);
                                        }
                                    });
                                }),
                        ),
                ),
            );
        }
        if let Some(left) = session.offered_tmux(cx) {
            let ignored = entity.clone();
            return Some(
                notice(IconName::SquareTerminal, format!("The tmux session “{}” is still running here.", left.name))
                    .child(
                        buttons()
                            .child(Button::new("ignore-tmux").small().ghost().label("Not now").on_click(
                                move |_, _, cx| {
                                    ignored.update(cx, |session, cx| drop(session.take_offered_tmux(cx)));
                                },
                            ))
                            .child(
                                Button::new("attach-tmux")
                                    .small()
                                    .primary()
                                    .label("Attach")
                                    .tooltip(format!("Puts “{}” at the prompt", left.attach_command()))
                                    .on_click(move |_, window, cx| {
                                        entity.update(cx, |session, cx| {
                                            if let Some(left) = session.take_offered_tmux(cx) {
                                                session.suggest(&left.attach_command(), window, cx);
                                            }
                                        });
                                    }),
                            ),
                    ),
            );
        }
        if let Some(waiting) = session.draft_for_elsewhere() {
            let text = waiting.draft.as_ref().map(|draft| draft.text.clone()).unwrap_or_default();
            let place = waiting.server.as_deref().unwrap_or("a server");
            let note = format!(
                "“{}” on {place} has changes that aren’t saved. It opens once this terminal is connected there.",
                file_name(&waiting.path)
            );
            let ignored = entity.clone();
            return Some(
                notice(IconName::FileText, note).child(
                    buttons()
                        .child(Button::new("ignore-draft").small().ghost().label("Not now").on_click(
                            move |_, _, cx| {
                                ignored.update(cx, |session, cx| session.pass_draft(cx));
                            },
                        ))
                        .child(Button::new("copy-draft").small().primary().label("Copy text").on_click(
                            move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                                entity.update(cx, |session, cx| session.pass_draft(cx));
                            },
                        )),
                ),
            );
        }
        let suggestion = suggestion?;
        let ignored = entity.clone();
        Some(
            notice(IconName::Server, format!("Save {suggestion}?")).child(
                buttons()
                    .child(Button::new("not-now").small().ghost().label("Not now").on_click(move |_, _, cx| {
                        ignored.update(cx, |session, cx| drop(session.take_suggested_host(cx)));
                    }))
                    .child(Button::new("save-host").small().primary().label("Save…").on_click(cx.listener(
                        move |this, _, window, cx| {
                            if let Some(host) = entity.update(cx, |session, cx| session.take_suggested_host(cx)) {
                                this.edit_host(host, window, cx);
                            }
                        },
                    ))),
            ),
        )
    }

    /// What an agent wants to run on a server, whichever terminal is in front, because it waits for the answer.
    pub(super) fn question(&mut self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let questions = &self.stores.questions.read(cx).0;
        let Some(question) = questions.first() else {
            self.shown_question = None;
            return None;
        };
        let number = question.number;
        if self.shown_question.as_ref().is_none_or(|shown| shown.number != number) {
            self.shown_question = Some(ShownQuestion { number, since: Instant::now(), scroll: ScrollHandle::new() });
        }
        let scroll = &self.shown_question.as_ref()?.scroll;
        let title = match questions.len() - 1 {
            0 => format!("An agent wants to run this on {}", question.server),
            more => format!("An agent wants to run this on {}. {more} more waiting", question.server),
        };
        let lines = question.command.lines().count();
        let is_long = lines > SHOWN_LINES || question.command.chars().count() > SHOWN_LINES * 60;
        let length = if lines > 1 { format!("{lines} lines") } else { "It is long".into() };
        let note = is_long.then(|| ui::small(cx).child(format!("{length}. Scroll to the end to run it.")));
        let orange = theme::host_color(HostColor::Orange, cx);
        let risk = risky_commands::risk(&question.command).map(|risk| {
            let icon = Icon::new(IconName::TriangleAlert).size_4().flex_none().text_color(orange);
            div().flex().items_center().gap_2().child(icon).child(risk)
        });
        let answer = |is_allowed: bool| {
            cx.listener(move |this, click: &ClickEvent, _, cx| {
                // The click that brings the app to the front may have been meant for what was there before.
                if !click.first_focus() {
                    this.answer_question(number, is_allowed, cx);
                }
            })
        };
        let buttons = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().children(note))
            .child(Button::new(("refuse-command", number)).small().ghost().label("Refuse").on_click(answer(false)))
            .child(Button::new(("allow-command", number)).small().primary().label("Run once").on_click(answer(true)));
        Some(
            div()
                .flex_none()
                .mb_2()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .rounded(theme::CARD_RADIUS)
                .bg(cx.theme().muted)
                .child(div().child(title))
                .children(risk)
                .child(
                    div()
                        .id(("question", number))
                        .max_h(px(160.0))
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(question.command.clone()),
                )
                .child(buttons),
        )
    }

    fn answer_question(&mut self, number: u64, is_allowed: bool, cx: &mut Context<Self>) {
        // It appears under the mouse, and a click may have been meant for what was there.
        let shown = self.shown_question.as_ref().filter(|shown| shown.number == number);
        let Some(shown) = shown.filter(|shown| shown.since.elapsed() >= UNTIL_READ) else { return };
        let left = shown.scroll.max_offset().y + shown.scroll.offset().y;
        if is_allowed && left > px(4.0) {
            shown.scroll.scroll_to_bottom();
            return cx.notify();
        }
        self.stores.questions.update(cx, |questions, cx| {
            if let Some(index) = questions.0.iter().position(|question| question.number == number) {
                questions.0.remove(index).answer(is_allowed);
            }
            cx.notify();
        });
    }

    /// Helps with a login that has failed.
    fn fix_button(&self, session: &Entity<Session>, problem: &LoginProblem, cx: &Context<Self>) -> Option<Button> {
        let button = |label: &'static str| Button::new("fix-login").small().ghost().label(label);
        Some(match problem.fix.clone()? {
            Fix::Command { label, command } => {
                button(label).tooltip(format!("Puts “{command}” at a prompt on this Mac")).on_click(
                    cx.listener(move |this, _, window, cx| this.propose_on_this_mac(command.clone(), window, cx)),
                )
            }
            Fix::EditHost => {
                // What was typed is easier to change at the prompt.
                let host = session.read(cx).intended_host()?.clone();
                button("Edit host…")
                    .on_click(cx.listener(move |this, _, window, cx| this.edit_host(host.clone(), window, cx)))
            }
            Fix::CopyKey(file) => {
                let tooltip = format!("Copies {}. It isn’t secret.", app_paths::abbreviate_home(&file));
                button("Copy public key").tooltip(tooltip).on_click(move |_, window, cx| {
                    match fs::read_to_string(&file) {
                        Ok(key) => cx.write_to_clipboard(ClipboardItem::new_string(key.trim_end().into())),
                        Err(error) => {
                            prompt::show_error("The key couldn’t be read", &error.to_string(), window, cx);
                        }
                    }
                })
            }
        })
    }
}
