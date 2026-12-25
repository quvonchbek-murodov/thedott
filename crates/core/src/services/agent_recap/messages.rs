use std::sync::atomic::{AtomicBool, Ordering};

use super::{Builder, local_time, read};
use crate::services::agent_sessions::{RunningAgent, excerpt, pattern};
use crate::services::plain_text::{cut, is_hidden, one_line};

/// How many letters of a message are shown in a list.
const SHOWN_LETTERS: usize = 200;

/// What was said in a conversation with an agent, as it was written, the oldest first.
#[derive(Debug, Default)]
pub struct Messages {
    messages: Vec<Message>,
    /// Whether there was more before the first one.
    pub is_cut: bool,
}

#[derive(Debug, Default)]
pub struct Message {
    /// Whether it is from the user.
    pub is_request: bool,
    pub text: String,
    /// In seconds since 1970.
    pub(super) time: Option<i64>,
    /// Some agents write a message down again when there is more to it.
    pub(super) id: Option<String>,
    /// Whether it is a command of the agent’s program.
    pub(super) is_command: bool,
}

/// A message that was looked for.
#[derive(Clone, Debug)]
pub struct Found {
    /// The place in the conversation.
    pub index: usize,
    /// The part that fits, in one line.
    pub excerpt: String,
}

impl Message {
    /// When it was written, in the time of this Mac.
    pub fn time(&self) -> Option<String> {
        local_time(self.time?)
    }
}

impl Messages {
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&Message> {
        self.messages.get(index)
    }

    /// The last thing the agent said.
    pub fn last_answer(&self) -> Option<&str> {
        self.messages.iter().rev().find(|message| !message.is_request).map(|message| &*message.text)
    }

    /// The messages with every word, the latest first, at most this many. Takes a while in a long conversation.
    pub fn find(&self, query: &str, limit: usize) -> Vec<Found> {
        let words: Vec<_> = query.to_lowercase().split_whitespace().map(String::from).collect();
        let pattern = words.iter().max_by_key(|word| word.len()).and_then(|word| pattern(word));
        let found = self.messages.iter().enumerate().rev().filter_map(|(index, message)| {
            let excerpt = match &pattern {
                Some(pattern) => excerpt(&message.text, &words, pattern)?,
                None => one_line(&cut(&message.text, 4 * SHOWN_LETTERS), SHOWN_LETTERS),
            };
            Some(Found { index, excerpt })
        });
        found.take(limit).collect()
    }
}

/// What was said in an agent. Blocks until done. `None` if nothing tells for sure which conversation it is in, or if
/// this was cancelled.
pub fn messages(agent: &RunningAgent, is_cancelled: &AtomicBool) -> Option<Messages> {
    let Builder { mut messages, is_start_missing, .. } = read(&agent.certain_conversation()?, true, is_cancelled)?;
    // The agent never hears of many commands of its program.
    let is_unheard = |index: usize| {
        messages[index].is_command && messages.get(index + 1).is_none_or(|next: &Message| next.is_request)
    };
    let is_kept: Vec<_> =
        (0..messages.len()).map(|index| !messages[index].text.is_empty() && !is_unheard(index)).collect();
    let mut is_kept = is_kept.into_iter();
    messages.retain(|_| is_kept.next() == Some(true));
    (!is_cancelled.load(Ordering::Relaxed)).then_some(Messages { messages, is_cut: is_start_missing })
}

/// Text to copy, without what can’t be seen. The joiners stay, because emoji and some languages need them.
pub(super) fn as_written(text: &str) -> String {
    let is_kept = |c: &char| !is_hidden(*c) || matches!(c, '\u{200c}' | '\u{200d}');
    let text: String = text.chars().filter(is_kept).collect();
    // The first line may be indented for a reason.
    let blank = text.len() - text.trim_start().len();
    let start = text[..blank].rfind('\n').map_or(0, |end| end + 1);
    text[start..].trim_end().into()
}
