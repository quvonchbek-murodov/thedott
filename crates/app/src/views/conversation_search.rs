use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::agent_recap::{self, Found, Messages};
use thedott_core::services::agent_sessions::RunningAgent;
use thedott_core::services::coding_agents;

use super::palette::{self, SelectNext, SelectPrevious};
use crate::theme;

const SHOWN: usize = 100;
pub const NOT_FOUND: &str = "No conversation found in this terminal";
pub const NOT_FOUND_DETAIL: &str = "Start Claude Code, Codex, Gemini CLI, OpenCode or Qwen Code here on this Mac, and \
    send it a request first. If you have, nothing tells for sure which conversation is the one in this terminal.";

pub enum ConversationSearchEvent {
    Copy(String),
    /// Put it in the agent’s input.
    Type(String),
    Dismiss,
}

/// What becomes of the chosen message.
type Choice = fn(String) -> ConversationSearchEvent;

/// Finds what was said in the conversation with the agent in one terminal.
pub struct ConversationSearch {
    /// `None` if it isn’t known which conversation it is.
    messages: Option<Arc<Messages>>,
    is_reading: bool,
    agent_name: &'static str,
    input: Entity<InputState>,
    matches: Vec<Found>,
    selected: usize,
    scroll: ScrollHandle,
    finding: Option<Task<()>>,
    /// Return was pressed before the matches were there.
    waiting: Option<Choice>,
    _reading: Task<()>,
}

impl EventEmitter<ConversationSearchEvent> for ConversationSearch {}

impl ConversationSearch {
    pub fn new(agent: Option<RunningAgent>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search what you and the agent said"));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.update_matches(cx),
            InputEvent::PressEnter { secondary, .. } => {
                let choice: Choice =
                    if *secondary { ConversationSearchEvent::Type } else { ConversationSearchEvent::Copy };
                match this.finding {
                    Some(_) => this.waiting = Some(choice),
                    None => this.choose(this.selected, choice, cx),
                }
            }
            _ => {}
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        let command = agent.as_ref().and_then(|agent| agent.command);
        let known = coding_agents::AGENTS.iter().find(|known| Some(known.command) == command);
        let is_cancelled = Arc::new(AtomicBool::new(false));
        let cancel = is_cancelled.clone();
        cx.on_release(move |_, _| cancel.store(true, Ordering::Relaxed)).detach();
        let reading =
            cx.background_executor().spawn(async move { agent_recap::messages(&agent?, &is_cancelled).map(Arc::new) });
        let reading = cx.spawn(async move |this, cx| {
            let messages = reading.await;
            // Fails only if the list has closed.
            let _ = this.update(cx, |this, cx| {
                this.messages = messages;
                this.is_reading = false;
                this.update_matches(cx);
            });
        });
        Self {
            messages: None,
            is_reading: true,
            agent_name: known.map_or("Agent", |known| known.name),
            input,
            matches: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            finding: None,
            waiting: None,
            _reading: reading,
        }
    }

    /// Looks through everything that was said, which can take a moment.
    fn update_matches(&mut self, cx: &mut Context<Self>) {
        self.waiting = None;
        let Some(messages) = self.messages.clone() else { return cx.notify() };
        let query = self.input.read(cx).value().to_string();
        let finding = cx.background_executor().spawn(async move { messages.find(&query, SHOWN) });
        self.finding = Some(cx.spawn(async move |this, cx| {
            let matches = finding.await;
            // Fails only if the list has closed.
            let _ = this.update(cx, |this, cx| {
                this.finding = None;
                this.matches = matches;
                this.select(0, cx);
                if let Some(choice) = this.waiting.take() {
                    this.choose(0, choice, cx);
                }
            });
        }));
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn choose(&self, index: usize, choice: Choice, cx: &mut Context<Self>) {
        let message = self.matches.get(index).and_then(|found| self.messages.as_ref()?.get(found.index));
        if let Some(message) = message {
            cx.emit(choice(message.text.clone()));
        }
    }

    fn row(&self, index: usize, found: &Found, cx: &mut Context<Self>) -> Option<AnyElement> {
        let message = self.messages.as_ref()?.get(found.index)?;
        let muted = cx.theme().muted_foreground;
        let detail = || div().flex_none().truncate().text_size(theme::SMALL_TEXT).text_color(muted);
        let name = if message.is_request { "You" } else { self.agent_name };
        let row = palette::row(index, index == self.selected, cx)
            .child(detail().w(px(80.0)).child(name))
            .child(div().flex_1().min_w_0().truncate().child(found.excerpt.clone()))
            .children(message.time().map(|time| detail().child(time)))
            .on_click(cx.listener(move |this, _, _, cx| this.choose(index, ConversationSearchEvent::Copy, cx)));
        Some(row.into_any_element())
    }

    /// What is said below the matches, or in place of them.
    fn notes(&self) -> Vec<&'static str> {
        let has_matches = !self.matches.is_empty();
        match &self.messages {
            _ if self.is_reading => vec!["Reading…"],
            None => vec![NOT_FOUND, NOT_FOUND_DETAIL],
            Some(_) if self.finding.is_some() && !has_matches => vec!["Searching…"],
            Some(messages) if messages.is_empty() => vec!["Nothing has been said yet"],
            Some(messages) => {
                let nothing = (!has_matches).then_some("Nothing matches");
                let is_end = messages.is_cut && self.matches.len() < SHOWN;
                nothing.into_iter().chain(is_end.then_some("Earlier messages are left out.")).collect()
            }
        }
    }
}

impl Render for ConversationSearch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.matches.iter().enumerate().filter_map(|(index, found)| self.row(index, found, cx));
        let mut rows: Vec<_> = rows.collect();
        rows.extend(self.notes().into_iter().map(|note| palette::empty(note, cx)));
        palette::backdrop(cx)
            .key_context(palette::CONTEXT)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(ConversationSearchEvent::Dismiss)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select(this.selected.saturating_sub(1), cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.select((this.selected + 1).min(this.matches.len().saturating_sub(1)), cx);
            }))
            .child(palette::panel(
                &self.input,
                palette::list(&self.scroll, rows),
                (!self.matches.is_empty()).then_some("↩ Copy the whole message     ⌘↩ Put it in the agent’s input"),
                cx,
            ))
    }
}
