use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use crate::services::cron::{self, CronJob};
use crate::services::dev_servers::{self, DevServer};
use crate::services::kubectl::Environment;
use crate::services::server_checks::{self, Finding};
use crate::services::shell_integration::quoted;
use crate::services::tmux::{self, TmuxSession};
use crate::services::{FileError, SshConnection, script, timestamp};

const LIMIT: usize = 8 * 1024 * 1024;
const PATIENCE: Duration = Duration::from_secs(60);
/// Starts a part of what the script prints.
const PART: char = '\u{1}';
/// Certificates last for weeks, and the jobs of cron hardly change, so there is no need to read them each time.
const RARE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// Certificates are usually renewed well before this many days are left.
pub const FEW_DAYS: i64 = 14;
/// Stands for a file if a certificate is shown there.
const PORT_443: &str = "port 443";

/// What a system runs for itself, which only hides the services that somebody has set up.
const SYSTEM_SERVICES: [&str; 14] = [
    "systemd-",
    "getty@",
    "serial-getty@",
    "console-getty.",
    "container-getty@",
    "user@",
    "dbus.",
    "dbus-broker.",
    "polkit.",
    "accounts-daemon.",
    "udisks2.",
    "upower.",
    "rtkit-daemon.",
    "ModemManager.",
];

/// The same for what it runs at certain times.
const SYSTEM_TIMERS: [&str; 13] = [
    "systemd-",
    "apt-daily",
    "dpkg-db-backup.",
    "dnf-makecache.",
    "e2scrub_",
    "fstrim.",
    "logrotate.",
    "man-db.",
    "motd-news.",
    "plocate-updatedb.",
    "raid-check.",
    "sysstat-",
    "update-notifier-",
];

/// Where the programs are that a login without a terminal may not find.
pub(super) const PATHS: &str = "PATH=$PATH:/usr/sbin:/sbin:/usr/local/bin:/opt/homebrew/bin; export PATH\n";
/// Works on Linux and macOS with what comes with them, and leaves out what isn’t there. The `timeout` of an old BusyBox
/// expects something else, so it is tried first.
const LOOK: &str = r#"
LC_ALL=C; export LC_ALL
part() { printf '\001%s\n' "$1"; }
wait=; timeout 3 true 2>/dev/null && wait="timeout 3"
part processors; getconf _NPROCESSORS_ONLN
only=; systemctl="$wait systemctl"
part disks; $wait df -Pk 2>/dev/null
# It waits for network drives whose server is gone, and then shows nothing at all.
case $? in 124 | 143) only=l; $wait df -Pkl 2>/dev/null; part "silent disks"; echo yes ;; esac
part processes; ps -axo pid=,user=,pcpu=,rss=,args= 2>/dev/null | cut -c1-400
if [ -r /proc/stat ]; then
  part uptime; cat /proc/uptime
  part load; cat /proc/loadavg
  part ticks; head -n 1 /proc/stat
  part memory; cat /proc/meminfo
  part "process ticks"; cat /proc/[0-9]*/stat 2>/dev/null
  part ports; ss -ltnp 2>/dev/null || netstat -ltnp 2>/dev/null
  part units; $systemctl --failed --plain --no-legend --no-pager 2>/dev/null
  # The other questions would take as long.
  case $? in 124 | 143) systemctl=true; part "silent systemd"; echo yes ;; esac
  part restarting
  $systemctl list-units --type=service --state=auto-restart --full --plain --no-legend --no-pager 2>/dev/null |
    head -n 20 | while read -r unit rest; do $systemctl show -p Id,Result -- "$unit" 2>/dev/null </dev/null; echo; done
  part services
  $systemctl list-units --type=service --state=running --full --plain --no-legend --no-pager 2>/dev/null |
    head -n 500 | cut -c1-400
  part timers; date +%s; TZ=UTC $systemctl show "*.timer" --no-pager 2>/dev/null \
    -p Id,Unit,ActiveState,LastTriggerUSec,NextElapseUSecRealtime,NextElapseUSecMonotonic | head -n 2000
else
  part boot; date +%s; sysctl -n kern.boottime
  part load; sysctl -n vm.loadavg
  part "mac memory"; sysctl -n hw.memsize; vm_stat
  part "read-only"; mount | sed -n 's/^\(\/dev\/[^ ]*\) on .*read-only.*/\1/p'
  listening=$(lsof -nP -iTCP -sTCP:LISTEN -F pcn 2>/dev/null)
  part "mac ports"; printf '%s\n' "$listening"
fi
"#;

/// Goes with the script above, after what chooses the Docker of the shell. Another one is no stand-in for that.
const CONTAINERS: &str = r#"
state=
for tool in docker podman; do
  command -v $tool >/dev/null 2>&1 || continue
  { problem=$(limited $tool ps -a --format "$tool	{{.Names}}	{{.Image}}	{{.Status}}" 2>&1 >&3); } 3>&1
  status=$?
  [ $status = 0 ] && { state=; break; }
  [ -z "$DOCKER_HOST$DOCKER_CONTEXT" ] || { state=no-answer; break; }
  case $status:$problem in
    124:* | 137:* | 143:*) state=no-answer ;;
    *"permission denied"*) state=not-allowed ;;
  esac
done
echo "$state"
"#;

/// Runs a question to Docker that may never be answered, such as by one on another computer. macOS has no `timeout`.
pub(super) const LIMITED: &str = r#"
limited() (
  timeout 3 true 2>/dev/null && exec timeout 3 "$@"
  "$@" & asked=$!
  { sleep 3; kill $asked; sleep 1; kill -9 $asked; } >/dev/null 2>&1 3>&- & limit=$!
  wait $asked; status=$?
  kill $limit
  exit $status
)
"#;

/// Goes with the first script as well. The time limit is for all files together, and the empty password keeps `openssl` from
/// asking for one.
const CERTIFICATES: &str = r#"
part certificates; command -v openssl >/dev/null 2>&1 && date +%s && $wait sh -c '
count=0
for file in /etc/letsencrypt/live/*/cert.pem /etc/letsencrypt/live/*/fullchain.pem \
  /etc/nginx/ssl/*.pem /etc/nginx/ssl/*.crt /etc/nginx/ssl/*/*.pem /etc/nginx/ssl/*/*.crt; do
  [ -f "$file" ] && [ -r "$file" ] || continue
  case $file in */fullchain.pem) [ -r "${file%/*}/cert.pem" ] && continue ;; esac
  count=$((count + 1)); [ $count -gt 100 ] && break
  end=$(openssl x509 -noout -enddate -passin pass: -in "$file" 2>/dev/null </dev/null) || continue
  printf "%s\t%s\n" "$end" "$file"
done
# Often only root may read the files, but everybody is shown the certificate. It can also be older than its file.
[ -r /proc/stat ] || exit
shown=$(openssl s_client -connect 127.0.0.1:443 2>/dev/null </dev/null)
end=$(printf "%s\n" "$shown" | openssl x509 -noout -enddate 2>/dev/null) &&
  printf "%s\t%s\n" "$end" "$(printf "%s\n" "$shown" | openssl x509 -noout -subject 2>/dev/null)"'
"#;

/// How a computer is doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overview {
    pub uptime: Option<Duration>,
    pub processors: usize,
    /// How many programs wanted to run, on average over 1, 5 and 15 minutes.
    pub load: Option<[f32; 3]>,
    /// The part of all processors that is in use, from 0 to 1.
    pub processor_use: Option<f32>,
    pub memory: Option<Space>,
    /// The fullest first.
    pub disks: Vec<Disk>,
    pub processes: Vec<Process>,
    pub ports: Vec<ListeningPort>,
    /// Services that systemd has given up on.
    pub failed_units: Vec<String>,
    /// What is easily missed, with what is urgent first.
    pub findings: Vec<Finding>,
    /// The running ones, without those of the system itself.
    pub services: Vec<Service>,
    /// What systemd starts at certain times, without what belongs to the system itself. The next to run first.
    pub timers: Vec<Timer>,
    pub cron_jobs: Vec<CronJob>,
    /// The first to expire first.
    pub certificates: Vec<Certificate>,
    /// Those with a problem first, and those that have ended last.
    pub containers: Vec<Container>,
    /// Why the containers aren’t known, if there may be some.
    pub docker_problem: Option<&'static str>,
    /// The last used first.
    pub tmux_sessions: Vec<TmuxSession>,
}

impl Overview {
    /// Leaves out what is known of a Docker that isn’t used any more.
    pub fn forget_containers(&mut self) {
        self.containers.clear();
        self.docker_problem = None;
    }
}

/// In bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Space {
    pub used: u64,
    pub total: u64,
}

impl Space {
    /// From 0 to 1.
    pub fn fraction(&self) -> f32 {
        if self.total == 0 { 0.0 } else { (self.used as f64 / self.total as f64) as f32 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    pub path: String,
    pub space: Space,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub id: u32,
    pub user: String,
    pub command: String,
    /// In percent of one processor.
    pub processor_use: f32,
    /// In bytes.
    pub memory: u64,
}

impl Process {
    /// The program without its folder and arguments.
    pub fn name(&self) -> &str {
        // Programs on a Mac may have spaces in their path, but their arguments start with a dash or a slash.
        let end = self.command.find(" -").unwrap_or(self.command.len());
        let program = self.command[..end].split(" /").next().unwrap_or_default();
        let is_kernel = program.starts_with('[');
        let name = if is_kernel { program } else { program.rsplit('/').next().unwrap_or(program) };
        let is_app = self.command.starts_with("/Applications/") || self.command.starts_with("/System/");
        if is_app || is_kernel { name } else { name.split(' ').next().unwrap_or(name) }
    }
}

pub fn log_command(unit: &str) -> String {
    format!("journalctl -n 100 --no-pager -u {}", quoted(unit))
}

pub fn restart_command(unit: &str) -> String {
    format!("sudo systemctl restart -- {}", quoted(unit))
}

pub fn start_command(unit: &str) -> String {
    format!("sudo systemctl start -- {}", quoted(unit))
}

/// Writes down what is gone after a restart: what runs, who is connected and the last messages. Only the user can read the
/// file, because commands may hold passwords. It runs in `sh`, since the shell at the prompt may be another one.
pub const SAVE_STATE_COMMAND: &str = r#"sh -c 'umask 077; PATH=$PATH:/usr/sbin:/sbin; f=$HOME/state-$(date +%Y%m%d-%H%M%S).txt; t=$(command -v timeout) && t="$t 10"; for c in date uptime "free -m" "df -h" "df -i" "ps auxww" "ss -tunap" "systemctl --failed --no-pager" "docker ps -a" "docker stats --no-stream" "dmesg | tail -n 200" "journalctl -n 500 --no-pager"; do echo "== $c"; $t sh -c "$c" </dev/null; echo; done > "$f" 2>&1; echo "Saved in $f"'"#;

/// A port on which a program waits for connections.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ListeningPort {
    pub port: u16,
    /// Whether only programs on the same computer can connect.
    pub is_private: bool,
    /// Unknown without the rights to see it.
    pub program: Option<String>,
    /// Only on this Mac, if it belongs to something the user works on.
    pub server: Option<DevServer>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    /// With `.service` at the end.
    pub unit: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timer {
    /// With `.timer` at the end.
    pub name: String,
    /// What it starts.
    pub unit: String,
    /// How long ago it last did, if it has since the start of the computer.
    pub last: Option<Duration>,
    /// In how long it does again. `None` if it won’t.
    pub next: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Certificate {
    pub path: String,
    /// Below zero if it has expired.
    pub days_left: i64,
}

impl Certificate {
    /// The domain if its folder is named after it, or else where the file is.
    pub fn name(&self) -> &str {
        match self.path.strip_prefix("/etc/letsencrypt/live/").and_then(|path| path.split_once('/')) {
            Some((domain, _)) => domain,
            None => self.path.strip_prefix("/etc/").unwrap_or(&self.path),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Container {
    /// The command that manages it, `docker` or `podman`.
    pub tool: String,
    pub name: String,
    pub image: String,
    pub status: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContainerState {
    /// It keeps crashing, has crashed or doesn’t answer as it should.
    Failing,
    /// Something has ended it by force: `docker stop` does that, and so does a computer that is out of memory.
    Killed,
    Running,
    Ended,
}

impl Container {
    pub fn state(&self) -> ContainerState {
        let status = &self.status;
        let has_crashed = |code: &str| !matches!(code, "0" | "130" | "143");
        let exit_code = status.strip_prefix("Exited (").and_then(|rest| rest.split(')').next());
        if exit_code == Some("137") {
            ContainerState::Killed
        } else if status.starts_with("Restarting")
            || status.starts_with("Dead")
            || status.contains("(unhealthy)")
            || exit_code.is_some_and(has_crashed)
        {
            ContainerState::Failing
        } else if status.starts_with("Up") || self.is_paused() {
            ContainerState::Running
        } else {
            ContainerState::Ended
        }
    }

    fn is_paused(&self) -> bool {
        self.status.starts_with("Paused") || self.status.contains("(Paused)")
    }

    /// Whether programs can be started in it.
    pub fn is_up(&self) -> bool {
        self.status.starts_with("Up") && !self.is_paused()
    }

    /// What makes it run again and the command for that.
    pub fn start_command(&self) -> (&'static str, String) {
        let (label, action) = if self.is_paused() {
            ("Resume", "unpause")
        } else if self.is_up() || self.status.starts_with("Restarting") {
            ("Restart", "restart")
        } else {
            ("Start", "start")
        };
        (label, self.command(action))
    }

    pub fn command(&self, action: &str) -> String {
        format!("{} {action} {}", self.tool, quoted(&self.name))
    }

    pub fn log_command(&self) -> String {
        format!("{} logs --tail 100 -f {}", self.tool, quoted(&self.name))
    }

    pub fn shell_command(&self) -> String {
        format!("{} exec -it {} sh", self.tool, quoted(&self.name))
    }
}

/// Looks at this Mac or a server again and again.
pub struct Observer {
    connection: Option<Arc<SshConnection>>,
    /// The processor time that was used in all, and by each process, the last time.
    last: Option<(Ticks, HashMap<u32, u64>)>,
    certificates: Vec<Certificate>,
    cron_jobs: Vec<CronJob>,
    /// What the checks have printed that are only made with them, by name.
    rare_checks: HashMap<String, String>,
    /// The last one, which goes back when the computer is restarted.
    uptime: Option<Duration>,
    /// When these three were read.
    rare_read: Option<Instant>,
}

#[derive(Clone, Copy, Default)]
struct Ticks {
    busy: u64,
    total: u64,
}

impl Observer {
    pub fn new(connection: Option<Arc<SshConnection>>) -> Self {
        Self {
            connection,
            last: None,
            certificates: Vec::new(),
            cron_jobs: Vec::new(),
            rare_checks: HashMap::new(),
            uptime: None,
            rare_read: None,
        }
    }

    /// Makes the next look a complete one, because the user has done something about what was found.
    pub fn look_at_all(&mut self) {
        self.rare_read = None;
    }

    /// Lists the containers of the Docker that the environment chooses. Blocks until done.
    pub fn look(&mut self, environment: &Environment) -> Result<Overview, FileError> {
        let is_due = self.rare_read.is_none_or(|read| read.elapsed() >= RARE_INTERVAL);
        let rare = if is_due { [cron::LOOK, CERTIFICATES, server_checks::RARE_LOOK] } else { [""; 3] }.concat();
        let servers = if self.connection.is_none() { dev_servers::LOOK } else { "" };
        let docker = environment.docker_script();
        let script = format!(
            "{PATHS}{LOOK}{LIMITED}part containers; ({docker}{CONTAINERS})\npart tmux{}{servers}{}{rare}exit 0\n",
            tmux::LOOK,
            server_checks::LOOK
        );
        // A network drive whose server is gone never answers.
        let is_cancelled = AtomicBool::new(false);
        let output = script::run_within(self.connection.as_deref(), &script, LIMIT, PATIENCE, &is_cancelled)?
            .ok_or_else(|| FileError::Message("The computer took too long to answer.".into()))?;
        if is_due {
            self.rare_read = Some(Instant::now());
        }
        Ok(self.read(&String::from_utf8_lossy(&output)))
    }

    /// Makes sense of what the script has printed.
    pub fn read(&mut self, output: &str) -> Overview {
        let parts: HashMap<&str, &str> = output.split(PART).filter_map(|part| part.split_once('\n')).collect();
        let part = |name: &str| parts.get(name).copied().unwrap_or_default();
        if let Some(text) = parts.get("certificates") {
            self.certificates = certificates(text);
        }
        if let (Some(own), Some(system)) = (parts.get("own jobs"), parts.get("system jobs")) {
            self.cron_jobs = cron::jobs(own, system);
        }
        for name in ["to restart", "updates", "clock", "service starts", "skipped jobs"] {
            if let Some(text) = parts.get(name) {
                self.rare_checks.insert(name.into(), (*text).into());
            }
        }
        let up = uptime(part("uptime"));
        if up.zip(self.uptime).is_some_and(|(now, before)| now < before) {
            self.rare_checks.clear();
            self.rare_read = None;
        }
        self.uptime = up.or(self.uptime);
        let check = |name: &str| self.rare_checks.get(name).map_or_else(|| part(name), String::as_str);
        let mut findings = server_checks::findings(check);
        findings.extend(cron::findings(check("skipped jobs"), &self.cron_jobs));
        findings.sort_by_key(|finding| !finding.is_urgent);
        let processors = part("processors").trim().parse().unwrap_or(1).max(1);
        let mut overview = Overview {
            uptime: up.or_else(|| time_since_boot(part("boot"))),
            processors,
            load: load(part("load")),
            processor_use: None,
            memory: memory(part("memory")).or_else(|| mac_memory(part("mac memory"))),
            disks: disks(part("disks"), part("read-only")),
            processes: part("processes").lines().filter_map(process).collect(),
            ports: ports(
                part("ports"),
                part("mac ports"),
                &dev_servers::servers(part("mac servers"), part("mac folders")),
            ),
            failed_units: part("units")
                .lines()
                .filter_map(|line| line.split_whitespace().next())
                .map(Into::into)
                .collect(),
            findings,
            services: part("services").lines().filter_map(service).collect(),
            timers: timers(part("timers"), up),
            cron_jobs: self.cron_jobs.clone(),
            certificates: self.certificates.clone(),
            containers: containers(part("containers")),
            docker_problem: part("containers").lines().find_map(|line| match line {
                "no-answer" => Some("Docker doesn’t answer."),
                "not-allowed" => Some("This user isn’t allowed to use Docker."),
                _ => None,
            }),
            tmux_sessions: tmux::sessions(part("tmux")),
        };
        match ticks(part("ticks")) {
            Some(ticks) => self.compare(ticks, part("process ticks"), &mut overview),
            None if !overview.processes.is_empty() => {
                let sum: f32 = overview.processes.iter().map(|process| process.processor_use).sum();
                overview.processor_use = Some((sum / 100.0 / processors as f32).min(1.0));
            }
            None => {}
        }
        overview.processes.sort_by(|a, b| b.processor_use.total_cmp(&a.processor_use).then(b.memory.cmp(&a.memory)));
        overview
    }

    /// Linux only counts the time used since the start, so what is used now is the difference to the last time.
    fn compare(&mut self, ticks: Ticks, process_ticks: &str, overview: &mut Overview) {
        let used: HashMap<u32, (u64, String)> = process_ticks.lines().filter_map(process_time).collect();
        if overview.processes.is_empty() {
            // A small `ps` doesn’t know the columns.
            let named = used.iter().map(|(id, (_, name))| Process {
                id: *id,
                user: String::new(),
                command: name.clone(),
                processor_use: 0.0,
                memory: 0,
            });
            overview.processes = named.collect();
        }
        if let Some((last, last_used)) = &self.last
            && ticks.total > last.total
        {
            let passed = (ticks.total - last.total) as f32;
            overview.processor_use = Some(ticks.busy.saturating_sub(last.busy) as f32 / passed);
            for process in &mut overview.processes {
                let (now, before) = (used.get(&process.id), last_used.get(&process.id));
                let spent = now.zip(before).map_or(0, |((now, _), before)| now.saturating_sub(*before));
                process.processor_use = spent as f32 / passed * 100.0 * overview.processors as f32;
            }
        }
        self.last = Some((ticks, used.into_iter().map(|(id, (ticks, _))| (id, ticks)).collect()));
    }
}

fn uptime(text: &str) -> Option<Duration> {
    Duration::try_from_secs_f64(text.split_whitespace().next()?.parse().ok()?).ok()
}

/// Reads the time now and `{ sec = 1797699554, usec = 194458 } Sat Dec 19 21:59:14 2026`.
fn time_since_boot(text: &str) -> Option<Duration> {
    let (now, boot) = text.split_once('\n')?;
    let start: u64 = boot.split_once("sec = ")?.1.split(',').next()?.trim().parse().ok()?;
    Some(Duration::from_secs(now.trim().parse::<u64>().ok()?.checked_sub(start)?))
}

fn load(text: &str) -> Option<[f32; 3]> {
    let mut numbers = text.split_whitespace().filter_map(|word| word.parse().ok());
    Some([numbers.next()?, numbers.next()?, numbers.next()?])
}

/// Reads `cpu  user nice system idle iowait irq softirq steal …`, the last two of which are counted in others.
fn ticks(text: &str) -> Option<Ticks> {
    let numbers: Vec<u64> = text.strip_prefix("cpu ")?.split_whitespace().take(8).flat_map(str::parse).collect();
    let total = numbers.iter().sum();
    let idle = numbers.get(3)? + numbers.get(4).unwrap_or(&0);
    Some(Ticks { busy: total - idle, total })
}

/// The number, processor time and name from `/proc/<number>/stat`. The name is in brackets and may have some itself.
fn process_time(line: &str) -> Option<(u32, (u64, String))> {
    let (id, rest) = line.split_once(" (")?;
    let (name, rest) = rest.rsplit_once(") ")?;
    let mut fields = rest.split(' ').skip(11).map(str::parse::<u64>);
    let ticks = fields.next()?.ok()? + fields.next()?.ok()?;
    Some((id.parse().ok()?, (ticks, name.into())))
}

fn process(line: &str) -> Option<Process> {
    let mut rest = line;
    let mut column = || {
        let (value, after) = rest.trim_start().split_once(' ')?;
        rest = after;
        Some(value)
    };
    let (id, user) = (column()?.parse().ok()?, column()?.to_string());
    let processor_use = column()?.parse().ok()?;
    let memory = column()?.parse::<u64>().ok()? * 1024;
    let command = rest.trim();
    (!command.is_empty()).then(|| Process { id, user, command: command.into(), processor_use, memory })
}

fn memory(text: &str) -> Option<Space> {
    let value = |name: &str| {
        let line = text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
        Some(line.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
    };
    let total = value("MemTotal")?;
    // Old kernels don’t say what is available.
    let free = value("MemAvailable").or_else(|| Some(value("MemFree")? + value("Cached")?))?;
    Some(Space { used: total.saturating_sub(free), total })
}

/// Counts as used what Activity Monitor does: the memory of apps, what can’t be moved, and what is compressed.
fn mac_memory(text: &str) -> Option<Space> {
    let (total, statistics) = text.split_once('\n')?;
    let page_size: u64 = statistics.split_once("page size of ")?.1.split(' ').next()?.parse().ok()?;
    let pages = |name: &str| -> Option<u64> {
        let line = statistics.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
        line.trim().trim_end_matches('.').parse().ok()
    };
    let apps = pages("Anonymous pages")?.saturating_sub(pages("Pages purgeable")?);
    let used = apps + pages("Pages wired down")? + pages("Pages occupied by compressor")?;
    Some(Space { used: used * page_size, total: total.trim().parse().ok()? })
}

/// Those in `read_only` are images with apps and such, which are always full.
fn disks(text: &str, read_only: &str) -> Vec<Disk> {
    let mut devices = read_only.lines().map(String::from).collect();
    let mut disks: Vec<Disk> = text.lines().skip(1).filter_map(|line| disk(line, &mut devices)).collect();
    let pools = pools(text);
    // The system can be in one, which then says more than its own file system.
    disks.retain(|disk| pools.iter().all(|pool| pool.path != disk.path));
    disks.extend(pools);
    disks.sort_by(|a, b| b.space.fraction().total_cmp(&a.space.fraction()));
    disks
}

/// The device, what is used and free in KB, and the path. The device and the path may have spaces, so the numbers are
/// looked for from the percent sign on.
fn disk_row(line: &str) -> Option<(&str, u64, u64, &str)> {
    let (before, path) = line.split_once("% ")?;
    let mut numbers = before.split_whitespace().rev().skip(1);
    let free = numbers.next()?.parse().ok()?;
    let used = numbers.next()?.parse().ok()?;
    Some((before.split_whitespace().next()?, used, free, path.trim()))
}

/// The pools of ZFS. Each can have many file systems, such as `tank/home`, which share what is free.
fn pools(text: &str) -> Vec<Disk> {
    let mut pools: BTreeMap<&str, (u64, u64, &str)> = BTreeMap::new();
    for (device, used, free, path) in text.lines().skip(1).filter_map(disk_row) {
        let pool = device.split('/').next().unwrap_or_default();
        let has_own_folder = || [format!("/{pool}"), format!("/mnt/{pool}")].iter().any(|folder| folder == path);
        let is_pool = !pool.is_empty() && !device.contains([':', '@']) && (device != pool || has_own_folder());
        // Some systems call what they keep in memory `dev` and `run`.
        let is_in_memory = ["/dev", "/run"].contains(&path);
        if !is_pool || is_in_memory || path.starts_with("/boot") {
            continue;
        }
        let (all_used, _, shortest) = pools.entry(pool).or_insert((0, free, path));
        *all_used += used;
        if path.len() < shortest.len() {
            *shortest = path;
        }
    }
    let filled = pools.into_values().filter(|(used, free, _)| used + free > 0);
    filled
        .map(|(used, free, path)| Disk {
            path: path.into(),
            space: Space { used: used * 1024, total: (used + free) * 1024 },
        })
        .collect()
}

pub(super) fn disk(line: &str, devices: &mut HashSet<String>) -> Option<Disk> {
    let (device, used, free, path) = disk_row(line)?;
    let is_stored =
        ["/dev/", "//"].iter().any(|start| device.starts_with(start)) || device.contains(":/") || path == "/";
    let is_system = ["/dev/loop", "/dev/fuse"].iter().any(|prefix| device.starts_with(prefix))
        || ["/snap/", "/boot/efi"].iter().any(|prefix| path.starts_with(prefix))
        || (path.starts_with("/System/Volumes/") && path != "/System/Volumes/Data");
    // The system of a Mac is on a part of its own that never fills up, and what the user has is on another one.
    let is_mac_system = path == "/" && device.starts_with("/dev/disk");
    if !is_stored || is_system || is_mac_system || used + free == 0 || !devices.insert(device.into()) {
        return None;
    }
    let path = if path == "/System/Volumes/Data" { "/" } else { path };
    Some(Disk { path: path.into(), space: Space { used: used * 1024, total: (used + free) * 1024 } })
}

/// Those that were left over come first.
fn ports(linux: &str, mac: &str, servers: &HashMap<u32, DevServer>) -> Vec<ListeningPort> {
    let mut found: Vec<ListeningPort> = linux.lines().filter_map(linux_port).collect();
    let (mut program, mut server) = (None, None);
    for line in mac.lines().filter(|line| line.is_char_boundary(1)) {
        match line.split_at(1.min(line.len())) {
            ("p", process) => server = process.parse().ok().and_then(|process| servers.get(&process)),
            ("c", name) => program = Some(name.replace("\\x20", " ")),
            ("n", address) => {
                let port = listening_port(address, program.clone());
                found.extend(port.map(|port| ListeningPort { server: server.cloned(), ..port }));
            }
            _ => {}
        }
    }
    // Most programs wait on IPv4 and IPv6 at once.
    let mut ports: Vec<ListeningPort> = Vec::new();
    for port in found {
        match ports.iter_mut().find(|known| known.port == port.port && known.program == port.program) {
            Some(known) => known.is_private &= port.is_private,
            None => ports.push(port),
        }
    }
    let is_left_over = |port: &ListeningPort| port.server.as_ref().is_some_and(|server| server.is_left_over);
    // The user’s own come before those of the system.
    ports.sort_by_key(|port| (!is_left_over(port), port.server.is_none(), port.port));
    ports
}

/// Reads a line of `ss` or `netstat`.
fn linux_port(line: &str) -> Option<ListeningPort> {
    let columns: Vec<&str> = line.split_whitespace().collect();
    let program = match *columns.first()? {
        "LISTEN" => line.split_once("((\"").and_then(|(_, rest)| rest.split('"').next()),
        "tcp" | "tcp6" => columns.get(6)?.split_once('/').map(|(_, name)| name.trim_end_matches(':')),
        _ => return None,
    };
    listening_port(columns.get(3)?, program.map(Into::into))
}

fn listening_port(address: &str, program: Option<String>) -> Option<ListeningPort> {
    let (address, port) = address.rsplit_once(':')?;
    let address = address.trim_matches(['[', ']']);
    let is_private = address.starts_with("127.") || address == "::1" || address.starts_with("::ffff:127.");
    Some(ListeningPort { port: port.parse().ok().filter(|port| *port > 0)?, is_private, program, server: None })
}

/// Whether this can be the name of a unit. A dash at the start would be an option in a command.
pub(super) fn is_unit(name: &str) -> bool {
    let is_allowed = |c: char| c.is_ascii_alphanumeric() || ":-_.\\@".contains(c);
    !name.starts_with('-') && name.chars().all(is_allowed)
}

/// Reads `nginx.service loaded active running A high performance web server`.
fn service(line: &str) -> Option<Service> {
    let mut columns = line.split_whitespace();
    let unit = columns.next()?;
    if !unit.ends_with(".service") || !is_unit(unit) || SYSTEM_SERVICES.iter().any(|prefix| unit.starts_with(prefix)) {
        return None;
    }
    Some(Service { unit: unit.into(), description: columns.skip(3).collect::<Vec<_>>().join(" ") })
}

/// Reads the time now and what systemd knows about each timer, with an empty line after each.
fn timers(text: &str, uptime: Option<Duration>) -> Vec<Timer> {
    let Some((now, text)) = text.split_once('\n') else { return Vec::new() };
    let Ok(now) = now.trim().parse::<i64>() else { return Vec::new() };
    let mut timers: Vec<_> = text.split("\n\n").filter_map(|about| timer(about, now, uptime)).collect();
    timers.sort_by_key(|timer| (timer.next.is_none(), timer.next));
    timers
}

fn timer(about: &str, now: i64, uptime: Option<Duration>) -> Option<Timer> {
    let value = |name: &str| about.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('='));
    let (name, unit) = (value("Id")?, value("Unit")?);
    let is_valid = name.ends_with(".timer") && is_unit(name) && !unit.is_empty() && is_unit(unit);
    if !is_valid
        || value("ActiveState") != Some("active")
        || SYSTEM_TIMERS.iter().any(|prefix| name.starts_with(prefix))
    {
        return None;
    }
    let seconds = |seconds: i64| Duration::from_secs(seconds.max(0).cast_unsigned());
    let last = value("LastTriggerUSec").and_then(systemd_time).map(|time| seconds(now - time));
    // Some run at a time of the day, and others so long after the start or their last run.
    let at_time = value("NextElapseUSecRealtime").and_then(systemd_time).map(|time| seconds(time - now));
    let since_start = value("NextElapseUSecMonotonic").and_then(systemd_duration);
    let after_start = since_start.zip(uptime).map(|(next, uptime)| next.saturating_sub(uptime));
    let next = at_time.into_iter().chain(after_start).min();
    Some(Timer { name: name.into(), unit: unit.into(), last, next })
}

/// Reads `Thu 2026-12-24 14:00:00 UTC`, in seconds since 1970.
fn systemd_time(text: &str) -> Option<i64> {
    let (_, time) = text.split_once(' ')?;
    timestamp::seconds(time.strip_suffix(" UTC")?)
}

/// Reads `1d 3h 5min 2.123s`.
fn systemd_duration(text: &str) -> Option<Duration> {
    let mut seconds = None;
    for part in text.split_whitespace() {
        let (number, unit) = part.split_at(part.find(|c: char| c.is_ascii_alphabetic())?);
        let length = match unit {
            "us" => 0.000_001,
            "ms" => 0.001,
            "s" => 1.0,
            "min" => 60.0,
            "h" => 3600.0,
            "d" => 86400.0,
            "w" => 7.0 * 86400.0,
            "month" => 30.44 * 86400.0,
            "y" => 365.25 * 86400.0,
            _ => return None,
        };
        *seconds.get_or_insert(0.0) += number.parse::<f64>().ok()? * length;
    }
    Duration::try_from_secs_f64(seconds?).ok()
}

/// Reads the time now and lines with `notAfter=Jan  5 09:30:00 2027 GMT` and a path, or `subject=CN = example.com` for
/// the one that is shown on port 443.
fn certificates(text: &str) -> Vec<Certificate> {
    let path = |place: &str| match place.strip_prefix("subject=") {
        Some(subject) => {
            let mut names = subject.split("CN").skip(1);
            let name = names.find_map(|name| name.trim_start().strip_prefix('='));
            let name = name.and_then(|name| name.split([',', '/']).next()).map(str::trim).unwrap_or_default();
            if name.is_empty() { PORT_443.into() } else { format!("{PORT_443}, {name}") }
        }
        None => place.into(),
    };
    let mut lines = text.lines();
    let Some(now) = lines.next().and_then(|line| line.trim().parse::<i64>().ok()) else { return Vec::new() };
    let mut certificates: Vec<Certificate> = lines
        .filter_map(|line| {
            let (end, place) = line.strip_prefix("notAfter=")?.split_once('\t')?;
            let days_left = seconds_since_1970(end)?.saturating_sub(now).div_euclid(24 * 60 * 60);
            Some(Certificate { path: path(place), days_left })
        })
        .collect();
    certificates.sort_by_key(|certificate| certificate.days_left);
    certificates
}

/// Reads `Jan  5 09:30:00 2027 GMT`.
pub(super) fn seconds_since_1970(text: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut words = text.split_whitespace();
    let month = words.next()?;
    let month = MONTHS.iter().position(|name| *name == month)? as i64;
    let day = i64::from(words.next()?.parse::<u8>().ok()?);
    let mut time = words.next()?.split(':').map(|number| number.parse::<u8>().ok().map(i64::from));
    let seconds = (time.next()?? * 60 + time.next()??) * 60 + time.next()??;
    let year = i64::from(words.next()?.parse::<u16>().ok()?);
    // Counted from March on, the day that only some years have is the last one.
    let (year, month) = if month < 2 { (year - 1, month + 10) } else { (year, month - 2) };
    let days = year * 365 + year / 4 - year / 100 + year / 400 + (month * 153 + 2) / 5 + day - 719_469;
    Some(days * 24 * 60 * 60 + seconds)
}

fn containers(text: &str) -> Vec<Container> {
    let mut containers: Vec<_> = text.lines().filter_map(container).collect();
    containers.sort_by_key(Container::state);
    containers
}

fn container(line: &str) -> Option<Container> {
    let mut values = line.split('\t').map(String::from);
    let mut next = || values.next().filter(|value| !value.is_empty());
    Some(Container { tool: next()?, name: next()?, image: next()?, status: next()? })
}
