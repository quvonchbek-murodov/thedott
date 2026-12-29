use std::sync::LazyLock;
use std::time::{Duration, UNIX_EPOCH};

use regex::Regex;

use crate::models::file_item::file_name;
use crate::services::pattern::built_in;
use crate::services::plain_text::one_line;
use crate::services::shell_integration::quoted;
use crate::services::{cluster_commands, timestamp};

const LONGEST_NAME: usize = 100;
/// More was printed long before the end.
const LAST_LINES: usize = 60;
/// Before these, there may have been a whole session.
const LAST_LINES_OF_LOGIN: usize = 8;

static TAKEN_PORT: LazyLock<Regex> = LazyLock::new(|| {
    built_in(r"(?i)address already in use|EADDRINUSE|port is already allocated|\bport \d+ is (already )?in use\b")
});
/// Times look similar, so there has to be an address or a space before the colon.
static PORT: LazyLock<Regex> = LazyLock::new(|| {
    built_in(r"(?i)(?:(?:\d+\.){3}\d+|\]|\*|::|\blocalhost|\s):(\d{2,5})\b|\bport (\d{2,5})\b|', (\d{2,5})\)")
});

/// The port is one of another computer or a container.
static RUNS_ELSEWHERE: LazyLock<Regex> = LazyLock::new(|| {
    built_in(
        r"(?x) \b(ssh|mosh|kubectl|vagrant|multipass|ansible|ansible-playbook)\b | \bDOCKER_(HOST|CONTEXT)=
        | \b(docker|podman)\b.*\s(exec|logs|attach|-H|--host|--context)\b",
    )
});

/// Git says how a new branch is pushed for the first time.
static UPSTREAM: LazyLock<Regex> =
    LazyLock::new(|| built_in(r"(?m)^\s*(git push --set-upstream [\w.][\w./-]* [\w\p{L}.][\w\p{L}./#+@-]*)\s*$"));
static BROKEN_SERVICE: LazyLock<Regex> = LazyLock::new(|| built_in(r"(?m)^Job for ([\w][\w@.:-]*) failed"));
static PACKAGE_LOCK: LazyLock<Regex> =
    LazyLock::new(|| built_in(r"Could not get lock /var/lib/\S+ It is held by process (\d+)(?: \(([\w.-]+)\))?"));
/// Older versions of git say it in another way.
static OTHER_WORKTREE: LazyLock<Regex> =
    LazyLock::new(|| built_in(r"(?m)^fatal: '([^'\n]+)' is already (?:used by worktree|checked out) at '(/[^'\n]*)'"));
/// Git says itself how to trust a folder.
static OTHER_OWNER: LazyLock<Regex> =
    LazyLock::new(|| built_in(r"(?m)^\s*(git config --global --add safe\.directory (?:'/[^'\n]+'|/[\w./@+-]+))\s*$"));
static STOPPED_DOCKER: LazyLock<Regex> = LazyLock::new(|| {
    built_in(r"(?i)(?:cannot connect to the docker daemon|failed to connect to the docker API) at unix://(/[^\s;]+)")
});
static AWS_SIGN_IN: LazyLock<Regex> = LazyLock::new(|| {
    built_in(
        r"The SSO session associated with this profile has expired|Token has expired and refresh failed|Error loading SSO Token",
    )
});
static AWS_PROFILE: LazyLock<Regex> =
    LazyLock::new(|| built_in(r"(?:\bAWS_PROFILE=|\baws\b.*\s--profile[ =])([\w.@+-]+)(?:\s|$)"));
/// The tools of Google and Azure say themselves how to sign in.
static CLOUD_SIGN_IN: LazyLock<Regex> = LazyLock::new(|| {
    built_in(r"(?m)^\s*(?:\$ )?((?:gcloud auth(?: application-default)? login|az login)(?: --[a-z-]+ [\w.:/-]+)*)\s*$")
});
/// It looks there if it knows no cluster at all.
const NO_CLUSTER: &str = "The connection to the server localhost:8080 was refused";

/// How routers, Windows and restricted shells answer a command they don’t know.
static REFUSED_EXEC: LazyLock<Regex> = LazyLock::new(|| {
    built_in(
        r"(?ix) \b(unknown|invalid|bad|unsupported|unrecognized|syntax\ error)\b.*\bexec\b
        | \bexec\b.*\b(not\ recognized|unrecognized|unknown|invalid|restricted|not\ allowed|not\ found)\b",
    )
});

/// Goes around the function that lets the app follow a login.
const PLAIN_LOGIN: &str = "command ssh ";

/// What helps after a command has failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Help {
    pub text: String,
    /// For the button that puts the command at the prompt.
    pub label: &'static str,
    pub command: String,
}

impl Help {
    pub fn is_plain_login(&self) -> bool {
        self.command.starts_with(PLAIN_LOGIN)
    }
}

/// Looks for what often goes wrong and is easily helped, given what the command has printed on this Mac or a server.
pub fn help(command: &str, output: &str, is_server: bool) -> Option<Help> {
    let other_shell = || {
        let shell = cluster_commands::missing_shell(command, output).filter(|shell| *shell != "sh")?;
        let (start, _) = command.trim().split_once(" -- ").filter(|(start, _)| is_simple(start))?;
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
        .or_else(|| port(command, output, is_server))
        .or_else(|| upstream(command, output))
        .or_else(|| other_worktree(command, output))
        .or_else(|| other_owner(command, output))
        .or_else(|| docker_rights(command, output))
        .or_else(|| stopped_docker(command, output, is_server))
        .or_else(|| sign_in(command, output, is_server))
        .or_else(|| no_cluster(command, output))
        .or_else(|| broken_service(command, output))
        .or_else(|| package_lock(command, output))
        .or_else(|| full_disk(command, output, is_server))
        .or_else(|| plain_login(command, output))
}

/// Routers and Windows can’t run what the app sends along to follow a login.
fn plain_login(command: &str, output: &str) -> Option<Help> {
    let command = command.trim();
    if !command.starts_with("ssh ") || !is_simple(command) {
        return None;
    }
    output.lines().rev().take(LAST_LINES_OF_LOGIN).find(|line| REFUSED_EXEC.is_match(line))?;
    let text =
        "This looks like a router or another host without a usual shell. You can log in without the app following.";
    Some(Help { text: text.into(), label: "Log in", command: format!("{PLAIN_LOGIN}{}", &command[4..]) })
}

/// Shows what has a port that the command wanted for itself.
fn port(command: &str, output: &str, is_server: bool) -> Option<Help> {
    if RUNS_ELSEWHERE.is_match(command) {
        return None;
    }
    let mut lines = output.lines().rev().take(LAST_LINES);
    // Some just take the next one.
    let goes_on = |line: &str| ["trying", "using", "instead"].iter().any(|word| line.to_lowercase().contains(word));
    let line = lines.find(|line| TAKEN_PORT.is_match(line) && !goes_on(line))?;
    let port: u16 = PORT.captures(line)?.iter().skip(1).flatten().next()?.as_str().parse().ok()?;
    let command = match (is_server, line.to_lowercase().contains("udp")) {
        (true, false) => format!("sudo ss -ltnp 'sport = :{port}'"),
        (true, true) => format!("sudo ss -lunp 'sport = :{port}'"),
        (false, false) => format!("lsof -nP -iTCP:{port} -sTCP:LISTEN"),
        (false, true) => format!("lsof -nP -iUDP:{port}"),
    };
    Some(Help { text: format!("Another program already listens on port {port}."), label: "Show it", command })
}

/// Puts what git has suggested for a new branch at the prompt.
fn upstream(command: &str, output: &str) -> Option<Help> {
    // It counts for the folder that git was in.
    let is_here = command.contains("git push") && !["cd ", "-C", "--git-dir"].iter().any(|word| command.contains(word));
    if !is_here || !output.contains("has no upstream branch") {
        return None;
    }
    let command = UPSTREAM.captures(output)?[1].to_string();
    Some(Help { text: "This branch isn’t on the server yet.".into(), label: "Push it", command })
}

fn docker_rights(command: &str, output: &str) -> Option<Help> {
    let is_refused = output.contains("permission denied while trying to connect to the") && output.contains("docker");
    let command = command.trim();
    if !is_refused || !command.starts_with("docker ") || !is_simple(command) {
        return None;
    }
    let text = "Your user may not use Docker here. Only root and the members of the group docker may.";
    Some(Help { text: text.into(), label: "Use sudo", command: format!("sudo {command}") })
}

/// Git lets only one folder have a branch, and agents often have one of their own.
fn other_worktree(command: &str, output: &str) -> Option<Help> {
    let found = OTHER_WORKTREE.captures(output).filter(|_| !RUNS_ELSEWHERE.is_match(command))?;
    let (branch, folder) = (one_line(&found[1], LONGEST_NAME), &found[2]);
    let text = format!("The branch {branch} is open in another worktree, and can only be in one.");
    Some(Help { text, label: "Go there", command: format!("cd {}", quoted(folder)) })
}

fn other_owner(command: &str, output: &str) -> Option<Help> {
    if !output.contains("detected dubious ownership in repository") || RUNS_ELSEWHERE.is_match(command) {
        return None;
    }
    let trust = &OTHER_OWNER.captures(output)?[1];
    // The settings of root are others.
    let start = if command.trim().starts_with("sudo ") { "sudo " } else { "" };
    let text = "This repository belongs to another user, whose settings could run programs as you. Trust it only if you \
                know who made it.";
    Some(Help { text: text.into(), label: "Trust it", command: format!("{start}{trust}") })
}

/// The socket tells which program should have been there.
fn stopped_docker(command: &str, output: &str, is_server: bool) -> Option<Help> {
    let socket = &STOPPED_DOCKER.captures(output).filter(|_| !RUNS_ELSEWHERE.is_match(command))?[1];
    let command = match is_server {
        true if socket.starts_with("/run/user/") => "systemctl --user start docker",
        true => "sudo systemctl start docker",
        false if socket.contains("/.orbstack/") => "open -a OrbStack",
        false if socket.contains("/.colima/default/") => "colima start",
        false if socket.contains("/.docker/run/") => "open -a Docker",
        false => return None,
    };
    Some(Help { text: "Docker isn’t running.".into(), label: "Start it", command: command.into() })
}

/// Other tools fail too if the sign-in at a cloud has expired, such as Terraform.
fn sign_in(command: &str, output: &str, is_server: bool) -> Option<Help> {
    if RUNS_ELSEWHERE.is_match(command) && !command.trim().starts_with("kubectl ") {
        return None;
    }
    let (cloud, command) = if AWS_SIGN_IN.is_match(output) {
        let profile =
            AWS_PROFILE.captures(command).map(|found| format!(" --profile {}", &found[1])).unwrap_or_default();
        // A server has no browser, and one on this Mac couldn’t report back to it.
        let device = if is_server { " --use-device-code" } else { "" };
        ("AWS", format!("aws sso login{profile}{device}"))
    } else {
        let command = CLOUD_SIGN_IN.captures(output)?[1].to_string();
        (if command.starts_with("az") { "Azure" } else { "Google Cloud" }, command)
    };
    Some(Help { text: format!("Your sign-in at {cloud} has expired."), label: "Sign in", command })
}

fn no_cluster(command: &str, output: &str) -> Option<Help> {
    if !output.contains(NO_CLUSTER) || RUNS_ELSEWHERE.is_match(command) && !command.trim().starts_with("kubectl ") {
        return None;
    }
    let text = "No cluster is chosen, so kubectl looked for one on this computer.";
    Some(Help { text: text.into(), label: "Show clusters", command: "kubectl config get-contexts".into() })
}

/// Systemd only says where the reason can be read.
fn broken_service(command: &str, output: &str) -> Option<Help> {
    if RUNS_ELSEWHERE.is_match(command) {
        return None;
    }
    let service = &BROKEN_SERVICE.captures(output)?[1];
    let start = if command.contains("sudo ") { "sudo " } else { "" };
    let scope = if command.contains("--user") { "--user " } else { "" };
    let command = format!("{start}journalctl {scope}-u {service} -n 50 --no-pager");
    Some(Help { text: format!("{service} didn’t start. Its log says why."), label: "Show log", command })
}

fn package_lock(command: &str, output: &str) -> Option<Help> {
    let lock = PACKAGE_LOCK.captures(output).filter(|_| !RUNS_ELSEWHERE.is_match(command))?;
    let name = lock.get(2).map_or_else(String::new, |name| format!(" ({})", name.as_str()));
    let text = format!(
        "Another program{name} is installing packages. Often it is the automatic update, which ends by itself. Don’t \
         delete the lock."
    );
    Some(Help { text, label: "Show it", command: format!("ps -o pid,etime,args -p {}", &lock[1]) })
}

/// A disk can also be full because it has too many files.
fn full_disk(command: &str, output: &str, is_server: bool) -> Option<Help> {
    if !output.contains("No space left on device") || RUNS_ELSEWHERE.is_match(command) {
        return None;
    }
    let text =
        "A disk is full, or has too many files. “What Takes Up Space…” in the Terminal menu finds what is large.";
    // On a Mac, one table has both.
    let command = if is_server { "df -h; df -i" } else { "df -h" };
    Some(Help { text: text.into(), label: "Show disks", command: command.into() })
}

/// Helm waits for a run that was stopped halfway, and nothing ends that by itself.
fn pending(command: &str, output: &str) -> Option<Help> {
    if !output.contains("another operation (install/upgrade/rollback) is in progress") {
        return None;
    }
    let (start, options) = split_at_tool(command, &["helm"])?;
    let options = options.replace("2>&1", "");
    // Options after these would be those of another command.
    if options.contains([';', '&', '\n']) {
        return None;
    }
    let mut list = format!("{start} list --pending --all-namespaces");
    let mut words = options.split_whitespace();
    while let Some(word) = words.next() {
        let value = match word {
            "--kube-context" | "--kubeconfig" => words.next()?,
            _ if word.starts_with("--kube-context=") || word.starts_with("--kubeconfig=") => "",
            // The cluster is told in another way, perhaps with a password.
            _ if word.starts_with("--kube-") => return None,
            _ => continue,
        };
        // It would be another cluster without what the shell makes of it.
        if [word, value].iter().any(|word| word.contains(['`', '$', '\'', '"', '\\', '|'])) {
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
        command: format!("{} force-unlock {}", terraform(command)?, id),
    })
}

/// The part of a command that says which Terraform works where.
fn terraform(command: &str) -> Option<String> {
    let (start, options) = split_at_tool(command, &["terraform", "tofu", "terragrunt"])?;
    let folder = options.split_whitespace().next().filter(|word| word.starts_with("-chdir="));
    let start = folder.map_or_else(|| start.into(), |folder| format!("{start} {folder}"));
    is_simple(&start).then_some(start)
}

/// A command up to the name of the tool that it runs, and the rest. What comes before the name can matter, such as a
/// variable, but nothing that would be done again.
fn split_at_tool<'a>(command: &'a str, tools: &[&str]) -> Option<(&'a str, &'a str)> {
    let command = command.trim();
    let mut before = None;
    for word in command.split_whitespace() {
        // A folder can have the same name.
        let is_run = before.is_none_or(|before: &str| {
            ["sudo", "time", "env", "--"].contains(&before) || before.contains('=') && !before.starts_with('-')
        });
        if is_run && tools.contains(&file_name(word)) {
            // Each word is a part of the command itself.
            let after = word.as_ptr() as usize - command.as_ptr() as usize + word.len();
            return Some(command.split_at(after)).filter(|(start, _)| is_simple(start));
        }
        before = Some(word);
    }
    None
}

/// Whether the start of a command does nothing by itself.
fn is_simple(start: &str) -> bool {
    // The end of a folder with a space in its name would be missing.
    let is_whole = start.matches(['\'', '"']).count().is_multiple_of(2);
    is_whole && !start.contains(['|', ';', '&', '`', '$', '\n', '('])
}
