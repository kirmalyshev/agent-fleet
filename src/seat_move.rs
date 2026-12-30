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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// The old coordinator was asked to `/exit`: from here its end counts, however late.
    #[serde(default)]
    pub asked: bool,
    /// What tells the old coordinator's session apart, taken before its `/exit` (#2409):
    /// `None` where its program keeps no records, and the pane is the whole proof.
    #[serde(default)]
    pub old: Option<crate::ended::Held>,
    /// A pane on the way back whose start is not yet seen to have left one coordinator or none.
    #[serde(default)]
    pub home_pane: Option<String>,
    /// The multiplexer's server each pane was noted under: it gives pane numbers out again.
    #[serde(default)]
    pub pane_server: Option<crate::mux::ServerId>,
    #[serde(default)]
    pub home_server: Option<crate::mux::ServerId>,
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

/// Changes the notes of the move `attempt`.
pub(crate) fn update(
    data_dir: &Path,
    attempt: &str,
    change: impl FnOnce(&mut Notes),
) -> Result<()> {
    let mut notes = noted(data_dir)
        .filter(|n| n.attempt == attempt)
        .unwrap_or_else(|| Notes {
            attempt: attempt.to_string(),
            ..Notes::default()
        });
    change(&mut notes);
    note(data_dir, &notes)
}

/// In the line that says the host gave up on a step: a command that watches stops there.
pub(crate) const GAVE_UP: &str = "no further try";

/// In the line that says a move ended and left no coordinator anywhere: the seat reads as at
/// home all the same, so a command that watches is told by this.
pub(crate) const NO_COORDINATOR: &str = "no coordinator is left";

pub(crate) use crate::ended::unproved::LOOK_FIRST;

/// A line of what the host did, for the person who waits at the command and for later.
pub(crate) fn say(data_dir: &Path, line: &str) {
    eprintln!("agent-fleet host: coordinator move: {line}");
    log(data_dir, line);
}

/// [`say`] for a command, which prints its own words.
pub(crate) fn log(data_dir: &Path, line: &str) {
    use std::io::Write;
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

/// The line of the log that says a person called the coordinator back to herdr.
pub(crate) const CALLED_BACK: &str = "the coordinator is called back to herdr";

/// How long the old coordinator may take to come to rest before the move is given up.
pub(crate) const REST_LIMIT: Duration = Duration::from_secs(30 * 60);
/// How long the new chat may take to claim the role.
pub(crate) const CLAIM_LIMIT: Duration = Duration::from_secs(30 * 60);

/// Said where T3 Code has the new chat and has begun no turn of it: slow, not refused. Whoever
/// waits goes on, until [`CLAIM_LIMIT`].
pub(crate) const NOT_BEGUN: &str = "the new chat has not begun its first turn yet: waiting for \
    it, up to 30 minutes from its start; after that the coordinator goes back to herdr. To take \
    it back now, in another terminal: agent-fleet coordinator move --to herdr";

/// What a refused move and `setup` end with, where an earlier coordinator may still run.
pub(crate) fn take_off() -> String {
    format!(
        "If you are sure that it has ended and this still says it may run, take its record off \
         yourself, in your own terminal: {}",
        crate::ended::unproved::FORGET
    )
}

/// Why the coordinator that sits is not moved: `what` of an earlier one may still run.
pub(crate) fn not_moved(what: &str) -> String {
    format!(
        "the coordinator is not moved: {what}. The coordinator that sits now stays at work: start \
         no other. Once the earlier one has ended, try the move again. {}",
        take_off()
    )
}

const NOT_CLAIMED: &str = "the new chat did not claim the role within 30 minutes, so the \
    coordinator goes back to herdr";

/// What became of the `/exit` the old coordinator was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Leaving {
    NotAsked,
    /// Asked, and not proved to stay: it may leave late.
    Asked,
    /// Its exit dialog is open, or it has long been back at its prompt: it stays.
    Stays,
}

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
    pub leaving: Leaving,
    /// Why `/exit` must not be typed now, where the old one is at rest.
    pub hold: Option<String>,
    /// The thread that claimed this attempt and that the host itself has listed.
    pub claimed: Option<String>,
    /// A coordinator runs in the multiplexer.
    pub home_up: bool,
    /// None has, for long enough to believe it.
    pub home_gone: bool,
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
            _ if facts.leaving == Leaving::Stays => {
                Step::Abort("the coordinator did not leave after /exit: it is still there".into())
            }
            _ if facts.leaving == Leaving::Asked => Step::Wait,
            (_, Err(why)) => Step::Abort(why.clone()),
            (Old::Resting, Ok(())) => match &facts.hold {
                None => Step::EndOld,
                Some(why) if facts.age > REST_LIMIT => Step::Abort(why.clone()),
                Some(_) => Step::Wait,
            },
            _ if facts.age > REST_LIMIT => Step::Abort("the coordinator never came to rest".into()),
            _ => Step::Wait,
        },
        At::OldEnded(_) => match &facts.ready {
            Ok(()) => Step::StartChat,
            Err(why) => Step::Return(why.clone()),
        },
        At::Starting { .. } => match &facts.claimed {
            Some(thread) => Step::Seated(thread.clone()),
            None if facts.age > CLAIM_LIMIT => Step::Return(NOT_CLAIMED.into()),
            None => Step::Wait,
        },
        At::Seated { .. } => Step::Wait,
        At::Returning { .. } if facts.home_up => Step::Done,
        At::Returning { .. } if facts.home_gone => Step::StartHome,
        At::Returning { .. } => Step::Wait,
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
            leaving: Leaving::NotAsked,
            hold: None,
            claimed: None,
            home_up: false,
            home_gone: true,
            age: Duration::ZERO,
        }
    }

    #[test]
    fn the_wait_for_a_first_turn_says_its_real_limit() {
        let minutes = format!("up to {} minutes", CLAIM_LIMIT.as_secs() / 60);
        assert!(NOT_BEGUN.contains(&minutes), "{NOT_BEGUN}");
    }

    #[test]
    fn a_host_that_starts_in_any_state_knows_what_is_due() {
        let agreed = At::Agreed(place());
        let agreed_asked = At::Agreed(place());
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
            // A draft in the box: waited for, and after the limit the move is given up.
            (
                agreed.clone(),
                with(|f| f.hold = Some("a draft".into())),
                Step::Wait,
            ),
            (
                agreed.clone(),
                with(|f| {
                    f.hold = Some("a draft".into());
                    f.age = REST_LIMIT + Duration::from_secs(1);
                }),
                Step::Abort("a draft".into()),
            ),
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
            // Asked to leave: watched, past every limit, until it is gone or proved to stay.
            (
                agreed_asked.clone(),
                with(|f| {
                    f.leaving = Leaving::Asked;
                    f.age = REST_LIMIT + Duration::from_secs(1);
                }),
                Step::Wait,
            ),
            (
                agreed_asked.clone(),
                with(|f| {
                    f.leaving = Leaving::Asked;
                    f.old = Old::Gone;
                }),
                Step::OldEnded,
            ),
            (
                agreed_asked,
                with(|f| f.leaving = Leaving::Stays),
                Step::Abort("the coordinator did not leave after /exit: it is still there".into()),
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
                Step::Return(NOT_CLAIMED.into()),
            ),
            (seated, down(), Step::Wait),
            (returning.clone(), facts(), Step::StartHome),
            (returning.clone(), down(), Step::StartHome),
            // One look that lists nobody starts nobody.
            (returning.clone(), with(|f| f.home_gone = false), Step::Wait),
            (returning, with(|f| f.home_up = true), Step::Done),
        ] {
            assert_eq!(due(&at, &facts), step, "{at:?} {facts:?}");
        }
    }
}
