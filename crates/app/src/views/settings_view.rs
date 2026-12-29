use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::{CommandHistory, timeline};

use crate::actions::{BiggerText, SmallerText};
use crate::global_shortcut::GlobalShortcut;
use crate::login_item::LoginItem;
use crate::settings::{Appearance, Settings};
use crate::ui::{self, icon_button};
use crate::{prompt, theme};

pub struct SettingsView {
    login_item: LoginItem,
    history: Entity<CommandHistory>,
    fonts: Vec<String>,
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for SettingsView {}

impl SettingsView {
    pub fn new(history: Entity<CommandHistory>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // It can also be changed in System Settings.
        cx.observe_window_activation(window, |this, _, cx| {
            this.login_item = LoginItem::current();
            cx.notify();
        })
        .detach();
        Self { login_item: LoginItem::current(), history, fonts: theme::mono_font_families(cx), focus }
    }

    fn set_starts_at_login(&mut self, is_on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = LoginItem::set(is_on) {
            prompt::show_error("The login setting couldn’t be changed", &error, window, cx);
        }
        self.login_item = LoginItem::current();
        cx.notify();
    }

    fn clear_history(window: &mut Window, cx: &mut Context<Self>) {
        let answers = [PromptButton::ok("Clear"), PromptButton::cancel("Cancel")];
        let detail = "This also removes pinned commands and your part of the timeline. It can’t be undone.";
        let answer = window.prompt(PromptLevel::Critical, "Clear all remembered commands?", Some(detail), &answers, cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                // Fails only if the settings have been closed.
                let _ = this.update_in(cx, |this, window, cx| {
                    this.history.update(cx, |history, _| history.clear());
                    if let Err(error) = timeline::clear() {
                        prompt::show_error("The timeline couldn’t be cleared", &error.to_string(), window, cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn switch(id: &'static str, is_on: bool, change: fn(&mut Settings, bool)) -> Switch {
        ui::switch(id)
            .checked(is_on)
            .on_click(move |is_on: &bool, _, cx| Settings::update(cx, |settings| change(settings, *is_on)))
    }

    fn appearance(cx: &App) -> impl IntoElement + use<> {
        let current = Settings::get(cx).appearance;
        let choices = [("System", Appearance::System), ("Light", Appearance::Light), ("Dark", Appearance::Dark)];
        let choices = choices.map(|(label, appearance)| {
            let choose = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                Settings::update(cx, |settings| settings.appearance = appearance);
                theme::sync(Some(window), cx);
            };
            ui::segment(label, appearance == current, cx).on_click(choose).into_any_element()
        });
        ui::segments(choices.into(), cx)
    }

    fn font(&self, cx: &App) -> impl IntoElement + use<> {
        let fonts = self.fonts.clone();
        let choice = |label: String, family: Option<String>, cx: &App| {
            PopupMenuItem::new(label).checked(Settings::get(cx).font_family == family).on_click(move |_, window, cx| {
                Settings::update(cx, |settings| settings.font_family = family.clone());
                theme::sync(Some(window), cx);
            })
        };
        let label = Settings::get(cx).font_family.clone().unwrap_or_else(|| "Standard".into());
        Button::new("font").small().outline().label(label).dropdown_caret(true).dropdown_menu(move |menu, _, cx| {
            let standard = menu.scrollable(true).max_h(px(320.0)).item(choice("Standard".into(), None, cx));
            fonts.iter().fold(standard, |menu, name| menu.item(choice(name.clone(), Some(name.clone()), cx)))
        })
    }

    fn global_shortcut(cx: &App) -> impl IntoElement + use<> {
        let current = Settings::get(cx).global_shortcut;
        Button::new("global-shortcut").small().outline().label(current.label()).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                GlobalShortcut::ALL.into_iter().fold(menu, |menu, shortcut| {
                    let choose = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        if shortcut.apply() {
                            Settings::update(cx, |settings| settings.global_shortcut = shortcut);
                        } else {
                            current.apply();
                            let detail = "Another app may use it. Choose a different one.";
                            prompt::show_error("The shortcut couldn’t be used", detail, window, cx);
                        }
                    };
                    menu.item(PopupMenuItem::new(shortcut.label()).checked(shortcut == current).on_click(choose))
                })
            },
        )
    }

    fn scrollback(cx: &App) -> impl IntoElement + use<> {
        let current = Settings::get(cx).scrollback;
        let label = |lines: usize| if lines < 1000 { lines.to_string() } else { format!("{},000", lines / 1000) };
        Button::new("scrollback").small().outline().label(label(current)).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                [1_000, 10_000, 50_000, 100_000].into_iter().fold(menu, |menu, lines| {
                    menu.item(PopupMenuItem::new(label(lines)).checked(lines == current).on_click(move |_, _, cx| {
                        Settings::update(cx, |settings| settings.scrollback = lines);
                    }))
                })
            },
        )
    }

    fn group(title: &'static str, cx: &App) -> Div {
        div().pb_2().text_size(theme::SMALL_TEXT).text_color(cx.theme().muted_foreground).child(title)
    }

    fn setting(title: &'static str, detail: &'static str, control: impl IntoElement, cx: &App) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_4()
            .py_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(title)
                    .child(div().text_size(theme::SMALL_TEXT).text_color(cx.theme().muted_foreground).child(detail)),
            )
            .child(control)
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let needs_approval = self.login_item == LoginItem::NeedsApproval;
        let is_on = self.login_item != LoginItem::Off;
        let login = ui::switch("start-at-login")
            .checked(is_on)
            .on_click(cx.listener(|this, is_on: &bool, window, cx| this.set_starts_at_login(*is_on, window, cx)));
        let text_size = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                icon_button("smaller-text", IconName::Minus, "Smaller")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(SmallerText), cx)),
            )
            .child(div().w_6().text_center().child(Settings::get(cx).font_size.to_string()))
            .child(
                icon_button("bigger-text", IconName::Plus, "Bigger")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(BiggerText), cx)),
            );
        let settings = Settings::get(cx).clone();
        let clear = (!self.history.read(cx).is_empty()).then(|| {
            let clear = cx.listener(|_, _, window, cx| Self::clear_history(window, cx));
            Button::new("clear-history").small().ghost().label("Clear…").on_click(clear)
        });
        let content = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .child(Self::group("General", cx))
            .child(Self::setting("Start at login", "Opens thedott.dev when you log in to your Mac.", login, cx))
            .children(needs_approval.then(|| {
                Self::setting(
                    "Waiting for approval",
                    "Allow thedott.dev in System Settings to finish turning this on.",
                    Button::new("open-login-items")
                        .small()
                        .label("Open login items…")
                        .on_click(|_, _, _| LoginItem::open_system_settings()),
                    cx,
                )
            }))
            .child(Self::setting(
                "Show from any app",
                if Settings::get(cx).global_shortcut.is_taken() {
                    "Another app has taken these keys. Choose different ones."
                } else {
                    "Keys that bring thedott.dev to the front, and hide it again. They stop working in other apps."
                },
                Self::global_shortcut(cx),
                cx,
            ))
            .child(Self::setting("Appearance", "Follows your Mac, or stays light or dark.", Self::appearance(cx), cx))
            .child(Self::setting(
                "Notifications",
                "When an agent needs you or finishes, or a command that took over 10 seconds ends, while you’re in another app.",
                Self::switch("notify", settings.notifies, |settings, is_on| settings.notifies = is_on),
                cx,
            ))
            .child(Self::group("Terminal", cx).pt_5())
            .child(Self::setting("Font", "For the terminal and the editor.", self.font(cx), cx))
            .child(Self::setting("Text size", "For the terminal and the editor.", text_size, cx))
            .child(Self::setting(
                "Scrollback",
                "Lines each new terminal keeps. More lines use more memory.",
                Self::scrollback(cx),
                cx,
            ))
            .child(Self::setting(
                "Copy on select",
                "Copies text as soon as you select it in the terminal.",
                Self::switch("copy-on-select", settings.copies_on_select, |settings, is_on| {
                    settings.copies_on_select = is_on;
                }),
                cx,
            ))
            .child(Self::setting(
                "Remember commands",
                "For ⌘R, suggestions and the timeline. Stays on this Mac, and leaves out commands that seem to hold a password or key.",
                div().flex().items_center().gap_2().children(clear).child(Self::switch(
                    "remember-commands",
                    settings.remembers_commands,
                    |settings, is_on| settings.remembers_commands = is_on,
                )),
                cx,
            ))
            .child(Self::setting(
                "Suggest commands",
                "Shows the rest of a command as you type. Press → to use it.",
                Self::switch("suggest-commands", settings.suggests_commands, |settings, is_on| {
                    settings.suggests_commands = is_on;
                }),
                cx,
            ))
            .child(Self::setting(
                "Edit files for other programs",
                "Git, Claude Code (⌃G), kubectl edit and others open files here instead of in vi, in terminals you \
                 open from now on. If your shell sets EDITOR itself, that one is used.",
                Self::switch("edits-for-programs", settings.edits_for_programs, |settings, is_on| {
                    settings.edits_for_programs = is_on;
                }),
                cx,
            ))
            .child(Self::group("Agents", cx).pt_5())
            .child(Self::setting(
                "Stay awake for agents",
                "Your Mac doesn’t sleep on its own while an agent works on it. Closing the lid still puts it to sleep.",
                Self::switch("stay-awake", settings.stays_awake, |settings, is_on| settings.stays_awake = is_on),
                cx,
            ))
            .child(Self::setting(
                "Claude Code plan limits",
                "Shows how much of your plan is used and how full the context is. Claude Code loads a small plugin from \
                 thedott.dev for this, in terminals you open from now on.",
                Self::switch("claude-limits", settings.shows_claude_limits, |settings, is_on| {
                    settings.shows_claude_limits = is_on;
                }),
                cx,
            ));
        let header = ui::dialog_header("Settings", cx.listener(|_, _, _, cx| cx.emit(DismissEvent)));
        ui::dialog_with_header(px(500.0), header, content, cx)
    }
}
