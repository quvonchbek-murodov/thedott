use std::sync::LazyLock;
use std::time::{Duration, UNIX_EPOCH};

use regex::Regex;

use crate::models::file_item::file_name;
use crate::services::plain_text::one_line;
use crate::services::review_hints::pattern;
use crate::services::{cluster_commands, timestamp};

const LONGEST_NAME: usize = 100;
/// More was printed long before the end.
const LAST_LINES: usize = 60;

static TAKEN_PORT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?i)address already in use|EADDRINUSE|port is already allocated|\bport \d+ is (already )?in use\b")
});
/// Times look similar, so there has to be an address or a space before the colon.
static PORT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?i)(?:(?:\d+\.){3}\d+|\]|\*|::|\blocalhost|\s):(\d{2,5})\b|\bport (\d{2,5})\b|', (\d{2,5})\)")
});

/// What helps after a command has failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Help {
    pub text: String,
    /// For the button that puts the command at the prompt.
    pub label: &'static str,
    pub command: String,
}

/// Looks for what often goes wrong and is easily helped, given what the command has printed on this Mac or a server.
pub fn help(command: &str, output: &str, is_server: bool) -> Option<Help> {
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
    other_shell()
        .or_else(debug)
        .or_else(|| unlock(command, output))
        .or_else(|| pending(command, output))
        .or_else(|| port(output, is_server))
}

/// Shows what has a port that the command wanted for itself.
fn port(output: &str, is_server: bool) -> Option<Help> {
    let mut lines = output.lines().rev().take(LAST_LINES);
    // Some just take the next one.
    let line = lines.find(|line| TAKEN_PORT.is_match(line) && !line.to_lowercase().contains("trying"))?;
    let port: u16 = PORT.captures(line)?.iter().skip(1).flatten().next()?.as_str().parse().ok()?;
    let command = match is_server {
        true => format!("sudo ss -ltnp 'sport = :{port}'"),
        false => format!("lsof -nP -iTCP:{port} -sTCP:LISTEN"),
    };
    Some(Help { text: format!("Another program already listens on port {port}."), label: "Show it", command })
}

/// Helm waits for a run that was stopped halfway, and nothing ends that by itself.
fn pending(command: &str, output: &str) -> Option<Help> {
    if !output.contains("another operation (install/upgrade/rollback) is in progress") {
        return None;
    }
    let mut words = command.split_whitespace().skip_while(|word| file_name(word) != "helm");
    let mut list = format!("{} list --pending --all-namespaces", words.next()?);
    while let Some(word) = words.next() {
        let value = match word {
            "--kube-context" | "--kubeconfig" => words.next()?,
            _ if word.starts_with("--kube-context=") || word.starts_with("--kubeconfig=") => "",
            _ => continue,
        };
        // It would be another cluster without what the shell makes of it.
        if [word, value].iter().any(|word| word.contains(['`', '$', '\'', '"', '\\', ';', '|', '&'])) {
            return None;
        }
        list = format!("{list} {word} {value}").trim_end().into();
    }
    let text = "Another run of Helm still goes on or was stopped halfway. If nobody is deploying, “helm rollback” to the \
                last version that worked frees the release.";
    Some(Help { text: text.into(), label: "Show it", command: list })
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
