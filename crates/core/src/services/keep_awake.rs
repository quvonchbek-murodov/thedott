use std::io;
use std::process::{Child, Stdio};

use crate::services::processes;

/// Stops the Mac from going to sleep on its own for as long as this exists. The display may still turn off.
pub struct KeepAwake(Child);

impl KeepAwake {
    pub fn start() -> io::Result<Self> {
        // Should this app crash, the program ends too.
        let process = std::process::id().to_string();
        let mut command = processes::command("/usr/bin/caffeinate");
        command.args(["-i", "-w", &process]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        command.spawn().map(Self)
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        // Both fail only if it has ended already.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
