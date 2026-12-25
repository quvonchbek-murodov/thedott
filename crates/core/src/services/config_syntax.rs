use std::time::{Duration, Instant};

use granit_parser::{ErrorKind, Options, Parser};
use serde::de::IgnoredAny;
use toml::de::DeTable;

use crate::models::file_item::file_name;

/// Longer files are rarely written by hand, and would hold up the save.
const LIMIT: usize = 1024 * 1024;
/// JSON files that may have comments, by the start of their name.
const COMMENTED_NAMES: [&str; 11] = [
    ".babelrc",
    ".eslintrc",
    ".jshintrc",
    ".swcrc",
    "api-extractor",
    "deno",
    "devcontainer",
    "jsconfig",
    "nx.",
    "tsconfig",
    "turbo",
];
/// Folders of editors that allow comments in their JSON files.
const COMMENTED_FOLDERS: [&str; 5] = ["/.vscode/", "/.devcontainer/", "/.zed/", "/zed/", "/User/"];
/// What fills in a file before it is used, so it doesn’t have to be YAML yet.
const TEMPLATE_MARKS: [&str; 4] = ["{{", "{%", "{#", "<%"];
/// How long to try to read a YAML file, since the save waits for it.
const PATIENCE: Duration = Duration::from_millis(300);

#[derive(Clone, Copy)]
enum Format {
    Json,
    Toml,
    Yaml,
}

/// The first place where a file can’t be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxProblem {
    /// Counted from 1.
    pub line: usize,
    pub reason: String,
}

/// What is wrong with a JSON, TOML or YAML file that was right when it was last saved. A file that was broken before
/// may be meant for a program that reads it differently, so nothing is said about it.
pub fn new_problem(path: &str, saved: &str, text: &str) -> Option<SyntaxProblem> {
    let format = format(path)?;
    let problem = check(format, text)?.err()?;
    check(format, saved)?.ok()?;
    Some(problem)
}

fn format(path: &str) -> Option<Format> {
    let name = file_name(path).to_lowercase();
    match name.rsplit_once('.')?.1 {
        "json"
            if COMMENTED_NAMES.iter().any(|start| name.starts_with(start))
                || COMMENTED_FOLDERS.iter().any(|folder| path.contains(folder)) =>
        {
            None
        }
        "json" => Some(Format::Json),
        "toml" => Some(Format::Toml),
        "yaml" | "yml" => Some(Format::Yaml),
        _ => None,
    }
}

/// `None` if there is no telling.
fn check(format: Format, text: &str) -> Option<Result<(), SyntaxProblem>> {
    if text.len() > LIMIT {
        return None;
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    match format {
        Format::Json => check_json(text),
        Format::Toml => check_toml(text),
        Format::Yaml => check_yaml(text),
    }
}

fn check_json(text: &str) -> Option<Result<(), SyntaxProblem>> {
    if text.trim().is_empty() {
        return None;
    }
    Some(serde_json::from_str::<IgnoredAny>(text).map(drop).map_err(|error| {
        let message = error.to_string();
        // The place is told apart from the reason.
        let reason = message.rsplit_once(" at line ").map_or(message.as_str(), |(reason, _)| reason).to_string();
        SyntaxProblem { line: error.line(), reason }
    }))
}

fn check_toml(text: &str) -> Option<Result<(), SyntaxProblem>> {
    let Err(error) = DeTable::parse(text) else { return Some(Ok(())) };
    // Nested deeper than the parser goes, which is no mistake.
    if error.message().contains("recur") {
        return None;
    }
    let start = error.span()?.start;
    let line = text.get(..start)?.matches('\n').count() + 1;
    Some(Err(SyntaxProblem { line, reason: error.message().replace('\n', ", ") }))
}

fn check_yaml(text: &str) -> Option<Result<(), SyntaxProblem>> {
    if TEMPLATE_MARKS.iter().any(|mark| text.contains(mark)) {
        return None;
    }
    let mut options = Options::default();
    options.emit_comments = false;
    let mut text = text.to_string();
    let started = Instant::now();
    while started.elapsed() < PATIENCE {
        let mut events = Parser::new_from_str_with_options(&text, options.clone());
        let Some(error) = events.find_map(Result::err) else { return Some(Ok(())) };
        match error.kind() {
            // Nested deeper than the parser goes, which is no mistake.
            ErrorKind::RecursionLimitExceeded => return None,
            // Most programs don’t mind this. It also hides the quote that was never closed, so the parser gets its way.
            ErrorKind::InvalidQuotedScalarIndent => text.insert_str(error.marker().byte_offset()?, &" ".repeat(80)),
            _ => {
                let reason = error.info();
                // It starts with what the parser was doing.
                let shown = reason.strip_prefix("while ").and_then(|rest| rest.split_once(", "));
                let reason = shown.map_or(reason.as_str(), |(_, shown)| shown).to_string();
                return Some(Err(SyntaxProblem { line: error.marker().line(), reason }));
            }
        }
    }
    None
}
