use serde_json::{Value, json};

use super::exposed::{self, Secret};
use super::place::{COPILOT, OPENCODE, Place};
use crate::models::file_item::{join, parent};
use crate::services::kubectl::Environment;
use crate::services::plain_text::one_line;
use crate::services::{FileService, secrets};

const LONGEST_ACTION: usize = 300;
const LONGEST_WHEN: usize = 60;
/// Nobody has this many, but a file can be made to.
const MOST_HOOKS: usize = 200;

/// What a coding agent runs by itself in a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentHooks {
    pub agent: &'static str,
    /// Those of the project come first, because somebody else may have written them.
    pub hooks: Vec<Hook>,
    pub notes: Vec<String>,
}

/// Something that happens at a certain moment without being asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hook {
    /// The moment, as the agent calls it, and for which tools.
    pub when: String,
    /// The command, address or words, without passwords.
    pub action: String,
    /// The file it is set up in.
    pub path: String,
    pub is_for_everything: bool,
    pub is_off: bool,
    pub secret: Option<Secret>,
}

/// Finds the hooks of the agents in a folder. Those of plugins and extensions are left out. Blocks until done.
pub fn find(files: &dyn FileService, folder: &str, environment: &Environment) -> Vec<AgentHooks> {
    let place = Place::new(files, folder, environment);
    let mut found = [claude(&place), codex(&place), copilot(&place), gemini(&place), opencode(&place), qwen(&place)];
    for agent in &mut found {
        agent.hooks.sort_by_key(|hook| hook.is_for_everything);
        if agent.hooks.len() > MOST_HOOKS {
            agent.hooks.truncate(MOST_HOOKS);
            agent.notes.push("There are more than are shown here.".into());
        }
    }
    let hooks = found.iter_mut().flat_map(|agent| &mut agent.hooks);
    exposed::locate(&place, hooks.filter_map(|hook| Some((&*hook.path, hook.secret.as_mut()?))));
    found.into()
}

/// All agents set hooks up alike: for each event a list of groups, and in each a list of what to do.
fn read(settings: &Value, path: &str, is_for_everything: bool, is_off: impl Fn(&Value) -> bool) -> Vec<Hook> {
    let mut hooks = Vec::new();
    // One more than are shown, so that it can be told that there are more.
    let is_full = |hooks: &Vec<Hook>| hooks.len() > MOST_HOOKS;
    for (event, groups) in settings["hooks"].as_object().into_iter().flatten() {
        for group in groups.as_array().into_iter().flatten() {
            for hook in group["hooks"].as_array().into_iter().flatten() {
                let Some(action) = action(hook).filter(|_| !is_full(&hooks)) else { continue };
                let matcher = group["matcher"].as_str().filter(|matcher| !["", "*"].contains(matcher));
                let when = matcher.map_or_else(|| event.clone(), |matcher| format!("{event} {matcher}"));
                let shown = one_line(&secrets::hide_in_command(&action), LONGEST_ACTION);
                // With arguments, the action isn’t in the file as it is here.
                let start = hook["command"].as_str().unwrap_or(&action);
                hooks.push(Hook {
                    when: one_line(&when, LONGEST_WHEN),
                    secret: secrets::is_in_command(&action).then(|| Secret::new(shown.clone(), start)),
                    action: shown,
                    path: path.into(),
                    is_for_everything,
                    is_off: is_off(hook),
                });
            }
        }
    }
    hooks
}

fn action(hook: &Value) -> Option<String> {
    let text = |name: &str| hook[name].as_str().map(String::from);
    if let Some(command) = text("command") {
        let arguments = hook["args"].as_array().into_iter().flatten().filter_map(Value::as_str);
        return Some(std::iter::once(&*command).chain(arguments).collect::<Vec<_>>().join(" "));
    }
    let tool = || Some(format!("{} {}", text("server")?, text("tool")?));
    text("url").or_else(|| text("prompt")).or_else(tool)
}

/// Whether a hook is in a list of names, or of commands if it has none.
fn is_listed(names: &Value, hook: &Value) -> bool {
    let names: Vec<_> = names.as_array().into_iter().flatten().collect();
    [&hook["name"], &hook["command"]].iter().any(|name| name.is_string() && names.contains(name))
}

/// <https://code.claude.com/docs/en/hooks>
fn claude(place: &Place) -> AgentHooks {
    let mut notes = Vec::new();
    let own = join(&place.claude, "settings.json");
    let project = place.project_folders().iter().rev();
    let project = project
        .flat_map(|folder| [".claude/settings.local.json", ".claude/settings.json"].map(|name| join(folder, name)));
    let paths =
        project.filter(|path| !place.is_own_claude(parent(path))).map(|path| (path, false)).chain([(own, true)]);
    let all: Vec<_> = paths.map(|(path, is_general)| (place.settings(&path, &mut notes), path, is_general)).collect();
    // The one that counts most decides.
    let is_off = all.iter().find_map(|(settings, ..)| settings["disableAllHooks"].as_bool()).unwrap_or(false);
    let managed = if place.files.is_local() { "/Library/Application Support/ClaudeCode" } else { "/etc/claude-code" };
    let managed = join(managed, "managed-settings.json");
    let mut hooks = read(&place.settings(&managed, &mut notes), &managed, true, |_| false);
    hooks.extend(all.iter().flat_map(|(settings, path, is_general)| read(settings, path, *is_general, |_| is_off)));
    AgentHooks { agent: "Claude Code", hooks, notes }
}

/// <https://developers.openai.com/codex/hooks>
fn codex(place: &Place) -> AgentHooks {
    let mut notes = Vec::new();
    let own = place.codex.clone();
    let project = place.project_folders().iter().rev().map(|folder| join(folder, ".codex"));
    let mut folders: Vec<_> = project.filter(|folder| *folder != own).map(|folder| (folder, false)).collect();
    folders.extend([(own.clone(), true), ("/etc/codex".into(), true)]);
    let (mut hooks, mut is_off) = (Vec::new(), None);
    // What is wrong with this file is noted below.
    let trust = place.settings(&join(&own, "config.toml"), &mut Vec::new());
    let is_trusted = place.project_folders().iter().any(|folder| trust["projects"][folder]["trust_level"] == "trusted");
    for (folder, is_general) in folders {
        let is_ignored = !is_general && !is_trusted;
        for path in ["config.toml", "hooks.json"].map(|name| join(&folder, name)) {
            let settings = place.settings(&path, &mut notes);
            let switch = settings["features"]["hooks"].as_bool().filter(|_| !is_ignored);
            is_off = is_off.or(switch.map(|is_on| !is_on));
            // It passes over the other kinds.
            let is_skipped = |hook: &Value| is_ignored || hook["type"] == "prompt" || hook["type"] == "agent";
            hooks.extend(read(&settings, &path, is_general, is_skipped));
        }
    }
    for hook in &mut hooks {
        hook.is_off |= is_off == Some(true);
    }
    AgentHooks { agent: "Codex", hooks, notes }
}

/// <https://docs.github.com/en/copilot/reference/hooks-configuration>
fn copilot(place: &Place) -> AgentHooks {
    let mut notes = Vec::new();
    let own = place.in_home(COPILOT);
    let folders = place.ends();
    let in_folders = |names: &[&str]| -> Vec<String> {
        folders.iter().flat_map(|folder| names.iter().map(|name| join(folder, name))).collect()
    };
    let files_in = |folder: &str| -> Vec<String> {
        let items = place.files.list(folder).unwrap_or_default().into_iter();
        items.filter(|item| item.name().ends_with(".json")).map(|item| item.path).take(MOST_HOOKS).collect()
    };
    // These can turn off the hooks of all files, and the others only their own.
    let mut settings: Vec<_> = in_folders(&[".github/copilot/settings.local.json", ".github/copilot/settings.json"])
        .into_iter()
        .map(|path| (path, false))
        .collect();
    // It also runs those of a project that were made for Claude Code.
    let claude = in_folders(&[".claude/settings.local.json", ".claude/settings.json"]).into_iter();
    settings.extend(claude.filter(|path| parent(parent(path)) != parent(&own)).map(|path| (path, false)));
    settings.push((join(&own, "settings.json"), true));
    let mut others: Vec<_> =
        in_folders(&[".github/hooks"]).iter().flat_map(|folder| files_in(folder)).map(|path| (path, false)).collect();
    others.extend(files_in(&join(&own, "hooks")).into_iter().map(|path| (path, true)));
    let mut look = |paths: Vec<(String, bool)>| -> Vec<(Value, String, bool)> {
        paths.into_iter().map(|(path, is_general)| (place.settings(&path, &mut notes), path, is_general)).collect()
    };
    let (settings, others) = (look(settings), look(others));
    let managed = look(files_in("/etc/github-copilot/policy.d").into_iter().map(|path| (path, true)).collect());
    let is_off = |settings: &Value| settings["disableAllHooks"] == true;
    // What the project says counts more.
    let are_all_off = settings.iter().find_map(|(settings, ..)| settings["disableAllHooks"].as_bool()) == Some(true);
    let mut hooks: Vec<_> =
        managed.iter().flat_map(|(settings, path, _)| read(&grouped(settings), path, true, |_| false)).collect();
    let of_settings = settings.iter().map(|found| (found, false));
    let of_others = others.iter().map(|found| (found, is_off(&found.0)));
    hooks.extend(of_settings.chain(of_others).flat_map(|((settings, path, is_general), is_off)| {
        read(&grouped(settings), path, *is_general, move |_| are_all_off || is_off)
    }));
    AgentHooks { agent: "Copilot CLI", hooks, notes }
}

/// The hooks of Copilot CLI as the other agents have them. It has no groups, but understands them too.
fn grouped(settings: &Value) -> Value {
    let group = |entry: &Value| {
        if entry["hooks"].is_array() {
            return entry.clone();
        }
        let mut hook = entry.clone();
        let command = ["bash", "command", "exec"].iter().map(|name| &entry[name]).find(|command| command.is_string());
        if let (Some(hook), Some(command)) = (hook.as_object_mut(), command) {
            hook.insert("command".into(), command.clone());
        }
        json!({ "matcher": entry["matcher"], "hooks": [hook] })
    };
    let events = settings["hooks"].as_object().into_iter().flatten();
    let events = events.map(|(event, entries)| {
        let groups: Vec<_> = entries.as_array().into_iter().flatten().take(MOST_HOOKS + 1).map(group).collect();
        (event.clone(), Value::from(groups))
    });
    json!({ "hooks": events.collect::<serde_json::Map<_, _>>() })
}

/// <https://github.com/google-gemini/gemini-cli/blob/main/docs/hooks/index.md>
fn gemini(place: &Place) -> AgentHooks {
    let mut notes = Vec::new();
    let paths = place.folder_and_own(".gemini").into_iter();
    let all: Vec<_> = paths.map(|(path, is_general)| (place.settings(&path, &mut notes), path, is_general)).collect();
    let switch = all.iter().find_map(|(settings, ..)| settings["hooksConfig"]["enabled"].as_bool());
    let is_off = |hook: &Value| {
        switch == Some(false) || all.iter().any(|(settings, ..)| is_listed(&settings["hooksConfig"]["disabled"], hook))
    };
    let hooks = all.iter().flat_map(|(settings, path, is_general)| read(settings, path, *is_general, is_off)).collect();
    AgentHooks { agent: "Gemini CLI", hooks, notes }
}

/// <https://qwenlm.github.io/qwen-code-docs/en/users/features/hooks/>
fn qwen(place: &Place) -> AgentHooks {
    let mut notes = Vec::new();
    let paths = place.folder_and_own(".qwen").into_iter();
    let all: Vec<_> = paths.map(|(path, is_general)| (place.settings(&path, &mut notes), path, is_general)).collect();
    let switch = all.iter().find_map(|(settings, ..)| settings["disableAllHooks"].as_bool());
    let is_off = |hook: &Value| {
        switch == Some(true) || all.iter().any(|(settings, ..)| is_listed(&settings["hooks"]["disabled"], hook))
    };
    let hooks = all.iter().flat_map(|(settings, path, is_general)| read(settings, path, *is_general, is_off)).collect();
    AgentHooks { agent: "Qwen Code", hooks, notes }
}

/// It has plugins instead, which are programs that run inside it: <https://opencode.ai/docs/plugins/>
fn opencode(place: &Place) -> AgentHooks {
    let mut notes = Vec::new();
    let mut hooks = Vec::new();
    let general = place.in_home(OPENCODE);
    let project = place.project_folders().iter().rev().map(|folder| join(folder, ".opencode"));
    for folder in project.chain([general.clone()]) {
        // The second name is an older one.
        let items = ["plugins", "plugin"].map(|name| place.files.list(&join(&folder, name)).unwrap_or_default());
        for item in items.into_iter().flatten() {
            let is_program = [".ts", ".js"].iter().any(|end| item.name().ends_with(end));
            if item.is_directory || is_program {
                hooks.push(plugin(item.name(), &item.path, folder == general));
            }
        }
    }
    for path in place.opencode_settings().iter().rev() {
        let settings = place.settings(path, &mut notes);
        let names = [&settings["plugins"], &settings["plugin"]];
        // With a sign in front, it turns one off.
        let entries = names.into_iter().filter_map(Value::as_array).flatten();
        // One with settings of its own is a list that begins with the name.
        let names = entries.filter_map(|entry| entry.as_str().or_else(|| entry[0].as_str()));
        let names = names.filter(|name| !name.starts_with('-')).take(MOST_HOOKS + 1);
        hooks.extend(names.map(|name| plugin(name, path, parent(path) == general)));
    }
    AgentHooks { agent: "OpenCode", hooks, notes }
}

fn plugin(name: &str, path: &str, is_for_everything: bool) -> Hook {
    let action = one_line(&secrets::hide(name), LONGEST_ACTION);
    Hook { when: "Plugin".into(), action, path: path.into(), is_for_everything, is_off: false, secret: None }
}
