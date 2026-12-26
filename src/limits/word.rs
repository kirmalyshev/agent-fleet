//! What an agent is told when the kernel ended a command of its own for memory (#2216): the
//! command itself shows only "Killed" and 137. Read from the agent's slice by the hook that runs
//! after a tool call: a few files, no call of the service manager, nothing where there is no slice.
//! The numbers are the ones in force, not the settings: what the kernel and the line hold.

use std::path::{Path, PathBuf};

use super::{COMMAND_LIMITS, ENDED, GB, agent_slice, groups};
use crate::platform::SliceMemory;

/// The word for an agent, and what to remember once it is handed over.
pub(crate) struct Word {
    pub text: String,
    mark: PathBuf,
    now: String,
}

impl Word {
    /// It is in what the hook hands over: say it no more. Until then it is said again.
    pub(crate) fn told(self) {
        let _ = super::replace(&self.mark, &self.now);
    }
}

/// The word for `agent`, when its slice counts a command ended since the last look.
pub(crate) fn word(data_dir: &Path, agent: &str) -> Option<Word> {
    // A scratch host's agents are in a group of its own.
    let (slice, memory) = [false, true].into_iter().find_map(|scratch| {
        let slice = agent_slice(scratch, agent);
        let memory = groups::slice_memory(&slice)?;
        Some((slice, memory))
    })?;
    let line = std::fs::read_to_string(data_dir.join(COMMAND_LIMITS)).unwrap_or_default();
    look(data_dir, &slice, &memory, command_cap(&line))
}

/// What the line gives each command, when there is one.
fn command_cap(line: &str) -> Option<u64> {
    let after = line.split_once("MemoryMax t ")?.1;
    after.split_whitespace().next()?.parse().ok()
}

fn look(data_dir: &Path, slice: &str, memory: &SliceMemory, command: Option<u64>) -> Option<Word> {
    let count = |text: &str, key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')?.parse::<u64>().ok())
            .unwrap_or(0)
    };
    // Every command ended whole, and how often the agent's own limit was what ran out.
    let now = (
        count(&memory.events, "oom_group_kill"),
        count(&memory.local, "oom"),
    );
    let mark = data_dir.join(format!("{ENDED}{slice}"));
    let had = std::fs::read_to_string(&mark).unwrap_or_default();
    let mut had = had.split_whitespace().map(|n| n.parse().unwrap_or(0));
    let mut had: (u64, u64) = (had.next().unwrap_or(0), had.next().unwrap_or(0));
    // A count that went back is a new slice's.
    if now.0 < had.0 || now.1 < had.1 {
        had = (0, 0);
    }
    let (ended, agents_own) = (now.0 - had.0, now.1 - had.1);
    if ended == 0 {
        return None;
    }
    let mut text = "agent-fleet: a command of yours was ended because it went over a memory limit \
                    (exit 137), a background one too. Run it smaller or in parts: a retry as it \
                    is is likely to end the same way."
        .to_string();
    // `memory.max` says `max` where there is no limit.
    let cap = |text: &str| text.trim().parse::<u64>().ok().map(gb);
    let (command, agent, all) = (command.map(gb), cap(&memory.max), cap(&memory.all_max));
    text += &match (agents_own, command, agent, all) {
        (0, Some(command), _, Some(all)) => {
            format!(" One command may use at most {command} GB, and all agents together {all} GB.")
        }
        (n, _, Some(agent), _) if n == ended => {
            format!(" All your commands together may use at most {agent} GB.")
        }
        (n, Some(command), Some(agent), _) if n > 0 => {
            format!(" One command may use at most {command} GB, all yours together {agent} GB.")
        }
        _ => String::new(),
    };
    Some(Word {
        text,
        mark,
        now: format!("{} {}\n", now.0, now.1),
    })
}

fn gb(bytes: u64) -> String {
    match bytes % GB {
        0 => (bytes / GB).to_string(),
        _ => format!("{:.1}", bytes as f64 / GB as f64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(kills: u64, agents_own: u64) -> SliceMemory {
        SliceMemory {
            events: format!("low 0\noom 9\noom_kill 40\noom_group_kill {kills}\n"),
            local: format!("low 0\noom {agents_own}\noom_kill 0\noom_group_kill 0\n"),
            max: format!("{}\n", 24 * GB),
            all_max: format!("{}\n", 53 * GB),
        }
    }

    fn said(dir: &Path, kills: u64, agents_own: u64) -> Option<String> {
        let line = format!("MemoryMax t {} MemorySwapMax t 0", 16 * GB);
        let word = look(
            dir,
            "af-s:a.slice",
            &memory(kills, agents_own),
            command_cap(&line),
        )?;
        let text = word.text.clone();
        word.told();
        Some(text)
    }

    #[test]
    fn a_rise_is_said_once_and_names_the_limit_it_can_tell() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        assert_eq!(said(d, 0, 0), None);
        let command = said(d, 1, 0).unwrap();
        assert!(command.contains("exit 137"), "{command}");
        let either = "One command may use at most 16 GB, and all agents together 53 GB.";
        assert!(command.ends_with(either), "{command}");
        assert_eq!(said(d, 1, 0), None);
        let agents = said(d, 2, 1).unwrap();
        let own = "All your commands together may use at most 24 GB.";
        assert!(agents.ends_with(own), "{agents}");
        let both = said(d, 4, 2).unwrap();
        assert!(
            both.ends_with("at most 16 GB, all yours together 24 GB."),
            "{both}"
        );
        // Fewer than before: a slice made since.
        assert!(said(d, 1, 0).is_some());
    }

    #[test]
    fn a_word_that_was_not_handed_over_is_said_again() {
        let dir = tempfile::tempdir().unwrap();
        let look = || look(dir.path(), "af-s:a.slice", &memory(1, 0), None);
        assert!(look().is_some() && look().is_some());
        look().unwrap().told();
        assert!(look().is_none());
    }
}
