use crate::services::risky_commands::{
    AimedRisk, Target, all_commands, is_chain_certain, is_rehearsal, named, plain_words, value, without_wrappers,
};

const CHANGES: &str = "It changes your infrastructure.";
const DELETES: &str = "It deletes something in the cloud.";
const STOPS: &str = "It stops something in the cloud.";

/// Programs that log in with the profile of the AWS command line.
const AWS_TOOLS: [&str; 12] = [
    "aws",
    "terraform",
    "tofu",
    "terragrunt",
    "pulumi",
    "cdk",
    "sam",
    "eksctl",
    "serverless",
    "sls",
    "copilot",
    "packer",
];

/// What the command line of a cloud could break.
pub(super) fn risk_of(name: &str, arguments: &[String]) -> Option<&'static str> {
    if is_rehearsal(arguments) || arguments.iter().any(|argument| argument == "--dryrun") {
        return None;
    }
    let words: Vec<_> = plain_words(name, arguments).take(5).collect();
    let first = words.first().copied().unwrap_or_default();
    match name {
        "aws" => aws_risk(first, words.get(1)?, arguments),
        // What is meant comes after the kind of thing, and the name of the thing itself comes last.
        // These are about the tool itself.
        _ if matches!(first, "components" | "config" | "auth" | "extension" | "logs" | "login" | "logout")
            && name != "aws" =>
        {
            None
        }
        "gcloud" | "az" | "doctl" | "flyctl" | "fly" | "scw" | "hcloud" | "linode-cli" => {
            words.iter().find_map(|word| match *word {
                "list" | "describe" | "get" | "show" | "create" | "ssh" | "get-credentials" => Some(None),
                "delete" | "destroy" | "remove" | "purge" | "rm" => Some(Some(DELETES)),
                "stop" | "reset" | "deallocate" | "restart" | "suspend" | "reboot" | "disable" => Some(Some(STOPS)),
                "deploy" | "apply" | "update" => Some(Some(CHANGES)),
                _ => None,
            })?
        }
        "gsutil" => {
            let is_sync = first == "rsync" && arguments.iter().any(|argument| argument == "-d");
            (is_sync || matches!(first, "rm" | "rb" | "mv")).then_some(DELETES)
        }
        "bq" => (first == "rm").then_some(DELETES),
        "eksctl" => match first {
            "delete" => Some(DELETES),
            "upgrade" | "scale" | "drain" => Some(CHANGES),
            _ => None,
        },
        "terraform" | "tofu" | "terragrunt" | "pulumi" | "cdk" | "sam" | "serverless" | "sls" | "copilot"
        | "packer" => {
            let has = |wanted: &[&str]| words.iter().any(|word| wanted.contains(word));
            let is_removal = |word: &&str| matches!(*word, "destroy" | "delete" | "remove");
            let is_nested = matches!((name, first), ("pulumi", "stack") | ("copilot", _));
            if is_removal(&first)
                || is_nested && words.get(1).is_some_and(|word| is_removal(word) || *word == "rm")
                || has(&["destroy", "destroy-all"])
            {
                Some("It takes down your infrastructure.")
            } else if matches!(words[..], ["state", "rm" | "mv" | "push", ..] | ["workspace", "delete", ..]) {
                Some("It changes what is known about your infrastructure.")
            } else if words.starts_with(&["deploy", "list"]) {
                None
            } else {
                has(&["apply", "apply-all", "up", "deploy"]).then_some(CHANGES)
            }
        }
        _ => None,
    }
}

fn aws_risk(service: &str, operation: &str, arguments: &[String]) -> Option<&'static str> {
    let begins = |starts: &[&str]| starts.iter().any(|start| operation.starts_with(start));
    match (service, operation) {
        ("s3", "rm" | "rb" | "mv") => Some(DELETES),
        ("s3", "sync") => arguments.iter().any(|argument| argument == "--delete").then_some(DELETES),
        ("s3", _) => None,
        // It only changes a file on this computer.
        ("eks", "update-kubeconfig") => None,
        (_, "deploy" | "schedule-key-deletion" | "cancel-update-stack" | "execute-change-set") => Some(CHANGES),
        (_, "change-resource-record-sets" | "set-desired-capacity") => Some(CHANGES),
        _ if begins(&[
            "delete-",
            "terminate-",
            "remove-",
            "purge-",
            "deregister-",
            "batch-delete-",
            "destroy-",
            "release-",
            "admin-delete-",
        ]) =>
        {
            Some(DELETES)
        }
        _ if begins(&["stop-", "reboot-", "disable-", "detach-", "revoke-", "reset-", "failover-"]) => Some(STOPS),
        _ if begins(&["modify-", "update-", "restore-"]) => Some(CHANGES),
        _ => None,
    }
}

/// All that a line could break with a login of AWS, and with which profile.
pub fn aws_risks(line: &str) -> Vec<AimedRisk> {
    let mut current = Target::Current;
    let mut risks = Vec::new();
    let is_certain = is_chain_certain(line);
    for words in all_commands(line) {
        let command = without_wrappers(&words);
        let before = &words[..words.len() - command.len()];
        let Some((name, arguments)) = command.split_first() else {
            // Without `export` it only counts if the variable is exported already.
            if profile_in(before).is_some() {
                current = Target::Unknown;
            }
            continue;
        };
        let name = name.rsplit('/').next().unwrap_or(name);
        if AWS_TOOLS.contains(&name)
            && let Some(risk) = risk_of(name, arguments)
        {
            // Another user has other profiles.
            let is_other_user = before.iter().any(|word| matches!(word.as_str(), "sudo" | "doas"));
            let current = if is_other_user { Target::Unknown } else { profile_in(before).unwrap_or(current.clone()) };
            let option = match name {
                "eksctl" => value(arguments, "-p").or_else(|| value(arguments, "--profile")),
                "serverless" | "sls" => value(arguments, "--aws-profile"),
                _ => value(arguments, "--profile"),
            };
            let own = option.map(named);
            risks.push(AimedRisk { risk, target: own.unwrap_or(current) });
        }
        let changed = match name {
            "export" | "declare" | "typeset" => profile_in(arguments),
            "unset" => arguments.iter().any(|argument| argument.starts_with("AWS_")).then_some(Target::Unknown),
            // The name or all of it is printed by another command.
            name if name.contains('$') => Some(Target::Unknown),
            "source" | "." | "eval" | "assume" | "awsp" | "awsume" | "asp" => Some(Target::Unknown),
            _ => None,
        };
        if let Some(changed) = changed {
            current = if is_certain { changed } else { Target::Unknown };
        }
    }
    risks
}

/// The profile and the command in the arguments of `aws-vault exec profile -- command`.
pub(super) fn vault_command(arguments: &[String]) -> Option<(&str, &[String])> {
    const WITH_VALUE: [&str; 7] = ["-d", "--duration", "-t", "--mfa-token", "--region", "--prompt", "--backend"];
    let mut rest = &arguments[arguments.iter().position(|argument| argument == "exec")? + 1..];
    let mut profile = None;
    while let Some((word, others)) = rest.split_first() {
        rest = others;
        if word == "--" {
            break;
        } else if WITH_VALUE.contains(&word.as_str()) {
            rest = others.get(1..).unwrap_or_default();
        } else if word.starts_with('-') {
            continue;
        } else if profile.is_none() {
            profile = Some(word.as_str());
        } else if others.iter().any(|other| other == "--") {
            // An option with a value isn’t known here, so either word can be the profile.
            profile = Some("?");
        } else {
            rest = &arguments[arguments.len() - others.len() - 1..];
            break;
        }
    }
    (!rest.is_empty()).then_some((profile?, rest))
}

/// The profile that variables choose.
fn profile_in(words: &[String]) -> Option<Target> {
    words.iter().rev().find_map(|word| match word.split_once('=')? {
        ("AWS_PROFILE" | "AWS_DEFAULT_PROFILE", profile) => Some(named(profile)),
        // These count more than any profile.
        ("AWS_ACCESS_KEY_ID" | "AWS_SECRET_ACCESS_KEY" | "AWS_SESSION_TOKEN" | "AWS_CONFIG_FILE", _) => {
            Some(Target::Unknown)
        }
        _ => None,
    })
}

/// The names of the profiles in the text of `~/.aws/config`.
pub fn aws_profiles(config: &str) -> Vec<String> {
    let sections = config.lines().filter_map(|line| line.trim().strip_prefix('[')?.split(']').next());
    let names = sections.filter_map(|section| match section.trim() {
        "default" => Some("default"),
        section => section.strip_prefix("profile").filter(|rest| rest.starts_with([' ', '\t'])).map(str::trim),
    });
    let mut names: Vec<_> = names.map(|name| name.trim_matches(['"', '\'']).to_string()).collect();
    names.sort_unstable();
    names.dedup();
    names
}
