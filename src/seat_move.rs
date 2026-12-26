//! What the running host does next with a coordinator's move (#2227). `coordinator move` writes
//! the first state after the person's yes; every later one is the host's, so a move that was
//! cut off ends as one that was not. Pure: the host reads the facts and does the step
//! (`host/seat_move.rs`).

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::seat::At;

/// What the command leaves for the host, beside the seat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Notes {
    pub attempt: String,
    /// The old coordinator's pane. It is closed before the old one counts as ended: the
    /// multiplexer would resume what it finds in a pane.
    pub pane: Option<String>,
    /// The chat's model: T3 Code starts no chat without one.
    pub model: String,
    /// T3 Code's server as it was checked at the yes: process id and start.
    #[serde(default)]
    pub server: Option<(u32, Option<chrono::DateTime<chrono::Utc>>)>,
}

const NOTES: &str = "coordinator-move.json";
const LOG: &str = "coordinator-move.log";

pub(crate) fn note(data_dir: &Path, notes: &Notes) -> Result<()> {
    let path = data_dir.join(NOTES);
    std::fs::write(&path, serde_json::to_vec(notes)?)
        .with_context(|| format!("write {}", path.display()))
}

pub(crate) fn noted(data_dir: &Path) -> Option<Notes> {
    let text = std::fs::read_to_string(data_dir.join(NOTES)).ok()?;
    serde_json::from_str(&text).ok()
}

/// In the line that says the host gave up on a step: a command that watches stops there.
pub(crate) const GAVE_UP: &str = "no further try";

/// A line of what the host did, for the person who waits at the command and for later.
pub(crate) fn say(data_dir: &Path, line: &str) {
    use std::io::Write;
    eprintln!("agent-fleet host: coordinator move: {line}");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data_dir.join(LOG));
    let done = file.and_then(|mut f| writeln!(f, "{line}"));
    if let Err(e) = done {
        eprintln!("agent-fleet host: coordinator move: {LOG}: {e}");
    }
}

pub(crate) fn said(data_dir: &Path) -> String {
    std::fs::read_to_string(data_dir.join(LOG)).unwrap_or_default()
}

/// How long the old coordinator may take to come to rest before the move is given up.
pub(crate) const REST_LIMIT: Duration = Duration::from_secs(30 * 60);
/// How long the new chat may take to claim the role.
pub(crate) const CLAIM_LIMIT: Duration = Duration::from_secs(10 * 60);

/// The old coordinator, as the multiplexer says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Old {
    Resting,
    Working,
    Gone,
    /// The multiplexer did not say.
    Unknown,
}

#[derive(Clone, Debug)]
pub(crate) struct Facts {
    /// Whether this host can do the rest: its T3 Code answers, and `t3` is there.
    pub ready: Result<(), String>,
    pub old: Old,
    /// The thread that claimed this attempt and that the host itself has listed.
    pub claimed: Option<String>,
    /// A coordinator runs in the multiplexer.
    pub home_up: bool,
    /// Since the seat was last written.
    pub age: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Wait,
    /// Back to `home`; the old coordinator was not touched.
    Abort(String),
    EndOld,
    OldEnded,
    StartChat,
    Seated(String),
    Return(String),
    StartHome,
    /// The coordinator holds the role at home again, or never left: the file goes.
    Done,
}

pub(crate) fn due(at: &At, facts: &Facts) -> Step {
    match at {
        At::Home => Step::Done,
        At::Agreed(_) => match (&facts.old, &facts.ready) {
            (Old::Gone, _) => Step::OldEnded,
            (_, Err(why)) => Step::Abort(why.clone()),
            (Old::Resting, Ok(())) => Step::EndOld,
            _ if facts.age > REST_LIMIT => Step::Abort("the coordinator never came to rest".into()),
            _ => Step::Wait,
        },
        At::OldEnded(_) => match &facts.ready {
            Ok(()) => Step::StartChat,
            Err(why) => Step::Return(why.clone()),
        },
        At::Starting { .. } => match &facts.claimed {
            Some(thread) => Step::Seated(thread.clone()),
            None if facts.age > CLAIM_LIMIT => {
                Step::Return("the new chat did not claim the role in time".into())
            }
            None => Step::Wait,
        },
        At::Seated { .. } => Step::Wait,
        At::Returning { .. } if facts.home_up => Step::Done,
        At::Returning { .. } => Step::StartHome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seat::Place;

    fn place() -> Place {
        Place {
            session: "s".into(),
            program: "claude".into(),
            url: "http://127.0.0.1:1".into(),
            token_file: "t".into(),
        }
    }

    fn facts() -> Facts {
        Facts {
            ready: Ok(()),
            old: Old::Resting,
            claimed: None,
            home_up: false,
            age: Duration::ZERO,
        }
    }

    #[test]
    fn a_host_that_starts_in_any_state_knows_what_is_due() {
        let agreed = At::Agreed(place());
        let old_ended = At::OldEnded(place());
        let starting = At::Starting {
            place: place(),
            word: "w".into(),
        };
        let seated = At::Seated {
            place: place(),
            thread: "t".into(),
        };
        let returning = At::Returning {
            place: place(),
            thread: None,
        };
        let with = |f: fn(&mut Facts)| {
            let mut facts = facts();
            f(&mut facts);
            facts
        };
        let down = || with(|f| f.ready = Err("no T3 Code".into()));
        for (at, facts, step) in [
            (At::Home, facts(), Step::Done),
            (agreed.clone(), facts(), Step::EndOld),
            (agreed.clone(), down(), Step::Abort("no T3 Code".into())),
            (agreed.clone(), with(|f| f.old = Old::Working), Step::Wait),
            (agreed.clone(), with(|f| f.old = Old::Unknown), Step::Wait),
            // Already ended counts as `old_ended`, whatever else is wrong.
            (agreed.clone(), with(|f| f.old = Old::Gone), Step::OldEnded),
            (
                agreed,
                with(|f| {
                    f.old = Old::Working;
                    f.age = REST_LIMIT + Duration::from_secs(1);
                }),
                Step::Abort("the coordinator never came to rest".into()),
            ),
            (old_ended.clone(), facts(), Step::StartChat),
            (old_ended, down(), Step::Return("no T3 Code".into())),
            (starting.clone(), facts(), Step::Wait),
            (
                starting.clone(),
                with(|f| f.claimed = Some("t".into())),
                Step::Seated("t".into()),
            ),
            (
                starting,
                with(|f| f.age = CLAIM_LIMIT + Duration::from_secs(1)),
                Step::Return("the new chat did not claim the role in time".into()),
            ),
            (seated, down(), Step::Wait),
            (returning.clone(), facts(), Step::StartHome),
            (returning.clone(), down(), Step::StartHome),
            (returning, with(|f| f.home_up = true), Step::Done),
        ] {
            assert_eq!(due(&at, &facts), step, "{at:?} {facts:?}");
        }
    }
}
