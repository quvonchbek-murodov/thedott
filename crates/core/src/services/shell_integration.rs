use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::{env, fs, io};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::models::file_item::file_name;
use crate::services::agent_sessions::limits;
use crate::services::app_paths;
use crate::services::program_resume::{TOKEN_VARIABLE, new_token};

// The scripts make the shell report its prompts, commands and folder; `shell_events` reads those reports.
const SSH_FUNCTION: &str = include_str!("../../shell/ssh.sh");
const ZSH: &str = include_str!("../../shell/zshenv");
const BASH: &str = include_str!("../../shell/bashrc");
static KEYS: LazyLock<Mutex<ReportKeys>> = LazyLock::new(|| {
    let new = || vec![Uuid::new_v4().simple().to_string()];
    Mutex::new(ReportKeys { local: new(), server: new() })
});

/// Tell reports of the shell itself apart from text that only looks like one, such as a line in a log. A server gets
/// to know its own, so it mustn’t be the one of this Mac. The first is for new shells. The others belong to shells that
/// were kept running while the app was closed.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ReportKeys {
    local: Vec<String>,
    server: Vec<String>,
}

impl ReportKeys {
    pub fn current() -> Self {
        KEYS.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Accepts these from now on.
    pub fn accept(self) {
        let mut keys = KEYS.lock().unwrap_or_else(PoisonError::into_inner);
        let ReportKeys { local, server } = &mut *keys;
        for (known, more) in [(local, self.local), (server, self.server)] {
            for key in more {
                if !key.is_empty() && !known.contains(&key) {
                    known.push(key);
                }
            }
        }
    }

    fn of(&self, is_server: bool) -> &[String] {
        if is_server { &self.server } else { &self.local }
    }
}

/// What a report says after its key, or `None` if it isn’t from the shell.
pub(crate) fn after_key(report: &str, is_server: bool) -> Option<&str> {
    let (key, rest) = report.split_once(';')?;
    let keys = KEYS.lock().unwrap_or_else(PoisonError::into_inner);
    keys.of(is_server).iter().any(|known| known == key).then_some(rest)
}

fn filled(script: &str, is_server: bool) -> String {
    script.replace("{{ssh}}", SSH_FUNCTION).replace("{{key}}", &ReportKeys::current().of(is_server)[0])
}

/// What to run for a local tab.
pub struct Launch {
    pub executable: String,
    pub arguments: Vec<String>,
    pub environment: HashMap<String, String>,
}

/// The app's own environment, prepared for a program running in its terminal.
pub fn terminal_environment() -> HashMap<String, String> {
    let mut environment: HashMap<String, String> = env::vars().filter(|(key, _)| !belongs_to_launcher(key)).collect();
    environment.insert("TERM".into(), "xterm-256color".into());
    environment.insert("COLORTERM".into(), "truecolor".into());
    environment.insert("TERM_PROGRAM".into(), "thedott.dev".into());
    environment.insert("TERM_PROGRAM_VERSION".into(), env!("CARGO_PKG_VERSION").into());
    // Finder starts apps without a locale, and many tools then print "?" for non-ASCII text.
    environment.entry("LANG".into()).or_insert_with(|| "en_US.UTF-8".into());
    environment
}

/// Whether a variable describes the program that opened the app, such as an agent or tmux in another terminal. Programs
/// would think that they run inside it.
fn belongs_to_launcher(key: &str) -> bool {
    let is_agent = key.starts_with("CLAUDE_CODE_") || key.starts_with("CLAUDE_AGENT_");
    is_agent
        || matches!(key, "CLAUDECODE" | "CLAUDE_PID" | "CLAUDE_EFFORT" | "AI_AGENT")
        || matches!(key, "TMUX" | "TMUX_PANE" | "STY" | "TERM_SESSION_ID")
        // Each terminal has a secret of its own.
        || key == TOKEN_VARIABLE
}

pub fn local_launch(shows_claude_limits: bool) -> io::Result<Launch> {
    let mut environment = terminal_environment();
    let shell = environment.get("SHELL").cloned().unwrap_or_else(|| "/bin/zsh".into());
    let mut set = |key: &str, value: String| environment.insert(key.into(), value);
    set("THEDOTT_SOCKETS", app_paths::create_sockets()?.to_string_lossy().into());

    set(TOKEN_VARIABLE, new_token());

    // Without it, only the limits of Claude Code aren’t shown. The user’s own plugins go first.
    let has_plugins = env::var_os(limits::CLAUDE_VARIABLE).is_some();
    if shows_claude_limits
        && !has_plugins
        && let Some(folder) = limits::prepare_claude()
    {
        set(limits::CLAUDE_VARIABLE, folder.to_string_lossy().into());
    }

    let mut arguments = vec!["-l".to_string()];
    let folder = app_paths::support().join("shell");
    fs::create_dir_all(&folder)?;
    let remote = folder.join("remote");
    fs::write(&remote, remote_command(None))?;
    set("THEDOTT_REMOTE", remote.to_string_lossy().into());
    match file_name(&shell) {
        "zsh" => {
            fs::write(folder.join(".zshenv"), filled(ZSH, false))?;
            if let Ok(original) = env::var("ZDOTDIR") {
                set("THEDOTT_ZDOTDIR", original);
            }
            set("ZDOTDIR", folder.to_string_lossy().into());
        }
        "bash" => {
            let file = folder.join("bashrc");
            fs::write(&file, filled(BASH, false))?;
            arguments = vec!["--rcfile".into(), file.to_string_lossy().into(), "-i".into()];
        }
        _ => {}
    }
    Ok(Launch { executable: shell, arguments, environment })
}

/// Whether the user’s shell on this Mac says when it waits for a command, so that one can be put there.
pub fn reports_prompts() -> bool {
    env::var("SHELL").map_or(true, |shell| matches!(file_name(&shell), "zsh" | "bash"))
}

/// The command that changes the shell's folder.
pub fn go_to(directory: &str) -> String {
    let directory = quoted(directory);
    if directory.starts_with('/') { format!("cd {directory}") } else { format!("cd -- {directory}") }
}

/// The command that shows the end of a file and then what is added to it, also after a log has been rotated. Nothing is
/// added to compressed files, so of those it shows only the end.
pub fn follow(path: &str) -> String {
    let file = quoted(path);
    match decompressor(path) {
        Some(program) => format!("{program} -dc -- {file} | tail -n 1000"),
        None => format!("tail -n 1000 -F -- {file}"),
    }
}

/// The program that reads a file like the older ones of a log, which are often compressed.
pub fn decompressor(path: &str) -> Option<&'static str> {
    let (name, extension) = path.rsplit_once('.')?;
    let program = match extension {
        "gz" => "gzip",
        "bz2" => "bzip2",
        "xz" => "xz",
        "zst" => "zstd",
        _ => return None,
    };
    // An archive isn’t text.
    (!name.ends_with(".tar")).then_some(program)
}

/// Text as one word for a shell, in quotes if it needs them.
pub fn quoted(text: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || "/._-".contains(c);
    if text.starts_with('/') && text.chars().all(is_plain) {
        return text.into();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Text as one word for the prompt, in quotes only if it needs them, because the user reads it there.
pub fn word(text: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || "/._-:@+%,".contains(c);
    let is_word = !text.is_empty() && text.strip_prefix("~/").unwrap_or(text).chars().all(is_plain);
    if is_word { text.into() } else { quoted(text) }
}

/// The command that starts a tracked login shell on a server. Encoded so that any login shell can pass it on.
pub(crate) fn remote_command(directory: Option<&str>) -> String {
    let start = directory.map(|path| format!("{} 2>/dev/null\n", go_to(path))).unwrap_or_default();
    let script = start
        + &include_str!("../../shell/remote.sh")
            .replace("{{zsh}}\n", &filled(ZSH, true))
            .replace("{{bash}}\n", &filled(BASH, true));
    format!(
        "exec sh -c 'S=$(printf %s {} | base64 -d 2>/dev/null); \
         if [ -n \"$S\" ]; then eval \"$S\"; else exec \"${{SHELL:-/bin/sh}}\" -l; fi'",
        BASE64_STANDARD.encode(script)
    )
}
