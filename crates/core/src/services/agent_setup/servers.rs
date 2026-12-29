use std::collections::BTreeSet;
use std::sync::LazyLock;

use glob::Pattern;
use regex::Regex;
use serde_json::{Value, json};

use super::exposed::{self, Secret};
use super::place::Place;
use crate::models::file_item::join;
use crate::services::kubectl::Environment;
use crate::services::pattern::built_in;
use crate::services::plain_text::is_hidden;
use crate::services::shell_integration::quoted;
use crate::services::{FileService, secrets};

/// Matching takes more memory with each star, so that a long pattern could end the app.
pub(super) const LONGEST_PATTERN: usize = 256;
/// Nobody has this many, but a file can be made to.
const MOST_SERVERS: usize = 200;
const CLAUDE: &str = "Claude Code";
const CODEX: &str = "Codex";
const COPILOT: &str = "Copilot CLI";
const GEMINI: &str = "Gemini CLI";
const OPENCODE: &str = "OpenCode";
const QWEN: &str = "Qwen Code";

/// The MCP servers that a coding agent has in a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentServers {
    pub agent: &'static str,
    /// By name.
    pub servers: Vec<ToolServer>,
    /// What can’t be told, or what the user may not expect.
    pub notes: Vec<String>,
}

/// A program or an address that gives an agent more tools. What may be secret about it is left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolServer {
    pub name: String,
    /// The file it is set up in.
    pub path: String,
    pub is_for_everything: bool,
    /// Why the agent doesn’t use it, if so.
    pub off: Option<&'static str>,
    kind: Kind,
    /// The variables it is given. Their values are often secret.
    variables: Vec<String>,
    has_headers: bool,
    pub secret: Option<Secret>,
    /// For the agents that don’t have it: the agent and the command that sets it up there.
    pub offers: Vec<(&'static str, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Program(Vec<String>),
    Address { url: String, is_old: bool },
}

impl ToolServer {
    /// What it runs or where it is, without what may be secret.
    pub fn summary(&self) -> String {
        clean(&secrets::hide_in_command(&without_secrets(self.words()).join(" ")))
    }

    /// The name without characters that would change how it looks.
    pub fn shown_name(&self) -> String {
        clean(&self.name)
    }

    fn words(&self) -> &[String] {
        match &self.kind {
            Kind::Program(words) => words,
            Kind::Address { url, .. } => std::slice::from_ref(url),
        }
    }

    /// An entry as all agents have it, apart from a few names.
    fn read(name: &str, entry: &Value, path: &str, is_for_everything: bool) -> Option<Self> {
        let text = |name: &str| entry[name].as_str().map(String::from);
        let kind = match (text("command"), text("httpUrl"), text("url")) {
            (Some(command), ..) => {
                let arguments = entry["args"].as_array().into_iter().flatten();
                let arguments =
                    arguments.map(|argument| argument.as_str().map_or_else(|| argument.to_string(), Into::into));
                Kind::Program(std::iter::once(command).chain(arguments).collect())
            }
            (None, Some(url), _) => Kind::Address { url, is_old: false },
            (None, None, Some(url)) => Kind::Address { url, is_old: entry["type"] == "sse" },
            _ => return None,
        };
        let is_set = |name: &str| entry.get(name).is_some_and(|value| !value.is_null());
        let has_headers = ["headers", "headersHelper", "http_headers", "env_http_headers", "bearer_token_env_var"];
        let variables = entry["env"].as_object().into_iter().flatten().map(|(name, _)| name.clone());
        let mut server = Self {
            name: name.into(),
            path: path.into(),
            is_for_everything,
            off: None,
            kind,
            variables: variables.collect(),
            has_headers: has_headers.into_iter().any(is_set),
            secret: None,
            offers: Vec::new(),
        };
        server.secret = server.find_secret(entry);
        Some(server)
    }

    /// The first password or key that is in the entry itself, instead of the name of a variable.
    fn find_secret(&self, entry: &Value) -> Option<Secret> {
        let name = self.shown_name();
        let texts = |names: &[&str]| -> Vec<(String, String)> {
            let tables = names.iter().filter_map(|name| entry[name].as_object()).flatten();
            tables.filter_map(|(name, value)| Some((name.clone(), value.as_str()?.into()))).collect()
        };
        let is_variable = |(name, value): &(String, String)| secrets::is_in_command(&format!("{name}={value}"));
        let is_header = |(name, value): &(String, String)| secrets::is_in_command(&format!(" -H {name}: {value}"));
        let variable = texts(&["env"]).into_iter().find(is_variable);
        let given = variable.or_else(|| texts(&["headers", "http_headers"]).into_iter().find(is_header));
        if let Some((given, value)) = given {
            return Some(Secret::new(format!("{name}: {} {HIDDEN}", clean(&given)), &value));
        }
        let words = self.words();
        let helper = entry["headersHelper"].as_str().filter(|helper| secrets::is_in_command(helper));
        if let Some(helper) = helper {
            return Some(Secret::new(format!("{name}: {}", clean(&secrets::hide_in_command(helper))), helper));
        }
        // The word that holds it is the best place to go to, if it can be told alone.
        let place = words.iter().find(|word| secrets::is_in_command(word)).or(words.first())?;
        secrets::is_in_command(&words.join(" ")).then(|| Secret::new(format!("{name}: {}", self.summary()), place))
    }

    /// The command that sets it up for another agent, unless that would show something secret or can’t work there.
    fn offer(&self, agent: &str) -> Option<String> {
        let is_name = |name: &str| {
            !name.starts_with('-')
                && !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
        };
        // The agents fill in variables in different ways.
        let is_plain =
            |text: &String| !text.contains(['$', '%', '{']) && !text.chars().any(|c| is_hidden(c) || c.is_control());
        let words = self.words();
        if self.has_headers
            || without_secrets(words) != words
            // Some can only be told from the words before.
            || secrets::hide_in_command(&words.join(" ")) != words.join(" ")
            || !is_name(&self.name)
            || !self.variables.iter().all(|name| is_name(name) && !name.contains('-'))
            || !words.iter().all(is_plain)
            // This is a script, and not everything secret in one can be told.
            || words.iter().any(|word| word.contains(char::is_whitespace))
        {
            return None;
        }
        let (name, words) = (&self.name, words.iter().map(|word| shell_word(word)).collect::<Vec<_>>());
        let scope = if self.is_for_everything { "user" } else { "project" };
        let general = if self.is_for_everything { "--global " } else { "" };
        // The shell fills in the values, so that they are never at the prompt.
        let variables = |option: &str, quote: char| {
            let variables = self.variables.iter().map(|name| format!("{option} {name}={quote}${name}{quote} "));
            variables.collect::<String>()
        };
        Some(match (&self.kind, agent) {
            (Kind::Program(_), CLAUDE) => {
                // It fills them in itself. The settings of a project are shared, so the values must not be in them.
                let variables = self.variables.iter().map(|name| format!("--env '{name}=${{{name}}}' "));
                let variables = variables.collect::<String>();
                format!("claude mcp add {variables}--scope {scope} {name} -- {}", words.join(" "))
            }
            (Kind::Program(_), CODEX) => {
                format!("codex mcp add {}{name} -- {}", variables("--env", '"'), words.join(" "))
            }
            // It has a command only for those that are for everything.
            (_, COPILOT) if !self.is_for_everything => return None,
            (Kind::Program(_), COPILOT) => {
                // It fills them in itself, each time it starts.
                format!("copilot mcp add {}{name} -- {}", variables("--env", '\''), words.join(" "))
            }
            (Kind::Address { is_old, .. }, COPILOT) => {
                let transport = if *is_old { "sse" } else { "http" };
                format!("copilot mcp add --transport {transport} {name} {}", words[0])
            }
            (Kind::Program(_), OPENCODE) => {
                let variables = self.variables.iter().map(|name| format!("--env '{name}={{env:{name}}}' "));
                format!("opencode mcp add {name} {general}{}-- {}", variables.collect::<String>(), words.join(" "))
            }
            (Kind::Program(_), _) => {
                let (program, arguments) = words.split_first()?;
                let arguments =
                    if arguments.is_empty() { String::new() } else { format!(" -- {}", arguments.join(" ")) };
                // It fills them in itself, each time it starts.
                let agent = if agent == QWEN { "qwen" } else { "gemini" };
                format!("{agent} mcp add {}--scope {scope} {name} {program}{arguments}", variables("--env", '\''))
            }
            (Kind::Address { is_old: true, .. }, CODEX | OPENCODE) => return None,
            (Kind::Address { .. }, OPENCODE) => format!("opencode mcp add {name} {general}--url {}", words[0]),
            (Kind::Address { .. }, CODEX) => format!("codex mcp add {name} --url {}", words[0]),
            (Kind::Address { is_old, .. }, agent) => {
                let program = match agent {
                    CLAUDE => "claude",
                    QWEN => "qwen",
                    _ => "gemini",
                };
                let transport = if *is_old { "sse" } else { "http" };
                format!("{program} mcp add --transport {transport} --scope {scope} {name} {}", words[0])
            }
        })
    }
}

/// What stands for something secret.
const HIDDEN: &str = "[hidden]";

fn clean(text: &str) -> String {
    text.chars().map(|c| if is_hidden(c) || c.is_control() { '�' } else { c }).collect()
}

/// Hides rather too much than too little, because nobody misses it here.
fn without_secrets(words: &[String]) -> Vec<String> {
    let mut is_value = false;
    let mut may_be_port = false;
    let hidden = words.iter().map(|word| {
        let names_secret = SECRET_NAME.is_match(word);
        let was_value = std::mem::replace(&mut is_value, false);
        let is_port = std::mem::replace(&mut may_be_port, word == "-p") && is_port(word);
        match word.split_once('=') {
            _ if was_value && !word.starts_with("--") && !is_port => HIDDEN.into(),
            None if word == "-p" => {
                is_value = true;
                word.clone()
            }
            _ if word.contains("://") => secrets::hide_in_command(&without_secret_parts(word)),
            Some((name, _)) if SECRET_NAME.is_match(name) => format!("{name}={HIDDEN}"),
            None if word.starts_with('-') && names_secret => {
                is_value = true;
                word.clone()
            }
            _ if looks_random(word) => HIDDEN.into(),
            // As in `Authorization: Bearer …`.
            _ if names_secret && word.contains(':') => HIDDEN.into(),
            _ => secrets::hide_in_command(word),
        }
    });
    hidden.collect()
}

static SECRET_NAME: LazyLock<Regex> = LazyLock::new(|| {
    let names = r"(?i)key|token|secret|pass|pwd|\bpw|auth|header|cred|bearer|cookie|session|signature";
    built_in(names)
});

/// Whether this is a port, or several as Docker takes them.
fn is_port(word: &str) -> bool {
    let word = word.trim_end_matches("/tcp").trim_end_matches("/udp");
    word.contains(|c: char| c.is_ascii_digit())
        && word.chars().all(|c| c.is_ascii_digit() || ".:".contains(c))
        && word.len() <= 5
        || word.split(':').count() > 1 && word.chars().all(|c| c.is_ascii_digit() || ".:".contains(c))
}

/// An address, with what comes before it in the same word, without passwords and keys.
fn without_secret_parts(word: &str) -> String {
    let Some((before, rest)) = word.split_once("://") else { return word.into() };
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    let (place, query) = rest.split_at(end);
    let (host, path) = place.split_at(place.find('/').unwrap_or(place.len()));
    let host = host.rsplit_once('@').map_or(host.to_string(), |(_, host)| format!("{HIDDEN}@{host}"));
    let path = path.split('/').map(|part| if looks_random(part) { HIDDEN } else { part }).collect::<Vec<_>>();
    format!("{before}://{host}{}{}", path.join("/"), if query.is_empty() { "" } else { "?[hidden]" })
}

/// Whether a word is long and mixes letters and digits, as keys do and names rarely.
fn looks_random(word: &str) -> bool {
    let is_part = |c: char| c.is_ascii_alphanumeric() || "-_.=+".contains(c);
    let digits = word.chars().filter(char::is_ascii_digit).count();
    let letters = word.chars().filter(char::is_ascii_alphabetic).count();
    word.len() >= 16 && word.chars().all(is_part) && digits >= 3 && letters >= 3
}

fn shell_word(word: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "@/._-:,".contains(c);
    if !word.is_empty() && word.chars().all(is_plain) { word.into() } else { quoted(word) }
}

/// Finds the MCP servers that the agents have in a folder. Blocks until done.
pub fn find(files: &dyn FileService, folder: &str, environment: &Environment) -> Vec<AgentServers> {
    let place = Place::new(files, folder, environment);
    let mut found =
        vec![claude(&place), codex(&place), copilot(&place), gemini(&place), opencode(&place), qwen(&place)];
    let names: Vec<(_, BTreeSet<_>)> = found
        .iter()
        .map(|agent| (agent.agent, agent.servers.iter().map(|server| server.name.clone()).collect()))
        .collect();
    for agent in &mut found {
        agent.servers.sort_by(|one, other| one.name.cmp(&other.name));
        for server in &mut agent.servers {
            let others = names.iter().filter(|(_, names)| !names.contains(&server.name));
            server.offers = others.filter_map(|(other, _)| Some((*other, server.offer(other)?))).collect();
        }
    }
    let servers = found.iter_mut().flat_map(|agent| &mut agent.servers);
    exposed::locate(&place, servers.filter_map(|server| Some((&*server.path, server.secret.as_mut()?))));
    found
}

/// Collects servers from the file that counts most to the one that counts least.
struct Finder<'a> {
    place: &'a Place<'a>,
    found: AgentServers,
}

impl<'a> Finder<'a> {
    fn new(agent: &'static str, place: &'a Place<'a>) -> Self {
        Self { place, found: AgentServers { agent, servers: Vec::new(), notes: Vec::new() } }
    }

    fn settings(&mut self, path: &str) -> Value {
        self.place.settings(path, &mut self.found.notes)
    }

    fn add(
        &mut self,
        servers: &Value,
        path: &str,
        is_general: bool,
        off: impl Fn(&str, &Value) -> Option<&'static str>,
    ) {
        for (name, entry) in servers.as_object().into_iter().flatten() {
            if self.found.servers.len() == MOST_SERVERS {
                let note = "There are more than are shown here.".to_string();
                if !self.found.notes.contains(&note) {
                    self.found.notes.push(note);
                }
                return;
            }
            let is_known = self.found.servers.iter().any(|known| known.name == *name);
            if let Some(server) = ToolServer::read(name, entry, path, is_general).filter(|_| !is_known) {
                self.found.servers.push(ToolServer { off: off(name, entry), ..server });
            }
        }
    }
}

fn lists(names: &Value, name: &str) -> bool {
    names.as_array().is_some_and(|names| names.iter().any(|other| other == name))
}

/// <https://code.claude.com/docs/en/mcp>
fn claude(place: &Place) -> AgentServers {
    let mut finder = Finder::new(CLAUDE, place);
    let own_path = place.claude_state();
    let own = finder.settings(&own_path);
    let folders: Vec<_> = place.project_folders().iter().rev().cloned().collect();
    let projects: Vec<&Value> = folders.iter().map(|folder| &own["projects"][folder]).collect();
    let is_off =
        |name: &str| projects.iter().any(|project| lists(&project["disabledMcpServers"], name)).then_some("Off");
    for project in &projects {
        finder.add(&project["mcpServers"], &own_path, false, |name, _| is_off(name));
    }
    let settings: Vec<_> = folders
        .iter()
        .flat_map(|folder| [".claude/settings.local.json", ".claude/settings.json"].map(|name| join(folder, name)))
        .chain([join(&place.claude, "settings.json")])
        .map(|path| finder.settings(&path))
        .collect();
    let is_refused = |name: &str| {
        let all = || projects.iter().copied().chain(&settings);
        if all().any(|settings| lists(&settings["disabledMcpjsonServers"], name)) {
            return Some("Refused");
        }
        let is_approved = all().any(|settings| {
            settings["enableAllProjectMcpServers"] == true || lists(&settings["enabledMcpjsonServers"], name)
        });
        (!is_approved).then_some("Not approved yet")
    };
    for folder in &folders {
        let path = join(folder, ".mcp.json");
        let shared = finder.settings(&path);
        finder.add(&shared["mcpServers"], &path, false, |name, _| is_off(name).or(is_refused(name)));
    }
    finder.add(&own["mcpServers"], &own_path, true, |name, _| is_off(name));
    finder.found
}

/// <https://developers.openai.com/codex/mcp>
fn codex(place: &Place) -> AgentServers {
    let mut finder = Finder::new(CODEX, place);
    let own_path = join(&place.codex, "config.toml");
    let own = finder.settings(&own_path);
    let is_off = |entry: &Value| (entry["enabled"] == false).then_some("Off");
    let folders = place.project_folders();
    let is_trusted = folders.iter().any(|folder| own["projects"][folder]["trust_level"] == "trusted");
    for folder in folders.iter().rev() {
        let path = join(folder, ".codex/config.toml");
        if path != own_path {
            let settings = finder.settings(&path);
            let untrusted = (!is_trusted).then_some("Project not trusted");
            finder.add(&settings["mcp_servers"], &path, false, |_, entry| untrusted.or(is_off(entry)));
        }
    }
    finder.add(&own["mcp_servers"], &own_path, true, |_, entry| is_off(entry));
    finder.found
}

/// <https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers>
fn copilot(place: &Place) -> AgentServers {
    let mut finder = Finder::new(COPILOT, place);
    let names = [".github/copilot/settings.local.json", ".github/copilot/settings.json"];
    let mut paths: Vec<_> = place.ends().iter().flat_map(|folder| names.map(|name| join(folder, name))).collect();
    paths.push(place.in_home(&format!("{}/settings.json", super::place::COPILOT)));
    let settings: Vec<_> = paths.iter().map(|path| finder.settings(path)).collect();
    let is_off =
        |name: &str| settings.iter().any(|settings| lists(&settings["disabledMcpServers"], name)).then_some("Off");
    for folder in place.project_folders().iter().rev() {
        for path in [".mcp.json", ".github/mcp.json"].map(|name| join(folder, name)) {
            let settings = finder.settings(&path);
            // The names may also be at the top.
            finder.add(settings.get("mcpServers").unwrap_or(&settings), &path, false, |name, _| is_off(name));
        }
    }
    let own_path = place.in_home(&format!("{}/mcp-config.json", super::place::COPILOT));
    let own = finder.settings(&own_path);
    finder.add(&own["mcpServers"], &own_path, true, |name, _| is_off(name));
    if !finder.found.servers.is_empty() {
        finder.found.notes.push("Whether one was turned off with copilot mcp disable can’t be told here.".into());
    }
    finder.found
}

/// <https://github.com/google-gemini/gemini-cli/blob/main/docs/tools/mcp-server.md>
fn gemini(place: &Place) -> AgentServers {
    let mut finder = Finder::new(GEMINI, place);
    let settings = folder_and_own(&mut finder, ".gemini");
    let switches = finder.settings(&place.in_home(".gemini/mcp-server-enablement.json"));
    let is_off = |name: &str| {
        let is_switched_off = switches[name.to_lowercase()]["enabled"] == false;
        (is_switched_off || is_left_out(&settings, name)).then_some("Off")
    };
    for (settings, path, is_general) in &settings {
        finder.add(&settings["mcpServers"], path, *is_general, |name, _| is_off(name));
    }
    finder.found
}

fn folder_and_own(finder: &mut Finder, own: &str) -> Vec<(Value, String, bool)> {
    let paths = finder.place.folder_and_own(own).into_iter();
    paths.map(|(path, is_general)| (finder.settings(&path), path, is_general)).collect()
}

/// Whether these settings name a server as one not to use, or name others only. Some agents allow patterns there.
fn is_left_out(settings: &[(Value, String, bool)], name: &str) -> bool {
    let names = |names: &Value| {
        let is_short = |text: &str| text.len() <= LONGEST_PATTERN;
        let fits = |pattern: &str| {
            let is_pattern = is_short(pattern) && is_short(name);
            pattern == name || is_pattern && Pattern::new(pattern).is_ok_and(|pattern| pattern.matches(name))
        };
        names.as_array().is_some_and(|names| names.iter().filter_map(Value::as_str).any(fits))
    };
    let allowed = settings.iter().map(|(settings, ..)| &settings["mcp"]["allowed"]).find(|allowed| allowed.is_array());
    settings.iter().any(|(settings, ..)| names(&settings["mcp"]["excluded"])) || allowed.is_some_and(|all| !names(all))
}

/// <https://qwenlm.github.io/qwen-code-docs/en/users/features/mcp/>
fn qwen(place: &Place) -> AgentServers {
    let mut finder = Finder::new(QWEN, place);
    let mut settings = folder_and_own(&mut finder, ".qwen");
    for (settings, ..) in &mut settings {
        // Here, only `httpUrl` is an address of the newer kind.
        for (_, entry) in settings.get_mut("mcpServers").and_then(Value::as_object_mut).into_iter().flatten() {
            if entry["url"].is_string() && entry["type"].is_null() {
                entry["type"] = "sse".into();
            }
        }
    }
    let answers = finder.settings(&place.in_home(".qwen/mcpApprovals.json"));
    let roots: Vec<_> = place.project_folders().iter().rev().map(|folder| &answers[folder]).collect();
    // What comes with a project is only used once the user has agreed.
    let is_waiting = |name: &str| match roots.iter().find_map(|answers| answers[name]["status"].as_str()) {
        Some("approved") => None,
        Some(_) => Some("Refused"),
        None => Some("Not approved yet"),
    };
    let is_off = |name: &str| is_left_out(&settings, name).then_some("Off");
    for (settings, path, is_general) in &settings {
        let waits = |name: &str| if *is_general { None } else { is_waiting(name) };
        finder.add(&settings["mcpServers"], path, *is_general, |name, _| is_off(name).or(waits(name)));
        if !is_general && let Some(folder) = place.folders.last() {
            let path = join(folder, ".mcp.json");
            let shared = finder.settings(&path);
            finder.add(&shared["mcpServers"], &path, false, |name, _| is_off(name).or(waits(name)));
        }
    }
    finder.found
}

/// <https://opencode.ai/docs/mcp-servers/>
fn opencode(place: &Place) -> AgentServers {
    let mut finder = Finder::new(OPENCODE, place);
    let general = place.in_home(&format!("{}/", super::place::OPENCODE));
    for path in place.opencode_settings().into_iter().rev() {
        let settings = finder.settings(&path);
        // Before version 2, they were one step further up.
        let servers = match &settings["mcp"]["servers"] {
            Value::Null => &settings["mcp"],
            servers => servers,
        };
        let is_general = path.starts_with(&general) || !place.folders.iter().any(|folder| path.starts_with(folder));
        let is_off = |entry: &Value| (entry["disabled"] == true || entry["enabled"] == false).then_some("Off");
        let servers = servers.as_object().into_iter().flatten().map(|(name, entry)| (name.clone(), usual(entry)));
        finder.add(&servers.collect(), &path, is_general, |_, entry| is_off(entry));
    }
    finder.found
}

/// An entry of OpenCode as the other agents have it.
fn usual(entry: &Value) -> Value {
    let command = entry["command"].as_array().and_then(|words| words.split_first());
    let mut usual = json!({ "url": entry["url"], "headers": entry["headers"], "env": entry["environment"],
        "disabled": entry["disabled"], "enabled": entry["enabled"] });
    if let Some((program, arguments)) = command {
        usual["command"] = program.clone();
        usual["args"] = arguments.into();
    }
    usual
}
