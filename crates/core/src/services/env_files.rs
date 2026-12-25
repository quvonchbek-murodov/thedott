use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::models::file_item::file_name;
use crate::services::code_changes::{ChangedFile, Changes, LineKind};
use crate::services::review_hints::pattern;
use crate::services::shell_integration::quoted;
use crate::services::{SshConnection, script};

/// The names of all variables in some files need far less.
const LIMIT: usize = 256 * 1024;
const SHOWN_NAMES: usize = 3;
/// Of examples in one change. Large repositories can have one for each service.
const MOST_EXAMPLES: usize = 20;
const MOST_NAMES: usize = 200;

static EXAMPLE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(\.env(?:\.\w+)?)\.(?:example|sample|template|dist)$"));
static VARIABLE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*="));

/// Prints which of some names a file has, and nothing else of it.
const FIND_NAMES: &str = r#"
find_names() {
  LC_ALL=C awk -v names="$1" '
    BEGIN { count = split(names, list, " "); for (i = 1; i <= count; i++) wanted[list[i]] }
    NR == 1 { sub(/^\357\273\277/, "") }
    { sub(/^[ \t]*(export[ \t]+)?/, "") }
    match($0, /^[A-Za-z_][A-Za-z0-9_]*/) {
      name = substr($0, 1, RLENGTH)
      if (name in wanted && substr($0, RLENGTH + 1) ~ /^[ \t]*=/) print name
    }'
}
"#;

/// Adds a hint to each example of an `.env` file with new variables that the real one beside it doesn’t have. That one
/// isn’t in git, so nothing else would tell. Blocks until done.
pub(super) fn mark_missing(changes: &mut Changes, connection: Option<&SshConnection>) {
    let examples = changes.files.iter().enumerate().filter_map(|(index, file)| {
        let own = EXAMPLE.captures(file_name(&file.path))?.get(1)?.as_str();
        let names = new_variables(file);
        let folder = file.path.strip_suffix(file_name(&file.path))?;
        (!names.is_empty()).then(|| (index, format!("{folder}{own}"), names))
    });
    let examples: Vec<_> = examples.take(MOST_EXAMPLES).collect();
    if examples.is_empty() {
        return;
    }
    let mut script = format!("cd -- {} || exit 1\n{FIND_NAMES}", quoted(&changes.root));
    for (_, own, names) in &examples {
        // The dot keeps a folder with a dash at its beginning from being taken as an option.
        let own = quoted(&format!("./{own}"));
        script += &format!(
            "printf '\\001'\nfor own in {own} {own}.local; do\n\
             [ -f \"$own\" ] && [ -r \"$own\" ] && echo '=' && find_names '{}' < \"$own\"\ndone\n",
            names.join(" ")
        );
    }
    script += "exit 0";
    // It is only a hint, so the changes are shown without it if this fails.
    let Ok(output) = script::run(connection, &script, LIMIT) else { return };
    let output = String::from_utf8_lossy(&output);
    for ((index, own, names), known) in examples.into_iter().zip(output.split('\u{1}').skip(1)) {
        let known: HashSet<&str> = known.lines().collect();
        // Without such a file, the variables come from somewhere else.
        if !known.contains("=") {
            continue;
        }
        let missing: Vec<_> = names.into_iter().filter(|name| !known.contains(name.as_str())).collect();
        let more = if missing.len() > SHOWN_NAMES { "…" } else { "" };
        if !missing.is_empty() {
            let shown = missing[..missing.len().min(SHOWN_NAMES)].join(", ");
            changes.files[index].hints.push(format!("Not in your {}: {shown}{more}", file_name(&own)));
        }
    }
}

fn new_variables(file: &ChangedFile) -> Vec<String> {
    let before: HashSet<String> = variables(file, LineKind::Removed).into_iter().collect();
    let mut known = HashSet::new();
    let new = variables(file, LineKind::Added).into_iter();
    new.filter(|name| !before.contains(name) && known.insert(name.clone())).take(MOST_NAMES).collect()
}

/// The names in the lines of this kind, without what looks like one inside a value with several lines, such as a key.
fn variables(file: &ChangedFile, kind: LineKind) -> Vec<String> {
    let mut names = Vec::new();
    let mut quote: Option<char> = None;
    for line in &file.lines {
        match line.kind {
            // What is between two sections isn’t known.
            LineKind::Section => quote = None,
            LineKind::Added | LineKind::Removed if line.kind != kind => continue,
            _ => {}
        }
        if let Some(mark) = quote {
            quote = Some(mark).filter(|mark| !line.text.contains(*mark));
            continue;
        }
        let Some(found) = VARIABLE.captures(&line.text) else { continue };
        let value = line.text[found[0].len()..].trim_start();
        let mark = value.chars().next().filter(|first| ['"', '\''].contains(first));
        quote = mark.filter(|mark| !value[1..].contains(*mark));
        if line.kind == kind && !value.starts_with('=') {
            names.push(found[1].to_string());
        }
    }
    names
}
