use std::io;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::services::{app_paths, secrets};

const LIMIT: usize = 5_000;
/// What a shell answers when there is no such command, or it can't be run.
const NOT_RUN: [i32; 2] = [126, 127];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PastCommand {
    pub command: String,
    /// The server it ran on, as `user@address`, or empty for this Mac.
    pub place: String,
    pub directory: String,
    pub exit_status: Option<i32>,
    /// Seconds since 1970.
    pub last_used: u64,
    pub count: u32,
    /// Kept, and listed before the others.
    #[serde(default)]
    pub is_pinned: bool,
}

/// Commands run in every terminal, kept in `~/Library/Application Support/thedott.dev/history.json`.
/// Commands that seem to hold a password or key are never added.
pub struct CommandHistory {
    /// The most recently used is last.
    commands: Vec<PastCommand>,
    file: PathBuf,
    /// Counts the changes, to notice new ones while they are being saved.
    changes: usize,
    saved_changes: usize,
}

impl Default for CommandHistory {
    fn default() -> Self {
        Self::new(app_paths::support().join("history.json"))
    }
}

impl CommandHistory {
    pub fn new(file: PathBuf) -> Self {
        Self { commands: app_paths::read_json(&file), file, changes: 0, saved_changes: 0 }
    }

    pub fn add(&mut self, command: &str, place: &str, directory: &str) {
        let trimmed = command.trim_end();
        if trimmed.is_empty() || is_private(command) {
            return;
        }
        let is_same =
            |past: &PastCommand| past.command == trimmed && past.place == place && past.directory == directory;
        let is_pinned = self.commands.iter().any(|past| past.command == trimmed && past.is_pinned);
        let count = match self.commands.iter().position(is_same) {
            Some(index) => self.commands.remove(index).count,
            None => 0,
        };
        self.commands.push(PastCommand {
            command: trimmed.into(),
            place: place.into(),
            directory: directory.into(),
            exit_status: None,
            last_used: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs()),
            count: count + 1,
            is_pinned,
        });
        if self.commands.len() > LIMIT
            && let Some(oldest) = self.commands.iter().position(|past| !past.is_pinned)
        {
            self.commands.remove(oldest);
        }
        self.changes += 1;
    }

    pub fn set_pinned(&mut self, command: &str, is_pinned: bool) {
        for past in self.commands.iter_mut().filter(|past| past.command == command) {
            past.is_pinned = is_pinned;
        }
        self.changes += 1;
    }

    /// Notes how the command that was last run there ended.
    pub fn finish(&mut self, command: &str, place: &str, exit_status: Option<i32>) {
        let last =
            self.commands.iter_mut().rev().find(|past| past.command == command.trim_end() && past.place == place);
        if let Some(past) = last {
            past.exit_status = exit_status;
            self.changes += 1;
        }
    }

    /// The most likely way to go on from what has been typed: the last command that starts with it in
    /// the same folder, or else on the same computer, or else anywhere.
    pub fn suggestion(&self, typed: &str, place: &str, directory: &str) -> Option<&str> {
        if typed.trim().is_empty() {
            return None;
        }
        let matches = self.commands.iter().enumerate().filter(|(_, past)| {
            past.command.len() > typed.len()
                && past.command.starts_with(typed)
                && !past.exit_status.is_some_and(|status| NOT_RUN.contains(&status))
        });
        let best = matches.max_by_key(|(index, past)| {
            let is_here = past.place == place;
            (is_here && past.directory == directory, is_here, *index)
        });
        best.map(|(_, past)| past.command.as_str())
    }

    /// Commands that contain every word of the query, each one once. Pinned ones come first, then those that
    /// ran on the same computer, and the latest before older ones.
    pub fn search(&self, query: &str, place: &str, limit: usize) -> Vec<&PastCommand> {
        let query = query.to_lowercase();
        let mut found: Vec<&PastCommand> = Vec::new();
        for (is_pinned, is_here) in [(true, true), (true, false), (false, true), (false, false)] {
            let belongs = |past: &&PastCommand| past.is_pinned == is_pinned && (past.place == place) == is_here;
            for past in self.commands.iter().rev().filter(belongs) {
                if found.len() == limit {
                    return found;
                }
                let text = past.command.to_lowercase();
                let is_match = query.split_whitespace().all(|word| text.contains(word));
                if is_match && !found.iter().any(|other| other.command == past.command) {
                    found.push(past);
                }
            }
        }
        found
    }

    /// Folders that commands ran in on one computer, the latest first.
    pub fn recent_folders(&self, place: &str, limit: usize) -> Vec<&str> {
        let mut folders = Vec::new();
        for past in self.commands.iter().rev().filter(|past| past.place == place && !past.directory.is_empty()) {
            if folders.len() == limit {
                break;
            }
            if !folders.contains(&past.directory.as_str()) {
                folders.push(&past.directory);
            }
        }
        folders
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    pub fn clear(&mut self) {
        self.commands.clear();
        self.changes += 1;
    }

    /// What is to be saved, if anything has changed.
    pub fn unsaved(&self) -> Option<UnsavedCommands> {
        let is_changed = self.changes != self.saved_changes;
        is_changed.then(|| UnsavedCommands {
            file: self.file.clone(),
            commands: self.commands.clone(),
            changes: self.changes,
        })
    }

    pub fn mark_saved(&mut self, saved: &UnsavedCommands) {
        self.saved_changes = saved.changes;
    }
}

/// The commands at one moment, so that they can be written on another thread.
pub struct UnsavedCommands {
    file: PathBuf,
    commands: Vec<PastCommand>,
    changes: usize,
}

impl UnsavedCommands {
    pub fn save(&self) -> io::Result<()> {
        // When the app quits, an older write may still be running.
        static SAVING: Mutex<()> = Mutex::new(());
        let _guard = SAVING.lock().unwrap_or_else(PoisonError::into_inner);
        app_paths::replace_file(&self.file, &serde_json::to_vec(&self.commands)?)
    }
}

/// Whether a command seems to hold a password or key. As in most shells, a leading space also marks it.
pub fn is_private(command: &str) -> bool {
    const WORDS: [&str; 20] = [
        "password",
        "passwd=",
        "passphrase",
        "secret",
        "token",
        "api_key",
        "apikey",
        "api-key",
        "access_key",
        "private_key",
        "authorization",
        "bearer ",
        "sshpass",
        "credential",
        "chpasswd",
        "identified by",
        "vault kv put",
        "vault kv patch",
        "vault write",
        "rabbitmqctl add_user",
    ];
    const KEYS: [&str; 7] = ["AKIA", "ghp_", "gho_", "github_pat_", "glpat-", "xoxb-", "sk-"];
    let lowercase = command.to_lowercase();
    let mut words = command.split_whitespace();
    // `scheme://user:password@host`
    let has_login = |word: &str| {
        let address = word.split_once("://").map(|(_, rest)| rest.split('/').next().unwrap_or_default());
        address.and_then(|address| address.rsplit_once('@')).is_some_and(|(login, _)| login.contains(':'))
    };
    let is_database = ["mysql", "mariadb", "mysqldump"].iter().any(|name| lowercase.contains(name));
    let has_flag = |flag: char| {
        let is_flag = |word: &str| word.starts_with('-') && !word.starts_with("--") && word.contains(flag);
        command.split_whitespace().any(is_flag)
    };
    let is_login = (lowercase.contains("curl ") && (has_flag('u') || lowercase.contains(" --user")))
        || (lowercase.contains(" login") && has_flag('p'))
        || (lowercase.contains("redis-cli ") && has_flag('a'))
        || (lowercase.contains("htpasswd ") && has_flag('b'))
        || (["mongosh ", "mongodump ", "mongorestore "].iter().any(|name| lowercase.contains(name)) && has_flag('p'))
        || (lowercase.contains("ldap") && has_flag('w'))
        || (lowercase.contains("smbclient ") && command.contains('%'))
        || (lowercase.contains("openssl ") && (lowercase.contains("pass:") || lowercase.contains(" -k ")))
        || (command.contains("zip ") && command.split_whitespace().any(|word| word.starts_with("-P")))
        || (lowercase.contains("7z")
            && command.split_whitespace().any(|word| word.len() > 2 && word.starts_with("-p")));
    command.starts_with(char::is_whitespace)
        || secrets::hide_in_command(command) != command
        || WORDS.iter().any(|word| lowercase.contains(word))
        || is_login
        // It reads the password from what is piped into it.
        || command.contains("sudo -S")
        || words.any(|word| {
            let value = word.rsplit(['=', '"', '\'', ':']).next().unwrap_or_default();
            let sets_key = word.split_once('=').is_some_and(|(name, value)| {
                let name = name.to_uppercase();
                !value.is_empty() && (name.ends_with("KEY") || name.ends_with("PASS") || name.ends_with("PWD"))
            });
            has_login(word)
                || sets_key
                || KEYS.iter().any(|key| word.starts_with(key) || value.starts_with(key))
                || (is_database && word.len() > 2 && word.starts_with("-p"))
        })
}
