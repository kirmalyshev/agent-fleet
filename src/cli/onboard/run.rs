//! `setup`'s record of its run, of the person's yes and of the settings files it wrote, in
//! `setup-record.json` of the data dir (#2165). A file of its own: an older binary that saves
//! `setup.json` drops what it does not know. The run is a state machine
//! (docs/STATE-MACHINES.md) that says only how far this run came: each run looks again.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use blake2::{Blake2s256, Digest};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::lock;

use super::shift::{self, At, Consent, Shift};

/// What a person can say yes to (`setup --agreed`). The program knows it only from whoever passes
/// the flag: it cannot prove that a person said it.
#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum)]
pub(crate) enum Agreed {
    /// The fleet's agents work without a question before each step.
    WorkWithoutAsking,
    /// The hub, the host and tmux's server are services that start with the computer.
    Services,
    /// The move into services goes on although a service cannot read a repository.
    Unreadable,
    /// The test at the end: one small task, on the person's plan.
    TestTask,
    /// The coordinator is a chat in T3 Code (#2227).
    #[value(name = "coordinator-in-t3code")]
    CoordinatorInT3Code,
    /// The coordinator stays in herdr: a no to the chat, written down so it is not asked again.
    CoordinatorInHerdr,
}

impl Agreed {
    pub(super) fn word(self) -> &'static str {
        match self {
            Agreed::WorkWithoutAsking => "work-without-asking",
            Agreed::Services => "services",
            Agreed::Unreadable => "unreadable",
            Agreed::TestTask => "test-task",
            Agreed::CoordinatorInT3Code => "coordinator-in-t3code",
            Agreed::CoordinatorInHerdr => "coordinator-in-herdr",
        }
    }
}

/// How far a run has come.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Step {
    #[default]
    Looking,
    Agreed,
    HubUp,
    HostUp,
    Connected,
    CoordinatorUp,
    /// The test task of #2151 1c writes this and the next.
    Testing,
    Proven,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum State {
    At {
        step: Step,
    },
    /// Stopped on the way to `step` at something only a person can do.
    NeedsPerson {
        step: Step,
        reason: String,
    },
    Failed {
        step: Step,
        reason: String,
    },
}

/// One run. A new one is a new attempt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Run {
    pub attempt: u32,
    #[serde(flatten)]
    pub state: State,
}

impl Default for Run {
    fn default() -> Self {
        Run {
            attempt: 0,
            state: State::At {
                step: Step::Looking,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Event {
    Start {
        attempt: u32,
    },
    Reached {
        attempt: u32,
        step: Step,
    },
    NeedsPerson {
        attempt: u32,
        step: Step,
        reason: String,
    },
    Failed {
        attempt: u32,
        step: Step,
        reason: String,
    },
}

/// The transition table: a pair it does not list is refused. No I/O, no clock.
fn next(run: &Run, event: &Event) -> Option<Run> {
    use Step as S;
    let moved = |state| {
        Some(Run {
            attempt: run.attempt,
            state,
        })
    };
    let attempt = match event {
        // A new attempt may start from any state, a run that was cut off included.
        Event::Start { attempt } => {
            return (*attempt > run.attempt).then_some(Run {
                attempt: *attempt,
                ..Run::default()
            });
        }
        Event::Reached { attempt, .. }
        | Event::NeedsPerson { attempt, .. }
        | Event::Failed { attempt, .. } => *attempt,
    };
    if attempt != run.attempt {
        return None;
    }
    let State::At { step: at } = run.state else {
        return None;
    };
    match (at, event) {
        // A finished run does not fail afterwards: a later fault is the next attempt's.
        (S::Proven, _) => None,
        (_, Event::NeedsPerson { step, reason, .. }) => moved(State::NeedsPerson {
            step: *step,
            reason: reason.clone(),
        }),
        (_, Event::Failed { step, reason, .. }) => moved(State::Failed {
            step: *step,
            reason: reason.clone(),
        }),
        (_, Event::Reached { step, .. }) => matches!(
            (at, *step),
            (S::Looking, S::Agreed)
                | (S::Agreed, S::HubUp)
                | (S::HubUp, S::HostUp)
                | (S::HostUp, S::Connected)
                | (S::Connected, S::CoordinatorUp)
                | (S::CoordinatorUp, S::Testing)
                | (S::Testing, S::Proven)
        )
        .then_some(Run {
            attempt,
            state: State::At { step: *step },
        }),
        (_, Event::Start { .. }) => None,
    }
}

/// A yes, as it was first given.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Yes {
    /// An [`Agreed`] word; a later binary's word is kept as it is.
    pub what: String,
    pub at: DateTime<Utc>,
    pub version: String,
}

/// A settings file `setup` wrote, and its checksum as it left it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Wrote {
    pub file: PathBuf,
    pub blake2s: String,
}

impl Wrote {
    pub(super) fn of(file: &Path) -> Result<Self> {
        let blake2s = sum(file).with_context(|| format!("read {}", file.display()))?;
        Ok(Wrote {
            file: file.to_path_buf(),
            blake2s,
        })
    }

    /// Whether the file is as `setup` left it.
    pub(super) fn unchanged(&self) -> bool {
        sum(&self.file).is_some_and(|s| s == self.blake2s)
    }
}

/// The services `setup` made (#1901).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Services {
    #[serde(default)]
    pub units: Vec<Wrote>,
    /// The `PATH` written into them.
    #[serde(default)]
    pub path: String,
    /// `setup` turned on that the user's services start with the computer.
    #[serde(default)]
    pub linger: bool,
}

/// The test that passed: its task, when, and by which version.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Proof {
    pub task: String,
    pub at: DateTime<Utc>,
    pub version: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Record {
    #[serde(default)]
    pub run: Run,
    #[serde(default)]
    pub yes: Vec<Yes>,
    #[serde(default)]
    pub settings: Vec<Wrote>,
    /// The skill files `setup` wrote into the person's own folders (#2192).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<Wrote>,
    #[serde(default)]
    pub services: Services,
    /// Where the move between panes and services stands; [`shift::unrecorded`] without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift: Option<Shift>,
    /// The person's yes to the move on its way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent: Option<Consent>,
    /// The test of the fleet that passed (#2151 1c).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<Proof>,
    /// `setup` has moved the coordinator into its chat, or tried to: it does so once (#2227).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chat_tried: bool,
    /// A new fleet was begun, and no run has yet ended well to say what is said once (#2823).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub first_end_due: bool,
    /// What a later binary added: kept through a save.
    #[serde(flatten)]
    rest: serde_json::Map<String, serde_json::Value>,
}

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("setup-record.json")
}

/// Whether `setup` has ever run on this instance.
pub(super) fn recorded(data_dir: &Path) -> std::io::Result<bool> {
    file(data_dir).try_exists()
}

impl Record {
    /// A file that cannot be read is an error: never taken as empty.
    pub(crate) fn load(data_dir: &Path) -> Result<Self> {
        let p = file(data_dir);
        let unread = || {
            format!(
                "setup's record {} cannot be read; it was left as it is",
                p.display()
            )
        };
        match std::fs::read(&p) {
            Ok(b) => serde_json::from_slice(&b).with_context(unread),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(unread),
        }
    }

    /// Reads the record again under its lock, changes it and writes it, so that of two runs at
    /// once neither writes over what the other wrote.
    fn change<T>(data_dir: &Path, with: impl FnOnce(&mut Self) -> T) -> Result<T> {
        let _held = lock::lock_blocking_read_only_too(&data_dir.join("setup-record.lock"))?;
        let mut record = Self::load(data_dir)?;
        let out = with(&mut record);
        let p = file(data_dir);
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&record)?)
            .with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, &p).with_context(|| format!("replace {}", p.display()))?;
        Ok(out)
    }

    /// Asks the table; a refused move changes nothing.
    fn apply(&mut self, event: &Event) -> bool {
        let Some(run) = next(&self.run, event) else {
            return false;
        };
        self.run = run;
        true
    }
}

impl Record {
    fn shift_now(&self) -> Shift {
        // tmux's unit alone is what `--remove` leaves beside a fleet's windows: no services.
        let has = self.services.units.iter().any(|w| {
            let file = w.file.to_string_lossy();
            file.ends_with("-hub.service") || file.ends_with("-host.service")
        });
        match self.shift {
            // A release that does not know `shift` took the services away and left it: without
            // a unit of theirs on record there are none.
            Some(left) if left.at == At::Services && !has => Shift {
                at: At::Panes,
                ..left
            },
            Some(shift) => shift,
            None => shift::unrecorded(has),
        }
    }
}

/// Where the move stands.
pub(super) fn stands(data_dir: &Path) -> Result<At> {
    Ok(Record::load(data_dir)?.shift_now().at)
}

/// The lock of the move, held by one `setup` from its first write to its last.
pub(super) fn move_lock(data_dir: &Path) -> Result<lock::Held> {
    let file = data_dir.join("setup-move.lock");
    let Some(held) = lock::try_lock(&file)? else {
        let who = std::fs::read_to_string(&file).unwrap_or_default();
        anyhow::bail!(
            "another `agent-fleet setup` (process {}) is at work on this fleet: wait for it",
            who.trim()
        );
    };
    std::fs::write(&file, std::process::id().to_string())
        .with_context(|| format!("write {}", file.display()))?;
    Ok(held)
}

/// Takes the move over for this run: its attempt, which every write of it names.
pub(super) fn take_over(data_dir: &Path) -> Result<u32> {
    Record::change(data_dir, |r| {
        let now = r.shift_now();
        let attempt = now.attempt.saturating_add(1);
        r.shift = shift::next(now, shift::Event::Start { attempt });
        attempt
    })
}

/// Writes down the state whose work starts now; refused where the table does not list it.
pub(super) fn enter(data_dir: &Path, attempt: u32, at: At) -> Result<()> {
    Record::change(data_dir, |r| {
        let now = r.shift_now();
        let next = shift::next(now, shift::Event::Enter { attempt, at });
        r.shift = next.or(r.shift);
        // A yes is for one move: at rest the next one is asked anew.
        if next.is_some() && matches!(at, At::Panes | At::Services) {
            r.consent = None;
        }
        next.map(drop).with_context(|| {
            format!(
                "the move stands at {:?} and takes no step to {at:?}",
                now.at
            )
        })
    })?
}

/// Ends a removal: nothing of a move is left on record.
pub(super) fn forget_shift(data_dir: &Path) -> Result<()> {
    Record::change(data_dir, |r| {
        r.shift = None;
        r.consent = None;
    })
}

pub(super) fn consent(data_dir: &Path) -> Result<Option<Consent>> {
    Ok(Record::load(data_dir)?.consent)
}

pub(super) fn say_yes(data_dir: &Path, mut consent: Consent) -> Result<()> {
    Record::change(data_dir, |r| {
        // A new yes to a move on its way keeps what the move already did.
        consent.lingered |= r.consent.as_ref().is_some_and(|said| said.lingered);
        r.consent = Some(consent)
    })
}

/// Marks the move on its way as the one that turns lingering on.
pub(super) fn note_lingered(data_dir: &Path) -> Result<()> {
    Record::change(data_dir, |r| {
        if let Some(consent) = &mut r.consent {
            consent.lingered = true;
        }
    })
}

pub(super) fn services(data_dir: &Path) -> Result<Services> {
    Ok(Record::load(data_dir)?.services)
}

pub(super) fn change_services(data_dir: &Path, with: impl FnOnce(&mut Services)) -> Result<()> {
    Record::change(data_dir, |r| with(&mut r.services))
}

/// Whether the person said yes to `what` in a run before.
pub(super) fn said_yes(data_dir: &Path, what: Agreed) -> Result<bool> {
    Ok(Record::load(data_dir)?
        .yes
        .iter()
        .any(|y| y.what == what.word()))
}

/// Whether the move into the chat is still to be done: the person said yes to it, no `setup`
/// has tried it yet, and they did not say no.
pub(super) fn chat_to_do(data_dir: &Path) -> Result<bool> {
    let record = Record::load(data_dir)?;
    let said = |what: Agreed| record.yes.iter().any(|y| y.what == what.word());
    Ok(
        !record.chat_tried
            && said(Agreed::CoordinatorInT3Code)
            && !said(Agreed::CoordinatorInHerdr),
    )
}

pub(super) fn note_chat_tried(data_dir: &Path) -> Result<()> {
    Record::change(data_dir, |r| r.chat_tried = true)
}

/// Whether a run before this one is on record. This one is, where the data dir was there.
pub(super) fn earlier(data_dir: &Path) -> Result<bool> {
    Ok(Record::load(data_dir)?.run.attempt > 1)
}

/// Whether what a new fleet is told once, at the end of its first good run, is still to be said.
pub(super) fn first_end_due(data_dir: &Path) -> Result<bool> {
    Ok(Record::load(data_dir)?.first_end_due)
}

pub(super) fn note_first_end(data_dir: &Path, due: bool) -> Result<()> {
    Record::change(data_dir, |r| r.first_end_due = due)
}

pub(super) fn proof(data_dir: &Path) -> Result<Option<Proof>> {
    Ok(Record::load(data_dir)?.proof)
}

pub(super) fn note_proof(data_dir: &Path, task: &str) -> Result<()> {
    Record::change(data_dir, |r| {
        r.proof = Some(Proof {
            task: task.into(),
            at: Utc::now(),
            version: env!("AGENT_FLEET_VERSION").into(),
        });
    })
}

fn sum(file: &Path) -> Option<String> {
    let bytes = std::fs::read(file).ok()?;
    let sum = Blake2s256::digest(bytes);
    Some(sum.iter().map(|b| format!("{b:02x}")).collect())
}

/// Writes down each yes that is not there yet, with when and which version.
pub(super) fn note_yes(data_dir: &Path, words: &[&str]) -> Result<()> {
    Record::change(data_dir, |r| {
        for &what in words {
            if !r.yes.iter().any(|y| y.what == what) {
                r.yes.push(Yes {
                    what: what.into(),
                    at: Utc::now(),
                    version: env!("AGENT_FLEET_VERSION").into(),
                });
            }
        }
    })
}

pub(super) fn skill_files(data_dir: &Path) -> Result<Vec<Wrote>> {
    Ok(Record::load(data_dir)?.skills)
}

pub(super) fn note_skill(data_dir: &Path, file: &Path) -> Result<()> {
    let blake2s = sum(file).with_context(|| format!("read {}", file.display()))?;
    Record::change(data_dir, |r| {
        r.skills.retain(|w| w.file != file);
        let file = file.to_path_buf();
        r.skills.push(Wrote { file, blake2s });
    })
}

pub(super) fn drop_skill(data_dir: &Path, file: &Path) -> Result<()> {
    Record::change(data_dir, |r| r.skills.retain(|w| w.file != file))
}

/// This process's run, as it writes it down.
pub(crate) struct Journal {
    data_dir: PathBuf,
    /// `None` until the data dir is there: none is made before `setup` changes something.
    attempt: Option<u32>,
    /// The step being worked on: what a stop names.
    pub doing: Step,
}

impl Journal {
    /// Reads the record before anything is changed, and starts the attempt where the data dir is.
    pub(crate) fn open(data_dir: &Path) -> Result<Self> {
        Record::load(data_dir)?;
        let mut journal = Journal {
            data_dir: data_dir.to_path_buf(),
            attempt: None,
            doing: Step::Looking,
        };
        journal.begin()?;
        Ok(journal)
    }

    pub(crate) fn begin(&mut self) -> Result<()> {
        if self.attempt.is_some() || !self.data_dir.is_dir() {
            return Ok(());
        }
        self.attempt = Some(Record::change(&self.data_dir, |r| {
            let attempt = r.run.attempt.saturating_add(1);
            r.apply(&Event::Start { attempt });
            attempt
        })?);
        Ok(())
    }

    /// Sends the event `make` builds for this attempt. The table refuses it once a newer run has
    /// started: that one is then the record's.
    fn send(&self, make: impl FnOnce(u32) -> Event) -> Result<()> {
        let Some(attempt) = self.attempt else {
            return Ok(());
        };
        Record::change(&self.data_dir, |r| {
            r.apply(&make(attempt));
        })
    }

    pub(crate) fn reached(&self, step: Step) -> Result<()> {
        self.send(|attempt| Event::Reached { attempt, step })
    }

    pub(crate) fn stopped(&self, person: bool, reason: &str) -> Result<()> {
        let (step, reason) = (self.doing, reason.to_string());
        self.send(|attempt| match person {
            true => Event::NeedsPerson {
                attempt,
                step,
                reason,
            },
            false => Event::Failed {
                attempt,
                step,
                reason,
            },
        })
    }

    /// Writes down each yes that is not there yet, with when and which version.
    pub(crate) fn agreed(&self, yes: &[Agreed]) -> Result<()> {
        if yes.is_empty() {
            return Ok(());
        }
        let words: Vec<&str> = yes.iter().map(|y| y.word()).collect();
        note_yes(&self.data_dir, &words)
    }

    /// The listed settings files that are still as `setup` left them.
    pub(crate) fn unchanged(&self) -> Result<Vec<PathBuf>> {
        let record = Record::load(&self.data_dir)?;
        Ok(record
            .settings
            .into_iter()
            .filter(Wrote::unchanged)
            .map(|w| w.file)
            .collect())
    }

    /// Lists each of `files`, as it is now, as written by `setup`.
    pub(crate) fn wrote(&self, files: &[PathBuf]) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        Record::change(&self.data_dir, |r| {
            for file in files {
                let Some(blake2s) = sum(file) else { continue };
                r.settings.retain(|w| w.file != *file);
                r.settings.push(Wrote {
                    file: file.clone(),
                    blake2s,
                });
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fleet set up with services from the start has no value: it stands at `Services`, so no
    /// run starts a second hub. tmux's unit left by a `--remove` is no service of the fleet's.
    #[test]
    fn a_record_with_units_and_no_state_stands_at_services() {
        for (units, at) in [
            (
                vec!["agent-fleet-hub.service", "agent-fleet-host.service"],
                At::Services,
            ),
            (vec!["agent-fleet-tmux.service"], At::Panes),
            (vec![], At::Panes),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let units: Vec<_> = units
                .iter()
                .map(|u| serde_json::json!({ "file": format!("/u/{u}"), "blake2s": "0" }))
                .collect();
            let record = serde_json::json!({ "services": { "units": units, "path": "/bin" } });
            std::fs::write(file(dir.path()), record.to_string()).unwrap();
            assert_eq!(stands(dir.path()).unwrap(), at);
        }
    }

    #[test]
    fn services_that_an_older_remove_took_away_are_no_longer_where_the_fleet_stands() {
        let dir = tempfile::tempdir().unwrap();
        let shift = serde_json::json!({ "attempt": 4, "state": "services" });
        let record = serde_json::json!({ "shift": shift, "services": { "units": [] } });
        std::fs::write(file(dir.path()), record.to_string()).unwrap();
        assert_eq!(stands(dir.path()).unwrap(), At::Panes);
        take_over(dir.path()).unwrap();
        assert_eq!(stands(dir.path()).unwrap(), At::Panes);
    }

    #[test]
    fn a_yes_is_forgotten_once_the_move_is_at_rest() {
        let d = tempfile::tempdir().unwrap();
        let attempt = take_over(d.path()).unwrap();
        say_yes(d.path(), Consent::default()).unwrap();
        enter(d.path(), attempt, At::Written).unwrap();
        assert!(consent(d.path()).unwrap().is_some());
        let back = At::GoingBack {
            why: shift::Back::Failed,
        };
        enter(d.path(), attempt, back).unwrap();
        enter(d.path(), attempt, At::Panes).unwrap();
        assert!(consent(d.path()).unwrap().is_none());
    }

    #[test]
    fn one_run_moves_at_a_time_and_an_older_one_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let held = move_lock(dir.path()).unwrap();
        let why = move_lock(dir.path()).err().unwrap().to_string();
        assert!(why.contains(&std::process::id().to_string()), "{why}");
        drop(held);
        let _held = move_lock(dir.path()).unwrap();
        let old = take_over(dir.path()).unwrap();
        let new = take_over(dir.path()).unwrap();
        assert!(enter(dir.path(), old, At::Written).is_err());
        enter(dir.path(), new, At::Removing).unwrap();
        assert_eq!(stands(dir.path()).unwrap(), At::Removing);
        forget_shift(dir.path()).unwrap();
        assert_eq!(stands(dir.path()).unwrap(), At::Panes);
    }

    /// #2151: a release before the test reads a record that holds its yes and its proof, and
    /// keeps both through a save.
    #[test]
    fn a_release_before_the_test_keeps_its_yes_and_its_proof() {
        /// The record as 0.1.3 declares it.
        #[derive(Serialize, Deserialize)]
        struct Before {
            run: Run,
            yes: Vec<Yes>,
            settings: Vec<Wrote>,
            #[serde(flatten)]
            rest: serde_json::Map<String, serde_json::Value>,
        }
        let dir = tempfile::tempdir().unwrap();
        note_yes(dir.path(), &[Agreed::TestTask.word()]).unwrap();
        note_proof(dir.path(), "01TASK").unwrap();
        let new = std::fs::read(file(dir.path())).unwrap();
        let before: Before = serde_json::from_slice(&new).unwrap();
        std::fs::write(file(dir.path()), serde_json::to_vec(&before).unwrap()).unwrap();
        assert!(said_yes(dir.path(), Agreed::TestTask).unwrap());
        assert_eq!(proof(dir.path()).unwrap().unwrap().task, "01TASK");
    }

    const STEPS: [Step; 8] = [
        Step::Looking,
        Step::Agreed,
        Step::HubUp,
        Step::HostUp,
        Step::Connected,
        Step::CoordinatorUp,
        Step::Testing,
        Step::Proven,
    ];

    fn at(attempt: u32, step: Step) -> Run {
        Run {
            attempt,
            state: State::At { step },
        }
    }

    fn states() -> Vec<State> {
        let mut all: Vec<State> = STEPS.iter().map(|&step| State::At { step }).collect();
        let (step, reason) = (Step::HubUp, String::from("why"));
        all.push(State::NeedsPerson {
            step,
            reason: reason.clone(),
        });
        all.push(State::Failed { step, reason });
        all
    }

    fn events(attempt: u32) -> Vec<Event> {
        let mut all: Vec<Event> = STEPS
            .iter()
            .map(|&step| Event::Reached { attempt, step })
            .collect();
        let (step, reason) = (Step::HubUp, String::from("why"));
        all.push(Event::NeedsPerson {
            attempt,
            step,
            reason: reason.clone(),
        });
        all.push(Event::Failed {
            attempt,
            step,
            reason,
        });
        all.push(Event::Start {
            attempt: attempt + 1,
        });
        all
    }

    #[test]
    fn the_setup_table_lists_every_legal_move_and_no_other() {
        // The written list: the next step, a stop of a run that is not finished, a new attempt.
        let forward = [
            (Step::Looking, Step::Agreed),
            (Step::Agreed, Step::HubUp),
            (Step::HubUp, Step::HostUp),
            (Step::HostUp, Step::Connected),
            (Step::Connected, Step::CoordinatorUp),
            (Step::CoordinatorUp, Step::Testing),
            (Step::Testing, Step::Proven),
        ];
        let stops_from = &STEPS[..7];
        for state in states() {
            let run = Run {
                attempt: 3,
                state: state.clone(),
            };
            for event in events(3) {
                let legal = match (&state, &event) {
                    (_, Event::Start { .. }) => true,
                    (State::At { step: from }, Event::Reached { step, .. }) => {
                        forward.contains(&(*from, *step))
                    }
                    (State::At { step }, _) => stops_from.contains(step),
                    _ => false,
                };
                let got = next(&run, &event);
                assert_eq!(got.is_some(), legal, "{state:?} {event:?} {got:?}");
                let want = match event {
                    _ if !legal => continue,
                    Event::Start { attempt } => at(attempt, Step::Looking),
                    Event::Reached { step, .. } => at(3, step),
                    Event::NeedsPerson { step, reason, .. } => Run {
                        attempt: 3,
                        state: State::NeedsPerson { step, reason },
                    },
                    Event::Failed { step, reason, .. } => Run {
                        attempt: 3,
                        state: State::Failed { step, reason },
                    },
                };
                assert_eq!(got, Some(want));
            }
        }
    }

    #[test]
    fn a_late_result_of_an_older_attempt_is_refused() {
        for state in states() {
            let run = Run { attempt: 3, state };
            for event in events(2) {
                assert_eq!(next(&run, &event), None, "{run:?} {event:?}");
            }
        }
    }

    #[test]
    fn of_two_setups_at_once_the_older_does_not_write_over_the_newer() {
        let d = tempfile::tempdir().unwrap();
        let older = Journal::open(d.path()).unwrap();
        let newer = Journal::open(d.path()).unwrap();
        newer.reached(Step::Agreed).unwrap();
        newer.reached(Step::HubUp).unwrap();
        older.reached(Step::Agreed).unwrap();
        older.stopped(false, "late").unwrap();
        assert_eq!(Record::load(d.path()).unwrap().run, at(2, Step::HubUp));
    }

    #[test]
    fn a_yes_is_kept_as_first_given_and_so_is_what_a_later_binary_added() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            file(d.path()),
            r#"{"later":1,"yes":[{"what":"a-later-word","at":"2026-01-01T00:00:00Z","version":"9"}]}"#,
        )
        .unwrap();
        let j = Journal::open(d.path()).unwrap();
        j.agreed(&[Agreed::WorkWithoutAsking]).unwrap();
        let first = Record::load(d.path()).unwrap().yes;
        j.agreed(&[Agreed::WorkWithoutAsking]).unwrap();
        let r = Record::load(d.path()).unwrap();
        assert_eq!(r.yes, first);
        let words: Vec<&str> = r.yes.iter().map(|y| y.what.as_str()).collect();
        assert_eq!(words, ["a-later-word", "work-without-asking"]);
        assert_eq!(r.rest["later"], 1);
    }

    #[test]
    fn a_record_that_cannot_be_read_is_never_written_over() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(file(d.path()), "not json").unwrap();
        let err = Journal::open(d.path())
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap();
        assert!(err.contains("cannot be read"), "{err}");
        assert_eq!(std::fs::read(file(d.path())).unwrap(), b"not json");
    }

    #[test]
    fn a_settings_file_changed_since_is_not_listed_as_unchanged() {
        let d = tempfile::tempdir().unwrap();
        let settings = d.path().join("fleet.toml");
        std::fs::write(&settings, "a").unwrap();
        let j = Journal::open(d.path()).unwrap();
        j.wrote(std::slice::from_ref(&settings)).unwrap();
        assert_eq!(j.unchanged().unwrap(), std::slice::from_ref(&settings));
        std::fs::write(&settings, "b").unwrap();
        assert!(j.unchanged().unwrap().is_empty());
    }

    #[test]
    fn nothing_is_written_while_there_is_no_data_dir() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let j = Journal::open(&data).unwrap();
        j.reached(Step::Agreed).unwrap();
        j.stopped(true, "why").unwrap();
        assert!(!data.exists());
    }
}
