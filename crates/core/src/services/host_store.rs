use std::fs;
use std::io;
use std::path::PathBuf;

use uuid::Uuid;

use crate::models::{HostFolder, SshHost};
use crate::services::{app_paths, ssh_config_parser};

/// Saved hosts and their folders, kept in `hosts.json` and `folders.json` in
/// `~/Library/Application Support/thedott.dev`.
pub struct HostStore {
    hosts: Vec<SshHost>,
    folders: Vec<HostFolder>,
    config_hosts: Vec<SshHost>,
    load_error: Option<String>,
    file: PathBuf,
    folders_file: PathBuf,
    ssh_config: PathBuf,
}

impl Default for HostStore {
    fn default() -> Self {
        Self::new(app_paths::support(), app_paths::home().join(".ssh/config"))
    }
}

impl HostStore {
    pub fn new(directory: PathBuf, ssh_config: PathBuf) -> Self {
        let file = directory.join("hosts.json");
        let (hosts, load_error) = match fs::read(&file) {
            Ok(contents) => match serde_json::from_slice(&contents) {
                Ok(hosts) => (hosts, None),
                // One that a newer version of the app has written must not hide the others.
                Err(_) => {
                    let hosts: Vec<_> = app_paths::readable_entries(&contents);
                    let error = match hosts.len() {
                        0 => unreadable(&file),
                        _ => format!("Some saved hosts couldn’t be read from {}.", file.display()),
                    };
                    (hosts, Some(error))
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => (Vec::new(), None),
            Err(_) => (Vec::new(), Some(unreadable(&file))),
        };
        let config_hosts = ssh_config_parser::hosts(&ssh_config);
        let folders_file = directory.join("folders.json");
        // Hosts name their folder themselves, so losing this file only loses empty folders and the order.
        let folders = app_paths::read_json(&folders_file);
        let mut this = Self { hosts, folders, config_hosts, load_error, file, folders_file, ssh_config };
        this.add_missing_folders();
        this
    }

    pub fn hosts(&self) -> &[SshHost] {
        &self.hosts
    }

    pub fn folders(&self) -> &[HostFolder] {
        &self.folders
    }

    /// Hosts in a folder, or those outside of any for an empty name.
    pub fn hosts_in(&self, folder: &str) -> impl Iterator<Item = &SshHost> {
        self.hosts.iter().filter(move |host| host.folder == folder)
    }

    /// The hosts in `~/.ssh/config` that are not saved as well.
    pub fn config_hosts(&self) -> impl Iterator<Item = &SshHost> {
        self.config_hosts.iter().filter(|host| !self.hosts.iter().any(|saved| saved.is_same_target(host)))
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn reload_config(&mut self) {
        self.config_hosts = ssh_config_parser::hosts(&self.ssh_config);
    }

    /// Adds the host, or replaces the one with the same id.
    pub fn save(&mut self, host: SshHost) -> io::Result<()> {
        let mut updated = self.hosts.clone();
        match updated.iter_mut().find(|existing| existing.id == host.id) {
            Some(existing) => *existing = host,
            None => updated.push(host),
        }
        self.write(updated)
    }

    pub fn delete(&mut self, host: &SshHost) -> io::Result<()> {
        self.write(self.hosts.iter().filter(|existing| existing.id != host.id).cloned().collect())
    }

    /// Fails if there is a folder with this name already.
    pub fn add_folder(&mut self, name: &str) -> io::Result<()> {
        self.check_name(name)?;
        let mut updated = self.folders.clone();
        updated.push(HostFolder { name: name.into(), is_collapsed: false });
        self.write_folders(updated)
    }

    pub fn rename_folder(&mut self, name: &str, new_name: &str) -> io::Result<()> {
        if name == new_name {
            return Ok(());
        }
        // Changing only upper and lower case keeps the name taken by the folder itself.
        if name.to_lowercase() != new_name.to_lowercase() {
            self.check_name(new_name)?;
        }
        self.move_hosts(name, new_name)?;
        let mut updated = self.folders.clone();
        updated.retain(|folder| folder.name != new_name);
        for folder in updated.iter_mut().filter(|folder| folder.name == name) {
            folder.name = new_name.into();
        }
        self.write_folders(updated)
    }

    /// Removes the folder and keeps its hosts.
    pub fn delete_folder(&mut self, name: &str) -> io::Result<()> {
        self.move_hosts(name, "")?;
        self.write_folders(self.folders.iter().filter(|folder| folder.name != name).cloned().collect())
    }

    pub fn set_collapsed(&mut self, name: &str, is_collapsed: bool) -> io::Result<()> {
        let mut updated = self.folders.clone();
        for folder in updated.iter_mut().filter(|folder| folder.name == name) {
            folder.is_collapsed = is_collapsed;
        }
        self.write_folders(updated)
    }

    /// Moves a host into a folder, or out of any for an empty name.
    pub fn move_host(&mut self, id: Uuid, folder: &str) -> io::Result<()> {
        let mut updated = self.hosts.clone();
        for host in updated.iter_mut().filter(|host| host.id == id) {
            host.folder = folder.into();
        }
        self.write(updated)
    }

    /// Puts a host in the place of another one, and into its folder.
    pub fn place_host(&mut self, id: Uuid, target: Uuid) -> io::Result<()> {
        let place = |id| self.hosts.iter().position(|host| host.id == id);
        let Some((from, to)) = place(id).zip(place(target)).filter(|(from, to)| from != to) else { return Ok(()) };
        let mut updated = self.hosts.clone();
        let mut host = updated.remove(from);
        let folder = &self.hosts[to].folder;
        // One from another folder goes in front, as only the order within a folder is seen.
        let is_after = host.folder == *folder && from < to;
        host.folder = folder.clone();
        let to = if from < to { to - 1 } else { to };
        updated.insert(to + usize::from(is_after), host);
        self.write(updated)
    }

    /// Puts a folder in the place of another one.
    pub fn place_folder(&mut self, name: &str, target: &str) -> io::Result<()> {
        let place = |name| self.folders.iter().position(|folder| folder.name == name);
        let Some((from, to)) = place(name).zip(place(target)).filter(|(from, to)| from != to) else { return Ok(()) };
        let mut updated = self.folders.clone();
        let folder = updated.remove(from);
        updated.insert(to, folder);
        self.write_folders(updated)
    }

    fn move_hosts(&mut self, from: &str, to: &str) -> io::Result<()> {
        let mut updated = self.hosts.clone();
        for host in updated.iter_mut().filter(|host| host.folder == from) {
            host.folder = to.into();
        }
        if updated == self.hosts { Ok(()) } else { self.write(updated) }
    }

    fn check_name(&self, name: &str) -> io::Result<()> {
        if self.folders.iter().any(|folder| folder.name.to_lowercase() == name.to_lowercase()) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("There is already a folder “{name}”.")));
        }
        Ok(())
    }

    fn add_missing_folders(&mut self) {
        for host in self.hosts.iter().filter(|host| !host.folder.is_empty()) {
            if !self.folders.iter().any(|folder| folder.name == host.folder) {
                self.folders.push(HostFolder { name: host.folder.clone(), is_collapsed: false });
            }
        }
    }

    fn write_folders(&mut self, updated: Vec<HostFolder>) -> io::Result<()> {
        app_paths::replace_file(&self.folders_file, &serde_json::to_vec_pretty(&updated)?)?;
        self.folders = updated;
        Ok(())
    }

    pub fn contains(&self, host: &SshHost) -> bool {
        self.hosts
            .iter()
            .chain(&self.config_hosts)
            .any(|existing| existing.is_same_target(host) || existing.name == host.address)
    }

    fn write(&mut self, updated: Vec<SshHost>) -> io::Result<()> {
        // An unreadable file may still hold the user's hosts, so keep a copy before replacing it.
        if self.load_error.is_some() {
            let mut copies = (1..).map(|number| match number {
                1 => self.file.with_extension("json.unreadable"),
                _ => self.file.with_extension(format!("json.unreadable-{number}")),
            });
            // An earlier copy may hold other hosts.
            let copy = copies.find(|copy| !copy.exists()).unwrap_or_default();
            match fs::copy(&self.file, copy) {
                // The user may have moved it away already.
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        app_paths::replace_file(&self.file, &serde_json::to_vec_pretty(&updated)?)?;
        self.load_error = None;
        self.hosts = updated;
        self.add_missing_folders();
        Ok(())
    }
}

fn unreadable(file: &std::path::Path) -> String {
    format!("Saved hosts couldn’t be read from {}.", file.display())
}
