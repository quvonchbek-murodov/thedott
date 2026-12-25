use std::collections::{HashMap, HashSet};

use crate::services::processes;

/// Names shown for one terminal.
const MOST_PROGRAMS: usize = 6;

/// What the programs of one terminal take up on this Mac.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalMemory {
    /// In bytes, counted like Activity Monitor does.
    pub total: u64,
    /// The largest programs by name, with how many there are of each and what they take up together.
    pub programs: Vec<(String, usize, u64)>,
}

/// Adds up everything that was started from terminals, each given by any process in it. An agent’s helpers count too,
/// such as its MCP servers, as long as what started them still runs.
pub fn look(terminals: &[i32]) -> Vec<TerminalMemory> {
    let children = children();
    terminals.iter().map(|process| memory(*process, &children)).collect()
}

/// What each process has started that still runs, by number and name.
pub(super) type Children = HashMap<i32, Vec<(i32, String)>>;

pub(super) fn children() -> Children {
    let mut children = Children::new();
    for process in processes::all() {
        if let Some(running) = processes::running(process) {
            children.entry(running.parent).or_default().push((process, running.name));
        }
    }
    children
}

fn memory(process: i32, children: &Children) -> TerminalMemory {
    // SAFETY: This only asks the system about a number.
    let shell = unsafe { libc::getsid(process) };
    let Some(running) = (shell > 1).then(|| processes::running(shell)).flatten() else {
        return TerminalMemory::default();
    };
    memory_from(shell, running.name, children)
}

/// What a process takes up with everything that it has started.
pub(super) fn memory_from(process: i32, name: String, children: &Children) -> TerminalMemory {
    let mut programs: HashMap<String, (usize, u64)> = HashMap::new();
    let mut waiting = vec![(process, name)];
    let mut seen = HashSet::new();
    while let Some((process, name)) = waiting.pop() {
        // A number can be given to a new process while this looks.
        if !seen.insert(process) {
            continue;
        }
        let (count, bytes) = programs.entry(name).or_default();
        *count += 1;
        *bytes += processes::memory(process).unwrap_or(0);
        waiting.extend(children.get(&process).into_iter().flatten().cloned());
    }
    let total = programs.values().map(|(_, bytes)| bytes).sum();
    let mut programs: Vec<_> = programs.into_iter().map(|(name, (count, bytes))| (name, count, bytes)).collect();
    programs.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    programs.truncate(MOST_PROGRAMS);
    TerminalMemory { total, programs }
}
