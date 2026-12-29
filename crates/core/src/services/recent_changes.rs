use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::models::file_item::file_name;
use crate::services::overview::{PATHS, seconds_since_1970};
use crate::services::plain_text::one_line;
use crate::services::shell_integration::quoted;
use crate::services::{FileError, SshConnection, script, timestamp};

/// Longer than all limits of the script together.
const PATIENCE: Duration = Duration::from_secs(60);
const LIMIT: usize = 8 * 1024 * 1024;
const DAY: u64 = 24 * 60 * 60;
/// How far back is looked. The script says so too.
const KEPT: u64 = 30 * DAY;
/// Until then, services start because the computer does.
const STARTING: u64 = 5 * 60;
const LONGEST_NAME: usize = 200;
/// How many things are named in a line.
const SHOWN_NAMES: usize = 3;

/// Only reads, and leaves out what isn’t there. Without the rights of an administrator, some files may be missing.
const LOOK: &str = r#"
LC_ALL=C; export LC_ALL
part() { printf '\001%s\n' "$1"; }
wait=; timeout 6 true 2>/dev/null && wait="timeout 6"
stopped() { [ "$1" = 124 ] || [ "$1" = 143 ]; }
changed() {
  if [ -r /proc/stat ]; then
    $wait find "$@" -type f -mtime -30 -exec stat -c '%Y %U %n' {} + 2>/dev/null
    # The largest number, so that it isn’t cut off below.
    stopped $? && echo '99999999999 unread'
  else find "$@" -type f -mtime -30 -exec stat -f '%m %Su %N' {} + 2>/dev/null; fi | sort -rn | uniq | head -n 2000
}
part now; date +%s; date +%z
part files
set --
for place in "$(cd /etc && pwd -P)" /usr/local/etc /usr/local/bin /usr/local/sbin /opt/homebrew/etc \
  /Library/LaunchDaemons /Library/LaunchAgents "$HOME/Library/LaunchAgents" "$HOME/.config/systemd" \
  /var/spool/cron "$HOME/.ssh/authorized_keys" /root/.ssh/authorized_keys /home/*/.ssh/authorized_keys; do
  [ -e "$place" ] && set -- "$@" "$place"
done
changed "$@" -xdev
if [ -r /proc/stat ]; then
  set --
  for folder in "$HOME" /opt /srv /var/www; do [ -d "$folder" ] && [ "$folder" != / ] && set -- "$@" "$folder"; done
  [ $# = 0 ] || changed "$@" -xdev -maxdepth 3 \
    \( -name 'compose*.y*ml' -o -name 'docker-compose*.y*ml' -o -name Dockerfile -o -name '.env*' -o -name '*.conf' \)
  part start; sed -n 's/^btime //p' /proc/stat
  part packages
  cat /var/log/dpkg.log.1 /var/log/dpkg.log 2>/dev/null | grep -E '^[^ ]+ [^ ]+ (install|upgrade|remove|purge) ' | tail -n 3000
  grep -E '\[ALPM\] (installed|upgraded|downgraded|removed) ' /var/log/pacman.log 2>/dev/null | tail -n 3000
  part rpm
  command -v rpm >/dev/null 2>&1 && {
    $wait rpm -qa --qf '%{INSTALLTIME} %{NAME} %{VERSION}-%{RELEASE}\n' 2>/dev/null
    stopped $? && echo '99999999999 unread'
  } | sort -rn | head -n 3000
  part services
  { $wait systemctl show '*.service' --no-pager -p Id,SubState,ActiveEnterTimestampMonotonic 2>/dev/null
    stopped $? && printf '\n\nunread\n'; } | head -n 9000
  part containers
  state=
  for tool in docker podman; do
    command -v $tool >/dev/null 2>&1 && state=unread &&
      created=$($wait $tool ps --format '{{.CreatedAt}}	{{.Names}}	{{.Image}}' 2>/dev/null) &&
      { printf '%s\n' "$created" | head -n 500; state=; break; }
  done
  echo "$state"
  part logins; { last -F -w -n 1000 || last -F -n 1000; } 2>/dev/null || echo unread
else
  part start; sysctl -n kern.boottime | sed -n 's/^{ sec = \([0-9]*\).*/\1/p'
  part brew
  for folder in /opt/homebrew/Cellar /usr/local/Cellar; do [ -d "$folder" ] && stat -f '%m %Su %N' "$folder"/*/* 2>/dev/null; done
fi
exit 0
"#;

/// Change by themselves, or along with packages.
const NOISE: [&str; 10] = [
    "/etc/ld.so.cache",
    "/etc/.pwd.lock",
    "/etc/adjtime",
    "/etc/mtab",
    "/etc/.updated",
    "/etc/aliases.db",
    "/etc/cups/subscriptions.conf",
    "/etc/cups/subscriptions.conf.O",
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/apparmor.d/cache",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Start,
    Packages,
    File,
    Service,
    Container,
    Login,
}

/// Something that has changed on a computer, or several things at once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// In seconds since 1970.
    pub at: u64,
    pub kind: ChangeKind,
    pub text: String,
    /// All that belongs to it, one in each line.
    pub names: String,
    pub next: Option<Next>,
}

/// How to find out more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    Open(String),
    Run(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecentChanges {
    /// The latest first.
    pub list: Vec<Change>,
    /// What there is, but couldn’t be looked at.
    pub unread: Vec<&'static str>,
}

/// What has changed on this Mac or a server in the last 30 days. Blocks until done. `None` if it
/// took too long or was cancelled.
pub fn read(connection: Option<&SshConnection>, is_cancelled: &AtomicBool) -> Result<Option<RecentChanges>, FileError> {
    let output = script::run_within(connection, &format!("{PATHS}{LOOK}"), LIMIT, PATIENCE, is_cancelled)?;
    Ok(output.map(|output| changes(&String::from_utf8_lossy(&output))))
}

/// What an agent has to know to look into them. `server` is `None` for this Mac.
pub fn message(server: Option<&str>, changes: &[&Change]) -> String {
    let place = server.map_or_else(|| "this computer".into(), |name| format!("the server {}", shown(name)));
    let list = changes.iter().rev().filter_map(|change| {
        let time = timestamp::system_time(change.at)?;
        let time = format!("{} {}", timestamp::full_day(time)?, timestamp::exact_clock(time)?);
        Some(format!("- {time}: {}\n", change.text))
    });
    let list: String = list.collect();
    format!(
        "This has changed on {place}, in my local time:\n\n{list}\nFind out whether one of these explains what is wrong \
         there, and tell me before you change anything.\n"
    )
}

fn changes(output: &str) -> RecentChanges {
    let part = |name: &str| {
        let mut parts = output.split('\u{1}').filter_map(|part| part.split_once('\n'));
        parts.find(|(title, _)| *title == name).map(|(_, text)| text).unwrap_or_default()
    };
    let mut lines = part("now").lines();
    let now: u64 = lines.next().and_then(|now| now.parse().ok()).unwrap_or_default();
    // Logs are written in local time. When the clocks have changed since, older ones are off by an hour.
    let zone = lines.next().and_then(offset).unwrap_or_default();
    let start = part("start").trim().parse::<u64>().ok();
    let started = start.map(|at| Change {
        at,
        kind: ChangeKind::Start,
        text: "The computer started".into(),
        names: String::new(),
        next: None,
    });
    let mut changes: Vec<_> = started.into_iter().chain(files(part("files"))).collect();
    changes.extend(packages(part("packages"), part("rpm"), part("brew"), zone));
    changes.extend(services(part("services"), start.unwrap_or_default()));
    changes.extend(containers(part("containers")));
    changes.extend(logins(part("logins"), zone));
    changes.retain(|change| change.at + KEPT >= now);
    changes.sort_by_key(|change| std::cmp::Reverse(change.at));
    let parts = [
        ("files", "files"),
        ("rpm", "packages"),
        ("services", "services"),
        ("containers", "containers"),
        ("logins", "logins"),
    ];
    let is_unread = |name: &str| part(name).lines().any(|line| ["unread", "99999999999 unread"].contains(&line));
    let unread = parts.into_iter().filter(|(name, _)| is_unread(name)).map(|(_, title)| title).collect();
    RecentChanges { list: changes, unread }
}

/// Reads `+0530`.
fn offset(text: &str) -> Option<i64> {
    let number: i64 = text.trim().parse().ok()?;
    Some((number / 100 * 60 + number % 100) * 60)
}

/// The moment of a time that was written in local time as if it were UTC.
fn moment(local: i64, zone: i64) -> Option<u64> {
    u64::try_from(local - zone).ok()
}

/// Something that happened, and what it belongs to.
type Event<'a> = (String, u64, &'a str);

/// Events of the same kind with no longer pause between them, with the time of the last one.
fn grouped(mut events: Vec<Event<'_>>, pause: u64) -> Vec<(String, u64, Vec<&str>)> {
    events.sort();
    let is_same = |one: &Event, next: &Event| one.0 == next.0 && next.1 - one.1 <= pause;
    let groups = events.chunk_by(is_same).filter_map(|group| {
        let (kind, at, _) = group.last()?;
        let mut names: Vec<_> = group.iter().map(|(.., name)| *name).collect();
        names.sort_unstable();
        names.dedup();
        Some((kind.clone(), *at, names))
    });
    groups.collect()
}

/// Such as `nginx, openssl, curl and 12 more`.
fn named(names: &[&str]) -> String {
    let list = names.iter().take(SHOWN_NAMES).map(|name| shown(name)).collect::<Vec<_>>().join(", ");
    match names.len().saturating_sub(SHOWN_NAMES) {
        0 => list,
        more => format!("{list} and {more} more"),
    }
}

fn all(names: &[&str]) -> String {
    names.iter().map(|name| shown(name)).collect::<Vec<_>>().join("\n")
}

fn files(text: &str) -> Vec<Change> {
    let is_noise = |path: &str| {
        // On a Mac, the folder is a link to this.
        let path = path.strip_prefix("/private").unwrap_or(path);
        NOISE.contains(&path) || [".swp", ".lock", "~"].iter().any(|end| path.ends_with(end)) || {
            // These are the copies that are made before a user or group is changed.
            path.starts_with("/etc/") && path.ends_with('-')
        }
    };
    let events = text.lines().filter_map(|line| {
        let (time, rest) = line.split_once(' ')?;
        let (owner, path) = rest.split_once(' ')?;
        let folder = &path[..path.rfind('/')?];
        (!is_noise(path))
            .then(|| (format!("{owner} {folder}"), time.parse().ok()))
            .and_then(|(key, at)| Some((key, at?, path)))
    });
    let groups = grouped(events.collect(), 2 * 60).into_iter().map(|(key, at, paths)| {
        let folder = key.split_once(' ').map_or("", |(_, folder)| folder);
        let (text, next) = match paths[..] {
            [path] => {
                let decides_logins = path.ends_with("/.ssh/authorized_keys");
                let text = if decides_logins { format!("who may log in: {}", shown(path)) } else { shown(path) };
                (text, Some(Next::Open(path.into())))
            }
            _ => {
                let names: Vec<_> = paths.iter().map(|path| file_name(path)).collect();
                (format!("{} in {}", named(&names), shown(folder)), None)
            }
        };
        Change { at, kind: ChangeKind::File, text: format!("Changed {text}"), names: all(&paths), next }
    });
    groups.collect()
}

fn packages(log: &str, rpm: &str, brew: &str, zone: i64) -> Vec<Change> {
    let logged = log.lines().filter_map(|line| {
        let (time, action, name) = if let Some(line) = line.strip_prefix('[') {
            // `[2026-12-24T10:11:12+0100] [ALPM] upgraded nginx (1.26-1 -> 1.27-1)`
            let (time, rest) = line.split_once("] [ALPM] ")?;
            let (action, name) = rest.split_once(' ')?;
            let zone = time.get(19..).and_then(offset).unwrap_or(zone);
            (moment(timestamp::seconds(time)?, zone)?, action, name)
        } else {
            // `2026-12-24 10:11:12 upgrade nginx:amd64 1.26-1 1.27-1`
            let (time, rest) = (line.get(..19)?, line.get(20..)?);
            let (action, name) = rest.split_once(' ')?;
            (moment(timestamp::seconds(time)?, zone)?, action, name)
        };
        let action = match action {
            "install" | "installed" => "Installed",
            "remove" | "purge" | "removed" => "Removed",
            _ => "Updated",
        };
        Some((action.to_string(), time, name))
    });
    let known = rpm.lines().filter_map(|line| {
        let (time, name) = line.split_once(' ').filter(|(_, name)| *name != "unread")?;
        Some(("Installed or updated".to_string(), time.parse().ok()?, name))
    });
    let poured = brew.lines().filter_map(|line| {
        // The folder is named after the version, and the one around it after the package.
        let (time, rest) = line.split_once(' ')?;
        let (_, path) = rest.split_once("/Cellar/")?;
        Some(("Installed or updated".to_string(), time.parse().ok()?, path))
    });
    let groups = grouped(logged.chain(known).chain(poured).collect(), 10 * 60);
    let changes = groups.into_iter().map(|(action, at, names)| {
        let text = match names[..] {
            [name] => with_versions(name),
            _ => {
                let mut plain: Vec<_> = names.iter().filter_map(|name| name.split([' ', ':', '/']).next()).collect();
                plain.dedup();
                named(&plain)
            }
        };
        Change { at, kind: ChangeKind::Packages, text: format!("{action} {text}"), names: all(&names), next: None }
    });
    changes.collect()
}

/// Writes `nginx:amd64 1.26-1 1.27-1` in a way that is easier to read, and others as they are.
fn with_versions(package: &str) -> String {
    let words: Vec<_> = package.split_whitespace().collect();
    let [name, before, after] = words[..] else { return shown(package) };
    let name = name.split(':').next().unwrap_or(name);
    shown(&match (before, after) {
        (version, "<none>") | ("<none>", version) => format!("{name} {version}"),
        _ if before.starts_with('(') => return shown(package),
        _ => format!("{name} {before} → {after}"),
    })
}

/// Reads blocks such as `Id=nginx.service`, `ActiveEnterTimestampMonotonic=8230000`, `SubState=running`. The time is in
/// microseconds since the start of the computer. Only the latest start of each is known.
fn services(text: &str, start: u64) -> Vec<Change> {
    let events = text.split("\n\n").filter_map(|block| {
        let value = |name: &str| block.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('='));
        let after = value("ActiveEnterTimestampMonotonic")?.parse::<u64>().ok()? / 1_000_000;
        let name = value("Id")?;
        let is_new = value("SubState")? == "running" && after > STARTING && !name.starts_with("user@");
        is_new.then(|| (String::new(), start + after, name))
    });
    let changes = grouped(events.collect(), 60).into_iter().map(|(_, at, units)| {
        let names: Vec<_> = units.iter().map(|unit| unit.trim_end_matches(".service")).collect();
        let next = (units.len() == 1).then(|| {
            // What it said before it was started again tells why.
            let since = at.saturating_sub(STARTING);
            Next::Run(format!("sudo journalctl -u {} --since @{since} --no-pager | head -n 200", quoted(units[0])))
        });
        Change { at, kind: ChangeKind::Service, text: format!("Started {}", named(&names)), names: all(&units), next }
    });
    changes.collect()
}

/// Reads `2026-12-24 10:11:12 +0100 CET`, the name and the image.
fn containers(text: &str) -> Vec<Change> {
    let events = text.lines().filter_map(|line| {
        let (time, rest) = line.split_once('\t')?;
        let zone = time.split_whitespace().find(|word| word.starts_with(['+', '-'])).and_then(offset)?;
        Some((String::new(), moment(timestamp::seconds(time)?, zone)?, rest))
    });
    let changes = grouped(events.collect(), 60).into_iter().map(|(_, at, rows)| {
        let text = match rows[..] {
            [row] => row
                .split_once('\t')
                .map_or_else(|| shown(row), |(name, image)| format!("{} from {}", shown(name), shown(image))),
            _ => named(&rows.iter().filter_map(|row| row.split('\t').next()).collect::<Vec<_>>()),
        };
        Change { at, kind: ChangeKind::Container, text: format!("Created {text}"), names: all(&rows), next: None }
    });
    changes.collect()
}

/// Reads `root  pts/0  203.0.113.5  Fri Dec 25 10:00:00 2026   still logged in`.
fn logins(text: &str, zone: i64) -> Vec<Change> {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let events = text.lines().filter_map(|line| {
        let words: Vec<_> = line.split_whitespace().collect();
        let day = words.iter().position(|word| DAYS.contains(word)).filter(|day| *day >= 2)?;
        let user = words[0];
        if ["reboot", "shutdown", "runlevel"].contains(&user) || words[1] == "begins" {
            return None;
        }
        let from = if day > 2 { format!(" from {}", words[2]) } else { String::new() };
        let time = seconds_since_1970(&words.get(day + 1..day + 5)?.join(" "))?;
        // Each day is on its own, or somebody who comes every hour would only be there once.
        Some((format!("{} {user}{from}", time / DAY as i64), moment(time, zone)?, line))
    });
    let changes = grouped(events.collect(), DAY).into_iter().map(|(who, at, lines)| {
        let who = who.split_once(' ').map_or("", |(_, who)| who);
        let count = if lines.len() > 1 { format!(", {} times", lines.len()) } else { String::new() };
        let text = format!("Login of {}{count}", shown(who));
        Change { at, kind: ChangeKind::Login, text, names: all(&lines), next: None }
    });
    changes.collect()
}

fn shown(name: &str) -> String {
    one_line(name, LONGEST_NAME)
}
