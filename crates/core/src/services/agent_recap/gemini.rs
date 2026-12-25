use std::collections::HashSet;

use serde_json::Value;

use super::{Builder, Question, Reader, Turn, clean};
use crate::services::agent_sessions::gemini::{answer, request};
use crate::services::agent_sessions::text;

/// Gemini CLI adds a message again whenever there is more to it, such as what a tool returned.
#[derive(Default)]
pub(super) struct GeminiReader {
    /// The messages that have begun a turn, and `None` for turns before those.
    turns: Vec<Option<String>>,
    counted: HashSet<String>,
}

impl Reader for GeminiReader {
    fn add(&mut self, recap: &mut Builder, entry: &Value, time: Option<i64>) {
        if let Some(message) = text(entry, "$rewindTo") {
            // The user went back to before this message.
            if let Some(place) = self.turns.iter().rposition(|turn| turn.as_ref() == Some(&message)) {
                recap.take_back(self.turns.len() - place);
                self.turns.truncate(place);
            }
            return;
        }
        // Older versions write down everything again when they have made it shorter.
        if let Some(messages) = entry.get("$set").and_then(|set| set.get("messages")).and_then(Value::as_array) {
            recap.take_back(self.turns.len());
            *self = Self::default();
            for message in messages {
                self.add(recap, message, super::time(message));
            }
            return;
        }
        if let Some(request) = request(entry) {
            let id = text(entry, "id");
            if id.is_none() || !self.turns.contains(&id) {
                self.turns.push(id);
                recap.begin(Turn { request: clean(&request), images: images(entry), ..Turn::default() }, time);
            }
            return;
        }
        if text(entry, "type").as_deref() != Some("gemini") {
            return;
        }
        recap.work(time);
        let Some(turn) = recap.turn() else { return };
        if let Some(answer) = answer(entry) {
            turn.answer = clean(&answer);
        }
        for call in entry.get("toolCalls").and_then(Value::as_array).into_iter().flatten() {
            let has_worked = text(call, "status").as_deref() == Some("success");
            if has_worked && text(call, "id").is_none_or(|id| self.counted.insert(id)) {
                add_call(turn, call);
            }
        }
    }
}

fn add_call(turn: &mut Turn, call: &Value) {
    let arguments = call.get("args").unwrap_or(&Value::Null);
    match text(call, "name").as_deref() {
        Some("write_file" | "replace") => {
            if let Some(path) = text(arguments, "file_path") {
                turn.add_file(&path);
            }
        }
        Some("run_shell_command") => turn.add_command(text(arguments, "command")),
        Some("ask_user") => {
            let questions = arguments.get("questions").and_then(Value::as_array).into_iter().flatten();
            let questions = questions.filter_map(|question| text(question, "question"));
            turn.questions.extend(questions.map(|question| Question { text: clean(&question), answer: None }));
        }
        _ => {}
    }
}

fn images(entry: &Value) -> usize {
    let parts = entry.get("content").and_then(Value::as_array).into_iter().flatten();
    parts.filter(|part| part.get("inlineData").is_some()).count()
}
