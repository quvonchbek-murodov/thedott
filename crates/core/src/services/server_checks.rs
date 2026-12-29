use std::collections::{HashMap, HashSet};

use crate::services::overview::{disk, is_unit, log_command, start_command};
use crate::services::plain_text::one_line;
use crate::services::shell_integration::quoted;

/// Runs each time with the script of the overview, and needs no special rights.
pub(super) const LOOK: &str = r#"
if [ -r /proc/stat ]; then
  part inodes; $wait df -Pi$only 2>/dev/null
  # In a container, this counts what happened outside of it.
  part "out of memory"; [ -e /.dockerenv ] || [ -e /run/.containerenv ] || [ -e /run/systemd/container ] ||
    grep -q '^lxcfs /proc/' /proc/mounts 2>/dev/null || sed -n 's/^oom_kill //p' /proc/vmstat 2>/dev/null
  part connections
  cat /proc/sys/net/netfilter/nf_conntrack_count /proc/sys/net/netfilter/nf_conntrack_max 2>/dev/null
  part mounts; grep '^/dev/' /proc/mounts 2>/dev/null
  part "wanted mounts"; grep -v '^#' /etc/fstab 2>/dev/null
fi
"#;

/// Hardly changes, or takes longer.
pub(super) const RARE_LOOK: &str = r#"
if [ -r /proc/stat ]; then
  part "to restart"
  if [ -e /var/run/reboot-required ]; then
    echo yes; sort -u /var/run/reboot-required.pkgs 2>/dev/null | head -n 20
  elif command -v needs-restarting >/dev/null 2>&1; then
    $wait needs-restarting -r 2>/dev/null | grep -q '^Reboot is required' && echo yes
  fi
  part updates; head -n 20 /var/lib/update-notifier/updates-available 2>/dev/null
  # It takes a while after the start.
  part clock; read -r seconds rest < /proc/uptime
  [ "${seconds%.*}" -gt 600 ] 2>/dev/null && $wait timedatectl show -p NTPSynchronized 2>/dev/null
  part "service starts"
  $systemctl show '*.service' --no-pager -p Id,Type,ActiveState,SubState,UnitFileState,TriggeredBy \
    -p WantedBy,RequiredBy,UpheldBy,BoundBy,ActiveEnterTimestampMonotonic,ActiveExitTimestampMonotonic \
    2>/dev/null | head -n 9000
fi
"#;

/// From here on there is hardly any room left.
const NEARLY_FULL: f32 = 0.9;
/// Others are meant to be only read.
const WRITABLE: [&str; 10] = ["ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "jfs", "reiserfs", "vfat", "exfat"];
/// How many packages are named.
const SHOWN_PACKAGES: usize = 4;
const LONGEST_NAME: usize = 100;
/// How many services of each kind are named.
const SHOWN_SERVICES: usize = 5;
/// In microseconds. One that ended earlier may only have had something short to do.
const RAN_LONG: u64 = 10 * 60 * 1_000_000;

/// Something about a server that nobody notices until it hurts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub text: String,
    /// Whether something doesn’t work, or will soon stop to.
    pub is_urgent: bool,
    /// Shows more about it, or changes it.
    pub command: Option<(&'static str, String)>,
}

/// What an agent has to know to look into them. `server` is `None` for this Mac.
pub fn message(server: Option<&str>, findings: &[Finding]) -> String {
    let list = findings.iter().map(|finding| format!("- {}\n", finding.text)).collect::<String>();
    format!("On {}, this was found:\n\n{list}\nFind out why, and tell me before you change anything.\n", place(server))
}

pub(super) fn place(server: Option<&str>) -> String {
    server.map_or_else(|| "this computer".into(), |name| format!("the server {}", shown(name)))
}

/// Makes sense of what both scripts have printed, given the parts by name.
pub(super) fn findings<'a>(part: impl Fn(&str) -> &'a str) -> Vec<Finding> {
    let read_only = read_only(part("mounts"), part("wanted mounts"));
    let crashing = crashing(part("restarting"));
    let read_only = silent(part("silent disks"), part("silent systemd")).chain(crashing).chain(read_only);
    let all = read_only.chain(files(part("inodes"))).chain(connections(part("connections")));
    let all = all.chain(out_of_memory(part("out of memory"))).chain(restart(part("to restart")));
    let all = all.chain(updates(part("updates"))).chain(clock(part("clock")));
    all.chain(service_starts(part("service starts"))).collect()
}

fn finding(text: String, is_urgent: bool, label: &'static str, command: &str) -> Finding {
    Finding { text, is_urgent, command: Some((label, command.into())) }
}

/// What couldn’t be looked at, which would seem to be fine otherwise.
fn silent(disks: &str, systemd: &str) -> impl Iterator<Item = Finding> {
    let disks = (!disks.is_empty()).then(|| {
        let text = "A network drive doesn’t answer. Only the server’s own disks are shown.".into();
        finding(text, true, "Show", "mount -t nfs,nfs4,cifs")
    });
    let systemd = (!systemd.is_empty()).then(|| {
        let text = "systemd doesn’t answer, so failed services can’t be shown.".into();
        Finding { text, is_urgent: true, command: None }
    });
    disks.into_iter().chain(systemd)
}

/// Services that end again and again. systemd only counts those as failed that it has given up on.
fn crashing(text: &str) -> Vec<Finding> {
    let services = text.split("\n\n").filter_map(|about| {
        let value = |name: &str| about.lines().find_map(|line| line.strip_prefix(name));
        let unit = value("Id=").filter(|unit| is_unit(unit))?;
        value("Result=").filter(|result| *result != "success")?;
        let text = format!("{} keeps failing, and systemd starts it again.", shown(unit.trim_end_matches(".service")));
        Some(finding(text, true, "Log", &log_command(unit)))
    });
    services.take(SHOWN_SERVICES).collect()
}

/// Disks that can only be read although `/etc/fstab` says otherwise. Linux makes a disk read-only after an error.
fn read_only(mounts: &str, wanted: &str) -> Vec<Finding> {
    let has = |options: &str, name: &str| options.split(',').any(|option| option == name);
    let writable: HashSet<&str> = wanted
        .lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace().skip(1);
            let (path, options) = (columns.next()?, columns.nth(1)?);
            ["ro", "noauto", "bind", "rbind"].iter().all(|name| !has(options, name)).then_some(path)
        })
        .collect();
    // Only the last one on a path can be seen.
    let mounts: HashMap<&str, (&str, &str)> = mounts
        .lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace().skip(1);
            Some((columns.next()?, (columns.next()?, columns.next()?)))
        })
        .collect();
    let mounts = mounts.into_iter().filter_map(|(path, (kind, options))| {
        let is_wrong = has(options, "ro") && writable.contains(path) && WRITABLE.contains(&kind);
        is_wrong.then(|| {
            let text =
                format!("Nothing can be written to {}. Linux makes a disk read-only after an error.", shown(path));
            finding(text, true, "Kernel log", "sudo dmesg --level=emerg,alert,crit,err | tail -n 50")
        })
    });
    let mut found: Vec<_> = mounts.collect();
    found.sort_by(|one, other| one.text.cmp(&other.text));
    found
}

/// Many small files can use up a disk that still has room.
fn files(text: &str) -> Vec<Finding> {
    let mut devices = HashSet::new();
    let disks = text.lines().skip(1).filter_map(|line| disk(line, &mut devices));
    let full = disks.filter(|disk| disk.space.fraction() >= NEARLY_FULL).map(|disk| {
        let part = (disk.space.fraction() * 100.0).floor();
        let text = format!("{} has room for few more files: {part}% of its inodes are used.", shown(&disk.path));
        finding(text, true, "Show", "df -i")
    });
    full.collect()
}

fn connections(text: &str) -> Option<Finding> {
    let mut numbers = text.lines().map(|line| line.trim().parse::<u64>());
    let (count, most) = (numbers.next()?.ok()?, numbers.next()?.ok()?);
    (most > 0 && count as f64 / most as f64 >= f64::from(NEARLY_FULL)).then(|| {
        let text = format!("The firewall keeps track of {count} connections and can’t take more than {most}.");
        finding(text, true, "Show", "sysctl net.netfilter.nf_conntrack_count net.netfilter.nf_conntrack_max")
    })
}

fn out_of_memory(text: &str) -> Option<Finding> {
    let count = text.trim().parse::<u64>().ok().filter(|count| *count > 0)?;
    let programs = if count == 1 { "1 program was".into() } else { format!("{count} programs were") };
    let text = format!("{programs} ended since the server started, because memory ran out or a limit was reached.");
    let command = "sudo journalctl -k -b --no-pager | grep -iE 'out of memory|oom-kill' | tail -n 20";
    Some(finding(text, false, "Which", command))
}

fn restart(text: &str) -> Option<Finding> {
    let mut packages = text.strip_prefix("yes")?.lines().map(str::trim).filter(|line| !line.is_empty());
    let named: Vec<_> = packages.by_ref().take(SHOWN_PACKAGES).map(shown).collect();
    let more = packages.count();
    let more = if more > 0 { format!(" and {more} more") } else { String::new() };
    let why = if named.is_empty() { String::new() } else { format!(" of {}{more}", named.join(", ")) };
    Some(Finding { text: format!("The server has to be restarted for updates{why}."), is_urgent: false, command: None })
}

/// Reads what Ubuntu shows at the login: `3 of these updates are standard security updates.`
fn updates(text: &str) -> Option<Finding> {
    let line = text.lines().find(|line| line.contains("security update") && !line.contains("ESM"))?;
    let count = line.split_whitespace().next()?.parse::<u32>().ok().filter(|count| *count > 0)?;
    let text = if count == 1 { "1 security update waits.".into() } else { format!("{count} security updates wait.") };
    Some(finding(text, false, "Show", "apt list --upgradable"))
}

fn clock(text: &str) -> Option<Finding> {
    let is_off = text.trim() == "NTPSynchronized=no";
    is_off.then(|| finding("The clock isn’t synchronized.".into(), false, "Show", "timedatectl"))
}

/// Services that run but won’t after a restart of the server, and those that should run but were stopped.
fn service_starts(text: &str) -> Vec<Finding> {
    let services = || text.split("\n\n").filter_map(service_start);
    let forgotten = services().filter(|(_, runs)| *runs).take(SHOWN_SERVICES).map(|(unit, _)| {
        let text = format!(
            "{} runs, but won’t start again when the server restarts.",
            shown(unit.trim_end_matches(".service"))
        );
        finding(text, false, "Enable", &format!("sudo systemctl enable -- {}", quoted(unit)))
    });
    let stopped = services().filter(|(_, runs)| !runs).take(SHOWN_SERVICES).map(|(unit, _)| {
        let text = format!("{} starts with the server, but was stopped.", shown(unit.trim_end_matches(".service")));
        finding(text, false, "Start", &start_command(unit))
    });
    forgotten.chain(stopped).collect()
}

/// The unit and whether it runs, if that is the opposite of what happens at the start of the server.
fn service_start(about: &str) -> Option<(&str, bool)> {
    let value = |name: &str| {
        let value = about.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('='));
        value.unwrap_or_default()
    };
    let unit = value("Id");
    // Something else starts these when they are needed.
    let is_on_demand = value("Type") == "dbus"
        || ["TriggeredBy", "WantedBy", "RequiredBy", "UpheldBy", "BoundBy"].iter().any(|name| !value(name).is_empty());
    if !is_unit(unit) || unit.starts_with("systemd-") {
        return None;
    }
    if value("SubState") == "running" {
        return (value("UnitFileState") == "disabled" && !is_on_demand).then_some((unit, true));
    }
    let time = |name: &str| value(name).parse::<u64>().ok();
    let ran = time("ActiveExitTimestampMonotonic")?.checked_sub(time("ActiveEnterTimestampMonotonic")?)?;
    let is_stopped = value("ActiveState") == "inactive"
        && value("UnitFileState") == "enabled"
        && !matches!(value("Type"), "oneshot" | "dbus")
        && value("TriggeredBy").is_empty()
        && ran >= RAN_LONG;
    is_stopped.then_some((unit, false))
}

fn shown(name: &str) -> String {
    one_line(name, LONGEST_NAME)
}
