use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::models::{HostColor, PortForward, SshHost};
use thedott_core::services::{HostStore, app_paths};

use crate::settings::Settings;
use crate::{theme, ui};

#[expect(clippy::large_enum_variant, reason = "there are only ever a few of these")]
pub enum HostEditorEvent {
    Close,
    Connect(SshHost),
}

pub struct HostEditor {
    host: SshHost,
    host_store: Entity<HostStore>,
    is_new: bool,
    name: Entity<InputState>,
    address: Entity<InputState>,
    user: Entity<InputState>,
    port: Entity<InputState>,
    identity_file: Entity<InputState>,
    jump_host: Entity<InputState>,
    forwards: Entity<InputState>,
    start_folder: Entity<InputState>,
    start_command: Entity<InputState>,
    error: Option<String>,
}

impl EventEmitter<HostEditorEvent> for HostEditor {}

impl HostEditor {
    pub fn new(host: SshHost, host_store: Entity<HostStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut input = |value: String, placeholder: String| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value));
            cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event
                    && let Some(host) = this.save(cx)
                {
                    cx.emit(HostEditorEvent::Connect(host));
                }
            })
            .detach();
            input
        };
        let user_name = std::env::var("USER").unwrap_or_default();
        let this = Self {
            name: input(host.name.clone(), "Optional".into()),
            address: input(host.address.clone(), "example.com".into()),
            user: input(host.user.clone(), user_name),
            port: input(host.port.map(|port| port.to_string()).unwrap_or_default(), "22".into()),
            identity_file: input(host.identity_file.clone(), "Default keys".into()),
            jump_host: input(host.jump_host.clone(), "Optional".into()),
            forwards: input(
                host.forwards.iter().map(PortForward::to_string).collect::<Vec<_>>().join(", "),
                "3000, 8080:80 or 5432:database:5432".into(),
            ),
            start_folder: input(host.start_folder.clone(), "Home folder".into()),
            start_command: input(host.start_command.clone(), "Optional, such as tmux new -A -s main".into()),
            is_new: !host_store.read(cx).hosts().iter().any(|saved| saved.id == host.id),
            host,
            host_store,
            error: None,
        };
        let first = if this.host.address.is_empty() { &this.address } else { &this.name };
        first.clone().update(cx, |input, cx| input.focus(window, cx));
        this
    }

    fn save(&mut self, cx: &mut Context<Self>) -> Option<SshHost> {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let port = text(&self.port);
        let forwards = PortForward::parse_list(&text(&self.forwards));
        let host = SshHost {
            name: text(&self.name),
            address: text(&self.address),
            user: text(&self.user),
            // An entry that isn't a number becomes 0, which `problem` reports as out of range.
            port: (!port.is_empty()).then(|| port.parse().unwrap_or(0)),
            identity_file: text(&self.identity_file),
            jump_host: text(&self.jump_host),
            start_folder: text(&self.start_folder),
            start_command: text(&self.start_command),
            forwards: forwards.clone().unwrap_or_default(),
            ..self.host.clone()
        };
        let before = self.host_store.read(cx).hosts().iter().find(|saved| saved.id == host.id).map(SshHost::summary);
        let result = match host.problem().or(forwards.err()) {
            Some(problem) => Err(problem),
            None => self.host_store.update(cx, |store, cx| {
                cx.notify();
                store.save(host.clone()).map_err(|error| error.to_string())
            }),
        };
        self.error = result.err();
        cx.notify();
        if self.error.is_some() {
            return None;
        }
        if let Some(before) = before.filter(|before| *before != host.summary()) {
            Settings::update(cx, |settings| settings.keep_protection(&before, &host.summary()));
        }
        Some(host)
    }

    fn choose_identity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            let Some(path) = paths.first() else { return };
            let path = app_paths::abbreviate_home(&path.to_string_lossy());
            // Fails only if the dialog has closed.
            let _ = this.update_in(cx, |this, window, cx| {
                this.identity_file.update(cx, |input, cx| input.set_value(path, window, cx));
            });
        })
        .detach();
    }

    fn folder(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let folders: Vec<String> =
            self.host_store.read(cx).folders().iter().map(|folder| folder.name.clone()).collect();
        let current = self.host.folder.clone();
        let label = if current.is_empty() { "None".into() } else { current.clone() };
        let this = cx.weak_entity();
        Button::new("folder").label(label).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            std::iter::once(String::new()).chain(folders.clone()).fold(menu, |menu, folder| {
                let label = if folder.is_empty() { "None".into() } else { folder.clone() };
                let (this, is_current) = (this.clone(), folder == current);
                menu.item(PopupMenuItem::new(label).checked(is_current).on_click(move |_, _, cx| {
                    // Fails only if the dialog has closed.
                    let _ = this.update(cx, |this, cx| {
                        this.host.folder = folder.clone();
                        cx.notify();
                    });
                }))
            })
        })
    }

    fn colors(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (ring, border) = (cx.theme().foreground, cx.theme().input);
        let choices = std::iter::once(None).chain(HostColor::ALL.map(Some)).enumerate();
        div().h_8().flex().items_center().gap_2().children(choices.map(|(index, color)| {
            let is_chosen = self.host.color == color;
            div()
                .id(("color", index))
                .size_6()
                .p(px(3.0))
                .rounded_full()
                .border_1()
                .border_color(if is_chosen { ring } else { transparent_black() })
                .child(match color {
                    Some(color) => div().size_full().rounded_full().bg(theme::host_color(color, cx)),
                    None => div().size_full().rounded_full().border_1().border_color(border),
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.host.color = color;
                    cx.notify();
                }))
        }))
    }

    fn field(label: &'static str, input: impl IntoElement, cx: &App) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().w(px(96.0)).flex_none().text_color(cx.theme().muted_foreground).child(label))
            .child(div().flex_1().min_w_0().child(input))
    }

    fn option(label: &'static str, detail: &'static str, control: impl IntoElement, cx: &App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let detail = div().text_size(theme::SMALL_TEXT).text_color(muted).child(detail);
        div()
            .mt_1()
            .flex()
            .items_center()
            .gap_4()
            .child(div().flex_1().min_w_0().child(label).child(detail))
            .child(control)
    }
}

impl Render for HostEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let (message, color) = match &self.error {
            Some(error) => (error.clone(), cx.theme().danger),
            None => ("Passwords aren’t saved. If the server needs one, you’ll type it in the terminal.".into(), muted),
        };
        let identity = div().flex().gap_2().child(Input::new(&self.identity_file)).child(
            Button::new("choose")
                .label("Choose…")
                .on_click(cx.listener(|this, _, window, cx| this.choose_identity(window, cx))),
        );
        // Both rely on the tracking.
        let start_folder = Input::new(&self.start_folder).disabled(!self.host.shell_integration);
        let start_command = Input::new(&self.start_command).disabled(!self.host.shell_integration);
        let content = div()
            .flex()
            .flex_col()
            .gap_2p5()
            .child(ui::dialog_title(if self.is_new { "New host" } else { "Edit host" }))
            .child(div().h_1())
            .child(Self::field("Name", Input::new(&self.name), cx))
            .child(Self::field("Address", Input::new(&self.address), cx))
            .child(Self::field("User", Input::new(&self.user), cx))
            .child(Self::field("Port", Input::new(&self.port), cx))
            .child(Self::field("Identity file", identity, cx))
            .child(Self::field("Jump host", Input::new(&self.jump_host), cx))
            .child(Self::field("Forward ports", Input::new(&self.forwards), cx))
            .child(Self::field("Start in", start_folder, cx))
            .child(Self::field("Run first", start_command, cx))
            .child(Self::field("Folder", div().flex().child(self.folder(cx)), cx))
            .child(Self::field("Color", self.colors(cx), cx))
            .child(Self::option(
                "Track commands",
                "Marks each command and follows the current folder, in bash and zsh. Turn off for routers and restricted shells.",
                ui::switch("track-commands").checked(self.host.shell_integration).on_click(cx.listener(
                    |this, is_on: &bool, _, cx| {
                        this.host.shell_integration = *is_on;
                        cx.notify();
                    },
                )),
                cx,
            ))
            .child(Self::option(
                "Ask before risky commands",
                "Such as deleting folders or stopping services. Needs command tracking.",
                ui::switch("protect")
                    .checked(self.host.is_protected && self.host.shell_integration)
                    .disabled(!self.host.shell_integration)
                    .on_click(cx.listener(|this, is_on: &bool, _, cx| {
                        this.host.is_protected = *is_on;
                        cx.notify();
                    })),
                cx,
            ))
            ;
        // Beside the buttons, so that a problem is seen without scrolling.
        let message = div().text_size(theme::SMALL_TEXT).text_color(color).child(message);
        let buttons = div()
            .flex()
            .gap_2()
            .child(
                Button::new("cancel")
                    .small()
                    .ghost()
                    .label("Cancel")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(HostEditorEvent::Close))),
            )
            .child(div().flex_1())
            .child(Button::new("save").small().label("Save").on_click(cx.listener(|this, _, _, cx| {
                if this.save(cx).is_some() {
                    cx.emit(HostEditorEvent::Close);
                }
            })))
            .child(Button::new("save-and-connect").small().primary().label("Save and connect").on_click(cx.listener(
                |this, _, _, cx| {
                    if let Some(host) = this.save(cx) {
                        cx.emit(HostEditorEvent::Connect(host));
                    }
                },
            )));
        let buttons = div().flex().flex_col().gap_3().child(message).child(buttons);
        ui::dialog_with_buttons(px(480.0), content, buttons, cx)
    }
}
