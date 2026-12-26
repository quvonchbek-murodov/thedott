use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

const HIDDEN: &str = "[hidden]";
/// Of a variable with its default value, more than anybody writes.
const LONGEST_VARIABLE: usize = 200;
/// Anything shorter is rather a part of a pattern.
const SHORTEST_GIVEN: usize = 3;
const NAMES: &str =
    r"(?:pass(?:word|wd|phrase)|[_-](?:pass|pwd)|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credentials?)";
/// Parts of values that only stand for a real one.
const PLACEHOLDERS: [&str; 10] =
    ["example", "changeme", "change-me", "change_me", "your", "placeholder", "xxxx", "****", "dummy", "hidden"];

/// Passwords and keys that can be told by how they look. What is secret about each is in the last group, or all of it.
static KNOWN: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let patterns = [
        r"-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY(?: BLOCK)?-----|\z)",
        r"\b(?:sk-(?:ant|proj|svcacct|or)-[\w-]{20,}|sk-[A-Za-z0-9]{32,}|[sr]k_live_[A-Za-z0-9]{16,})",
        r"\b(?:gh[pousr]_[A-Za-z0-9]{30,}|github_pat_\w{40,}|gl(?:pat|rt|dt|ptt)-[\w-]{20,}|npm_[A-Za-z0-9]{36}|hf_[A-Za-z0-9]{30,})",
        r"\b(?:xox[abprs]-[\w-]{10,}|xapp-[\w-]{20,}|(?:AKIA|ASIA)[A-Z0-9]{16}\b|AIza[\w-]{35}|dop_v1_[a-f0-9]{60,})",
        r"\b(?:SG\.[\w-]{16,}\.[\w-]{16,}|eyJ[\w-]{10,}\.eyJ[\w-]{10,}\.[\w-]{10,}|AGE-SECRET-KEY-1[A-Z0-9]{50,})",
        r"\b(?:dckr_pat_[\w-]{20,}|pypi-AgE[\w-]{20,}|whsec_[A-Za-z0-9+/=]{24,}|hooks\.slack\.com/services/T\w+/B\w+/\w{8,})",
    ];
    compile(patterns.map(String::from).into())
});

/// Values that are only secret if they don’t stand for one.
static ASSIGNED: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    compile(vec![
        r"://[^\s:/@]*:([^\s/@]{3,})@".into(),
        // As in `~/.aws/credentials`, where spaces are around the sign.
        r#"(?i)aws_?secret_?access_?key["']?\s*[:=]\s*["']?([A-Za-z0-9/+]{40})(?:[^\w/+=]|$)"#.into(),
        r#"(?i)authorization["']?\s*[:=]\s*["']?(?:bearer|basic|token)\s+([\w.~+/=-]{12,})"#.into(),
    ])
});

/// Values that also have to look random, because code is full of these names.
static NAMED: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    compile(vec![
        format!(r#"(?i){NAMES}[\w-]*["']?\s*(?:=>|:=|=|:)\s*"([^"\s]{{8,}})""#),
        format!(r"(?i){NAMES}[\w-]*[\x22']?\s*(?:=>|:=|=|:)\s*'([^'\s]{{8,}})'"),
        // As in `.env` files, YAML and in front of commands.
        format!(r"(?im)(?:^|\s)[+-]?[\w.-]*{NAMES}\w*(?:=|:[ \t]+)([^\s\x22'`;,()\[\]{{}}<>]{{8,}})"),
        format!(r"(?i)\s--?[\w-]*{NAMES}[ =]([^\s\x22'`]{{8,}})"),
    ])
});

/// What passwords are called in commands.
const GIVEN_NAMES: &str = r"(?:pass(?:word|wd|phrase)\w*|(?:\b|[_.-])pass|\bpw|[_.-]pwd|(?-i:[A-Z]PASS)|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|\w_key)";

/// The same for headers, which can have several words.
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    let kind = r"\s*:\s*(?:(?:bearer|basic|token)\s+)?";
    let pattern = format!(
        r#"(?i)\s(?:-H|--header)[ =]?(\\?["']|\$')?(?:[\w-]*{GIVEN_NAMES}[\w-]*|(?:proxy-)?authorization|cookie){kind}"#
    );
    Regex::new(&pattern).expect("the built-in pattern is valid")
});

/// How programs are given passwords in a command. Each ends where the password begins.
static GIVEN: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let names = GIVEN_NAMES;
    compile(vec![
        format!(r"(?i){names}="),
        format!(r"(?i)\s--?[\w.-]*{names}\s+"),
        format!(r#"(?i)(?:{names}|\bpwd)\\?["']\s*:\s*"#),
        r"(?i);\s*pwd=".into(),
        format!(r"(?i)\sset\s+[\w.-]*{names}\s+"),
        r#"\s(?:-u|--user|--proxy-user)[ =]?["']?[^\s:\d"'][^\s:"']*:"#.into(),
        r#"\bcurl\b[^\n;|&]*?\s-[a-zA-Z]*u\s*["']?[^\s:"']+:"#.into(),
        r"\bmongo\w*\s(?:[^\n;|&]*?\s)?-p\s*".into(),
        r"\s-pass(?:in|out)?\s+pass:".into(),
        r"\b(?:mysql|mariadb)[\w-]*\b[^\n;|&]*?\s-p".into(),
        r"\bredis-cli\b[^\n;|&]*?\s-a\s*".into(),
        r"\bsshpass\s+-p\s*".into(),
        r"\bldap\w+\b[^\n;|&]*?\s-w\s*".into(),
        // Not the end of a name, as in `wget https://example.com/a.zip -P folder`.
        r"(?:^|[^\w.-])(?:zip|unzip)\b[^\n;|&]*?\s-P\s*".into(),
        r"(?:^|[^\w.-])7z\w*\b[^\n;|&]*?\s-p".into(),
        r#"(?:^|[^\w.-])(?:smbclient|rpcclient|net)\b[^\n;|&]*?\s(?:-U|--user)[ =]?["']?[^\s%"']+%"#.into(),
        r"\blogin\b[^\n;|&]*?\s-p[ =]?".into(),
        r"\bopenssl\s+enc\b[^\n;|&]*?\s-[kK]\s+".into(),
        r#"(?:^|[\s;|&])(?:https?|xhs?)\s(?:[^\n;|&]*?\s)?(?:-a|--auth)[ =]?["']?[^\s:"']+:"#.into(),
        r"\bhtpasswd\s(?:[^\n;|&]*?\s)?-\w*nb\w*\s+\S+\s+".into(),
        r"\bhtpasswd\s(?:[^\n;|&]*?\s)?-[a-mo-zA-Z]*b[a-mo-zA-Z]*\s+\S+\s+\S+\s+".into(),
        r"\bsqlcmd\b[^\n;|&]*?\s-P\s*".into(),
        r"\btwine\b[^\n;|&]*?\s-p[ =]?".into(),
        r#"\blftp\b[^\n;|&]*?\s-u[ ]?["']?[^\s,"']+,"#.into(),
        r"\b_auth=".into(),
    ])
});

static PORTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A(?:[\d.]+:)?\d+:\d+(?:/\w+)?(?:\s|\z)").expect("the built-in pattern is valid"));

/// In addresses, where what comes after the password tells that it is one.
static IN_ADDRESS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    compile(vec![r#"://[^\s:/@"']*:([^\s/@"']+)@"#.into(), r#"\b[\w.-]+:([^\s@"']+)@(?:tcp|unix)\("#.into()])
});

fn compile(patterns: Vec<String>) -> Vec<Regex> {
    patterns.iter().map(|pattern| Regex::new(pattern).expect("the built-in patterns are valid")).collect()
}

/// Where a text seems to hold passwords or keys. This finds the common kinds, not all of them.
pub fn find(text: &str) -> Vec<Range<usize>> {
    let known = KNOWN.iter().flat_map(|pattern| pattern.find_iter(text).map(|found| found.range()));
    let assigned = values(&ASSIGNED, text).filter(|value| is_real(&text[value.clone()]));
    // Anything else after it means that this is code.
    let is_whole =
        |end: usize| text[end..].chars().next().is_none_or(|next| next.is_whitespace() || "\"'`".contains(next));
    let named = values(&NAMED, text)
        .filter(|value| is_whole(value.end) && is_real(&text[value.clone()]) && looks_random(&text[value.clone()]));
    separate(known.chain(assigned).chain(named).collect())
}

/// Whether a file or its text is of a kind that often holds passwords. This is right too often rather than too seldom.
pub fn is_likely_in(path: &str, text: &str) -> bool {
    static PLACES: LazyLock<Regex> = LazyLock::new(|| {
        let names = r"(?i)(?:^|/)(?:\.env[^/]*|[^/]*\.env|\.netrc|\.pgpass|\.npmrc|\.pypirc|id_[a-z0-9]+|\.kube/config|kubeconfig|\.docker/config\.json|g?shadow-?|wp-config[^/]*|wpa_supplicant[^/]*)$";
        Regex::new(&format!(
            r"{names}|(?i)(?:secret|credential|password|vault)[^/]*$|\.(?:pem|key|p12|tfvars|htpasswd)$"
        ))
        .expect("a valid pattern")
    });
    // Code is full of these names, but settings only have them with a value.
    static SETTINGS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:\.(?:ya?ml|json|toml|ini|conf|cnf|cfg|properties|txt|service|sh|php|env[^/]*)|/\.?[^/.]+)$")
            .expect("a valid pattern")
    });
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r#"(?i)(?:{NAMES}|\b(?:auth|psk)\b)[\w-]*["']?\s*(?:=|:|,|\s)\s*["']?[^\s"'{{\[]"#))
            .expect("a valid pattern")
    });
    PLACES.is_match(path) || !find(text).is_empty() || SETTINGS.is_match(path) && VALUE.is_match(text)
}

/// Puts those that overlap together, in order.
fn separate(mut found: Vec<Range<usize>>) -> Vec<Range<usize>> {
    found.sort_unstable_by_key(|range| (range.start, range.end));
    let mut separate: Vec<Range<usize>> = Vec::new();
    for range in found {
        match separate.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => separate.push(range),
        }
    }
    separate
}

/// The text without what `find` finds in it.
pub fn hide(text: &str) -> String {
    without(text, find(text))
}

/// The same for commands, where also simple passwords can be told by where they are. Rather too much is hidden here than
/// too little.
pub fn hide_in_command(command: &str) -> String {
    let command = hide(command);
    let in_address: Vec<_> =
        values(&IN_ADDRESS, &command).filter(|value| !stands_for_another(&command[value.clone()])).collect();
    let command = without(&command, separate(in_address));
    let headers = HEADER.captures_iter(&command).filter_map(|found| {
        let begin = found.get(0)?.end();
        let rest = &command[begin..];
        let end = match found.get(1) {
            Some(quote) => closing(rest, quote.as_str()),
            None => word_end(&command, begin, 0) - begin,
        };
        (end > 0 && !stands_for_another(rest)).then_some(begin..begin + end)
    });
    // One can hold a command with another.
    let command = without(&command, separate(headers.collect()));
    let quotes = quotes(&command);
    let begins = GIVEN.iter().flat_map(|pattern| pattern.find_iter(&command)).map(|found| found.end());
    let mut begins: Vec<usize> = begins.collect();
    begins.sort_unstable();
    let mut given: Vec<Range<usize>> = Vec::new();
    for begin in begins {
        // Docker takes ports with the same letter.
        if command[..begin].trim_end().ends_with("-p") && PORTS.is_match(&command[begin..])
            || given.last().is_some_and(|last| begin < last.end)
            || stands_for_another(&command[begin..])
        {
            continue;
        }
        // A quotation mark in a text further up, as in “don’t”, can turn all that follow around.
        let next = command[begin..].chars().nth(1);
        let is_turned =
            quotes[begin] != 0 && command.as_bytes().get(begin) == Some(&quotes[begin]) && next.is_some_and(is_in_word);
        let end = word_end(&command, begin, if is_turned { 0 } else { quotes[begin] });
        if !command[begin..end].trim_matches(['"', '\'', '\\']).is_empty() {
            given.push(begin..end);
        }
    }
    without(&command, given)
}

/// Whether a command, or a rule about commands, seems to hold a password or key itself. Unlike hiding, this passes over
/// what only stands for one or says where it is, because nobody should have to look at that.
pub fn is_in_command(command: &str) -> bool {
    let hidden = hide_in_command(command);
    let mut parts = hidden.split(HIDDEN);
    let mut rest = parts.next().and_then(|start| command.strip_prefix(start)).unwrap_or_default();
    let mut parts = parts.peekable();
    while let Some(part) = parts.next() {
        let end = if parts.peek().is_none() { rest.len().checked_sub(part.len()) } else { rest.find(part) };
        let Some((value, after)) = end.and_then(|end| rest.split_at_checked(end)) else { return true };
        if is_given(value) {
            return true;
        }
        rest = after.strip_prefix(part).unwrap_or_default();
    }
    false
}

fn is_given(value: &str) -> bool {
    let value = value.trim_matches(['"', '\'', '\\']);
    // As in `docker build --secret id=…` and in patterns.
    let is_other = ["*", "id=", "type=", HIDDEN].iter().any(|start| value.starts_with(start));
    value.chars().count() >= SHORTEST_GIVEN && !is_other && is_real(value)
}

/// Where a text ends that began with this quotation mark.
fn closing(text: &str, quote: &str) -> usize {
    let mark = quote.trim_start_matches('$');
    // Inside of quotation marks that are themselves escaped, and of single ones, nothing else is.
    if quote.len() > 1 && mark == quote || quote == "'" {
        return text.find(mark).unwrap_or(text.len());
    }
    let mut is_escaped = false;
    let end = text.find(|letter: char| {
        let is_end = !is_escaped && mark.starts_with(letter);
        is_escaped = !is_escaped && letter == '\\';
        is_end
    });
    end.unwrap_or(text.len())
}

fn is_in_word(letter: char) -> bool {
    !letter.is_whitespace() && !";|&)\"'".contains(letter)
}

/// Whether a word is a variable, a file that is read or a place to fill in, and so not the password itself.
fn stands_for_another(word: &str) -> bool {
    // The shell fills in nothing here.
    if word.starts_with("'$") || word.starts_with("$'") {
        return false;
    }
    let word = word.trim_start_matches(['"', '\'', '\\']);
    // As in `${PASSWORD:-…}`.
    let start = word.char_indices().nth(LONGEST_VARIABLE).map_or(word, |(end, _)| &word[..end]);
    let variable = start.strip_prefix("${").map(|rest| rest.split_once('}').map_or(rest, |(variable, _)| variable));
    let default = variable.and_then(|variable| variable.split_once([':', '-', '='])).map(|(_, default)| default);
    let default = default.map(|default| default.trim_start_matches(['-', '=']));
    let has_default = default.is_some_and(|default| !default.is_empty() && !default.starts_with(['$', '?', '+']));
    !has_default && ["$", "<(", "{{", HIDDEN].iter().any(|start| word.starts_with(start))
}

/// The quotation mark that each place in a command is inside of, or 0, and the same for its end.
fn quotes(command: &str) -> Vec<u8> {
    let mut quote = 0;
    let mut is_escaped = false;
    let mut is_comment = false;
    let mut before = b' ';
    let mut quotes: Vec<u8> = Vec::with_capacity(command.len() + 1);
    for byte in command.bytes() {
        quotes.push(quote);
        is_comment = byte != b'\n' && (is_comment || quote == 0 && byte == b'#' && before.is_ascii_whitespace());
        before = byte;
        match byte {
            _ if is_comment => {}
            _ if is_escaped => is_escaped = false,
            b'\\' if quote != b'\'' => is_escaped = true,
            b'"' | b'\'' if quote == 0 => quote = byte,
            _ if quote != 0 && byte == quote => quote = 0,
            _ => {}
        }
    }
    quotes.push(quote);
    quotes
}

/// Where a word ends that begins inside of this quotation mark, or outside of any if it is 0.
fn word_end(command: &str, begin: usize, outer: u8) -> usize {
    let rest = &command[begin..];
    // As in `"{\"password\": \"…\"}"`.
    if let Some(inside) = rest.strip_prefix("\\\"").filter(|_| outer != 0) {
        return inside.find("\\\"").map_or(command.len(), |end| begin + end + 4);
    }
    // Only in this kind can a single quotation mark be a part of the text.
    let can_escape = rest.starts_with("$'");
    let mut quote = 0;
    let mut is_escaped = false;
    for (index, letter) in rest.char_indices() {
        match letter {
            _ if is_escaped => is_escaped = false,
            '\\' if quote != b'\'' || can_escape => is_escaped = true,
            _ if quote != 0 => quote = if letter == char::from(quote) { 0 } else { quote },
            _ if outer != 0 && letter == char::from(outer) => return begin + index,
            '"' => quote = b'"',
            '\'' => quote = b'\'',
            _ if letter.is_whitespace() || ";|&".contains(letter) => return begin + index,
            _ => {}
        }
    }
    command.len()
}

fn without(text: &str, ranges: Vec<Range<usize>>) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut end = 0;
    for range in ranges {
        shown += &text[end..range.start];
        shown += HIDDEN;
        end = range.end;
    }
    shown + &text[end..]
}

/// The first line with a password or key, without it.
pub fn first_place(text: &str) -> Option<String> {
    let start = find(text).first()?.start;
    let line = text[..start].matches('\n').count();
    let hidden = hide(text);
    hidden.lines().nth(line).map(|line| line.trim().to_string())
}

fn values<'a>(patterns: &'a [Regex], text: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
    patterns.iter().flat_map(|pattern| pattern.captures_iter(text)).filter_map(|found| Some(found.get(1)?.range()))
}

fn is_real(value: &str) -> bool {
    let lowercase = value.to_lowercase();
    !value.starts_with(['$', '{', '<', '%', '/', '~', '.', '['])
        && !PLACEHOLDERS.iter().any(|word| lowercase.contains(word))
}

/// Words and names of things in code have no digits, and calls have brackets.
fn looks_random(value: &str) -> bool {
    value.contains(|c: char| c.is_ascii_digit())
        && value.contains(|c: char| c.is_ascii_alphabetic())
        && !value.contains(['(', ')', '$'])
        && !value.contains("::")
}
