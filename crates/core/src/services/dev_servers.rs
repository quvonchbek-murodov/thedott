use std::collections::HashMap;
use std::time::Duration;

use crate::models::file_item::file_name;
use crate::services::plain_text::without_disguises;

/// Follows the script of the overview on a Mac, and needs what its `lsof` has found in `$listening`. Prints for each
/// process of the user that waits for connections its number, how long it runs, whether its terminal is gone, and the
/// folder it works in with the repository around that.
///
/// A terminal is gone if the first of the processes that started one another belongs to launchd now, and neither has a
/// terminal. What launchd started itself, apps, and what is meant to outlive its terminal is something else.
pub(super) const LOOK: &str = r#"
part "mac servers"
servers=$(ps -axo pid=,ppid=,uid=,tty=,etime=,comm= 2>/dev/null | awk -v me="$(id -u)" -v found="$(
  printf '%s\n' "$listening" | sed -n 's/^p//p' | tr '\n' ' ')" -v started="$(
  launchctl list 2>/dev/null | awk '$1 + 0 { printf "%s ", $1 }')" '
  { pid = $1; parent[pid] = $2; user[pid] = $3; tty[pid] = $4; time[pid] = $5
    sub(/^ *([^ ]+ +){5}/, ""); program[pid] = $0 }
  END {
    count = split(started, list, " "); for (i = 1; i <= count; i++) own[list[i]] = 1
    count = split(found, list, " ")
    for (i = 1; i <= count; i++) {
      pid = list[i]; if (user[pid] != me) continue
      first = pid; for (steps = 0; steps < 100 && parent[first] > 1; steps++) first = parent[first]
      name = program[first]; path = name; sub(/.*\//, "", name)
      lost = parent[first] == 1 && tty[pid] == "??" && tty[first] == "??" && user[first] == me && !(first in own) &&
        (path !~ /^(\/Users\/[^\/]*)?\/(Applications|System|usr\/libexec)\// || path ~ /\.app\/Contents\/Developer\//) &&
        name !~ /^-?(ssh|tmux|screen|SCREEN|zellij|mosh-server|login|adb|watchman)(:|$)/
      print pid, first, time[pid], lost + 0
    }
  }')
printf '%s\n' "$servers"
part "mac folders"
processes=$(printf '%s\n' "$servers" | awk 'NF { print $1; print $2 }' | sort -un | paste -sd, -)
[ -z "$processes" ] || LC_ALL=C.UTF-8 lsof -a -d cwd -Fpn -p "$processes" 2>/dev/null | while IFS= read -r line; do
  case $line in p*) printf '%s\n' "$line" ;; n"$HOME"/Library/*) ;; n"$HOME"/*)
    printf '%s\n' "$line"
    folder=${line#n}
    # The home folder itself may be a repository with settings.
    while [ "${#folder}" -gt "${#HOME}" ]; do
      [ -e "$folder/.git" ] && printf 'r%s\n' "$folder" && break
      folder=${folder%/*}
    done ;;
  esac
done
"#;

/// A program of the user on this Mac that waits for connections, and works in a folder in the user’s home.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DevServer {
    pub process: u32,
    pub running: Duration,
    /// The repository or worktree if it is in one, or else where it works.
    pub folder: String,
    /// Its terminal is gone, so it is easily forgotten.
    pub is_left_over: bool,
}

impl DevServer {
    pub fn project(&self) -> String {
        without_disguises(file_name(&self.folder))
    }

    pub fn stop_command(&self) -> String {
        format!("kill {}", self.process)
    }
}

#[derive(Default)]
struct Folder<'a> {
    path: &'a str,
    repository: Option<&'a str>,
}

/// Reads what the script has printed, by process.
pub(super) fn servers(processes: &str, folders: &str) -> HashMap<u32, DevServer> {
    let mut known = HashMap::<u32, Folder>::new();
    let mut process = None;
    for line in folders.lines() {
        if let Some(number) = line.strip_prefix('p') {
            process = number.parse().ok();
        } else if let (Some(process), Some(path)) = (process, line.strip_prefix('n')) {
            known.insert(process, Folder { path, repository: None });
        } else if let (Some(process), Some(path)) = (process, line.strip_prefix('r'))
            && let Some(folder) = known.get_mut(&process)
        {
            folder.repository = Some(path);
        }
    }
    let server = |line: &str| {
        let mut columns = line.split_whitespace();
        let process = columns.next()?.parse().ok()?;
        let first = columns.next()?.parse().ok()?;
        let running = running_time(columns.next()?)?;
        let is_lost = columns.next()? == "1";
        let folder = known.get(&process)?;
        // A program that isn’t at home in a project may have started one that is.
        let is_left_over =
            is_lost && folder.repository.is_some() && known.get(&first).is_some_and(|first| first.repository.is_some());
        let folder = folder.repository.unwrap_or(folder.path).to_string();
        Some((process, DevServer { process, running, folder, is_left_over }))
    };
    processes.lines().filter_map(server).collect()
}

/// Reads `04-21:14:13`, with days and hours only if there are some.
fn running_time(text: &str) -> Option<Duration> {
    let (days, time) = text.split_once('-').unwrap_or(("0", text));
    let time =
        time.split(':').try_fold(0_u64, |sum, part| Some(sum.checked_mul(60)? + u64::from(part.parse::<u32>().ok()?)));
    Some(Duration::from_secs(u64::from(days.parse::<u32>().ok()?) * 24 * 60 * 60 + time?))
}
