use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::services::overview::PATHS;
use crate::services::plain_text::one_line;
use crate::services::shell_integration::quoted;
use crate::services::{SshConnection, script};

/// Prints the time and the sessions, whose names come last because old versions allow anything in them. Without `-u` and
/// with the `C` locale, tmux would replace letters that aren’t English. No name may look like the start of another part.
pub(super) const LOOK: &str = r"
command -v tmux >/dev/null 2>&1 && date +%s && (
  unset TMUX LC_ALL
  $wait tmux -u list-sessions -F \
    '#{session_id}:#{session_windows}:#{session_attached}:#{session_activity}:#{session_name}' 2>/dev/null |
    head -c 65536 | LC_ALL=C tr '\001' '\002'
)
";
const LIMIT: usize = 128 * 1024;
const PATIENCE: Duration = Duration::from_secs(10);
/// Longer names are cut, and wouldn’t be readable at the prompt either.
const LONGEST_NAME: usize = 80;

/// Work that goes on in tmux, also when no terminal shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TmuxSession {
    /// Fit to be shown, so it may differ from the real one.
    pub name: String,
    pub windows: usize,
    /// Whether a terminal shows it.
    pub is_attached: bool,
    /// How long ago it was last used. Versions before 2.1 don’t say.
    pub idle: Option<Duration>,
    /// What tmux finds it by.
    target: String,
}

impl TmuxSession {
    pub fn attach_command(&self) -> String {
        // The quotes also keep zsh from taking a word with `=` in front for the path of a program.
        format!("tmux attach -t {}", quoted(&self.target))
    }
}

/// The session that was used last of those that no terminal shows. Blocks until the server has answered.
pub fn latest_detached(connection: &SshConnection) -> Option<TmuxSession> {
    let script = format!("{PATHS}{LOOK}exit 0\n");
    // It is only an offer, so nobody needs to know why there is none.
    let output = script::run_within(Some(connection), &script, LIMIT, PATIENCE, &AtomicBool::new(false)).ok()??;
    sessions(&String::from_utf8_lossy(&output)).into_iter().find(|session| !session.is_attached)
}

/// Reads what the script has printed. The last used come first.
pub fn sessions(text: &str) -> Vec<TmuxSession> {
    let Some((now, text)) = text.split_once('\n') else { return Vec::new() };
    let Ok(now) = now.trim().parse() else { return Vec::new() };
    // A line without an end was cut off.
    let lines = text.split_inclusive('\n').filter_map(|line| line.strip_suffix('\n'));
    let mut sessions: Vec<_> = lines.filter_map(|line| session(line, now)).collect();
    sessions.sort_by_key(|session| (session.idle.is_none(), session.idle));
    sessions
}

/// Reads `$3:2:0:1797699554:main`.
fn session(line: &str, now: u64) -> Option<TmuxSession> {
    let mut fields = line.splitn(5, ':');
    let id = fields.next().filter(|id| {
        id.strip_prefix('$')
            .is_some_and(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
    })?;
    let windows = fields.next()?.parse().ok()?;
    let is_attached = !matches!(fields.next()?, "" | "0");
    let idle = fields.next()?.parse().ok().map(|used| Duration::from_secs(now.saturating_sub(used)));
    let name = fields.next()?;
    let shown = one_line(name, LONGEST_NAME);
    // The user reads the command before running it, so an unclear name stays out of it. `=` asks for exactly this name,
    // which tmux knows since the version that also tells the last use. A name with `$` in front would be taken for a number.
    let is_clear = shown == name && !name.contains('\u{fffd}');
    let has_exact_names = idle.is_some() && !name.is_empty() && !name.starts_with('$');
    let target = if is_clear && has_exact_names { format!("={name}") } else { id.into() };
    let name = if shown.is_empty() { id.into() } else { shown };
    Some(TmuxSession { name, windows, is_attached, idle, target })
}
