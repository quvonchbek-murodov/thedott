use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Disableable, Icon};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::recent_changes::{self, Change, ChangeKind, Next};
use thedott_core::services::{SshConnection, lent_server, quick_match, timestamp};

use super::monitor_pane::action;
use super::palette::{self, SelectNext, SelectPrevious};
use super::timeline::period_menu;
use crate::ui;

const SHOWN: usize = 200;

pub enum RecentChangesEvent {
    Dismiss,
    Choose(Next),
    /// A message for an agent.
    Send(String),
}

/// Lists what has changed on this Mac or a server, whoever did it.
pub struct RecentChanges {
    /// `None` for this Mac.
    server: Option<String>,
    hours: u64,
    /// Missing until read.
    changes: Option<Result<recent_changes::RecentChanges, String>>,
    input: Entity<InputState>,
    /// Places in the list.
    matches: Vec<usize>,
    selected: usize,
    scroll: UniformListScrollHandle,
    _loading: Task<()>,
}

impl EventEmitter<RecentChangesEvent> for RecentChanges {}

impl RecentChanges {
    pub fn new(connection: Option<Arc<SshConnection>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let server = connection.as_ref().map(|connection| connection.host.display_name().to_string());
        let place = server.as_deref().unwrap_or("this Mac");
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(format!("What has changed on {place}")));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.update_matches(cx),
            InputEvent::PressEnter { .. } => this.choose(this.selected, cx),
            _ => {}
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        let is_cancelled = Arc::<AtomicBool>::default();
        let cancelled = is_cancelled.clone();
        cx.on_release(move |_, _| cancelled.store(true, Ordering::Relaxed)).detach();
        let reading =
            cx.background_executor().spawn(async move { recent_changes::read(connection.as_deref(), &is_cancelled) });
        let loading = cx.spawn(async move |this, cx| {
            let changes = match reading.await {
                Ok(changes) => changes.ok_or_else(|| "It took too long.".into()),
                Err(error) => Err(error.to_string()),
            };
            // Fails only if the list has closed.
            let _ = this.update(cx, |this, cx| {
                this.changes = Some(changes);
                this.update_matches(cx);
            });
        });
        Self {
            server,
            hours: 7 * 24,
            changes: None,
            input,
            matches: Vec::new(),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            _loading: loading,
        }
    }

    fn all(&self) -> &[Change] {
        self.changes.as_ref().and_then(|changes| changes.as_ref().ok()).map_or(&[], |changes| &changes.list)
    }

    /// Says what is missing in the list.
    fn unread(&self) -> Option<String> {
        let changes = self.changes.as_ref()?.as_ref().ok().filter(|changes| !changes.unread.is_empty())?;
        Some(format!("Couldn’t be read: {}", changes.unread.join(", ")))
    }

    fn update_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_lowercase();
        let oldest = lent_server::now().saturating_sub(self.hours * 60 * 60);
        let is_match = |change: &Change| {
            change.at >= oldest
                && quick_match::rank_text(&query, &change.text.to_lowercase(), &change.names.to_lowercase()).is_some()
        };
        let changes = self.all().iter().enumerate();
        self.matches = changes.filter(|(_, change)| is_match(change)).map(|(index, _)| index).collect();
        self.select(0, cx);
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn change(&self, index: usize) -> Option<&Change> {
        self.all().get(*self.matches.get(index)?)
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(next) = self.change(index).and_then(|change| change.next.clone()) {
            cx.emit(RecentChangesEvent::Choose(next));
        }
    }

    fn send(&self, cx: &mut Context<Self>) {
        let changes: Vec<_> = (0..self.matches.len().min(SHOWN)).filter_map(|index| self.change(index)).collect();
        cx.emit(RecentChangesEvent::Send(recent_changes::message(self.server.as_deref(), &changes)));
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let change = self.change(index)?;
        let icon = match change.kind {
            ChangeKind::Start => IconName::Play,
            ChangeKind::Packages => IconName::Box,
            ChangeKind::File => IconName::FileText,
            ChangeKind::Service => IconName::Settings,
            ChangeKind::Container => IconName::Server,
            ChangeKind::Login => IconName::User,
        };
        let time = timestamp::day_and_clock(UNIX_EPOCH + Duration::from_secs(change.at)).unwrap_or_default();
        let next = change.next.as_ref().map(|next| match next {
            Next::Open(_) => "Open",
            Next::Run(_) => "Log",
        });
        let tooltip = match change.names.lines().count() {
            0..=1 => change.text.clone(),
            count if count > 30 => {
                let names = change.names.lines().take(30).collect::<Vec<_>>().join("\n");
                format!("{names}\nand {} more", count - 30)
            }
            _ => change.names.clone(),
        };
        let row = palette::row(index, index == self.selected, cx)
            .child(Icon::new(icon).size_3p5().flex_none().text_color(cx.theme().muted_foreground))
            .child(div().flex_1().min_w_0().truncate().child(change.text.clone()))
            .child(ui::small(cx).flex_none().child(time))
            .children(next.map(|next| {
                action(next, ("change-next", index)).on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)))
            }))
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx));
        Some(row.into_any_element())
    }
}

impl Render for RecentChanges {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = match &self.changes {
            None => palette::empty("Looking…", cx),
            Some(Err(error)) => palette::empty(error.clone(), cx),
            Some(Ok(_)) => palette::empty("Nothing that can be seen has changed in this time", cx),
        };
        let list = palette::long_list(self.matches.len().min(SHOWN), &self.scroll, Self::row, empty, cx);
        let send = action("Send to agent", "send-changes")
            .tooltip("Asks whether one of these explains a problem")
            .disabled(self.matches.is_empty())
            .on_click(cx.listener(|this, _, _, cx| this.send(cx)));
        let footer = ui::small(cx)
            .flex_none()
            .px_2()
            .py_1p5()
            .border_t_1()
            .border_color(cx.theme().border)
            .flex()
            .items_center()
            .child(period_menu(self.hours, cx, |this, hours, cx| {
                this.hours = hours;
                this.update_matches(cx);
            }))
            .child(div().flex_1().min_w_0().px_2().truncate().children(self.unread()))
            .child(send);
        let hint =
            (!self.matches.is_empty()).then_some("↩ Open the file, or put the command for the log at the prompt");
        palette::backdrop(cx)
            .key_context(palette::CONTEXT)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(RecentChangesEvent::Dismiss)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select(this.selected.saturating_sub(1), cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.select((this.selected + 1).min(this.matches.len().min(SHOWN).saturating_sub(1)), cx);
            }))
            .child(palette::panel(&self.input, list, hint, cx).child(footer))
    }
}
