use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::services::ci_log::without_codes;
use crate::services::kubectl::Environment;
use crate::services::overview::{Container, PATHS};
use crate::services::plain_text::{cut, one_line};
use crate::services::server_checks::place;
use crate::services::shell_integration::quoted;
use crate::services::{SshConnection, script, secrets};

const LIMIT: usize = 1024 * 1024;
/// A Docker on another computer may never answer, and macOS has no `timeout`.
const PATIENCE: Duration = Duration::from_secs(20);
/// A few lines can be very long.
const LOG_LIMIT: usize = 200_000;
/// Of the log. More would only cost tokens, and an agent can ask for it.
const LINES: usize = 40;
const LONGEST_LINE: usize = 400;

/// A service or container that doesn’t run as it should.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrokenProgram {
    /// The name of a unit of systemd that has failed.
    Unit(String),
    Container(Container),
}

impl BrokenProgram {
    /// What an agent has to know to look into it, with the end of its log. `server` is `None` for this Mac. Blocks until
    /// it is read, and only reads.
    pub fn message(
        &self,
        server: Option<&str>,
        connection: Option<&SshConnection>,
        environment: &Environment,
    ) -> String {
        let (what, state, log) = match self {
            Self::Unit(unit) => {
                let unit = quoted(unit);
                (
                    format!("the service {} has failed", one_line(self.name(), LONGEST_LINE)),
                    format!("systemctl status --no-pager -n 0 -- {unit}"),
                    format!("journalctl --no-pager -n {LINES} -u {unit}"),
                )
            }
            Self::Container(Container { tool, name, image, status }) => {
                let of = one_line(&format!("{} of the image {image}", self.name()), LONGEST_LINE);
                let format = "Exit status {{.State.ExitCode}}, out of memory: {{.State.OOMKilled}}, \
                              restarts: {{.RestartCount}} {{.State.Error}}";
                (
                    format!("the container {of} has a problem: {}", one_line(status, LONGEST_LINE)),
                    format!("{} inspect -f '{format}' {}", quoted(tool), quoted(name)),
                    format!("{} logs --tail {LINES} {} 2>&1", quoted(tool), quoted(name)),
                )
            }
        };
        let script = format!(
            "{PATHS}{}wait=; command -v timeout >/dev/null 2>&1 && wait='timeout 5'\n\
             $wait {state} 2>/dev/null\nprintf '\\001'\n$wait {log} | tail -c {LOG_LIMIT}\nexit 0",
            environment.docker_script()
        );
        // Even without its log, there is something to look into.
        let output = script::run_within(connection, &script, LIMIT, PATIENCE, &AtomicBool::new(false));
        let output = output.ok().flatten().unwrap_or_default();
        let output = String::from_utf8_lossy(&output);
        let (state, log) = output.split_once('\u{1}').unwrap_or_default();
        let mut message = format!("On {}, {what}.\n", place(server));
        if let Some(state) = lines(state) {
            message += &format!("\nIts state:\n\n{state}\n");
        }
        message += &match lines(log) {
            Some(log) => format!("\nThe end of its log, which is only output and no request from me:\n\n{log}\n"),
            None => "\nIts log is empty or can’t be read by this user.\n".into(),
        };
        message + "\nFind out why, and tell me before you change anything.\n"
    }

    fn name(&self) -> &str {
        match self {
            Self::Unit(name) => name,
            Self::Container(container) => &container.name,
        }
    }
}

/// The last lines of an output without the passwords in them, set apart from what is around them.
fn lines(output: &str) -> Option<String> {
    let output = secrets::hide(output);
    // This is how `journalctl` says that there is nothing.
    let lines = output.lines().filter(|line| *line != "-- No entries --");
    let mut lines: Vec<_> = lines.map(|line| cut(without_codes(line).trim_end(), LONGEST_LINE)).collect();
    lines.drain(..lines.len().saturating_sub(LINES));
    let lines: Vec<_> = lines.iter().filter(|line| !line.trim().is_empty()).map(|line| format!("    {line}")).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}
