use crate::services::{plain_text, secrets};

const MAX_JOBS: usize = 200;
const LONGEST_COMMAND: usize = 400;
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
    let shown = secrets::hide_in_command(command);
    let is_secret = shown != command;
    let is_plain = !has_input && !is_secret && !command.contains(plain_text::is_hidden) && !command.contains('\t');
    let run_command = (user.is_none() && is_plain).then(|| command.replace("\\%", "%"));
    let command = plain_text::one_line(&shown, LONGEST_COMMAND);
    Some(CronJob { schedule: plain_text::one_line(&schedule(&times), LONGEST_COMMAND), user, command, run_command })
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
