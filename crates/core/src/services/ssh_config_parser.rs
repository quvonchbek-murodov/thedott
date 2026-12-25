use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::models::SshHost;
use crate::services::app_paths;

/// Reads host aliases from an OpenSSH config. Only the alias is kept as the address:
/// `ssh` applies the rest of the entry itself when it connects.
pub fn hosts(file: &Path) -> Vec<SshHost> {
    let mut seen = HashSet::new();
    aliases(file, 0)
        .into_iter()
        .filter(|alias| seen.insert(alias.clone()))
        .map(|alias| SshHost { name: alias.clone(), address: alias, ..Default::default() })
        .filter(|host| host.problem().is_none())
        .collect()
}

fn aliases(file: &Path, depth: usize) -> Vec<String> {
    // OpenSSH allows 16 levels of Include.
    if depth >= 16 {
        return Vec::new();
    }
    let Ok(text) = fs::read(file) else { return Vec::new() };
    // One comment in an old encoding mustn’t hide all hosts.
    let text = String::from_utf8_lossy(&text);
    let mut found = Vec::new();
    for line in text.lines() {
        let mut words = words(line).into_iter();
        match words.next().map(|word| word.to_lowercase()).as_deref() {
            Some("host") => found.extend(words.filter(|word| !word.contains(['*', '?', '!']))),
            Some("include") => {
                found.extend(words.flat_map(|word| expand(&word)).flat_map(|file| aliases(&file, depth + 1)))
            }
            _ => {}
        }
    }
    found
}

/// The words of a line as OpenSSH takes them: quotes hold spaces together, and the first word may end with a `=`.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut is_quoted = false;
    for letter in line.chars() {
        match letter {
            '"' => is_quoted = !is_quoted,
            // The rest is a comment.
            '#' if !is_quoted && word.is_empty() => break,
            '=' if !is_quoted && words.len() + usize::from(!word.is_empty()) <= 1 => {
                words.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
            }
            letter if letter.is_whitespace() && !is_quoted => {
                words.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
            }
            letter => word.push(letter),
        }
    }
    words.extend((!word.is_empty()).then_some(word));
    words
}

fn expand(pattern: &str) -> Vec<PathBuf> {
    let path = if pattern.starts_with(['/', '~']) {
        app_paths::expand_tilde(pattern)
    } else {
        format!("{}/.ssh/{pattern}", app_paths::home().display())
    };
    glob::glob(&path).map(|paths| paths.flatten().collect()).unwrap_or_default()
}
