use crate::models::file_item::{file_name, parent};
use crate::services::FileService;
use crate::services::shell_integration::quoted;

/// Exists while systemd runs a computer.
const SYSTEMD: &str = "/run/systemd/system";
/// Exists on Debian and what is made from it, which name some services differently.
const DEBIAN: &str = "/etc/debian_version";
/// The files that Docker Compose looks for by itself.
const COMPOSE_FILES: [&str; 4] = ["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"];

/// What is left to do after a settings file was saved: a program goes on with the old settings until it reads them again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NextStep {
    pub label: String,
    pub command: String,
}

/// The command that checks a file and has its program read it, if this is a known one. `user` is who is logged in on the
/// server. May block.
pub fn next_step(path: &str, user: Option<&str>, files: &dyn FileService) -> Option<NextStep> {
    // The file goes into a command, and a name like this can’t be shown there.
    if path.contains(char::is_control) {
        return None;
    }
    let step = |label: &str, command: String| Some(NextStep { label: label.into(), command });
    let name = file_name(path);
    if COMPOSE_FILES.contains(&name) {
        let folder = quoted(parent(path));
        let command = format!("(cd {folder} && docker compose config --quiet && docker compose up --detach)");
        return step("Check and apply", command);
    }
    if files.is_local() {
        let is_homebrew = ["/opt/homebrew/etc/nginx/", "/usr/local/etc/nginx/"].iter().any(|at| path.starts_with(at));
        return step("Check and reload nginx", "nginx -t && nginx -s reload".into()).filter(|_| is_homebrew);
    }

    let settings = path.strip_prefix("/etc/")?;
    let sudo = if user == Some("root") { "" } else { "sudo " };
    let exists = |path: &str| files.info(path).is_ok();
    let tell = |action: &str, service: &str| match exists(SYSTEMD) {
        true => format!("{sudo}systemctl {action} {service}"),
        false => format!("{sudo}service {service} {action}"),
    };
    let checked = |label: &str, check: &str, action: &str, service: &str| {
        step(&format!("Check and {action} {label}"), format!("{sudo}{check} && {}", tell(action, service)))
    };
    let (folder, rest) = settings.split_once('/').unwrap_or(("", settings));
    match (folder, rest) {
        ("nginx", _) => checked("nginx", "nginx -t", "reload", "nginx"),
        ("apache2", _) => checked("Apache", "apachectl configtest", "reload", "apache2"),
        ("httpd", _) => checked("Apache", "apachectl configtest", "reload", "httpd"),
        ("haproxy", "haproxy.cfg") => checked("HAProxy", "haproxy -c -f /etc/haproxy/haproxy.cfg", "reload", "haproxy"),
        ("caddy", "Caddyfile") => {
            // `validate` would also create new log files, which Caddy can’t write to if they belong to `root`.
            checked("Caddy", "caddy adapt --config /etc/caddy/Caddyfile >/dev/null", "reload", "caddy")
        }
        ("keepalived", "keepalived.conf") => checked("Keepalived", "keepalived --config-test", "reload", "keepalived"),
        ("postfix", "main.cf" | "master.cf") => checked("Postfix", "postfix check", "reload", "postfix"),
        // Also loads the zones, which can be what was saved.
        ("bind", _) => checked("BIND", "named-checkconf -z", "reload", "named"),
        ("", "dnsmasq.conf") => checked("dnsmasq", "dnsmasq --test", "restart", "dnsmasq"),
        ("dnsmasq.d", _) => {
            // On Debian, only the arguments of the service name this folder, so the usual check leaves it out.
            let check = format!("dnsmasq --test --conf-file={}", quoted(path));
            checked("dnsmasq", &check, "restart", "dnsmasq")
        }
        ("prometheus", "prometheus.yml") => {
            checked("Prometheus", "promtool check config /etc/prometheus/prometheus.yml", "reload", "prometheus")
        }
        ("ssh", rest) if rest == "sshd_config" || rest.starts_with("sshd_config.d/") => {
            checked("SSH", "sshd -t", "reload", if exists(DEBIAN) { "ssh" } else { "sshd" })
        }
        ("php", rest) => {
            // Such as `8.3/fpm/pool.d/www.conf`.
            let (version, _) = rest.split_once("/fpm/")?;
            let is_version = version.chars().all(|c| c.is_ascii_digit() || c == '.');
            let (check, service) = (format!("php-fpm{version} -t"), format!("php{version}-fpm"));
            checked("PHP", &check, "reload", &service).filter(|_| is_version)
        }
        ("supervisor", _) => step("Apply", format!("{sudo}supervisorctl reread && {sudo}supervisorctl update")),
        ("systemd", rest) => {
            let unit = rest.strip_prefix("system/")?;
            // Such as `web.service`, or `web.service.d/limits.conf`, which changes it.
            let unit = unit.split_once(".d/").map_or(unit, |(unit, _)| unit);
            let is_unit = [".service", ".timer", ".socket", ".mount", ".path"].iter().any(|end| unit.ends_with(end));
            // `web@.service` stands for many, and which of them run isn’t known here.
            let restart = (is_unit && !unit.contains(['/', '@']))
                .then(|| format!(" && {sudo}systemctl try-restart -- {}", quoted(unit)));
            let label = if restart.is_some() { "Reload and restart if running" } else { "Reload systemd" };
            step(label, format!("{sudo}systemctl daemon-reload{}", restart.unwrap_or_default()))
        }
        ("netplan", rest) if rest.ends_with(".yaml") => {
            // Goes back by itself if the connection breaks and nobody confirms.
            step("Try the network settings", format!("{sudo}netplan try"))
        }
        ("sysctl.d", _) | ("", "sysctl.conf") => step("Apply", format!("{sudo}sysctl --system")),
        ("logrotate.d", _) => step("Check", format!("{sudo}logrotate --debug {}", quoted(path))),
        ("sudoers.d", _) | ("", "sudoers") => step("Check", format!("{sudo}visudo --check")),
        ("", "fstab") => step("Check", format!("{sudo}findmnt --verify")),
        ("", "nftables.conf") => step("Check", format!("{sudo}nft --check --file /etc/nftables.conf")),
        ("docker", "daemon.json") => {
            step("Check", format!("{sudo}dockerd --validate --config-file /etc/docker/daemon.json"))
        }
        _ => None,
    }
}
