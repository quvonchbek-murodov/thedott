use serde_json::Value;

use super::loose_json;
use crate::models::file_item::{join, parent};
use crate::services::kubectl::Environment;
use crate::services::{FileError, FileService};

/// Nobody writes instructions this long, and other files can be imported too.
const LIMIT: u64 = 1024 * 1024;

/// The folder for all projects, in the home folder.
pub const OPENCODE: &str = ".config/opencode";

/// The folder of GitHub Copilot CLI for all projects, in the home folder.
pub const COPILOT: &str = ".copilot";

/// A folder and those above it.
pub struct Place<'a> {
    pub files: &'a dyn FileService,
    home: String,
    /// The folders of Claude Code and Codex for all projects.
    pub claude: String,
    pub codex: String,
    /// Whether the user chose the one of Claude Code, which can also be the usual one.
    has_chosen_claude: bool,
    /// From the top down to the folder itself, without the root.
    pub folders: Vec<String>,
    /// The first of `folders` that is in the project, which begins where git does.
    project: usize,
    pub is_in_repository: bool,
}

impl<'a> Place<'a> {
    pub fn new(files: &'a dyn FileService, folder: &str, environment: &Environment) -> Self {
        let above = std::iter::successors(Some(folder), |folder| Some(parent(folder)).filter(|above| above != folder));
        let mut folders: Vec<String> = above.filter(|folder| *folder != "/").map(String::from).collect();
        folders.reverse();
        let begins = |folder: &String| files.info(&join(folder, ".git")).is_ok();
        let repository = folders.iter().rposition(begins);
        let project = repository.unwrap_or(folders.len().saturating_sub(1));
        // Without it, only what is for everything is missing.
        let home = files.home_directory().unwrap_or_default();
        let chosen = |folder: &Option<String>| {
            folder.as_deref().filter(|folder| folder.starts_with('/')).map(|folder| folder.trim_end_matches('/').into())
        };
        let claude = chosen(&environment.claude_folder);
        Self {
            files,
            has_chosen_claude: claude.is_some(),
            claude: claude.unwrap_or_else(|| join(&home, ".claude")),
            codex: chosen(&environment.codex_folder).unwrap_or_else(|| join(&home, ".codex")),
            home,
            folders,
            project,
            is_in_repository: repository.is_some(),
        }
    }

    pub fn project_folders(&self) -> &[String] {
        &self.folders[self.project..]
    }

    /// Where the project begins, and the folder itself if it is another one.
    pub fn ends(&self) -> Vec<&String> {
        let (first, last) = (self.project_folders().first(), self.folders.last());
        first.into_iter().chain(last.filter(|last| Some(*last) != first)).collect()
    }

    /// Where the repository of a linked worktree is, which has a file there instead of a folder.
    pub fn main_worktree(&self, folder: &str) -> Option<String> {
        let link = self.text(&join(folder, ".git"))?;
        let (main, _) = link.trim().strip_prefix("gitdir: ")?.split_once("/.git/worktrees/")?;
        Some(main.into())
    }

    pub fn text(&self, path: &str) -> Option<String> {
        let is_short = self.files.info(path).is_ok_and(|info| info.size <= LIMIT);
        is_short.then(|| self.contents(path)?.ok()).flatten()
    }

    /// The settings in a JSON or TOML file, or nothing if there are none. What is wrong goes to the notes.
    pub fn settings(&self, path: &str, notes: &mut Vec<String>) -> Value {
        let text = match self.contents(path) {
            Some(Ok(text)) => text,
            // An agent may get along with it, so nobody must think that there is nothing in it.
            Some(Err(error)) => {
                notes.push(format!("{path} can’t be read here. {error}"));
                return Value::Null;
            }
            None => return Value::Null,
        };
        let settings = if path.ends_with(".toml") {
            text.parse::<toml::Table>().ok().and_then(|settings| serde_json::to_value(settings).ok())
        } else {
            loose_json::read(&text)
        };
        settings.unwrap_or_else(|| {
            notes.push(format!("{path} can’t be understood here."));
            Value::Null
        })
    }

    /// The settings files of Gemini CLI, or of an agent made from it: the one in the folder and the one for everything,
    /// each with whether it is that one.
    pub fn folder_and_own(&self, own: &str) -> Vec<(String, bool)> {
        let name = format!("{own}/settings.json");
        let own = self.in_home(&name);
        let folder = self.folders.last().map(|folder| join(folder, &name)).filter(|path| *path != own);
        folder.map(|path| (path, false)).into_iter().chain([(own, true)]).collect()
    }

    /// What is in a file, or `None` if there is none or nothing in it. Like the agents, this reads on after letters that
    /// can’t be understood. Devices say that they are empty, and reading one could go on forever.
    fn contents(&self, path: &str) -> Option<Result<String, FileError>> {
        self.files.info(path).ok().filter(|info| !info.is_directory && info.size > 0)?;
        let text = self.files.read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        text.map(|text| (!text.trim().is_empty()).then_some(text)).transpose()
    }

    /// Where OpenCode looks for settings, from what counts least to what counts most:
    /// <https://opencode.ai/docs/config/>
    pub fn opencode_settings(&self) -> Vec<String> {
        let system = if self.files.is_local() { "/Library/Application Support/opencode" } else { "/etc/opencode" };
        let project = self.project_folders();
        let hidden = project.iter().map(|folder| join(folder, ".opencode"));
        let folders = std::iter::once(self.in_home(OPENCODE)).chain(project.iter().cloned()).chain(hidden);
        let folders = folders.chain([system.into()]);
        folders.flat_map(|folder| ["opencode.json", "opencode.jsonc"].map(|name| join(&folder, name))).collect()
    }

    /// The file in which Claude Code itself keeps what the user has set up.
    pub fn claude_state(&self) -> String {
        if self.has_chosen_claude { join(&self.claude, ".claude.json") } else { self.in_home(".claude.json") }
    }

    /// Whether this is the folder of Claude Code for all projects, or was it before the user chose another one. Both look
    /// like the one of a project that is in the home folder.
    pub fn is_own_claude(&self, folder: &str) -> bool {
        folder == self.claude || folder == self.in_home(".claude")
    }

    /// Whether Claude Code looks in the folder that other agents take for its own.
    pub fn is_usual_claude(&self) -> bool {
        self.claude == self.in_home(".claude")
    }

    pub fn in_home(&self, path: &str) -> String {
        join(&self.home, path)
    }
}
