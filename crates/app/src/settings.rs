use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use gpui_kit::{App, Global};
use serde::{Deserialize, Serialize};
use thedott_core::services::app_paths;

use crate::global_shortcut::GlobalShortcut;

const FONT_SIZES: std::ops::RangeInclusive<f32> = 9.0..=32.0;
pub const DEFAULT_AGENT: &str = "claude";
const MAX_SCROLLBACK: usize = 100_000;

/// Choices kept between launches in `~/Library/Application Support/thedott.dev/settings.json`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub font_size: f32,
    /// For the terminal and the editor, or `None` for the Mac's own.
    pub font_family: Option<String>,
    /// Saved under a new name since the panel is closed by default, so that the old default isn’t kept.
    #[serde(rename = "showsFilePanel")]
    pub shows_files: bool,
    /// Lists files whose name starts with a dot.
    pub shows_hidden_files: bool,
    pub shows_sidebar: bool,
    pub appearance: Appearance,
    /// How many lines above the screen a new terminal keeps.
    pub scrollback: usize,
    pub copies_on_select: bool,
    pub suggests_commands: bool,
    /// Keeps the commands that are run, for suggestions and for searching.
    pub remembers_commands: bool,
    /// Tells the user when a long command ends while they are doing something else.
    pub notifies: bool,
    /// Keeps the Mac from sleeping while an agent works on it.
    pub stays_awake: bool,
    /// Programs in new terminals that ask for an editor get the one of the app.
    pub edits_for_programs: bool,
    /// Lets each Claude Code tell how much of its plan is used, for which it loads a plugin from this app.
    pub shows_claude_limits: bool,
    /// Shows the app from any other one.
    pub global_shortcut: GlobalShortcut,
    /// Starts a coding agent.
    pub agent_command: String,
    /// Starts the agent that looks at the work of another one, or goes on with it.
    pub reviewer_command: String,
    /// What makes a new worktree ready for work, such as `npm install`, by project.
    pub setup_commands: BTreeMap<String, String>,
    /// The projects whose new worktrees get ports of their own.
    pub port_projects: BTreeSet<String>,
    /// The first port of each of these worktrees, by path.
    pub worktree_ports: BTreeMap<String, u16>,
    /// What tells whether an agent’s work is in order, such as `make test`, by project.
    pub check_commands: BTreeMap<String, String>,
    /// The contexts of clusters for which to ask before risky commands, by server. This Mac has no name here.
    pub protected_contexts: BTreeMap<String, BTreeSet<String>>,
    /// The same for profiles of AWS.
    pub protected_profiles: BTreeMap<String, BTreeSet<String>>,
    /// The names of the commands chosen last in quick open, the latest first.
    pub recent_commands: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Appearance {
    System,
    Light,
    Dark,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_size: 13.0,
            font_family: None,
            shows_files: false,
            shows_hidden_files: true,
            shows_sidebar: true,
            appearance: Appearance::System,
            scrollback: 10_000,
            copies_on_select: false,
            suggests_commands: true,
            remembers_commands: true,
            notifies: true,
            stays_awake: true,
            edits_for_programs: false,
            shows_claude_limits: false,
            global_shortcut: GlobalShortcut::Off,
            agent_command: DEFAULT_AGENT.into(),
            reviewer_command: DEFAULT_AGENT.into(),
            setup_commands: BTreeMap::new(),
            port_projects: BTreeSet::new(),
            worktree_ports: BTreeMap::new(),
            check_commands: BTreeMap::new(),
            protected_contexts: BTreeMap::new(),
            protected_profiles: BTreeMap::new(),
            recent_commands: Vec::new(),
        }
    }
}

impl Global for Settings {}

impl Settings {
    pub fn load(cx: &mut App) {
        cx.set_global(app_paths::read_json::<Self>(&Self::file()).limited());
    }

    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub fn update(cx: &mut App, change: impl FnOnce(&mut Self)) {
        let mut settings = Self::get(cx).clone();
        change(&mut settings);
        settings = settings.limited();
        // The choice still applies until the app quits if it can't be saved.
        let _ = settings.save();
        cx.set_global(settings);
        cx.refresh_windows();
    }

    /// A server that is reached in another way still has what the user wants to be asked about. The old address keeps it
    /// too, because another host may have the same one.
    pub fn keep_protection(&mut self, before: &str, now: &str) {
        for protected in [&mut self.protected_contexts, &mut self.protected_profiles] {
            if let Some(names) = protected.get(before).cloned() {
                protected.entry(now.into()).or_default().extend(names);
            }
        }
    }

    /// The file can be edited by hand.
    fn limited(mut self) -> Self {
        self.font_size = self.font_size.clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
        self.scrollback = self.scrollback.min(MAX_SCROLLBACK);
        self
    }

    fn save(&self) -> io::Result<()> {
        app_paths::replace_file(&Self::file(), &serde_json::to_vec_pretty(self)?)
    }

    fn file() -> PathBuf {
        app_paths::support().join("settings.json")
    }
}
