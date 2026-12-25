use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

use super::{Builder, LONGEST_TEXT, Question, TURNS, Turn, clean};
use crate::services::agent_sessions::opencode::Place;
use crate::services::agent_sessions::text;
use crate::services::plain_text::cut;

/// The most that is taken from the database at once.
const LONGEST_REPLY: u64 = 64 * 1024 * 1024;
/// How many requests the messages go back. Fewer if that is too much.
const REQUESTS: [usize; 4] = [1000, 100, 10, 1];
/// How many letters of a message are kept, which is longer than any that an agent writes.
const LONGEST_MESSAGE: usize = 1_000_000;

/// The messages from the last requests on, without what the user has undone: `packages/schema/src/session-message.ts`,
/// as of version 2.6.
const SHOWN: &str = "WITH shown AS (SELECT * FROM session_message \
    WHERE session_id = '{id}' AND json_valid(data) \
        AND seq >= ifnull((SELECT min(seq) FROM (SELECT seq FROM session_message \
            WHERE session_id = '{id}' AND type = 'user' ORDER BY seq DESC LIMIT {most})), 0) \
        AND seq < ifnull((SELECT undone.seq FROM session_v2 JOIN session_message AS undone \
            ON undone.id = CASE WHEN json_valid(revert) THEN json_extract(revert, '$.messageID') END \
            WHERE session_v2.id = '{id}'), 9e18)) ";

/// An answer counts from its end, which is after all of its parts.
const MESSAGES: &str = "SELECT json_object('seq', seq, 'place', CASE type WHEN 'assistant' THEN 1000000 ELSE -1 END, \
        'type', type, 'time', ifnull(json_extract(data, '$.time.completed'), time_created), \
        'text', CASE type WHEN 'user' THEN substr(json_extract(data, '$.text'), 1, {letters}) END, \
        'images', (SELECT count(*) FROM json_each(data, '$.files') \
            WHERE type = 'object' AND json_extract(value, '$.mime') LIKE 'image/%'), \
        'outcome', json_extract(data, '$.outcome')) \
    FROM shown WHERE type IN ('user', 'assistant', 'idle'); ";

/// A part of an answer. What tools were given and returned can be very long, so only what is needed is taken out.
const PART: &str = "SELECT json_object('seq', message.seq, 'place', {place}, 'type', json_extract({part}, '$.type'), \
        'text', substr(json_extract({part}, '$.text'), 1, {letters}), 'name', json_extract({part}, '$.name'), \
        'status', json_extract({part}, '$.state.status'), 'time', json_extract({part}, '$.time.completed'), \
        'begun', json_extract({part}, '$.time.created'), \
        'path', json_extract({part}, '$.state.input.path'), \
        'command', substr(json_extract({part}, '$.state.input.command'), 1, {letters}), \
        'files', (SELECT json_group_array(json_extract(value, '$.file')) \
            FROM json_each({part}, '$.state.metadata.files') WHERE type = 'object'), \
        'questions', json_extract({part}, '$.state.input.questions'), \
        'answers', json_extract({part}, '$.state.metadata.answers')) ";
const IN_MESSAGE: &str = "FROM shown AS message, json_each(message.data, '$.content') AS part \
    WHERE message.type = 'assistant' AND part.type = 'object'; ";
/// Where the parts are since October 2026. This comes last because older versions don’t have it.
const IN_TABLE: &str = "FROM session_part AS part JOIN shown AS message ON message.id = part.message_id \
    WHERE part.session_id = '{id}' AND part.type IN ('text', 'tool') AND json_valid(part.data);";

/// What was said and done in a conversation, or `None` if it was cancelled or can’t be read.
pub(super) fn read(place: &Place, mut builder: Builder, is_cancelled: &AtomicBool) -> Option<Builder> {
    let (requests, letters) =
        if builder.keeps_messages { (&REQUESTS[..], LONGEST_MESSAGE) } else { (&[TURNS][..], LONGEST_TEXT) };
    let (most, mut entries) =
        requests.iter().find_map(|most| Some((*most, entries(place, *most, letters, is_cancelled)?)))?;
    entries.sort_by_key(|entry| (number(entry, "seq"), number(entry, "place")));
    let asked = entries.iter().filter(|entry| text(entry, "type").as_deref() == Some("user")).count();
    builder.is_start_missing = asked > most;
    for entry in &entries {
        add(&mut builder, entry);
    }
    Some(builder)
}

/// What the database tells from the last requests on, or `None` if that is too much, or it was cancelled.
fn entries(place: &Place, most: usize, letters: usize, is_cancelled: &AtomicBool) -> Option<Vec<Value>> {
    let part = |data: &str, place: &str| PART.replace("{part}", data).replace("{place}", place);
    let (in_message, in_table) = (part("part.value", "part.key"), part("part.data", "part.ordinal"));
    let question = format!("{SHOWN}{MESSAGES}{SHOWN}{in_message}{IN_MESSAGE}{SHOWN}{in_table}{IN_TABLE}")
        // One more, so that it can be told whether there was more.
        .replace("{most}", &(most + 1).to_string())
        .replace("{letters}", &(letters + 1).to_string());
    let mut rows = BufReader::new(place.ask(&question)?.take(LONGEST_REPLY));
    let mut entries = Vec::new();
    for row in rows.by_ref().lines().map_while(Result::ok) {
        if is_cancelled.load(Ordering::Relaxed) {
            return None;
        }
        entries.extend(serde_json::from_str::<Value>(&row));
    }
    (rows.into_inner().limit() > 0).then_some(entries)
}

fn number(entry: &Value, key: &str) -> Option<i64> {
    entry.get(key)?.as_i64()
}

/// A time, which is written down in thousandths.
fn seconds(entry: &Value, key: &str) -> Option<i64> {
    number(entry, key).map(|time| time / 1000)
}

fn add(recap: &mut Builder, entry: &Value) {
    let time = seconds(entry, "time");
    let kind = text(entry, "type").unwrap_or_default();
    if kind == "user" {
        let images = entry.get("images").and_then(Value::as_u64).and_then(|count| count.try_into().ok()).unwrap_or(0);
        let request = cut(&text(entry, "text").unwrap_or_default(), LONGEST_MESSAGE);
        recap.begin(&request, Turn { images, ..Turn::default() }, time);
        return;
    }
    if kind == "assistant" || kind == "idle" {
        recap.work(time);
    }
    let is_question = text(entry, "name").as_deref() == Some("question");
    if is_question {
        // From here on the user was thinking, and not the agent.
        recap.work(seconds(entry, "begun"));
        recap.pause(time);
    }
    if kind == "text"
        && let Some(said) = text(entry, "text")
    {
        recap.say(&cut(&said, LONGEST_MESSAGE), None, time.or_else(|| seconds(entry, "begun")));
    }
    let Some(turn) = recap.turn() else { return };
    match kind.as_str() {
        "idle" => turn.is_interrupted = text(entry, "outcome").as_deref() == Some("interrupted"),
        "tool" if text(entry, "status").as_deref() == Some("completed") => add_call(turn, entry),
        _ => {}
    }
}

/// The names of the tools are from `packages/core/src/tool/plugin`.
fn add_call(turn: &mut Turn, call: &Value) {
    let list = |key: &str| call.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    match text(call, "name").as_deref() {
        Some("edit" | "write") => {
            if let Some(path) = text(call, "path") {
                turn.add_file(&path);
            }
        }
        Some("patch") => list("files").iter().filter_map(Value::as_str).for_each(|file| turn.add_file(file)),
        Some("shell") => turn.add_command(text(call, "command")),
        Some("question") => {
            let answers = list("answers");
            for (index, asked) in list("questions").iter().enumerate() {
                let chosen = answers.get(index).and_then(Value::as_array).into_iter().flatten();
                let chosen: Vec<_> = chosen.filter_map(Value::as_str).collect();
                let answer = (!chosen.is_empty()).then(|| clean(&chosen.join(", ")));
                turn.questions.extend(text(asked, "question").map(|text| Question { text: clean(&text), answer }));
            }
        }
        _ => {}
    }
}
