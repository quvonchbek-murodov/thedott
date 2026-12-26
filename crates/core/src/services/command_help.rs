use std::time::{Duration, UNIX_EPOCH};

use crate::models::file_item::file_name;
use crate::services::plain_text::one_line;
use crate::services::{cluster_commands, timestamp};

const LONGEST_NAME: usize = 100;

/// What helps after a command has failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Help {
    pub text: String,
    /// For the button that puts the command at the prompt.
    pub label: &'static str,
    pub command: String,
}

/// Looks for what often goes wrong and is easily helped, given what the command has printed.
pub fn help(command: &str, output: &str) -> Option<Help> {
    let other_shell = || {
        let shell = cluster_commands::missing_shell(command, output).filter(|shell| *shell != "sh")?;
        let (start, _) = command.trim().split_once(" -- ")?;
        let text = format!("This image has no {shell}, but it may have sh.");
        Some(Help { text, label: "Use sh", command: format!("{start} -- sh") })
    };
    let debug = || {
        let text = "This image has no shell. You can add a container with tools to the pod. It stays there until the \
                    pod is gone.";
        let command = cluster_commands::debug_instead(command, output)?;
        Some(Help { text: text.into(), label: "Add tools", command })
    };
    other_shell().or_else(debug).or_else(|| unlock(command, output))
}

/// Terraform leaves the lock behind if it was killed or lost its connection.
fn unlock(command: &str, output: &str) -> Option<Help> {
    // Terraform draws a line beside its errors.
    let lines = output.lines().map(|line| line.trim_start_matches(['│', '|', ' ']).trim_end());
    let mut lines = lines.skip_while(|line| !line.contains("Error acquiring the state lock"));
    lines.find(|line| *line == "Lock Info:")?;
    let about: Vec<_> = lines.take_while(|line| !line.is_empty()).filter_map(|line| line.split_once(':')).collect();
    let value = |name: &str| {
        let (_, value) = about.iter().find(|(label, _)| *label == name)?;
        Some(value.trim()).filter(|value| !value.is_empty())
    };
    let id = value("ID").filter(|id| id.len() <= LONGEST_NAME && !id.starts_with('-'))?;
    // Nothing of this means something to the shell.
    if !id.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=+".contains(c)) {
        return None;
    }
    // A file on this computer is unlocked as soon as the other run ends, and by nobody else.
    if value("Path").is_some_and(|path| path.starts_with("terraform.tfstate")) {
        return None;
    }
    let who = value("Who").map_or_else(|| "Somebody".into(), |who| one_line(who, LONGEST_NAME));
    let time = value("Created").filter(|time| time.ends_with("+0000 UTC")).and_then(timestamp::seconds);
    let time = time.and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds.try_into().ok()?)));
    let since = time.and_then(timestamp::day_and_clock).map(|time| format!(" {time}")).unwrap_or_default();
    let action = value("Operation").map(|name| name.trim_start_matches("OperationType").to_lowercase());
    let action = action.filter(|name| ["plan", "apply", "refresh"].contains(&name.as_str()));
    let action = action.map(|name| format!(" for “{name}”")).unwrap_or_default();
    Some(Help {
        text: format!(
            "{who} locked the state{since}{action}. Unlock it only if you are sure that this run is over, or the \
             state can be damaged."
        ),
        label: "Unlock",
        command: format!("{} force-unlock {}", start(command)?, id),
    })
}

/// The part of a command that says which Terraform works where.
fn start(command: &str) -> Option<&str> {
    let mut end = None;
    for word in command.split_whitespace() {
        // Each word is a part of the command itself.
        let after = word.as_ptr() as usize - command.as_ptr() as usize + word.len();
        let is_tool = matches!(file_name(word), "terraform" | "tofu" | "terragrunt");
        if end.is_none() && is_tool || end.is_some() && word.starts_with("-chdir=") {
            end = Some(after);
        } else if end.is_some() {
            break;
        }
    }
    // What was done before it isn’t to be done again.
    let start = command[..end?].trim_start();
    let is_simple = !start.contains(['|', ';', '&', '`', '$', '\n', '(']);
    // The end of a folder with a space in its name would be missing.
    let is_whole = start.matches(['\'', '"']).count().is_multiple_of(2);
    (is_simple && is_whole).then_some(start)
}
