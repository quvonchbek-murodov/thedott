use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::services::cluster_checks::expiry;
use crate::services::overview::{FEW_DAYS, seconds_since_1970};
use crate::services::plain_text::{is_hidden, one_line};
use crate::services::shell_integration::quoted;
use crate::services::{FileError, SshConnection, lent_server, script};

/// Longer than `curl` itself may take twice.
const PATIENCE: Duration = Duration::from_secs(40);
const LIMIT: usize = 512 * 1024;
const TEXT_LENGTH: usize = 200;
const LONGEST_ADDRESS: usize = 2000;

/// Asks for the page like a browser, but only keeps what `curl` tells about it. The user’s own settings could change
/// that. If the certificate isn’t trusted, a second look only finds out until when it is valid.
const LOOK: &str = r#"
LC_ALL=C; export LC_ALL
command -v curl >/dev/null 2>&1 || { echo "curl isn’t installed on this computer." >&2; exit 1; }
MARK=$(printf '\001')
look() {
  curl -q -g -sS -v -L "$@" -o /dev/null --proto '=http,https' --max-redirs 5 --connect-timeout 8 --max-time 15 \
    --max-filesize 20000000 \
    -w "$MARK"'%{http_code}\t%{http_version}\t%{remote_ip}\t%{time_namelookup}\t%{time_connect}\t%{time_appconnect}\t%{time_starttransfer}\t%{time_total}\n' \
    "$URL" 2>&1 </dev/null
}
look; status=$?
printf '\002%s\n' "$status"
[ "$status" != 60 ] || look -k
exit 0
"#;

/// What came back from an address.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    /// Such as `301 to https://example.com/`.
    pub redirects: Vec<String>,
    /// Of the last answer.
    pub status: Option<u16>,
    /// Such as `2` or `1.1`.
    pub http_version: String,
    pub ip: String,
    /// What the time went into, in seconds. Empty after redirects, where it can’t be told.
    pub steps: Vec<(&'static str, f64)>,
    pub total: f64,
    pub certificate: Option<Certificate>,
    /// Why there was no answer.
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Certificate {
    pub name: String,
    pub issuer: String,
    /// Such as `Expires in 80 days`.
    pub expiry: String,
    pub needs_a_look: bool,
}

/// Makes an address out of what was typed, or says why that isn’t one.
pub fn address(typed: &str) -> Result<String, &'static str> {
    let typed = typed.trim();
    let address = if typed.contains("://") { typed.to_string() } else { format!("https://{typed}") };
    let rest = address.split_once("://").filter(|(kind, _)| matches!(kind.to_lowercase().as_str(), "http" | "https"));
    let Some((_, rest)) = rest else { return Err("Only addresses with http:// or https:// can be checked.") };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.is_empty() || address.len() > LONGEST_ADDRESS || address.contains(|c| is_hidden(c) || c == ' ') {
        return Err("Enter an address such as example.com/health.");
    }
    if host.contains('@') {
        return Err("Leave out the user name and password.");
    }
    Ok(address)
}

/// Asks for an address from this Mac or a server. Blocks until done. `None` if it took too long or was cancelled.
pub fn check(
    connection: Option<&SshConnection>,
    address: &str,
    is_cancelled: &AtomicBool,
) -> Result<Option<Answer>, FileError> {
    let script = format!("URL={}\n{LOOK}", quoted(address));
    let output = script::run_within(connection, &script, LIMIT, PATIENCE, is_cancelled)?;
    Ok(output.map(|output| read(&String::from_utf8_lossy(&output))))
}

fn read(output: &str) -> Answer {
    let (said, rest) = output.split_once('\u{2}').unwrap_or((output, ""));
    let (code, again) = rest.split_once('\n').unwrap_or((rest, ""));
    let (log, numbers) = said.split_once('\u{1}').unwrap_or((said, ""));
    let numbers: Vec<_> = numbers.trim_end().split('\t').collect();
    let text = |index: usize| numbers.get(index).map(|text| one_line(text, TEXT_LENGTH)).unwrap_or_default();
    let time = |index: usize| numbers.get(index).and_then(|text| text.parse::<f64>().ok()).unwrap_or_default();
    let (found, connected, secured, answered, total) = (time(3), time(4), time(5), time(6), time(7));
    let redirects = redirects(log);
    let ready = connected.max(secured);
    let steps = [
        ("Name lookup", found),
        ("Connection", connected - found),
        ("TLS", secured - connected),
        ("Answer", answered - ready),
        ("Download", total - answered),
    ];
    let is_simple = redirects.is_empty() && answered > 0.0;
    let certificate = certificate(log).or_else(|| certificate(again));
    Answer {
        status: numbers.first().and_then(|status| status.parse().ok()).filter(|status| *status > 0),
        http_version: text(1),
        ip: text(2),
        steps: steps.into_iter().filter(|(_, time)| is_simple && *time > 0.0).collect(),
        total,
        certificate,
        problem: problem(code.trim(), log, !text(2).is_empty()),
        redirects,
    }
}

/// Reads `< HTTP/1.1 301 Moved` and the `< Location: …` after it.
fn redirects(log: &str) -> Vec<String> {
    let mut status = "";
    let mut redirects = Vec::new();
    for line in log.lines().filter_map(|line| line.strip_prefix("< ")) {
        if line.starts_with("HTTP/") {
            status = line.split_whitespace().nth(1).unwrap_or_default();
        } else if let Some((name, target)) = line.split_once(':')
            && name.eq_ignore_ascii_case("location")
            && status.starts_with('3')
        {
            redirects.push(format!("{} to {}", one_line(status, 3), one_line(target.trim(), TEXT_LENGTH)));
        }
    }
    redirects
}

/// Of the last address, if there are several.
fn certificate(log: &str) -> Option<Certificate> {
    let detail = |name: &str| {
        let mut lines = log.lines().rev().filter_map(|line| line.strip_prefix('*'));
        lines.find_map(|line| line.trim_start().strip_prefix(name)).map(str::trim)
    };
    let end = detail("expire date:")?;
    let end = seconds_since_1970(end).or_else(|| {
        // `curl` with GnuTLS writes `Tue, 01 Sep 2026 12:00:00 GMT`.
        let words: Vec<_> = end.split_whitespace().collect();
        let [_, day, month, year, time, _] = words[..] else { return None };
        seconds_since_1970(&format!("{month} {day} {time} {year}"))
    })?;
    let now = i64::try_from(lent_server::now()).unwrap_or(i64::MAX);
    Some(Certificate {
        name: part(detail("subject:").unwrap_or_default(), &["CN"]),
        issuer: part(detail("issuer:").unwrap_or_default(), &["O", "CN"]),
        expiry: expiry(end, now),
        needs_a_look: end - now < FEW_DAYS * 24 * 60 * 60,
    })
}

/// The first of these that a name such as `C=US; O=Let's Encrypt; CN=R11` has, or all of it.
fn part(name: &str, keys: &[&str]) -> String {
    let parts = || name.split([';', ',']).filter_map(|part| part.trim().split_once('='));
    let find = |key: &&str| parts().find(|(name, _)| name.trim() == *key).map(|(_, value)| value.trim());
    one_line(keys.iter().find_map(find).unwrap_or(name), TEXT_LENGTH)
}

fn problem(code: &str, log: &str, has_connected: bool) -> Option<String> {
    let known = match code {
        // The last one means that the page is large, and by then everything is known.
        "0" | "63" => return None,
        "6" => "The name can’t be found.",
        "7" if log.contains("refused") => "Nothing accepts connections there.",
        "28" if has_connected => "It accepted the connection, but the answer took too long.",
        "28" => "There was no reply in time. A firewall may be in the way.",
        "35" => "It accepted the connection, but not the encryption. Perhaps it only speaks http:// on this port.",
        "47" => "It redirects again and again.",
        "52" => "It closed the connection without an answer.",
        "56" if log.contains("reset by peer") => "It closed the connection without an answer.",
        _ => "",
    };
    if !known.is_empty() {
        return Some(known.into());
    }
    let said = log.lines().rev().find_map(|line| line.strip_prefix("curl: (")?.split_once(") ").map(|(_, said)| said));
    let said = one_line(said.unwrap_or("curl failed without saying why."), TEXT_LENGTH);
    Some(match code {
        "60" => format!("The certificate isn’t trusted: {}.", said.trim_start_matches("SSL certificate problem: ")),
        _ => said,
    })
}
