use std::collections::BTreeSet;

use crate::models::file_item::file_name;
use crate::services::{cloud_commands, cluster_commands};

/// Run another command, given after their own options.
const WRAPPERS: [&str; 22] = [
    "sudo",
    "doas",
    "env",
    "time",
    "nohup",
    "nice",
    "ionice",
    "exec",
    "command",
    "xargs",
    "parallel",
    "watch",
    "timeout",
    "builtin",
    "stdbuf",
    "setsid",
    "caffeinate",
    "busybox",
    "flock",
    "chroot",
    "nsenter",
    "strace",
];
pub(super) const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "ksh", "fish"];
/// Options of `find` that are followed by a command.
const RUNS: [&str; 4] = ["-exec", "-execdir", "-ok", "-okdir"];
/// Options of `ssh` that are followed by a value.
const SSH_OPTIONS: &str = "BbcDEeFIiJLlmOoPpQRSWw";
/// Of `docker exec`, the same.
const EXEC_OPTIONS: &str = "euw";
const LONG_EXEC_OPTIONS: [&str; 6] = ["--env", "--env-file", "--user", "--workdir", "--detach-keys", "--index"];
const LONG_SUDO_OPTIONS: [&str; 6] = ["--user", "--group", "--host", "--prompt", "--chdir", "--chroot"];
const LONG_XARGS_OPTIONS: [&str; 5] = ["--max-args", "--max-procs", "--max-chars", "--delimiter", "--arg-file"];
const LONG_PARALLEL_OPTIONS: [&str; 8] =
    ["--jobs", "--max-args", "--arg-file", "--colsep", "--delimiter", "--joblog", "--timeout", "--retries"];
/// Kinds of things that `docker` manages, named before what to do with them.
const CONTAINER_GROUPS: [&str; 14] = [
    "container",
    "image",
    "volume",
    "network",
    "system",
    "builder",
    "buildx",
    "compose",
    "stack",
    "service",
    "pod",
    "secret",
    "config",
    "node",
];
const DATABASES: [&str; 6] = ["mysql", "mariadb", "psql", "sqlite3", "clickhouse-client", "mongosh"];
const DELETES_DATA: &str = "It deletes data.";
/// A command can hold others, such as `sh -c 'sudo sh -c …'`.
const MAX_DEPTH: usize = 4;

/// Which login a command works with, such as the context of a cluster or a profile of a cloud.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Named(String),
    /// The one that is chosen at the moment.
    Current,
    /// It can’t be told without running the command, for example because of a variable.
    Unknown,
}

/// What a command could break, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AimedRisk {
    pub risk: &'static str,
    pub target: Target,
}

/// Whether a command is there to type others into it, such as `docker exec -it web sh` or `sudo -i`.
pub fn opens_shell(command: &str) -> bool {
    let words: Vec<_> = command.split_whitespace().map(file_name).collect();
    let (first, last) = (words.first().copied().unwrap_or_default(), words.last().copied().unwrap_or_default());
    let is_shell = |word: &str| SHELLS.contains(&word) || word == "ash" || word == "su";
    ["ssh", "su"].contains(&first) || is_shell(last) || first == "sudo" && ["-i", "-s", "-"].contains(&last)
}

/// Whether one of these would work with one of the logins, or could.
pub fn may_reach(risks: &[AimedRisk], names: &BTreeSet<String>) -> bool {
    !names.is_empty()
        && risks.iter().any(|risk| match &risk.target {
            Target::Named(name) => names.contains(name),
            Target::Current | Target::Unknown => true,
        })
}

/// What a command could break, or `None` if it looks harmless. This helps against mistakes, not against intent: there
/// are always ways to write a command that aren’t seen here.
pub fn risk(command: &str) -> Option<&'static str> {
    risk_within(command, MAX_DEPTH)
}

fn risk_within(command: &str, depth: usize) -> Option<&'static str> {
    let depth = depth.checked_sub(1)?;
    let commands = commands(command);
    let is_risky = commands.iter().find_map(|words| risk_of(words, depth));
    let is_piped = command.replace("||", "").contains('|');
    let is_told = || is_piped && commands.windows(2).any(|pair| is_told_to_delete(&pair[0], &pair[1]));
    is_risky.or_else(|| is_told().then_some(DELETES_DATA))
}

/// As in `echo 'DROP TABLE orders' | docker exec -i db psql`. In a line with a pipe, the commands may also only follow each
/// other, which is rare for these.
fn is_told_to_delete(first: &[String], second: &[String]) -> bool {
    let name = without_wrappers(first).first().map_or("", |name| file_name(name));
    matches!(name, "echo" | "printf")
        && second.iter().any(|word| DATABASES.contains(&file_name(word)))
        && deletes_data(&first.join(" "))
}

/// All commands in a line with their words, also those that another program is given to run. Those get the words in front
/// of that program too, such as `sudo` or `AWS_PROFILE=prod`.
pub(super) fn all_commands(line: &str) -> Vec<Vec<String>> {
    fn add(words: Vec<String>, depth: usize, found: &mut Vec<Vec<String>>) {
        let command = without_wrappers(&words);
        let before = &words[..words.len() - command.len()];
        let (name, arguments) = command.split_first().map_or(("", command), |(name, rest)| (file_name(name), rest));
        let inside = match name {
            _ if depth <= 1 => Vec::new(),
            "eval" => commands(&arguments.join(" ")),
            "find" => {
                let run = arguments.iter().position(|argument| RUNS.contains(&argument.as_str()));
                run.map(|run| arguments[run + 1..].to_vec()).into_iter().collect()
            }
            "aws-vault" => {
                let run = cloud_commands::vault_command(arguments);
                let run = run.map(|(profile, inside)| [&[format!("AWS_PROFILE={profile}")], inside].concat());
                run.into_iter().collect()
            }
            name if SHELLS.contains(&name) => shell_script(arguments).map(commands).unwrap_or_default(),
            _ => Vec::new(),
        };
        let inside: Vec<_> = inside.into_iter().map(|inside| [before, &inside].concat()).collect();
        if inside.is_empty() || name == "find" {
            found.push(words);
        }
        for words in inside {
            add(words, depth - 1, found);
        }
    }
    let mut found = Vec::new();
    for words in commands(line) {
        add(words, MAX_DEPTH, &mut found);
    }
    found
}

fn shell_script(arguments: &[String]) -> Option<&str> {
    arguments.iter().skip_while(|argument| !is_script_option(argument)).nth(1).map(String::as_str)
}

pub(super) fn risk_of(words: &[String], depth: usize) -> Option<&'static str> {
    let all = words;
    let words = without_wrappers(words);
    let overwrites = "It overwrites a disk.";
    if writes_to_disk(all) {
        return Some(overwrites);
    }
    // Then nobody sees how many files these are.
    let is_from_list =
        all[..all.len() - words.len()].iter().any(|word| matches!(file_name(word), "xargs" | "parallel"));
    let (name, arguments) = words.split_first()?;
    // Some of them also take the whole command as one word, such as `parallel`, `watch` and `flock -c`.
    if words.len() < all.len() && name.contains(char::is_whitespace) {
        return risk_within(&if is_from_list { format!("parallel {name}") } else { name.clone() }, depth);
    }
    let name = name.rsplit('/').next().unwrap_or(name);
    let has = |wanted: &[&str]| arguments.iter().any(|argument| wanted.contains(&argument.as_str()));
    // Options with one dash can be put together, as in `-rf`.
    let has_flag = |flag: char| {
        arguments
            .iter()
            .any(|argument| argument.starts_with('-') && !argument.starts_with("--") && argument.contains(flag))
    };
    let first = plain_words(name, arguments).next().unwrap_or_default();
    let is_recursive = has_flag('r') || has_flag('R') || has(&["--recursive"]);
    let deletes = "It deletes files for good.";
    let stops = "It stops something that may be in use.";
    let cuts_off = "It can cut the connection to the server.";
    match name {
        name if SHELLS.contains(&name) || matches!(name, "su" | "runuser") => {
            risk_within(shell_script(arguments)?, depth)
        }
        "ssh" => risk_within(&ssh_command(arguments)?.join(" "), depth),
        "eval" => risk_within(&arguments.join(" "), depth),
        "aws-vault" => risk_of(cloud_commands::vault_command(arguments)?.1, depth.checked_sub(1)?),
        "docker" | "podman" | "docker-compose" => match container_command(name, arguments) {
            Some(inside) => risk_of(inside, depth.checked_sub(1)?),
            None => container_risk(name, arguments),
        },
        _ if has(&["--help"]) => None,
        "rm" if is_recursive
            || is_from_list
            || has_flag('f')
            || has(&["--force"])
            || arguments.iter().any(|a| a.contains('*')) =>
        {
            Some(deletes)
        }
        "find" => {
            let run = arguments.iter().position(|argument| RUNS.contains(&argument.as_str()));
            let inside = run.map(|index| without_wrappers(&arguments[index + 1..]));
            has(&["-delete"]).then_some(deletes).or_else(|| match inside {
                Some([program, ..]) if file_name(program) == "rm" => Some(deletes),
                Some(rest) => risk_of(rest, depth.checked_sub(1)?),
                None => None,
            })
        }
        "rsync" if has_flag('n') || has(&["--dry-run"]) => None,
        "rsync" if arguments.iter().any(|argument| argument.starts_with("--delete")) => Some(deletes),
        "shred" | "truncate" => Some(deletes),
        // The target may be in a variable.
        "dd" if arguments
            .iter()
            .filter_map(|argument| argument.strip_prefix("of="))
            .any(|target| is_disk(target) || target.contains('$')) =>
        {
            Some(overwrites)
        }
        "tee" | "cp" if arguments.iter().any(|argument| is_disk(argument)) => {
            // Reading one is fine.
            (name == "tee" || arguments.last().is_some_and(|target| is_disk(target))).then_some(overwrites)
        }
        // These only show something.
        "fdisk" | "gdisk" | "sfdisk" if has_flag('l') || has(&["--list", "-d", "--dump", "-J", "--json"]) => None,
        "parted" if has_flag('l') || has(&["--list"]) || arguments.len() < 4 && has(&["print"]) => None,
        "wipefs" if !has_flag('a') && !has_flag('o') && !has(&["--all", "--offset"]) => None,
        "sgdisk"
            if arguments.iter().all(|argument| !argument.starts_with('-') || matches!(&**argument, "-p" | "-v")) =>
        {
            None
        }
        "wipefs" | "fdisk" | "sfdisk" | "parted" | "gdisk" | "sgdisk" | "blkdiscard" | "mkswap" => Some(overwrites),
        "cryptsetup" if has(&["luksFormat", "luksErase", "erase"]) => Some(overwrites),
        "mdadm" if has(&["--zero-superblock"]) => Some(overwrites),
        "diskutil"
            if arguments.iter().any(|argument| {
                let argument = argument.to_lowercase();
                ["erase", "partitiondisk", "zerodisk", "randomdisk", "secureerase", "deletecontainer", "deletevolume"]
                    .iter()
                    .any(|start| argument.starts_with(start))
            }) =>
        {
            Some(overwrites)
        }
        "zfs" | "zpool" if matches!(first, "destroy" | "rollback" | "labelclear") => Some("It deletes data."),
        "lvremove" | "vgremove" | "pvremove" => Some("It deletes data."),
        name if name.starts_with("mkfs") => Some(overwrites),
        "shutdown" if has(&["-c"]) => None,
        "shutdown" | "reboot" | "halt" | "poweroff" => Some("It turns the server off or restarts it."),
        "init" | "telinit" if matches!(first, "0" | "6") => Some("It turns the server off or restarts it."),
        "systemctl" if has(&["reboot", "poweroff", "halt", "kexec"]) => Some("It turns the server off or restarts it."),
        "systemctl"
            if has(&[
                "stop",
                "restart",
                "try-restart",
                "reload-or-restart",
                "try-reload-or-restart",
                "disable",
                "mask",
                "kill",
                "isolate",
            ]) =>
        {
            Some(stops)
        }
        "service" | "rc-service" if has(&["stop", "restart", "onestop", "onerestart"]) => Some(stops),
        "rc-update" if matches!(first, "del" | "delete") => Some(stops),
        _ if words[0].contains("/init.d/") && has(&["stop", "restart"]) => Some(stops),
        "launchctl" if matches!(first, "bootout" | "unload" | "remove" | "kill" | "stop") => Some(stops),
        "kill" | "killall" | "pkill" if !has_flag('l') && !has(&["-0"]) && !arguments.is_empty() => Some(stops),
        "chmod" | "chown" | "chgrp" if has_flag('R') || has(&["--recursive"]) => {
            Some("It changes who can use many files at once.")
        }
        "git" => git_risk(first, arguments),
        "apt" | "apt-get" | "dnf" | "yum" | "zypper" | "apk" | "pacman" | "pkg"
            if matches!(
                first,
                "remove" | "purge" | "autoremove" | "erase" | "del" | "delete" | "dist-upgrade" | "full-upgrade"
            ) =>
        {
            Some("It removes or replaces installed software.")
        }
        "pacman" if has_flag('R') || has(&["--remove"]) => Some("It removes or replaces installed software."),
        "userdel" | "deluser" | "groupdel" => Some("It removes a user or group."),
        "crontab" if has_flag('r') => Some("It deletes all cron jobs of this user."),
        "ip" if has(&["down"]) && has(&["link", "l"])
            || has(&["flush"]) && has(&["addr", "address", "a", "route", "r"])
            || has(&["del", "delete"]) && has(&["default"]) =>
        {
            Some(cuts_off)
        }
        "ifconfig" | "nmcli" if has(&["down", "off"]) => Some(cuts_off),
        "ifdown" => Some(cuts_off),
        "iptables" | "ip6tables" | "nft"
            if has_flag('F') || has_flag('P') || has(&["--flush", "--policy"]) || first == "flush" =>
        {
            Some("It changes the firewall, which can lock you out.")
        }
        "ufw" if matches!(first, "enable" | "disable" | "reset" | "deny") => {
            Some("It changes the firewall, which can lock you out.")
        }
        "redis-cli"
            if arguments.iter().any(|argument| matches!(argument.to_lowercase().as_str(), "flushall" | "flushdb")) =>
        {
            Some(DELETES_DATA)
        }
        "dropdb" => Some(DELETES_DATA),
        "gh" if plain_words(name, arguments).nth(1) == Some("delete") => Some("It deletes something on GitHub."),
        name if DATABASES.contains(&name) => {
            arguments.iter().any(|argument| deletes_data(argument)).then_some(DELETES_DATA)
        }
        _ => cluster_commands::risk_of(name, arguments).or_else(|| cloud_commands::risk_of(name, arguments)),
    }
}

fn is_script_option(argument: &str) -> bool {
    argument.starts_with('-') && !argument.starts_with("--") && argument.ends_with('c')
}

/// The arguments that are neither options nor their values.
pub(super) fn plain_words<'a>(name: &str, arguments: &'a [String]) -> impl Iterator<Item = &'a str> {
    let with_value: &[&str] = match name {
        "git" => &["-C", "-c", "--git-dir", "--work-tree", "--namespace"],
        "apt" | "apt-get" => &["-t", "--target-release", "--default-release", "-o", "--option", "-c", "--config-file"],
        "dnf" | "yum" => {
            &["--enablerepo", "--disablerepo", "--repo", "--releasever", "--installroot", "-c", "--config"]
        }
        "helm" => &[
            "-n",
            "--namespace",
            "--kube-context",
            "--kubeconfig",
            "--kube-token",
            "--kube-apiserver",
            "--kube-as-user",
            "--kube-as-group",
            "--kube-ca-file",
            "--kube-tls-server-name",
        ],
        "kubectl" => &[
            "-n",
            "--namespace",
            "--context",
            "--cluster",
            "--user",
            "--kubeconfig",
            "-s",
            "--server",
            "--token",
            "--as",
            "--as-group",
            "--request-timeout",
            "--cache-dir",
            "-v",
            "-l",
            "--selector",
            "-o",
            "--output",
            "--tls-server-name",
            "--certificate-authority",
            "--client-certificate",
            "--client-key",
        ],
        "aws" => &[
            "--profile",
            "--region",
            "--output",
            "--endpoint-url",
            "--query",
            "--color",
            "--ca-bundle",
            "--cli-read-timeout",
            "--cli-connect-timeout",
            "--cli-binary-format",
        ],
        "eksctl" => &["-p", "--profile", "-r", "--region", "-n", "--name", "-f", "--config-file", "--cluster", "-v"],
        "serverless" | "sls" => &["-s", "--stage", "-r", "--region", "--aws-profile", "-c", "--config", "--param"],
        "terragrunt" => &["--terragrunt-working-dir", "--working-dir"],
        "pulumi" => &["-s", "--stack", "-C", "--cwd"],
        "docker" | "podman" | "docker-compose" => &[
            "-c",
            "--context",
            "-H",
            "--host",
            "-f",
            "--file",
            "-p",
            "--project-name",
            "--project-directory",
            "--profile",
            "--env-file",
            "--ansi",
            "--progress",
            "--parallel",
            "-l",
            "--log-level",
            "--config",
            "--tlscacert",
            "--tlscert",
            "--tlskey",
        ],
        _ => &[],
    };
    let mut is_value = false;
    arguments.iter().map(String::as_str).filter(move |argument| {
        let is_plain = !is_value && !argument.starts_with('-');
        is_value = !is_value && with_value.contains(argument);
        is_plain
    })
}

fn container_risk(name: &str, arguments: &[String]) -> Option<&'static str> {
    let mut words = plain_words(name, arguments);
    let first = words.next()?;
    // What comes after the action is a name, which can look like one.
    let action = if CONTAINER_GROUPS.contains(&first) { words.next()? } else { first };
    match action {
        "rm" | "rmi" | "remove" | "prune" | "down" => Some("It deletes containers, images or volumes."),
        "stop" | "kill" | "restart" | "pause" => Some("It stops something that may be in use."),
        _ => None,
    }
}

/// What `docker exec` runs in a container that is there already.
fn container_command<'a>(name: &str, arguments: &'a [String]) -> Option<&'a [String]> {
    let mut words = plain_words(name, arguments);
    let first = words.next()?;
    let action = if CONTAINER_GROUPS.contains(&first) { words.next()? } else { first };
    if action != "exec" {
        return None;
    }
    let rest = &arguments[arguments.iter().position(|argument| argument == "exec")? + 1..];
    without_options(rest, EXEC_OPTIONS, &LONG_EXEC_OPTIONS)?.get(1..)
}

/// Whether the word after an option is its value. Several with one dash can be put together, as in `-itu root`, and the
/// value can be a part of the same word, as in `-uroot`.
fn takes_next(option: &str, with_value: &str, long: &[&str]) -> bool {
    if option.starts_with("--") {
        return long.contains(&option);
    }
    let Some(flags) = option.strip_prefix('-') else { return false };
    flags.find(|flag| with_value.contains(flag)).is_some_and(|place| place + 1 == flags.len())
}

/// Leaves out the options at the beginning, with their values.
fn without_options<'a>(mut words: &'a [String], with_value: &str, long: &[&str]) -> Option<&'a [String]> {
    while let Some((option, others)) = words.split_first().filter(|(option, _)| option.starts_with('-')) {
        words = if takes_next(option, with_value, long) { others.get(1..)? } else { others };
    }
    Some(words)
}

/// What `ssh` runs on the server. It puts the words together again, and the shell there splits them once more.
fn ssh_command(arguments: &[String]) -> Option<&[String]> {
    let after_host = without_options(arguments, SSH_OPTIONS, &[])?.get(1..)?;
    // Options can also come after the host.
    without_options(after_host, SSH_OPTIONS, &[]).filter(|command| !command.is_empty())
}

/// Whether what a command prints goes to a disk, past its file system.
fn writes_to_disk(words: &[String]) -> bool {
    words.iter().enumerate().any(|(index, word)| {
        let Some((before, target)) = word.split_once('>') else { return false };
        let target = target.trim_start_matches(['>', '|']);
        let target = if target.is_empty() { words.get(index + 1).map_or("", String::as_str) } else { target };
        !before.contains(char::is_whitespace) && is_disk(target)
    })
}

fn is_disk(path: &str) -> bool {
    const DISKS: [&str; 13] =
        ["sd", "hd", "vd", "xvd", "nvme", "mmcblk", "disk", "rdisk", "dm-", "md", "mapper/", "loop", "$"];
    path.strip_prefix("/dev/").is_some_and(|name| DISKS.iter().any(|start| name.starts_with(start)))
}

fn git_risk(first: &str, arguments: &[String]) -> Option<&'static str> {
    let has = |wanted: &str| arguments.iter().any(|argument| argument == wanted);
    let has_flag = |flag: char| {
        let is_flag = |argument: &String| argument.starts_with('-') && !argument.starts_with("--");
        arguments.iter().any(|argument| is_flag(argument) && argument.contains(flag))
    };
    let is_forced = has_flag('f') || arguments.iter().any(|argument| argument.starts_with("--force"));
    let second = plain_words("git", arguments).nth(1);
    match first {
        "clean" | "push" if has("--dry-run") || has_flag('n') => None,
        "checkout" if has("--") || has(".") || is_forced => Some("It throws away changes that aren’t committed."),
        "switch" if is_forced || has("--discard-changes") => Some("It throws away changes that aren’t committed."),
        // By itself, this one only takes back what is staged.
        "restore" if !(has("--staged") || has_flag('S')) || has("--worktree") || has_flag('W') => {
            Some("It throws away changes that aren’t committed.")
        }
        "stash" if matches!(second, Some("drop" | "clear")) => Some("It throws away changes that aren’t committed."),
        "worktree" if second == Some("remove") && is_forced => Some("It throws away changes that aren’t committed."),
        "branch" if has_flag('D') || is_forced && (has_flag('d') || has("--delete")) => {
            Some("It deletes a branch, even if it isn’t merged.")
        }
        "reset" if has("--hard") => Some("It throws away changes that aren’t committed."),
        "clean" if is_forced => Some("It throws away files that aren’t committed."),
        // `:main` deletes a branch, and `+main` replaces it.
        "push"
            if is_forced
                || has_flag('d')
                || has("--delete")
                || has("--mirror")
                || arguments.iter().any(|argument| argument.starts_with([':', '+']) && argument.len() > 1) =>
        {
            Some("It replaces what others may already use.")
        }
        _ => None,
    }
}

fn deletes_data(statements: &str) -> bool {
    let deletes = |statement: &str| {
        let is_separator = |c: char| !c.is_alphanumeric() && c != '_';
        let words = statement.split(is_separator).filter(|word| !word.is_empty());
        let words: Vec<String> = words.map(str::to_uppercase).collect();
        let has = |word: &str| words.iter().any(|other| other == word);
        // As in `ON DELETE CASCADE`, `FOR UPDATE` and `ON CONFLICT DO UPDATE`.
        let is_part = |index: usize| index > 0 && matches!(&*words[index - 1], "ON" | "FOR" | "DO" | "KEY");
        let changes = |(index, word): (usize, &String)| matches!(&**word, "DELETE" | "UPDATE") && !is_part(index);
        // A statement has several words, unlike the name of a file such as `update.sql`.
        statement.trim().contains(char::is_whitespace)
            && (has("DROP") || has("TRUNCATE") || !has("WHERE") && words.iter().enumerate().any(changes))
    };
    statements.split(';').any(deletes)
        || ["dropDatabase", "deleteMany({})", "remove({})"].iter().any(|call| statements.contains(call))
}

/// Leaves out `sudo -u name`, `VALUE=1` and the like.
pub(super) fn without_wrappers(mut words: &[String]) -> &[String] {
    while let Some((first, rest)) = words.split_first() {
        let is_value = first
            .split_once('=')
            .is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        // Words of the language itself, and what opens a group.
        let is_syntax =
            matches!(first.as_str(), "if" | "elif" | "then" | "else" | "do" | "while" | "until" | "!" | "{");
        if is_value || is_syntax {
            words = rest;
            continue;
        }
        let name = first.rsplit('/').next().unwrap_or(first);
        if !WRAPPERS.contains(&name) {
            break;
        }
        // This only says where a program is.
        if name == "command" && rest.first().is_some_and(|option| matches!(&**option, "-v" | "-V")) {
            return rest;
        }
        words = rest;
        // How long, which lock and which folder.
        let mut has_own_word = matches!(name, "timeout" | "flock" | "chroot");
        while let Some((option, rest)) = words.split_first() {
            let takes_value = match name {
                "sudo" | "doas" => takes_next(option, "ughpCDRT", &LONG_SUDO_OPTIONS),
                "env" => takes_next(option, "uCS", &["--unset", "--chdir", "--split-string"]),
                "nice" | "watch" => takes_next(option, "n", &["--adjustment", "--interval"]),
                "ionice" => takes_next(option, "cnp", &["--class", "--classdata", "--pid"]),
                "xargs" => takes_next(option, "nPILdasE", &LONG_XARGS_OPTIONS),
                "parallel" => takes_next(option, "jnNaICS", &LONG_PARALLEL_OPTIONS),
                "timeout" => takes_next(option, "ks", &["--kill-after", "--signal"]),
                "stdbuf" => takes_next(option, "ioe", &["--input", "--output", "--error"]),
                "flock" => takes_next(option, "wE", &["--wait", "--timeout", "--conflict-exit-code"]),
                "chroot" => takes_next(option, "ugG", &["--userspec", "--groups"]),
                "nsenter" => takes_next(option, "tSG", &["--target", "--setuid", "--setgid"]),
                "strace" => takes_next(option, "abeEIoOpPsSuUX", &[]),
                "caffeinate" => takes_next(option, "tw", &[]),
                _ => false,
            };
            if !option.starts_with('-') && !std::mem::take(&mut has_own_word) {
                break;
            }
            words = if takes_value { rest.get(1..).unwrap_or_default() } else { rest };
        }
    }
    words
}

/// What stands in a word for what a command inside it prints.
const PRINTED: &str = "$()";

/// A command that waits until those inside `$(…)`, `` `…` `` or `(…)` have ended.
struct Outer {
    end: char,
    quote: Option<char>,
    words: Vec<String>,
    word: Option<String>,
    is_printed: bool,
}

/// Splits a line into its commands and their words, with the quotes taken off. Commands inside `$(…)` count too.
fn commands(line: &str) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut around: Vec<Outer> = Vec::new();
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        let end = around.last().map(|outer| outer.end);
        let opens = match (quote, character) {
            (Some('\''), _) => None,
            (_, '`') if end != Some('`') => Some('`'),
            (_, '$') if characters.next_if_eq(&'(').is_some() => Some(')'),
            (None, '(') => Some(')'),
            _ => None,
        };
        if let Some(end) = opens {
            let is_printed = character != '(';
            if !is_printed {
                words.extend(word.take());
                found.push(std::mem::take(&mut words));
            }
            // What is inside has quotes of its own.
            let (quote, words, word) = (quote.take(), std::mem::take(&mut words), word.take());
            around.push(Outer { end, quote, words, word, is_printed });
            continue;
        }
        let is_quoted = quote.is_some() && character != '`';
        if !is_quoted
            && quote != Some('\'')
            && let Some(outer) = around.pop_if(|outer| outer.end == character)
        {
            words.extend(word.take());
            found.push(std::mem::replace(&mut words, outer.words));
            word = outer.word;
            quote = outer.quote;
            if outer.is_printed {
                word.get_or_insert_default().push_str(PRINTED);
            }
            continue;
        }
        match (quote, character) {
            (Some(open), character) if character == open => quote = None,
            (Some('\''), character) => word.get_or_insert_default().push(character),
            (_, '\\') => match characters.next() {
                Some('\n') | None => {}
                Some(escaped) => word.get_or_insert_default().push(escaped),
            },
            (Some(_), character) => word.get_or_insert_default().push(character),
            (None, '\'' | '"') => {
                quote = Some(character);
                word.get_or_insert_default();
            }
            (None, ';' | '|' | '&' | '\n' | ')') => {
                words.extend(word.take());
                found.push(std::mem::take(&mut words));
            }
            // The rest is a comment.
            (None, '#') if word.is_none() => while characters.next_if(|character| *character != '\n').is_some() {},
            (None, character) if character.is_whitespace() => words.extend(word.take()),
            (None, character) => word.get_or_insert_default().push(character),
        }
    }
    words.extend(word);
    found.push(words);
    // Something was left open.
    for mut outer in around.into_iter().rev() {
        outer.words.extend(outer.word);
        found.push(outer.words);
    }
    found.retain(|command| !command.is_empty());
    found
}

/// Whether each command only runs once the one before has worked, and in the same shell, so that a change of the login
/// counts for the next.
pub(super) fn is_chain_certain(line: &str) -> bool {
    let is_other_shell =
        |words: &Vec<String>| without_wrappers(words).first().is_some_and(|name| SHELLS.contains(&file_name(name)));
    !line.replace("&&", "").contains([';', '|', '&', '\n', '(', ')', '`']) && !commands(line).iter().any(is_other_shell)
}

/// Whether the command only says what it would do.
pub(super) fn is_rehearsal(arguments: &[String]) -> bool {
    arguments.iter().any(|argument| {
        matches!(
            argument.as_str(),
            "--dry-run" | "--dry-run=client" | "--dry-run=server" | "--dry-run=true" | "--help" | "-help" | "-h"
        )
    })
}

/// The last value of an option, as `--name value` or `--name=value`.
pub(super) fn value<'a>(arguments: &'a [String], name: &str) -> Option<&'a str> {
    arguments.iter().enumerate().rev().find_map(|(index, argument)| match argument.strip_prefix(name)? {
        "" => arguments.get(index + 1).map(String::as_str),
        rest => rest.strip_prefix('='),
    })
}

pub(super) fn named(name: &str) -> Target {
    let is_plain = !name.is_empty() && !name.starts_with('-') && !name.contains(['$', '`', '*', '?']);
    if is_plain { Target::Named(name.into()) } else { Target::Unknown }
}
