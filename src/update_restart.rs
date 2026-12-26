//! #1968: which agents behind their program's installed version the host would restart, and why
//! not the others. A dry line for now: it is said in the host's log and in `doctor`, and nothing
//! is restarted. What `restart` itself refuses is asked of `restart` (`host/behind_restart.rs`).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;

use chrono::{DateTime, Duration, Utc};

use crate::doctor::Finding;
use crate::event::AgentState;

/// This host's lines, by agent id.
pub const FILE: &str = "restart-dry.json";
/// How long an agent has been idle, and its pane untyped, before it may be restarted. A resume
/// reads the whole conversation again, and by then it has left the prompt cache anyway.
const IDLE: Duration = Duration::hours(1);
/// How long a version has been installed, so that a broken release takes nobody at once.
const SETTLED: Duration = Duration::hours(4);
/// A file older than this is a host's that no longer looks.
const FRESH: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// What is read of one agent that is behind. `None`: cannot be told, which is no restart.
pub struct Facts {
    pub state: AgentState,
    /// Since when it is in `state`.
    pub since: DateTime<Utc>,
    /// When the installed version's link last changed.
    pub installed: Option<SystemTime>,
    /// When its pane's terminal was last read: a person typing, or the fleet.
    pub typed: Option<SystemTime>,
}

/// Why it waits; `None`: nothing of its own holds it back.
pub fn waits(f: &Facts, now: DateTime<Utc>) -> Option<&'static str> {
    let Some(installed) = f.installed else {
        return Some("when the installed version came cannot be told");
    };
    if now - DateTime::<Utc>::from(installed) < SETTLED {
        return Some("the installed version is under 4 h old");
    }
    if !matches!(f.state, AgentState::Idle | AgentState::Done) {
        return Some("its turn is not over");
    }
    if now - f.since < IDLE {
        return Some("idle under an hour");
    }
    let Some(typed) = f.typed else {
        return Some("when its pane was last typed into cannot be told");
    };
    if now - DateTime::<Utc>::from(typed) < IDLE {
        return Some("its pane was typed into within the hour");
    }
    None
}

/// The lines a host last wrote in `dir`; none from one that stopped looking.
pub fn read(dir: &Path) -> BTreeMap<String, String> {
    let file = dir.join(FILE);
    let fresh = std::fs::metadata(&file)
        .and_then(|m| m.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < FRESH));
    fresh
        .then(|| std::fs::read(file).ok())
        .flatten()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Puts each line on its agent's `behind` finding.
pub fn say(findings: &mut [Finding], lines: &BTreeMap<String, String>) {
    for f in findings.iter_mut().filter(|f| f.kind == "behind") {
        if let Some(line) = lines.get(&f.subject) {
            f.detail = format!("{}; {line}", f.detail);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_waits_for_each_reason_and_an_unknown_time_is_one() {
        let now = DateTime::<Utc>::UNIX_EPOCH + Duration::days(100);
        let ago = |h| now - Duration::hours(h);
        let at = |h| Some(SystemTime::from(ago(h)));
        let ok = || Facts {
            state: AgentState::Idle,
            since: ago(2),
            installed: at(5),
            typed: at(2),
        };
        assert_eq!(waits(&ok(), now), None);
        let done = Facts {
            state: AgentState::Done,
            ..ok()
        };
        assert_eq!(waits(&done, now), None);
        for (f, why) in [
            (
                Facts {
                    installed: None,
                    ..ok()
                },
                "installed version came",
            ),
            (
                Facts {
                    installed: at(3),
                    ..ok()
                },
                "under 4 h",
            ),
            (
                Facts {
                    state: AgentState::Working,
                    ..ok()
                },
                "turn is not over",
            ),
            (
                Facts {
                    state: AgentState::Blocked,
                    ..ok()
                },
                "turn is not over",
            ),
            (
                Facts {
                    since: ago(0),
                    ..ok()
                },
                "idle under",
            ),
            (
                Facts {
                    typed: None,
                    ..ok()
                },
                "cannot be told",
            ),
            (
                Facts {
                    typed: at(0),
                    ..ok()
                },
                "typed into within",
            ),
        ] {
            assert!(waits(&f, now).is_some_and(|w| w.contains(why)), "{why}");
        }
    }
}
