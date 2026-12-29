use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::models::{PortForward, SshHost};
use crate::services::file_service::FileError;
use crate::services::{app_paths, processes, script, shell_integration};

/// One `ssh` login shared by the terminal and the file browser.
///
/// The terminal runs the system `ssh`, so passwords, two-factor prompts, agents and `~/.ssh/config` all behave
/// as usual. OpenSSH multiplexing then lets file access reuse that login without asking again.
pub struct SshConnection {
    pub host: SshHost,
    socket: PathBuf,
    /// Opened after the login, in addition to those of the host.
    added_forwards: Mutex<Vec<PortForward>>,
}

/// Finds a login again that went on while the app was closed.
#[derive(Clone, Serialize, Deserialize)]
pub struct KeptLogin {
    pub host: SshHost,
    socket_name: String,
    added_forwards: Vec<PortForward>,
}

impl SshConnection {
    pub const EXECUTABLE: &str = "/usr/bin/ssh";

    /// A new login, started by running `ssh` with `terminal_arguments`.
    pub fn new(host: SshHost) -> Result<Self, FileError> {
        if let Some(problem) = host.problem() {
            return Err(FileError::Message(problem));
        }
        if !host.other_options.is_empty() {
            return Err(FileError::Message(format!(
                "You reached {} with options that can’t be repeated here ({}). Type the ssh command again in a terminal.",
                host.summary(),
                host.other_options
            )));
        }
        let name = Uuid::new_v4().simple().to_string();
        Ok(Self::on_socket(host, app_paths::create_sockets()?.join(&name[..8])))
    }

    /// A login the user started by typing `ssh` in a local shell, which reports the socket name.
    /// Returns `None` for a name the shell integration would not have produced.
    pub fn typed(host: SshHost, socket_name: &str) -> Option<Self> {
        let is_valid = !socket_name.is_empty() && socket_name.bytes().all(|byte| byte.is_ascii_digit() || byte == b'-');
        (is_valid && host.problem().is_none()).then(|| Self::on_socket(host, app_paths::sockets().join(socket_name)))
    }

    /// What finds this login again. It must not be closed then.
    pub fn keep(&self) -> Option<KeptLogin> {
        let socket_name = self.socket.file_name()?.to_str()?.to_string();
        let added_forwards = self.added_forwards.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Some(KeptLogin { host: self.host.clone(), socket_name, added_forwards })
    }

    /// The same login for every terminal that used it, because the last of them closes it.
    pub fn resume(login: KeptLogin) -> Arc<Self> {
        static RESUMED: LazyLock<Mutex<HashMap<String, Weak<SshConnection>>>> = LazyLock::new(Mutex::default);
        let mut resumed = RESUMED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(connection) = resumed.get(&login.socket_name).and_then(Weak::upgrade) {
            return connection;
        }
        let mut connection = Self::on_socket(login.host, app_paths::sockets().join(&login.socket_name));
        connection.added_forwards = Mutex::new(login.added_forwards);
        let connection = Arc::new(connection);
        resumed.insert(login.socket_name, Arc::downgrade(&connection));
        connection
    }

    fn on_socket(host: SshHost, socket: PathBuf) -> Self {
        Self { host, socket, added_forwards: Mutex::default() }
    }

    /// The ports of the server that answer on this Mac.
    pub fn forwards(&self) -> Vec<PortForward> {
        let added = self.added_forwards.lock().unwrap_or_else(PoisonError::into_inner);
        added.iter().chain(&self.host.forwards).cloned().collect()
    }

    /// Makes a port of the server answer on this Mac, under the same number if that is free. Blocks briefly.
    pub fn forward(&self, port: u16) -> Result<PortForward, FileError> {
        for known in self.forwards().into_iter().filter(|known| known.port == port && known.address == "localhost") {
            // If another program had the port already, `ssh` has only warned about that at the login.
            if self.holds(known.local_port) {
                return Ok(known);
            }
            // One has taken it since, so this way no longer leads to the server.
            if !self.host.forwards.contains(&known) {
                self.stop_forward(&known);
            }
        }
        // A browser may try either address first.
        let addresses = [IpAddr::from(Ipv4Addr::LOCALHOST), Ipv6Addr::LOCALHOST.into()];
        let answers =
            |address| TcpStream::connect_timeout(&SocketAddr::new(address, port), Duration::from_secs(1)).is_ok();
        let is_taken = addresses.into_iter().any(answers);
        // Ports below 1024 are only for administrators on many computers.
        let same = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok().filter(|_| port >= 1024 && !is_taken);
        let free = same.map_or_else(|| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)), Ok)?;
        let local_port = free.local_addr()?.port();
        drop(free);
        let forward = PortForward { local_port, address: "localhost".into(), port };
        if !self.control(&["forward", "-L", &forward.argument()]) {
            return Err(FileError::Message(format!("The server doesn’t allow access to port {port}.")));
        }
        self.added_forwards.lock().unwrap_or_else(PoisonError::into_inner).push(forward.clone());
        Ok(forward)
    }

    /// Ends the access to a port that was opened after the login. Blocks briefly.
    pub fn stop_forward(&self, forward: &PortForward) {
        self.control(&["cancel", "-L", &forward.argument()]);
        self.added_forwards.lock().unwrap_or_else(PoisonError::into_inner).retain(|added| added != forward);
    }

    /// Arguments for the interactive session shown in the terminal. It starts in `directory` if that still exists.
    pub fn terminal_arguments(&self, directory: Option<&str>) -> Vec<String> {
        // ControlPersist puts the shared login in its own process. Without it, `exit` in the terminal
        // would hang until the file browser disconnects.
        let mut arguments = vec!["-t".into()];
        for option in ["ControlMaster=auto", &self.control_path(), "ControlPersist=30"] {
            arguments.extend(["-o".into(), option.into()]);
        }
        // Without these, a connection that was cut off looks alive for many minutes.
        for option in ["ServerAliveInterval=15", "ServerAliveCountMax=3"] {
            arguments.extend(["-o".into(), option.into()]);
        }
        // Another terminal on the same login already holds the ports.
        if !self.socket.exists() {
            arguments.extend(self.host.forwards.iter().flat_map(|forward| ["-L".into(), forward.argument()]));
        }
        arguments.extend(self.host_arguments());
        if self.host.shell_integration {
            arguments.push(shell_integration::remote_command(directory));
        }
        arguments
    }

    /// Whether the login has completed and can be shared. Blocks briefly.
    pub fn is_ready(&self) -> bool {
        self.socket.exists() && self.control(&["check"])
    }

    /// Whether the server still runs commands. Blocks until it does, but not longer than `patience`.
    pub fn answers(&self, patience: Duration) -> bool {
        // Any answer will do, also an error.
        !matches!(script::run_within(Some(self), "exit 0", 1024, patience, &AtomicBool::new(false)), Ok(None))
    }

    /// Ends the shared login. Blocks briefly.
    pub fn close(&self) {
        if self.socket.exists() {
            self.control(&["exit"]);
        }
    }

    pub(crate) fn sftp_command(&self) -> Command {
        let mut command = processes::command(Self::EXECUTABLE);
        // BatchMode: this process has no terminal, so it must never wait for a password.
        command
            .args(["-o", "ControlMaster=no", "-o", &self.control_path(), "-o", "BatchMode=yes"])
            // It would be a second command, which `ssh` refuses.
            .args(["-o", "RemoteCommand=none", "-s"])
            .args(self.host_arguments())
            .arg("sftp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    /// Runs a command on the server through the shared login, without a terminal.
    pub(crate) fn command(&self, remote: &str) -> Command {
        let mut command = processes::command(Self::EXECUTABLE);
        command.args(self.command_arguments()).arg(remote);
        command
    }

    fn command_arguments(&self) -> Vec<String> {
        let control_path = self.control_path();
        let options = ["-T", "-o", "ControlMaster=no", "-o", &control_path, "-o", "BatchMode=yes"].into_iter();
        // Without a shared login this logs in itself, and then it must not open the ports or run the command that
        // the user’s config has for terminals.
        let options =
            options.chain(["-o", "ConnectTimeout=10", "-o", "ClearAllForwardings=yes", "-o", "RemoteCommand=none"]);
        options.map(String::from).chain(self.host_arguments()).collect()
    }

    /// Arguments up to the address, for a command that may run for days.
    pub(crate) fn follow_arguments(&self) -> Vec<String> {
        // As in a terminal, a connection that was cut off must not look alive.
        let options = ["-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3"].map(String::from);
        options.into_iter().chain(self.command_arguments()).collect()
    }

    /// Arguments up to the address, with which another program can run something on the server as long as this login is open.
    pub(crate) fn lent_arguments(&self) -> Vec<String> {
        // Without the shared login, `ssh` would log in itself. A proxy that ends at once prevents that.
        let options = ["ControlMaster=no", "BatchMode=yes", "ProxyCommand=/usr/bin/false", &self.control_path()];
        let options = options.into_iter().flat_map(|option| ["-o", option]);
        ["-F", "none"].into_iter().chain(options).chain(["--", &self.host.address]).map(String::from).collect()
    }

    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }

    fn control_path(&self) -> String {
        format!("ControlPath={}", self.socket.display())
    }

    fn host_arguments(&self) -> Vec<String> {
        Self::arguments_for(&self.host)
    }

    pub(crate) fn arguments_for(host: &SshHost) -> Vec<String> {
        let mut arguments = Vec::new();
        if let Some(port) = host.port {
            arguments.extend(["-p".into(), port.to_string()]);
        }
        if !host.user.is_empty() {
            arguments.extend(["-l".into(), host.user.clone()]);
        }
        if !host.jump_host.is_empty() {
            arguments.extend(["-J".into(), host.jump_host.clone()]);
        }
        if !host.identity_file.is_empty() {
            let file = app_paths::expand_tilde(&host.identity_file);
            arguments.extend(["-i".into(), file, "-o".into(), "IdentitiesOnly=yes".into()]);
        }
        arguments.extend(["--".into(), host.address.clone()]);
        arguments
    }

    /// Whether only this login listens to a port of this Mac, also if that can’t be told.
    fn holds(&self, port: u16) -> bool {
        // It says `Master running (pid=123)`.
        let Ok(said) = self.control_command(&["check"]).stderr(Stdio::piped()).output() else { return true };
        let said = String::from_utf8_lossy(&said.stderr);
        let Some(process) = said.split_once("pid=").and_then(|(_, rest)| rest.split(')').next()) else { return true };
        let listening = processes::command("/usr/sbin/lsof")
            .args(["-nP", "-Fp", "-sTCP:LISTEN", &format!("-iTCP:{port}")])
            .stdin(Stdio::null())
            .output();
        let Ok(listening) = listening else { return true };
        // Another program can have the port under one address while `ssh` has it under the other.
        let listening = String::from_utf8_lossy(&listening.stdout);
        let mut processes = listening.lines().filter_map(|line| line.strip_prefix('p')).peekable();
        processes.peek().is_some() && processes.all(|listener| listener == process)
    }

    fn control(&self, command: &[&str]) -> bool {
        self.control_command(command).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
    }

    fn control_command(&self, command: &[&str]) -> Command {
        let mut control = processes::command(Self::EXECUTABLE);
        control
            // With the user’s config, `cancel` would also end the ports that are opened there.
            .args(["-F", "none", "-o", &self.control_path(), "-O"])
            .args(command)
            .args(self.host_arguments())
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        control
    }
}
