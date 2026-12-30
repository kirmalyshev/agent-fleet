//! Whose git lock (`git worktree lock`) a worktree carries (#2965). One reading for everyone who
//! asks: a person's lock is an answer, "keep", and the others are none. What an owner means is
//! the caller's to say. Reads only; `treelock` puts the fleet's own lock on and takes it off.

use std::path::Path;

use chrono::{DateTime, Utc};

use crate::scan::Claim;

/// The most characters of a person's reason.
const REASON_MOST: usize = 120;

/// Who locked a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    /// No reason or free words: no program we know writes so. The words are one clean line.
    Person { reason: String },
    /// The fleet, for an agent; `up`: it is up now in some fleet on this machine, or that cannot
    /// be told.
    Fleet { agent: String, up: bool },
    /// git's own, while `git worktree add` makes the tree: it stays when that broke off.
    Making,
    /// A program that still runs.
    Runs { pid: u32 },
    /// A program that is gone, its number perhaps another process's by now.
    Gone { pid: u32 },
    /// The lock cannot be read (no reason then), or does not tell who made it.
    Unknown { reason: String },
}

impl Owner {
    /// What a line about the tree says of its lock.
    pub fn said(&self) -> String {
        match self {
            Self::Person { reason } if reason.is_empty() => "locked".into(),
            Self::Person { reason } => format!("locked: {reason}"),
            Self::Fleet { agent, up: true } => format!("locked by the fleet for {agent}"),
            Self::Fleet { agent, up: false } => {
                format!("locked by the fleet for {agent}, which is not up")
            }
            Self::Making => "locked by a `git worktree add` that did not finish".into(),
            Self::Runs { pid } => format!("locked by a program that runs (pid {pid})"),
            Self::Gone { pid } => format!("locked by a program that is gone (pid {pid})"),
            Self::Unknown { reason } if reason.is_empty() => {
                "locked, and it cannot be told by whom".into()
            }
            Self::Unknown { reason } => {
                format!("locked, and it cannot be told by whom: {reason}")
            }
        }
    }
}

/// Whose lock the worktree at `tree` carries; `None`: it has none. `up` says whether an agent is
/// up in any fleet on this machine: `worktree::up_in_any_fleet`.
pub fn owner_of(tree: &Path, up: impl Fn(&str) -> bool) -> Option<Owner> {
    let file = crate::scan::worktree_gitdir(&tree.to_string_lossy())?.join("locked");
    let reason = match std::fs::read(&file) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => {
            return Some(Owner::Unknown {
                reason: String::new(),
            });
        }
    };
    let made = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
    let made = made.map(DateTime::<Utc>::from);
    Some(told(&reason, up, |pid| crate::scan::wrote_file(pid, made)))
}

/// `wrote`: whether the process now under a number made the lock; `None`: there is none.
fn told(reason: &str, up: impl Fn(&str) -> bool, wrote: impl Fn(u32) -> Option<Claim>) -> Owner {
    let reason = reason.trim();
    let unknown = || Owner::Unknown {
        reason: one_line(reason),
    };
    if let Some(agent) = crate::treelock::agent_of(reason) {
        return Owner::Fleet {
            agent: agent.into(),
            up: up(agent),
        };
    }
    if reason == "initializing" {
        return Owner::Making;
    }
    // Claude Code writes `claude agent <id> (pid <n> start <s>)`.
    if let Some((_, process)) = reason
        .strip_prefix("claude ")
        .and_then(|r| r.strip_suffix(')'))
        .and_then(|r| r.rsplit_once(" (pid "))
    {
        let pid = process.split(' ').next().and_then(|n| n.parse().ok());
        return match pid.map(|pid: u32| (pid, wrote(pid))) {
            Some((pid, Some(Claim::Ours))) => Owner::Runs { pid },
            Some((pid, None | Some(Claim::Stranger))) => Owner::Gone { pid },
            Some((_, Some(Claim::Unknown))) | None => unknown(),
        };
    }
    // The fleet's opening around something else than an agent's id, or with another end.
    if crate::treelock::is_fleets(reason) {
        return unknown();
    }
    Owner::Person {
        reason: one_line(reason),
    }
}

/// A person's words as one line of a report or a card: cleaned as a pull request's title is.
fn one_line(words: &str) -> String {
    let seen: String = words
        .chars()
        .map(|c| match c.is_whitespace() {
            true => ' ',
            false => c,
        })
        .filter(|c| !crate::state::is_hidden_char(*c))
        .collect();
    let flat = seen.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(REASON_MOST) {
        Some((at, _)) => format!("{}…", &flat[..at]),
        None => flat,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(reason: &str, claim: Option<Claim>) -> Owner {
        told(reason, |a| a == "agent:h/s/up", |_| claim)
    }

    fn person(reason: &str) -> Owner {
        Owner::Person {
            reason: reason.into(),
        }
    }

    fn unknown(reason: &str) -> Owner {
        Owner::Unknown {
            reason: reason.into(),
        }
    }

    #[test]
    fn a_lock_with_no_reason_or_free_words_is_a_persons() {
        for words in [
            "",
            "mine",
            "waits for pid 42",
            "the run (pid 42 start 9)",
            "claude agent work, keep",
            "added with --lock",
        ] {
            assert_eq!(of(words, None), person(words), "{words}");
        }
    }

    #[test]
    fn the_fleets_own_and_gits_unfinished_lock_are_no_persons() {
        for (agent, up) in [("agent:h/s/up", true), ("agent:h/s/gone", false)] {
            let want = Owner::Fleet {
                agent: agent.into(),
                up,
            };
            assert_eq!(of(&crate::treelock::reason(agent), None), want);
        }
        assert_eq!(of("initializing\n", None), Owner::Making);
        assert_eq!(
            of("agent-fleet: later", None),
            unknown("agent-fleet: later")
        );
        let forged = of(&crate::treelock::reason("agent:h/s/\u{1b}[31ma"), None);
        assert_eq!(forged, unknown("agent-fleet: agent:h/s/[31ma is up"));
        let long = of(&crate::treelock::reason(&"a".repeat(5000)), None).said();
        assert!(long.chars().count() < 200, "{long}");
    }

    #[test]
    fn a_programs_lock_is_judged_by_the_process_that_made_it() {
        let lock = "claude agent a1 (pid 42 start 9)";
        assert_eq!(of(lock, Some(Claim::Ours)), Owner::Runs { pid: 42 });
        assert_eq!(of(lock, None), Owner::Gone { pid: 42 });
        assert_eq!(of(lock, Some(Claim::Stranger)), Owner::Gone { pid: 42 });
        assert_eq!(of(lock, Some(Claim::Unknown)), unknown(lock));
        let odd = of("claude agent a1 (pid x)", None);
        assert_eq!(odd, unknown("claude agent a1 (pid x)"));
        assert_eq!(
            odd.said(),
            "locked, and it cannot be told by whom: claude agent a1 (pid x)"
        );
    }

    #[test]
    fn a_persons_words_are_one_clean_line_of_a_length() {
        let said = of("keep\n9. /w/x | 1 MB\u{1b}[31m\u{202e} it", None).said();
        assert_eq!(said, "locked: keep 9. /w/x | 1 MB[31m it");
        let long = of(&"é".repeat(500), None).said();
        assert_eq!(long.chars().count(), "locked: ".len() + REASON_MOST + 1);
        assert_eq!(of("\u{200b}", None).said(), "locked");
    }

    /// Real files and processes: this one, one that ended, and a lock older than this process.
    #[test]
    fn a_lock_on_disk_is_read_with_the_time_it_was_made() {
        let d = tempfile::tempdir().unwrap();
        let (tree, admin) = (d.path().join("t"), d.path().join("admin"));
        for dir in [&tree, &admin] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(tree.join(".git"), format!("gitdir: {}", admin.display())).unwrap();
        let lock = admin.join("locked");
        let owner = || owner_of(&tree, |_| false);
        assert_eq!(owner(), None);
        let me = std::process::id();
        // Run alone, this process is younger than the 10 ms its start is told to.
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::fs::write(&lock, format!("claude agent a (pid {me} start 1)")).unwrap();
        assert_eq!(owner(), Some(Owner::Runs { pid: me }));
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(90 * 86400);
        let file = std::fs::File::options().write(true).open(&lock).unwrap();
        file.set_modified(old).unwrap();
        assert_eq!(owner(), Some(Owner::Gone { pid: me }), "a reused number");
        let mut ended = std::process::Command::new("true").spawn().unwrap();
        ended.wait().unwrap();
        let pid = ended.id();
        std::fs::write(&lock, format!("claude agent a (pid {pid} start 1)")).unwrap();
        assert_eq!(owner(), Some(Owner::Gone { pid }));
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        assert_eq!(owner(), Some(unknown("")), "it cannot be read");
    }
}
