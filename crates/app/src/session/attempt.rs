use serde::{Deserialize, Serialize};

use super::Session;

/// One of several agents’ work on the same task, each in a worktree of its own.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    /// The same for all that belong together.
    pub task: String,
    /// The worktree, also after the shell has gone somewhere else.
    pub path: String,
    pub branch: String,
    /// The state of the files that all of them started from.
    pub start: String,
    /// The folder that the task was given in, where the result is to go.
    pub origin: String,
}

impl Session {
    pub fn attempt(&self) -> Option<&Attempt> {
        self.attempt.as_ref()
    }

    pub fn set_attempt(&mut self, attempt: Option<Attempt>) {
        self.attempt = attempt;
    }
}
