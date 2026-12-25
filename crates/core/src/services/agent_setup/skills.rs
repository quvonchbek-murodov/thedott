use std::collections::HashMap;

use super::place::{COPILOT, OPENCODE, Place};
use crate::models::file_item::{file_name, join, parent};
use crate::services::FileService;
use crate::services::kubectl::Environment;
use crate::services::plain_text::one_line;
use crate::services::shell_integration::quoted;

/// Reading more would take long on a server, and nobody looks through them.
const MOST_IN_FOLDER: usize = 100;
const LONGEST_NAME: usize = 60;
const LONGEST_DESCRIPTION: usize = 300;
const CLAUDE: &str = "Claude Code";
/// What most agents understand.
const SHARED: &str = ".agents/skills";

/// The skills that a coding agent finds in a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSkills {
    pub agent: &'static str,
    /// If two have the same name, only the one it uses.
    pub skills: Vec<Skill>,
}

/// A folder with instructions that an agent reads when they fit its task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    /// By which it is called.
    pub name: String,
    pub description: String,
    /// The file with the instructions.
    pub path: String,
    pub is_for_everything: bool,
    /// Whether the agent leaves it to the user to call it.
    pub is_only_by_hand: bool,
    /// For the agents that don’t find it: who they are and the command that shares it with them.
    pub offers: Vec<(String, String)>,
}

/// Finds the skills of the agents in a folder. Those of plugins and extensions, and those that come with an agent, are
/// left out. Blocks until done.
pub fn find(files: &dyn FileService, folder: &str, environment: &Environment) -> Vec<AgentSkills> {
    let place = Place::new(files, folder, environment);
    let mut shelves = Shelves { place: &place, known: HashMap::new() };
    let project: Vec<_> = place.project_folders().iter().rev().collect();
    let above: Vec<_> = place.folders.iter().rev().collect();
    let here: Vec<_> = place.folders.last().into_iter().collect();
    let in_folders = |folders: &[&String], names: &[&str]| -> Vec<String> {
        folders.iter().flat_map(|folder| names.iter().map(|name| join(folder, name))).collect()
    };
    let own = |names: &[&str]| -> Vec<String> { names.iter().map(|name| place.in_home(name)).collect() };
    let managed = if files.is_local() { "/Library/Application Support/ClaudeCode" } else { "/etc/claude-code" };
    let (opencode, copilot) = (format!("{OPENCODE}/skills"), format!("{COPILOT}/skills"));
    let (dot_claude, dot_opencode) = (".claude/skills", ".opencode/skills");
    // From what counts most to what counts least, as their documentation says.
    let places: [(_, Vec<Vec<String>>); 6] = [
        (
            CLAUDE,
            vec![
                vec![join(managed, dot_claude)],
                vec![join(&place.claude, "skills")],
                in_folders(&project, &[dot_claude]),
            ],
        ),
        (
            "Codex",
            vec![
                in_folders(&project, &[SHARED]),
                vec![place.in_home(SHARED), join(&place.codex, "skills")],
                vec!["/etc/codex/skills".into()],
            ],
        ),
        ("Copilot CLI", vec![in_folders(&project, &[".github/skills", SHARED, dot_claude]), own(&[&copilot, SHARED])]),
        ("Gemini CLI", vec![in_folders(&here, &[SHARED, ".gemini/skills"]), own(&[SHARED, ".gemini/skills"])]),
        (
            "OpenCode",
            vec![
                in_folders(&above, &[dot_opencode]),
                own(&[&opencode]),
                in_folders(&above, &[SHARED]),
                own(&[SHARED]),
                in_folders(&above, &[dot_claude]),
                own(&[dot_claude]),
            ],
        ),
        ("Qwen Code", vec![in_folders(&here, &[".qwen/skills", SHARED]), own(&[".qwen/skills", SHARED])]),
    ];
    let mut found: Vec<_> = places
        .into_iter()
        .map(|(agent, folders)| {
            let mut skills: Vec<Skill> = Vec::new();
            for folder in folders.into_iter().flatten() {
                for skill in shelves.skills(&folder) {
                    if skills.iter().all(|known| known.name != skill.name) {
                        skills.push(skill.clone());
                    }
                }
            }
            skills.sort_by(|one, other| one.name.cmp(&other.name));
            AgentSkills { agent, skills }
        })
        .collect();
    let all = found.clone();
    for agent in &mut found {
        for skill in &mut agent.skills {
            let misses = |other: &&AgentSkills| other.skills.iter().all(|known| known.name != skill.name);
            let (claude, others): (Vec<_>, Vec<_>) =
                all.iter().filter(misses).map(|other| other.agent).partition(|agent| *agent == CLAUDE);
            let offers = [(claude, dot_claude), (others, SHARED)].into_iter().filter(|(agents, _)| !agents.is_empty());
            skill.offers =
                offers.filter_map(|(agents, shelf)| Some((list(&agents), share(skill, shelf, &place)?))).collect();
        }
    }
    found
}

/// Several agents look in the same folders, which are only read once.
struct Shelves<'a> {
    place: &'a Place<'a>,
    known: HashMap<String, Vec<Skill>>,
}

impl Shelves<'_> {
    fn skills(&mut self, folder: &str) -> &[Skill] {
        let place = self.place;
        self.known.entry(folder.into()).or_insert_with(|| {
            let items = place.files.list(folder).unwrap_or_default().into_iter();
            let folders = items.filter(|item| item.is_directory && !item.name().starts_with('.')).take(MOST_IN_FOLDER);
            // The home folder can be the project too, but what is there is for everything.
            let is_general = !place.project_folders().iter().any(|project| parent(parent(folder)) == project)
                || place.in_home("").trim_end_matches('/') == parent(parent(folder));
            folders.filter_map(|item| skill(place, &item.path, is_general)).collect()
        })
    }
}

fn skill(place: &Place, folder: &str, is_for_everything: bool) -> Option<Skill> {
    let path = join(folder, "SKILL.md");
    let text = place.text(&path)?;
    let about = about(&text);
    let value = |name: &str| about.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
    Some(Skill {
        name: file_name(folder).into(),
        description: one_line(value("description").unwrap_or_default(), LONGEST_DESCRIPTION),
        path,
        is_for_everything,
        is_only_by_hand: value("disable-model-invocation") == Some("true"),
        offers: Vec::new(),
    })
}

impl Skill {
    pub fn shown_name(&self) -> String {
        one_line(&self.name, LONGEST_NAME)
    }
}

/// The entries at the top of a file, between two lines of dashes.
fn about(text: &str) -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut lines = text.trim_start_matches('\u{feff}').lines().map(str::trim_end);
    if lines.next() != Some("---") {
        return entries;
    }
    for line in lines.take_while(|line| *line != "---") {
        match line.split_once(':') {
            Some((name, value)) if !line.starts_with([' ', '\t', '#', '-']) => {
                // The text is in the lines after these signs.
                let value = value.trim().trim_start_matches(['>', '|']).trim_start_matches(['-', '+']);
                entries.push((name.into(), value.trim_matches(['"', '\'']).into()));
            }
            _ => {
                if let Some((_, value)) = entries.last_mut() {
                    value.push(' ');
                    value.push_str(line.trim());
                }
            }
        }
    }
    for (_, value) in &mut entries {
        *value = value.trim().into();
    }
    entries
}

/// The command that links a skill into the folder that other agents look in, beside the one it is in.
fn share(skill: &Skill, shelf: &str, place: &Place) -> Option<String> {
    let folder = parent(&skill.path);
    let (dot, name) = (parent(parent(folder)), file_name(folder));
    // Others are for one agent only, or kept by an administrator.
    let is_usual =
        file_name(dot).starts_with('.') && file_name(parent(folder)) == "skills" && !dot.starts_with("/etc/");
    if !is_usual || name.chars().any(char::is_control) {
        return None;
    }
    let shelf = join(parent(dot), shelf);
    // Agents don’t look beside a folder that the user chose for another one.
    let is_looked_in = parent(dot) == place.in_home("").trim_end_matches('/')
        && (shelf != place.in_home(".claude/skills") || place.is_usual_claude());
    if skill.is_for_everything && !is_looked_in {
        return None;
    }
    let link = join(&shelf, name);
    // If a folder without a skill is there, the link would end up in it.
    if place.files.info(&link).is_ok() {
        return None;
    }
    // So that it still fits if the project is somewhere else.
    let target = format!("../../{}/skills/{name}", file_name(dot));
    Some(format!("mkdir -p {} && ln -s {} {}", quoted(&shelf), quoted(&target), quoted(&link)))
}

fn list(names: &[&str]) -> String {
    match names {
        [names @ .., last] if !names.is_empty() => format!("{} and {last}", names.join(", ")),
        _ => names.concat(),
    }
}
