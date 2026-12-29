use std::collections::HashMap;

use serde_json::Value;

use super::{Builder, Question, Reader, Turn, clean};
use crate::services::agent_sessions::qwen::{answer, is_type, parts, request};
use crate::services::agent_sessions::text;

const QUESTION: &str = "ask_user_question";

#[derive(Default)]
pub(super) struct QwenReader {
    turns: usize,
    /// How many turns there were after each entry, by its id.
    places: HashMap<String, usize>,
    /// What tools were asked, by the id of the call, until they return something.
    calls: HashMap<String, Value>,
}

impl Reader for QwenReader {
    fn add(&mut self, recap: &mut Builder, entry: &Value, time: Option<i64>) {
        if let Some(request) = request(entry) {
            self.turns += 1;
            recap.begin(&request, Turn { images: images(entry), ..Turn::default() }, time);
        } else if is_type(entry, "assistant") {
            recap.work(time);
            if let Some(answer) = answer(entry) {
                recap.say(&answer, None, time);
            }
            for call in parts(entry).filter_map(|part| part.get("functionCall")) {
                self.calls.extend(text(call, "id").map(|id| (id, call.clone())));
            }
        } else if is_type(entry, "tool_result") {
            let result = entry.get("toolCallResult").unwrap_or(&Value::Null);
            let call = text(result, "callId").and_then(|id| self.calls.remove(&id));
            if call.as_ref().and_then(|call| text(call, "name")).as_deref() == Some(QUESTION) {
                // The user was thinking, and not the agent.
                recap.pause(time);
            } else {
                recap.work(time);
            }
            let has_worked = text(result, "status").as_deref() == Some("success");
            if let (Some(turn), Some(call)) = (recap.turn(), call.filter(|_| has_worked)) {
                add_call(turn, &call, result);
            }
        } else if is_type(entry, "system") && text(entry, "subtype").as_deref() == Some("rewind") {
            // The user went back to just after the entry that this one follows. If that wasn’t read, it was before all
            // of the turns.
            let place = text(entry, "parentUuid").and_then(|id| self.places.get(&id).copied());
            match place {
                Some(place) => recap.take_back(self.turns - place),
                None => recap.take_back(self.turns),
            }
            self.turns = place.unwrap_or(0);
        }
        self.places.extend(text(entry, "uuid").map(|id| (id, self.turns)));
    }
}

fn add_call(turn: &mut Turn, call: &Value, result: &Value) {
    let arguments = call.get("args").unwrap_or(&Value::Null);
    match text(call, "name").as_deref() {
        Some("write_file" | "edit" | "notebook_edit") => {
            let path = text(arguments, "file_path").or_else(|| text(arguments, "notebook_path"));
            if let Some(path) = path {
                turn.add_file(&path);
            }
        }
        Some("run_shell_command") => turn.add_command(text(arguments, "command")),
        Some(QUESTION) => {
            let list = |value: Option<&Value>| value.and_then(Value::as_array).cloned().unwrap_or_default();
            let answers = list(result.get("resultDisplay").and_then(|shown| shown.get("answers")));
            for asked in list(arguments.get("questions")).iter().filter_map(|question| text(question, "question")) {
                let answer = answers.iter().find(|answer| text(answer, "question").as_ref() == Some(&asked));
                let answer = answer.and_then(|answer| text(answer, "answer")).map(|answer| clean(&answer));
                turn.questions.push(Question { text: clean(&asked), answer });
            }
        }
        _ => {}
    }
}

fn images(entry: &Value) -> usize {
    parts(entry).filter(|part| part.get("inlineData").is_some()).count()
}
