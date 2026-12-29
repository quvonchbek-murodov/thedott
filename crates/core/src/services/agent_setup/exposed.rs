use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::hooks::AgentHooks;
use super::place::Place;
use super::rights::AgentRights;
use super::servers::AgentServers;
use crate::models::file_item::{file_name, parent};
use crate::services::code_changes::FIND_GIT;
use crate::services::shell_integration::quoted;
use crate::services::{SshConnection, script};

const LIMIT: usize = 1024 * 1024;
/// The rest of the dialog waits for this.
const TIME: Duration = Duration::from_secs(10);
/// Nobody looks through more.
const MOST: usize = 50;

/// Prints for each file whether git takes it along, and where it really is, because settings are often links.
const LOOK: &str = r#"
number=0
for path; do
  file=$(realpath "$path" 2>/dev/null) || file=$path
  folder=${file%/*} name=${file##*/}
  ask() { git -c core.fsmonitor=false -C "${folder:-/}" "$@" >/dev/null 2>&1 </dev/null; }
  if ! command -v git >/dev/null 2>&1; then state=unknown
  elif ask ls-files --error-unmatch -- "./$name"; then state=tracked
  elif ! ask rev-parse --is-inside-work-tree; then
    # It also refuses to look at a repository of somebody else.
    case $(LC_ALL=C git -C "${folder:-/}" rev-parse --is-inside-work-tree 2>&1 </dev/null) in
      *'not a git repository'*) state=apart ;;
      *) state=unknown ;;
    esac
  elif ask check-ignore -q -- "./$name"; then state=apart
  else state=new
  fi
  printf '%s %s %s\n' "$number" "$state" "$file"
  number=$((number + 1))
done
"#;

/// A password or key in an entry of a settings file. The secret itself must never be shown.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret {
    /// The entry without the secret.
    pub(super) shown: String,
    /// Counted from one.
    pub(super) line: Option<usize>,
    /// The text in the file, until its line is found.
    text: String,
}

impl Secret {
    pub(super) fn new(shown: String, text: &str) -> Self {
        Self { shown, line: None, text: text.into() }
    }

    pub(super) fn at(shown: String, line: usize) -> Self {
        Self { shown, line: Some(line), text: String::new() }
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Secret").field("shown", &self.shown).field("line", &self.line).finish_non_exhaustive()
    }
}

/// Finds the lines of what is in these files, and forgets the secrets.
pub(super) fn locate<'a>(place: &Place, secrets: impl Iterator<Item = (&'a str, &'a mut Secret)>) {
    let mut texts = HashMap::new();
    for (path, secret) in secrets {
        let text = std::mem::take(&mut secret.text);
        if secret.line.is_some() || text.is_empty() {
            continue;
        }
        let file: &String = texts.entry(path).or_insert_with(|| place.text(path).unwrap_or_default());
        // With the signs that JSON and TOML put before quotation marks.
        let escaped = serde_json::to_string(&text).unwrap_or_default();
        let found = file.find(&escaped).or_else(|| file.find(&text));
        secret.line = found.map(|start| file[..start].matches('\n').count() + 1);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tracking {
    /// Git takes the file along, and so everybody gets it who has the repository.
    Tracked,
    /// The next `git add` could take it along.
    New,
    /// Git leaves it out, or there is no repository.
    Apart,
    Unknown,
}

/// A place in the settings of agents that seems to hold a password or key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exposed {
    pub kind: &'static str,
    /// Without the secret.
    pub text: String,
    pub path: String,
    pub line: Option<usize>,
    pub tracking: Tracking,
    /// Takes a file out of git that is only meant for this computer. The file itself stays.
    pub untrack_command: Option<String>,
}

/// Collects the secrets that were found with the settings, and asks git about their files. Blocks until done.
pub fn collect(
    connection: Option<&SshConnection>,
    rights: &[AgentRights],
    hooks: &[AgentHooks],
    servers: &[AgentServers],
) -> Vec<Exposed> {
    let rules = rights.iter().flat_map(|agent| &agent.rules).map(|rule| ("Permission", &rule.path, &rule.secret));
    let hooks = hooks.iter().flat_map(|agent| &agent.hooks).map(|hook| ("Hook", &hook.path, &hook.secret));
    let servers = servers.iter().flat_map(|agent| &agent.servers);
    let servers = servers.map(|server| ("MCP server", &server.path, &server.secret));
    let mut found: Vec<Exposed> = Vec::new();
    for (kind, path, secret) in rules.chain(hooks).chain(servers) {
        let Some(Secret { shown, line, .. }) = secret else { continue };
        // Some agents also read the files of others.
        let is_same = |known: &Exposed| known.path == *path && known.line == *line && known.text == *shown;
        if found.len() < MOST && !found.iter().any(is_same) {
            let (path, text) = (path.clone(), shown.clone());
            let tracking = Tracking::Unknown;
            found.push(Exposed { kind, text, path, line: *line, tracking, untrack_command: None });
        }
    }
    ask_git(connection, &mut found);
    // What others can already see comes first.
    found.sort_by_key(|exposed| match exposed.tracking {
        Tracking::Tracked => 0,
        Tracking::New => 1,
        Tracking::Unknown => 2,
        Tracking::Apart => 3,
    });
    found
}

fn ask_git(connection: Option<&SshConnection>, found: &mut [Exposed]) {
    let mut paths: Vec<String> = found.iter().map(|exposed| exposed.path.clone()).collect();
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        return;
    }
    let find_git = if connection.is_none() { FIND_GIT } else { "" };
    let arguments = paths.iter().map(|path| quoted(path)).collect::<Vec<_>>().join(" ");
    let script = format!("{find_git}set -- {arguments}\n{LOOK}");
    // Without an answer, only that can’t be told.
    let answer = script::run_within(connection, &script, LIMIT, TIME, &AtomicBool::new(false)).ok().flatten();
    let answer = String::from_utf8(answer.unwrap_or_default()).unwrap_or_default();
    for line in answer.lines() {
        let mut parts = line.splitn(3, ' ');
        let path = parts.next().and_then(|number| paths.get(number.parse::<usize>().ok()?));
        let (Some(path), Some(state), Some(file)) = (path, parts.next(), parts.next()) else { continue };
        let tracking = match state {
            "tracked" => Tracking::Tracked,
            "new" => Tracking::New,
            "apart" => Tracking::Apart,
            _ => Tracking::Unknown,
        };
        let is_own = tracking == Tracking::Tracked && file_name(file).contains(".local.");
        for exposed in found.iter_mut().filter(|exposed| exposed.path == *path) {
            exposed.tracking = tracking;
            exposed.untrack_command = is_own.then(|| untrack_command(file));
        }
    }
}

fn untrack_command(file: &str) -> String {
    format!("git -C {} rm --cached -- {}", quoted(parent(file)), quoted(file_name(file)))
}
