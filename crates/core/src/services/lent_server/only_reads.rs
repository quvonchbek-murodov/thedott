/// Commands that only show something, whatever their arguments are.
const READERS: [&str; 68] = [
    "basename",
    "cat",
    "cd",
    "cmp",
    "column",
    "comm",
    "cut",
    "df",
    "diff",
    "dig",
    "dirname",
    "du",
    "echo",
    "egrep",
    "false",
    "fgrep",
    "findmnt",
    "free",
    "getent",
    "getfacl",
    "grep",
    "groups",
    "head",
    "hexdump",
    "host",
    "id",
    "iostat",
    "jq",
    "last",
    "ls",
    "lsblk",
    "lscpu",
    "lsmod",
    "lsof",
    "md5sum",
    "mpstat",
    "namei",
    "netstat",
    "nl",
    "nproc",
    "nslookup",
    "od",
    "paste",
    "pgrep",
    "pidof",
    "printenv",
    "printf",
    "ps",
    "pwd",
    "readlink",
    "realpath",
    "seq",
    "sha1sum",
    "sha256sum",
    "sleep",
    "stat",
    "strings",
    "tac",
    "tail",
    "test",
    "tr",
    "true",
    "type",
    "uname",
    "uptime",
    "vmstat",
    "wc",
    "zcat",
];
/// With these words first, and options after them.
const FIRST_WORDS: [(&str, &[&str]); 15] = [
    (
        "systemctl",
        &[
            "status",
            "show",
            "cat",
            "list-units",
            "list-timers",
            "list-unit-files",
            "list-sockets",
            "list-dependencies",
            "is-active",
            "is-enabled",
            "is-failed",
            "is-system-running",
            "get-default",
            "--failed",
        ],
    ),
    (
        "docker",
        &[
            "ps",
            "logs",
            "inspect",
            "images",
            "stats",
            "top",
            "version",
            "info",
            "port",
            "diff",
            "events",
            "container ls",
            "container logs",
            "container inspect",
            "container stats",
            "container top",
            "image ls",
            "image inspect",
            "image history",
            "volume ls",
            "volume inspect",
            "network ls",
            "network inspect",
            "system df",
            "system info",
            "compose ps",
            "compose logs",
            "compose ls",
            "compose top",
            "compose images",
        ],
    ),
    (
        "kubectl",
        &[
            "get",
            "describe",
            "logs",
            "top",
            "events",
            "explain",
            "version",
            "api-resources",
            "api-versions",
            "config get-contexts",
            "config current-context",
            "config view",
            "rollout status",
            "rollout history",
            "auth can-i",
        ],
    ),
    ("helm", &["list", "ls", "status", "history", "get", "version"]),
    (
        "git",
        &[
            "status",
            "log",
            "diff",
            "show",
            "rev-parse",
            "describe",
            "ls-files",
            "blame",
            "remote -v",
            "stash list",
            "branch -a",
            "branch -v",
            "branch -vv",
            "branch --show-current",
        ],
    ),
    ("nginx", &["-t", "-T", "-v", "-V"]),
    ("apachectl", &["configtest", "-S", "-t"]),
    ("sshd", &["-t", "-T"]),
    ("crontab", &["-l"]),
    ("ufw", &["status"]),
    ("nft", &["list"]),
    ("dpkg", &["-l", "-L", "-s", "-S"]),
    ("apt", &["list", "show", "policy"]),
    ("apt-cache", &["show", "policy", "search"]),
    ("supervisorctl", &["status"]),
];
/// Show something without arguments, and could change it with some.
const ALONE: [&str; 9] = ["arch", "who", "w", "whoami", "mount", "env", "hostnamectl", "timedatectl", "resolvectl"];
/// Options with which these write or run something: single letters, which can be joined, and long ones, which can be
/// shortened.
const FORBIDDEN: [(&str, &str, &[&str]); 16] = [
    (
        "journalctl",
        "",
        &[
            "--vacuum-size",
            "--vacuum-time",
            "--vacuum-files",
            "--rotate",
            "--flush",
            "--sync",
            "--relinquish-var",
            "--smart-relinquish-var",
            "--setup-keys",
            "--update-catalog",
            "--cursor-file",
            "--image",
        ],
    ),
    ("find", "", &["-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf", "-fls"]),
    ("sort", "o", &["--output", "--compress-program"]),
    ("file", "C", &["--compile"]),
    ("ss", "KD", &["--kill", "--diag"]),
    ("dmesg", "CcDEn", &["--clear", "--read-clear", "--console-off", "--console-on", "--console-level"]),
    ("git", "", &["--output", "--ext-diff", "--textconv", "--show-signature"]),
    (
        "kubectl",
        "k",
        &[
            "--kubeconfig",
            "--kuberc",
            "--kustomize",
            "--cache-dir",
            "--profile",
            "--profile-output",
            "--log-file",
            "--log-dir",
        ],
    ),
    // Podman can take its place.
    (
        "docker",
        "",
        &[
            "--cpu-profile",
            "--memory-profile",
            "--root",
            "--runroot",
            "--runtime",
            "--conmon",
            "--hooks-dir",
            "--tmpdir",
        ],
    ),
    ("systemctl", "H", &["--host", "--image"]),
    ("lsof", "D", &[]),
    // Sets the counters to zero on FreeBSD.
    ("netstat", "z", &[]),
    ("apt", "oc", &["--option", "--config-file"]),
    ("apt-cache", "ocps", &["--option", "--config-file", "--pkg-cache", "--src-cache"]),
    ("helm", "", &["--kubeconfig"]),
    ("ping", "f", &["--flood"]),
];
/// Short options with a value, which can follow in the same word and is not made of options.
const WITH_VALUE: [(&str, &str); 2] = [("kubectl", "nlofcLv"), ("lsof", "iupcdgsF")];
/// Stands in front of a sign that the shell fills in with names of files. No word can have it.
const FILLED_IN: char = '\0';
const LONGEST: usize = 4000;

/// Whether a command for a shell surely only shows something. What isn’t known counts as if it could change something, so
/// this says no to much that is harmless. It has to be right about the rest, also if a shell reads quotes unlike `sh`.
pub fn only_reads(command: &str) -> bool {
    command.len() <= LONGEST
        && !command.contains(|character: char| character.is_control() && !matches!(character, '\n' | '\t'))
        && commands(command).is_some_and(|commands| !commands.is_empty() && commands.iter().all(|it| is_reader(it)))
}

/// The commands in a line with their words, or `None` if there is something that this doesn’t understand for sure, such
/// as variables, groups, or output to files.
fn commands(line: &str) -> Option<Vec<Vec<String>>> {
    let mut commands = Vec::new();
    let mut words: Vec<String> = Vec::new();
    // `None` between words, because an empty one in quotes counts too.
    let mut word: Option<String> = None;
    let mut rest = line.chars().peekable();
    while let Some(character) = rest.next() {
        match character {
            ' ' | '\t' => words.extend(word.take()),
            '\'' => {
                let word = word.get_or_insert_default();
                let mut last = None;
                loop {
                    match rest.next()? {
                        // In fish, this quote would not be the end.
                        '\'' if last == Some('\\') => return None,
                        '\'' => break,
                        character => {
                            word.push(character);
                            last = Some(character);
                        }
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match rest.next()? {
                        '"' => break,
                        '`' => return None,
                        '$' if !matches!(rest.peek(), Some('"' | ' ' | '|' | ')')) => return None,
                        '\\' => match rest.next()? {
                            // In csh, this quote would be the end.
                            '"' | '\n' => return None,
                            escaped @ ('\\' | '$' | '`') => word.push(escaped),
                            other => word.extend(['\\', other]),
                        },
                        character => word.push(character),
                    }
                }
            }
            // In fish, a letter would stand for something else, such as `\x2d` for a hyphen.
            '\\' => {
                let escaped = rest.next().filter(|next| *next != '\n' && !next.is_ascii_alphanumeric())?;
                word.get_or_insert_default().push(escaped);
            }
            '|' | ';' | '\n' | '&' => {
                if character == '&' {
                    match rest.next()? {
                        '&' => {}
                        '>' => {
                            words.extend(word.take());
                            skip_output(&mut rest)?;
                            while rest.next_if(|next| matches!(next, ' ' | '\t')).is_some() {}
                            // Where `sh` is `dash`, the command ends at the `&`, and a new one would follow.
                            if !matches!(rest.peek(), None | Some('\n' | ';' | '|' | '&')) {
                                return None;
                            }
                            continue;
                        }
                        _ => return None,
                    }
                } else if character == '|' && matches!(rest.peek(), Some('|')) {
                    rest.next();
                }
                words.extend(word.take());
                if !words.is_empty() {
                    commands.push(std::mem::take(&mut words));
                }
            }
            '>' => {
                // The number in front of it says which output.
                if word.as_ref().is_some_and(|word| word != "1" && word != "2") {
                    words.extend(word.take());
                }
                word = None;
                skip_output(&mut rest)?;
            }
            '#' if word.is_none() => return None,
            '`' | '$' | '<' | '(' | ')' | '{' | '}' | '!' | '^' => return None,
            '*' | '?' | '[' => word.get_or_insert_default().extend([FILLED_IN, character]),
            character => word.get_or_insert_default().push(character),
        }
    }
    words.extend(word);
    if !words.is_empty() {
        commands.push(words);
    }
    Some(commands)
}

/// Reads where output goes, which is fine if it goes nowhere or to the other output.
fn skip_output(rest: &mut std::iter::Peekable<std::str::Chars>) -> Option<()> {
    while rest.next_if(|next| *next == ' ').is_some() {}
    let mut place = String::new();
    while let Some(next) = rest.next_if(|next| next.is_ascii_alphanumeric() || matches!(next, '/' | '&')) {
        // A second one begins something else, as in `&1&&`.
        if next == '&' && !place.is_empty() {
            return None;
        }
        place.push(next);
    }
    let ends = matches!(rest.peek(), None | Some(' ' | '\t' | '\n' | ';' | '|'));
    (ends && matches!(&*place, "/dev/null" | "&1" | "&2")).then_some(())
}

fn is_reader(words: &[String]) -> bool {
    let Some((program, arguments)) = words.split_first() else { return false };
    let folders = ["/bin/", "/usr/bin/", "/sbin/", "/usr/sbin/", "/usr/local/bin/"];
    let program = folders.iter().find_map(|folder| program.strip_prefix(folder)).unwrap_or(program);
    let forbidden = FORBIDDEN.iter().find(|(name, ..)| *name == program);
    // Names of files can look like options, and nobody knows how many there are.
    let is_only_shown = READERS.contains(&program) && forbidden.is_none() || matches!(program, "sudo" | "timeout");
    let may_be_option = |word: &String| word.starts_with([FILLED_IN, '-']) || program == "uniq";
    if !is_only_shown && arguments.iter().any(|word| word.contains(FILLED_IN) && may_be_option(word)) {
        return false;
    }
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let arguments = after_place(program, &arguments);
    let first = arguments.first().copied();
    let is_option = |word: &&&str| word.starts_with('-') && word.len() > 1;
    let with_value = WITH_VALUE.iter().find(|(name, _)| *name == program).map_or("", |(_, letters)| letters);
    let has_forbidden = forbidden.is_some_and(|(_, letters, long)| {
        arguments.iter().any(|argument| {
            // `kubectl` takes both signs.
            let name = argument.split('=').next().unwrap_or_default().replace('_', "-");
            let is_long = long.iter().any(|option| option.starts_with(&name)) && name.len() > 2;
            let short = argument.strip_prefix('-').filter(|short| !short.starts_with('-')).unwrap_or_default();
            let mut options = short.chars().take_while(|letter| !with_value.contains(*letter));
            is_long || options.any(|letter| letters.contains(letter))
        })
    });
    if has_forbidden {
        return false;
    }
    match program {
        "sudo" => match arguments {
            ["-n", rest @ ..] | rest => is_reader(&rest.iter().map(|word| word.to_string()).collect::<Vec<_>>()),
        },
        "hostname" => arguments.iter().all(|argument| matches!(*argument, "-f" | "-s" | "-d" | "-i" | "-I")),
        "timeout" => {
            let is_time = first.is_some_and(|time| time.starts_with(|first: char| first.is_ascii_digit()));
            is_time && is_reader(&words[2..])
        }
        "command" => matches!(first, Some("-v" | "-V")),
        "journalctl" | "find" | "sort" | "file" | "ss" | "dmesg" => true,
        // Without this, it would wait for keys, some of which stop programs.
        "top" => arguments.iter().any(|argument| argument.starts_with("-b")),
        "ping" => arguments.iter().any(|argument| argument.starts_with("-c")),
        // The second file would be written, and on BSD everything after the first is one.
        "uniq" => arguments
            .split_last()
            .is_none_or(|(_, options)| options.iter().all(|word| is_option(&word) && *word != "--")),
        // In some shells, these run what is in the brackets of `a[$(…)]`, and the option changes variables.
        "printf" | "test" => {
            let is_run = |word: &&str| word.contains('[') && word.contains(['$', '`']);
            let has_option = program == "printf" && first.is_some_and(|word| word.starts_with('-'));
            !has_option && !arguments.iter().any(is_run)
        }
        // The signature is checked by a program from the settings, which also makes files.
        "git" if arguments.iter().any(|argument| argument.contains("%G")) => false,
        "date" => {
            arguments.iter().all(|argument| argument.starts_with('+') || matches!(*argument, "-u" | "-R" | "-Is"))
        }
        "sysctl" => arguments.iter().all(|argument| {
            matches!(*argument, "-a" | "-n" | "-e") || !argument.starts_with('-') && !argument.contains('=')
        }),
        "ip" => {
            let words: Vec<_> = arguments
                .iter()
                .filter(|word| !matches!(**word, "-4" | "-6" | "-s" | "-o" | "-d" | "-br" | "-brief" | "-j"))
                .collect();
            let is_known =
                |object: &str| matches!(object, "a" | "addr" | "address" | "link" | "route" | "r" | "neigh" | "rule");
            match &words[..] {
                [object] => is_known(object),
                [object, verb, ..] => is_known(object) && matches!(**verb, "show" | "list" | "ls" | "get"),
                [] => false,
            }
        }
        "sed" => match arguments {
            ["-n", script, files @ ..] => {
                script.strip_suffix('p').is_some_and(|lines| {
                    !lines.is_empty() && lines.chars().all(|c| c.is_ascii_digit() || c == ',' || c == '$')
                }) && !files.iter().any(|file| file.starts_with('-'))
            }
            _ => false,
        },
        "awk" => {
            let rest = match arguments {
                ["-F", _, rest @ ..] => rest,
                [separator, rest @ ..] if separator.starts_with("-F") => rest,
                rest => rest,
            };
            rest.split_first().is_some_and(|(script, files)| {
                !script.starts_with('-')
                    && !["system", "|", ">", "@", "getline"].iter().any(|part| script.contains(part))
                    && !files.iter().any(|file| file.starts_with('-'))
            })
        }
        "curl" => {
            let mut arguments = arguments.iter();
            while let Some(argument) = arguments.next() {
                let is_plain = match *argument {
                    "--silent" | "--show-error" | "--fail" | "--head" | "--include" | "--insecure" | "--location" => {
                        true
                    }
                    "-m" | "--max-time" | "--connect-timeout" => {
                        arguments.next().is_some_and(|time| time.parse::<f32>().is_ok())
                    }
                    "-o" | "--output" => arguments.next() == Some(&"/dev/null"),
                    // It can name files to write to.
                    "-w" | "--write-out" => arguments.next().is_some_and(|format| !format.contains("output{")),
                    flags if flags.starts_with('-') => {
                        flags.len() > 1 && flags[1..].chars().all(|flag| "sSfIikLv46".contains(flag))
                    }
                    // Others, such as `file:`, only read as well, but those of mail servers can do more.
                    address => {
                        let is_web = address.starts_with("http://") || address.starts_with("https://");
                        // Old versions send line breaks along, which some servers take for commands.
                        (is_web || !address.contains("://")) && !address.contains(['\n', '\t'])
                    }
                };
                if !is_plain {
                    return false;
                }
            }
            true
        }
        _ if ALONE.contains(&program) => arguments.is_empty(),
        _ if READERS.contains(&program) => true,
        _ => FIRST_WORDS.iter().filter(|(name, _)| *name == program).any(|(_, starts)| {
            starts.iter().any(|start| {
                let mut start = start.split(' ');
                let mut arguments = arguments.iter();
                start.all(|word| arguments.next() == Some(&word))
            }) && starts_only_with_reading(program, arguments)
        }),
    }
}

/// Leaves out the options that say where to look, which many write before what to do.
fn after_place<'a>(program: &str, mut arguments: &'a [&'a str]) -> &'a [&'a str] {
    let (alone, with_value): (&[&str], &[&str]) = match program {
        "kubectl" => (&[], &["-n", "--namespace", "--context"]),
        "git" => (&["--no-pager"], &["-C"]),
        "systemctl" => (&["--no-pager", "--user"], &[]),
        "nft" => (&["-a", "-n", "-nn", "-s", "-j"], &[]),
        _ => return arguments,
    };
    loop {
        arguments = match arguments {
            [option, rest @ ..] if alone.contains(option) => rest,
            [option, _, rest @ ..] if with_value.contains(option) => rest,
            [option, rest @ ..] if option.split_once('=').is_some_and(|(name, _)| with_value.contains(&name)) => rest,
            _ => return arguments,
        };
    }
}

/// Some take more than one thing to do, or options that have the same names elsewhere and write here.
fn starts_only_with_reading(program: &str, arguments: &[&str]) -> bool {
    match program {
        // `git branch -a name` would make a branch, and `git remote -v add` works too.
        "git" if matches!(arguments[0], "branch" | "remote") => arguments.len() == 2,
        "nginx" | "sshd" | "apachectl" | "crontab" => arguments.len() == 1,
        // It puts the words together, and reads them like a file with several commands.
        "nft" => arguments.iter().all(|word| word.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))),
        // Options could name programs to run.
        "dpkg" => !arguments[1..].iter().any(|argument| argument.starts_with('-')),
        "systemctl" => {
            arguments[0] != "--failed" || arguments[1..].iter().all(|argument| argument.starts_with("--no-"))
        }
        _ => true,
    }
}
