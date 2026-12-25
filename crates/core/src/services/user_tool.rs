use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::services::code_changes::FIND_GIT;
use crate::services::plain_text::one_line;
use crate::services::shell_integration::quoted;
use crate::services::{FileError, SshConnection, script};

/// Where such programs usually are. An app that Finder starts knows only the folders of the system.
pub(crate) const FOLDERS: &str = r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin:/opt/local/bin:$HOME/.local/bin:$HOME/bin:$HOME/go/bin"
PATH="$PATH:$HOME/.local/share/mise/shims:$HOME/.asdf/shims:$HOME/.tfenv/bin:$HOME/.nix-profile/bin"
PATH="$PATH:/run/current-system/sw/bin:/etc/profiles/per-user/${USER:-nobody}/bin:/snap/bin"
export PATH
"#;
/// Startup files may print something before the script does.
const STARTED: &str = "\nthedott-tool\n";
/// Goes before how the program ended.
const ENDED: char = '\u{1}';
const LONGEST_MESSAGE: usize = 600;

/// Whether a program was only usable from the user’s own shell on this Mac, so that the next question starts there.
static NEEDS_SHELL: AtomicBool = AtomicBool::new(false);

/// Why there is nothing to show, and the command that may help.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub title: String,
    pub detail: String,
    pub command: Option<String>,
}

impl Problem {
    pub(crate) fn new(title: impl Into<String>, detail: impl Into<String>, command: Option<String>) -> Self {
        Self { title: title.into(), detail: detail.into(), command }
    }
}

/// Where and how to ask a program that the user has installed, such as `gh`.
pub(crate) struct Question<'a> {
    pub connection: Option<&'a SshConnection>,
    pub folder: &'a str,
    /// The names it can have. Those that are there are the arguments of the script, and the first is `$tool`.
    pub programs: &'a [&'a str],
    pub script: &'a str,
    pub limit: usize,
    pub time: Duration,
    pub is_cancelled: &'a AtomicBool,
}

#[derive(Debug)]
pub(crate) enum Failure {
    /// The program isn’t installed.
    Missing,
    /// It has failed with this status and message.
    Said {
        code: i32,
        text: String,
    },
    Other(FileError),
}

impl Question<'_> {
    /// Returns what the program prints. Blocks until done. Startup files take their time, so the user’s shell is only
    /// started if the program isn’t found or `needs_shell` says that it misses something, such as a token.
    pub fn ask(&self, needs_shell: impl Fn(&Failure) -> bool) -> Result<Vec<u8>, Failure> {
        let is_local = self.connection.is_none();
        if !(is_local && NEEDS_SHELL.load(Ordering::Relaxed)) {
            let result = self.run(&self.whole_script());
            if !result.as_ref().is_err_and(|failure| matches!(failure, Failure::Missing) || needs_shell(failure)) {
                return result;
            }
        }
        let standard = if is_local { "/bin/zsh" } else { "/bin/sh" };
        // csh takes the option for a login shell only on its own.
        let result = self.run(&format!(
            "THEDOTT_SCRIPT={}; export THEDOTT_SCRIPT; shell=${{SHELL:-{standard}}}\n\
             case ${{shell##*/}} in csh|tcsh) options=-ic ;; *) options=-ilc ;; esac\n\
             exec \"$shell\" $options 'exec /bin/sh -c \"$THEDOTT_SCRIPT\"' 2>/dev/null",
            quoted(&self.whole_script())
        ));
        if is_local {
            let is_usable = result.as_ref().map_or_else(|failure| !needs_shell(failure), |_| true);
            let is_missing = matches!(result, Err(Failure::Missing | Failure::Other(_)));
            NEEDS_SHELL.store(is_usable && !is_missing, Ordering::Relaxed);
        }
        result
    }

    fn whole_script(&self) -> String {
        // The programs of services look up the remotes with it.
        let needs_git = self.programs.iter().any(|program| ["git", "gh", "glab"].contains(program));
        let find_git = if needs_git && self.connection.is_none() { FIND_GIT } else { "" };
        let programs: Vec<_> = self.programs.iter().map(|program| quoted(program)).collect();
        // The user’s own choice of a program must not depend on where git is. What the program prints goes past `said`,
        // which only gets its errors.
        format!(
            "{FOLDERS}printf '\\nthedott-tool\\n'\n\
             set --; for name in {programs}; do path=$(command -v \"$name\") && set -- \"$@\" \"$path\"; done\n\
             [ $# -gt 0 ] || {{ printf '\\001missing\\n'; exit 0; }}\n\
             tool=$1\n{find_git}\
             ask() {{\n{script}\n}}\n\
             exec 3>&1\n\
             said=$({{ cd -- {folder} && ask \"$@\"; }} 2>&1 1>&3 3>&-); code=$?\n\
             printf '\\001%s\\n' \"$code\"; printf %s \"$said\" | tr -d '\\001' | head -c 16000\n",
            programs = programs.join(" "),
            folder = quoted(self.folder),
            script = self.script,
        )
    }

    fn run(&self, script: &str) -> Result<Vec<u8>, Failure> {
        let mut output = script::run_within(self.connection, script, self.limit, self.time, self.is_cancelled)
            .map_err(Failure::Other)?
            .ok_or_else(|| {
                let text = format!("There was no answer within {} seconds.", self.time.as_secs());
                Failure::Other(FileError::Message(text))
            })?;
        let malformed = || Failure::Other(FileError::Message("Your shell ended before it ran the command.".into()));
        let started = output.windows(STARTED.len()).position(|part| part == STARTED.as_bytes());
        output.drain(..started.ok_or_else(malformed)? + STARTED.len());
        let ended = output.iter().rposition(|byte| *byte == ENDED as u8).ok_or_else(malformed)?;
        let end = String::from_utf8_lossy(&output[ended + 1..]).into_owned();
        output.truncate(ended);
        let (status, said) = end.split_once('\n').unwrap_or((&end, ""));
        match status {
            "0" => Ok(output),
            "missing" => Err(Failure::Missing),
            code => Err(Failure::Said { code: code.parse().unwrap_or(1), text: said.into() }),
        }
    }
}

/// What a program said when it failed, in one line to show.
pub(crate) fn message(said: &str) -> String {
    // Terraform draws a frame around its errors.
    let is_frame = |c: char| matches!(c, '│' | '╷' | '╵' | '╴');
    let words: Vec<_> =
        said.split(|c: char| c.is_whitespace() || is_frame(c)).filter(|word| !word.is_empty()).collect();
    if words.is_empty() {
        "The command failed without saying why.".into()
    } else {
        one_line(&words.join(" "), LONGEST_MESSAGE)
    }
}
