use std::sync::LazyLock;

use regex::Regex;

use crate::services::code_changes::{ChangedLine, LineKind};
use crate::services::pattern::built_in;

/// Where a line is in a file. Only the lines around a change are known, so often it can’t be told.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Unknown,
    /// Each line names a package.
    Packages,
    /// Each line begins a list of packages, as in `[project.optional-dependencies]`.
    Lists,
    Other,
}

/// These look like packages in `package.json`, but say something about the project itself.
const OWN_WORDS: [&str; 7] = ["version", "homepage", "url", "node", "npm", "pnpm", "yarn"];

static JSON_PART: LazyLock<Regex> = LazyLock::new(|| built_in(r#"^\s*"([^"]+)":\s*[{\[]\s*$"#));
static JSON_NAME: LazyLock<Regex> = LazyLock::new(|| built_in(r#"^\s*"(@?[\w./-]+)":\s*"([^"]*)"#));
static JSON_VERSION: LazyLock<Regex> = LazyLock::new(|| {
    built_in(r"^(?:[\^~<>=*]|v?\d+\.\d|npm:|git[+:@]|github:|file:|link:|workspace:|catalog:|latest$)")
});
static TOML_PART: LazyLock<Regex> = LazyLock::new(|| built_in(r"^\s*\[+([^\]]+)\]+\s*(?:#.*)?$"));
static TOML_NAME: LazyLock<Regex> =
    LazyLock::new(|| built_in(r#"^\s*"?([A-Za-z][\w-]*)"?\s*(?:\.\s*\w+\s*)?=\s*(.*)$"#));
/// A package in TOML that can hardly be anything else.
static TOML_PACKAGE: LazyLock<Regex> =
    LazyLock::new(|| built_in(r"^\s*[\w-]+\s*=\s*\{.*\b(?:version|git|path|workspace)\s*="));
static QUOTED: LazyLock<Regex> =
    LazyLock::new(|| built_in(r#"["']([A-Za-z][\w.-]*)(?:\[[^\]]*\])?\s*([<>=~!@;][^"']*)?["']"#));
static GO: LazyLock<Regex> = LazyLock::new(|| built_in(r"^\s*(?:require\s+)?([\w-]+\.[\w./~-]+)\s+v\d[^/]*$"));
static GEM: LazyLock<Regex> = LazyLock::new(|| built_in(r#"^\s*gem\s+["']([\w-]+)"#));
static REQUIREMENT: LazyLock<Regex> =
    LazyLock::new(|| built_in(r"^([A-Za-z][\w.-]*)(?:\[[^\]]*\])?\s*(?:[<>=~!;@#].*)?$"));

/// The packages that a file says a project needs in lines that were added, or in those that were removed. Nothing for
/// other files.
pub(super) fn packages(file: &str, lines: &[ChangedLine], kind: LineKind) -> Vec<String> {
    let other = if kind == LineKind::Added { LineKind::Removed } else { LineKind::Added };
    // The file has to be read as it was before or is now, because a mix of both has no order.
    let lines: Vec<_> = lines.iter().filter(|line| line.kind != other).collect();
    let is_requirements = file.starts_with("requirements") && file.ends_with(".txt");
    match file {
        "package.json" => in_json(&lines, kind),
        "Cargo.toml" | "pyproject.toml" => in_toml(&lines, kind),
        "go.mod" => in_lines(&GO, &lines, kind),
        "Gemfile" => in_lines(&GEM, &lines, kind),
        _ if is_requirements => in_lines(&REQUIREMENT, &lines, kind),
        _ => Vec::new(),
    }
}

fn in_lines(pattern: &Regex, lines: &[&ChangedLine], kind: LineKind) -> Vec<String> {
    let name = |line: &&ChangedLine| Some(pattern.captures(&line.text)?[1].to_string());
    lines.iter().filter(|line| line.kind == kind).filter_map(name).collect()
}

fn in_json(lines: &[&ChangedLine], kind: LineKind) -> Vec<String> {
    let mut names = Vec::new();
    let mut part = Part::Unknown;
    for line in lines {
        let is_asked = line.kind == kind;
        let text = line.text.trim();
        if line.kind == LineKind::Section {
            part = Part::Unknown;
        } else if let Some(begun) = JSON_PART.captures(text) {
            part = if begun[1].ends_with("ependencies") { Part::Packages } else { Part::Other };
        } else if text == "{" || text.starts_with(['}', ']']) {
            part = Part::Other;
        } else if let Some(entry) = JSON_NAME.captures(text) {
            let is_package = match part {
                Part::Unknown => JSON_VERSION.is_match(&entry[2]) && !OWN_WORDS.contains(&&entry[1]),
                part => part == Part::Packages,
            };
            names.extend((is_package && is_asked).then(|| entry[1].to_string()));
        }
    }
    names
}

fn in_toml(lines: &[&ChangedLine], kind: LineKind) -> Vec<String> {
    let mut names = Vec::new();
    let mut part = Part::Unknown;
    // Inside a list over several lines, whether it is one of packages.
    let mut list = None;
    for line in lines {
        let is_asked = line.kind == kind;
        let text = line.text.trim();
        let quoted = |text: &str| QUOTED.captures_iter(text).map(|name| name[1].to_string()).collect::<Vec<_>>();
        if line.kind == LineKind::Section {
            (part, list) = (Part::Unknown, None);
        } else if text.starts_with(']') {
            list = None;
        } else if let Some(is_packages) = list {
            names.extend(quoted(text).into_iter().filter(|_| is_packages && is_asked));
            list = list.filter(|_| !text.ends_with(']'));
        } else if let Some(begun) = TOML_PART.captures(text) {
            let single;
            (part, single) = toml_part(&begun[1]);
            names.extend(single.filter(|_| is_asked));
        } else if let Some(entry) = TOML_NAME.captures(text) {
            let (name, value) = (&entry[1], &entry[2]);
            if value.starts_with('[') {
                let is_packages = part == Part::Lists || name.ends_with("ependencies");
                names.extend(quoted(value).into_iter().filter(|_| is_packages && is_asked));
                list = (!value.ends_with(']')).then_some(is_packages);
            } else if part == Part::Packages && name != "python" || part == Part::Unknown && TOML_PACKAGE.is_match(text)
            {
                names.extend(is_asked.then(|| name.to_string()));
            }
        } else if part == Part::Unknown && text.starts_with(['"', '\'']) {
            // Only with a version, because it could be in any list.
            let packages = QUOTED.captures_iter(text).filter(|name| name.get(2).is_some());
            names.extend(packages.filter(|_| is_asked).map(|name| name[1].to_string()));
        }
    }
    names
}

/// What is in the part of a TOML file with this heading, and the package that the heading itself names.
fn toml_part(heading: &str) -> (Part, Option<String>) {
    let mut words = heading.split('.').map(|word| word.trim().trim_matches(['"', '\'']));
    let Some(word) = words.find(|word| word.ends_with("dependencies") || *word == "dependency-groups") else {
        return (Part::Other, None);
    };
    match words.next() {
        Some(name) => (Part::Other, Some(name.to_string())),
        None if ["optional-dependencies", "dependency-groups"].contains(&word) => (Part::Lists, None),
        None => (Part::Packages, None),
    }
}
