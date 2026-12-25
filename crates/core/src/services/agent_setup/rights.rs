use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::exposed::{self, Secret};
use super::place::{COPILOT, Place};
use crate::models::file_item::{file_name, join, parent};
use crate::services::kubectl::Environment;
use crate::services::plain_text::one_line;
use crate::services::{FileService, risky_commands, secrets};

const LONGEST_RULE: usize = 200;
/// Nobody looks through more, and a file can be made to have any number.
const MOST_RULES: usize = 200;
const MOST_FILES: usize = 20;
/// Of a command, which can be made to have any number of others in it.
const MOST_WORDS: usize = 50;
/// Of commands that one rule with choices stands for.
const MOST_CHOICES: usize = 100;
/// Whoever may run one of these with anything behind it may run everything.
const RUN_ANYTHING: [&str; 15] =
    ["sh", "bash", "zsh", "dash", "ksh", "fish", "python", "node", "deno", "bun", "ruby", "perl", "php", "npx", "bunx"];
/// Run the command behind them.
const WRAPPERS: [&str; 14] = [
    "sudo", "doas", "env", "xargs", "command", "exec", "eval", "time", "timeout", "nohup", "nice", "ssh", "uvx", "pnpx",
];

const LONG_WITH_VALUE: [&str; 6] = ["--from", "--python", "--with", "--user", "--group", "--signal"];

/// What a coding agent may do in a folder without asking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRights {
    pub agent: &'static str,
    /// How it starts, if that is set up.
    pub start: Option<Start>,
    /// What is allowed comes first, with what is dangerous before the rest.
    pub rules: Vec<Rule>,
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    pub text: &'static str,
    /// Whether hardly anything is asked for then.
    pub is_risky: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Decision {
    Allowed,
    Asked,
    Forbidden,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub decision: Decision,
    /// Without passwords.
    pub text: String,
    /// Why it is dangerous to allow this.
    pub risk: Option<&'static str>,
    /// The file it is in.
    pub path: String,
    pub is_for_everything: bool,
    /// If a password or key was allowed along with the command.
    pub secret: Option<Secret>,
}

/// Finds what the agents may do in a folder, as their settings say. What was only allowed for a session isn’t known.
/// Blocks until done.
pub fn find(files: &dyn FileService, folder: &str, environment: &Environment) -> Vec<AgentRights> {
    let place = Place::new(files, folder, environment);
    let mut found = [claude(&place), codex(&place), copilot(&place), gemini(&place), opencode(&place), qwen(&place)];
    for agent in &mut found {
        agent.rules.sort_by_key(|rule| (rule.decision, rule.risk.is_none(), rule.is_for_everything));
        if agent.rules.len() > MOST_RULES {
            agent.rules.truncate(MOST_RULES);
            agent.notes.push("There are more than are shown here.".into());
        }
    }
    let rules = found.iter_mut().flat_map(|agent| &mut agent.rules);
    exposed::locate(&place, rules.filter_map(|rule| Some((&*rule.path, rule.secret.as_mut()?))));
    found.into()
}

const fn start(text: &'static str) -> Start {
    Start { text, is_risky: false }
}

const EVERYTHING: Start = Start { text: "Does everything without asking", is_risky: true };
const ASKS: Start = start("Asks before it changes something");
const EDITS: Start = start("Edits files without asking");
const PLANS: Start = start("Only plans at first");
const REVIEWS: Start = start("A model decides what to ask for");

/// A file with settings, and whether it is for all projects.
struct Source {
    settings: Value,
    path: String,
    is_general: bool,
}

impl Source {
    fn read(place: &Place, path: String, is_general: bool, notes: &mut Vec<String>) -> Self {
        Self { settings: place.settings(&path, notes), path, is_general }
    }

    /// A command that may go on with anything if it is open.
    fn command(&self, decision: Decision, text: &str, command: &str, is_open: bool) -> Rule {
        let risk = (decision == Decision::Allowed).then(|| risk(command, is_open)).flatten();
        Rule { risk, ..self.rule(decision, text) }
    }

    fn rule(&self, decision: Decision, text: &str) -> Rule {
        let risk = (decision == Decision::Allowed && text == "*").then_some("This is everything.");
        // Otherwise the end of `Bash(mysql -p:*)` looks like a password.
        let inside = text.split_once('(').map_or(text, |(_, inside)| inside.trim_end().trim_end_matches(')'));
        let command = opened(inside).0;
        let has_secret = secrets::is_in_command(command);
        // Some can only be told in the command alone, as in `Bash(http -a name:password …)`.
        let hidden = text.replacen(command, &secrets::hide_in_command(command), 1);
        let shown = one_line(&secrets::hide_in_command(&hidden), LONGEST_RULE);
        Rule {
            decision,
            risk,
            path: self.path.clone(),
            is_for_everything: self.is_general,
            secret: has_secret.then(|| Secret::new(shown.clone(), text)),
            text: shown,
        }
    }

    /// Rules such as `Bash(git push:*)`, as most agents write them.
    fn listed(&self, decision: Decision, rules: &Value) -> Vec<Rule> {
        let rules = rules.as_array().into_iter().flatten().filter_map(Value::as_str).take(MOST_RULES + 1);
        let rules = rules.map(|text| {
            let (tool, inside) = text.split_once('(').unwrap_or((text, "*)"));
            if !["Bash", "Shell", "ShellTool", "run_shell_command", "shell"].contains(&tool.trim()) {
                return self.rule(decision, text);
            }
            let inside = inside.trim_end().trim_end_matches(')');
            let (command, is_open) = opened(if inside.is_empty() { "*" } else { inside });
            // Gemini CLI takes each as the beginning of a command.
            self.command(decision, text, command, is_open || tool == "run_shell_command" || tool == "ShellTool")
        });
        rules.collect()
    }
}

/// The part of a pattern in front of the sign for anything, and whether there is one.
fn opened(pattern: &str) -> (&str, bool) {
    let command = [":*", "*"].iter().find_map(|end| pattern.strip_suffix(end));
    (command.unwrap_or(pattern).trim(), command.is_some())
}

fn risk(command: &str, is_open: bool) -> Option<&'static str> {
    let words = command.split_whitespace().skip_while(|word| !word.starts_with('-') && word.contains('='));
    let words: Vec<_> = words.take(MOST_WORDS).collect();
    if is_open { open_risk(&words) } else { None }.or_else(|| risky_commands::risk(command))
}

/// Why it is dangerous if anything may follow these words.
fn open_risk(words: &[&str]) -> Option<&'static str> {
    let Some((program, rest)) = words.split_first() else { return Some("This is any command.") };
    // As in `python3.12`.
    let program = file_name(program).trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    let anything = Some("This can run anything.");
    if rest.first().is_some_and(|option| only_looks(program, option)) {
        return None;
    }
    match program {
        "rm" => return Some("It deletes files for good."),
        "find" => return anything,
        _ if RUN_ANYTHING.contains(&program) && rest.iter().all(|word| word.starts_with('-')) => return anything,
        _ if !WRAPPERS.contains(&program) => return None,
        _ => {}
    }
    let mut inside = rest;
    while let [first, others @ ..] = inside
        && (first.starts_with('-') || first.contains('='))
    {
        let has_value = LONG_WITH_VALUE.contains(first)
            || matches!(first.as_bytes(), [b'-', letter] if with_value(program).as_bytes().contains(letter));
        inside = if has_value { others.get(1..).unwrap_or_default() } else { others };
    }
    // The server, or how long it may take.
    if ["ssh", "timeout"].contains(&program) {
        inside = inside.get(1..).unwrap_or_default();
    }
    if inside.is_empty() { anything } else { open_risk(inside).or_else(|| risky_commands::risk(&inside.join(" "))) }
}

/// Whether nothing is run with this option.
fn only_looks(program: &str, option: &str) -> bool {
    match option {
        "--version" | "--help" | "--check" | "-V" => true,
        "-v" => ["command", "node"].contains(&program),
        "-n" => ["sh", "bash", "zsh", "dash", "ksh", "fish"].contains(&program),
        "-l" => ["php", "sudo"].contains(&program),
        _ => false,
    }
}

/// The options of a program that runs others that are followed by a value.
fn with_value(program: &str) -> &'static str {
    match program {
        "sudo" | "doas" => "ughpCTUDR",
        "env" => "uC",
        "xargs" => "InPLsdaE",
        "nice" => "n",
        "uvx" => "pw",
        "exec" => "a",
        "timeout" => "sk",
        "ssh" => "pilFoJLRDbcEeImOQSWwB",
        _ => "",
    }
}

fn first_text<'a>(sources: &'a [Source], value: impl Fn(&'a Value) -> &'a Value) -> Option<&'a str> {
    sources.iter().find_map(|source| value(&source.settings).as_str())
}

/// <https://code.claude.com/docs/en/permissions>
fn claude(place: &Place) -> AgentRights {
    let mut notes = Vec::new();
    let managed = if place.files.is_local() { "/Library/Application Support/ClaudeCode" } else { "/etc/claude-code" };
    let own = join(&place.claude, "settings.json");
    let project = place.project_folders().iter().rev();
    let project = project
        .flat_map(|folder| [".claude/settings.local.json", ".claude/settings.json"].map(|name| join(folder, name)));
    let paths = std::iter::once((join(managed, "managed-settings.json"), true));
    let paths = paths
        .chain(project.filter(|path| !place.is_own_claude(parent(path))).map(|path| (path, false)))
        .chain([(own, true)]);
    let sources: Vec<_> = paths.map(|(path, is_general)| Source::read(place, path, is_general, &mut notes)).collect();
    let is_blocked =
        sources.iter().any(|source| source.settings["permissions"]["disableBypassPermissionsMode"] == "disable");
    let is_auto_blocked = sources.iter().any(|Source { settings, .. }| {
        settings["disableAutoMode"] == "disable" || settings["permissions"]["disableAutoMode"] == "disable"
    });
    let found = sources.iter().find_map(|source| {
        let mode = source.settings["permissions"]["defaultMode"].as_str()?;
        // A project can’t give itself these.
        let is_refused = !source.is_general && ["auto", "bypassPermissions"].contains(&mode);
        if is_refused || is_blocked && mode == "bypassPermissions" || is_auto_blocked && mode == "auto" {
            return None;
        }
        Some(match mode {
            "default" | "manual" => ASKS,
            "acceptEdits" => EDITS,
            "plan" => PLANS,
            "auto" => REVIEWS,
            "dontAsk" => start("Refuses what isn’t allowed"),
            "bypassPermissions" => EVERYTHING,
            _ => return None,
        })
    });
    // It decides by its version and the plan, which aren’t known here.
    let usual =
        if is_auto_blocked { ASKS } else { start("As usual. Since version 2.1.283, a model decides what to ask for.") };
    AgentRights { agent: "Claude Code", start: found.or(Some(usual)), rules: permissions(&sources), notes }
}

/// The three lists that Claude Code and Qwen Code have.
fn permissions(sources: &[Source]) -> Vec<Rule> {
    let lists = [("allow", Decision::Allowed), ("ask", Decision::Asked), ("deny", Decision::Forbidden)];
    let rules = sources.iter().flat_map(|source| {
        lists.map(|(name, decision)| source.listed(decision, &source.settings["permissions"][name]))
    });
    rules.flatten().collect()
}

/// <https://developers.openai.com/codex/agent-approvals-security> and <https://developers.openai.com/codex/rules>
fn codex(place: &Place) -> AgentRights {
    let mut notes = Vec::new();
    let own_folder = place.codex.clone();
    let own = Source::read(place, join(&own_folder, "config.toml"), true, &mut notes);
    let folders = place.project_folders();
    let is_trusted = folders.iter().any(|folder| own.settings["projects"][folder]["trust_level"] == "trusted");
    let project = folders.iter().rev().map(|folder| join(folder, ".codex")).filter(|folder| *folder != own_folder);
    // It passes over those of a project that isn’t trusted.
    let project: Vec<_> = project.filter(|_| is_trusted).collect();
    let mut sources: Vec<_> =
        project.iter().map(|folder| Source::read(place, join(folder, "config.toml"), false, &mut notes)).collect();
    sources.push(own);
    let sandbox = first_text(&sources, |settings| &settings["sandbox_mode"]);
    let profile = first_text(&sources, |settings| &settings["default_permissions"]);
    // It can also be a table that says what to ask for.
    let approval =
        sources.iter().map(|source| &source.settings["approval_policy"]).find(|approval| !approval.is_null());
    let reviewer = first_text(&sources, |settings| &settings["approvals_reviewer"]);
    let is_open = sandbox == Some("danger-full-access") || profile == Some(":danger-full-access");
    let is_closed = sandbox == Some("read-only") || profile == Some(":read-only");
    let start = match approval.map(|approval| approval.as_str().unwrap_or("granular")) {
        Some("never") if is_open => Some(EVERYTHING),
        Some("never") if is_closed => Some(start("Only reads, and never asks")),
        Some("never") => Some(start("Never asks, but stays in its sandbox")),
        _ if !is_open && reviewer == Some("auto_review") => Some(start("A model decides what may leave its sandbox")),
        _ if is_open => Some(Start { text: "Works without a sandbox", is_risky: true }),
        _ if is_closed => Some(start("Only reads until it asks")),
        Some(_) if reviewer.is_some() => Some(start("Asks to leave its sandbox")),
        // That depends on its version and the provider.
        Some(_) => Some(start("Asks to leave its sandbox. Since version 0.180, a model may answer in your place.")),
        None => Some(start("As usual. Since version 0.180, a model may decide what can leave its sandbox.")),
    };
    let mut rules = Vec::new();
    for (folder, is_general) in project.iter().map(|folder| (folder, false)).chain([(&own_folder, true)]) {
        let files = place.files.list(&join(folder, "rules")).unwrap_or_default().into_iter();
        for file in files.filter(|file| file.name().ends_with(".rules")).take(MOST_FILES) {
            let text = place.text(&file.path).unwrap_or_default();
            let source = Source { settings: Value::Null, path: file.path, is_general };
            rules.extend(prefix_rules(&text, &source));
        }
    }
    AgentRights { agent: "Codex", start, rules, notes }
}

/// Reads `prefix_rule(pattern = ["git", ["push", "fetch"]], decision = "prompt")`.
fn prefix_rules(text: &str, source: &Source) -> Vec<Rule> {
    static RULE: LazyLock<Regex> = LazyLock::new(|| {
        let pattern = r#"(?m)^\s*prefix_rule\(((?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|#[^\n]*|[^"'#)])*)\)"#;
        Regex::new(pattern).expect("the built-in pattern is valid")
    });
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        let pattern = r#"\bpattern\s*=\s*\[((?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|\[[^\]]*\]|[^"'\[\]])*)\]"#;
        Regex::new(pattern).expect("the built-in pattern is valid")
    });
    static WORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(\[[^\]]*\])|"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'"#).expect("the built-in pattern is valid")
    });
    static DECISION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\bdecision\s*=\s*["'](\w+)["']"#).expect("the built-in pattern is valid"));
    // Any of the words in brackets fits.
    let words = |text: &str| -> Vec<Vec<String>> {
        let words = WORD.captures_iter(text).map(|word| match word.get(1) {
            Some(choice) => {
                let choice = choice.as_str().trim_matches(['[', ']']).split(',');
                choice.map(|word| word.trim().trim_matches(['"', '\'']).into()).collect()
            }
            None => vec![word.get(2).or(word.get(3)).map_or("", |word| word.as_str()).into()],
        });
        words.collect()
    };
    let rules = RULE.captures_iter(text).take(MOST_RULES + 1).filter_map(|rule| {
        let words = words(&PATTERN.captures(&rule[1])?[1]);
        let decision = match DECISION.captures(&rule[1]).as_ref().map(|decision| &decision[1]) {
            None | Some("allow") => Decision::Allowed,
            Some("forbidden") => Decision::Forbidden,
            Some(_) => Decision::Asked,
        };
        let shown = words.iter().map(|choice| choice.join("|")).collect::<Vec<_>>().join(" ");
        let mut commands = vec![String::new()];
        for choice in words.iter().take(MOST_WORDS) {
            let longer = commands.iter().flat_map(|command| choice.iter().map(move |word| format!("{command} {word}")));
            commands = longer.take(MOST_CHOICES).collect();
        }
        let risk = commands.iter().find_map(|command| risk(command, true)).filter(|_| decision == Decision::Allowed);
        let line = text[..rule.get(1)?.start()].matches('\n').count() + 1;
        let rule = source.rule(decision, &shown);
        // Its words are apart in the file.
        let secret = rule.secret.map(|secret| Secret::at(secret.shown, line));
        Some(Rule { risk, secret, ..rule })
    });
    rules.collect()
}

/// <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference>
fn copilot(place: &Place) -> AgentRights {
    let mut notes = Vec::new();
    let own = place.in_home(COPILOT);
    let settings = Source::read(place, join(&own, "settings.json"), true, &mut notes);
    let start = match settings.settings["defaultPermissionMode"].as_str() {
        Some("manual") => Some(ASKS),
        Some("assisted") => Some(REVIEWS),
        Some("allow-all") if settings.settings["permissions"]["disableBypassPermissionsMode"].is_null() => {
            Some(EVERYTHING)
        }
        _ => None,
    };
    let saved = Source::read(place, join(&own, "permissions-config.json"), false, &mut notes);
    // Worktrees share what is allowed in the main one.
    let top = place.project_folders().first().map(|folder| place.main_worktree(folder).unwrap_or(folder.clone()));
    let location = top.map(|folder| &saved.settings["locations"][folder]);
    let approvals = location.and_then(|location| location["tool_approvals"].as_array()).into_iter().flatten();
    let mut rules = Vec::new();
    for approval in approvals.take(MOST_RULES + 1) {
        let text = |name: &str| approval[name].as_str().unwrap_or("*");
        let kind = text("kind");
        if kind == "commands" {
            let commands = approval["commandIdentifiers"].as_array().into_iter().flatten().filter_map(Value::as_str);
            rules.extend(commands.take(MOST_RULES + 1).map(|pattern| {
                let command = pattern.strip_suffix(":*");
                saved.command(Decision::Allowed, pattern, command.unwrap_or(pattern), command.is_some())
            }));
            continue;
        }
        let text = match kind {
            "mcp" => format!("{}({})", text("serverName"), text("toolName")),
            "mcp-sampling" => format!("{kind} {}", text("serverName")),
            "custom-tool" => format!("{kind} {}", text("toolName")),
            "extension-permission-access" => format!("{kind} {}", text("extensionName")),
            _ => kind.into(),
        };
        rules.push(saved.rule(Decision::Allowed, &text));
    }
    let folders = location.and_then(|location| location["allowed_directories"].as_array()).into_iter().flatten();
    let folders = folders.filter_map(Value::as_str).take(MOST_RULES);
    rules.extend(folders.map(|folder| saved.rule(Decision::Allowed, &format!("files in {folder}"))));
    for (name, decision) in [("allowedUrls", Decision::Allowed), ("deniedUrls", Decision::Forbidden)] {
        rules.extend(settings.listed(decision, &settings.settings[name]));
    }
    AgentRights { agent: "Copilot CLI", start, rules, notes }
}

/// <https://github.com/google-gemini/gemini-cli/blob/main/docs/reference/policy-engine.md>
fn gemini(place: &Place) -> AgentRights {
    let mut notes = Vec::new();
    let paths = place.folder_and_own(".gemini").into_iter();
    let sources: Vec<_> = paths.map(|(path, is_general)| Source::read(place, path, is_general, &mut notes)).collect();
    let start = match first_text(&sources, |settings| &settings["general"]["defaultApprovalMode"]) {
        Some("default") => Some(ASKS),
        Some("auto_edit") => Some(EDITS),
        Some("plan") => Some(PLANS),
        _ => None,
    };
    let mut rules = tool_lists(&sources);
    // Those of a project have no effect yet.
    let files = place.files.list(&place.in_home(".gemini/policies")).unwrap_or_default().into_iter();
    for file in files.filter(|file| file.name().ends_with(".toml")).take(MOST_FILES) {
        let source = Source::read(place, file.path, true, &mut notes);
        let policies = source.settings["rule"].as_array().into_iter().flatten().take(MOST_RULES + 1);
        rules.extend(policies.flat_map(|policy| gemini_policy(policy, &source)));
    }
    AgentRights { agent: "Gemini CLI", start, rules, notes }
}

fn gemini_policy(policy: &Value, source: &Source) -> Vec<Rule> {
    let decision = match policy["decision"].as_str() {
        Some("allow") => Decision::Allowed,
        Some("deny") => Decision::Forbidden,
        Some("ask_user") => Decision::Asked,
        _ => return Vec::new(),
    };
    let texts = |value: &Value| -> Vec<String> {
        let several = value.as_array().into_iter().flatten().filter_map(Value::as_str);
        value.as_str().into_iter().chain(several).map(String::from).collect()
    };
    let prefixes = texts(&policy["commandPrefix"]);
    if !prefixes.is_empty() {
        return prefixes.iter().map(|prefix| source.command(decision, prefix, prefix, true)).collect();
    }
    let limits = ["commandRegex", "argsPattern"].iter().find_map(|name| policy[name].as_str());
    let server = policy["mcpName"].as_str().map(|name| format!("{name} ")).unwrap_or_default();
    let tools = texts(&policy["toolName"]);
    let tools = if tools.is_empty() { vec!["*".into()] } else { tools };
    let rules = tools.iter().map(|tool| match limits {
        Some(limits) if tool == "run_shell_command" => {
            let text = format!("{tool} {limits}");
            match beginning(limits) {
                Some(command) => source.command(decision, &text, &command, true),
                None => source.rule(decision, &text),
            }
        }
        Some(limits) => source.rule(decision, &format!("{server}{tool} {limits}")),
        None if tool == "run_shell_command" => source.command(decision, tool, "", true),
        None => source.rule(decision, &format!("{server}{tool}")),
    });
    rules.collect()
}

/// The plain words that a pattern for commands begins with. `None` if it begins with something that has to be worked out.
fn beginning(pattern: &str) -> Option<String> {
    static SPACE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\\[sb][+*]?").expect("the built-in pattern is valid"));
    let pattern = pattern.trim_start_matches('^').trim_start_matches(r#""command":""#);
    let pattern = SPACE.replace_all(pattern, " ").replace('?', "");
    let end = pattern.find(['.', '*', '+', '(', '[', '{', '|', '$', '\\', '"']).unwrap_or(pattern.len());
    let (words, rest) = pattern.split_at(end);
    let is_known = !words.trim().is_empty() || rest.is_empty() || rest.starts_with(".*") || rest.starts_with(".+");
    is_known.then(|| words.into())
}

/// The older lists of Gemini CLI, which Qwen Code still understands.
fn tool_lists(sources: &[Source]) -> Vec<Rule> {
    let lists = [("allowed", Decision::Allowed), ("exclude", Decision::Forbidden)];
    let rules = sources
        .iter()
        .flat_map(|source| lists.map(|(name, decision)| source.listed(decision, &source.settings["tools"][name])));
    rules.flatten().collect()
}

/// <https://opencode.ai/docs/permissions/>
fn opencode(place: &Place) -> AgentRights {
    let mut notes = Vec::new();
    let mut rules = Vec::new();
    let mut has_general = false;
    let general = place.in_home(super::place::OPENCODE);
    for path in place.opencode_settings().into_iter().rev() {
        let is_in_project = place.project_folders().iter().any(|folder| path.starts_with(&join(folder, "")));
        let is_general = path.starts_with(&join(&general, "")) || !is_in_project;
        let source = Source::read(place, path, is_general, &mut notes);
        // The older way has an action for each tool, or one for each pattern of it.
        let entries = match &source.settings["permission"] {
            Value::String(effect) => vec![("*".to_string(), "*".to_string(), effect.clone())],
            Value::Object(tools) => tools.iter().flat_map(|(tool, effect)| older_entries(tool, effect)).collect(),
            _ => Vec::new(),
        };
        let newer = source.settings["permissions"].as_array().into_iter().flatten().filter_map(|entry| {
            let text = |name: &str| entry[name].as_str().map(String::from);
            Some((text("action")?, text("resource").unwrap_or_else(|| "*".into()), text("effect")?))
        });
        for (tool, pattern, effect) in entries.into_iter().chain(newer).take(MOST_RULES + 1) {
            let decision = match effect.as_str() {
                "allow" => Decision::Allowed,
                "ask" => Decision::Asked,
                "deny" => Decision::Forbidden,
                _ => continue,
            };
            has_general |= tool == "*" && pattern == "*";
            let text = if pattern == "*" { tool.clone() } else { format!("{tool} {pattern}") };
            rules.push(match tool.as_str() {
                "bash" | "shell" | "*" => {
                    let (command, is_open) = opened(&pattern);
                    source.command(decision, &text, command, is_open)
                }
                _ => source.rule(decision, &text),
            });
        }
    }
    // It is the only one that asks for hardly anything unless it is told to.
    let start = (!has_general).then_some(start("Does what isn’t listed without asking"));
    AgentRights { agent: "OpenCode", start, rules, notes }
}

fn older_entries(tool: &str, effect: &Value) -> Vec<(String, String, String)> {
    let entry = |pattern: &str, effect: &str| (tool.to_string(), pattern.to_string(), effect.to_string());
    match effect {
        Value::String(effect) => vec![entry("*", effect)],
        Value::Object(patterns) => {
            patterns.iter().filter_map(|(pattern, effect)| Some(entry(pattern, effect.as_str()?))).collect()
        }
        _ => Vec::new(),
    }
}

/// <https://qwenlm.github.io/qwen-code-docs/en/users/features/approval-mode/>
fn qwen(place: &Place) -> AgentRights {
    let mut notes = Vec::new();
    let paths = place.folder_and_own(".qwen").into_iter();
    let sources: Vec<_> = paths.map(|(path, is_general)| Source::read(place, path, is_general, &mut notes)).collect();
    let start = match first_text(&sources, |settings| &settings["tools"]["approvalMode"]) {
        Some("default") => Some(ASKS),
        Some("auto-edit") => Some(EDITS),
        Some("plan") => Some(PLANS),
        Some("auto") => Some(REVIEWS),
        Some("yolo") => Some(EVERYTHING),
        _ => None,
    };
    let rules = permissions(&sources).into_iter().chain(tool_lists(&sources)).collect();
    AgentRights { agent: "Qwen Code", start, rules, notes }
}
