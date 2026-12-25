use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use glob::Pattern;
use regex::Regex;
use serde_json::Value;

use super::loose_json;
use super::place::{COPILOT, OPENCODE, Place};
use super::servers::LONGEST_PATTERN;
use crate::models::file_item::{file_name, join, parent};
use crate::services::FileService;
use crate::services::kubectl::Environment;
use crate::services::plain_text::one_line;
use crate::services::shell_integration::quoted;

/// How far Claude Code follows files that import others.
const IMPORT_DEPTH: usize = 4;
/// More than any agent could take in.
const IMPORT_LIMIT: usize = 4 * 1024 * 1024;
/// How many entries of OpenCode’s settings are looked at, and how many files for each.
const MOST_IMPORTS: usize = 200;
const MOST_SOURCES: usize = 100;
/// How much Codex takes from a project unless it is told otherwise.
const CODEX_LIMIT: usize = 32 * 1024;
const LETTERS_PER_TOKEN: usize = 4;
/// How deep the folders with rules are looked through.
const RULE_DEPTH: usize = 4;

/// What a coding agent reads by itself when it starts in a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instructions {
    pub agent: &'static str,
    /// In the order in which it gets them.
    pub files: Vec<InstructionFile>,
    /// What the user may not expect.
    pub notes: Vec<String>,
    /// Lets the agent read what another one has here.
    pub link_command: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionFile {
    pub path: String,
    text: String,
    /// The file that takes this one in, if it isn’t read for its name.
    pub imported_by: Option<String>,
    /// Whether it is for all of the user’s projects.
    pub is_for_everything: bool,
}

impl InstructionFile {
    /// Roughly, as every model counts differently.
    pub fn tokens(&self) -> usize {
        self.text.chars().count().div_ceil(LETTERS_PER_TOKEN)
    }
}

/// Finds out what the agents read in a folder, as their documentation says. Blocks until done.
pub fn find(files: &dyn FileService, folder: &str, environment: &Environment) -> Vec<Instructions> {
    let place = Place::new(files, folder, environment);
    let mut found =
        vec![claude(&place), codex(&place), copilot(&place), gemini(&place), opencode(&place), qwen(&place)];
    for instructions in &mut found {
        instructions.notes.extend(repeated(&instructions.files));
    }
    let offers: Vec<_> = found.iter().map(|instructions| link_command(instructions, &found, &place)).collect();
    for (instructions, offer) in found.iter_mut().zip(offers) {
        instructions.link_command = offer;
    }
    found
}

impl Place<'_> {
    fn file(&self, path: String) -> Option<InstructionFile> {
        Some(InstructionFile { text: self.text(&path)?, path, imported_by: None, is_for_everything: false })
    }

    fn for_everything(&self, path: String) -> Option<InstructionFile> {
        Some(InstructionFile { is_for_everything: true, ..self.file(path)? })
    }

    /// The Markdown files in a folder and those further down.
    fn rules(&self, folder: &str, depth: usize) -> Vec<InstructionFile> {
        let mut rules = Vec::new();
        for item in self.files.list(folder).unwrap_or_default() {
            if item.is_directory && depth > 1 && !item.is_symlink {
                rules.extend(self.rules(&item.path, depth - 1));
            } else if item.name().ends_with(".md") {
                // Those with paths are only read with the files they are for.
                rules.extend(self.file(item.path).filter(|rule| !PATHS.is_match(front(&rule.text))));
            }
        }
        rules
    }
}

/// What a file says about itself at its top, between two lines of dashes.
fn front(text: &str) -> &str {
    text.find("\n---").map_or("", |end| &text[..=end])
}

static PATHS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A---\n(?:[^\n]*\n)*?paths:").expect("the built-in pattern is valid"));

/// <https://code.claude.com/docs/en/memory>
fn claude(place: &Place) -> Instructions {
    let own = &place.claude;
    let managed = if place.files.is_local() { "/Library/Application Support/ClaudeCode" } else { "/etc/claude-code" };
    let general = [join(managed, "CLAUDE.md"), join(own, "CLAUDE.md")];
    let mut files: Vec<_> = general.into_iter().filter_map(|path| place.for_everything(path)).collect();
    let rules = place.rules(&join(own, "rules"), RULE_DEPTH).into_iter();
    files.extend(rules.map(|rule| InstructionFile { is_for_everything: true, ..rule }));

    let named = |names: &[&str], folder: &String| -> Vec<InstructionFile> {
        let paths = names.iter().map(|name| join(folder, name));
        // What is in the home folder’s `.claude` is for everything.
        paths.filter(|path| !place.is_own_claude(parent(path))).filter_map(|path| place.file(path)).collect()
    };
    let mut project = Vec::new();
    let mut is_told = false;
    for folder in &place.folders {
        let mut own_files = named(&["CLAUDE.md", ".claude/CLAUDE.md"], folder);
        let private = named(&["CLAUDE.local.md"], folder);
        is_told |= !own_files.is_empty() || !private.is_empty();
        if !place.is_own_claude(&join(folder, ".claude")) {
            own_files.extend(place.rules(&join(folder, ".claude/rules"), RULE_DEPTH));
        }
        project.extend(own_files.into_iter().chain(private));
    }
    let shared: Vec<_> =
        place.folders.iter().flat_map(|folder| named(&["AGENTS.md", ".claude/AGENTS.md"], folder)).collect();
    if !is_told {
        project.extend(shared.iter().cloned());
    }
    files.extend(project);
    let files = with_imports(files, place, |_, _, _| true);
    let mut notes = Vec::new();
    // It may also be a link to the same file.
    let is_read = |file: &InstructionFile| files.iter().any(|known| known.path == file.path || known.text == file.text);
    if let Some(missed) = shared.iter().rfind(|file| !is_read(file)) {
        notes.push(format!(
            "{} isn’t read, because there is a CLAUDE.md. A line with @AGENTS.md in it takes the other one in.",
            missed.path
        ));
    }
    Instructions { agent: "Claude Code", files, notes, link_command: None }
}

/// `@path` in a text, but not in an address of a person.
static IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|\s)@((?:[^\s\\]|\\ )+)").expect("the built-in pattern is valid"));
static CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```.*?(?:```|\z)|`[^`\n]*`").expect("the built-in pattern is valid"));

/// Puts what a file imports behind it. Not all agents take in every path, which depends on the file, the path as it is
/// written there and where that is.
fn with_imports(
    files: Vec<InstructionFile>,
    place: &Place,
    is_taken: impl Fn(&InstructionFile, &str, &str) -> bool,
) -> Vec<InstructionFile> {
    let mut known: HashSet<String> = files.iter().map(|file| file.path.clone()).collect();
    // Each takes a while on a server, also one that isn’t there.
    let most = known.len() + MOST_IMPORTS;
    let mut size = 0;
    let mut waiting: Vec<_> = files.into_iter().rev().map(|file| (file, 0)).collect();
    let mut found: Vec<InstructionFile> = Vec::new();
    while let Some((file, depth)) = waiting.pop() {
        if depth < IMPORT_DEPTH {
            let text = CODE.replace_all(&file.text, "");
            let imports = IMPORT.captures_iter(&text).filter_map(|import| {
                let path = import[1].replace("\\ ", " ");
                let path = match path.strip_prefix("~/") {
                    Some(rest) => place.in_home(rest),
                    None if path.starts_with('/') => path,
                    None => from(parent(&file.path), &path)?,
                };
                if !is_taken(&file, &import[1], &path) {
                    return None;
                }
                // A few lines could ask for the same large file a thousand times.
                if size > IMPORT_LIMIT || known.len() >= most || !known.insert(path.clone()) {
                    return None;
                }
                let imported = place.file(path)?;
                size += imported.text.len();
                let by = Some(file.path.clone());
                Some((
                    InstructionFile { imported_by: by, is_for_everything: file.is_for_everything, ..imported },
                    depth + 1,
                ))
            });
            let mut imports: Vec<_> = imports.collect();
            imports.reverse();
            waiting.extend(imports);
        }
        found.push(file);
    }
    found
}

/// A path that begins in a folder, without the steps up in it.
fn from(folder: &str, path: &str) -> Option<String> {
    path.split('/').try_fold(folder.to_string(), |folder, step| match step {
        "" | "." => Some(folder),
        ".." => Some(parent(&folder).to_string()),
        step => Some(join(&folder, step)),
    })
}

/// <https://developers.openai.com/codex/guides/agents-md>
fn codex(place: &Place) -> Instructions {
    let settings = place.text(&join(&place.codex, "config.toml"));
    let settings: Option<toml::Table> = settings.and_then(|settings| settings.parse().ok());
    let setting = |name: &str| settings.as_ref().and_then(|settings| settings.get(name));
    let others = setting("project_doc_fallback_filenames").and_then(|names| names.as_array()).into_iter().flatten();
    let own = ["AGENTS.override.md", "AGENTS.md"];
    let names: Vec<_> = own.into_iter().chain(others.filter_map(|name| name.as_str())).collect();

    let general = own.iter().find_map(|name| place.for_everything(join(&place.codex, name)));
    let first = |folder: &String| names.iter().find_map(|name| place.file(join(folder, name)));
    let project: Vec<_> = place.project_folders().iter().filter_map(first).collect();
    let limit = setting("project_doc_max_bytes").and_then(|limit| limit.as_integer());
    let limit = limit.and_then(|limit| usize::try_from(limit).ok()).unwrap_or(CODEX_LIMIT);
    let mut notes = Vec::new();
    if project.iter().map(|file| file.text.len()).sum::<usize>() > limit {
        notes.push(format!("Codex reads only the first {} KB of a project’s instructions.", limit / 1024));
    }
    Instructions { agent: "Codex", files: general.into_iter().chain(project).collect(), notes, link_command: None }
}

/// <https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-custom-instructions>
fn copilot(place: &Place) -> Instructions {
    let own = place.in_home(COPILOT);
    let named = |folder: &String| {
        let names =
            [".github/copilot-instructions.md", "AGENTS.md", "CLAUDE.md", ".claude/CLAUDE.md", "GEMINI.md"].into_iter();
        names.filter_map(|name| place.file(join(folder, name))).collect::<Vec<_>>()
    };
    let general = place.for_everything(join(&own, "copilot-instructions.md"));
    let files = general.into_iter().chain(place.project_folders().iter().flat_map(named)).collect();
    // It takes in nothing from outside, and nothing in a file for another agent.
    let top = place.project_folders().first();
    let mut files = with_imports(files, place, |file, written, path| {
        let within = if file.is_for_everything { Some(&own) } else { top };
        let is_inside = within.is_some_and(|folder| path.starts_with(&join(folder, "")));
        is_inside && !written.starts_with(['/', '~']) && file_name(&file.path) != "GEMINI.md"
    });
    let rules = |folder: &str| place.rules(folder, RULE_DEPTH).into_iter().filter(is_for_all_files);
    files.extend(rules(&join(&own, "instructions")).map(|rule| InstructionFile { is_for_everything: true, ..rule }));
    files.extend(place.ends().into_iter().flat_map(|folder| rules(&join(folder, ".github/instructions"))));
    let mut known = HashSet::new();
    files.retain(|file| known.insert(file.text.trim().to_string()));
    Instructions { agent: "Copilot CLI", files, notes: Vec::new(), link_command: None }
}

/// The others are only read with the files they are for.
fn is_for_all_files(rule: &InstructionFile) -> bool {
    let pattern = APPLY_TO.captures(front(&rule.text)).map(|found| found[1].to_string());
    let is_all = |patterns: String| patterns.split(',').any(|pattern| ["**", "**/*", "*"].contains(&pattern.trim()));
    rule.path.ends_with(".instructions.md") && !NOT_FOR_AGENTS.is_match(front(&rule.text)) && pattern.is_none_or(is_all)
}

static NOT_FOR_AGENTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\A---\r?\n(?:[^\n]*\n)*?excludeAgent:\s*["']?cloud-agent"#).expect("the built-in pattern is valid")
});

static APPLY_TO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\A---\r?\n(?:[^\n]*\n)*?applyTo:\s*["']?([^"'\n\r]*)"#).expect("the built-in pattern is valid")
});

/// <https://github.com/google-gemini/gemini-cli/blob/main/docs/cli/gemini-md.md>
fn gemini(place: &Place) -> Instructions {
    let names = context_names(place, ".gemini", &["GEMINI.md"]);
    let own = place.in_home(".gemini");
    let general = names.iter().filter_map(|name| place.for_everything(join(&own, name)));
    let in_project =
        |folder: &String| names.iter().filter_map(|name| place.file(join(folder, name))).collect::<Vec<_>>();
    let project = place.project_folders().iter().flat_map(in_project);
    let files = general.chain(project).collect();
    Instructions { agent: "Gemini CLI", files, notes: Vec::new(), link_command: None }
}

/// The names of the files that Gemini CLI, or an agent made from it, looks for.
fn context_names(place: &Place, own: &str, usual: &[&str]) -> Vec<String> {
    let settings = place.text(&place.in_home(&format!("{own}/settings.json")));
    let settings = settings.and_then(|settings| loose_json::read(&settings)).unwrap_or_default();
    match &settings["context"]["fileName"] {
        Value::String(name) => vec![name.clone()],
        Value::Array(names) => names.iter().filter_map(|name| name.as_str().map(String::from)).collect(),
        _ => usual.iter().map(|name| (*name).into()).collect(),
    }
}

/// `packages/core/src/memory/memoryDiscovery.ts` in <https://github.com/QwenLM/qwen-code>
fn qwen(place: &Place) -> Instructions {
    let own = place.in_home(".qwen");
    let folders = if place.is_in_repository { place.project_folders() } else { &place.folders };
    let mut files = Vec::new();
    for name in context_names(place, ".qwen", &["QWEN.md", "AGENTS.md"]) {
        files.extend(place.for_everything(join(&own, &name)));
        let project = folders.iter().filter(|folder| **folder != own);
        files.extend(project.filter_map(|folder| place.file(join(folder, &name))));
    }
    let top = place.project_folders().first();
    let private = top.filter(|_| place.is_in_repository).map(|top| join(top, ".qwen/QWEN.local.md"));
    files.extend(private.and_then(|path| place.file(path)));
    let mut files = with_imports(without_links(files, place), place, |_, _, _| true);
    let general = place.rules(&join(&own, "rules"), RULE_DEPTH).into_iter();
    files.extend(general.map(|rule| InstructionFile { is_for_everything: true, ..rule }));
    let rules = top.map(|top| join(top, ".qwen")).filter(|folder| *folder != own);
    files.extend(rules.into_iter().flat_map(|folder| place.rules(&join(&folder, "rules"), RULE_DEPTH)));
    Instructions { agent: "Qwen Code", files, notes: Vec::new(), link_command: None }
}

/// Leaves out files that are only links to others, or the other way round, because these are read once.
fn without_links(files: Vec<InstructionFile>, place: &Place) -> Vec<InstructionFile> {
    let is_link = |path: &str| {
        let items = place.files.list(parent(path)).unwrap_or_default();
        items.iter().any(|item| item.path == path && item.is_symlink)
    };
    let mut kept: Vec<InstructionFile> = Vec::new();
    for file in files {
        let same = kept.iter().find(|known| known.text == file.text);
        if !same.is_some_and(|known| is_link(&known.path) || is_link(&file.path)) {
            kept.push(file);
        }
    }
    kept
}

/// <https://opencode.ai/docs/rules/>
fn opencode(place: &Place) -> Instructions {
    let general = [format!("{OPENCODE}/AGENTS.md"), ".claude/CLAUDE.md".into()];
    let general = general.iter().find_map(|path| place.for_everything(place.in_home(path)));
    let home = place.in_home("");
    let home = home.trim_end_matches('/');
    // Outside the home folder, it only looks in the project.
    let folders = match place.folders.iter().position(|folder| folder == home) {
        Some(start) => &place.folders[start..],
        None => place.project_folders(),
    };
    let first = |folder: &String| ["AGENTS.md", "CLAUDE.md"].iter().find_map(|name| place.file(join(folder, name)));
    let mut files: Vec<_> = general.into_iter().chain(folders.iter().rev().filter_map(first)).collect();
    let mut notes = Vec::new();
    let mut known: HashSet<String> = files.iter().map(|file| file.path.clone()).collect();
    let mut size = 0;
    for path in place.opencode_settings() {
        let settings = place.text(&path).and_then(|settings| loose_json::read(&settings)).unwrap_or_default();
        let sources = settings["instructions"].as_array().into_iter().flatten().filter_map(Value::as_str);
        for source in sources.take(MOST_SOURCES) {
            let Some(paths) = asked_for(source, place) else {
                notes.push(format!("{path} also asks for {}, which isn’t looked up here.", one_line(source, 200)));
                continue;
            };
            for file in paths {
                if size > IMPORT_LIMIT || !known.insert(file.clone()) {
                    continue;
                }
                let Some(file) = place.file(file) else { continue };
                size += file.text.len();
                let is_for_everything = path.starts_with(&place.in_home(&format!("{OPENCODE}/")));
                files.push(InstructionFile { imported_by: Some(path.clone()), is_for_everything, ..file });
            }
        }
    }
    Instructions { agent: "OpenCode", files, notes, link_command: None }
}

/// Where the files are that an entry in OpenCode’s settings means, or `None` if that can’t be told here. Not all of them
/// have to exist.
fn asked_for(source: &str, place: &Place) -> Option<Vec<String>> {
    let is_pattern = |text: &str| text.contains(['*', '?', '[', '{']);
    let (folder, name) = source.rsplit_once('/').unwrap_or(("", source));
    if source.contains("://") || is_pattern(folder) || name.contains('{') || name.len() > LONGEST_PATTERN {
        return None;
    }
    let folders = match folder.strip_prefix('~') {
        Some(rest) => vec![place.in_home(rest.trim_start_matches('/'))],
        None if source.starts_with('/') => vec![format!("{folder}/")],
        None => place.project_folders().iter().rev().filter_map(|above| from(above, folder)).collect(),
    };
    if !is_pattern(name) {
        return Some(folders.iter().map(|folder| join(folder, name)).collect());
    }
    let pattern = Pattern::new(name).ok()?;
    let items = folders.iter().flat_map(|folder| place.files.list(folder).unwrap_or_default());
    let fitting = items.filter(|item| !item.is_directory && pattern.matches(item.name()));
    Some(fitting.map(|item| item.path).take(MOST_SOURCES).collect())
}

/// Files with the same text, which costs room and says nothing new.
fn repeated(files: &[InstructionFile]) -> Vec<String> {
    let mut known = HashMap::new();
    let mut notes = Vec::new();
    for file in files {
        match known.get(file.text.trim()) {
            Some(first) => notes.push(format!("{} says the same as {first}, so it is read twice.", file.path)),
            None => drop(known.insert(file.text.trim(), &file.path)),
        }
    }
    notes
}

/// If an agent finds nothing in the project, but another one does, a link is enough.
fn link_command(instructions: &Instructions, all: &[Instructions], place: &Place) -> Option<String> {
    let in_project = |file: &&InstructionFile| {
        !file.is_for_everything
            && file.imported_by.is_none()
            && place.project_folders().iter().any(|f| f == parent(&file.path))
    };
    if instructions.files.iter().any(|file| in_project(&file)) {
        return None;
    }
    let name = match instructions.agent {
        "Claude Code" => "CLAUDE.md",
        "Gemini CLI" => "GEMINI.md",
        _ => "AGENTS.md",
    };
    let shared = all.iter().flat_map(|other| &other.files).filter(in_project);
    // What most agents understand is the better one to share.
    let other = shared.min_by_key(|file| file_name(&file.path) != "AGENTS.md")?;
    let link = join(parent(&other.path), name);
    // Something may be there that is empty or can’t be read.
    if place.files.info(&link).is_ok() {
        return None;
    }
    Some(format!("ln -s {} {}", quoted(file_name(&other.path)), quoted(&link)))
}
