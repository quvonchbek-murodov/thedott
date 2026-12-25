use crate::models::file_item::file_name;
use crate::services::ProgramState;
use crate::services::agent_sessions::{gemini_state, qwen_state, qwen_task};
use crate::services::risky_commands::{all_commands, without_wrappers};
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

/// What the agents are called on npm, and the files in there that start them, also those of earlier versions.
const PACKAGES: [(&str, &str, &[&str]); 12] = [
    ("@anthropic-ai/claude-code", "claude", &["cli.js"]),
    ("@openai/codex", "codex", &["bin/codex.js"]),
    ("@google/gemini-cli", "gemini", &["bundle/gemini.js", "dist/index.js"]),
    ("opencode-ai", "opencode", &["bin/opencode"]),
    ("@sourcegraph/amp", "amp", &[]),
    ("@ampcode/cli", "amp", &[]),
    ("@github/copilot", "copilot", &["npm-loader.js", "index.js"]),
    ("@charmland/crush", "crush", &["run-crush.js"]),
    ("@xai-official/grok", "grok", &["bin/grok"]),
    ("@earendil-works/pi-coding-agent", "pi", &["dist/bundle/cli.js", "dist/cli.js"]),
    ("@mariozechner/pi-coding-agent", "pi", &["dist/cli.js"]),
    ("@qwen-code/qwen-code", "qwen", &["cli-entry.js", "cli.js"]),
];

/// This is asked often, and agents come before the long request that they are given.
const LONGEST_COMMAND: usize = 16 * 1024;

/// These run a command without anybody in front of it, or once for each of many things.
const UNATTENDED: [&str; 3] = ["xargs", "parallel", "watch"];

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

/// How a command starts an agent.
pub(super) struct Start {
    pub agent: &'static CodingAgent,
    /// The words up to the agent, such as `npx` and `@openai/codex`.
    launcher: Vec<String>,
    pub arguments: Vec<String>,
}

/// The agent that a command starts, such as `FOO=1 claude --continue` or `npm install && npx @openai/codex`.
pub fn agent_in(command: &str) -> Option<&'static CodingAgent> {
    start_in(command).map(|start| start.agent)
}

pub(super) fn start_in(command: &str) -> Option<Start> {
    // What follows is text for a program.
    let line = command[..command.floor_char_boundary(LONGEST_COMMAND)].split("<<").next()?;
    all_commands(line).into_iter().find_map(|words| {
        let started = without_wrappers(&words);
        let before = &words[..words.len() - started.len()];
        // `command -v claude` only looks for it.
        let is_search = before.windows(2).any(|pair| pair[0] == "command" && matches!(&*pair[1], "-v" | "-V"));
        if is_search || before.iter().any(|word| UNATTENDED.contains(&file_name(word))) {
            return None;
        }
        let (agent, length) = launched(started)?;
        // Its answer becomes a part of another command, as in `git commit -m "$(claude -p …)"`.
        let first = words.first()?;
        if line.contains(&format!("$({first}")) || line.contains(&format!("`{first}")) {
            return None;
        }
        let (launcher, arguments) = started.split_at(length);
        let is_short = arguments.first().is_some_and(|word| HOUSEKEEPING.contains(&&**word));
        (!is_short).then(|| Start { agent, launcher: launcher.to_vec(), arguments: arguments.to_vec() })
    })
}

/// The agent that these words start, and how many of them it takes for that.
pub(super) fn launched(words: &[String]) -> Option<(&'static CodingAgent, usize)> {
    let second = words.get(1).map(String::as_str);
    match (file_name(words.first()?), second) {
        ("npx" | "bunx" | "pnpx", _) => packaged(words, 1),
        ("bun", Some("x")) | ("pnpm" | "yarn", Some("dlx")) => packaged(words, 2),
        ("node" | "bun", _) => {
            let place = 1 + words[1..].iter().position(|word| !word.starts_with('-'))?;
            Some((agent_of_script(&words[place])?, place + 1))
        }
        (name, _) => Some((agent_called(program_name(name))?, 1)),
    }
}

/// The agent in the package that `npx` and the like are to run, whose own options end before `place` at the earliest.
fn packaged(words: &[String], mut place: usize) -> Option<(&'static CodingAgent, usize)> {
    loop {
        match words.get(place)?.as_str() {
            "-p" | "--package" => place += 2,
            // Followed by a whole command in one word.
            "-c" | "--call" => return None,
            option if option.starts_with('-') => place += 1,
            package => {
                // As in `@openai/codex@latest`.
                let name = package.rsplit_once('@').map_or(package, |(name, _)| name);
                let name = if name.is_empty() { package } else { name };
                let known = PACKAGES.iter().find(|(package, ..)| *package == name);
                // One that is installed can also be called by its command.
                return Some((agent_called(known.map_or(package, |(_, command, _)| command))?, place + 1));
            }
        }
    }
}

/// The agent that a script for Node.js belongs to.
fn agent_of_script(path: &str) -> Option<&'static CodingAgent> {
    let (folder, file) = path.rsplit_once('/')?;
    // Package managers put links with the names of the commands there.
    if matches!(file_name(folder), "bin" | ".bin")
        && let Some(agent) = agent_called(file)
    {
        return Some(agent);
    }
    let (before, inside) = path.rsplit_once("node_modules/")?;
    let is_start = |(package, _, files): &&(&str, &str, &[&str])| {
        let file = inside.strip_prefix(package).and_then(|rest| rest.strip_prefix('/'));
        file.is_some_and(|file| files.contains(&file))
    };
    let (_, command, _) = PACKAGES.iter().find(is_start).filter(|_| before.is_empty() || before.ends_with('/'))?;
    agent_called(command)
}

fn agent_called(command: &str) -> Option<&'static CodingAgent> {
    AGENTS.iter().find(|agent| agent.command == command)
}

/// The command that a program is known by. Nix renames the real program to `.claude-wrapped`, with a `_` more for each
/// further wrapper, or to `.claude-unwrapped`. Some npm packages call it `claude.exe` on every system.
fn program_name(file: &str) -> &str {
    let hidden = file.strip_prefix('.').map(|name| name.trim_end_matches('_'));
    let wrapped = hidden.and_then(|name| name.strip_suffix("-wrapped").or_else(|| name.strip_suffix("-unwrapped")));
    wrapped.or_else(|| file.strip_suffix(".exe")).unwrap_or(file)
}

/// One of the agent’s own commands, such as `claude --continue`, begun the way that `command` has started it. An agent
/// that was started with `npx` may not be installed.
pub fn as_started(command: &str, own: &str) -> String {
    let is_plain = |word: &String| word.chars().all(|c| c.is_ascii_alphanumeric() || "/._-@=~+:".contains(c));
    let start = start_in(command).filter(|start| start.launcher.iter().all(is_plain));
    let begun = start.and_then(|start| {
        let rest = own.strip_prefix(start.agent.command).filter(|rest| rest.is_empty() || rest.starts_with(' '))?;
        Some(start.launcher.join(" ") + rest)
    });
    begun.unwrap_or_else(|| own.into())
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

/// Whether an agent started with this command can be given its first request.
pub fn takes_request(command: &str) -> bool {
    request_option(command).is_some()
}

fn request_option(command: &str) -> Option<&'static str> {
    let start = start_in(command)?;
    let option = start.agent.request_option?;
    // One that begins with a subcommand has to come right after the program.
    (option.is_empty() || option.starts_with('-') || start.arguments.is_empty()).then_some(option)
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
