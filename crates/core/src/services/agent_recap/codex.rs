use serde_json::Value;

use super::{Builder, Reader, Turn};
use crate::services::agent_sessions::codex::{answer, is_type, item, request};
use crate::services::agent_sessions::text;
use crate::services::shell_integration::quoted;

pub(super) struct CodexReader;

impl Reader for CodexReader {
    fn add(&mut self, recap: &mut Builder, entry: &Value, time: Option<i64>) {
        if is_type(entry, "compacted") {
            return recap.compact();
        }
        let Some(event) = entry.get("payload") else { return };
        if is_type(entry, "response_item") {
            // Older versions of Codex write down commands only as the model asked for them.
            let is_command = ["exec_command", "shell", "shell_command"]
                .iter()
                .any(|name| is_type(event, "function_call") && text(event, "name").as_deref() == Some(name));
            if is_command && let Some(turn) = recap.turn() {
                let arguments = text(event, "arguments").and_then(|text| serde_json::from_str(&text).ok());
                turn.add_command(arguments.and_then(|arguments: Value| {
                    command_in(arguments.get("cmd").or_else(|| arguments.get("command"))?)
                }));
            }
            return;
        }
        if !is_type(entry, "event_msg") {
            return;
        }
        let images = images(event);
        if let Some(request) = request(event).or_else(|| (images > 0).then(String::new)) {
            return recap.begin(&request, Turn { images, ..Turn::default() }, time);
        }
        let is_over = is_type(event, "task_complete") || is_type(event, "turn_complete");
        let is_interrupted = is_type(event, "turn_aborted");
        let (answer, changes) = (answer(event), changes(event));
        let command = item(event, "CommandExecution");
        if !is_over && !is_interrupted && answer.is_none() && changes.is_none() && command.is_none() {
            return;
        }
        recap.work(time);
        if let Some(answer) = answer {
            recap.say(&answer, None, time);
        }
        let Some(turn) = recap.turn() else { return };
        turn.is_interrupted |= is_interrupted;
        changes.into_iter().flatten().for_each(|(path, _)| turn.add_file(path));
        if let Some(command) = command.filter(|command| !is_declined(command)) {
            turn.add_command(command.get("command").and_then(command_in));
        }
    }
}

fn images(event: &Value) -> usize {
    let is_image = |part: &&Value| is_type(part, "image") || is_type(part, "local_image");
    let content = item(event, "UserMessage").and_then(|item| item.get("content")).and_then(Value::as_array);
    let count = |key: &str| event.get(key).and_then(Value::as_array).map_or(0, Vec::len);
    let older = || if is_type(event, "user_message") { count("images") + count("local_images") } else { 0 };
    content.map_or_else(older, |parts| parts.iter().filter(is_image).count())
}

/// The files that were changed, by their paths, if this event tells of a change that worked.
fn changes(event: &Value) -> Option<&serde_json::Map<String, Value>> {
    let older = || Some(event).filter(|event| is_type(event, "patch_apply_end"));
    let change = item(event, "FileChange").or_else(older)?;
    let has_worked = text(change, "status").is_none_or(|status| status == "completed");
    change.get("changes").filter(|_| has_worked)?.as_object()
}

/// A command as text, or in words such as `["bash", "-lc", "make test"]`.
fn command_in(command: &Value) -> Option<String> {
    if let Some(text) = command.as_str() {
        return Some(text.into());
    }
    let words: Vec<_> = command.as_array()?.iter().filter_map(Value::as_str).collect();
    match &words[..] {
        [_, option, script] if option.starts_with('-') && option.ends_with('c') => Some((*script).into()),
        words => {
            let is_plain = |c: char| c.is_alphanumeric() || "/._-=:,+@%".contains(c);
            let word = |word: &&str| if word.chars().all(is_plain) { word.to_string() } else { quoted(word) };
            Some(words.iter().map(word).collect::<Vec<_>>().join(" "))
        }
    }
}

/// Whether the user didn’t allow it.
fn is_declined(command: &Value) -> bool {
    text(command, "status").as_deref() == Some("declined")
}
