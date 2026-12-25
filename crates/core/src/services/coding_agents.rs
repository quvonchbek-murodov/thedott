use crate::models::file_item::file_name;
use crate::services::ProgramState;
use crate::services::agent_sessions::{gemini_state, qwen_state, qwen_task};
use crate::services::shell_integration::quoted;

/// A coding agent that runs in a terminal.
pub struct CodingAgent {
    pub name: &'static str,
    pub command: &'static str,
    /// What goes before the first request on the command line, or `None` if the agent takes none there.
    request_option: Option<&'static str>,
    /// Continues the last conversation in the folder.
    pub resume_command: Option<&'static str>,
}

const fn agent(name: &'static str, command: &'static str, request_option: Option<&'static str>) -> CodingAgent {
    CodingAgent { name, command, request_option, resume_command: None }
}

const fn resumable(agent: CodingAgent, resume_command: &'static str) -> CodingAgent {
    CodingAgent { resume_command: Some(resume_command), ..agent }
}

// From the help and the source of each agent, as of December 2026.
pub const AGENTS: [CodingAgent; 13] = [
    resumable(agent("Claude Code", "claude", Some("")), "claude --continue"),
    resumable(agent("Codex", "codex", Some("")), "codex resume --last"),
    resumable(agent("Gemini CLI", "gemini", Some("-i ")), "gemini --resume"),
    resumable(agent("OpenCode", "opencode", Some("--prompt ")), "opencode --continue"),
    resumable(agent("Aider", "aider", None), "aider --restore-chat-history"),
    agent("Amp", "amp", None),
    resumable(agent("Copilot CLI", "copilot", Some("-i ")), "copilot --continue"),
    // Its `--prompt` replaces a built-in prompt.
    resumable(agent("Crush", "crush", None), "crush --continue"),
    agent("Cursor CLI", "cursor-agent", None),
    resumable(agent("Goose", "goose", Some("run -s -t ")), "goose session --resume"),
    resumable(agent("Grok Build", "grok", None), "grok --continue"),
    resumable(agent("Pi", "pi", Some("")), "pi --continue"),
    resumable(agent("Qwen Code", "qwen", Some("-i ")), "qwen --continue"),
];

/// With these, agents only change or show their settings.
const HOUSEKEEPING: [&str; 18] = [
    "mcp",
    "update",
    "upgrade",
    "install",
    "uninstall",
    "login",
    "logout",
    "auth",
    "config",
    "doctor",
    "plugin",
    "plugins",
    "extensions",
    "trust",
    "completion",
    "help",
    "--help",
    "--version",
];

/// The agent that a command starts, such as `FOO=1 claude --continue` or `npm install && claude`.
pub fn agent_in(command: &str) -> Option<&'static CodingAgent> {
    command.split("&&").flat_map(|part| part.split(';')).find_map(|command| {
        let mut words = command.split_whitespace().skip_while(|word| is_assignment(word));
        let program = file_name(words.next()?);
        let is_short = words.next().is_some_and(|word| HOUSEKEEPING.contains(&word));
        AGENTS.iter().find(|agent| agent.command == program && !is_short)
    })
}

/// A short name for each of several agents that get the same task, so that their branches can be told apart.
pub fn distinct_names(commands: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for command in commands {
        let name = agent_in(command).map_or("agent", |agent| agent.command);
        let same = (2..).map(|number| format!("{name}-{number}"));
        let free = std::iter::once(name.to_string()).chain(same).find(|name| !names.contains(name));
        names.extend(free);
    }
    names
}

/// What the agent that a command started is doing and its task, if it only tells that in the title of the window.
/// Only for agents whose titles are known from their source, because a guess would mislead.
/// `had_state` is whether anything has been known about it before.
pub fn state_in_title<'a>(command: &str, title: &'a str, had_state: bool) -> Option<(ProgramState, &'a str)> {
    match agent_in(command)?.command {
        "gemini" => gemini_state(title),
        "qwen" => qwen_state(title, had_state),
        _ => None,
    }
}

/// The part of the title that is about the task, for a title that doesn’t tell the state.
pub fn task_in_title<'a>(command: &str, title: &'a str) -> &'a str {
    match agent_in(command).map(|agent| agent.command) {
        // `packages/tui/src/app.tsx` in its source.
        Some("opencode") => title.strip_prefix("OC | ").unwrap_or(title),
        Some("qwen") => qwen_task(title),
        _ => title,
    }
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

/// Whether an agent started with this command can be given its first request.
pub fn takes_request(command: &str) -> bool {
    request_option(command).is_some()
}

fn request_option(command: &str) -> Option<&'static str> {
    let agent = agent_in(command)?;
    let option = agent.request_option?;
    let has_no_words = command.split_whitespace().last().is_some_and(|word| file_name(word) == agent.command);
    // One that begins with a subcommand has to come right after the program.
    (option.is_empty() || option.starts_with('-') || has_no_words).then_some(option)
}

/// The command that starts an agent with a first request.
pub fn start_command(command: &str, request: &str) -> String {
    match request_option(command).filter(|_| !request.is_empty()) {
        Some(option) => {
            // A request that begins with "-" would be read as an option, and in some agents one with "@" as a file.
            let request = request.trim_start_matches(['-', ' ']);
            let space = if request.starts_with('@') { " " } else { "" };
            format!("{command} {option}{}", quoted(&format!("{space}{request}")))
        }
        None => command.into(),
    }
}
