use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use regex::Regex;

use super::agent_sessions::codex;
use super::shell_integration::quoted;
use super::{app_paths, processes, script};

const LIMIT: usize = 1024 * 1024;
const TIME: Duration = Duration::from_secs(60);

/// Where an agent keeps the versions that it has installed.
struct Store {
    agent: &'static str,
    /// Each has a file or folder with the name of the version in one of these.
    folders: Vec<PathBuf>,
    /// The links that lead to the version in use.
    links: Vec<PathBuf>,
}

/// Versions of a coding agent that nothing uses any more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OldVersions {
    pub agent: &'static str,
    pub count: usize,
    /// In bytes.
    pub size: u64,
    paths: Vec<PathBuf>,
}

impl OldVersions {
    /// The command that deletes them for good, for the user to check and run.
    pub fn delete_command(&self) -> String {
        format!("rm -rf {}", joined(&self.paths))
    }
}

/// From the installers of each. Gemini CLI, OpenCode and Qwen Code replace the version that they have.
fn stores() -> Vec<Store> {
    let home = app_paths::home();
    let programs = home.join(".local/bin");
    let claude = home.join(".local/share/claude/versions");
    // <https://github.com/openai/codex/blob/main/scripts/install/install.sh>
    let codex = ["standalone", "app-server-daemon"].map(|name| {
        let folder = codex::folder().join("packages").join(name);
        Store { agent: "Codex", folders: vec![folder.join("releases")], links: vec![folder.join("current")] }
    });
    let others = [
        // Newer ones are links into the second folder.
        Store {
            agent: "Claude Code",
            folders: vec![claude.clone(), claude.join("bundles")],
            links: vec![programs.join("claude")],
        },
        Store {
            agent: "Cursor CLI",
            folders: vec![home.join(".local/share/cursor-agent/versions")],
            links: ["cursor-agent", "agent"].map(|name| programs.join(name)).into(),
        },
    ];
    others.into_iter().chain(codex).collect()
}

/// Finds the versions of agents on this Mac that are neither in use nor the newest, the largest first. Blocks until done.
pub fn find(is_cancelled: &AtomicBool) -> Vec<OldVersions> {
    let running: Vec<_> = processes::all().into_iter().filter_map(processes::program).collect();
    let found = stores().into_iter().filter_map(|store| {
        let (count, paths) = store.unused(&running)?;
        let size = size(&paths, is_cancelled)?;
        Some(OldVersions { agent: store.agent, count, size, paths })
    });
    let mut found: Vec<_> = found.collect();
    found.sort_by_key(|versions| Reverse(versions.size));
    found
}

impl Store {
    /// How many versions can go, and their files. `None` if there are none, or it can’t be told which one is in use.
    fn unused(&self, running: &[PathBuf]) -> Option<(usize, Vec<PathBuf>)> {
        let mut versions = BTreeMap::<_, Vec<PathBuf>>::new();
        for folder in &self.folders {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                let name = entry.file_name();
                // As in `2.1.358@2e91923ba1d1.af1aac66`.
                let Some(version) = name.to_str().filter(|name| is_version(name)) else { continue };
                let version = version.split('@').next().unwrap_or(version);
                versions.entry(order(version)).or_default().push(entry.path());
            }
        }
        let is_at = |paths: &[PathBuf], program: &Path| {
            paths.iter().any(|path| path.canonicalize().is_ok_and(|path| program.starts_with(path)))
        };
        let in_use: Vec<_> = self.links.iter().filter_map(|link| link.canonicalize().ok()).collect();
        if in_use.is_empty() || !in_use.iter().all(|used| versions.values().any(|paths| is_at(paths, used))) {
            return None;
        }
        versions.pop_last();
        versions.retain(|_, paths| !in_use.iter().chain(running).any(|program| is_at(paths, program)));
        let count = versions.len();
        (count > 0).then(|| (count, versions.into_values().flatten().collect()))
    }
}

fn is_version(name: &str) -> bool {
    static VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A\d+(?:\.\d+)+[\w.+@-]*\z").expect("the built-in pattern is valid"));
    VERSION.is_match(name)
}

/// What puts versions in order, with an early one before the one that it became.
fn order(version: &str) -> (Vec<u64>, bool, String) {
    let end = version.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(version.len());
    let numbers = version[..end].split('.').map(|number| number.parse().unwrap_or(0)).collect();
    let is_early = ["-alpha", "-beta", "-rc"].iter().any(|sign| version[end..].starts_with(sign));
    (numbers, !is_early, version.into())
}

fn size(paths: &[PathBuf], is_cancelled: &AtomicBool) -> Option<u64> {
    let answer = script::run_within(None, &format!("du -sk {}", joined(paths)), LIMIT, TIME, is_cancelled).ok()??;
    let answer = String::from_utf8_lossy(&answer);
    let sizes = answer.lines().filter_map(|line| line.split('\t').next()?.trim().parse::<u64>().ok());
    Some(sizes.sum::<u64>().saturating_mul(1024))
}

fn joined(paths: &[PathBuf]) -> String {
    paths.iter().map(|path| quoted(&path.to_string_lossy())).collect::<Vec<_>>().join(" ")
}
