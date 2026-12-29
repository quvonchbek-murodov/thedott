use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::services::code_changes::{ChangedFile, ChangedLine, LineKind};
use crate::services::infrastructure_hints::columns;
use crate::services::pattern::built_in;
use crate::services::review_hints::gained;

static FILE: LazyLock<Regex> = LazyLock::new(|| built_in(r"^\.github/(workflows|actions)/.+\.ya?ml$"));

/// Such runs have the secrets and may write, even if the pull request is from somebody unknown.
static FOR_ANYBODY: LazyLock<Regex> = LazyLock::new(|| {
    built_in(r#"^\s*(-\s*)?["']?pull_request_target\b|^["']?on["']?\s*:[^#]*\bpull_request_target\b"#)
});
static MAY_WRITE: LazyLock<Regex> = LazyLock::new(|| built_in(r#"^\s*permissions\s*:\s*["']?write-all\b"#));
/// Whoever owns the action can change what is behind the name of a branch.
static MOVING_ACTION: LazyLock<Regex> = LazyLock::new(|| {
    built_in(r#"^\s*(-\s*)?uses\s*:\s*["']?[\w.-]+/[\w./-]+@(main|master|develop|dev|trunk|latest|HEAD)\b"#)
});
/// What anybody can write: titles, texts and the names of branches.
static FROM_ANYBODY: LazyLock<Regex> = LazyLock::new(|| {
    built_in(
        r"(?x) \$\{\{ (?:[^}]|\}[^}])* \bgithub\.( head_ref | event\.( (issue|pull_request|discussion)\.(title|body)
        | (comment|review|review_comment)\.body | pages[^}\s]*\.page_name
        | (commits[^}\s]*|(workflow_run\.)?head_commit)\.(message|author\.(name|email))
        | pull_request\.head\.(ref|label|repo\.default_branch) | workflow_run\.(head_branch|display_title) ) )\b",
    )
});
/// Begins a text with several lines.
static BLOCK: LazyLock<Regex> =
    LazyLock::new(|| built_in(r#"^\s*(?:-\s+)?["']?([\w-]+)["']?\s*:\s*[|>][-+\d]*\s*(?:#.*)?$"#));
static KEY: LazyLock<Regex> = LazyLock::new(|| built_in(r#"^\s*(?:-\s+)?["']?([\w-]+)["']?\s*:(?:\s|$)"#));
/// Their value is run.
const SCRIPTS: [&str; 2] = ["run", "script"];
/// What is in these is passed on and not run.
const VALUES: [&str; 5] = ["env", "with", "inputs", "outputs", "secrets"];
/// How far up the key of a script is looked for, in lines.
const NEAR: usize = 200;

/// What makes it possible for strangers to run something in GitHub Actions, where the secrets are.
pub(super) fn hints(file: &ChangedFile) -> Vec<String> {
    if !FILE.is_match(&file.path) {
        return Vec::new();
    }
    let is_run = |place: usize, text: &str| FROM_ANYBODY.is_match(text) && is_script(&file.lines, place);
    let hints = [
        (gained(file, is_run), "Runs titles or branch names as code"),
        (gained(file, |_, text| FOR_ANYBODY.is_match(text)), "Runs for strangers, with secrets"),
        (gained(file, |_, text| MAY_WRITE.is_match(text)), "CI may change everything"),
        (gained(file, |_, text| MOVING_ACTION.is_match(text)), "Action without a fixed version"),
    ];
    hints.into_iter().filter(|(count, _)| *count > 0).map(|(_, hint)| hint.into()).collect()
}

/// Whether a line is run, and not only given to an action or put into a variable, which is the safe way.
fn is_script(lines: &[ChangedLine], place: usize) -> bool {
    let is_script = |key: &Captures| SCRIPTS.contains(&&key[1]);
    let other = if lines[place].kind == LineKind::Added { LineKind::Removed } else { LineKind::Added };
    let (_, mut inner) = columns(&lines[place].text);
    let above = lines[place.saturating_sub(NEAR)..place].iter().rev();
    let above = above.filter(|line| line.kind != other && !line.text.trim().is_empty());
    // The key of a text stands further out than all of its lines.
    let outer = above.filter(|line| {
        let (_, column) = columns(&line.text);
        let is_outer = column < inner;
        inner = inner.min(column);
        is_outer
    });
    let outer: Vec<_> = outer.collect();
    // What looks like a key can be a part of the script, so that comes first.
    let text = outer.iter().find_map(|line| BLOCK.captures(&line.text));
    let key = text.or_else(|| KEY.captures(&lines[place].text));
    if let Some(key) = key {
        return is_script(&key);
    }
    // The beginning can also be too far up to be among the lines that are shown. Then `else:` looks like a key, too.
    let mut keys = outer.iter().filter_map(|line| KEY.captures(&line.text));
    !keys.any(|key| VALUES.contains(&&key[1]))
}
