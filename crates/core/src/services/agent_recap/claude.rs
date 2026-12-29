use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{Builder, Question, Reader, Turn, clean};
use crate::services::agent_sessions::text;
use crate::services::plain_text::is_hidden;

#[derive(Default)]
pub(super) struct ClaudeReader {
    /// The tools that were asked for in the last turn and have returned nothing yet, by their ids.
    asked: HashMap<String, Value>,
    /// The message that the last answer is from.
    message: Option<String>,
    /// The parts of that message.
    said: HashSet<String>,
    /// How many turns there were at each entry, by its id.
    places: HashMap<String, usize>,
    turns: usize,
}

impl Reader for ClaudeReader {
    fn add(&mut self, recap: &mut Builder, entry: &Value, time: Option<i64>) {
        // Subagents have conversations of their own, and a summary only repeats what was said.
        if is_set(entry, "isSidechain") || is_set(entry, "isCompactSummary") {
            return;
        }
        match entry.get("type").and_then(Value::as_str) {
            Some("user") => {
                let Some(content) = entry.get("message").and_then(|message| message.get("content")) else { return };
                let results: Vec<_> = parts(content, "tool_result").collect();
                if !results.is_empty() {
                    results.into_iter().for_each(|result| self.finish(recap, entry, result, time));
                } else if texts(content).iter().any(|text| text.starts_with("[Request interrupted by user")) {
                    recap.work(time);
                    if let Some(turn) = recap.turn() {
                        turn.is_interrupted = true;
                    }
                } else if let Some((request, turn)) = request(entry, content) {
                    // After going back, the next request follows an earlier entry than the last one.
                    let place = text(entry, "parentUuid").and_then(|id| self.places.get(&id).copied());
                    recap.undo(place.map_or(0, |place| self.turns - place));
                    self.begin(recap, &request, turn, time);
                } else {
                    // Such a note can wake Claude up long after it was done.
                    recap.pause(time);
                }
            }
            // What the user says while Claude is working.
            Some("attachment") => {
                let queued = entry.get("attachment").filter(|attachment| {
                    text(attachment, "type").as_deref() == Some("queued_command")
                        && text(attachment, "commandMode").is_none_or(|mode| mode == "prompt")
                });
                if let Some((request, turn)) = queued.and_then(|queued| request(queued, queued.get("prompt")?)) {
                    self.begin(recap, &request, turn, time);
                }
            }
            Some("assistant") => {
                if let Some(message) = entry.get("message") {
                    if is_set(entry, "isApiErrorMessage") {
                        let error = message.get("content").map(texts).unwrap_or_default().join("\n");
                        recap.stop(&error, time);
                        self.message = None;
                    }
                    self.answer(recap, message, time);
                }
            }
            Some("system") if text(entry, "subtype").as_deref() == Some("compact_boundary") => recap.compact(),
            _ => {}
        }
        self.places.extend(text(entry, "uuid").map(|id| (id, self.turns)));
    }
}

impl ClaudeReader {
    fn begin(&mut self, recap: &mut Builder, request: &str, turn: Turn, time: Option<i64>) {
        self.asked.clear();
        self.message = None;
        self.turns += 1;
        recap.begin(request, turn, time);
    }

    fn answer(&mut self, recap: &mut Builder, message: &Value, time: Option<i64>) {
        // Claude Code writes some answers itself, such as errors.
        if text(message, "model").as_deref() == Some("<synthetic>") {
            return;
        }
        recap.work(time);
        let Some(content) = message.get("content") else { return };
        let mut parts_said = texts(content);
        parts_said.retain(|part| !part.chars().all(|c| c.is_whitespace() || is_hidden(c)));
        if !parts_said.is_empty() {
            let id = text(message, "id");
            // The parts of a message are on lines of their own.
            let is_same = id.is_some() && self.message == id;
            if !is_same {
                self.said.clear();
            }
            parts_said.retain(|part| self.said.insert(part.clone()));
            let said = parts_said.join("\n\n");
            if !is_same {
                recap.say(&said, None, time);
            } else if !said.is_empty() {
                recap.say_more(&said);
            }
            self.message = id;
        }
        let Some(turn) = recap.turn() else { return };
        for tool in parts(content, "tool_use") {
            let Some(id) = text(tool, "id") else { continue };
            // A line that is written again says nothing new.
            if self.asked.insert(id, tool.clone()).is_none() && is_question(tool) {
                let texts = questions(tool).map(|text| Question { text: clean(&text), answer: None });
                turn.questions.extend(texts);
            }
        }
    }

    /// Adds what a tool has done, which is only known once it returned.
    fn finish(&mut self, recap: &mut Builder, entry: &Value, result: &Value, time: Option<i64>) {
        let tool = text(result, "tool_use_id").and_then(|id| self.asked.remove(&id));
        if tool.as_ref().is_some_and(is_question) {
            // Claude did nothing while it waited for the user.
            recap.pause(time);
        } else {
            recap.work(time);
        }
        let (Some(tool), Some(turn)) = (tool, recap.turn()) else { return };
        let has_failed = is_set(result, "is_error");
        match tool.get("name").and_then(Value::as_str) {
            Some("Edit" | "MultiEdit" | "Write" | "NotebookEdit") if !has_failed => {
                let input = tool.get("input");
                let path = input.and_then(|input| text(input, "file_path").or_else(|| text(input, "notebook_path")));
                path.into_iter().for_each(|path| turn.add_file(&path));
            }
            // One that wasn’t allowed has no exit code.
            Some("Bash") => {
                let has_run = || texts(result.get("content")?).first().map(|text| text.starts_with("Exit code"));
                if !has_failed || has_run() == Some(true) {
                    turn.add_command(tool.get("input").and_then(|input| text(input, "command")));
                }
            }
            Some("AskUserQuestion") => {
                let answers = entry.get("toolUseResult").and_then(|result| result.get("answers"));
                for asked in questions(&tool) {
                    let answer = match answers.and_then(|answers| answers.get(&asked)) {
                        Some(Value::String(answer)) => clean(answer),
                        Some(Value::Array(chosen)) => {
                            clean(&chosen.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
                        }
                        _ => continue,
                    };
                    let asked = clean(&asked);
                    let mut open = turn.questions.iter_mut().filter(|question| question.answer.is_none());
                    if let Some(question) = open.find(|question| question.text == asked) {
                        question.answer = Some(answer).filter(|answer| !answer.is_empty());
                    }
                }
            }
            _ => {}
        }
    }
}

/// What the user asked and a turn for it, or `None` if Claude Code or another agent wrote it.
fn request(source: &Value, content: &Value) -> Option<(String, Turn)> {
    let origin = source.get("origin").and_then(|origin| text(origin, "kind"));
    if is_set(source, "isMeta") || origin.is_some_and(|origin| origin != "human") {
        return None;
    }
    let texts = texts(content);
    if let Some(command) = texts.iter().find_map(|text| command(text)) {
        return Some((command, Turn { is_command: true, ..Turn::default() }));
    }
    let own: Vec<_> = texts.into_iter().filter(|text| !is_note(text)).collect();
    let (request, images) = (own.join("\n"), parts(content, "image").count());
    (!clean(&request).is_empty() || images > 0).then(|| (request, Turn { images, ..Turn::default() }))
}

/// A command of Claude Code as it was typed.
fn command(text: &str) -> Option<String> {
    let inside = |tag: &str| {
        let (_, rest) = text.split_once(&format!("<{tag}>"))?;
        Some(rest.split_once(&format!("</{tag}>"))?.0.trim())
    };
    let name = inside("command-name").filter(|_| text.trim_start().starts_with("<command-"))?;
    Some(format!("{name} {}", inside("command-args").unwrap_or_default()))
}

/// Notes that Claude Code adds itself are in tags such as `<system-reminder>`. HTML has no such names.
fn is_note(text: &str) -> bool {
    let Some(tag) = text.trim_start().strip_prefix('<') else { return false };
    let name = tag.split(|c: char| !c.is_ascii_lowercase() && !matches!(c, '-' | '_')).next().unwrap_or_default();
    name.starts_with(|c: char| c.is_ascii_lowercase()) && name.contains(['-', '_'])
}

fn is_question(tool: &Value) -> bool {
    text(tool, "name").as_deref() == Some("AskUserQuestion")
}

fn questions(tool: &Value) -> impl Iterator<Item = String> {
    let questions = tool.get("input").and_then(|input| input.get("questions")).and_then(Value::as_array);
    questions.into_iter().flatten().filter_map(|question| text(question, "question"))
}

fn is_set(entry: &Value, key: &str) -> bool {
    entry.get(key).and_then(Value::as_bool) == Some(true)
}

fn parts<'a>(content: &'a Value, kind: &'static str) -> impl Iterator<Item = &'a Value> {
    let parts = content.as_array().into_iter().flatten();
    parts.filter(move |part| part.get("type").and_then(Value::as_str) == Some(kind))
}

fn texts(content: &Value) -> Vec<String> {
    match content {
        Value::String(text) => vec![text.clone()],
        _ => parts(content, "text").filter_map(|part| text(part, "text")).collect(),
    }
}
