use crate::services::server_checks::Finding;
use crate::services::shell_integration::quoted;
use crate::services::{plain_text, secrets};

const MAX_JOBS: usize = 200;
const LONGEST_COMMAND: usize = 400;
/// More isn’t needed to find it.
const SHOWN_COMMAND: usize = 80;
/// What `LOOK` cuts off after, in bytes, with some less in case letters were cut.
const MOST_READ: usize = 60_000 - 4;
/// What systems come with, which only hides the jobs that somebody has set up.
const SYSTEM_JOBS: [&str; 4] = ["run-parts ", "e2scrub_all", "debian-sa1", "/usr/share/mdadm/checkarray"];
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// Goes with the script of the overview. Cron writes each `crontab -l` into the log of the system, so this mustn’t be
/// asked for all the time.
pub(super) const LOOK: &str = r#"
part "own jobs"; command -v crontab >/dev/null 2>&1 && $wait crontab -l 2>/dev/null </dev/null | head -c 60000
part "system jobs"; for file in /etc/crontab /etc/cron.d/*; do
  case ${file##*/} in *.*|*~) continue ;; esac
  [ -f "$file" ] && [ -r "$file" ] && { head -c 20000 -- "$file"; echo; }
done | head -c 60000
part "skipped jobs"
for file in "$(command -v crond 2>/dev/null)" /usr/sbin/crond; do
  case $(readlink -f "$file" 2>/dev/null) in *busybox*) echo busybox; break ;; esac
done
was_put_aside() {
  case ${1##*/} in *~|*.bak|*.old|*.orig|*.save|*.disabled|*.off|*.tmp|*.swp|*.example|*.sample|*.[0-9]*) return 0 ;;
    *.dpkg-*|*.ucf-*|*.rpm*) return 0 ;; esac
  return 1
}
# The one of Debian is strict about names and rights. Others have other rules.
is_strict=; [ -e /etc/debian_version ] && [ -x /usr/sbin/cron ] && is_strict=yes
for file in /etc/cron.d/*; do
  [ -n "$is_strict" ] && [ -f "$file" ] && ! was_put_aside "$file" || continue
  grep -q '^[[:space:]]*[0-9*@]' "$file" 2>/dev/null || continue
  case ${file##*/} in *[!A-Za-z0-9_-]*) printf 'name %s\n' "$file" ;;
    *) [ -z "$(find -L "$file" \( ! -user root -o -perm -020 -o -perm -002 \) 2>/dev/null)" ] || printf 'rights %s\n' "$file" ;;
  esac
done | head -n 20
for file in /etc/cron.hourly/* /etc/cron.daily/* /etc/cron.weekly/* /etc/cron.monthly/*; do
  [ -f "$file" ] && ! was_put_aside "$file" && head -c 2 "$file" 2>/dev/null | grep -q '^#!' || continue
  if [ ! -x "$file" ] && [ -z "$(find -L "$file" -perm -100 2>/dev/null)" ]; then printf 'executable %s\n' "$file"
  elif [ -n "$is_strict" ]; then case ${file##*/} in *[!A-Za-z0-9_-]*) printf 'name %s\n' "$file" ;; esac; fi
done | head -n 20
"#;

/// A command that cron runs at certain times.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronJob {
    /// In words if it is a usual one, or else as it is written.
    pub schedule: String,
    /// Missing if it is the user’s own.
    pub user: Option<String>,
    /// To be shown, without passwords.
    pub command: String,
    /// To be run now. Missing if it isn’t the user’s own, if there is a
    /// password in it, or if cron would do more than run it.
    pub run_command: Option<String>,
    /// Whether cron ends the command where a date is meant to be put in.
    pub is_cut: bool,
}

/// The user’s own jobs come first.
pub(super) fn jobs(own: &str, system: &str) -> Vec<CronJob> {
    // Half of a command could do something else.
    let whole =
        |text| if str::len(text) < MOST_READ { text } else { text.rsplit_once('\n').map_or("", |(lines, _)| lines) };
    let (own, system) = (whole(own), whole(system));
    let own = own.lines().filter_map(|line| job(line, false));
    own.chain(system.lines().filter_map(|line| job(line, true))).take(MAX_JOBS).collect()
}

/// Jobs that never run, or not as they are written, given what `LOOK` has printed about those that are skipped.
pub(super) fn findings(skipped: &str, jobs: &[CronJob]) -> Vec<Finding> {
    // The one of BusyBox takes a percent sign as it is.
    let is_busybox = skipped.lines().any(|line| line == "busybox");
    let skipped = skipped.lines().filter_map(|line| {
        let (reason, path) = line.split_once(' ')?;
        if !path.starts_with("/etc/cron.") || path.contains(plain_text::is_hidden) {
            return None;
        }
        let (folder, name) = path.rsplit_once('/')?;
        let file = quoted(path);
        let (why, label, command) = match reason {
            "name" => {
                let is_allowed = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
                let name: String = name.chars().map(|c| if is_allowed(c) { c } else { '-' }).collect();
                let command = format!("sudo mv -n {file} {}", quoted(&format!("{folder}/{name}")));
                ("Names there may only have letters, digits, - and _.", "Rename", command)
            }
            "rights" => {
                let command = format!("sudo chown root:root {file} && sudo chmod go-w {file}");
                ("Nobody but root may be able to change it.", "Correct", command)
            }
            "executable" => ("It isn’t executable.", "Allow", format!("sudo chmod +x {file}")),
            _ => return None,
        };
        let text = format!("Cron never runs {}. {why}", plain_text::one_line(path, LONGEST_COMMAND));
        // That is also how a job is switched off.
        Some(Finding { text, is_urgent: reason != "executable", command: Some((label, command)) })
    });
    let cut = jobs.iter().filter(move |job| job.is_cut && !is_busybox).map(|job| {
        let command = plain_text::one_line(&job.command, SHOWN_COMMAND);
        let text = format!("Cron ends this command at its first %: {command}. Write \\% instead.");
        let edit = job.user.is_none().then(|| ("Edit", "crontab -e".into()));
        Finding { text, is_urgent: true, command: edit }
    });
    skipped.chain(cut).collect()
}

fn job(line: &str, names_user: bool) -> Option<CronJob> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let count = if line.starts_with('@') { 1 } else { 5 };
    let (times, rest) = split(line, count)?;
    let is_time = |time: &&str| time.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '*' || c == '@');
    // Variables can be set between the jobs.
    if times.iter().any(|time| time.contains('=') || !is_time(time)) {
        return None;
    }
    let (user, command) = if names_user {
        let (user, command) = split(rest, 1)?;
        if SYSTEM_JOBS.iter().any(|job| command.contains(job)) {
            return None;
        }
        (Some(plain_text::one_line(user[0], LONGEST_COMMAND)), command)
    } else {
        (None, rest)
    };
    // What comes after a percent sign goes to the command as its input.
    let has_input = command.replace("\\%", "").contains('%');
    // Others may mean it, but nobody wants half a date.
    let before = command.match_indices('%').map(|(at, _)| &command[..at]).find(|before| !before.ends_with('\\'));
    let is_cut = before.is_some_and(|before| before.rsplit([' ', '\t']).next().is_some_and(|word| word.contains('+')));
    let shown = secrets::hide_in_command(command);
    let is_secret = shown != command;
    let is_plain = !has_input && !is_secret && !command.contains(plain_text::is_hidden) && !command.contains('\t');
    let run_command = (user.is_none() && is_plain).then(|| command.replace("\\%", "%"));
    let command = plain_text::one_line(&shown, LONGEST_COMMAND);
    Some(CronJob {
        schedule: plain_text::one_line(&schedule(&times), LONGEST_COMMAND),
        user,
        command,
        run_command,
        is_cut,
    })
}

/// The first words of a line, and what comes after them.
fn split(line: &str, count: usize) -> Option<(Vec<&str>, &str)> {
    let mut words = Vec::new();
    let mut rest = line;
    for _ in 0..count {
        let (word, after) = rest.split_once([' ', '\t'])?;
        words.push(word);
        rest = after.trim_start();
    }
    (!rest.is_empty()).then_some((words, rest))
}

fn schedule(times: &[&str]) -> String {
    let as_written = || times.join(" ");
    let &[minute, hour, day, month, weekday] = times else {
        return match times[0] {
            "@reboot" => "At the start".into(),
            "@hourly" => "Every hour".into(),
            "@daily" | "@midnight" => "Every day at 00:00".into(),
            "@weekly" => "Sun at 00:00".into(),
            "@monthly" => "Day 1 of the month at 00:00".into(),
            _ => as_written(),
        };
    };
    let number = |time: &str| time.parse::<u8>().ok();
    // Counting starts again with each hour or day, so other steps aren’t regular.
    let step = |time: &str, all: u8| {
        time.strip_prefix("*/").and_then(number).filter(|step| *step > 0 && all.is_multiple_of(*step))
    };
    let is_daily = day == "*" && month == "*" && weekday == "*";
    match (number(minute), number(hour)) {
        (Some(minute), Some(hour)) => {
            let time = format!("at {hour:02}:{minute:02}");
            match (day, month, weekday) {
                ("*", "*", "*") => format!("Every day {time}"),
                ("*", "*", _) => days(weekday).map_or_else(as_written, |days| format!("{days} {time}")),
                (_, "*", "*") if number(day).is_some() => format!("Day {day} of the month {time}"),
                _ => as_written(),
            }
        }
        (Some(0), None) if is_daily && hour == "*" => "Every hour".into(),
        (Some(minute), None) if is_daily && hour == "*" => format!("Every hour at :{minute:02}"),
        (Some(0), None) if is_daily => match step(hour, 24) {
            Some(1) => "Every hour".into(),
            Some(24) | None => as_written(),
            Some(step) => format!("Every {step} hours"),
        },
        (None, None) if is_daily && hour == "*" => match (minute, step(minute, 60)) {
            ("*", _) | (_, Some(1)) => "Every minute".into(),
            (_, Some(step)) => format!("Every {step} minutes"),
            _ => as_written(),
        },
        _ => as_written(),
    }
}

/// Reads `1-5`, `mon,wed` or `0`.
fn days(weekday: &str) -> Option<String> {
    let name = |day: &str| {
        let by_name = || DAYS.iter().find(|name| name.eq_ignore_ascii_case(day));
        // Sunday can be 0 or 7.
        day.parse::<usize>().ok().and_then(|day| DAYS.get(if day == 7 { 0 } else { day })).or_else(by_name).copied()
    };
    let part = |part: &str| match part.split_once('-') {
        Some((first, last)) => Some(format!("{}–{}", name(first)?, name(last)?)),
        None => name(part).map(String::from),
    };
    weekday.split(',').map(part).collect::<Option<Vec<_>>>().map(|days| days.join(", "))
}
