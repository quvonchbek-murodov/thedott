use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;

use crate::services::ci_log::name;
use crate::services::plain_text::{is_hidden, without_disguises};
use crate::services::secrets;

const LONGEST_VALUE: usize = 160;
/// How much of a long text is shown before the place where it changes.
const BEFORE_CHANGE: usize = 40;
/// Passwords are looked for in this much of a text.
const LONGEST_TEXT: usize = 4000;
const MAX_DEPTH: usize = 12;
const SENSITIVE: &str = "(sensitive)";
pub(crate) const UNKNOWN: &str = "(known after apply)";

/// What happens to a resource or output, with its values and the marks for what is unknown or sensitive in them.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Change {
    pub actions: Vec<String>,
    before: Value,
    after: Value,
    after_unknown: Value,
    before_sensitive: Value,
    after_sensitive: Value,
    pub replace_paths: Vec<Vec<Value>>,
    pub importing: Option<serde::de::IgnoredAny>,
}

impl Change {
    /// The attributes that change, one by one.
    pub fn attributes(&self) -> Vec<AttributeChange> {
        let mut found = Vec::new();
        compare(&self.marked(), &mut Vec::new(), &self.replace_paths, &mut found);
        found
    }

    /// The value before and after, for something that has no attributes.
    pub fn values(&self) -> (String, String) {
        self.marked().shown()
    }

    fn marked(&self) -> Marked<'_> {
        Marked {
            old: &self.before,
            new: &self.after,
            unknown: &self.after_unknown,
            old_sensitive: &self.before_sensitive,
            new_sensitive: &self.after_sensitive,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributeChange {
    pub path: String,
    pub old: String,
    pub new: String,
    pub forces_replacement: bool,
}

/// The same place in the values before and after, and in what is marked in them.
struct Marked<'a> {
    old: &'a Value,
    new: &'a Value,
    unknown: &'a Value,
    old_sensitive: &'a Value,
    new_sensitive: &'a Value,
}

impl Marked<'_> {
    /// Both values. What is sensitive in one of them tells too much about the other.
    fn shown(&self) -> (String, String) {
        if let (Value::String(old), Value::String(new)) = (self.old, self.new)
            && [self.unknown, self.old_sensitive, self.new_sensitive].into_iter().all(is_empty)
        {
            return shown_difference(old, new);
        }
        let everything = Value::Bool(true);
        let [old_marks, new_marks] =
            [(self.old_sensitive, self.new_sensitive), (self.new_sensitive, self.old_sensitive)].map(|(own, other)| {
                if is_marked(other) || is_empty(own) && !is_empty(other) { &everything } else { own }
            });
        (shown(self.old, &Value::Null, old_marks), shown(self.new, self.unknown, new_marks))
    }
}

fn is_marked(marks: &Value) -> bool {
    marks == &Value::Bool(true)
}

fn child<'a>(value: &'a Value, step: &Value) -> &'a Value {
    let found = match step {
        Value::String(key) => value.get(key),
        Value::Number(index) => index.as_u64().and_then(|index| value.get(usize::try_from(index).ok()?)),
        _ => None,
    };
    found.unwrap_or(&Value::Null)
}

fn compare(place: &Marked, path: &mut Vec<Value>, forcing: &[Vec<Value>], found: &mut Vec<AttributeChange>) {
    let has_unknown = !is_empty(place.unknown);
    let changes_marks = is_marked(place.old_sensitive) != is_marked(place.new_sensitive);
    if place.old == place.new && !has_unknown && !(changes_marks && !place.new.is_null()) {
        return;
    }
    let is_whole = is_marked(place.unknown) || is_marked(place.old_sensitive) || is_marked(place.new_sensitive);
    let steps: Option<Vec<Value>> = match (place.old, place.new) {
        _ if is_whole || path.len() >= MAX_DEPTH => None,
        (Value::Object(_), Value::Object(_)) => {
            let keys = [place.old, place.new, place.unknown].into_iter().filter_map(Value::as_object);
            let keys: BTreeSet<_> = keys.flat_map(|object| object.keys()).collect();
            Some(keys.into_iter().map(|key| Value::from(key.as_str())).collect())
        }
        // Many lists are sets, in which everything moves up when something is removed.
        (Value::Array(old), Value::Array(new)) if old.len() == new.len() && old.iter().any(|item| !is_plain(item)) => {
            Some((0..old.len()).map(Value::from).collect())
        }
        _ => None,
    };
    if let Some(steps) = steps {
        for step in steps {
            let inner = Marked {
                old: child(place.old, &step),
                new: child(place.new, &step),
                unknown: child(place.unknown, &step),
                old_sensitive: child(place.old_sensitive, &step),
                new_sensitive: child(place.new_sensitive, &step),
            };
            path.push(step);
            compare(&inner, path, forcing, found);
            path.pop();
        }
        return;
    }
    let (old, new) = place.shown();
    let is_forcing = |forcing: &Vec<Value>| forcing.starts_with(path) || path.starts_with(forcing);
    found.push(AttributeChange { path: joined(path), old, new, forces_replacement: forcing.iter().any(is_forcing) });
}

fn is_plain(value: &Value) -> bool {
    !matches!(value, Value::Object(_) | Value::Array(_))
}

/// Whether nothing is marked in it.
fn is_empty(marks: &Value) -> bool {
    match marks {
        Value::Null | Value::Bool(false) => true,
        Value::Array(marks) => marks.iter().all(is_empty),
        Value::Object(marks) => marks.values().all(is_empty),
        _ => false,
    }
}

fn joined(path: &[Value]) -> String {
    let mut text = String::new();
    for step in path {
        match step {
            Value::String(key) if is_word(key) && text.is_empty() => text += key,
            Value::String(key) if is_word(key) => text = format!("{text}.{key}"),
            step => text = format!("{text}[{step}]"),
        }
    }
    name(&text)
}

fn is_word(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || "_-".contains(c))
}

/// A value in one line, without what is marked in it.
fn shown(value: &Value, unknown: &Value, sensitive: &Value) -> String {
    if is_marked(unknown) {
        return UNKNOWN.into();
    }
    if is_marked(sensitive) {
        return if value.is_null() { "null".into() } else { SENSITIVE.into() };
    }
    let mut text = String::new();
    write(value, unknown, sensitive, &mut text);
    short(&text)
}

fn write(value: &Value, unknown: &Value, sensitive: &Value, text: &mut String) {
    if text.len() > LONGEST_TEXT {
        return;
    }
    if is_marked(sensitive) || is_marked(unknown) {
        *text += if is_marked(sensitive) { SENSITIVE } else { UNKNOWN };
        return;
    }
    match value {
        Value::Array(items) => {
            text.push('[');
            for (index, item) in items.iter().enumerate() {
                *text += if index > 0 { ", " } else { "" };
                let step = Value::from(index);
                write(item, child(unknown, &step), child(sensitive, &step), text);
            }
            text.push(']');
        }
        Value::Object(items) => {
            text.push('{');
            // What isn’t known yet is only there.
            let unknown_keys = unknown.as_object().into_iter().flat_map(|unknown| unknown.keys());
            let keys: BTreeSet<_> = items.keys().chain(unknown_keys).collect();
            for (index, key) in keys.into_iter().enumerate() {
                *text += if index > 0 { ", " } else { "" };
                *text += key;
                *text += " = ";
                let step = Value::from(key.as_str());
                write(child(value, &step), child(unknown, &step), child(sensitive, &step), text);
            }
            text.push('}');
        }
        Value::String(string) => *text += &in_quotes(&string.chars().take(LONGEST_TEXT).collect::<String>()),
        value => *text += &value.to_string(),
    }
}

/// Two texts, beginning a little before the place where they differ if they are long.
fn shown_difference(old: &str, new: &str) -> (String, String) {
    let same = |old: &str, new: &str| old.chars().zip(new.chars()).take_while(|(old, new)| old == new).count();
    // Passwords are only recognized with the name in front of them, so there has to be enough before the difference.
    let from = same(old, new).saturating_sub(LONGEST_TEXT / 2);
    let part = |text: &str| {
        let text: String = text.chars().skip(from).take(LONGEST_TEXT).collect();
        in_quotes(&text)
    };
    let (old, new) = (part(old), part(new));
    let is_long = old.chars().count().max(new.chars().count()) > LONGEST_VALUE;
    // Without the password in them they can be the same.
    let start = if is_long && old != new { same(&old, &new).saturating_sub(BEFORE_CHANGE) } else { 0 };
    (piece(&old, start), piece(&new, start))
}

/// A text in one line without passwords. What can’t be seen is written as its number.
fn in_quotes(text: &str) -> String {
    let mut line = String::from("\"");
    for character in secrets::hide(text).chars() {
        if character == '\n' || is_hidden(character) {
            line.extend(character.escape_default());
        } else {
            line.push(character);
        }
    }
    line + "\""
}

fn short(text: &str) -> String {
    piece(&without_disguises(&secrets::hide(text)), 0)
}

/// As much of a text as fits, marked where it is cut.
fn piece(text: &str, start: usize) -> String {
    let part: String = text.chars().skip(start).take(LONGEST_VALUE).collect();
    let before = if start > 0 { "…" } else { "" };
    let after = if text.chars().count() > start + LONGEST_VALUE { "…" } else { "" };
    format!("{before}{part}{after}")
}
