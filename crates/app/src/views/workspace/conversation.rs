use std::sync::atomic::AtomicBool;

use gpui_kit::prelude::*;
use gpui_kit::*;
use thedott_core::services::agent_recap;
use thedott_core::services::agent_sessions::RunningAgent;

use super::Workspace;
use crate::actions::{CopyLastAnswer, SearchConversation};
use crate::prompt;
use crate::views::conversation_search::{ConversationSearch, ConversationSearchEvent, NOT_FOUND, NOT_FOUND_DETAIL};

/// What was said to and by the agent in the terminal in front.
impl Workspace {
    pub(super) fn show_conversation_search(
        &mut self,
        _: &SearchConversation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.may_open::<ConversationSearch>(window, cx) {
            return;
        }
        let agent = self.agent_in_front(cx);
        let search = cx.new(|cx| ConversationSearch::new(agent, window, cx));
        let session = self.session().cloned();
        cx.subscribe_in(&search, window, move |this, _, event: &ConversationSearchEvent, window, cx| {
            this.dismiss(window, cx);
            match event {
                ConversationSearchEvent::Copy(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                }
                ConversationSearchEvent::Type(text) => {
                    let index = this.sessions.iter().position(|open| Some(open) == session.as_ref());
                    if let Some(index) = index.filter(|index| this.sessions[*index].read(cx).runs_agent(cx)) {
                        this.type_for_agent(index, text, window, cx);
                    }
                }
                ConversationSearchEvent::Dismiss => {}
            }
        })
        .detach();
        self.show_dialog(search, cx);
    }

    /// Copies the last thing the agent said as it wrote it, which the screen shows without its Markdown.
    pub(super) fn copy_last_answer(&mut self, _: &CopyLastAnswer, window: &mut Window, cx: &mut Context<Self>) {
        let agent = self.agent_in_front(cx);
        let reading = cx.background_executor().spawn(async move {
            let messages = agent_recap::messages(&agent?, &AtomicBool::new(false))?;
            Some(messages.last_answer().map(String::from))
        });
        cx.spawn_in(window, async move |_, cx| {
            let answer = reading.await;
            // Fails only if the window has closed.
            let _ = cx.update(|window, cx| match answer {
                Some(Some(answer)) => cx.write_to_clipboard(ClipboardItem::new_string(answer)),
                Some(None) => {
                    let detail = "Nothing was copied. Try again once the agent has said something.";
                    prompt::show_error("There is no answer yet", detail, window, cx);
                }
                None => prompt::show_error(NOT_FOUND, &format!("Nothing was copied. {NOT_FOUND_DETAIL}"), window, cx),
            });
        })
        .detach();
    }

    fn agent_in_front(&self, cx: &App) -> Option<RunningAgent> {
        self.session().and_then(|session| session.read(cx).local_agent(cx))
    }
}
