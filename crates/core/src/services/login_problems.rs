//! Tells why `ssh` couldn’t log in, from what it said last.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::models::SshHost;
use crate::services::shell_integration::{quoted, word};
use crate::services::{SshConnection, app_paths, script};

/// The warning about a changed key has the most lines.
const LINES: usize = 20;
const LIMIT: usize = 256 * 1024;
const TIME: Duration = Duration::from_secs(5);
/// Methods of old servers that `ssh` still knows, but only uses if it is told to.
const OLD_KEY: &str = "ssh-rsa";
const OLD_EXCHANGES: [&str; 3] =
    ["diffie-hellman-group14-sha1", "diffie-hellman-group-exchange-sha1", "diffie-hellman-group1-sha1"];
const OLD_CIPHERS: [&str; 4] = ["aes256-cbc", "aes192-cbc", "aes128-cbc", "3des-cbc"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginProblem {
    pub text: String,
    pub fix: Option<Fix>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fix {
    /// For the prompt on this Mac.
    Command { label: &'static str, command: String },
    /// Something about the host is probably wrong.
    EditHost,
    /// The public key in this file, for the administrator of the server.
    CopyKey(String),
}

/// What `ssh` uses for a host, with the user’s own settings.
struct Settings {
    user: String,
    name: String,
    port: String,
    key_alias: Option<String>,
    key_files: Vec<String>,
}

/// Finds the reason in the last output of `ssh`, or `None` if it isn’t known. Blocks briefly.
pub fn explain(output: &str, host: &SshHost) -> Option<LoginProblem> {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        // With a jump host, a second `ssh` adds this.
        .filter(|line| !line.is_empty() && !line.starts_with("Connection closed by UNKNOWN"))
        .collect();
    let lines = &lines[lines.len().saturating_sub(LINES)..];
    let last = *lines.last()?;
    let has = |text: &str| lines.iter().any(|line| line.contains(text));
    let title = host.display_name();
    let problem = |text: String, fix: Option<Fix>| Some(LoginProblem { text, fix });

    if last == "Host key verification failed." && has("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        let settings = Settings::of(host)?;
        let name = settings.known_name();
        // It may be the one of a jump host.
        let changed = lines.iter().find_map(|line| line.strip_prefix("Host key for ")?.split_once(" has changed"));
        let other = changed.map(|(changed, _)| changed).filter(|changed| *changed != name);
        let who = other.unwrap_or(title);
        let command = format!("ssh-keygen -R {}", word(&name));
        return problem(
            format!(
                "{who} shows another key than last time. That is normal if it was set up anew. If not, somebody may be \
                 listening in, so ask before you go on."
            ),
            other.is_none().then_some(Fix::Command { label: "Forget the old key…", command }),
        );
    }
    if let Some((who, methods)) = last.split_once(": Permission denied (") {
        let settings = Settings::of(host)?;
        if who != format!("{}@{}", settings.user, settings.name) {
            return problem(format!("{who} didn’t accept the login, which is on the way to {title}."), None);
        }
        let key = app_paths::expand_tilde(&host.identity_file);
        if !key.is_empty() && !Path::new(&key).exists() {
            let text = format!("The key {} for {title} isn’t on this Mac.", host.identity_file);
            return problem(text, Some(Fix::EditHost));
        }
        return denied(title, methods, lines, &settings);
    }
    if lines.iter().rev().take(2).any(|line| line.contains("Too many authentication failures")) {
        let text =
            format!("Your Mac offered {title} several keys that don’t fit, and was sent away. Choose the right key.");
        return problem(text, Some(Fix::EditHost));
    }
    if let Some(rest) = last.strip_prefix("ssh: Could not resolve hostname ") {
        let name = rest.split(':').next().unwrap_or_default();
        let text = format!("No computer called {name} was found. Check the name, and your internet connection or VPN.");
        return problem(text, Some(Fix::EditHost));
    }
    if let Some(rest) = last.strip_prefix("ssh: connect to host ") {
        let (place, reason) = rest.split_once(": ")?;
        let (_, port) = place.split_once(" port ")?;
        return match reason {
            "Connection refused" => {
                let text =
                    format!("Nothing answers on port {port} of {title}. Check the port, and whether SSH is on there.");
                problem(text, Some(Fix::EditHost))
            }
            _ => problem(
                format!(
                    "{title} can’t be reached. It may be off, or a firewall may block port {port}. Check your internet \
                     connection or VPN too."
                ),
                None,
            ),
        };
    }
    if last == "Cannot execute command-line and remote command." {
        let text = format!(
            "Your SSH settings have a RemoteCommand for {title}. It only works if “Track commands” is off for this host."
        );
        return problem(text, Some(Fix::EditHost));
    }
    if last.starts_with("Unable to negotiate with ") {
        return old_methods(title, last, host);
    }
    if ["kex_exchange_identification: ", "Connection closed by ", "Connection reset by "]
        .iter()
        .any(|start| last.starts_with(start))
    {
        let text = format!(
            "{title} closed the connection before the login was done. It may be busy, or block your address for a while."
        );
        return problem(text, None);
    }
    None
}

fn denied(title: &str, methods: &str, lines: &[&str], settings: &Settings) -> Option<LoginProblem> {
    let user = &settings.user;
    let open_key = lines.iter().find_map(|line| {
        let path = line.strip_prefix("Permissions ")?.split_once(" for '")?.1.strip_suffix("' are too open.")?;
        // What a server prints could look the same.
        settings.key_files.iter().find(|file| *file == path)
    });
    if let Some(path) = open_key {
        let command = format!("chmod 600 {}", word(path));
        return Some(LoginProblem {
            text: format!(
                "Others on this Mac can read your key {}, so ssh doesn’t use it.",
                app_paths::abbreviate_home(path)
            ),
            fix: Some(Fix::Command { label: "Protect it…", command }),
        });
    }
    if methods.contains("password") || methods.contains("keyboard-interactive") {
        let text = format!(
            "{title} didn’t accept the login. Check the password, and whether the user name “{user}” is right."
        );
        return Some(LoginProblem { text, fix: Some(Fix::EditHost) });
    }
    if settings.key_files.is_empty() && !agent_has_keys() {
        return Some(LoginProblem {
            text: format!("{title} only accepts keys, and there is none on this Mac."),
            fix: Some(Fix::Command { label: "Make a key…", command: "ssh-keygen -t ed25519".into() }),
        });
    }
    let public = settings.key_files.iter().map(|file| format!("{file}.pub")).find(|file| Path::new(file).is_file());
    Some(LoginProblem {
        text: format!(
            "{title} only accepts keys, and knows none of yours for the user “{user}”. If the name is right, somebody has \
             to add your public key there."
        ),
        fix: Some(public.map_or(Fix::EditHost, Fix::CopyKey)),
    })
}

/// Reads `… port 22: no matching host key type found. Their offer: ssh-rsa,ssh-dss`.
fn old_methods(title: &str, line: &str, host: &SshHost) -> Option<LoginProblem> {
    let (what, offers) = line.split_once(": no matching ")?.1.split_once(" found. Their offer: ")?;
    let offers: Vec<&str> = offers.split(',').collect();
    let known =
        |old: &[&'static str]| old.iter().copied().filter(|name| offers.contains(name)).collect::<Vec<_>>().join(",");
    let option = match what {
        "host key type" if offers.contains(&OLD_KEY) => {
            Some(format!("-o HostKeyAlgorithms=+{OLD_KEY} -o PubkeyAcceptedAlgorithms=+{OLD_KEY}"))
        }
        "key exchange method" => Some(known(&OLD_EXCHANGES))
            .filter(|names| !names.is_empty())
            .map(|names| format!("-o KexAlgorithms=+{names}")),
        "cipher" => {
            Some(known(&OLD_CIPHERS)).filter(|names| !names.is_empty()).map(|names| format!("-o Ciphers=+{names}"))
        }
        _ => None,
    };
    let command = option.map(|option| format!("ssh {option} {}", typed_arguments(host)));
    Some(LoginProblem {
        text: format!("{title} is old and only knows methods that ssh doesn’t use any more, because they aren’t safe."),
        fix: command.map(|command| Fix::Command { label: "Connect anyway…", command }),
    })
}

/// The arguments for a host as somebody would type them.
fn typed_arguments(host: &SshHost) -> String {
    let port = host.port.map(|port| format!("-p {port} ")).unwrap_or_default();
    let option =
        |name: &str, value: &str| if value.is_empty() { String::new() } else { format!("{name} {} ", word(value)) };
    let (jump, key) = (option("-J", &host.jump_host), option("-i", &host.identity_file));
    let user = if host.user.is_empty() { String::new() } else { format!("{}@", host.user) };
    format!("{port}{jump}{key}{}", word(&format!("{user}{}", host.address)))
}

impl Settings {
    fn of(host: &SshHost) -> Option<Self> {
        let arguments: Vec<_> = SshConnection::arguments_for(host).iter().map(|argument| quoted(argument)).collect();
        let output = ask(&format!("{} -G {}", SshConnection::EXECUTABLE, arguments.join(" ")))?;
        let values = |name: &str| {
            let name = format!("{name} ");
            output.lines().filter_map(move |line| line.strip_prefix(&name)).map(String::from).collect::<Vec<_>>()
        };
        let first = |name: &str| values(name).into_iter().next();
        let key_files = values("identityfile").into_iter().map(|file| app_paths::expand_tilde(&file));
        Some(Self {
            user: first("user")?,
            name: first("hostname")?,
            port: first("port")?,
            key_alias: first("hostkeyalias"),
            key_files: key_files.filter(|file| Path::new(file).is_file()).collect(),
        })
    }

    /// The name under which `ssh` remembers the key of the server.
    fn known_name(&self) -> String {
        match &self.key_alias {
            Some(alias) => alias.clone(),
            None if self.port == "22" => self.name.clone(),
            None => format!("[{}]:{}", self.name, self.port),
        }
    }
}

fn agent_has_keys() -> bool {
    ask("/usr/bin/ssh-add -l").is_some()
}

/// What a command prints, unless it fails or takes too long.
fn ask(command: &str) -> Option<String> {
    let output = script::run_within(None, command, LIMIT, TIME, &AtomicBool::new(false)).ok()??;
    Some(String::from_utf8_lossy(&output).into_owned())
}
