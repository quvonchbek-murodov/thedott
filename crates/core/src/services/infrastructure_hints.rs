use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::services::code_changes::{ChangedFile, ChangedLine, LineKind};
use crate::services::pattern::built_in;
use crate::services::review_hints::gained;

/// Files that say how servers, clusters and clouds are set up.
static FILE: LazyLock<Regex> = LazyLock::new(|| {
    built_in(
        r"(?i)\.(tf|tofu|tfvars|hcl|ya?ml|json|bicep)$|(^|/)(Dockerfile|Containerfile)[^/]*$|\.(Dockerfile|Containerfile)$",
    )
});

/// What opens something up in such files, and what to say about it.
static OPENS: LazyLock<[(Regex, &str); 8]> = LazyLock::new(|| {
    [
        (
            built_in(
                r#"(?xi) \bpublicly_accessible["']?\s*[=:]\s*true
                | \bacl["']?\s*[=:]\s*["']?public-read | \bprincipals?["']?\s*[=:]\s*["']\*["']
                | \b(block_public_(acls|policy)|restrict_public_buckets|ignore_public_acls)["']?\s*=\s*false"#,
            ),
            TO_EVERYONE,
        ),
        (
            built_in(
                r#"(?xi) \b(actions?|verbs)["']?\s*[=:]\s*(\[[^\]]*)?["']\*["']
                | \bcluster-admin\b | \bAdministratorAccess\b | \broles/(owner|editor)\b"#,
            ),
            EVERYTHING,
        ),
        (
            built_in(
                r#"(?xi) \b(privileged|allowPrivilegeEscalation|hostNetwork|hostPID|hostIPC)["']?\s*[=:]\s*true\b
                | \brunAsNonRoot["']?\s*[=:]\s*false\b | \brunAsUser["']?\s*[=:]\s*0\b | \bSYS_ADMIN\b
                | ^\s*USER\s+(root|0)\s*$ | /var/run/docker\.sock"#,
            ),
            "Gives a container more rights",
        ),
        (
            built_in(
                r#"(?xi) \b(prevent_destroy|deletion_protection(_enabled)?|DeletionProtection)["']?\s*[=:]\s*false\b
                | \b(force_destroy|skip_final_snapshot|SkipFinalSnapshot)["']?\s*[=:]\s*true\b"#,
            ),
            UNPROTECTED,
        ),
        (
            built_in(
                r#"(?i)^\s*(-\s+)?image["']?\s*[=:]\s*["']?[\w./-]+(:\d+/[\w./-]+)?:latest\b|^\s*FROM\s+(--\S+\s+)*[\w./:-]+:latest\b"#,
            ),
            "Image without a fixed version",
        ),
        (
            // Compose files publish a port to the whole network unless an address is before it.
            built_in(r#"(?x) ^\s*-\s+["']?\d+:(1433|3306|5432|6379|9042|9200|11211|27017)(/tcp)?["']?\s*$"#),
            "Opens a database to the network",
        ),
        (
            built_in(
                r#"(?i)^\s*(ENV|ARG)\s+\w*(PASSWORD|PASSWD|SECRET|TOKEN|API_?KEY|PRIVATE_?KEY|ACCESS_?KEY)(=|\s+)["']?[^\s"'$]"#,
            ),
            SECRET_IN_IMAGE,
        ),
        (
            built_in(r"(?i)^\s*(COPY|ADD)\s+(\S+\s+)*(\S*/)?(\.env|\.npmrc|\.netrc|\.pypirc|id_rsa|id_ed25519)\s"),
            SECRET_IN_IMAGE,
        ),
    ]
});
static PROTECTS: LazyLock<Regex> = LazyLock::new(|| {
    built_in(r#"(?i)\b(prevent_destroy|deletion_protection(_enabled)?|DeletionProtection)["']?\s*[=:]\s*true\b"#)
});
const TO_EVERYONE: &str = "Opens something to everyone";
const EVERYTHING: &str = "Allows everything";
const SECRET_IN_IMAGE: &str = "Puts a secret into an image";
const UNPROTECTED: &str = "Less protection against deletion";

/// Agents do this in any language to get past an error.
static UNCHECKED: LazyLock<Regex> = LazyLock::new(|| {
    built_in(
        r#"(?x) \bInsecureSkipVerify\s*[:=]\s*true\b | \brejectUnauthorized["']?\s*:\s*false\b | \bverify\s*=\s*False\b
        | \bNODE_TLS_REJECT_UNAUTHORIZED["'\]]*\s*[:=]\s*["']?0\b | \bdanger_accept_invalid_certs\(true\) | \bCERT_NONE\b
        | \b(insecure|insecure_ssl|skip_tls_verify|insecure-skip-tls-verify|insecureSkipVerify)["']?\s*[=:]\s*["']?true\b
        | \bStrictHostKeyChecking[=\s]+no\b | \bcurl\b[^|;&]*\s(-[a-zA-Z]*k[a-zA-Z]*|--insecure)(\s|$) | --insecure-skip-tls-verify"#,
    )
});

/// All addresses there are.
static EVERYWHERE: LazyLock<Regex> = LazyLock::new(|| built_in(r#"(^|["'\s])(0\.0\.0\.0|::)/0\b"#));
/// What tells whether it is about who may come in or, in the group, about where something may go.
static DIRECTION: LazyLock<Regex> = LazyLock::new(|| {
    built_in(
        r#"(?i)\b(?:\w*ingress\w*|from|source_ranges|loadBalancerSourceRanges)\b|(\b(?:\w*egress\w*|to|\w*route\w*)["']?\s*[:={"])"#,
    )
});
static GOES_OUT: LazyLock<Regex> = LazyLock::new(|| built_in(r#"(?i)\btype["']?\s*[=:]\s*["']?egress"#));
/// How far away that is looked for, in lines.
const NEAR: usize = 15;

static DENIES: LazyLock<Regex> = LazyLock::new(|| built_in(r#"(?i)\beffect["']?\s*[=:]\s*["']?deny\b"#));
static WILDCARD: LazyLock<Regex> = LazyLock::new(|| built_in(r#"^\s*-\s*["']\*["']\s*$"#));
/// A word in a list, but not the first line of a group.
static LIST_ITEM: LazyLock<Regex> =
    LazyLock::new(|| built_in(r#"^\s*(-\s+("[^"]*"|'[^']*'|[^\s:"']+(:[^\s:]+)*)\s*)?$"#));
static ALLOWED: LazyLock<Regex> = LazyLock::new(|| built_in(r#"(?i)^\s*(-\s+)?["']?(verbs|actions?)["']?\s*:\s*$"#));
/// These only talk about it.
static TALK: LazyLock<Regex> = LazyLock::new(|| built_in(r#"(?i)^\s*(#|//|\*)|\b(example|description)s?["']?\s*[=:]"#));

/// What a change opens up or protects less.
pub(super) fn hints(file: &ChangedFile) -> Vec<String> {
    let more =
        |fits: &dyn Fn(usize, &str) -> bool| gained(file, |place, text| fits(place, text) && !TALK.is_match(text));
    let mut hints: Vec<&str> = Vec::new();
    if FILE.is_match(&file.path) {
        let is_open = |place, text: &str| EVERYWHERE.is_match(text) && !goes_out(&file.lines, place);
        let is_unlimited =
            |place, text: &str| WILDCARD.is_match(text) && allows(&file.lines, place) && !denies(&file.lines, place);
        hints.extend((more(&is_open) > 0).then_some(TO_EVERYONE));
        hints.extend((more(&is_unlimited) > 0).then_some(EVERYTHING));
        let is_opened = |(pattern, hint): &&(Regex, &str)| {
            let is_about_rights = [TO_EVERYONE, EVERYTHING].contains(hint);
            more(&|place, text| pattern.is_match(text) && !(is_about_rights && denies(&file.lines, place))) > 0
        };
        let opened = OPENS.iter().filter(is_opened);
        hints.extend(opened.map(|(_, hint)| *hint));
        hints.extend((more(&|_, text| PROTECTS.is_match(text)) < 0).then_some(UNPROTECTED));
    }
    hints.extend((more(&|_, text| UNCHECKED.is_match(text)) > 0).then_some("Turns off a security check"));
    let mut known = HashSet::new();
    hints.into_iter().filter(|hint| known.insert(*hint)).map(String::from).collect()
}

/// Whether an address is one that something may go to, which is hardly ever limited.
fn goes_out(lines: &[ChangedLine], place: usize) -> bool {
    let is_end = |line: &&ChangedLine| line.text.starts_with('}') || line.text.starts_with("---");
    let above = lines[place.saturating_sub(NEAR)..=place].iter().rev().take_while(|line| !is_end(line));
    let direction = above.filter_map(|line| DIRECTION.captures(&line.text)).next();
    let mut below = lines[place + 1..].iter().take(NEAR).take_while(|line| !is_end(line));
    direction.is_some_and(|found| found.get(1).is_some()) || below.any(|line| GOES_OUT.is_match(&line.text))
}

/// Whether this is a part of a rule that forbids something.
fn denies(lines: &[ChangedLine], place: usize) -> bool {
    // What was there before says nothing about what is there now.
    let other = if lines[place].kind == LineKind::Added { LineKind::Removed } else { LineKind::Added };
    let is_part = |line: &&ChangedLine| line.kind != other && !line.text.trim().is_empty();
    let first = place.saturating_sub(NEAR);
    let key = lines[first..=place].iter().rposition(|line| is_part(&line) && !LIST_ITEM.is_match(&line.text));
    let Some(key) = key.map(|key| first + key) else { return false };
    // In YAML, a rule ends where another item of the same list begins.
    let (_, column) = columns(&lines[key].text);
    let is_start = |line: &ChangedLine| {
        let (dash, start) = columns(&line.text);
        dash.is_some() && start <= column
    };
    let mut is_done = is_start(&lines[key]);
    let above = lines[first..key].iter().rev().filter(is_part).take_while(|line| {
        let is_over = is_done || line.text.trim_end().ends_with('{') || line.text.trim_start().starts_with('}');
        is_done = is_start(line);
        !is_over
    });
    let below = lines[key + 1..].iter().take(NEAR).filter(is_part).take_while(|line| {
        let is_next = is_start(line) && !LIST_ITEM.is_match(&line.text);
        !is_next && !line.text.trim_start().starts_with('}')
    });
    above.chain([&lines[key]]).chain(below).any(|line| DENIES.is_match(&line.text))
}

/// Where the dash of a list item is, if there is one, and where the text of a line begins.
pub(super) fn columns(line: &str) -> (Option<usize>, usize) {
    let text = line.trim_start();
    let begin = line.len() - text.len();
    match text.strip_prefix('-').filter(|rest| rest.is_empty() || rest.starts_with(' ')) {
        Some(rest) => (Some(begin), begin + 1 + rest.len() - rest.trim_start().len()),
        None => (None, begin),
    }
}

/// Whether the list that this line is in says what may be done.
fn allows(lines: &[ChangedLine], place: usize) -> bool {
    let mut above = lines[place.saturating_sub(NEAR)..place].iter().rev();
    above.find(|line| !LIST_ITEM.is_match(&line.text)).is_some_and(|line| ALLOWED.is_match(&line.text))
}
