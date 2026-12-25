use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::models::FileItem;
use crate::models::file_item::join;
use crate::services::FileService;
use crate::services::shell_integration::quoted;

/// Longer files are most likely written by a tool.
const LIMIT: u64 = 512 * 1024;
const COUNT_LIMIT: usize = 200;
const KUSTOMIZATIONS: [&str; 3] = ["kustomization.yaml", "kustomization.yml", "Kustomization"];
/// Where a folder for each environment usually is.
const OVERLAYS: &str = "overlays";
const MOST_OVERLAYS: usize = 10;

/// Something that the project around a folder says can be run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectCommand {
    pub command: String,
    /// What it does, or the file that says so.
    pub detail: String,
}

/// Reads the commands from the usual files in a folder. Blocks until done.
pub fn find(files: &dyn FileService, folder: &str) -> Vec<ProjectCommand> {
    // A folder that can’t be read has nothing to offer.
    let names = files.list(folder).unwrap_or_default();
    let has = |name: &str| names.iter().any(|item| !item.is_directory && item.name() == name);
    let read = |name: &str| {
        let is_short = names.iter().any(|item| !item.is_directory && item.size <= LIMIT && item.name() == name);
        String::from_utf8(is_short.then(|| files.read(&join(folder, name)).ok())??).ok()
    };
    let mut commands = Vec::new();
    if let Some(package) = read("package.json") {
        let runner = [("pnpm-lock.yaml", "pnpm"), ("yarn.lock", "yarn"), ("bun.lock", "bun"), ("bun.lockb", "bun")];
        let runner = runner.into_iter().find(|(lock, _)| has(lock)).map_or("npm", |(_, runner)| runner);
        commands.extend(scripts(&package, runner));
    }
    if let Some((name, makefile)) =
        ["GNUmakefile", "makefile", "Makefile"].iter().find_map(|name| Some((name, read(name)?)))
    {
        commands.extend(
            targets(&makefile, &TARGET)
                .map(|target| ProjectCommand { command: format!("make {target}"), detail: (*name).into() }),
        );
    }
    if let Some((name, justfile)) =
        ["justfile", "Justfile", ".justfile"].iter().find_map(|name| Some((name, read(name)?)))
    {
        commands.extend(
            targets(&justfile, &RECIPE)
                .map(|recipe| ProjectCommand { command: format!("just {recipe}"), detail: (*name).into() }),
        );
    }
    let first = |names: &[&str]| names.iter().find_map(|name| Some((name.to_string(), read(name)?)));
    if let Some((name, taskfile)) = first(&["Taskfile.yml", "taskfile.yml", "Taskfile.yaml", "taskfile.yaml"]) {
        let tasks = keys_in(&taskfile, "tasks:");
        commands.extend(tasks.map(|task| ProjectCommand { command: format!("task {task}"), detail: name.clone() }));
    }
    if let Some((name, compose)) = first(&["compose.yaml", "compose.yml", "docker-compose.yml", "docker-compose.yaml"])
    {
        let mut services = keys_in(&compose, "services:").peekable();
        let everything = services.peek().map(|_| ["up -d", "logs -f", "ps"].map(String::from));
        let each = services.flat_map(|service| [format!("logs -f {service}"), format!("restart {service}")]);
        let actions: Vec<_> = everything.into_iter().flatten().chain(each).collect();
        let command = |action| ProjectCommand { command: format!("docker compose {action}"), detail: name.clone() };
        commands.extend(actions.into_iter().map(command));
    }
    let from = |name: &str| {
        let detail = name.to_string();
        move |command: String| ProjectCommand { command, detail: detail.clone() }
    };
    if names.iter().any(|item| !item.is_directory && item.name().ends_with(".tf")) {
        let is_tofu = read(".terraform.lock.hcl").is_some_and(|lock| lock.contains("registry.opentofu.org"));
        let program = if is_tofu { "tofu" } else { "terraform" };
        let actions = ["plan", "validate", "fmt -recursive", "init"].map(|action| format!("{program} {action}"));
        commands.extend(actions.map(from("Terraform files")));
    }
    if has("Chart.yaml") {
        commands.extend(["helm lint .", "helm template ."].map(String::from).map(from("Chart.yaml")));
    }
    let is_kustomized = |items: &[FileItem]| items.iter().any(|item| KUSTOMIZATIONS.contains(&item.name()));
    let kustomize = |folder: &str| ["diff", "apply"].map(|action| format!("kubectl {action} -k {folder}"));
    if is_kustomized(&names) {
        commands.extend(kustomize(".").map(from("kustomization.yaml")));
    }
    if names.iter().any(|item| item.is_directory && item.name() == OVERLAYS) {
        let overlays = files.list(&join(folder, OVERLAYS)).unwrap_or_default();
        for overlay in overlays.iter().filter(|item| item.is_directory).take(MOST_OVERLAYS) {
            if is_kustomized(&files.list(&overlay.path).unwrap_or_default()) {
                let name = format!("{OVERLAYS}/{}", overlay.name());
                let is_plain = name.chars().all(|c| c.is_ascii_alphanumeric() || "_-./".contains(c));
                commands
                    .extend(is_plain.then(|| kustomize(&name).map(from("kustomization.yaml"))).into_iter().flatten());
            }
        }
    }
    commands.truncate(COUNT_LIMIT);
    commands
}

/// Names that need no quotes, and aren’t rules for many files.
static TARGET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^([A-Za-z0-9][\w./-]*)[ \t]*::?(?:[^=:]|$)").expect("the built-in pattern is valid")
});
/// A recipe that needs nothing after its name.
static RECIPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^@?([A-Za-z][\w-]*)[ \t]*:(?:[^=]|$)").expect("the built-in pattern is valid"));

static KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^( +)["']?([A-Za-z0-9](?:[\w./:-]*[\w])?)["']?:(?:\s|$)"#).expect("the built-in pattern is valid")
});

/// The names right below a part of a YAML file, as people usually write it. Those that would need quotes are left out.
fn keys_in<'a>(file: &'a str, part: &'a str) -> impl Iterator<Item = &'a str> {
    let lines = file.lines().skip_while(move |line| !line.starts_with(part)).skip(1);
    let lines = lines.take_while(|line| line.is_empty() || line.starts_with([' ', '#']));
    let mut indentation = None;
    lines.filter_map(|line| KEY.captures(line)).filter_map(move |key| {
        let (_, [spaces, name]) = key.extract();
        (*indentation.get_or_insert(spaces.len()) == spaces.len()).then_some(name)
    })
}

fn targets<'a>(file: &'a str, pattern: &'a Regex) -> impl Iterator<Item = &'a str> {
    let mut names: Vec<&str> = Vec::new();
    for found in pattern.captures_iter(file) {
        let name = found.get(1).map_or("", |name| name.as_str());
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names.into_iter()
}

fn scripts(package: &str, runner: &str) -> Vec<ProjectCommand> {
    let package: Value = serde_json::from_str(package).unwrap_or_default();
    let scripts = package.get("scripts").and_then(Value::as_object);
    let scripts = scripts.into_iter().flatten().filter_map(|(name, script)| Some((name, script.as_str()?)));
    // A line break in a name would run what comes before it.
    let scripts = scripts.filter(|(name, _)| !name.is_empty() && !name.contains(char::is_control));
    let is_plain =
        |name: &str| name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.:/".contains(c)) && !name.starts_with('-');
    scripts
        .map(|(name, script)| ProjectCommand {
            command: format!("{runner} run {}", if is_plain(name) { name.clone() } else { quoted(name) }),
            detail: script.replace(char::is_control, " "),
        })
        .collect()
}
