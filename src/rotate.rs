//! `coordinator rotate`: the root coordinator hands its role to a fresh session in the same pane
//! under the same name. The hub keys the role and the unread tells by that name, so both carry
//! over; what the old session knew travels in the handover file.

use crate::mux::Mux;
pub(crate) use crate::platform::started_exact as process_started;
use crate::program::screen::session_list;
use crate::program::start::rotates;
use crate::stuck::InBox;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::Value;
use serde_json::json;

use crate::ended::{self, Held};
use crate::event::{COORDINATOR, Level, MsgSent};
use crate::mux::{herdr_call, running_agent};
use crate::state::State;
use crate::stuck::read_visible;

/// The handover the running coordinator writes before `coordinator rotate`, in the config dir.
pub const HANDOVER: &str = "coordinator-handover.md";
/// The rotated session's system prompt (the coordinator prompt and the handover), in the config
/// dir.
pub const PROMPT_FILE: &str = "coordinator-prompt.rotated.md";
pub(crate) use crate::state::NUDGE_KIND;
/// The claude sessions that started a rotation: their leftover snapshot never nudges the next
/// session, unless the machine's rotation file is `Failed` for it and the session stays.
pub const NUDGED: &str = "claude-rotate-nudged.json";
/// A handover older than this is a previous rotation's, not this one's.
const FRESH: Duration = Duration::from_secs(30 * 60);

mod vacancy;
pub(crate) use vacancy::pause;
pub use vacancy::{Made, Vacancy};

/// The coordinator rotation as one explicit state. The JSON file this is written to is the
/// authority for whether a nudge, start, retry or finish may happen; the handover content is
/// data of `Rotating`, not a second state carrier.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Rotation {
    /// No rotation is in flight. `last_attempt` makes a retried rotation a new attempt even
    /// after a failure reset.
    Idle { last_attempt: u32 },
    /// The host asked the current incarnation to rotate. The nudge belongs to that
    /// incarnation, never to the next one under the same agent id.
    Nudged {
        last_attempt: u32,
        session: String,
        at: DateTime<Utc>,
        why: String,
    },
    /// A detached finish process owns the swap. `pid_started` pins the pid against reuse.
    Rotating {
        attempt: u32,
        session: String,
        /// The agent id whose rotation this is. The session alone cannot identify it once the
        /// role has moved or the old incarnation is down. Empty only in files written before
        /// this field existed.
        #[serde(default)]
        agent: String,
        pid: u32,
        pid_started: Option<DateTime<Utc>>,
        started: DateTime<Utc>,
        step: Step,
        handover: String,
        pane: String,
        /// What tells the old session apart, once it was asked for (#3163).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        old: Option<Box<crate::ended::Held>>,
        /// Set on a try to end a vacancy: the old session has left before it began, and the
        /// host's own process is the owner.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        again: Option<Box<Vacancy>>,
    },
    /// The fresh session is up.
    Done {
        attempt: u32,
        /// The session this attempt rotated away from. It is never a valid nudge or start
        /// session again: it is gone by definition of `Done`.
        session: String,
        new_session: Option<String>,
    },
    /// The old session has left its pane and no new one runs (#3163). Only a coordinator that is
    /// up ends it: every try that fails comes back here.
    Vacant {
        attempt: u32,
        session: String,
        vacancy: Box<Vacancy>,
    },
    /// This attempt failed and the old session is still the coordinator. A retry is allowed only
    /// as the next attempt. `at_shell` is true only in a file from before `Vacant`.
    Failed {
        attempt: u32,
        session: String,
        reason: String,
        at_shell: bool,
        at: DateTime<Utc>,
    },
}

impl Rotation {
    pub(crate) fn last_attempt(&self) -> u32 {
        match self {
            Self::Idle { last_attempt } | Self::Nudged { last_attempt, .. } => *last_attempt,
            Self::Rotating { attempt, .. }
            | Self::Vacant { attempt, .. }
            | Self::Done { attempt, .. }
            | Self::Failed { attempt, .. } => *attempt,
        }
    }
}

/// Where the detached finish process is in the swap. Data of a step lives on that step.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    WaitingRest,
    ExitSent { dialog_answered: bool },
    Stalled { since: DateTime<Utc> },
    OldGone,
    Starting { tries: u32 },
}

/// An input to the rotation transition table. This is not a fleet event type: it is the local
/// file state machine's verb, applied under the rotation file lock.
#[derive(Debug, Clone, PartialEq)]
pub enum RotationEvent {
    Nudge {
        session: String,
        at: DateTime<Utc>,
        why: String,
    },
    Start {
        session: String,
        attempt: u32,
        agent: String,
        pid: u32,
        pid_started: Option<DateTime<Utc>>,
        started: DateTime<Utc>,
        handover: String,
        pane: String,
    },
    Step {
        attempt: u32,
        session: String,
        step: Step,
    },
    Finish {
        attempt: u32,
        session: String,
        new_session: Option<String>,
    },
    Fail {
        attempt: u32,
        session: String,
        reason: String,
        at_shell: bool,
        at: DateTime<Utc>,
    },
    /// The swap knows what tells the old session apart.
    Old {
        attempt: u32,
        session: String,
        held: crate::ended::Held,
    },
    /// The host begins a try to end a vacancy.
    Again {
        attempt: u32,
        session: String,
        pid: u32,
        pid_started: Option<DateTime<Utc>>,
        started: DateTime<Utc>,
    },
    /// The try made this pane; `None`: nothing runs in it and it is closed.
    Made {
        attempt: u32,
        session: String,
        made: Option<Made>,
    },
    /// A look found another reason why nothing is started.
    Held {
        attempt: u32,
        session: String,
        reason: String,
        words: Option<String>,
    },
    /// A `Failed` at its shell, written by a program from before `Vacant`, whose agent and pane
    /// are known again.
    Adopt {
        attempt: u32,
        session: String,
        vacancy: Box<Vacancy>,
    },
    /// The old session is the coordinator in its pane again: a person brought it back before
    /// its end was written.
    OldBack {
        attempt: u32,
        session: String,
        at: DateTime<Utc>,
    },
    /// The host saw a new incarnation of the coordinator. For `Rotating` that is the success
    /// proof even when the finish child died before writing `Done`; for `Nudged`/`Failed` it
    /// resets the attempt's hold on the new session.
    NewIncarnation { session: String },
    /// A reader proved the recorded finish pid+start gone. The proof itself is outside the
    /// pure table; this input records its outcome.
    ChildGone {
        attempt: u32,
        session: String,
        reason: String,
        at_shell: bool,
        at: DateTime<Utc>,
    },
}

/// A transition the table does not list.
#[derive(Debug, Clone, PartialEq)]
pub struct RotationRefused(pub String);

impl std::fmt::Display for RotationRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RotationRefused {}

fn refuse(from: &Rotation, event: &RotationEvent, why: &str) -> RotationRefused {
    RotationRefused(format!("{event:?} refused in {from:?}: {why}"))
}

/// Whether the swap may move from `step` to `next`. Each pair is a row of the table; no
/// backwards move and no skipped start is legal.
fn step_moves(step: &Step, next: &Step) -> bool {
    match (step, next) {
        (Step::WaitingRest, Step::ExitSent { .. }) => true,
        (
            Step::ExitSent {
                dialog_answered: false,
            },
            Step::ExitSent {
                dialog_answered: true,
            },
        ) => true,
        (Step::ExitSent { .. }, Step::Stalled { .. } | Step::OldGone) => true,
        (Step::Stalled { .. }, Step::OldGone) => true,
        (Step::OldGone, Step::Starting { tries: 1 }) => true,
        (Step::Starting { tries: was }, Step::Starting { tries }) => *tries == was + 1,
        _ => false,
    }
}

/// Where a rotation that failed ends. The old session is still the coordinator only where nothing
/// says that it left; an unread pane is no word for that once its end was proved, nor in a try
/// that began after it had left.
fn failed(from: &Rotation, reason: &str, at_shell: bool, at: DateTime<Utc>) -> Option<Rotation> {
    let Rotation::Rotating {
        attempt,
        session,
        agent,
        step,
        handover,
        pane,
        old,
        again,
        ..
    } = from
    else {
        return None;
    };
    let vacant = |vacancy| Rotation::Vacant {
        attempt: *attempt,
        session: session.clone(),
        vacancy: Box::new(vacancy),
    };
    if let Some(was) = again {
        let tries = was.tries + 1;
        return Some(vacant(Vacancy {
            reason: reason.into(),
            words: None,
            tries,
            next: Some(at + pause(tries)),
            ..(**was).clone()
        }));
    }
    if at_shell || matches!(step, Step::OldGone | Step::Starting { .. }) {
        return Some(vacant(Vacancy {
            agent: agent.clone(),
            pane: pane.clone(),
            since: at,
            reason: reason.into(),
            words: None,
            handover: handover.clone(),
            tries: 0,
            next: None,
            old: old.as_deref().cloned(),
            made: None,
        }));
    }
    Some(Rotation::Failed {
        attempt: *attempt,
        session: session.clone(),
        reason: reason.into(),
        at_shell,
        at,
    })
}

/// The one rotation transition table. Pure: callers write the returned state first and perform
/// its process, file or message effects after that.
pub fn next_rotation(from: &Rotation, event: &RotationEvent) -> Result<Rotation, RotationRefused> {
    match (from, event) {
        (Rotation::Idle { .. }, RotationEvent::Nudge { session, at, why }) => {
            Ok(Rotation::Nudged {
                last_attempt: from.last_attempt(),
                session: session.clone(),
                at: *at,
                why: why.clone(),
            })
        }
        (
            Rotation::Nudged {
                session: current, ..
            }
            | Rotation::Failed {
                session: current, ..
            },
            RotationEvent::Nudge { session, at, why },
        ) if session == current => Ok(Rotation::Nudged {
            last_attempt: from.last_attempt(),
            session: session.clone(),
            at: *at,
            why: why.clone(),
        }),
        (
            Rotation::Done {
                session: rotated, ..
            },
            RotationEvent::Nudge { session, at, why },
        ) if session != rotated => Ok(Rotation::Nudged {
            last_attempt: from.last_attempt(),
            session: session.clone(),
            at: *at,
            why: why.clone(),
        }),
        (
            Rotation::Idle { .. },
            RotationEvent::Start {
                attempt,
                session,
                agent,
                pid,
                pid_started,
                started,
                handover,
                pane,
            },
        ) if *attempt == from.last_attempt() + 1 => Ok(Rotation::Rotating {
            attempt: *attempt,
            session: session.clone(),
            agent: agent.clone(),
            pid: *pid,
            pid_started: *pid_started,
            started: *started,
            step: Step::WaitingRest,
            handover: handover.clone(),
            pane: pane.clone(),
            old: None,
            again: None,
        }),
        (
            Rotation::Nudged {
                session: current, ..
            }
            | Rotation::Failed {
                session: current, ..
            },
            RotationEvent::Start {
                session,
                attempt,
                agent,
                pid,
                pid_started,
                started,
                handover,
                pane,
            },
        ) if session == current && *attempt == from.last_attempt() + 1 => Ok(Rotation::Rotating {
            attempt: *attempt,
            session: session.clone(),
            agent: agent.clone(),
            pid: *pid,
            pid_started: *pid_started,
            started: *started,
            step: Step::WaitingRest,
            handover: handover.clone(),
            pane: pane.clone(),
            old: None,
            again: None,
        }),
        (
            Rotation::Done {
                attempt: done_attempt,
                session: rotated,
                ..
            },
            RotationEvent::Start {
                session,
                attempt,
                agent,
                pid,
                pid_started,
                started,
                handover,
                pane,
            },
        ) if session != rotated && *attempt == done_attempt + 1 => Ok(Rotation::Rotating {
            attempt: *attempt,
            session: session.clone(),
            agent: agent.clone(),
            pid: *pid,
            pid_started: *pid_started,
            started: *started,
            step: Step::WaitingRest,
            handover: handover.clone(),
            pane: pane.clone(),
            old: None,
            again: None,
        }),
        (
            Rotation::Rotating {
                attempt,
                session,
                step,
                ..
            },
            RotationEvent::Step {
                attempt: got_attempt,
                session: got_session,
                step: next,
            },
        ) if got_attempt == attempt && got_session == session && step_moves(step, next) => {
            let mut out = from.clone();
            if let Rotation::Rotating { step, .. } = &mut out {
                *step = *next;
            }
            Ok(out)
        }
        (
            Rotation::Rotating {
                attempt,
                session,
                step,
                ..
            },
            RotationEvent::Finish {
                attempt: got_attempt,
                session: got_session,
                new_session,
            },
        ) if got_attempt == attempt
            && got_session == session
            && matches!(step, Step::OldGone | Step::Starting { .. }) =>
        {
            Ok(Rotation::Done {
                attempt: *attempt,
                session: session.clone(),
                new_session: new_session.clone(),
            })
        }
        (
            Rotation::Rotating {
                attempt, session, ..
            },
            RotationEvent::Fail {
                attempt: got_attempt,
                session: got_session,
                reason,
                at_shell,
                at,
            },
        ) if got_attempt == attempt && got_session == session => {
            failed(from, reason, *at_shell, *at).ok_or_else(|| refuse(from, event, "not rotating"))
        }
        (
            Rotation::Rotating {
                attempt,
                session: old_session,
                step,
                ..
            },
            RotationEvent::NewIncarnation { session },
        ) if session != old_session && matches!(step, Step::OldGone | Step::Starting { .. }) => {
            Ok(Rotation::Done {
                attempt: *attempt,
                session: old_session.clone(),
                new_session: Some(session.clone()),
            })
        }
        (
            Rotation::Done {
                attempt,
                session: rotated,
                new_session: None,
            },
            RotationEvent::NewIncarnation { session },
        ) if session != rotated => Ok(Rotation::Done {
            attempt: *attempt,
            session: rotated.clone(),
            new_session: Some(session.clone()),
        }),
        (
            Rotation::Nudged {
                last_attempt,
                session: old,
                ..
            }
            | Rotation::Failed {
                attempt: last_attempt,
                session: old,
                ..
            },
            RotationEvent::NewIncarnation { session },
        ) if session != old => Ok(Rotation::Idle {
            last_attempt: *last_attempt,
        }),
        (
            Rotation::Rotating {
                attempt, session, ..
            },
            RotationEvent::ChildGone {
                attempt: got_attempt,
                session: got_session,
                reason,
                at_shell,
                at,
            },
        ) if got_attempt == attempt && got_session == session => {
            failed(from, reason, *at_shell, *at).ok_or_else(|| refuse(from, event, "not rotating"))
        }
        (
            Rotation::Rotating {
                attempt, session, ..
            },
            RotationEvent::Old {
                attempt: got_attempt,
                session: got_session,
                held,
            },
        ) if got_attempt == attempt && got_session == session => {
            let mut out = from.clone();
            if let Rotation::Rotating { old, .. } = &mut out {
                *old = Some(Box::new(held.clone()));
            }
            Ok(out)
        }
        (
            Rotation::Vacant {
                session: current,
                vacancy,
                ..
            },
            RotationEvent::Again {
                attempt,
                session,
                pid,
                pid_started,
                started,
            },
        ) if session == current
            && *attempt == from.last_attempt() + 1
            && vacancy.made.is_none()
            && vacancy.next.is_none_or(|t| t <= *started) =>
        {
            Ok(Rotation::Rotating {
                attempt: *attempt,
                session: session.clone(),
                agent: vacancy.agent.clone(),
                pid: *pid,
                pid_started: *pid_started,
                started: *started,
                // It was asked to go; that it ended is proved in the try.
                step: Step::ExitSent {
                    dialog_answered: false,
                },
                handover: vacancy.handover.clone(),
                pane: vacancy.pane.clone(),
                old: vacancy.old.clone().map(Box::new),
                again: Some(vacancy.clone()),
            })
        }
        (
            Rotation::Rotating {
                attempt,
                session,
                again: Some(_),
                ..
            }
            | Rotation::Vacant {
                attempt, session, ..
            },
            RotationEvent::Made {
                attempt: got_attempt,
                session: got_session,
                made,
            },
        ) if got_attempt == attempt
            && got_session == session
            && (made.is_none() || matches!(from, Rotation::Rotating { .. })) =>
        {
            let mut out = from.clone();
            if let Rotation::Rotating {
                again: Some(vacancy),
                ..
            }
            | Rotation::Vacant { vacancy, .. } = &mut out
            {
                vacancy.made = made.clone();
            }
            Ok(out)
        }
        (
            Rotation::Vacant {
                attempt, session, ..
            },
            RotationEvent::Held {
                attempt: got_attempt,
                session: got_session,
                reason,
                words,
            },
        ) if got_attempt == attempt && got_session == session => {
            let mut out = from.clone();
            if let Rotation::Vacant { vacancy, .. } = &mut out {
                vacancy.reason = reason.clone();
                vacancy.words = words.clone();
            }
            Ok(out)
        }
        (Rotation::Vacant { session: old, .. }, RotationEvent::NewIncarnation { session })
            if session != old =>
        {
            Ok(Rotation::Idle {
                last_attempt: from.last_attempt(),
            })
        }
        (
            Rotation::Failed {
                attempt,
                session,
                at_shell: true,
                ..
            },
            RotationEvent::Adopt {
                attempt: got_attempt,
                session: got_session,
                vacancy,
            },
        ) if got_attempt == attempt && got_session == session => Ok(Rotation::Vacant {
            attempt: *attempt,
            session: session.clone(),
            vacancy: vacancy.clone(),
        }),
        (
            Rotation::Vacant {
                attempt, session, ..
            },
            RotationEvent::OldBack {
                attempt: got_attempt,
                session: got_session,
                at,
            },
        ) if got_attempt == attempt && got_session == session => Ok(Rotation::Failed {
            attempt: *attempt,
            session: session.clone(),
            reason: "the old session was brought back into its pane".into(),
            at_shell: false,
            at: *at,
        }),
        _ => Err(refuse(from, event, "not a listed transition")),
    }
}

/// The one authority for coordinator rotation on this machine, replaced whole on every move.
pub const ROTATION_FILE: &str = "coordinator-rotation.json";

pub fn rotation_path(cfg_dir: &Path) -> PathBuf {
    cfg_dir.join(ROTATION_FILE)
}

fn rotation_lock_path(cfg_dir: &Path) -> PathBuf {
    cfg_dir.join(format!("{ROTATION_FILE}.lock"))
}

/// An exclusive flock for one read-table-write turn. No process holds it across the swap: the
/// `pid` in `Rotating` is the long-lived ownership proof, this lock only makes each write atomic.
async fn rotation_lock(cfg_dir: &Path) -> Result<crate::lock::Held> {
    let path = rotation_lock_path(cfg_dir);
    let (limit, poll) = (Duration::from_secs(5), Duration::from_millis(20));
    match crate::lock::lock_within(&path, limit, poll).await? {
        Some(held) => Ok(held),
        None => bail!("another rotation writer holds {}", path.display()),
    }
}

fn read_rotation_now(cfg_dir: &Path) -> Result<Rotation> {
    let path = rotation_path(cfg_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Rotation::Idle { last_attempt: 0 });
        }
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    vacancy::from_file(&text).with_context(|| format!("parse {}", path.display()))
}

/// Whether a try to end a vacancy runs in a host that lives.
pub(crate) fn start_under_way(cfg_dir: &Path) -> bool {
    matches!(
        read_rotation_now(cfg_dir),
        Ok(Rotation::Rotating { again: Some(_), pid, pid_started, started, .. })
            if rotation_holder_alive(pid, pid_started, started)
    )
}

/// Whether the file says that there is no coordinator, or that a try to end that runs.
pub(crate) fn vacant(cfg_dir: &Path) -> bool {
    matches!(
        read_rotation_now(cfg_dir),
        Ok(Rotation::Vacant { .. } | Rotation::Rotating { again: Some(_), .. })
    )
}

/// The machine's current rotation state. Missing means no rotation has ever started; a corrupt
/// file is loud rather than silently reset.
pub async fn read_rotation(cfg_dir: &Path) -> Result<Rotation> {
    let path = cfg_dir.to_path_buf();
    tokio::task::spawn_blocking(move || read_rotation_now(&path))
        .await
        .context("read the rotation state")?
}

fn write_rotation_now(cfg_dir: &Path, rotation: &Rotation) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let path = rotation_path(cfg_dir);
    let tmp = path.with_extension("tmp");
    let body = serde_json::to_vec_pretty(&vacancy::to_file(rotation)?)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("open {}", tmp.display()))?;
    f.write_all(&body)
        .with_context(|| format!("write {}", tmp.display()))?;
    f.sync_all()
        .with_context(|| format!("sync {}", tmp.display()))?;
    drop(f);
    std::fs::rename(&tmp, &path).with_context(|| format!("replace {}", path.display()))?;
    std::fs::File::open(cfg_dir)
        .and_then(|dir| dir.sync_all())
        .with_context(|| format!("sync {}", cfg_dir.display()))?;
    Ok(())
}

/// Apply one verb through the one transition table, atomically. A refusal writes nothing.
pub async fn update_rotation(cfg_dir: &Path, event: &RotationEvent) -> Result<Rotation> {
    let _held = rotation_lock(cfg_dir).await?;
    let from = read_rotation_now(cfg_dir)?;
    let to = next_rotation(&from, event).map_err(anyhow::Error::new)?;
    write_rotation_now(cfg_dir, &to)?;
    Ok(to)
}

/// Record a successful finish, filling the step chain first when a best-effort step write was
/// lost. The steps are facts the swap already proved (`/exit` was sent before the old session
/// could go, and the old session went before the new one started); writing their chain here is
/// replay of the same attempt, never a skip of the table. An already recorded `Done` of this
/// attempt is the same success seen twice.
pub async fn finish_rotation(cfg_dir: &Path, attempt: u32, session: &str) -> Result<Rotation> {
    let _held = rotation_lock(cfg_dir).await?;
    let mut state = read_rotation_now(cfg_dir)?;
    if matches!(
        &state,
        Rotation::Done {
            attempt: have,
            session: have_session,
            ..
        } if *have == attempt && have_session == session
    ) {
        return Ok(state);
    }
    if let Rotation::Rotating {
        attempt: have,
        session: have_session,
        step,
        ..
    } = &state
        && *have == attempt
        && have_session == session
    {
        let mut missing = Vec::new();
        match step {
            Step::WaitingRest => {
                missing.push(Step::ExitSent {
                    dialog_answered: false,
                });
                missing.push(Step::OldGone);
            }
            Step::ExitSent { .. } | Step::Stalled { .. } => missing.push(Step::OldGone),
            Step::OldGone | Step::Starting { .. } => {}
        }
        for step in missing {
            state = next_rotation(
                &state,
                &RotationEvent::Step {
                    attempt,
                    session: session.to_string(),
                    step,
                },
            )
            .map_err(anyhow::Error::new)?;
        }
    }
    state = next_rotation(
        &state,
        &RotationEvent::Finish {
            attempt,
            session: session.to_string(),
            new_session: None,
        },
    )
    .map_err(anyhow::Error::new)?;
    write_rotation_now(cfg_dir, &state)?;
    Ok(state)
}

/// Record `OldGone` before the replacement may start, replaying any earlier fact the swap
/// already proved but a best-effort write lost. An already recorded `OldGone` or `Starting` is
/// the same fact seen twice; anything else is a refusal, because another writer owns the attempt.
pub async fn record_old_gone(cfg_dir: &Path, attempt: u32, session: &str) -> Result<()> {
    let _held = rotation_lock(cfg_dir).await?;
    let mut state = read_rotation_now(cfg_dir)?;
    if let Rotation::Rotating {
        attempt: have,
        session: have_session,
        step,
        ..
    } = &state
        && *have == attempt
        && have_session == session
    {
        if matches!(step, Step::OldGone | Step::Starting { .. }) {
            return Ok(());
        }
        let mut missing = Vec::new();
        if matches!(step, Step::WaitingRest) {
            missing.push(Step::ExitSent {
                dialog_answered: false,
            });
        }
        missing.push(Step::OldGone);
        for step in missing {
            state = next_rotation(
                &state,
                &RotationEvent::Step {
                    attempt,
                    session: session.to_string(),
                    step,
                },
            )
            .map_err(anyhow::Error::new)?;
        }
        write_rotation_now(cfg_dir, &state)?;
        return Ok(());
    }
    let event = RotationEvent::Step {
        attempt,
        session: session.to_string(),
        step: Step::OldGone,
    };
    match next_rotation(&state, &event) {
        Err(e) => Err(anyhow::Error::new(e)),
        Ok(_) => bail!("the rotation state changed while the old session was recorded gone"),
    }
}

/// Put a rotating attempt's handover back when failure recovery needs it. Never overwrite a
/// handover the coordinator rewrote meanwhile.
pub(crate) fn restore_handover(cfg_dir: &Path, handover: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let path = handover_path(cfg_dir);
    match std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(mut f) => f.write_all(handover.as_bytes()).or_else(|e| {
            // A half handover would pass the freshness check: leave none instead.
            let _ = std::fs::remove_file(&path);
            Err(e).with_context(|| format!("write {}", path.display()))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e).with_context(|| format!("restore {}", path.display())),
    }
}

/// `event` through the table under the rotation lock, restoring the rotating attempt's
/// handover only when the transition is accepted — a refused move leaves no trace, so a
/// rotation another writer completed first never gets its stale handover back (#508).
async fn fail_under_lock(
    cfg_dir: &Path,
    event: &RotationEvent,
) -> Result<std::result::Result<Rotation, RotationRefused>> {
    let _held = rotation_lock(cfg_dir).await?;
    let from = read_rotation_now(cfg_dir)?;
    let handover = match &from {
        Rotation::Rotating { handover, .. } => Some(handover.clone()),
        _ => None,
    };
    let to = match next_rotation(&from, event) {
        Ok(to) => to,
        Err(e) => return Ok(Err(e)),
    };
    write_rotation_now(cfg_dir, &to)?;
    // The failure is recorded: an error past this point must not stop its report.
    if let Some(handover) = handover
        && let Err(e) = restore_handover(cfg_dir, &handover)
    {
        eprintln!("agent-fleet: rotate: the failed attempt's handover was not restored: {e:#}");
    }
    Ok(Ok(to))
}

/// Fail the current rotating attempt through the table, restoring its handover when it is not
/// already back. Callers report the failure only after this write, so a report never creates a
/// failure the file does not know.
pub async fn fail_rotation(
    cfg_dir: &Path,
    attempt: u32,
    session: &str,
    reason: String,
    at_shell: bool,
) -> Result<()> {
    let event = RotationEvent::Fail {
        attempt,
        session: session.to_string(),
        reason,
        at_shell,
        at: Utc::now(),
    };
    match fail_under_lock(cfg_dir, &event).await? {
        Ok(_) => Ok(()),
        Err(e) => Err(anyhow::Error::new(e)),
    }
}

/// Whether the recorded finish child is the process that still owns `pid`. An exact start-time
/// match proves it; a mismatch disproves it. When the pid's current start cannot be read, the
/// caller's bounded rotation lifetime is the only safe proof.
fn holder_alive(pid: u32, started: Option<DateTime<Utc>>) -> Option<bool> {
    // SAFETY: signal 0 only probes the process. Only ESRCH proves it gone: EPERM says a
    // process is there but does not say whether it is the finish child, so the start-time pin
    // (or the bounded unknown-start rule) must decide.
    if unsafe { libc::kill(pid as i32, 0) } != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Some(false);
        }
    }
    match started {
        Some(want) => process_started(pid).map(|got| got.timestamp() == want.timestamp()),
        None => None,
    }
}

/// A rotation's waits are bounded (the rest probes, `WAITS.exit`, `WAITS.gone` and the start
/// retries) inside this margin. Past it a live pid whose start time is unknown can no longer be
/// the finish child this file owns; treating it as alive would wedge rotation forever.
const UNKNOWN_PID_START_CAP: chrono::Duration = chrono::Duration::hours(27);

/// Whether the recorded finish child is still trusted as this rotation's owner. `pid_started`
/// pins reuse exactly when the current start can be read; when it cannot — or no start was
/// pinned — only the rotation's own bounded lifetime trusts the pid. Otherwise an unreadable
/// start time would wedge rotation behind a pid that can never be disproved.
pub fn rotation_holder_alive(
    pid: u32,
    pid_started: Option<DateTime<Utc>>,
    started: DateTime<Utc>,
) -> bool {
    match holder_alive(pid, pid_started) {
        Some(alive) => alive,
        None => Utc::now() - started < UNKNOWN_PID_START_CAP,
    }
}

/// The dead rotation a reader moved to `Failed`. Its facts travel with the transition so the
/// reader that owns the recovery can report the same attempt it wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct RecoveredRotation {
    pub agent: String,
    pub attempt: u32,
    pub session: String,
    pub reason: String,
    pub at_shell: bool,
    pub pane: String,
    /// The swap had proved that the old session ended (`OldGone` or later).
    pub old_gone: bool,
}

/// What to do after a recovered rotation. With the pane at its shell the host does it, and asks
/// itself whether the old session still runs somewhere (#2409, #3163).
pub fn after_recovery(r: &RecoveredRotation) -> String {
    match r.at_shell {
        true => LOOKS_AGAIN.into(),
        false => "inspect the rotation and start it again".into(),
    }
}

/// Said beside a failure that left no coordinator.
pub(crate) const LOOKS_AGAIN: &str = "The host looks again every minute and starts a new one by \
    itself, in a workspace of its own, as soon as nothing stands in the way; the operator gets a \
    card. Nobody need start one";

/// Whether `session` is the fresh coordinator incarnation that completes `rotation`. Once the
/// swap passed `OldGone`, a different current session of the coordinator is the success proof;
/// a dead finish pid must never be read before this proof.
pub fn is_replacement_incarnation(rotation: &Rotation, session: &str) -> bool {
    matches!(
        rotation,
        Rotation::Rotating {
            session: old,
            step,
            ..
        } if old != session && matches!(step, Step::OldGone | Step::Starting { .. })
    )
}

/// If the recorded finish child is gone, move `Rotating` to `Failed` through the table and put
/// its handover back. `at_shell` says what the caller already proved about the pane.
pub async fn recover_dead_rotation(
    cfg_dir: &Path,
    at_shell: bool,
) -> Result<Option<RecoveredRotation>> {
    let now = Utc::now();
    let rotation = read_rotation(cfg_dir).await?;
    let Rotation::Rotating {
        attempt,
        session,
        agent,
        pid,
        pid_started,
        started,
        pane,
        step,
        ..
    } = &rotation
    else {
        return Ok(None);
    };
    if rotation_holder_alive(*pid, *pid_started, *started) {
        return Ok(None);
    }
    let reason = format!("the finish process {pid} is gone before the rotation completed");
    let event = RotationEvent::ChildGone {
        attempt: *attempt,
        session: session.clone(),
        reason: reason.clone(),
        at_shell,
        at: now,
    };
    match fail_under_lock(cfg_dir, &event).await? {
        Ok(to) => Ok(Some(RecoveredRotation {
            agent: agent.clone(),
            attempt: *attempt,
            session: session.clone(),
            reason,
            at_shell: at_shell || matches!(to, Rotation::Vacant { .. }),
            pane: pane.clone(),
            old_gone: matches!(step, Step::OldGone | Step::Starting { .. }),
        })),
        Err(_) => Ok(None),
    }
}

pub fn handover_path(cfg_dir: &Path) -> PathBuf {
    cfg_dir.join(HANDOVER)
}

/// The handover for this rotation: present, not blank, written in the last 30 minutes.
pub fn read_handover(cfg_dir: &Path, now: SystemTime) -> Result<String> {
    let p = handover_path(cfg_dir);
    let what = "open asks, in-flight work, decisions pending, standing leads";
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("write the handover first ({what}) to {}", p.display())
        }
        Err(e) => return Err(e).with_context(|| format!("read {}", p.display())),
    };
    if text.trim().is_empty() {
        bail!("{} is empty: write the handover ({what})", p.display());
    }
    let written = std::fs::metadata(&p)?.modified()?;
    if now.duration_since(written).unwrap_or_default() > FRESH {
        bail!(
            "{} is over 30 minutes old: write this rotation's handover ({what})",
            p.display()
        );
    }
    Ok(text)
}

/// The swap exits a Claude session and starts another. Never replace a different program.
pub fn refuse_unless_coordinator(s: &State, me: &str) -> Result<()> {
    match s.coordinator() {
        Some(holder) if holder != me => bail!("{holder} holds the coordinator role, not {me}"),
        Some(_) if !rotates(s.agents[me].kind.as_deref()) => {
            bail!("coordinator rotate requires a Claude coordinator")
        }
        Some(_) => Ok(()),
        None => bail!(
            "nobody holds the coordinator role: no agent that is up declared root-coordinator"
        ),
    }
}

/// The herdr name the new session starts under: the old one's, so its id, role and tells carry
/// over. An unnamed session's id ends in its pane id, which is no herdr name.
pub fn name_of<'a>(me: &'a str, pane: &str) -> Result<&'a str> {
    match me.rsplit('/').next() {
        Some(name) if name != pane && !name.contains(':') => Ok(name),
        _ => bail!(
            "{me} has no herdr name to rotate under: run `agent-fleet adopt {pane} coordinator` first"
        ),
    }
}

/// The new session's system prompt: the coordinator prompt, then the old session's handover.
pub fn rotated_prompt(prompt: &str, handover: &str) -> String {
    format!("{prompt}\n\n## Handover from the previous coordinator session\n\n{handover}")
}

/// What a fresh session is started from.
pub(crate) struct Prepared {
    pub name: String,
    pub kind: String,
    pub argv: Vec<String>,
    /// `[coordinator] cwd`, where it is set.
    pub folder: Option<PathBuf>,
    pub prompt: PathBuf,
}

/// The fresh session of `agent` for `pane`: its prompt with `handover` in it, written to a file
/// of its own, and its command, from the machine's config as it is now.
pub(crate) fn prepare(cfg_dir: &Path, agent: &str, pane: &str, handover: &str) -> Result<Prepared> {
    use crate::setup;
    let folder = coordinator_folder(cfg_dir)?;
    let dir = std::path::absolute(cfg_dir)?;
    let name = name_of(agent, pane)?.to_string();
    let prompt = rotated_prompt(
        &setup::with_rules(&dir, setup::coordinator_prompt(&dir)?)?,
        handover,
    );
    // Its own file: a `coordinator claude` meanwhile must not drop the handover from the command
    // a failure reports.
    let prompt = setup::write_prompt(&dir, PROMPT_FILE, &prompt)?;
    let argv = setup::claude_argv(
        &prompt,
        Some((pane, &name)),
        ROTATED_OPENING,
        crate::fleet_config::coordinator_model(&dir)?.as_deref(),
        &setup::lean_args(&dir)?,
    );
    let kind = argv.iter().skip_while(|a| *a != "--kind").nth(1);
    let kind = kind.context("the start command names no program")?.clone();
    Ok(Prepared {
        name,
        kind,
        argv,
        folder,
        prompt,
    })
}

/// The new session's first message.
pub const ROTATED_OPENING: &str = "You are a fresh session of the root coordinator, rotated in by `agent-fleet coordinator rotate`. Read the handover at the end of your system prompt, run `agent-fleet role me root-coordinator` and `agent-fleet read`, then start your next tick.";

/// The handover moved aside while a rotation runs. It is backup data only: whether a second
/// `rotate` is refused is `coordinator-rotation.json`'s `Rotating` state and its pinned pid.
pub fn rotating_path(cfg_dir: &Path) -> PathBuf {
    cfg_dir.join(format!("{HANDOVER}.rotating"))
}

/// The handover a failure put back was read by the session that started since.
pub(crate) fn mark_handover_read(cfg_dir: &Path) {
    let (from, to) = (
        handover_path(cfg_dir),
        rotating_path(cfg_dir).with_extension("used"),
    );
    if from.exists()
        && let Err(e) = std::fs::rename(&from, &to)
    {
        eprintln!("agent-fleet: rotate: move {}: {e}", from.display());
    }
}

/// Mark a finished rotation's handover consumed. Missing means the finish child already did it;
/// anything still there is renamed whole, never edited.
pub fn mark_handover_used(cfg_dir: &Path) {
    let backup = rotating_path(cfg_dir);
    if !backup.exists() {
        return;
    }
    let used = backup.with_extension("used");
    if let Err(e) = std::fs::rename(&backup, &used) {
        eprintln!(
            "agent-fleet: rotate: move {} to {}: {e}",
            backup.display(),
            used.display()
        );
    }
}

/// How long each step of the swap may take.
pub struct Waits {
    /// For the old session to leave the pane after `/exit`. Long: a doorbell's turn can still
    /// run first, and once `/exit` is queued, giving up would let it empty the pane later.
    pub exit: Duration,
    /// Past `exit`, how long the swap still waits for a session with no exit dialog up to leave:
    /// one that leaves later empties the pane, and the new session must start then.
    pub gone: Duration,
    /// Between tries of the start, and between looks at a pane the old session has not left.
    pub retry: Duration,
    /// For herdr to see the new session in a pane a try found busy with it.
    pub seen: Duration,
    /// For the pane's shell to be back in its foreground once herdr saw the old session leave:
    /// the old claude still runs its exit hooks there, and herdr starts no agent until it is
    /// gone (#458).
    pub shell: Duration,
}

pub const WAITS: Waits = Waits {
    exit: Duration::from_secs(60 * 60),
    gone: Duration::from_secs(24 * 60 * 60),
    retry: Duration::from_secs(5),
    seen: Duration::from_secs(120),
    shell: Duration::from_secs(5 * 60),
};

/// How long a host waits after the rotation file last moved past the old session's exit for
/// an unproven pane to prove itself the fresh incarnation. The finish child allows
/// `WAITS.seen`; the wider grace covers the fleet observation and the fresh session's first
/// role claim.
pub const INCARNATION_GRACE: Duration = Duration::from_secs(10 * 60);
const START_TRIES: usize = 3;
const REST_TRIES: usize = 5;

/// The detached second half, once `rotate` has returned: wait until the old session in `pane`
/// ends its turn, ask it to `/exit`, wait for the pane's shell, run `start` there. The `backup`
/// (the handover moved aside) becomes `.used` on success and the handover again on failure, so
/// a retry finds it. A session still in the pane when the exit wait runs out is reported on
/// `late` while the swap waits on.
#[cfg(test)]
pub async fn finish(
    sock: &Mux,
    pane: &str,
    name: &str,
    start: &[String],
    backup: &Path,
    w: &Waits,
    late: Option<&tokio::sync::mpsc::UnboundedSender<String>>,
) -> Result<()> {
    finish_watched(
        sock,
        pane,
        name,
        start,
        backup,
        w,
        FinishWatch {
            late,
            steps: None,
            folder: None,
            tells: None,
            data: None,
            old: None,
        },
    )
    .await
    .map(|_| ())
}

/// What the swap reports while it runs: stalls for the fleet, steps for the rotation file.
#[derive(Clone, Copy, Default)]
pub struct FinishWatch<'a> {
    pub late: Option<&'a tokio::sync::mpsc::UnboundedSender<String>>,
    pub steps: Option<&'a tokio::sync::mpsc::UnboundedSender<StepWrite>>,
    /// `[coordinator] cwd`: the replacement starts there.
    pub folder: Option<Folder<'a>>,
    /// The fleet's tells by id: a doorbell of one left unsent in the box is the fleet's own.
    pub tells: Option<&'a std::collections::BTreeSet<String>>,
    /// The data folder, where the old session is noted until it is proved ended (#2409).
    pub data: Option<&'a Path>,
    /// Hears what tells the old session apart, before it is told to exit (#3163).
    pub(crate) old: Option<&'a tokio::sync::mpsc::UnboundedSender<Held>>,
}

/// One step fact for the rotation file. `OldGone` carries an acknowledgement: the swap may not
/// start the replacement until that fact is durable, or recovery cannot tell the replacement
/// from the old session still holding the pane.
pub type StepWrite = (
    Step,
    Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
);

/// `finish`, plus the swap's step moves for the rotation state file. The ordinary moves are
/// best effort; `OldGone` is acknowledged before the replacement may start.
pub async fn finish_watched(
    sock: &Mux,
    pane: &str,
    name: &str,
    start: &[String],
    backup: &Path,
    w: &Waits,
    watch: FinishWatch<'_>,
) -> Result<Option<String>> {
    let done = swap(sock, pane, name, start, w, watch).await;
    match &done {
        Ok(_) if backup.exists() => {
            let back = backup.with_extension("used");
            if let Err(e) = std::fs::rename(backup, &back) {
                eprintln!(
                    "agent-fleet: rotate: move {} to {}: {e}",
                    backup.display(),
                    back.display()
                );
            }
        }
        Ok(_) => {}
        Err(_) => {
            // Restore without clobbering: the old session can rewrite its handover during the
            // swap's long waits, and that fresher text is the one a retry must use.
            match std::fs::read_to_string(backup) {
                Ok(text) => {
                    let dir = backup.parent().unwrap_or_else(|| Path::new("."));
                    match restore_handover(dir, &text) {
                        Ok(()) => {
                            if let Err(e) = std::fs::remove_file(backup) {
                                eprintln!(
                                    "agent-fleet: rotate: remove the restored handover backup {}: {e}",
                                    backup.display()
                                );
                            }
                        }
                        Err(e) => {
                            eprintln!("agent-fleet: rotate: restore the handover: {e:#}")
                        }
                    }
                }
                Err(e) => eprintln!(
                    "agent-fleet: rotate: read the handover backup {}: {e}",
                    backup.display()
                ),
            }
        }
    }
    done
}

fn tell_step(tx: Option<&tokio::sync::mpsc::UnboundedSender<StepWrite>>, step: Step) {
    if let Some(tx) = tx {
        let _ = tx.send((step, None));
    }
}

/// Record a fact the irreversible part of the swap depends on, waiting for the writer's answer.
/// Without a writer (the unit-test-only `finish` path) there is no rotation file to protect.
async fn tell_step_proved(
    tx: Option<&tokio::sync::mpsc::UnboundedSender<StepWrite>>,
    step: Step,
) -> Result<()> {
    let Some(tx) = tx else { return Ok(()) };
    let (done, wait) = tokio::sync::oneshot::channel();
    if tx.send((step, Some(done))).is_err() {
        bail!("record that the old session is gone: the rotation step writer is gone");
    }
    wait.await
        .context("record that the old session is gone: the rotation step writer is gone")?
        .map_err(|e| anyhow::Error::msg(format!("record that the old session is gone: {e}")))
}

/// Wait for the old session to leave `pane` after `/exit`, answering claude's "Background work
/// is running" dialog once with option 1 (exit and stop tasks): the new session sets up its own
/// schedule from its brief and handover. Past `w.exit` with no dialog up, the stall is said once
/// on `late` and the wait goes on for `w.gone`: the session may still leave (13 Dec).
async fn leave(
    sock: &Mux,
    pane: &str,
    kind: &str,
    held: Option<&Held>,
    w: &Waits,
    late: Option<&tokio::sync::mpsc::UnboundedSender<String>>,
    steps: Option<&tokio::sync::mpsc::UnboundedSender<StepWrite>>,
) -> Result<Vec<String>> {
    let mut left = Vec::new();
    let begun = tokio::time::Instant::now();
    let (deadline, cap) = (begun + w.exit, begun + w.exit + w.gone);
    let mut told = false;
    let mut answered = false;
    let mut closed = false;
    // The first failed screen read is logged; herdr is asked again every turn of the loop.
    let mut unread = false;
    // herdr's last failed answer: logged only when it changes, and named if the wait runs out.
    let mut failed: Option<String> = None;
    loop {
        // A pane back at its shell is `agent_not_found`, or (named) described with no agent in
        // it; any other hiccup is retried, and only a pane known to be empty ends the wait.
        match herdr_call(sock, "agent.get", json!({ "target": pane })).await {
            Ok(got) if got.get("agent").is_none() => {
                bail!("herdr described {pane} without its agent: {got}")
            }
            Ok(got) if running_agent(&got).is_none() => return Ok(left),
            Ok(_) => failed = None,
            Err(e) if format!("{e:#}").contains("agent_not_found") => return Ok(left),
            // A closed pane never gets its old session back to leave: fail now, not after 24 h.
            Err(e) if crate::mux::mux_gone(&e, &["pane_not_found", "terminal_not_found"]) => {
                // Nobody is left in it to be the coordinator.
                bail!(AtShell(format!(
                    "{pane} is closed; no new session started: {e:#}"
                )))
            }
            Err(e) => {
                let e = format!("{e:#}");
                if failed.as_ref() != Some(&e) {
                    eprintln!("agent-fleet: rotate: read {pane}: {e}");
                }
                failed = Some(e);
            }
        }
        // A session that went to the background leaves the program's list in the pane: no wait
        // ends that.
        if !closed
            && screen(sock, pane)
                .await
                .is_ok_and(|t| session_list(Some(kind), &t))
        {
            let Some(held) = held else {
                bail!(
                    "the old session in {pane} went to the background and the pane shows the \
                     program's list of sessions; no new session started: end it there, then close \
                     the list"
                );
            };
            let more = ended::finish_off(held, false, w.exit, w.retry)
                .await
                .with_context(|| {
                    format!("the old session in {pane} went to the background and may still run; no new session started")
                })?;
            left.extend(more);
            close_list(sock, pane, w).await?;
            closed = true;
        }
        if !answered {
            match screen(sock, pane).await {
                Ok(t) if exit_dialog(&t) && exit_chosen(&t) => {
                    match keys(sock, pane, &["enter"]).await {
                        Ok(_) => {
                            answered = true;
                            tell_step(
                                steps,
                                Step::ExitSent {
                                    dialog_answered: true,
                                },
                            );
                        }
                        Err(e) => eprintln!(
                            "agent-fleet: rotate: answer the exit dialog in {pane}: {e:#}"
                        ),
                    }
                }
                Ok(_) => {}
                Err(e) if !unread => {
                    unread = true;
                    eprintln!("agent-fleet: rotate: read {pane}'s screen: {e:#}");
                }
                Err(_) => {}
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            let why = failed
                .as_ref()
                .map(|e| format!("; herdr's last answer: {e}"));
            let why = why.unwrap_or_default();
            // A dialog it could not answer goes back to the old session, which keeps the role.
            let dialog = matches!(screen(sock, pane).await, Ok(t) if exit_dialog(&t));
            if dialog || now >= cap {
                bail!(
                    "the old session in {pane} did not leave after /exit; no new session started{why}"
                );
            }
            if !told {
                told = true;
                tell_step(steps, Step::Stalled { since: Utc::now() });
                if let Some(tx) = late {
                    let _ = tx.send(format!(
                        "the old session in {pane} did not leave within {} min of /exit{why}; the new session starts once it does (waiting up to {} h)",
                        w.exit.as_secs() / 60,
                        w.gone.as_secs() / 3600
                    ));
                }
            }
        }
        // Past the exit wait the session may take hours: look every retry, not ten times a second.
        let pause = match told {
            true => w.retry,
            false => Duration::from_millis(100),
        };
        tokio::time::sleep(pause).await;
    }
}

/// Whether the exit dialog is what `pane` shows: its session is still there.
pub(crate) async fn exit_dialog_open(sock: &Mux, pane: &str) -> bool {
    matches!(screen(sock, pane).await, Ok(t) if exit_dialog(&t))
}

/// A rotation that failed after the old session left: `pane` is at its shell with no
/// coordinator, and nobody holds the role to read a tell about it.
#[derive(Debug)]
pub struct AtShell(pub String);

impl std::fmt::Display for AtShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AtShell {}

/// The standing leads, who hear of a rotation that left no coordinator: every domain-lead that
/// is up.
pub fn standing_leads(s: &State) -> Vec<String> {
    s.roles
        .iter()
        .filter(|(id, r)| r.level == Level::DomainLead && s.agents.contains_key(id))
        .map(|(id, _)| id.clone())
        .collect()
}

/// Who hears that a rotation failed. While the old session stays, the coordinator channel is
/// that session. Once the pane is at its shell the standing leads can act now, and the
/// coordinator copy waits for the role's next holder so the restart instructions are not lost.
pub fn failure_recipients(s: &State, at_shell: bool) -> Vec<String> {
    if !at_shell {
        return vec![COORDINATOR.into()];
    }
    let mut out = standing_leads(s);
    if !out.iter().any(|to| to == COORDINATOR) {
        out.push(COORDINATOR.into());
    }
    out
}

/// Ends the session at rest in `pane` for good, as the first half of a swap: `/exit`, its
/// dialog answered, and nothing left to wait for past the exit wait.
pub(crate) async fn ask_exit(sock: &Mux, pane: &str) -> Result<()> {
    herdr_call(
        sock,
        "agent.prompt",
        json!({ "target": pane, "text": "/exit" }),
    )
    .await
    .context("ask it to /exit")?;
    Ok(())
}

/// The waits of [`await_exit`] and [`end_moved`]: a turn or an exit is waited for once.
fn once() -> Waits {
    let (exit, retry) = match cfg!(test) {
        true => (Duration::from_millis(300), Duration::from_millis(50)),
        false => (Duration::from_secs(5 * 60), WAITS.retry),
    };
    Waits {
        exit,
        retry,
        gone: Duration::ZERO,
        ..WAITS
    }
}

/// Waits for the session in `pane`, asked to `/exit`, to leave, and answers its exit dialog.
/// What had to be left of it comes back; [`AtShell`]: it ended, and the pane still shows its
/// list of sessions.
pub(crate) async fn await_exit(
    sock: &Mux,
    pane: &str,
    kind: &str,
    held: Option<&Held>,
) -> Result<Vec<String>> {
    leave(sock, pane, kind, held, &once(), None, None).await
}

/// Ends the session of `held` that the program moved to the background, its pane only viewing
/// it, and closes the program's list there; [`AtShell`] as of [`await_exit`].
pub(crate) async fn end_moved(sock: &Mux, pane: &str, held: &Held) -> Result<Vec<String>> {
    let w = once();
    let left = ended::finish_off(held, false, w.exit, w.retry).await?;
    close_list(sock, pane, &w).await?;
    Ok(left)
}

/// Ends what is left of `held` once its pane is at the shell, and proves that nothing holds the
/// conversation.
pub(crate) async fn end_left(held: &Held) -> Result<Vec<String>> {
    let w = once();
    ended::finish_off(held, true, w.exit, w.retry).await
}

async fn swap(
    sock: &Mux,
    pane: &str,
    name: &str,
    start: &[String],
    w: &Waits,
    watch: FinishWatch<'_>,
) -> Result<Option<String>> {
    let FinishWatch {
        late,
        steps,
        folder,
        tells,
        data,
        old,
    } = watch;
    // Noted while the pane surely holds it: it may be moved to the background during the wait
    // below, and then the pane tells no session at all (#2409). The capture after the wait is
    // the one that decides and says why it failed.
    let early = match data {
        Some(_) => ended::capture(sock, pane).await.ok().flatten(),
        None => None,
    };
    if let (Some(data), Some(held)) = (data, &early) {
        ended::unproved::add(data, held).context(
            "note the old session; it was not told to exit and is still the coordinator",
        )?;
    }
    // A doorbell can start a turn between the wait and `/exit`: rest again until the session is
    // seen at rest, so `/exit` is not queued behind a long turn.
    let mut resting = false;
    let mut kind = String::new();
    for _ in 0..REST_TRIES {
        herdr_call(
            sock,
            "agent.wait",
            json!({ "target": pane, "until": ["idle", "done"], "timeout_ms": 600_000 }),
        )
        .await
        .context("the old session never ended its turn; it is still the coordinator")?;
        let got = herdr_call(sock, "agent.get", json!({ "target": pane })).await?;
        let status = got["agent"]["agent_status"].as_str().unwrap_or_default();
        if matches!(status, "idle" | "done") {
            got["agent"]["agent"]
                .as_str()
                .unwrap_or_default()
                .clone_into(&mut kind);
            resting = true;
            break;
        }
    }
    if !resting {
        bail!("the old session in {pane} never stayed at rest; it is still the coordinator");
    }
    // The turn's end may be an hour after the first check.
    if let Some(folder) = folder {
        folder_reachable(sock, pane, folder.path, crate::setup::ROTATES_TO)
            .await
            .context("the old session was not told to exit; it is still the coordinator")?;
    }
    // A list of sessions has no input box: nothing is typed there, so there is none to clear.
    let shown = screen(sock, pane).await.with_context(|| {
        format!("read {pane} before /exit; the old session was not told to exit and is still the coordinator")
    })?;
    let listed = session_list(Some(&kind), &shown);
    // A person's unsent words hold everything: nothing is begun yet, so nothing to undo.
    if !listed {
        clear_box(sock, pane, &kind, tells, data)
            .await
            .context("the old session was not told to exit; it is still the coordinator")?;
    }
    // What tells this session apart, while the pane still holds it (#2409).
    let held = ended::capture(sock, pane).await.context(
        "tell the old session apart before /exit; it was not told to exit and is still the \
         coordinator",
    )?;
    // Noted before anything could leave its end unproved: this process may die at any step.
    if let (Some(data), Some(held)) = (data, &held) {
        ended::unproved::add(data, held).context(
            "note the old session; it was not told to exit and is still the coordinator",
        )?;
    }
    if let (Some(tell), Some(held)) = (old, held.as_ref().or(early.as_ref())) {
        let _ = tell.send(held.clone());
    }
    // What had to be left of it, said once the new session is up.
    let mut left = Vec::new();
    if held.is_none() {
        left.push(ended::PANE_ONLY.to_string());
    }
    // Moved away during the wait, the pane tells none, or another: the early one is then proved
    // ended beside it.
    let same =
        |a: &Held, b: &Held| (a.pid, a.started, &a.session) == (b.pid, b.started, &b.session);
    let earlier = early
        .as_ref()
        .filter(|e| held.as_ref().is_none_or(|h| !same(h, e)));
    // Already in the background, and the pane only views it: `/exit` would end nothing.
    let moved = match held.as_ref() {
        Some(h) => ended::elsewhere(h).context(
            "tell whether the old session runs in the background; it was not told to exit and \
             is still the coordinator",
        )?,
        None => false,
    };
    // Only a session proved moved to the background is closed with the list on the screen.
    if listed && !moved {
        bail!(
            "{pane} shows the program's list of its sessions, not an input box; nothing was \
             typed there and the old session was not told to exit. Open the coordinator's \
             session there (enter), or close the list, then rotate again"
        );
    }
    // Before `/exit`: an earlier coordinator that this rotation cannot end would leave its
    // successor refused (#2409).
    if let Some(why) = data.and_then(|d| ended::unproved::refusal_beside(d, held.as_ref())) {
        bail!("{why}; the old session was not told to exit and is still the coordinator");
    }
    match held.as_ref().filter(|_| moved) {
        Some(held) => {
            left = ended::finish_off(held, false, w.exit, w.retry)
                .await
                .context("no new session started; the old one is still the coordinator")?;
            close_list(sock, pane, w).await?;
        }
        None => {
            // Looked at again under the lock: a doorbell may have landed meanwhile (#2714).
            let _typing = typing(data)
                .await
                .context("the old session was not told to exit; it is still the coordinator")?;
            if crate::stuck::in_box(sock, pane, &kind).await?.is_some() {
                bail!(
                    "its input box holds unsent text in {pane}; the old session was not told \
                     to exit and is still the coordinator"
                );
            }
            // The last moment at which a refusal leaves the old one in its seat: a session that
            // began under its name since the look above would stop the start (#3163).
            if let Some(held) = &held
                && ended::elsewhere(held).context(
                    "look once more for another session of it; it was not told to exit and is \
                     still the coordinator",
                )?
            {
                bail!(
                    "the old session moved to the background meanwhile; it was not told to exit \
                     and is still the coordinator"
                );
            }
            herdr_call(
                sock,
                "agent.prompt",
                json!({ "target": pane, "text": "/exit" }),
            )
            .await
            .context("ask the old session to /exit; it is still the coordinator")?;
        }
    }
    tell_step(
        steps,
        Step::ExitSent {
            dialog_answered: false,
        },
    );
    let ended_in_leave = leave(sock, pane, &kind, held.as_ref(), w, late, steps).await;
    if let Err(e) = ended_in_leave.map(|more| left.extend(more)) {
        // The old session is proved gone: this one goes to the standing leads as it is.
        if e.is::<AtShell>() {
            return Err(e);
        }
        // Leave the pane usable: a dialog still up would hold every later prompt.
        let (tail, esc) = match screen(sock, pane).await {
            Ok(t) => {
                let esc = match exit_dialog(&t) {
                    false => String::new(),
                    true => match keys(sock, pane, &["esc"]).await {
                        Ok(_) => "; its exit dialog got esc".into(),
                        Err(k) => format!("; its exit dialog is still up, esc failed: {k:#}"),
                    },
                };
                let lines: Vec<_> = t.trim_end().lines().collect();
                (lines[lines.len().saturating_sub(12)..].join("\n"), esc)
            }
            Err(r) => (format!("(unreadable: {r:#})"), String::new()),
        };
        bail!("{e:#}{esc}; the pane's screen ended:\n{tail}");
    }
    left.extend(still_ended(held.as_ref(), pane, w).await?);
    left.extend(still_ended(earlier, pane, w).await?);
    if let Err(e) = tell_step_proved(steps, Step::OldGone).await {
        return Err(AtShell(format!(
            "{e:#}; the old session is already gone from {pane}; inspect the pane and the rotation state before starting its replacement"
        ))
        .into());
    }
    // From here the old session is gone: every failure says so and how to start the new one.
    // herdr can answer `timeout` while the session is still starting, and a retry then
    // `agent_pane_busy` (#411): after each failed try, an agent in the pane is the start that
    // worked.
    let mut last = String::new();
    let mut probe = Ok(false);
    // Only before the first try: after a try herdr timed out on, the new session holds the
    // foreground, and the busy path below names it.
    shell_back(sock, pane, w.shell).await;
    let elsewhere = match folder {
        Some(folder) => move_or_say(sock, pane, folder, CD_WAIT.min(w.shell)).await,
        None => None,
    };
    // Those waits can take minutes, and a session may have begun meanwhile: look once more.
    left.extend(still_ended(held.as_ref(), pane, w).await?);
    left.extend(still_ended(earlier, pane, w).await?);
    left.extend(held.as_ref().and_then(ended::unseen).map(str::to_string));
    // The old one is proved ended, so its notes go. The very last look is the gate every other
    // start asks: any note left that still runs refuses.
    if let Some(data) = data {
        for proved in [held.as_ref(), earlier].into_iter().flatten() {
            if let Err(e) = ended::unproved::remove(data, proved) {
                eprintln!("agent-fleet: rotate: {e:#}");
            }
        }
        if let Some(why) = ended::unproved::refusal(data) {
            return Err(AtShell(format!(
                "the old session left {pane}; no new session started: {why}"
            ))
            .into());
        }
    }
    let elsewhere = elsewhere.into_iter().chain(left).collect::<Vec<_>>();
    let elsewhere = (!elsewhere.is_empty()).then(|| elsewhere.join("; "));
    for try_n in 1..=START_TRIES {
        tell_step(
            steps,
            Step::Starting {
                tries: try_n as u32,
            },
        );
        match tokio::process::Command::new(&start[0])
            .args(&start[1..])
            .output()
            .await
        {
            Ok(out) if out.status.success() => {
                named(sock, pane, name).await?;
                return Ok(elsewhere);
            }
            Ok(out) => {
                // herdr's CLI may answer its error on stdout.
                let said = match String::from_utf8_lossy(&out.stderr).trim() {
                    "" => String::from_utf8_lossy(&out.stdout).trim().to_string(),
                    e => e.to_string(),
                };
                last = format!("{}: {said}", out.status)
            }
            Err(e) => last = format!("run {}: {e}", start[0]),
        }
        tokio::time::sleep(w.retry).await;
        // A busy pane is no shell to start in: another try only answers busy again, so wait for
        // herdr to see what runs there.
        let busy = last.contains("agent_pane_busy");
        let deadline = tokio::time::Instant::now() + if busy { w.seen } else { Duration::ZERO };
        loop {
            probe = holds_agent(sock, pane).await;
            if let Ok(true) = probe {
                eprintln!(
                    "agent-fleet: rotate: the start answered {last}, but {pane} holds the new session"
                );
                named(sock, pane, name).await?;
                return Ok(elsewhere);
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(w.retry).await;
        }
        if busy {
            bail!(AtShell(format!(
                "{} answered {last}, and herdr sees no agent in {pane} after {}s{}; do not start another session there: look at the pane, and if the coordinator runs in it, name it with: herdr agent rename {pane} {name}",
                start[0],
                w.seen.as_secs(),
                unread(&probe),
            )));
        }
    }
    let state = match &probe {
        Ok(_) => format!("{pane} is at its shell with no coordinator"),
        Err(_) => format!("{pane}'s state is unknown{}", unread(&probe)),
    };
    Err(AtShell(format!(
        "{} failed {START_TRIES} times ({last}); {state}",
        start[0],
    ))
    .into())
}

/// Wait up to `wait` for `pane`'s shell to be its foreground process group, as herdr requires
/// of a pane it starts an agent in. Past the wait, or when herdr cannot say, the start is tried
/// anyway and reports what herdr answers.
pub(crate) async fn shell_back(sock: &Mux, pane: &str, wait: Duration) {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match herdr_call(sock, "pane.process_info", json!({ "pane_id": pane })).await {
            Ok(got) => {
                let info = &got["process_info"];
                if info["shell_pid"].as_u64().is_some()
                    && info["shell_pid"] == info["foreground_process_group_id"]
                {
                    return;
                }
            }
            Err(e) => {
                eprintln!("agent-fleet: rotate: read {pane}'s processes: {e:#}");
                return;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            eprintln!(
                "agent-fleet: rotate: {pane}'s shell is not back in its foreground after {}s; starting anyway",
                wait.as_secs()
            );
            return;
        }
        tokio::time::sleep((wait / 10).min(Duration::from_millis(500))).await;
    }
}

/// `[coordinator] cwd` as both coordinator starts use it (#1828): resolved, a folder this user
/// can enter. `None` when the key is not set.
pub fn coordinator_folder(cfg_dir: &Path) -> Result<Option<PathBuf>> {
    let Some(dir) = crate::fleet_config::coordinator_config(cfg_dir)?.cwd else {
        return Ok(None);
    };
    let what = || format!("coordinator.cwd {}", dir.display());
    let real = std::fs::canonicalize(&dir).with_context(what)?;
    if !real.is_dir() {
        bail!("{}: not a folder", what());
    }
    rustix::fs::access(&real, rustix::fs::Access::EXEC_OK)
        .map_err(std::io::Error::from)
        .with_context(|| format!("{}: cannot be entered", what()))?;
    Ok(Some(real))
}

/// Where `pane`'s shell stands, as the OS says, and whether it is what runs in the foreground.
async fn pane_shell(sock: &Mux, pane: &str) -> Result<(PathBuf, bool)> {
    let got = herdr_call(sock, "pane.process_info", json!({ "pane_id": pane })).await?;
    let info = &got["process_info"];
    let pid = info["shell_pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .with_context(|| format!("no shell pid for {pane} in {got}"))?;
    let cwd = crate::scan::cwd_of(pid)
        .with_context(|| format!("where {pane}'s shell (pid {pid}) stands cannot be read"))?;
    Ok((
        cwd.into(),
        info["foreground_process_group_id"].as_u64() == Some(u64::from(pid)),
    ))
}

/// Brings `pane`'s shell into `folder` (resolved) and confirms it. Types only into a shell that
/// is in the pane's foreground, so nothing running there is sent the line.
pub(crate) async fn enter_folder(
    sock: &Mux,
    pane: &str,
    folder: &Path,
    wait: Duration,
) -> Result<()> {
    let (at, at_prompt) = pane_shell(sock, pane).await?;
    if at == folder {
        return Ok(());
    }
    if !at_prompt {
        bail!("{pane} is not at a shell prompt; nothing was typed there");
    }
    let line = cd_line(folder);
    let typed = json!({ "pane_id": pane, "text": line, "keys": ["enter"] });
    herdr_call(sock, "pane.send_input", typed)
        .await
        .with_context(|| format!("type `{line}` into {pane}"))?;
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        tokio::time::sleep((wait / 20).min(Duration::from_millis(200))).await;
        let (at, at_prompt) = pane_shell(sock, pane).await?;
        if at == folder && at_prompt {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "{pane}'s shell did not get to {} within {}s of `{line}`; it stands in {}",
                folder.display(),
                wait.as_secs(),
                at.display()
            );
        }
    }
}

fn cd_line(folder: &Path) -> String {
    format!(
        "cd -- {}",
        crate::cmdline::sh_quote(&folder.to_string_lossy())
    )
}

/// How long a typed `cd` has to take effect.
pub const CD_WAIT: Duration = Duration::from_secs(30);

/// Everything that can be proved while the old session still holds `pane`: it is refused here,
/// before the session is told to exit, so no coordinator is lost.
pub async fn folder_reachable(sock: &Mux, pane: &str, folder: &Path, program: &str) -> Result<()> {
    if !folder.is_dir() {
        bail!("coordinator.cwd {} is no folder any more", folder.display());
    }
    if crate::program::start::claude_setup(program) && crate::lean::root_would_ask_trust(folder) {
        bail!(
            "claude does not trust {}: run `{}` once and accept, then try again",
            folder.display(),
            crate::lean::root_trust_command(folder)
        );
    }
    pane_shell(sock, pane)
        .await
        .with_context(|| format!("coordinator.cwd: cannot confirm a move of {pane}'s shell"))?;
    Ok(())
}

/// The folder a rotation puts the new session in, and the prompt file it starts from.
#[derive(Clone, Copy)]
pub struct Folder<'a> {
    pub path: &'a Path,
    pub prompt: &'a Path,
}

/// The replacement starts where the shell stands when the `cd` fails: a coordinator in the old
/// folder beats none (#1828). Its prompt says so; the answer is the text of the one BLOCKED.
async fn move_or_say(sock: &Mux, pane: &str, folder: Folder<'_>, wait: Duration) -> Option<String> {
    let why = enter_folder(sock, pane, folder.path, wait).await.err()?;
    let stands = match pane_shell(sock, pane).await {
        Ok((at, _)) => at.display().to_string(),
        Err(_) => "a folder that cannot be read".into(),
    };
    let said = format!(
        "the coordinator stands in {stands}, not in {} as `[coordinator] cwd` asks: {why:#}",
        folder.path.display()
    );
    let note = format!("\n\n## Your folder\n\nRotation note: {said}.\n");
    let appended = std::fs::OpenOptions::new()
        .append(true)
        .open(folder.prompt)
        .and_then(|mut f| std::io::Write::write_all(&mut f, note.as_bytes()));
    if let Err(e) = appended {
        eprintln!("agent-fleet: rotate: add the folder note to the prompt: {e}");
    }
    Some(said)
}

/// Whether herdr describes an agent in `pane`; a pane at its shell is `agent_not_found` or, when
/// named, described with no agent in it.
pub(crate) async fn holds_agent(sock: &Mux, pane: &str) -> Result<bool> {
    match herdr_call(sock, "agent.get", json!({ "target": pane })).await {
        Ok(got) if got.get("agent").is_none() => {
            bail!("herdr described {pane} without its agent: {got}")
        }
        Ok(got) => Ok(running_agent(&got).is_some()),
        Err(e) if format!("{e:#}").contains("agent_not_found") => Ok(false),
        Err(e) => Err(e),
    }
}

/// Whether the pane is proved empty enough to call the failure at-shell. An unread pane is not:
/// the safe assumption is that the old coordinator may still be there.
pub async fn pane_at_shell(sock: &Mux, pane: &str) -> bool {
    matches!(holds_agent(sock, pane).await, Ok(false))
}

/// The last failed read of the pane, for the error that reports its state.
fn unread(probe: &Result<bool>) -> String {
    match probe {
        Err(e) => format!(" (herdr could not read it: {e:#})"),
        Ok(_) => String::new(),
    }
}

/// herdr starts the agent unnamed in a pane at its shell (#402): name it, or its tells are
/// signed by the pane id.
pub(crate) async fn named(sock: &Mux, pane: &str, name: &str) -> Result<()> {
    let named = json!({ "target": pane, "name": name });
    if let Err(e) = herdr_call(sock, "agent.rename", named).await {
        eprintln!(
            "agent-fleet: rotate: name {pane} {name}: {e:#}; run: herdr agent rename {pane} {name}"
        );
    }
    Ok(())
}

/// Whether `screen` shows claude's "Background work is running" dialog, which `/exit` raises
/// while a scheduled task or a background job lives. Its own lines, not the words in prose, and
/// at the bottom of the screen: a copy quoted above the prompt (a tell, this issue) is not it.
/// The footer's case changes between claude versions.
pub(crate) fn exit_dialog(screen: &str) -> bool {
    let bottom = screen
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(3);
    if !bottom.into_iter().any(|l| {
        l.trim()
            .eq_ignore_ascii_case("Enter to confirm · Esc to cancel")
    }) {
        return false;
    }
    let line = |want: &str| {
        screen
            .lines()
            .any(|l| l.trim().trim_start_matches('❯').trim() == want)
    };
    line("Background work is running") && line("1. Exit and stop tasks")
}

/// Whether the dialog's cursor is on option 1, so `enter` exits and stops the tasks rather than
/// staying or moving them to the background.
fn exit_chosen(screen: &str) -> bool {
    screen.lines().any(|l| {
        l.trim()
            .strip_prefix('❯')
            .is_some_and(|r| r.trim() == "1. Exit and stop tasks")
    })
}

/// The pane at its shell is not proof for a program that can move a session away from it: asked
/// of its records, and what the program moved on is ended. What had to be left comes back.
async fn still_ended(held: Option<&Held>, pane: &str, w: &Waits) -> Result<Vec<String>> {
    let Some(held) = held.filter(|h| ended::ask(h, true) != ended::Answer::Ended) else {
        return Ok(Vec::new());
    };
    let left = ended::finish_off(held, true, w.exit, w.retry)
        .await
        .map_err(|e| {
            AtShell(format!(
                "the old session left {pane}, but its conversation may still run; no new session \
                 started, so that there are never two: {e:#}. Look with: claude agents"
            ))
        })?;
    Ok(left)
}

/// Closes a program's list of sessions, back to the pane's shell: `ctrl+c` twice, once more if
/// the program is still there after `w.retry`.
async fn close_list(sock: &Mux, pane: &str, w: &Waits) -> Result<()> {
    for _ in 0..2 {
        keys(sock, pane, &["ctrl+c", "ctrl+c"])
            .await
            .with_context(|| format!("close the list of sessions in {pane}"))?;
        let deadline = tokio::time::Instant::now() + w.retry;
        while tokio::time::Instant::now() < deadline {
            // Not by the screen: the list's lines stay above the shell's prompt.
            match herdr_call(sock, "agent.get", json!({ "target": pane })).await {
                Ok(got) if running_agent(&got).is_none() => return Ok(()),
                Err(e) if format!("{e:#}").contains("agent_not_found") => return Ok(()),
                Ok(_) | Err(_) => {}
            }
            tokio::time::sleep((w.retry / 20).max(Duration::from_millis(1))).await;
        }
    }
    // Only ever closed after the old session was ended, so nobody holds the role: the leads hear.
    Err(AtShell(format!(
        "the old session has ended, but {pane} still shows the program's list of sessions, and no \
         new session started there: ctrl+c twice closes it"
    ))
    .into())
}

/// The lock the host types under, taken by this process. `None` with no data folder or a lock
/// file that cannot be used; an error when the host keeps it past the wait.
async fn typing(data: Option<&Path>) -> Result<Option<crate::lock::Held>> {
    let Some(data) = data else { return Ok(None) };
    let wait = match cfg!(test) {
        true => Duration::from_millis(300),
        false => Duration::from_secs(30),
    };
    let path = data.join(crate::lock::TYPING);
    match crate::lock::lock_within(&path, wait, Duration::from_millis(50)).await {
        Ok(Some(held)) => Ok(Some(held)),
        Ok(None) => bail!("the fleet's host is typing into a pane"),
        Err(e) => {
            eprintln!("agent-fleet: rotate: typing without the lock file: {e:#}");
            Ok(None)
        }
    }
}

/// Makes sure nothing stands in the input box before `/exit` is typed there: a doorbell of the
/// fleet whose Enter did not land is sent and its turn waited out, anything else is refused.
async fn clear_box(
    sock: &Mux,
    pane: &str,
    kind: &str,
    tells: Option<&std::collections::BTreeSet<String>>,
    data: Option<&Path>,
) -> Result<()> {
    // Held over the look and the Enter, never over the turn that follows.
    let lock = typing(data).await?;
    let text = match crate::stuck::in_box(sock, pane, kind).await? {
        None => return Ok(()),
        Some(InBox::SessionList) => bail!("{pane} shows the program's list of sessions"),
        Some(InBox::Text(text)) => text,
    };
    if !crate::tell::our_ring(&text, |id| tells.is_some_and(|t| t.contains(id))) {
        bail!("its input box holds unsent text in {pane}");
    }
    keys(sock, pane, &["enter"]).await?;
    drop(lock);
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    herdr_call(
        sock,
        "agent.wait",
        json!({ "target": pane, "until": ["idle", "done"], "timeout_ms": 600_000 }),
    )
    .await?;
    if crate::stuck::in_box(sock, pane, kind).await?.is_some() {
        bail!("a doorbell of the fleet still stands unsent in {pane}");
    }
    Ok(())
}

async fn screen(sock: &Mux, pane: &str) -> Result<String> {
    let got = read_visible(sock, pane).await?;
    match got["read"]["text"].as_str() {
        Some(t) => Ok(t.to_string()),
        None => bail!("no read.text in herdr's reply {got}"),
    }
}

async fn keys(sock: &Mux, pane: &str, ks: &[&str]) -> Result<serde_json::Value> {
    herdr_call(
        sock,
        "agent.send_keys",
        json!({ "target": pane, "keys": ks }),
    )
    .await
}

// ---------- the context-driven rotation trigger ----------

#[cfg(test)]
use crate::context_snapshot::context_file;
pub use crate::context_snapshot::{fresh_context, read_context, store_context};
pub(crate) use crate::state::SNAPSHOT_FRESH;

/// The rotating session is done: its snapshot, which outlives it until the fresh session's
/// first statusline, must never nudge that fresh session (#414).
pub fn retire_session(data_dir: &Path, agent: &str) {
    if let Some(snap) = read_context(data_dir, agent) {
        crate::signal::remember(&data_dir.join(NUDGED), &snap.session);
    }
}

/// How old a snapshot may be to name the running session: the fleet's status line runs at least
/// once a minute, and an older snapshot may be of a session `/clear` ended.
const RUNNING_MAX: chrono::Duration = chrono::Duration::minutes(3);

/// The session `agent`'s own statusline names, for a claude herdr knows no session of (#1271):
/// one started without herdr's hook. Never one of an earlier life or a cleared one.
pub fn running_session(
    state: &State,
    data_dir: &Path,
    agent: &str,
    now: DateTime<Utc>,
) -> Option<String> {
    let up = state.session_of(agent)?;
    let dropped = state.context_dropped.get(agent);
    read_context(data_dir, agent)
        .filter(|c| {
            now - c.read_at <= RUNNING_MAX
                && c.read_at >= State::ulid_ts(&up)
                && dropped.and_then(|d| d.session.as_ref()) != Some(&c.session)
        })
        .map(|c| c.session)
}

/// #458: every known context size: the wire's (`State.context`, from the hosts' `agent.usage`),
/// and the fresh local statusline snapshot of an agent of this host the wire has none for yet
/// (before its host's next usage scan).
pub fn context_sizes(
    state: &State,
    host: &str,
    data_dir: &Path,
    now: DateTime<Utc>,
) -> BTreeMap<String, crate::state::ContextSize> {
    let mut sizes = state.context.clone();
    for (id, a) in &state.agents {
        if a.host != host || sizes.contains_key(id) {
            continue;
        }
        let dropped = state
            .context_dropped
            .get(id)
            .and_then(|c| c.session.as_ref());
        if let Some(c) = fresh_context(data_dir, id, now).filter(|c| dropped != Some(&c.session)) {
            sizes.insert(
                id.clone(),
                crate::state::ContextSize {
                    tokens: c.tokens,
                    session: Some(c.session),
                    at: c.read_at,
                },
            );
        }
    }
    sizes
}

/// A lead that has just been handed over is not asked again this soon (#2506).
pub const LEAD_PAUSE: chrono::Duration = chrono::Duration::hours(3);

/// How long an ask holds every other lead back: one that ignores it does not stop the rest.
pub const LEAD_HOLD: chrono::Duration = chrono::Duration::hours(1);

/// A domain-lead the host asks to write its handover and hand itself to a fresh session.
#[derive(Debug, PartialEq)]
pub struct LeadAsk {
    pub agent: String,
    pub why: String,
    pub session: String,
}

/// The `ref` of a lead's `ROTATE` tell: one per program session, so a fresh session that grows
/// past the threshold is asked again.
pub fn lead_rotate_ref(session: &str) -> String {
    format!("rotate:{session}")
}

/// The session an ask of lead `id` is for: the program's own, as its context size names it, else
/// the one of its `agent.up`. The ask is written with it and looked for with it.
pub fn lead_ask_session(
    state: &State,
    id: &str,
    size: Option<&crate::state::ContextSize>,
) -> String {
    size.and_then(|c| c.session.clone())
        .or_else(|| state.session_of(id))
        .unwrap_or_default()
}

/// The threshold of lead `id`: what its repository sets, else `machine`'s.
pub fn lead_limit(
    state: &State,
    id: &str,
    machine: u64,
    checkouts: &BTreeMap<String, std::path::PathBuf>,
) -> u64 {
    state
        .spawn_of(id)
        .and_then(|sp| checkouts.get(&sp.request.repo))
        .and_then(|c| crate::fleet_config::repo_rotate_at_tokens(c))
        .unwrap_or(machine)
}

/// Why `id` is worn out by compactions: `stuck::COMPACTIONS` of them in this session and its turn
/// over. A new session starts at none. One rule for the coordinator and the leads.
fn compacted_out(state: &State, id: &str) -> Option<String> {
    let a = state.agents.get(id)?;
    let at_rest = matches!(
        a.state,
        crate::event::AgentState::Idle | crate::event::AgentState::Done
    );
    state
        .compactions
        .get(id)
        .filter(|c| c.count >= crate::stuck::COMPACTIONS && at_rest)
        .map(|c| format!("your context was compacted {} times this session", c.count))
}

/// The latest ask of `id` to hand itself over: when, and its `ref`.
fn last_ask<'a>(events: &'a [crate::event::Event], id: &str) -> Option<(DateTime<Utc>, &'a str)> {
    events.iter().rev().find_map(|e| match &e.body {
        crate::event::Body::Known(crate::event::Known::MsgSent(m))
            if m.to == id && m.kind == "ROTATE" && m.reference.starts_with("rotate:") =>
        {
            Some((e.ts, m.reference.as_str()))
        }
        _ => None,
    })
}

fn is_lead(state: &State, id: &str) -> bool {
    state
        .roles
        .get(id)
        .is_some_and(|r| r.level == crate::event::Level::DomainLead)
}

/// A lead that read the ask to hand itself over has this long before its host may do it.
pub const FORCE_AFTER: chrono::Duration = LEAD_HOLD;

/// And it must have rested this long at the moment.
pub const FORCE_REST: chrono::Duration = chrono::Duration::minutes(15);

/// The ask a lead read, by its two times.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LeadRead {
    /// When the ask was sent. The `.still` mark and the start of the rest are held against
    /// this: the hook that ends the turn writes the mark before it marks the ask read, and the
    /// host sees the rest on its own, so either can be a little earlier than `read`.
    pub sent: DateTime<Utc>,
    /// When it read it: the hour of [`FORCE_AFTER`] starts here.
    pub read: DateTime<Utc>,
}

/// Why the log forbids handing lead `id` over by force (#2506): the ask read, at rest since it
/// was sent, no answer and no person's words unread, no person's words within the hour. `Ok`:
/// the first read ask of this session. An ask sent before the lead's present spawn was asked
/// for is its predecessor's (#2847): the old size can still stand under the name.
pub fn force_refusal(
    state: &State,
    id: &str,
    size: Option<&crate::state::ContextSize>,
    now: DateTime<Utc>,
) -> Result<LeadRead, &'static str> {
    use crate::tell::MailState;
    let Some(a) = state.agents.get(id) else {
        return Err("it is not up");
    };
    // #1382: its pane is a person's, and only whoever took it in answers for closing it.
    if state.adopted(id) {
        return Err("it was started by hand, so its host does not hand it over itself");
    }
    let Some(size) = size else {
        return Err("its context size cannot be read");
    };
    let asked = lead_rotate_ref(&lead_ask_session(state, id, Some(size)));
    let spawned = state.spawn_of(id).map(|sp| sp.since);
    let read = state
        .mail
        .values()
        .filter(|m| m.msg.to == id && m.msg.kind == "ROTATE" && m.msg.reference == asked)
        .filter(|m| spawned.is_none_or(|at| m.msg.since >= at))
        .filter_map(|m| match m.state() {
            MailState::Read { at, .. } => Some(LeadRead {
                sent: m.msg.since,
                read: *at,
            }),
            _ => None,
        })
        .min_by_key(|r| r.read);
    let Some(ask) = read else {
        return Err("it has not read the ask to hand itself over");
    };
    let at_rest = matches!(
        a.state,
        crate::event::AgentState::Idle | crate::event::AgentState::Done
    );
    if !at_rest || a.since < ask.sent || now - a.since < FORCE_REST || now - ask.read < FORCE_AFTER
    {
        return Err("it has not been at rest since it read the ask");
    }
    let mine = |to: &str| to == id || state.recipient(to) == Some(id);
    for m in state.mail.values().filter(|m| mine(&m.msg.to)) {
        let persons = m.msg.from.starts_with("human:");
        if persons && now - m.msg.since < chrono::Duration::hours(1) {
            return Err("a person spoke to it within the hour");
        }
        if matches!(m.state(), MailState::Sent | MailState::Delivered { .. })
            && (persons || ["ANSWER", "APPROVED", "DECISION"].contains(&m.msg.kind.as_str()))
        {
            return Err("it has an answer it has not read");
        }
    }
    Ok(ask)
}

/// The domain-leads on `host` that are past their `limit` or worn out by compactions and have a
/// spawn a handoff may move.
pub fn leads_worn(
    state: &State,
    sizes: &BTreeMap<String, crate::state::ContextSize>,
    host: &str,
    limit: &dyn Fn(&str) -> u64,
) -> Vec<String> {
    let worn = |id: &str| {
        sizes.get(id).is_some_and(|c| c.tokens >= limit(id)) || compacted_out(state, id).is_some()
    };
    state
        .agents
        .iter()
        .filter(|(id, a)| {
            a.host == host
                && is_lead(state, id)
                && state.coordinator() != Some(id.as_str())
                && state.spawn_of(id).is_some_and(|sp| {
                    crate::handoff::may_request(&sp.handoff, crate::handoff::Why::Worn)
                })
                && worn(id)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// Whether a lead's handover is open anywhere on the hub: its replacement is asked for and has
/// not come or failed. The coordinator is not asked meanwhile.
pub fn lead_handover_open(state: &State) -> bool {
    state.agents.iter().any(|(id, _)| {
        is_lead(state, id)
            && state
                .spawn_of(id)
                .is_some_and(|sp| matches!(sp.handoff, crate::handoff::Handoff::Requested { .. }))
    })
}

/// Whether another lead must wait, over the whole hub: a handover is open, or a lead was asked
/// within `LEAD_HOLD` and has been neither handed over nor refused since.
fn lead_asked(state: &State, events: &[crate::event::Event], now: DateTime<Utc>) -> bool {
    use crate::handoff::Handoff;
    lead_handover_open(state)
        || state.agents.iter().any(|(id, _)| {
            let Some(sp) = state.spawn_of(id).filter(|_| is_lead(state, id)) else {
                return false;
            };
            last_ask(events, id).is_some_and(|(at, _)| {
                let refused = matches!(sp.handoff, Handoff::Failed { at: f, .. } if f > at);
                let handed = matches!(sp.handoff, Handoff::Replaced { .. }) || sp.since > at;
                now - at < LEAD_HOLD && !handed && !refused
            })
        })
}

/// #458, #2506: the domain-leads on `host` (agent ids under `prefix`) that may be asked now, the
/// first to ask first: the host asks the first whose handover the fleet would take (#2791). A
/// lead is due at its `limit` in context tokens, or worn out by compactions. It is asked, never
/// handed over by the host. One lead at a time over the whole hub (`lead_asked`), the one asked
/// longest ago first; the same session is asked again after `RENUDGE`. A lead whose handoff is
/// open, replaced or failed within `RENUDGE`, that was handed over within `LEAD_PAUSE`, or that
/// a rate limit holds is left alone.
pub fn lead_rotations(
    state: &State,
    events: &[crate::event::Event],
    sizes: &BTreeMap<String, crate::state::ContextSize>,
    host: &str,
    prefix: &str,
    limit: &dyn Fn(&str) -> u64,
    now: DateTime<Utc>,
) -> Vec<LeadAsk> {
    if lead_asked(state, events, now) {
        return Vec::new();
    }
    leads_due(state, events, sizes, host, prefix, limit, now)
}

/// [`lead_rotations`] without the rule of one ask at a time.
fn leads_due(
    state: &State,
    events: &[crate::event::Event],
    sizes: &BTreeMap<String, crate::state::ContextSize>,
    host: &str,
    prefix: &str,
    limit: &dyn Fn(&str) -> u64,
    now: DateTime<Utc>,
) -> Vec<LeadAsk> {
    use crate::handoff::{Handoff, Why};
    let due = |id: &str, a: &crate::state::Agent| {
        if a.host != host
            || !id.starts_with(prefix)
            || !is_lead(state, id)
            || state.coordinator() == Some(id)
            || crate::stuck::rate_limited(state, id, now)
        {
            return None;
        }
        // One without a spawn record is due too: no ring can name a command for it, and
        // `doctor` says so (`Here::own_handover_refusal`).
        if let Some(sp) = state.spawn_of(id)
            && (!crate::handoff::may_request(&sp.handoff, Why::Worn)
                || matches!(sp.handoff, Handoff::Failed { at, .. } if now - at < RENUDGE)
                || (sp.request.replaces.is_some() && now - sp.since < LEAD_PAUSE))
        {
            return None;
        }
        let size = sizes.get(id);
        let limit = limit(id);
        let why = size
            .filter(|c| c.tokens >= limit)
            .map(|c| {
                format!(
                    "your context is at {} tokens, past rotate_at_tokens {limit}",
                    c.tokens
                )
            })
            .or_else(|| compacted_out(state, id))?;
        let session = lead_ask_session(state, id, size);
        let asked = last_ask(events, id)
            .is_some_and(|(at, r)| now - at < RENUDGE && r == lead_rotate_ref(&session));
        if asked {
            return None;
        }
        Some(LeadAsk {
            agent: id.to_string(),
            why,
            session,
        })
    };
    let mut asks: Vec<LeadAsk> = state
        .agents
        .iter()
        .filter_map(|(id, a)| due(id, a))
        .collect();
    asks.sort_by_key(|ask| {
        (
            last_ask(events, &ask.agent).map(|(at, _)| at),
            ask.agent.clone(),
        )
    });
    asks
}

/// #2791: the leads of `host` that are due and are not asked, because the handover would be
/// refused, each with why. `doctor` says them, `host.health` carries them, and the host asks the
/// same builder before it rings. None: not looked, as the machine's fleet.toml or its checkouts
/// cannot be read.
pub(crate) fn refused_rotations(
    state: &State,
    host: &str,
    data_dir: &Path,
    machine_dir: &Path,
    now: DateTime<Utc>,
) -> Option<Vec<(String, String)>> {
    let machine = crate::fleet_config::lead_rotate_at_tokens(machine_dir).ok()?;
    // As the host has them: `[repos]` under its `--repo` flags.
    let checkouts = crate::fleet_config::served(data_dir, Some(machine_dir)).ok()?;
    let due = leads_due(
        state,
        &[],
        &context_sizes(state, host, data_dir, now),
        host,
        &format!("agent:{host}/"),
        &|id| lead_limit(state, id, machine, &checkouts),
        now,
    );
    let refused = due
        .into_iter()
        .filter_map(|ask| {
            let here = crate::handoff::Here {
                host,
                session: state
                    .spawn_of(&ask.agent)
                    .map_or("", |sp| sp.request.session.as_str()),
                checkouts: &checkouts,
                config_dir: Some(machine_dir),
            };
            let why = here.own_handover_refusal(state, &ask.agent)?;
            Some((ask.agent, why))
        })
        .collect();
    Some(refused)
}

/// A rotation the host should nudge: which coordinator, and why.
pub struct Due {
    pub agent: String,
    pub why: String,
}

/// #458: a nudge the coordinator did not act on is repeated after this long, or sooner after a
/// later compaction.
pub const RENUDGE: chrono::Duration = chrono::Duration::hours(6);

/// The root coordinator on `host` that should rotate now, if any. Only a claude coordinator
/// rotates; the role holder on another host is that host's business. It is due when its fresh
/// context snapshot reached `threshold` (a session that already rotated never counts), or when
/// it was compacted automatically `stuck::COMPACTIONS` times this incarnation and its turn is
/// over (#458). The rotation file's `Nudged` or `Failed` entry for this incarnation holds it
/// back until a later compaction or `RENUDGE`.
pub fn due(
    state: &State,
    host: &str,
    data_dir: &Path,
    rotation: &Rotation,
    threshold: Option<u64>,
    now: DateTime<Utc>,
) -> Option<Due> {
    let coord = state.coordinator()?;
    let a = state.agents.get(coord)?;
    if a.host != host || !rotates(a.kind.as_deref()) {
        return None;
    }
    let current_session = state.session_of(coord)?;
    let compacted = state.compactions.get(coord);
    if matches!(rotation, Rotation::Rotating { .. }) {
        return None;
    }
    if let Rotation::Nudged { session, at, .. } | Rotation::Failed { session, at, .. } = rotation
        && session == &current_session
        && now - *at < RENUDGE
        && compacted.is_none_or(|c| c.last <= *at)
    {
        return None;
    }
    if let Rotation::Done { session, .. } = rotation
        && session == &current_session
    {
        return None;
    }
    let by_tokens = threshold.and_then(|threshold| {
        let snap = read_context(data_dir, coord)?;
        // A snapshot written before this incarnation's `agent.up` is the previous session's
        // (a coordinator replaced by hand or after a crash): never the fresh one's size (#492).
        let fresh = now - snap.read_at <= SNAPSHOT_FRESH
            && snap.read_at >= State::ulid_ts(&current_session);
        // A session that started a rotation is retired, unless that rotation failed: then it
        // is still the coordinator, and asked again.
        let failed = matches!(
            rotation,
            Rotation::Failed { session, .. } if session == &current_session
        );
        let retired = crate::signal::reported(&data_dir.join(NUDGED), &snap.session) && !failed;
        (fresh && !retired && snap.tokens >= threshold).then(|| {
            format!(
                "your context is at {} tokens, past the fleet.toml threshold of {threshold}",
                snap.tokens
            )
        })
    });
    Some(Due {
        agent: coord.to_string(),
        why: by_tokens.or_else(|| compacted_out(state, coord))?,
    })
}

/// The tell the host sends the coordinator when a rotation is due: write the handover, rotate,
/// end the turn. It joins the coordinator's five-minute digest.
pub fn nudge_tell(due: &Due) -> MsgSent {
    MsgSent {
        to: due.agent.clone(),
        kind: NUDGE_KIND.into(),
        reference: "coordinator-rotate".into(),
        text: format!(
            "Rotate: {}. Write the handover (open asks, in-flight work, decisions pending, \
                standing leads), run `agent-fleet coordinator rotate`, and end the turn.",
            due.why
        ),
        closes: vec![],
        group: None,
        answer_by: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context_snapshot::context_tokens;
    use crate::event::*;
    use crate::host::tests::AT_SHELL;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    fn rt(sec: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000 + sec, 0).unwrap()
    }

    fn idle_rotation() -> Rotation {
        Rotation::Idle { last_attempt: 0 }
    }

    fn start_rotation(attempt: u32, session: &str) -> RotationEvent {
        RotationEvent::Start {
            session: session.into(),
            attempt,
            agent: "agent:h/s/coordinator".into(),
            pid: 4242,
            pid_started: Some(rt(10)),
            started: rt(10),
            handover: "open asks: none".into(),
            pane: "w:1".into(),
        }
    }

    /// The coordinator rotation is one value with one transition table: nudge, start, swap
    /// steps, success. Data belongs to the state that uses it.
    #[test]
    fn rotation_transition_table_walks_the_happy_path() {
        let idle = Rotation::Idle { last_attempt: 0 };
        let nudged = next_rotation(
            &idle,
            &RotationEvent::Nudge {
                session: "up-1".into(),
                at: rt(1),
                why: "context".into(),
            },
        )
        .unwrap();
        assert!(matches!(nudged, Rotation::Nudged { .. }));
        let rotating = next_rotation(&nudged, &start_rotation(1, "up-1")).unwrap();
        let Rotation::Rotating {
            step,
            attempt,
            handover,
            ..
        } = &rotating
        else {
            panic!("not rotating: {rotating:?}");
        };
        assert_eq!(
            (*step, *attempt, handover.as_str()),
            (Step::WaitingRest, 1, "open asks: none")
        );
        let sent = next_rotation(
            &rotating,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::ExitSent {
                    dialog_answered: false,
                },
            },
        )
        .unwrap();
        let gone = next_rotation(
            &sent,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::OldGone,
            },
        )
        .unwrap();
        let starting = next_rotation(
            &gone,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::Starting { tries: 1 },
            },
        )
        .unwrap();
        let done = next_rotation(
            &starting,
            &RotationEvent::Finish {
                attempt: 1,
                session: "up-1".into(),
                new_session: Some("up-2".into()),
            },
        )
        .unwrap();
        assert!(matches!(done, Rotation::Done { attempt: 1, .. }));
    }

    /// A second start, a reused attempt, another session's step and a late failure are all
    /// refused even though each pair of names looks plausible without the attempt/session.
    #[test]
    fn rotation_transition_table_refuses_unlisted_and_late_moves() {
        let idle = Rotation::Idle { last_attempt: 0 };
        let nudged = next_rotation(
            &idle,
            &RotationEvent::Nudge {
                session: "up-1".into(),
                at: rt(1),
                why: "context".into(),
            },
        )
        .unwrap();
        assert!(
            next_rotation(
                &nudged,
                &RotationEvent::Nudge {
                    session: "up-0".into(),
                    at: rt(2),
                    why: "late nudge".into(),
                },
            )
            .is_err(),
            "another session's nudge"
        );
        assert!(
            next_rotation(&nudged, &start_rotation(1, "up-0")).is_err(),
            "another session's start"
        );
        let rotating = next_rotation(&nudged, &start_rotation(1, "up-1")).unwrap();
        assert!(next_rotation(&rotating, &start_rotation(2, "up-1")).is_err());
        assert!(
            next_rotation(
                &rotating,
                &RotationEvent::Step {
                    attempt: 1,
                    session: "up-0".into(),
                    step: Step::OldGone,
                },
            )
            .is_err()
        );
        assert!(
            next_rotation(
                &rotating,
                &RotationEvent::Step {
                    attempt: 0,
                    session: "up-1".into(),
                    step: Step::OldGone,
                },
            )
            .is_err()
        );
        let sent = next_rotation(
            &rotating,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::ExitSent {
                    dialog_answered: false,
                },
            },
        )
        .unwrap();
        let gone = next_rotation(
            &sent,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::OldGone,
            },
        )
        .unwrap();
        let done = next_rotation(
            &gone,
            &RotationEvent::Finish {
                attempt: 1,
                session: "up-1".into(),
                new_session: Some("up-2".into()),
            },
        )
        .unwrap();
        assert!(
            next_rotation(
                &done,
                &RotationEvent::Fail {
                    attempt: 1,
                    session: "up-1".into(),
                    reason: "late stall".into(),
                    at_shell: false,
                    at: rt(20),
                },
            )
            .is_err()
        );
        assert!(
            next_rotation(
                &done,
                &RotationEvent::Nudge {
                    session: "up-1".into(),
                    at: rt(21),
                    why: "late nudge of the rotated session".into(),
                },
            )
            .is_err(),
            "a session whose rotation is done is never nudged again"
        );
        assert!(
            next_rotation(
                &done,
                &RotationEvent::Nudge {
                    session: "up-2".into(),
                    at: rt(22),
                    why: "the fresh session's own context".into(),
                },
            )
            .is_ok(),
            "the fresh session may be nudged for a later rotation"
        );
    }

    /// `Fail`, `ChildGone` and `Finish` are the compare-and-swap of a reader that read the file
    /// earlier: one naming an older attempt or another session leaves the current one alone.
    #[test]
    fn stale_terminal_moves_of_another_attempt_or_session_are_refused() {
        let mut rotating = next_rotation(
            &Rotation::Failed {
                attempt: 1,
                session: "up-1".into(),
                reason: "stall".into(),
                at_shell: false,
                at: rt(5),
            },
            &start_rotation(2, "up-1"),
        )
        .unwrap();
        for step in [
            Step::ExitSent {
                dialog_answered: false,
            },
            Step::OldGone,
        ] {
            rotating = next_rotation(
                &rotating,
                &RotationEvent::Step {
                    attempt: 2,
                    session: "up-1".into(),
                    step,
                },
            )
            .unwrap();
        }
        for (attempt, session) in [(1, "up-1"), (2, "up-0")] {
            let moves = [
                RotationEvent::Fail {
                    attempt,
                    session: session.into(),
                    reason: "late".into(),
                    at_shell: false,
                    at: rt(20),
                },
                RotationEvent::ChildGone {
                    attempt,
                    session: session.into(),
                    reason: "late".into(),
                    at_shell: true,
                    at: rt(20),
                },
                RotationEvent::Finish {
                    attempt,
                    session: session.into(),
                    new_session: Some("up-2".into()),
                },
            ];
            for m in moves {
                assert!(
                    next_rotation(&rotating, &m).is_err(),
                    "{m:?} must not move {rotating:?}"
                );
            }
        }
        assert!(
            matches!(
                next_rotation(
                    &rotating,
                    &RotationEvent::Finish {
                        attempt: 2,
                        session: "up-1".into(),
                        new_session: None,
                    },
                ),
                Ok(Rotation::Done { attempt: 2, .. })
            ),
            "the current attempt still finishes"
        );
    }

    /// A finish before the old session is out is not a rotation: `Finish` while the swap
    /// still waits on the rest or the exit is refused, or two sessions could hold the pane
    /// while the file already says Done.
    #[test]
    fn an_early_finish_is_refused() {
        let rotating = next_rotation(
            &Rotation::Idle { last_attempt: 0 },
            &start_rotation(1, "up-1"),
        )
        .unwrap();
        let finish = RotationEvent::Finish {
            attempt: 1,
            session: "up-1".into(),
            new_session: None,
        };
        assert!(
            next_rotation(&rotating, &finish).is_err(),
            "finish while the swap waits on the rest"
        );
        let sent = next_rotation(
            &rotating,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::ExitSent {
                    dialog_answered: false,
                },
            },
        )
        .unwrap();
        assert!(
            next_rotation(&sent, &finish).is_err(),
            "finish while the old session is still in the pane"
        );
    }

    /// Done is not terminal: the next generation's rotation of the fresh session is a new
    /// attempt, and the step sub-table refuses a skipped or jumped move.
    #[test]
    fn a_done_rotation_accepts_the_next_generation_and_steps_do_not_skip() {
        let rotating = next_rotation(
            &Rotation::Idle { last_attempt: 0 },
            &start_rotation(1, "up-1"),
        )
        .unwrap();
        let gone = next_rotation(
            &rotating,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::ExitSent {
                    dialog_answered: true,
                },
            },
        )
        .and_then(|s| {
            next_rotation(
                &s,
                &RotationEvent::Step {
                    attempt: 1,
                    session: "up-1".into(),
                    step: Step::OldGone,
                },
            )
        })
        .unwrap();
        let done = next_rotation(
            &gone,
            &RotationEvent::Finish {
                attempt: 1,
                session: "up-1".into(),
                new_session: Some("up-2".into()),
            },
        )
        .unwrap();
        let again = next_rotation(&done, &start_rotation(2, "up-2"));
        assert!(
            matches!(again, Ok(Rotation::Rotating { attempt: 2, .. })),
            "the fresh session's own rotation starts: {again:?}"
        );
        assert!(
            next_rotation(&done, &start_rotation(2, "up-1")).is_err(),
            "never again the session that was rotated away"
        );
        assert!(
            next_rotation(
                &rotating,
                &RotationEvent::Step {
                    attempt: 1,
                    session: "up-1".into(),
                    step: Step::OldGone,
                },
            )
            .is_err(),
            "WaitingRest to OldGone skips the exit"
        );
        let starting = next_rotation(
            &gone,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::Starting { tries: 1 },
            },
        )
        .unwrap();
        assert!(
            next_rotation(
                &starting,
                &RotationEvent::Step {
                    attempt: 1,
                    session: "up-1".into(),
                    step: Step::Starting { tries: 3 },
                },
            )
            .is_err(),
            "start tries count up one at a time"
        );
    }

    /// A failure is not terminal for the coordinator: the retry is a new attempt, never a
    /// reuse of the failed one, and a fresh incarnation by hand resets the failure.
    #[test]
    fn rotation_retry_uses_a_new_attempt_and_a_new_incarnation_resets() {
        let rotating = next_rotation(
            &Rotation::Idle { last_attempt: 0 },
            &start_rotation(1, "up-1"),
        )
        .unwrap();
        let failed = next_rotation(
            &rotating,
            &RotationEvent::Fail {
                attempt: 1,
                session: "up-1".into(),
                reason: "old session stayed".into(),
                at_shell: false,
                at: rt(12),
            },
        )
        .unwrap();
        assert!(next_rotation(&failed, &start_rotation(1, "up-1")).is_err());
        assert!(
            next_rotation(&failed, &start_rotation(2, "up-0")).is_err(),
            "another session's retry"
        );
        assert!(
            next_rotation(
                &failed,
                &RotationEvent::NewIncarnation {
                    session: "up-1".into(),
                },
            )
            .is_err(),
            "the same session is not a new incarnation"
        );
        assert!(next_rotation(&failed, &start_rotation(2, "up-1")).is_ok());
        let reset = next_rotation(
            &failed,
            &RotationEvent::NewIncarnation {
                session: "up-2".into(),
            },
        )
        .unwrap();
        assert_eq!(reset, Rotation::Idle { last_attempt: 1 });
    }

    /// If the finish child dies after the new session is already up, the host's observation of
    /// that incarnation completes the rotation instead of trusting the dead child forever.
    #[test]
    fn a_new_incarnation_completes_a_rotation_whose_child_died() {
        let rotating = next_rotation(
            &Rotation::Idle { last_attempt: 0 },
            &start_rotation(1, "up-1"),
        )
        .unwrap();
        let gone = next_rotation(
            &rotating,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::ExitSent {
                    dialog_answered: false,
                },
            },
        )
        .and_then(|s| {
            next_rotation(
                &s,
                &RotationEvent::Step {
                    attempt: 1,
                    session: "up-1".into(),
                    step: Step::OldGone,
                },
            )
        })
        .unwrap();
        let done = next_rotation(
            &gone,
            &RotationEvent::NewIncarnation {
                session: "up-2".into(),
            },
        )
        .unwrap();
        assert!(matches!(
            done,
            Rotation::Done {
                attempt: 1,
                new_session: Some(ref s),
                ..
            } if s == "up-2"
        ));
    }

    /// A host restart can re-up the same claude session before the swap has proved it gone:
    /// that new `agent.up` envelope is a heartbeat, not the rotated incarnation, and must not
    /// complete the rotation while the finish child still waits or the exit is in flight.
    #[test]
    fn a_re_up_before_the_old_session_is_gone_does_not_complete_the_rotation() {
        let rotating = next_rotation(
            &Rotation::Idle { last_attempt: 0 },
            &start_rotation(1, "up-1"),
        )
        .unwrap();
        for step in [
            Step::WaitingRest,
            Step::ExitSent {
                dialog_answered: false,
            },
            Step::Stalled { since: rt(20) },
        ] {
            let mut at_step = rotating.clone();
            if let Rotation::Rotating { step: place, .. } = &mut at_step {
                *place = step;
            }
            assert!(
                next_rotation(
                    &at_step,
                    &RotationEvent::NewIncarnation {
                        session: "up-1-reup".into(),
                    },
                )
                .is_err(),
                "{step:?} is before the old session is gone"
            );
        }
        let gone = next_rotation(
            &rotating,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::ExitSent {
                    dialog_answered: false,
                },
            },
        )
        .and_then(|s| {
            next_rotation(
                &s,
                &RotationEvent::Step {
                    attempt: 1,
                    session: "up-1".into(),
                    step: Step::OldGone,
                },
            )
        })
        .unwrap();
        assert!(
            next_rotation(
                &gone,
                &RotationEvent::NewIncarnation {
                    session: "up-2".into(),
                },
            )
            .is_ok(),
            "once the old session is gone, a new incarnation is the success proof"
        );
    }

    /// A step write is best effort while the irreversible swap runs. When one is lost, the
    /// finish write replays the proved chain instead of leaving a successful rotation looking
    /// like a dead child.
    #[tokio::test]
    async fn a_finish_replays_step_writes_the_swap_already_proved() {
        let d = tempfile::tempdir().unwrap();
        let started = next_rotation(
            &Rotation::Idle { last_attempt: 0 },
            &start_rotation(1, "up-1"),
        )
        .unwrap();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(rotation_path(d.path()))
            .unwrap();
        use std::io::Write;
        file.write_all(serde_json::to_string_pretty(&started).unwrap().as_bytes())
            .unwrap();
        drop(file);
        let done = finish_rotation(d.path(), 1, "up-1").await.unwrap();
        assert!(matches!(done, Rotation::Done { attempt: 1, .. }));
        assert_eq!(read_rotation(d.path()).await.unwrap(), done);
    }

    /// The start of the replacement is the irreversible step. The file must know the old
    /// session is gone before that start runs; otherwise a dead finish child leaves the host
    /// unable to tell an old session still in the pane from its replacement starting there.
    #[tokio::test]
    async fn the_replacement_never_starts_before_old_gone_is_recorded() {
        let (d, _fake, sock, start) = rig(Pane::default(), 0).await;
        update_rotation(d.path(), &start_rotation(1, "up-1"))
            .await
            .unwrap();
        let backup = rotating_path(d.path());
        let (step_tx, step_rx) = tokio::sync::mpsc::unbounded_channel();
        drop(step_rx);
        let err = finish_watched(
            &sock,
            "w:1",
            "coordinator",
            &start,
            &backup,
            &FAST,
            FinishWatch {
                late: None,
                steps: Some(&step_tx),
                folder: None,
                tells: None,
                data: None,
                old: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(starts(d.path()), 0, "no replacement without the proof");
        assert!(err.downcast_ref::<AtShell>().is_some(), "{err:#}");
        assert!(
            format!("{err:#}").contains("old session is gone"),
            "the refusal names the missing proof: {err:#}"
        );
    }

    /// A rotation can wait hours while the old session is still up, and that session can rewrite
    /// its handover meanwhile. Failure restores the attempt's backup only when no fresher
    /// handover took its place.
    #[tokio::test]
    async fn a_failed_rotation_preserves_a_fresh_handover() {
        let (d, _fake, sock, _start) = rig(Pane::default(), 0).await;
        let backup = rotating_path(d.path());
        let started = d.path().join("started");
        let handover = handover_path(d.path());
        let start = vec![
            "sh".into(),
            "-c".into(),
            format!(
                "echo fresh >> '{}'; echo up >> '{}'; exit 1",
                handover.display(),
                started.display()
            ),
        ];
        let err = finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<AtShell>().is_some(), "{err:#}");
        assert_eq!(
            std::fs::read_to_string(&handover).unwrap(),
            "fresh\nfresh\nfresh\n",
            "the fresher handover is never overwritten by the attempt's stale backup"
        );
    }

    /// A pid whose start time could not be pinned is trusted only inside the rotation's own
    /// bounded lifetime: a child that outlives every wait can no longer prove rotation is in
    /// flight.
    #[test]
    fn an_unpinned_holder_pid_is_not_trusted_past_the_rotation_cap() {
        let pid = std::process::id();
        assert!(rotation_holder_alive(pid, None, Utc::now()));
        assert!(!rotation_holder_alive(
            pid,
            None,
            Utc::now() - chrono::Duration::hours(28)
        ));
    }

    /// A finish child often cannot know the fleet session id of the new incarnation when it
    /// finishes: the host's later observation fills that fact on `Done` rather than resetting
    /// the success away.
    #[test]
    fn a_done_rotation_without_a_session_is_completed_by_the_new_incarnation() {
        let rotating = next_rotation(
            &Rotation::Idle { last_attempt: 0 },
            &start_rotation(1, "up-1"),
        )
        .unwrap();
        let sent = next_rotation(
            &rotating,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::ExitSent {
                    dialog_answered: false,
                },
            },
        )
        .unwrap();
        let gone = next_rotation(
            &sent,
            &RotationEvent::Step {
                attempt: 1,
                session: "up-1".into(),
                step: Step::OldGone,
            },
        )
        .unwrap();
        let done = next_rotation(
            &gone,
            &RotationEvent::Finish {
                attempt: 1,
                session: "up-1".into(),
                new_session: None,
            },
        )
        .unwrap();
        let done = next_rotation(
            &done,
            &RotationEvent::NewIncarnation {
                session: "up-2".into(),
            },
        )
        .unwrap();
        assert!(matches!(
            done,
            Rotation::Done {
                new_session: Some(ref s),
                ..
            } if s == "up-2"
        ));
    }

    /// The JSON file is the authority every writer goes through: a refused move changes nothing
    /// on disk, and the state reads back whole after each listed move.
    #[tokio::test]
    async fn the_rotation_file_accepts_only_table_moves() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            read_rotation(d.path()).await.unwrap(),
            Rotation::Idle { last_attempt: 0 }
        );
        update_rotation(
            d.path(),
            &RotationEvent::Nudge {
                session: "up-1".into(),
                at: rt(1),
                why: "context".into(),
            },
        )
        .await
        .unwrap();
        update_rotation(d.path(), &start_rotation(1, "up-1"))
            .await
            .unwrap();
        let before = std::fs::read_to_string(rotation_path(d.path())).unwrap();
        assert!(
            update_rotation(d.path(), &start_rotation(1, "up-1"))
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(rotation_path(d.path())).unwrap(),
            before
        );
        assert!(matches!(
            read_rotation(d.path()).await.unwrap(),
            Rotation::Rotating { attempt: 1, .. }
        ));
    }

    /// Files written before an attempt carried its agent id still parse; recovery falls back
    /// only for those legacy files.
    #[test]
    fn a_rotation_file_without_the_attempt_agent_still_reads() {
        let value = serde_json::json!({
            "state": "rotating",
            "attempt": 1,
            "session": "up-1",
            "pid": 4242,
            "pid_started": null,
            "started": rt(10),
            "step": { "step": "waiting_rest" },
            "handover": "open asks: none",
            "pane": "w:1"
        });
        let rotation: Rotation = serde_json::from_value(value).unwrap();
        assert!(matches!(
            rotation,
            Rotation::Rotating { ref agent, .. } if agent.is_empty()
        ));
    }

    /// A finish child is trusted only while its pinned pid lives. Once it is gone, recovery —
    /// not a person moving files — fails the attempt and puts its handover back.
    #[tokio::test]
    async fn a_dead_finish_child_is_failed_and_its_handover_restored() {
        let d = tempfile::tempdir().unwrap();
        // The fixture's 2023 start time cannot match a live process with that pid today, so
        // the pinned identity is dead even if the small pid was reused.
        update_rotation(d.path(), &start_rotation(1, "up-1"))
            .await
            .unwrap();
        assert!(!handover_path(d.path()).exists());
        assert_eq!(
            recover_dead_rotation(d.path(), false)
                .await
                .unwrap()
                .map(|r| r.agent),
            Some("agent:h/s/coordinator".to_string())
        );
        assert_eq!(
            std::fs::read_to_string(handover_path(d.path())).unwrap(),
            "open asks: none"
        );
        assert!(matches!(
            read_rotation(d.path()).await.unwrap(),
            Rotation::Failed { attempt: 1, .. }
        ));
        assert_eq!(recover_dead_rotation(d.path(), false).await.unwrap(), None);
    }

    #[test]
    fn the_handover_must_exist_be_written_and_be_fresh() {
        let d = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let err = read_handover(d.path(), now).unwrap_err().to_string();
        assert!(err.contains(HANDOVER), "names the file to write: {err}");
        std::fs::write(handover_path(d.path()), " \n").unwrap();
        assert!(read_handover(d.path(), now).is_err(), "a blank one is none");
        std::fs::write(handover_path(d.path()), "open asks: none").unwrap();
        assert_eq!(read_handover(d.path(), now).unwrap(), "open asks: none");
        let later = now + Duration::from_secs(31 * 60);
        let err = read_handover(d.path(), later).unwrap_err().to_string();
        assert!(err.contains("old"), "a stale one is refused: {err}");
    }

    #[test]
    fn only_the_role_holder_rotates() {
        let id = |n: &str| format!("agent:h/s/{n}");
        let ev = |body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: id("x"),
                },
                "p",
                body,
            )
            .into_event()
        };
        let mut s = State::default();
        assert!(refuse_unless_coordinator(&s, &id("coordinator")).is_err());
        for n in ["coordinator", "lead"] {
            s.apply(&ev(Known::AgentUp(AgentUp {
                agent: id(n),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: None,
            })));
        }
        s.apply(&ev(Known::AgentRole(AgentRole {
            agent: id("coordinator"),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        })));
        assert!(refuse_unless_coordinator(&s, &id("coordinator")).is_ok());
        let err = refuse_unless_coordinator(&s, &id("lead"))
            .unwrap_err()
            .to_string();
        assert!(err.contains(&id("coordinator")), "names the holder: {err}");
    }

    #[test]
    fn rotate_never_replaces_an_omp_or_unidentified_coordinator_with_claude() {
        for kind in [Some("omp"), None] {
            let s = coordinator_state("h", kind);
            let err = refuse_unless_coordinator(&s, "agent:h/s/coordinator").unwrap_err();
            assert!(err.to_string().contains("Claude"), "{err}");
        }
    }

    #[test]
    fn the_new_session_takes_the_old_ones_name_and_an_unnamed_pane_is_refused() {
        assert_eq!(
            name_of("agent:h/s/coordinator", "w1:p1").unwrap(),
            "coordinator"
        );
        let err = name_of("agent:h/s/w1:p1", "w1:p1").unwrap_err().to_string();
        assert!(err.contains("adopt w1:p1 coordinator"), "{err}");
    }

    #[test]
    fn the_rotated_prompt_is_the_coordinator_prompt_then_the_handover() {
        let p = rotated_prompt("RULES", "asks: none\n");
        assert!(p.starts_with("RULES"));
        let (rules, rest) = (p.find("RULES").unwrap(), p.find("asks: none").unwrap());
        assert!(rules < rest);
        assert!(p.contains("Handover"), "{p}");
    }

    /// A herdr stand-in for one pane: the old session rests at once and leaves the pane
    /// `leave_after` reads after it gets `/exit` (never when `stubborn`).
    #[derive(Default)]
    struct Pane {
        calls: Mutex<Vec<String>>,
        prompts: Mutex<Vec<String>>,
        exited: Mutex<bool>,
        stubborn: bool,
        leave_after: Mutex<usize>,
        /// Reads after `/exit` that fail before herdr answers again.
        errors: Mutex<usize>,
        /// Answers `agent.get` without the agent.
        bad_shape: bool,
        /// Once left, herdr 0.9.5 describes the named pane with no inner `agent` key rather
        /// than answering `agent_not_found` (#402).
        named: bool,
        /// Reads that find the session working again: a doorbell started a turn.
        busy: Mutex<usize>,
        /// `/exit` puts up claude's "Background work is running" dialog; the session stays
        /// until it is answered.
        dialog: bool,
        /// `enter` does not clear the dialog.
        deaf: bool,
        /// The dialog's cursor is on "3. Stay".
        on_stay: bool,
        /// Whether the dialog is answered.
        answered: Mutex<bool>,
        /// The program's list of sessions is on the screen.
        list: bool,
        /// Screen reads that fail before herdr answers one.
        unreadable: Mutex<usize>,
        /// What stands unsent in the input box until an `enter`.
        boxed: Mutex<Option<String>>,
        /// `agent.send_keys`, in order.
        keys: Mutex<Vec<String>>,
        /// `agent.rename`, as (target, name).
        renames: Mutex<Vec<(String, String)>>,
        /// The start command's marker file: once it exists the new session is in the pane.
        started: Mutex<Option<PathBuf>>,
        /// Reads after the start that still find the pane at its shell: herdr has not seen
        /// the new session yet.
        unseen: Mutex<usize>,
        /// Every read after the start fails.
        blind: bool,
        /// The pane was closed: `agent.get` answers `pane_not_found`.
        closed: bool,
        /// `pane.process_info` reads that still find a command in the pane's foreground (the old
        /// claude winding down) before its shell is back (#458).
        winding_down: Mutex<usize>,
        /// Created once the pane's foreground is its shell: the start script refuses before.
        shell_back: Mutex<Option<PathBuf>>,
        /// A real shell stands for the pane's: `pane.process_info` names its pid and
        /// `pane.send_input` types into it, so a `cd` moves it as the OS sees it.
        shell: Option<Shell>,
        /// What was typed into the shell.
        typed: Mutex<Vec<String>>,
        /// Run once, at the first `agent.wait`: what a person does during the rest.
        at_wait: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        /// The shell never gets what is typed.
        cd_lost: bool,
        /// What happens at the n-th look at the screen.
        at_read: Mutex<Option<AtRead>>,
    }

    /// How many looks are left until it, and what then happens.
    type AtRead = (usize, Box<dyn FnOnce() + Send>);

    struct Shell(std::process::Child);

    impl Shell {
        fn at(dir: &Path) -> Self {
            let child = std::process::Command::new("sh")
                .current_dir(dir)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            Shell(child)
        }
    }

    impl Drop for Shell {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }

    impl Pane {
        /// `agent.get`: after `/exit`, an error while `errors` lasts; `agent_not_found` once the
        /// old session has left, as herdr answers for a pane at its shell.
        fn get(&self) -> serde_json::Value {
            if self.closed {
                return json!({ "error": { "code": "pane_not_found", "message": "pane w:1 not found" } });
            }
            let up = self
                .started
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|f| f.exists());
            if up && self.blind {
                return json!({ "error": { "code": "busy", "message": "try again" } });
            }
            let mut unseen = self.unseen.lock().unwrap();
            if up && *unseen == 0 {
                return json!({ "agent": { "agent": "claude", "agent_status": "working", "pane_id": "w:1" } });
            }
            if up {
                *unseen -= 1;
            }
            drop(unseen);
            let exited = *self.exited.lock().unwrap();
            let mut errors = self.errors.lock().unwrap();
            if exited && *errors > 0 {
                *errors -= 1;
                return json!({ "error": { "code": "busy", "message": "try again" } });
            }
            let mut left = self.leave_after.lock().unwrap();
            let gone = exited && !self.stubborn && !self.dialog_up() && *left == 0;
            if exited {
                *left = left.saturating_sub(1);
            }
            if gone && self.named {
                return serde_json::from_str(AT_SHELL).unwrap();
            }
            if gone {
                return json!({ "error": { "code": "agent_not_found", "message": "agent target w:1 not found" } });
            }
            let mut busy = self.busy.lock().unwrap();
            let status = if *busy > 0 && !exited {
                "working"
            } else {
                "idle"
            };
            *busy = busy.saturating_sub(1);
            json!({ "agent": { "agent": "claude", "agent_status": status, "pane_id": "w:1" } })
        }

        fn dialog_up(&self) -> bool {
            self.dialog && *self.exited.lock().unwrap() && !*self.answered.lock().unwrap()
        }

        /// `agent.read`: the dialog verbatim while it is up.
        fn read(&self) -> serde_json::Value {
            let mut unreadable = self.unreadable.lock().unwrap();
            if *unreadable > 0 {
                *unreadable -= 1;
                return json!({ "error": { "code": "busy", "message": "try again" } });
            }
            let rule = "─".repeat(20);
            let boxed = self.boxed.lock().unwrap().clone();
            if self.list {
                let list = format!(
                    "{rule}\n❯ describe a task for a new session\n{rule}\n  ? for shortcuts\n"
                );
                return json!({ "read": { "text": list } });
            }
            let text = match self.dialog_up() {
                false => match boxed {
                    // The list of sessions, its box empty.
                    Some(t) if t.contains("Needs input") => {
                        format!("\x1b[0m{t}\n{rule}\n❯ \n{rule}\n")
                    }
                    Some(t) => format!("\x1b[0m{rule}\n❯ {t}\n{rule}\n"),
                    None => "❯ \n".to_string(),
                },
                true if self.on_stay => EXIT_DIALOG
                    .replace("❯ 1.", "  1.")
                    .replace("  3. Stay", "❯ 3. Stay"),
                true => EXIT_DIALOG.to_string(),
            };
            json!({ "read": { "text": text } })
        }
    }

    /// #2714: nothing is typed while the host types, and the rotation says so.
    #[tokio::test]
    async fn exit_is_not_typed_while_the_host_types() {
        let (d, fake, sock, start) = rig(Pane::default(), 0).await;
        let backup = rotating_path(d.path());
        let host = crate::lock::try_lock(&d.path().join(crate::lock::TYPING)).unwrap();
        let watch = FinishWatch {
            data: Some(d.path()),
            ..FinishWatch::default()
        };
        let done = finish_watched(&sock, "w:1", "coordinator", &start, &backup, &FAST, watch).await;
        let why = format!("{:#}", done.unwrap_err());
        assert!(why.contains("the fleet's host is typing"), "{why}");
        assert!(fake.prompts.lock().unwrap().is_empty());
        drop(host);
        let watch = FinishWatch {
            data: Some(d.path()),
            ..FinishWatch::default()
        };
        finish_watched(&sock, "w:1", "coordinator", &start, &backup, &FAST, watch)
            .await
            .unwrap();
        assert_eq!(*fake.prompts.lock().unwrap(), ["/exit"]);
    }

    /// #2566: `/exit` is never typed after a person's text; a doorbell of the fleet left
    /// unsent is sent first.
    #[tokio::test]
    async fn exit_is_typed_only_into_an_empty_box() {
        let ours = "[fleet lead→coordinator] OK r#1: go (ack 01A)";
        let list = "x\n  Needs input\n  Working\n  Completed";
        for (boxed, exits) in [("half a thought", false), (list, false), (ours, true)] {
            let pane = Pane {
                boxed: Mutex::new(Some(boxed.into())),
                ..Pane::default()
            };
            let (d, fake, sock, start) = rig(pane, 0).await;
            let backup = rotating_path(d.path());
            let tells = std::collections::BTreeSet::from(["01A".to_string()]);
            let watch = FinishWatch {
                tells: Some(&tells),
                ..FinishWatch::default()
            };
            let done =
                finish_watched(&sock, "w:1", "coordinator", &start, &backup, &FAST, watch).await;
            assert_eq!(done.is_ok(), exits, "{boxed}: {done:?}");
            let sent: &[&str] = if exits { &["/exit"] } else { &[] };
            assert_eq!(*fake.prompts.lock().unwrap(), sent, "{boxed}");
        }
    }

    /// #2617: what is typed into the list of sessions starts a session of its own.
    #[tokio::test]
    async fn nothing_is_typed_into_the_list_of_sessions() {
        let pane = Pane {
            list: true,
            ..Pane::default()
        };
        let (d, fake, sock, start) = rig(pane, 0).await;
        let backup = rotating_path(d.path());

        let why = finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap_err();

        assert!(
            format!("{why:#}").contains("list of its sessions"),
            "{why:#}"
        );
        assert!(fake.prompts.lock().unwrap().is_empty());
        assert!(fake.keys.lock().unwrap().is_empty());
        assert_eq!(starts(d.path()), 0);
    }

    /// Nothing can be said of a screen that was not read, the list least of all.
    #[tokio::test]
    async fn nothing_is_typed_while_the_screen_cannot_be_read() {
        let pane = Pane {
            unreadable: Mutex::new(1),
            ..Pane::default()
        };
        let (d, fake, sock, start) = rig(pane, 0).await;
        let backup = rotating_path(d.path());

        let why = finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap_err();

        assert!(format!("{why:#}").contains("before /exit"), "{why:#}");
        assert!(fake.prompts.lock().unwrap().is_empty());
        assert!(fake.keys.lock().unwrap().is_empty());
        assert_eq!(starts(d.path()), 0);
    }

    #[tokio::test]
    async fn a_named_pane_back_at_its_shell_has_left_and_the_new_session_starts() {
        let named = Pane {
            named: true,
            ..Pane::default()
        };
        let (d, _fake, sock, start) = rig(named, 0).await;
        let backup = rotating_path(d.path());
        finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap();
        assert_eq!(starts(d.path()), 1);
    }

    #[tokio::test]
    async fn the_started_pane_keeps_the_coordinators_name_so_its_tells_are_signed_by_it() {
        let (d, fake, sock, start) = rig(Pane::default(), 0).await;
        let backup = rotating_path(d.path());
        finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap();
        assert_eq!(
            *fake.renames.lock().unwrap(),
            [("w:1".to_string(), "coordinator".to_string())]
        );
    }

    #[tokio::test]
    async fn a_failed_start_after_the_old_session_left_is_at_shell_one_that_never_left_is_not() {
        let (d, _fake, sock, start) = rig(Pane::default(), 3).await;
        let backup = rotating_path(d.path());
        let err = finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<AtShell>().is_some(), "{err:#}");
        let stubborn = Pane {
            stubborn: true,
            ..Pane::default()
        };
        let (d, _fake, sock, start) = rig(stubborn, 0).await;
        let backup = rotating_path(d.path());
        let waits = Waits {
            exit: Duration::from_millis(300),
            ..FAST
        };
        let err = finish(&sock, "w:1", "coordinator", &start, &backup, &waits, None)
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<AtShell>().is_none(), "{err:#}");
    }

    /// A pane whose real shell stands in `old`, and the folder `[coordinator] cwd` names.
    fn folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let [old, new] = ["old", "it's new"].map(|n| {
            let p = d.path().join(n);
            std::fs::create_dir(&p).unwrap();
            std::fs::canonicalize(p).unwrap()
        });
        (d, old, new)
    }

    async fn swap_to(
        fake: Pane,
        folder: &Path,
    ) -> (tempfile::TempDir, Arc<Pane>, Result<Option<String>>) {
        let (d, fake, sock, start) = rig(fake, 0).await;
        let prompt = d.path().join("prompt.md");
        std::fs::write(&prompt, "RULES").unwrap();
        let watch = FinishWatch {
            folder: Some(Folder {
                path: folder,
                prompt: &prompt,
            }),
            ..FinishWatch::default()
        };
        let backup = rotating_path(d.path());
        let done = finish_watched(&sock, "w:1", "coordinator", &start, &backup, &FAST, watch).await;
        (d, fake, done)
    }

    #[tokio::test]
    async fn the_new_session_starts_after_the_panes_shell_is_in_the_folder() {
        let (_keep, old, new) = folders();
        let pane = Pane {
            shell: Some(Shell::at(&old)),
            ..Pane::default()
        };
        let (d, fake, done) = swap_to(pane, &new).await;
        // This shell wrote no record of a session, and that is said.
        assert_eq!(done.unwrap().as_deref(), Some(ended::PANE_ONLY));
        let shell = fake.shell.as_ref().unwrap().0.id();
        assert_eq!(crate::scan::cwd_of(shell), Some(new.display().to_string()));
        assert_eq!(starts(d.path()), 1);
        let prompt = std::fs::read_to_string(d.path().join("prompt.md")).unwrap();
        assert_eq!(prompt, "RULES");
    }

    #[tokio::test]
    async fn a_cd_that_fails_after_exit_leaves_one_coordinator_in_the_old_folder() {
        let (_keep, old, new) = folders();
        let pane = Pane {
            shell: Some(Shell::at(&old)),
            cd_lost: true,
            ..Pane::default()
        };
        let (d, fake, done) = swap_to(pane, &new).await;
        let said = done.unwrap().expect("says where it stands");
        let (old, new) = (old.display().to_string(), new.display().to_string());
        assert!(
            said.contains(&format!("stands in {old}, not in {new}")),
            "{said}"
        );
        assert!(said.contains("did not get to"), "why: {said}");
        let folder = said.strip_suffix(&format!("; {}", ended::PANE_ONLY));
        let folder = folder.expect("says the proof was the pane alone");
        assert_eq!(starts(d.path()), 1);
        assert_eq!(fake.typed.lock().unwrap().len(), 1);
        let prompt = std::fs::read_to_string(d.path().join("prompt.md")).unwrap();
        assert!(
            prompt.starts_with("RULES") && prompt.contains(folder),
            "{prompt}"
        );
    }

    #[tokio::test]
    async fn a_missing_folder_is_refused_and_the_old_session_is_not_told_to_exit() {
        let (keep, old, _) = folders();
        let pane = Pane {
            shell: Some(Shell::at(&old)),
            ..Pane::default()
        };
        let (d, fake, done) = swap_to(pane, &keep.path().join("gone")).await;
        let err = format!("{:#}", done.unwrap_err());
        assert!(err.contains("still the coordinator"), "{err}");
        assert!(fake.prompts.lock().unwrap().is_empty());
        assert_eq!(starts(d.path()), 0);
    }

    #[tokio::test]
    async fn a_shell_that_cannot_be_read_is_refused_before_exit() {
        let (_keep, _, new) = folders();
        // shell pid 1: its cwd is not this user's to read.
        let (_d, fake, done) = swap_to(Pane::default(), &new).await;
        if crate::scan::cwd_of(1).is_none() {
            assert!(done.is_err());
            assert!(fake.prompts.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn nothing_is_typed_into_a_pane_that_is_not_at_its_shell() {
        let (_keep, old, new) = folders();
        let pane = Pane {
            shell: Some(Shell::at(&old)),
            winding_down: Mutex::new(usize::MAX),
            ..Pane::default()
        };
        let (_d, fake, sock, _) = rig(pane, 0).await;
        let err = enter_folder(&sock, "w:1", &new, FAST.shell)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not at a shell prompt"), "{err:#}");
        assert!(fake.typed.lock().unwrap().is_empty());
    }

    #[test]
    fn the_configured_folder_must_be_a_folder() {
        let (d, _, new) = folders();
        let set = |cwd: &Path| {
            let toml = format!("[coordinator]\ncwd = {:?}\n", cwd.display().to_string());
            std::fs::write(d.path().join("fleet.toml"), toml).unwrap();
            coordinator_folder(d.path())
        };
        assert_eq!(coordinator_folder(d.path()).unwrap(), None, "no file");
        assert_eq!(set(&new).unwrap(), Some(new.clone()));
        assert!(set(&d.path().join("gone")).is_err());
        assert!(set(&d.path().join("fleet.toml")).is_err());
        assert!(set(Path::new("relative")).is_err());
    }

    #[test]
    fn the_standing_leads_are_the_domain_leads_that_are_up() {
        let id = |n: &str| format!("agent:h/s/{n}");
        let ev = |body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: id("x"),
                },
                "p",
                body,
            )
            .into_event()
        };
        let mut s = State::default();
        for n in ["lead-a", "lead-b", "worker", "coordinator"] {
            s.apply(&ev(Known::AgentUp(AgentUp {
                agent: id(n),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            })));
        }
        let role = |n: &str, level| {
            Known::AgentRole(AgentRole {
                agent: id(n),
                level: Some(level),
                lead: None,
                domain: None,
            })
        };
        s.apply(&ev(role("lead-a", Level::DomainLead)));
        s.apply(&ev(role("lead-b", Level::DomainLead)));
        s.apply(&ev(role("coordinator", Level::RootCoordinator)));
        s.apply(&ev(Known::AgentDown(AgentDown {
            agent: id("lead-b"),
            reason: Some("gone".into()),
            session: None,
        })));
        assert_eq!(standing_leads(&s), [id("lead-a")]);
        assert_eq!(
            failure_recipients(&s, true),
            [id("lead-a"), COORDINATOR.to_string()]
        );
        assert_eq!(failure_recipients(&s, false), [COORDINATOR.to_string()]);
    }

    /// What claude showed live for `/exit` with a scheduled task (#398).
    const EXIT_DIALOG: &str = "\
  Background work is running
  The following will stop when you exit:
  scheduled task · 7,27,47 * * * * · <the coordinator's idle tick>
  ❯ 1. Exit and stop tasks
    2. Move to background and exit
    3. Stay
  Enter to confirm · Esc to cancel
";

    async fn serve(fake: Arc<Pane>, listener: UnixListener) {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let fake = fake.clone();
            tokio::spawn(async move {
                let (rd, mut wr) = s.into_split();
                let Ok(Some(line)) = BufReader::new(rd).lines().next_line().await else {
                    return;
                };
                let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                let method = req["method"].as_str().unwrap().to_string();
                fake.calls.lock().unwrap().push(method.clone());
                let result = match method.as_str() {
                    "agent.wait" => {
                        if let Some(then) = fake.at_wait.lock().unwrap().take() {
                            then();
                        }
                        json!({ "agent": { "agent_status": "idle" } })
                    }
                    "agent.prompt" => {
                        let text = req["params"]["text"].as_str().unwrap().to_string();
                        *fake.exited.lock().unwrap() = text == "/exit";
                        fake.prompts.lock().unwrap().push(text);
                        json!({ "agent": { "agent_status": "working" } })
                    }
                    "pane.process_info" => {
                        // The new session, once started, holds the foreground.
                        let up = fake
                            .started
                            .lock()
                            .unwrap()
                            .as_ref()
                            .is_some_and(|f| f.exists());
                        let mut left = fake.winding_down.lock().unwrap();
                        let fg = if !*fake.exited.lock().unwrap() {
                            // Read before `/exit`, to tell the old session apart.
                            7
                        } else if up {
                            9
                        } else if *left > 0 {
                            *left -= 1;
                            7
                        } else {
                            if let Some(f) = fake.shell_back.lock().unwrap().as_ref() {
                                std::fs::write(f, "").unwrap();
                            }
                            1
                        };
                        // The default pid is 1, and `fg` is 1 while the shell is in front.
                        let pid = fake.shell.as_ref().map_or(1, |s| s.0.id());
                        let fg = if fg == 1 { pid } else { fg };
                        json!({ "process_info": { "shell_pid": pid, "foreground_process_group_id": fg, "pane_id": "w:1" } })
                    }
                    "pane.send_input" => {
                        let text = req["params"]["text"].as_str().unwrap();
                        fake.typed.lock().unwrap().push(text.to_string());
                        if let Some(s) = fake.shell.as_ref().filter(|_| !fake.cd_lost) {
                            let mut to = s.0.stdin.as_ref().unwrap();
                            std::io::Write::write_all(&mut to, format!("{text}\n").as_bytes())
                                .unwrap();
                        }
                        json!({})
                    }
                    "agent.get" if fake.bad_shape => json!({ "pane": "w:1" }),
                    "agent.get" => fake.get(),
                    "agent.read" => {
                        let mut at = fake.at_read.lock().unwrap();
                        if let Some((left, _)) = at.as_mut() {
                            *left -= 1;
                        }
                        if at.as_ref().is_some_and(|(left, _)| *left == 0) {
                            (at.take().unwrap().1)();
                        }
                        fake.read()
                    }
                    "agent.send_keys" => {
                        for k in req["params"]["keys"].as_array().unwrap() {
                            let k = k.as_str().unwrap().to_string();
                            if k == "enter" {
                                fake.boxed.lock().unwrap().take();
                            }
                            if k == "enter" && !fake.deaf {
                                *fake.answered.lock().unwrap() = true;
                            }
                            if k == "esc" {
                                *fake.answered.lock().unwrap() = true;
                            }
                            fake.keys.lock().unwrap().push(k);
                        }
                        json!({})
                    }
                    "agent.rename" => {
                        let p = &req["params"];
                        let pair = (p["target"].as_str().unwrap(), p["name"].as_str().unwrap());
                        let pair = (pair.0.to_string(), pair.1.to_string());
                        fake.renames.lock().unwrap().push(pair);
                        json!({})
                    }
                    m => panic!("unexpected herdr call {m}"),
                };
                let reply = match result.get("error") {
                    Some(e) => json!({ "id": "fleet", "error": e }),
                    None => json!({ "id": "fleet", "result": result }),
                };
                wr.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            });
        }
    }

    const FAST: Waits = Waits {
        exit: Duration::from_millis(1500),
        gone: Duration::from_millis(1500),
        retry: Duration::from_millis(10),
        seen: Duration::from_millis(300),
        shell: Duration::from_secs(1),
    };

    /// A limit for a wait a test needs several reads to succeed within: it ends on success, and
    /// a loaded runner does not get through them inside `FAST`'s (#1616).
    const LONG: Duration = Duration::from_secs(30);

    /// A fake pane, a taken handover, and a start command that appends a line to `started` and
    /// exits `code`.
    async fn rig(fake: Pane, code: i32) -> (tempfile::TempDir, Arc<Pane>, Mux, Vec<String>) {
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("herdr.sock");
        let fake = Arc::new(fake);
        tokio::spawn(serve(fake.clone(), UnixListener::bind(&sock).unwrap()));
        std::fs::write(handover_path(d.path()), "asks: none").unwrap();
        std::fs::rename(handover_path(d.path()), rotating_path(d.path())).unwrap();
        let started = d.path().join("started");
        let start = vec![
            "sh".into(),
            "-c".into(),
            format!("echo up >> '{}'; exit {code}", started.display()),
        ];
        (d, fake, Mux::herdr(sock), start)
    }

    /// herdr's CLI replies (stdout, exit 1) to `herdr agent start` for a session that does
    /// start: the first try times out waiting for its startup, a retry finds the pane busy.
    async fn rig_slow_start(fake: Pane) -> (tempfile::TempDir, Arc<Pane>, Mux, Vec<String>) {
        let (d, fake, sock, _) = rig(fake, 1).await;
        let started = d.path().join("started");
        *fake.started.lock().unwrap() = Some(started.clone());
        let f = started.display();
        let busy = r#"{"error":{"code":"agent_pane_busy","message":"agent target pane w:1 is not an available shell"},"id":"cli:agent:start"}"#;
        let timeout = r#"{"error":{"code":"timeout","message":"timed out waiting for agent startup"},"id":"cli:agent:start"}"#;
        let script = format!(
            "if [ -s '{f}' ]; then echo '{busy}'; else echo '{timeout}'; fi; echo up >> '{f}'; exit 1"
        );
        (d, fake, sock, vec!["sh".into(), "-c".into(), script])
    }

    #[tokio::test]
    async fn a_start_herdr_timed_out_on_that_did_start_is_a_rotation_not_a_failure() {
        let (d, fake, sock, start) = rig_slow_start(Pane::default()).await;
        let backup = rotating_path(d.path());
        finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap();
        assert_eq!(starts(d.path()), 1, "no second start over a live session");
        assert_eq!(
            *fake.renames.lock().unwrap(),
            [("w:1".to_string(), "coordinator".to_string())]
        );
        assert!(backup.with_extension("used").exists());
        assert!(!handover_path(d.path()).exists());
    }

    #[tokio::test]
    async fn a_retry_that_finds_the_pane_busy_with_the_new_session_is_a_rotation() {
        let slow = Pane {
            unseen: Mutex::new(1),
            ..Pane::default()
        };
        let (d, fake, sock, start) = rig_slow_start(slow).await;
        let backup = rotating_path(d.path());
        finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap();
        assert_eq!(
            starts(d.path()),
            2,
            "timeout, then agent_pane_busy, then seen"
        );
        assert_eq!(fake.renames.lock().unwrap().len(), 1);
        assert!(backup.with_extension("used").exists());
    }

    #[tokio::test]
    async fn a_busy_pane_herdr_never_shows_an_agent_in_gets_no_start_command() {
        let unseen = Pane {
            unseen: Mutex::new(usize::MAX),
            ..Pane::default()
        };
        let (d, _fake, sock, start) = rig_slow_start(unseen).await;
        let backup = rotating_path(d.path());
        let err = finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<AtShell>().is_some(), "{err:#}");
        let err = format!("{err:#}");
        assert_eq!(starts(d.path()), 2, "no third try into a busy pane");
        assert!(err.contains("agent_pane_busy"), "{err}");
        assert!(err.contains("do not start another session"), "{err}");
        assert!(!err.contains("at its shell"), "{err}");
        assert!(!err.contains("start it with"), "{err}");
        assert!(handover_path(d.path()).exists());
    }

    #[tokio::test]
    async fn a_pane_herdr_cannot_read_after_the_start_is_reported_with_the_read_error() {
        let blind = Pane {
            blind: true,
            ..Pane::default()
        };
        let (d, _fake, sock, start) = rig_slow_start(blind).await;
        let backup = rotating_path(d.path());
        let err = finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("herdr could not read it"), "{err}");
        assert!(err.contains("try again"), "{err}");
    }

    fn starts(d: &Path) -> usize {
        std::fs::read_to_string(d.join("started"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    /// #458, the third 4 Dec failure: herdr reports the old session gone while the old claude
    /// still holds the pane's foreground (its exit hooks run), and refuses `agent start` there
    /// with `agent_pane_busy`. The start waits for the shell to be back in the foreground.
    #[tokio::test]
    async fn the_start_waits_for_the_shell_in_the_panes_foreground() {
        let (d, fake, sock, _) = rig(Pane::default(), 0).await;
        *fake.winding_down.lock().unwrap() = 5;
        let back = d.path().join("shell-back");
        *fake.shell_back.lock().unwrap() = Some(back.clone());
        let (f, b) = (d.path().join("started"), back.display());
        let busy = r#"{"error":{"code":"agent_pane_busy","message":"agent target pane w:1 is not an available shell"},"id":"cli:agent:start"}"#;
        let script = format!(
            "if [ -e '{b}' ]; then echo up >> '{}'; else echo '{busy}'; exit 1; fi",
            f.display()
        );
        let start = vec!["sh".into(), "-c".into(), script];
        let backup = rotating_path(d.path());
        let waits = Waits {
            shell: LONG,
            ..FAST
        };
        finish(&sock, "w:1", "coordinator", &start, &backup, &waits, None)
            .await
            .unwrap();
        assert_eq!(starts(d.path()), 1, "started once, at the shell");
        assert_eq!(*fake.winding_down.lock().unwrap(), 0);
    }

    /// #458: a retry after a start herdr timed out on (#411) finds the new claude in the
    /// foreground: it must not wait for the shell again, or the new session runs unnamed.
    #[tokio::test]
    async fn only_the_first_start_waits_for_the_shell() {
        let unseen = Pane {
            unseen: Mutex::new(1),
            ..Pane::default()
        };
        let (d, fake, sock, start) = rig_slow_start(unseen).await;
        let backup = rotating_path(d.path());
        finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap();
        let calls = fake.calls.lock().unwrap().clone();
        // One read before `/exit`, to tell the old session apart, and one wait for the shell.
        let waits = calls.iter().filter(|c| *c == "pane.process_info").count();
        assert_eq!(waits, 2, "{calls:?}");
    }

    /// Found with the real program (#2409): "not known" must not type `/exit`.
    #[tokio::test]
    async fn finish_tells_no_session_to_exit_while_its_records_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let records = dir.path().join("claude");
        std::fs::create_dir_all(records.join("sessions")).unwrap();
        std::fs::create_dir_all(records.join("daemon")).unwrap();
        std::fs::write(records.join("daemon/roster.json"), "{half").unwrap();
        // The pane's shell stands for the program: it wrote the record of a session.
        let shell = std::process::Command::new("sh")
            .env("CLAUDE_CONFIG_DIR", &records)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = shell.id();
        let now = Utc::now().timestamp_millis();
        std::fs::write(
            records.join(format!("sessions/{pid}.json")),
            json!({ "pid": pid, "sessionId": "s", "startedAt": now }).to_string(),
        )
        .unwrap();
        let pane = Pane {
            shell: Some(Shell(shell)),
            ..Pane::default()
        };
        // macOS may hide the environment of a system program: then there is no record to find.
        if crate::platform::environ(pid).is_none() {
            return;
        }
        let (d, fake, sock, start) = rig(pane, 0).await;
        let backup = rotating_path(d.path());

        let why = finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap_err();

        assert!(
            format!("{why:#}").contains("was not told to exit"),
            "{why:#}"
        );
        assert!(fake.prompts.lock().unwrap().is_empty());
        assert_eq!(starts(d.path()), 0);
    }

    #[tokio::test]
    async fn no_session_is_told_to_exit_beside_a_note_the_rotation_cannot_end() {
        let data = tempfile::tempdir().unwrap();
        let (d, fake, sock, start) = rig(Pane::default(), 0).await;
        // Of a program that keeps no records: whether it runs stays not known.
        let other = crate::ended::Held {
            kind: "nothing".into(),
            pid: 1,
            started: Utc::now(),
            session: "other".into(),
            folder: data.path().into(),
            folder_set: None,
            program: data.path().join("x"),
            sees_shells: true,
            marks: Default::default(),
        };
        crate::ended::unproved::add(data.path(), &other).unwrap();
        let watch = FinishWatch {
            data: Some(data.path()),
            ..FinishWatch::default()
        };
        let backup = rotating_path(d.path());

        let why = finish_watched(&sock, "w:1", "coordinator", &start, &backup, &FAST, watch)
            .await
            .unwrap_err();

        let why = format!("{why:#}");
        assert!(why.contains("was not told to exit"), "{why}");
        assert!(fake.prompts.lock().unwrap().is_empty());
        assert_eq!(starts(d.path()), 0);
    }

    /// The waits between the proof and the start take minutes: a session may begin meanwhile.
    #[tokio::test]
    async fn a_session_that_begins_after_the_proof_stops_the_start() {
        after_the_proof(true).await;
    }

    #[tokio::test]
    async fn a_rotation_that_proves_the_old_one_ended_keeps_no_note_of_it() {
        after_the_proof(false).await;
    }

    async fn after_the_proof(begins: bool) {
        // Both carry the pane's name. `read` ends by itself when its pipe closes.
        let dir = tempfile::tempdir().unwrap();
        let records = dir.path().join("claude");
        std::fs::create_dir_all(records.join("sessions")).unwrap();
        std::fs::create_dir_all(records.join("daemon")).unwrap();
        let named = || {
            let child = std::process::Command::new("sh")
                .args(["-c", "read _"])
                .env("CLAUDE_CONFIG_DIR", &records)
                .env("AGENT_FLEET_AGENT", "test-coordinator")
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            Shell(child)
        };
        let (shell, late) = (named(), named());
        let (pid, late_pid) = (shell.0.id(), late.0.id());
        let now = Utc::now().timestamp_millis();
        std::fs::write(
            records.join(format!("sessions/{pid}.json")),
            json!({ "pid": pid, "sessionId": "s", "startedAt": now }).to_string(),
        )
        .unwrap();
        // macOS may hide the environment of a system program: then there is no record to find.
        if crate::platform::environ(pid).is_none() {
            return;
        }
        let pane = Pane {
            shell: Some(shell),
            ..Pane::default()
        };
        let (d, _fake, sock, start) = rig(pane, 0).await;
        let (tx, mut steps) = tokio::sync::mpsc::unbounded_channel::<StepWrite>();
        let roster = records.join("daemon/roster.json");
        tokio::spawn(async move {
            while let Some((step, done)) = steps.recv().await {
                if step == Step::OldGone && begins {
                    let worker = json!({ "sessionId": "late", "replPid": late_pid,
                        "startedAt": Utc::now().timestamp_millis(),
                        "dispatch": { "source": "shell" } });
                    let all = json!({ "proto": 1, "workers": { "late": worker } });
                    std::fs::write(&roster, all.to_string()).unwrap();
                }
                if let Some(done) = done {
                    let _ = done.send(Ok(()));
                }
            }
        });
        let watch = FinishWatch {
            steps: Some(&tx),
            data: Some(dir.path()),
            ..FinishWatch::default()
        };
        let backup = rotating_path(d.path());

        let done = finish_watched(&sock, "w:1", "coordinator", &start, &backup, &FAST, watch).await;
        let noted = crate::ended::unproved::path(dir.path()).exists();
        if !begins {
            done.unwrap();
            assert!(!noted, "taken off before the start");
            drop(late);
            return;
        }
        assert!(noted, "a later start is to ask");
        let why = done.unwrap_err();

        assert!(why.is::<AtShell>(), "{why:#}");
        assert!(format!("{why:#}").contains("claude stop late"), "{why:#}");
        assert_eq!(starts(d.path()), 0);
        drop(late);
    }

    /// #3163: what would stop the start is looked for once more in the last moment before `/exit`,
    /// at the look at the input box: the old one keeps its seat.
    #[tokio::test]
    async fn a_session_that_begins_right_before_exit_leaves_the_old_one_in_its_seat() {
        let dir = tempfile::tempdir().unwrap();
        let records = dir.path().join("claude");
        std::fs::create_dir_all(records.join("sessions")).unwrap();
        std::fs::create_dir_all(records.join("daemon")).unwrap();
        let named = || {
            let child = std::process::Command::new("sh")
                .args(["-c", "read _"])
                .env("CLAUDE_CONFIG_DIR", &records)
                .env("AGENT_FLEET_AGENT", "test-coordinator")
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            Shell(child)
        };
        let (shell, late) = (named(), named());
        let (pid, late_pid) = (shell.0.id(), late.0.id());
        let now = Utc::now().timestamp_millis();
        std::fs::write(
            records.join(format!("sessions/{pid}.json")),
            json!({ "pid": pid, "sessionId": "s", "startedAt": now }).to_string(),
        )
        .unwrap();
        // macOS may hide the environment of a system program: then there is no record to find.
        if crate::platform::environ(pid).is_none() {
            return;
        }
        let roster = records.join("daemon/roster.json");
        let begins = move || {
            let worker = json!({ "sessionId": "late", "replPid": late_pid,
                "startedAt": Utc::now().timestamp_millis(), "dispatch": { "source": "shell" } });
            let all = json!({ "proto": 1, "workers": { "late": worker } });
            std::fs::write(&roster, all.to_string()).unwrap();
        };
        let pane = Pane {
            shell: Some(shell),
            // The screen, the box to clear it, the box right before `/exit`.
            at_read: Mutex::new(Some((3, Box::new(begins)))),
            ..Pane::default()
        };
        let (d, fake, sock, start) = rig(pane, 0).await;
        let watch = FinishWatch {
            data: Some(dir.path()),
            ..FinishWatch::default()
        };
        let backup = rotating_path(d.path());
        let done = finish_watched(&sock, "w:1", "coordinator", &start, &backup, &FAST, watch).await;
        let why = done.unwrap_err();
        assert!(fake.at_read.lock().unwrap().is_none(), "it began");
        assert!(!why.is::<AtShell>(), "{why:#}");
        assert!(
            format!("{why:#}").contains("still the coordinator"),
            "{why:#}"
        );
        assert!(fake.prompts.lock().unwrap().is_empty(), "no /exit");
        assert_eq!(starts(d.path()), 0);
        drop(late);
    }

    #[tokio::test]
    async fn an_old_session_moved_away_while_the_pane_tells_none_stops_the_start() {
        moved_during_the_wait(None, true).await;
    }

    #[tokio::test]
    async fn an_old_session_moved_away_while_the_pane_tells_another_stops_the_start() {
        moved_during_the_wait(Some("other"), true).await;
    }

    #[tokio::test]
    async fn a_session_cleared_during_the_wait_is_still_rotated() {
        moved_during_the_wait(Some("other"), false).await;
    }

    /// The pane's session `s` is noted, then during the rest the pane tells `then` instead; with
    /// `moved`, `s` runs on in the background, and shows there only after the pane was left.
    async fn moved_during_the_wait(then: Option<&str>, moved: bool) {
        let dir = tempfile::tempdir().unwrap();
        let records = dir.path().join("claude");
        std::fs::create_dir_all(records.join("sessions")).unwrap();
        std::fs::create_dir_all(records.join("daemon")).unwrap();
        let shell = std::process::Command::new("sh")
            .args(["-c", "read _"])
            .env("CLAUDE_CONFIG_DIR", &records)
            .env("AGENT_FLEET_AGENT", "test-coordinator")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // The background copy carries no mark of the pane's: only its lineage tells it.
        let copy = std::process::Command::new("sh")
            .args(["-c", "read _"])
            .env_clear()
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let (shell, copy) = (Shell(shell), Shell(copy));
        let (pid, copy_pid) = (shell.0.id(), copy.0.id());
        let record = records.join(format!("sessions/{pid}.json"));
        let now = Utc::now().timestamp_millis();
        let said = |session: &str| {
            json!({ "pid": pid, "sessionId": session, "startedAt": now }).to_string()
        };
        std::fs::write(&record, said("s")).unwrap();
        // macOS may hide the environment of a system program: then there is no record to find.
        if crate::platform::environ(pid).is_none() {
            return;
        }
        let after = then.map(said);
        let during = record.clone();
        let pane = Pane {
            shell: Some(shell),
            at_wait: Mutex::new(Some(Box::new(move || match &after {
                Some(text) => std::fs::write(&during, text).unwrap(),
                None => std::fs::remove_file(&during).unwrap(),
            }))),
            ..Pane::default()
        };
        let (d, _fake, sock, start) = rig(pane, 0).await;
        let (tx, mut steps) = tokio::sync::mpsc::unbounded_channel::<StepWrite>();
        let roster = records.join("daemon/roster.json");
        tokio::spawn(async move {
            while let Some((step, done)) = steps.recv().await {
                if step == Step::OldGone && moved {
                    let from = "/h/.claude/projects/-w/s.jsonl";
                    let worker = json!({ "sessionId": "copy", "replPid": copy_pid,
                        "startedAt": Utc::now().timestamp_millis(),
                        "dispatch": { "source": "slash",
                            "launch": { "sessionId": from, "fork": true } } });
                    let all = json!({ "proto": 1, "workers": { "copy": worker } });
                    std::fs::write(&roster, all.to_string()).unwrap();
                }
                if let Some(done) = done {
                    let _ = done.send(Ok(()));
                }
            }
        });
        let watch = FinishWatch {
            steps: Some(&tx),
            data: Some(dir.path()),
            ..FinishWatch::default()
        };
        let backup = rotating_path(d.path());

        let done = finish_watched(&sock, "w:1", "coordinator", &start, &backup, &FAST, watch).await;

        let noted = crate::ended::unproved::path(dir.path()).exists();
        if moved {
            let why = format!("{:#}", done.unwrap_err());
            assert!(
                why.contains("never two: session copy is in a turn"),
                "{why}"
            );
            assert_eq!(starts(d.path()), 0);
            assert!(noted, "a later start is to ask");
        } else {
            done.unwrap();
            assert_eq!(starts(d.path()), 1);
            assert!(!noted, "taken off before the start");
        }
        drop(copy);
    }

    #[tokio::test]
    async fn a_list_that_does_not_close_is_pressed_twice_and_said() {
        let (_d, fake, sock, _) = rig(Pane::default(), 0).await;
        *fake.exited.lock().unwrap() = true;
        *fake.leave_after.lock().unwrap() = usize::MAX;

        let why = close_list(&sock, "w:1", &FAST).await.unwrap_err();

        // The old one has ended by then: the standing leads hear of it.
        assert!(why.is::<AtShell>(), "{why}");
        let calls = fake.calls.lock().unwrap().clone();
        let pressed = calls.iter().filter(|c| *c == "agent.send_keys").count();
        assert_eq!(pressed, 2, "{calls:?}");
    }

    #[tokio::test]
    async fn finish_waits_for_the_turn_exits_the_old_session_then_starts_the_new_one() {
        let (d, fake, sock, start) = rig(Pane::default(), 0).await;
        // It leaves late, after a turn the tell started; one read fails on the way.
        *fake.leave_after.lock().unwrap() = 3;
        *fake.errors.lock().unwrap() = 1;
        // A doorbell starts a turn right after the first rest.
        *fake.busy.lock().unwrap() = 1;
        let backup = rotating_path(d.path());

        let waits = Waits { exit: LONG, ..FAST };
        finish(&sock, "w:1", "coordinator", &start, &backup, &waits, None)
            .await
            .unwrap();

        let calls = fake.calls.lock().unwrap().clone();
        let rest = ["agent.wait", "agent.get"];
        // The box is read right before `/exit`, so it is never typed over a person's text.
        assert_eq!(
            calls[..9],
            [
                rest[0],
                rest[1],
                rest[0],
                rest[1],
                "agent.read",
                "agent.read",
                "pane.process_info",
                // Looked at again under the typing lock (#2714).
                "agent.read",
                "agent.prompt"
            ],
            "{calls:?}"
        );
        assert_eq!(*fake.prompts.lock().unwrap(), ["/exit"]);
        assert_eq!(starts(d.path()), 1, "the new session was started once");
        assert!(!backup.exists() && !handover_path(d.path()).exists());
        assert!(
            d.path().join(format!("{HANDOVER}.used")).exists(),
            "set aside once used"
        );
    }

    #[tokio::test]
    async fn an_exit_wait_herdr_never_answers_names_herdrs_last_error_not_the_session() {
        // #401: herdr is down for the whole wait.
        let down = Pane {
            exited: Mutex::new(true),
            errors: Mutex::new(usize::MAX),
            ..Pane::default()
        };
        let (_d, _fake, sock, _) = rig(down, 0).await;
        let waits = Waits {
            exit: Duration::from_millis(300),
            ..FAST
        };
        let err = format!(
            "{:#}",
            leave(&sock, "w:1", "claude", None, &waits, None, None)
                .await
                .unwrap_err()
        );
        assert!(err.contains("herdr's last answer"), "{err}");
        assert!(err.contains("try again"), "{err}");
    }

    #[tokio::test]
    async fn a_closed_pane_fails_the_exit_wait_at_once() {
        let closed = Pane {
            closed: true,
            ..Pane::default()
        };
        let (_d, _fake, sock, _) = rig(closed, 0).await;
        // The default waits are 25 h: only an early bail ends this inside the timeout.
        let waits = Waits {
            exit: Duration::from_secs(3600),
            ..FAST
        };
        let err = tokio::time::timeout(
            Duration::from_secs(5),
            leave(&sock, "w:1", "claude", None, &waits, None, None),
        )
        .await
        .expect("no wait on a closed pane")
        .unwrap_err();
        assert!(format!("{err:#}").contains("is closed"), "{err:#}");
    }

    #[tokio::test]
    async fn finish_never_starts_a_second_session_beside_one_that_did_not_leave() {
        let stubborn = Pane {
            stubborn: true,
            ..Pane::default()
        };
        let (d, _fake, sock, start) = rig(stubborn, 0).await;
        let backup = rotating_path(d.path());
        let waits = Waits {
            exit: Duration::from_millis(300),
            ..FAST
        };
        let err = finish(&sock, "w:1", "coordinator", &start, &backup, &waits, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("/exit"), "{err}");
        assert_eq!(starts(d.path()), 0);
        assert!(
            handover_path(d.path()).exists(),
            "the handover is back for a retry"
        );
        assert!(!backup.exists(), "and the backup is gone");
    }

    #[tokio::test]
    async fn an_old_session_that_leaves_late_is_reported_then_replaced() {
        // 13 Dec: the session stayed for hours past the exit wait, then left an empty pane.
        let late = Pane {
            leave_after: Mutex::new(40),
            ..Pane::default()
        };
        let (d, _fake, sock, start) = rig(late, 0).await;
        let backup = rotating_path(d.path());
        let waits = Waits {
            exit: Duration::from_millis(300),
            gone: Duration::from_secs(30),
            ..FAST
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        finish(
            &sock,
            "w:1",
            "coordinator",
            &start,
            &backup,
            &waits,
            Some(&tx),
        )
        .await
        .unwrap();
        drop(tx);
        let said = rx
            .recv()
            .await
            .expect("the stall is reported while it lasts");
        assert!(said.contains("did not leave"), "{said}");
        assert!(rx.recv().await.is_none(), "once");
        assert_eq!(
            starts(d.path()),
            1,
            "the new session starts once the pane is free"
        );
        assert!(backup.with_extension("used").exists());
    }

    #[tokio::test]
    async fn the_background_work_dialog_is_answered_once_and_the_new_session_starts() {
        let dialog = Pane {
            dialog: true,
            ..Pane::default()
        };
        let (d, fake, sock, start) = rig(dialog, 0).await;
        *fake.leave_after.lock().unwrap() = 2;
        let backup = rotating_path(d.path());

        let waits = Waits { exit: LONG, ..FAST };
        finish(&sock, "w:1", "coordinator", &start, &backup, &waits, None)
            .await
            .unwrap();

        assert_eq!(*fake.keys.lock().unwrap(), ["enter"], "option 1, once");
        assert_eq!(starts(d.path()), 1);
    }

    #[tokio::test]
    async fn a_dialog_that_never_clears_is_escaped_and_its_screen_reported() {
        let deaf = Pane {
            dialog: true,
            deaf: true,
            ..Pane::default()
        };
        let (d, fake, sock, start) = rig(deaf, 0).await;
        let backup = rotating_path(d.path());
        let waits = Waits {
            exit: Duration::from_millis(300),
            ..FAST
        };

        let err = finish(&sock, "w:1", "coordinator", &start, &backup, &waits, None)
            .await
            .unwrap_err();

        assert_eq!(
            *fake.keys.lock().unwrap(),
            ["enter", "esc"],
            "the pane is left usable"
        );
        let err = format!("{err:#}");
        assert!(
            err.contains("Exit and stop tasks"),
            "the screen tail: {err}"
        );
        assert_eq!(starts(d.path()), 0);
        assert!(handover_path(d.path()).exists());
    }

    #[tokio::test]
    async fn enter_is_not_sent_unless_the_cursor_is_on_exit_and_stop_tasks() {
        let stay = Pane {
            dialog: true,
            on_stay: true,
            ..Pane::default()
        };
        let (d, fake, sock, start) = rig(stay, 0).await;
        let backup = rotating_path(d.path());
        let waits = Waits {
            exit: Duration::from_millis(300),
            ..FAST
        };

        let err = finish(&sock, "w:1", "coordinator", &start, &backup, &waits, None)
            .await
            .unwrap_err();

        assert_eq!(*fake.keys.lock().unwrap(), ["esc"], "never enter on Stay");
        assert!(format!("{err:#}").contains("got esc"), "{err:#}");
        assert_eq!(starts(d.path()), 0);
    }

    #[test]
    fn a_quoted_command_reads_back_as_the_same_argv() {
        let argv = ["herdr", "a b", "it's", "`x` \"y\" $z", "", "plain-1.md"];
        let cmd: Vec<_> = argv.iter().map(|a| crate::cmdline::sh_quote(a)).collect();
        let out = std::process::Command::new("sh")
            .args(["-c", &format!("printf '%s\\n' {}", cmd.join(" "))])
            .output()
            .unwrap();
        let back = String::from_utf8(out.stdout).unwrap();
        assert_eq!(back.lines().collect::<Vec<_>>(), argv);
    }

    #[test]
    fn only_the_dialogs_own_lines_count() {
        assert!(exit_dialog(EXIT_DIALOG));
        assert!(!exit_dialog(
            "❯ why does Background work is running show Exit and stop tasks?"
        ));
        assert!(!exit_dialog("  Background work is running\n  ❯ 1. Stay\n"));
        let quoted =
            format!("⏺ agent-fleet read\n{EXIT_DIALOG}\n  done\n\n❯ \n  ? for shortcuts\n");
        assert!(
            !exit_dialog(&quoted),
            "a copy above the prompt is not the dialog"
        );
        assert!(
            exit_dialog(&format!("{EXIT_DIALOG}\n\n")),
            "trailing blank rows"
        );
        // Claude 2.1 of 13 Dec draws its footer in lower case: the swap missed it, the dialog
        // stayed up for hours and the old session then left an empty pane.
        let live = format!("{}\n{EXIT_DIALOG_LIVE}", "▔".repeat(40));
        assert!(exit_dialog(&live) && exit_chosen(&live));
    }

    /// The dialog as the 13 Dec rotation's screen showed it.
    const EXIT_DIALOG_LIVE: &str = "\
  Background work is running
  The following will stop when you exit:

  scheduled task · 7,27,47 * * * * · Coordinator tick: agent-fleet read, ps, doctor; r…
  scheduled task · runs once in 18m · Devin limit on kir reset at 17:01. Check `agent-f…

  ❯ 1. Exit and stop tasks
    2. Move to background and exit
    3. Stay

  enter to confirm · esc to cancel
";

    #[tokio::test]
    async fn a_reply_without_the_agent_is_not_an_empty_pane() {
        let bad = Pane {
            bad_shape: true,
            ..Pane::default()
        };
        let (d, _fake, sock, start) = rig(bad, 0).await;
        let backup = rotating_path(d.path());
        assert!(
            finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
                .await
                .is_err()
        );
        assert_eq!(starts(d.path()), 0);
    }

    #[tokio::test]
    async fn a_failing_start_is_retried_then_reported_with_its_error() {
        let (d, _fake, sock, start) = rig(Pane::default(), 3).await;
        let backup = rotating_path(d.path());
        let err = finish(&sock, "w:1", "coordinator", &start, &backup, &FAST, None)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(starts(d.path()), START_TRIES);
        assert!(err.contains("at its shell"), "{err}");
        assert!(handover_path(d.path()).exists());
    }

    /// #2506: each thing the log knows stops a forced handover, and without them it goes.
    #[test]
    fn a_forced_handover_wants_the_ask_read_rest_and_nothing_unread() {
        use crate::state::Msg;
        use crate::tell::{Mail, MailState};
        let now = Utc::now();
        let ago = |m: i64| now - chrono::Duration::minutes(m);
        let lead = "agent:h/s/lead";
        let up = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: lead.into(),
            },
            "p",
            Known::AgentUp(AgentUp {
                agent: lead.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        );
        let mut up = up.into_event();
        up.ts = ago(30);
        let mut base = State::default();
        base.apply(&up);
        let msg = |from: &str, kind: &str, reference: &str, sent: i64| Msg {
            from: from.into(),
            to: lead.into(),
            kind: kind.into(),
            reference: reference.into(),
            text: "t".into(),
            since: ago(sent),
        };
        let size = |session: &str| crate::state::ContextSize {
            tokens: 900_000,
            session: Some(session.into()),
            at: now,
        };
        // The program's own session, not the id of the `agent.up`.
        let now_at = size("claude-1");
        let asked = lead_rotate_ref(&lead_ask_session(&base, lead, Some(&now_at)));
        let read = |mail: Mail, at: i64| Mail::read(mail.msg, lead.into(), ago(at));
        let ask = Mail::sent(msg("host:h", "ROTATE", &asked, 100));
        let mut s = base.clone();
        s.mail.insert("1".into(), ask.clone());
        let why = |s: &State| {
            force_refusal(s, lead, Some(&now_at), now)
                .err()
                .unwrap_or("forced")
        };
        assert!(why(&s).contains("has not read the ask"), "{}", why(&s));
        s.mail.insert("1".into(), read(ask.clone(), 30));
        assert!(
            why(&s).contains("at rest since"),
            "read too lately: {}",
            why(&s)
        );
        s.mail.insert("1".into(), read(ask, 90));
        let ask_read = LeadRead {
            sent: ago(100),
            read: ago(90),
        };
        assert_eq!(force_refusal(&s, lead, Some(&now_at), now), Ok(ask_read));
        // The host sees the turn's end on its own, so the rest can start before the read.
        let rested = |since: DateTime<Utc>| {
            let mut s = s.clone();
            s.agents.get_mut(lead).unwrap().since = since;
            force_refusal(&s, lead, Some(&now_at), now)
        };
        let just_before = ago(90) - chrono::Duration::milliseconds(5);
        assert_eq!(rested(just_before), Ok(ask_read));
        let older = rested(ago(101)).unwrap_err();
        assert!(older.contains("at rest since"), "{older}");
        // After `/clear` the program's session is another and the `agent.up` the same: the
        // ask of the earlier one does not count.
        let cleared = force_refusal(&s, lead, Some(&size("claude-2")), now).unwrap_err();
        assert!(cleared.contains("has not read the ask"), "{cleared}");
        let unread = force_refusal(&s, lead, None, now).unwrap_err();
        assert!(unread.contains("size cannot be read"), "{unread}");
        // #3075: the same lead, started by hand and taken in since: its host never does it.
        let mut hand = s.clone();
        let adopted = Known::AgentAdopted(crate::event::AgentAdopted {
            agent: lead.into(),
            repo: "o/r".into(),
            profile: "p".into(),
            worktree: None,
            branch: None,
            lead: Some("agent:h/s/top".into()),
        });
        let top = json!({ "level": "domain-lead", "by": "x", "since": ago(90) });
        let top = serde_json::from_value(top).unwrap();
        hand.roles.insert("agent:h/s/top".into(), top);
        let me = Actor {
            kind: ActorKind::Agent,
            id: lead.into(),
        };
        let mut e = Envelope::new(me, "p", adopted).into_event();
        e.ts = ago(200);
        hand.apply(&e);
        assert!(hand.adopted(lead));
        assert!(why(&hand).contains("started by hand"), "{}", why(&hand));
        let with = |mail: Mail| {
            let mut s = s.clone();
            s.mail.insert("2".into(), mail);
            why(&s)
        };
        let answer = Mail::sent(msg("agent:h/s/x", "ANSWER", "r", 200));
        assert!(with(answer.clone()).contains("answer it has not read"));
        assert_eq!(with(read(answer, 1)), "forced");
        let spoke = Mail::sent(msg("human:board", "NOTE", "r", 5));
        assert!(with(read(spoke, 1)).contains("a person spoke"));
        let mut working = s.clone();
        working.agents.get_mut(lead).unwrap().state = AgentState::Working;
        assert!(why(&working).contains("at rest since"));
        assert!(!matches!(s.mail["1"].state(), MailState::Sent));
        // A replacement under the old name, rested 20 minutes, with the old size still on the
        // wire and the old ask read: that ask was its predecessor's (#2847).
        let spawned = |at: i64| {
            let request: crate::event::SpawnRequested = serde_json::from_value(json!({
                "name": "lead", "agent": lead, "host": "h", "session": "s", "repo": "o/r",
                "branch": "b", "profile": "p", "brief": "x", "why": "w", "takes_name": true,
            }))
            .unwrap();
            let mut e = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "host:h".into(),
                },
                "p",
                Known::SpawnRequested(Box::new(request)),
            )
            .into_event();
            e.ts = ago(at);
            let mut s = s.clone();
            s.apply(&e);
            s.agents.get_mut(lead).unwrap().since = ago(20);
            s
        };
        let replacement = why(&spawned(25));
        assert!(
            replacement.contains("has not read the ask"),
            "{replacement}"
        );
        // Asked of the one that is there, the same ask counts.
        assert_eq!(why(&spawned(200)), "forced");
    }

    fn coordinator_state(host: &str, kind: Option<&str>) -> State {
        let ev = |body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/coordinator".into(),
                },
                "p",
                body,
            )
            .into_event()
        };
        let mut s = State::default();
        s.apply(&ev(Known::AgentUp(AgentUp {
            agent: "agent:h/s/coordinator".into(),
            host: host.into(),
            kind: kind.map(str::to_string),
            state: AgentState::Working,
            pane: Some("w:1".into()),
        })));
        s.apply(&ev(Known::AgentRole(AgentRole {
            agent: "agent:h/s/coordinator".into(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        })));
        s
    }

    /// A statusline input whose last request read `pct` of 200k tokens, dropped as the agent's
    /// snapshot.
    fn snapshot(dir: &Path, agent: &str, session: &str, pct: f64) {
        store_context(
            dir,
            agent,
            &json!({
                "session_id": session,
                "context_window": { "current_usage": { "cache_read_input_tokens": (pct * 2000.0) as u64 } }
            }),
        );
    }

    /// #458, #2506: a domain-lead at its limit, or worn out by compactions, is asked and never
    /// handed over; one lead at a time; an open or recent handoff, another level, or a size
    /// under the limit asks nothing.
    #[test]
    fn a_lead_past_its_limit_is_asked_one_at_a_time_and_never_forced() {
        use crate::event::{Event, Known};
        let lead = "agent:h/s/lead";
        let t0 = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let up = |state: AgentState, level: Level| {
            let mut s = coordinator_state("h", Some("claude"));
            s.apply(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Host,
                        id: "host:h".into(),
                    },
                    "p",
                    Known::AgentUp(AgentUp {
                        agent: lead.into(),
                        host: "h".into(),
                        kind: Some("claude".into()),
                        state,
                        pane: Some("w:2".into()),
                    }),
                )
                .into_event(),
            );
            s.apply(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: "agent:h/s/coordinator".into(),
                    },
                    "p",
                    Known::AgentRole(AgentRole {
                        agent: lead.into(),
                        level: Some(level),
                        lead: Some("agent:h/s/coordinator".into()),
                        domain: Some("payments".into()),
                    }),
                )
                .into_event(),
            );
            let req: crate::event::SpawnRequested = serde_json::from_value(json!({
                "name": "lead", "agent": lead, "host": "h", "session": "s", "repo": "o/r",
                "branch": "b", "profile": "p", "brief": "x", "why": "t"
            }))
            .unwrap();
            s.spawns.insert(
                "sp1".into(),
                crate::state::Spawn::requested(req, "agent:h/s/coordinator".into(), "p".into(), t0),
            );
            s.agents.get_mut(lead).unwrap().since = t0;
            s
        };
        let sizes = |tokens| {
            BTreeMap::from([(
                lead.to_string(),
                crate::state::ContextSize {
                    tokens,
                    session: Some("cs1".into()),
                    at: t0,
                },
            )])
        };
        let run = |s: &State, events: &[Event], tokens, mins: i64| {
            lead_rotations(
                s,
                events,
                &sizes(tokens),
                "h",
                "agent:h/s/",
                &|_| 250_000,
                t0 + chrono::Duration::minutes(mins),
            )
            .into_iter()
            .next()
        };
        let idle = up(AgentState::Idle, Level::DomainLead);
        assert_eq!(run(&idle, &[], 249_999, 1), None, "under the limit");
        let asked = run(&idle, &[], 600_000, 5 * 60).unwrap();
        assert_eq!(asked.session, "cs1", "however long idle, it is only asked");
        let mut tell = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: lead.into(),
                kind: "ROTATE".into(),
                reference: lead_rotate_ref("cs1"),
                text: "x".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        )
        .into_event();
        tell.ts = t0 + chrono::Duration::minutes(1);
        let log = vec![tell];
        assert_eq!(run(&idle, &log, 250_000, 2), None, "asked once");
        assert!(
            run(&idle, &log, 250_000, 7 * 60 + 2).is_some(),
            "asked again after RENUDGE"
        );

        let mut worn = idle.clone();
        worn.compactions.insert(
            lead.into(),
            crate::state::Compactions { count: 3, last: t0 },
        );
        let why = run(&worn, &[], 1_000, 1).unwrap().why;
        assert!(why.contains("compacted 3 times"), "{why}");

        // Another lead's handover under way holds every other one.
        let other = "agent:h/s/other";
        let mut two = idle.clone();
        let a = two.agents[lead].clone();
        two.agents.insert(other.into(), a);
        let role = two.roles[lead].clone();
        two.roles.insert(other.into(), role);
        let mut sp = two.spawns["sp1"].clone();
        sp.request.agent = other.into();
        sp.request.name = "other".into();
        two.spawns.insert("sp9".into(), sp);
        assert_eq!(run(&two, &log, 250_000, 2), None, "one was just asked");
        two.context
            .insert(other.into(), sizes(250_000)[lead].clone());
        let both = |mins: i64| {
            let mut all = sizes(250_000);
            all.insert(other.into(), sizes(250_000)[lead].clone());
            lead_rotations(
                &two,
                &log,
                &all,
                "h",
                "agent:h/s/",
                &|_| 250_000,
                t0 + chrono::Duration::minutes(mins),
            )
            .into_iter()
            .next()
        };
        assert_eq!(both(30), None, "held for an hour");
        assert_eq!(
            both(62).unwrap().agent,
            other,
            "then the next, not the same"
        );
        assert!(!lead_handover_open(&two), "an ask opens nothing");
        two.spawns.get_mut("sp9").unwrap().handoff = crate::handoff::Handoff::Requested {
            spawn: "sp2".into(),
            to: "p".into(),
            why: crate::handoff::Why::Worn,
            at: t0,
        };
        assert!(
            lead_handover_open(&two),
            "an open handover holds the coordinator"
        );

        let mut fresh = idle.clone();
        fresh.spawns.get_mut("sp1").unwrap().request.replaces = Some("sp0".into());
        assert_eq!(run(&fresh, &[], 300_000, 2 * 60), None, "just handed over");
        assert!(run(&fresh, &[], 300_000, 3 * 60).is_some());

        let implementer = up(AgentState::Idle, Level::Implementer);
        assert_eq!(
            run(&implementer, &[], 300_000, 2),
            None,
            "implementers rotate by compactions"
        );
        let mut open = up(AgentState::Idle, Level::DomainLead);
        open.spawns.get_mut("sp1").unwrap().handoff = crate::handoff::Handoff::Requested {
            spawn: "sp2".into(),
            to: "p".into(),
            why: crate::handoff::Why::Worn,
            at: t0,
        };
        assert_eq!(run(&open, &[], 300_000, 2), None, "a handoff already open");
    }

    /// #458: `ps` and `doctor` take a fresh local snapshot of this host's agent when the wire
    /// has no size; a stale one, another host's agent, a dropped session's and a wire size are
    /// left alone.
    #[test]
    fn a_fresh_local_snapshot_fills_a_missing_context_size() {
        let d = tempfile::tempdir().unwrap();
        let c = "agent:h/s/coordinator";
        snapshot(d.path(), c, "cs1", 80.0);
        let now = Utc::now();
        let mut s = coordinator_state("h", Some("claude"));
        assert!(
            context_sizes(&s, "other", d.path(), now).is_empty(),
            "another host's agent"
        );
        let later = now + chrono::Duration::hours(1);
        assert!(
            context_sizes(&s, "h", d.path(), later).is_empty(),
            "a stale snapshot"
        );
        let got = context_sizes(&s, "h", d.path(), now);
        assert_eq!(got[c].tokens, 160_000);
        assert_eq!(got[c].session.as_deref(), Some("cs1"));
        let mut dropped = s.clone();
        dropped.context_dropped.insert(c.into(), got[c].clone());
        assert!(
            context_sizes(&dropped, "h", d.path(), now).is_empty(),
            "the predecessor's snapshot, whose size the fold dropped"
        );
        s.context = got;
        s.context.get_mut(c).unwrap().tokens = 5;
        assert_eq!(
            context_sizes(&s, "h", d.path(), now)[c].tokens,
            5,
            "the wire's size is kept"
        );
    }

    #[test]
    fn the_statusline_names_the_running_session_of_this_life_only() {
        let d = tempfile::tempdir().unwrap();
        let c = "agent:h/s/coordinator";
        let mut s = coordinator_state("h", Some("claude"));
        let now = Utc::now();
        assert_eq!(running_session(&s, d.path(), c, now), None, "no snapshot");
        snapshot(d.path(), c, "cs1", 80.0);
        let now = Utc::now();
        let got = |s: &State, now| running_session(s, d.path(), c, now);
        assert_eq!(got(&s, now).as_deref(), Some("cs1"));
        assert_eq!(got(&s, now + chrono::Duration::minutes(4)), None, "old");
        let mut cleared = s.clone();
        let size = context_sizes(&s, "h", d.path(), now)[c].clone();
        cleared.context_dropped.insert(c.into(), size);
        assert_eq!(got(&cleared, now), None, "a cleared session");
        // An agent that came up after the snapshot was written runs another one.
        let up = ulid::Ulid::from_parts(now.timestamp_millis() as u64 + 60_000, 0);
        s.agents.get_mut(c).unwrap().session = up.to_string();
        assert_eq!(got(&s, now), None, "an earlier life's");
    }

    /// #458: Claude Code 2.1.346's statusline input for an Opus session with a 1M window, one
    /// reply in. `used_percentage` (18) is not a share of `context_window_size`: 18% of 1M is
    /// 180k, but the live context is the last request's input, 70517 tokens. Reading the
    /// percentage nudged a coordinator at "300000 tokens" whose context held 123k.
    #[test]
    fn the_context_size_is_the_last_requests_input_not_the_percentage() {
        let input = json!({
            "session_id": "sess-1",
            "context_window": {
                "total_input_tokens": 70517,
                "total_output_tokens": 146,
                "context_window_size": 1_000_000,
                "current_usage": {
                    "input_tokens": 2,
                    "output_tokens": 146,
                    "cache_creation_input_tokens": 70515,
                    "cache_read_input_tokens": 0
                },
                "used_percentage": 18,
                "remaining_percentage": 82
            }
        });
        assert_eq!(context_tokens(&input), Some(70_517));
        // Before the first reply `current_usage` is null: no data, whatever the percentage.
        let first = json!({
            "context_window": { "current_usage": null, "used_percentage": 0, "context_window_size": 1_000_000 }
        });
        assert_eq!(context_tokens(&first), None);
    }

    #[test]
    fn a_statusline_snapshot_is_stored_keyed_by_agent_and_read_back() {
        let d = tempfile::tempdir().unwrap();
        snapshot(d.path(), "agent:h/s/coordinator", "sess-1", 75.5);
        let snap = read_context(d.path(), "agent:h/s/coordinator").unwrap();
        assert_eq!(snap.tokens, 151_000);
        assert_eq!(snap.session, "sess-1");
        // No first response yet (no usage) stores nothing.
        store_context(
            d.path(),
            "agent:h/s/lead",
            &json!({
                "session_id": "sess-2",
                "context_window": { "current_usage": null, "used_percentage": 40 }
            }),
        );
        assert!(read_context(d.path(), "agent:h/s/lead").is_none());
        // The cumulative input total is not the live context size and is never read.
        store_context(
            d.path(),
            "agent:h/s/lead",
            &json!({
                "session_id": "sess-2",
                "context_window": { "total_input_tokens": 900_000 }
            }),
        );
        assert!(read_context(d.path(), "agent:h/s/lead").is_none());
        // A newer write replaces the older one, so a rotated session reads low again.
        snapshot(d.path(), "agent:h/s/coordinator", "sess-2", 2.0);
        let snap = read_context(d.path(), "agent:h/s/coordinator").unwrap();
        assert_eq!(snap.tokens, 4_000);
        assert_eq!(snap.session, "sess-2");
    }

    #[test]
    fn the_rotation_is_due_only_for_this_hosts_claude_coordinator_over_the_threshold() {
        let d = tempfile::tempdir().unwrap();
        let s = coordinator_state("h", Some("claude"));
        snapshot(d.path(), "agent:h/s/coordinator", "sess-1", 75.5);
        let found = due(
            &s,
            "h",
            d.path(),
            &idle_rotation(),
            Some(150_000),
            Utc::now(),
        )
        .expect("over the threshold on this host");
        assert_eq!(found.agent, "agent:h/s/coordinator");
        assert!(found.why.contains("151000 tokens"), "{}", found.why);
        assert!(
            due(
                &s,
                "h",
                d.path(),
                &idle_rotation(),
                Some(151_001),
                Utc::now()
            )
            .is_none(),
            "under the threshold"
        );
        assert!(
            due(
                &s,
                "other",
                d.path(),
                &idle_rotation(),
                Some(150_000),
                Utc::now()
            )
            .is_none(),
            "another host's coordinator"
        );
        let not_claude = coordinator_state("h", Some("codex"));
        assert!(
            due(
                &not_claude,
                "h",
                d.path(),
                &idle_rotation(),
                Some(150_000),
                Utc::now()
            )
            .is_none()
        );
        let mut no_role = coordinator_state("h", Some("claude"));
        no_role.roles.clear();
        assert!(
            due(
                &no_role,
                "h",
                d.path(),
                &idle_rotation(),
                Some(150_000),
                Utc::now()
            )
            .is_none()
        );
        let empty = tempfile::tempdir().unwrap();
        assert!(
            due(
                &s,
                "h",
                empty.path(),
                &idle_rotation(),
                Some(150_000),
                Utc::now()
            )
            .is_none(),
            "no snapshot, nothing due"
        );
        // A snapshot the hook stopped refreshing is a dead pane's, not a context size.
        let stale = Utc::now() + chrono::Duration::minutes(11);
        assert!(
            due(&s, "h", d.path(), &idle_rotation(), Some(150_000), stale).is_none(),
            "stale"
        );
    }

    #[test]
    fn the_nudge_tell_goes_to_the_coordinator_with_the_rotation_steps() {
        let nudge = nudge_tell(&Due {
            agent: "agent:h/s/coordinator".into(),
            why: "your context is at 151234 tokens".into(),
        });
        assert_eq!(nudge.to, "agent:h/s/coordinator");
        assert!(
            ![
                "ACK",
                "INFO",
                "FYI",
                "REPORT",
                "OPEN",
                "DONE",
                "IDLE",
                "HELD",
                "UNMANAGED",
                "MERGED",
                "RETIRE",
                "FIX",
                "DIGEST",
                "orphan-pr"
            ]
            .contains(&nudge.kind.as_str()),
            "a rotation nudge keeps its urgent retransmit policy"
        );
        assert!(
            nudge.text.contains("agent-fleet coordinator rotate"),
            "{nudge:?}"
        );
        assert!(nudge.text.contains("handover"), "{nudge:?}");
        assert!(nudge.text.contains("151234"), "the token count: {nudge:?}");
    }

    /// #458: the root coordinator rotates after 3 automatic compactions this incarnation, at a
    /// turn boundary; a nudge it did not act on is repeated after a later compaction or 6 h,
    /// and a new incarnation starts the count anew.
    #[test]
    fn a_coordinator_compacted_three_times_is_due_at_its_turn_boundary_and_asked_again() {
        let d = tempfile::tempdir().unwrap();
        let c = "agent:h/s/coordinator";
        let t0 = Utc::now() - chrono::Duration::hours(12);
        let at = |mins: i64, actor: &str, body| {
            let mut e = Envelope::new(
                Actor {
                    kind: if actor.starts_with("host:") {
                        ActorKind::Host
                    } else {
                        ActorKind::Agent
                    },
                    id: actor.into(),
                },
                "p",
                body,
            )
            .into_event();
            e.ts = t0 + chrono::Duration::minutes(mins);
            e
        };
        let up = |mins| {
            at(
                mins,
                "host:h",
                Known::AgentUp(AgentUp {
                    agent: c.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Working,
                    pane: Some("w:1".into()),
                }),
            )
        };
        let role = |mins| {
            at(
                mins,
                c,
                Known::AgentRole(AgentRole {
                    agent: c.into(),
                    level: Some(Level::RootCoordinator),
                    lead: None,
                    domain: None,
                }),
            )
        };
        let compact = |mins| {
            at(
                mins,
                c,
                Known::AgentSignal(AgentSignal {
                    agent: c.into(),
                    program: "claude".into(),
                    signal: "compacting".into(),
                    detail: None,
                }),
            )
        };
        let turn = |mins, st| {
            at(
                mins,
                "host:h",
                Known::AgentState(AgentStateChanged {
                    bg_job: None,
                    agent: c.into(),
                    state: st,
                    session: None,
                }),
            )
        };
        let first_up = up(0);
        let first_session = first_up.id.clone();
        let now = |mins| t0 + chrono::Duration::minutes(mins);
        let due_at = |log: &[Event], mins, rotation: &Rotation| {
            due(&State::fold(log), "h", d.path(), rotation, None, now(mins))
        };
        let mut rotation = idle_rotation();
        let mut log = vec![first_up, role(0), compact(10), compact(20)];
        log.push(turn(21, AgentState::Idle));
        assert!(due_at(&log, 22, &rotation).is_none(), "two compactions");
        log.push(turn(29, AgentState::Working));
        log.push(compact(30));
        assert!(
            due_at(&log, 31, &rotation).is_none(),
            "mid-turn: nothing in flight is cut"
        );
        log.push(turn(32, AgentState::Idle));
        let found = due_at(&log, 33, &rotation).expect("3 compactions, its turn over");
        assert_eq!(found.agent, c);
        assert!(found.why.contains("3 times"), "{}", found.why);
        assert!(
            due(
                &State::fold(&log),
                "other",
                d.path(),
                &idle_rotation(),
                None,
                now(33)
            )
            .is_none(),
            "another host's coordinator"
        );
        rotation = next_rotation(
            &rotation,
            &RotationEvent::Nudge {
                session: first_session.clone(),
                at: now(33),
                why: "t".into(),
            },
        )
        .unwrap();
        assert!(due_at(&log, 34, &rotation).is_none(), "nudged");
        assert!(due_at(&log, 33 + 5 * 60, &rotation).is_none(), "under 6 h");
        assert!(
            due_at(&log, 33 + 6 * 60, &rotation).is_some(),
            "asked again after 6 h"
        );
        log.push(compact(40));
        log.push(turn(41, AgentState::Done));
        assert!(
            due_at(&log, 42, &rotation).is_some(),
            "asked again after a later compaction"
        );
        rotation = next_rotation(
            &rotation,
            &RotationEvent::Nudge {
                session: first_session.clone(),
                at: now(42),
                why: "t".into(),
            },
        )
        .unwrap();
        assert!(due_at(&log, 43, &rotation).is_none());
        // The rotation: the old session leaves the pane, the fresh one comes up under the name.
        log.push(at(
            50,
            "host:h",
            Known::AgentDown(AgentDown {
                agent: c.into(),
                reason: Some("agent left the pane".into()),
                session: None,
            }),
        ));
        let second_up = up(51);
        let second_session = second_up.id.clone();
        log.push(second_up);
        rotation = next_rotation(
            &rotation,
            &RotationEvent::NewIncarnation {
                session: second_session,
            },
        )
        .unwrap();
        log.push(role(51));
        log.push(turn(52, AgentState::Idle));
        assert!(
            due_at(&log, 53 + 7 * 60, &rotation).is_none(),
            "a fresh session counts anew"
        );
    }

    /// #492: a coordinator replaced by hand or after a crash within the snapshot's freshness
    /// window is not asked to rotate for the old session's size.
    #[test]
    fn a_snapshot_older_than_the_incarnation_never_nudges_it() {
        let d = tempfile::tempdir().unwrap();
        let c = "agent:h/s/coordinator";
        snapshot(d.path(), c, "sess-1", 80.0);
        let file = context_file(d.path(), c);
        let mut snap: Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        snap["read_at"] = json!(Utc::now() - chrono::Duration::minutes(2));
        std::fs::write(&file, snap.to_string()).unwrap();
        // The incarnation comes up after that snapshot.
        std::thread::sleep(std::time::Duration::from_millis(5));
        let s = coordinator_state("h", Some("claude"));
        assert!(
            due(
                &s,
                "h",
                d.path(),
                &idle_rotation(),
                Some(150_000),
                Utc::now()
            )
            .is_none(),
            "the previous session's snapshot"
        );
        snapshot(d.path(), c, "sess-2", 80.0);
        assert!(
            due(
                &s,
                "h",
                d.path(),
                &idle_rotation(),
                Some(150_000),
                Utc::now()
            )
            .is_some(),
            "its own snapshot still counts"
        );
    }

    /// #458: a session that started a rotation which then failed is still the coordinator: its
    /// snapshot counts against the threshold again, so the host asks again.
    #[test]
    fn a_failed_rotation_leaves_the_session_due_by_its_tokens() {
        let d = tempfile::tempdir().unwrap();
        let c = "agent:h/s/coordinator";
        snapshot(d.path(), c, "sess-1", 80.0);
        retire_session(d.path(), c);
        let s = coordinator_state("h", Some("claude"));
        let session = s.session_of(c).unwrap();
        let rotating = next_rotation(&idle_rotation(), &start_rotation(1, &session)).unwrap();
        assert!(
            due(&s, "h", d.path(), &rotating, Some(150_000), Utc::now()).is_none(),
            "the rotation is in flight"
        );
        let failed_at = Utc::now() - chrono::Duration::minutes(1);
        let failed = next_rotation(
            &rotating,
            &RotationEvent::Fail {
                attempt: 1,
                session: session.clone(),
                reason: "the old session never stayed at rest".into(),
                at_shell: false,
                at: failed_at,
            },
        )
        .unwrap();
        assert!(
            due(&s, "h", d.path(), &failed, Some(150_000), Utc::now()).is_none(),
            "a failure is not retried in a loop: the same session waits"
        );
        let later = failed_at + RENUDGE;
        let file = context_file(d.path(), c);
        let mut snap: Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        snap["read_at"] = json!(later);
        std::fs::write(&file, snap.to_string()).unwrap();
        assert!(
            due(&s, "h", d.path(), &failed, Some(150_000), later).is_some(),
            "the rotation failed: the same session is due again after 6 h"
        );
        let mut compacted = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: c.into(),
            },
            "p",
            Known::AgentSignal(AgentSignal {
                agent: c.into(),
                program: "claude".into(),
                signal: "compacting".into(),
                detail: None,
            }),
        )
        .into_event();
        compacted.ts = Utc::now();
        let mut s = s;
        s.apply(&compacted);
        assert!(
            due(&s, "h", d.path(), &failed, Some(150_000), Utc::now()).is_some(),
            "a compaction after the failure asks again at once"
        );
    }

    /// #458: a failed rotation stands until a new incarnation of the coordinator comes up; only
    /// its own session-scoped report counts.
    #[test]
    fn a_failed_rotation_stands_until_a_new_session_comes_up() {
        let c = "agent:h/s/coordinator";
        let mut s = coordinator_state("h", Some("claude"));
        let session = s.session_of(c).unwrap();
        let by = |actor: &str, body: Known| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: actor.into(),
                },
                "p",
                body,
            )
            .into_event()
        };
        let started = || RotateStarted {
            agent: c.into(),
            session: session.clone(),
            attempt: 1,
        };
        let failed = || RotateFailed {
            agent: c.into(),
            reason: "the old session did not leave".into(),
            session: Some(session.clone()),
            attempt: Some(1),
            at_shell: Some(false),
        };
        s.apply(&by("agent:h/s/other", Known::RotateStarted(started())));
        s.apply(&by("agent:h/s/other", Known::RotateFailed(failed())));
        assert!(
            matches!(s.rotations[c], crate::state::Rotation::Fresh { .. }),
            "someone else's report"
        );
        s.apply(&by(c, Known::RotateStarted(started())));
        s.apply(&by(c, Known::RotateFailed(failed())));
        assert!(matches!(
            &s.rotations[c],
            crate::state::Rotation::Failed { reason, .. } if reason == "the old session did not leave"
        ));
        let host = |body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                body,
            )
            .into_event()
        };
        let up = || {
            host(Known::AgentUp(AgentUp {
                agent: c.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w:1".into()),
            }))
        };
        s.apply(&host(Known::AgentDown(AgentDown {
            agent: c.into(),
            reason: Some("agent left the pane".into()),
            session: Some(session.clone()),
        })));
        assert!(
            matches!(s.rotations[c], crate::state::Rotation::Failed { .. }),
            "the pane at its shell"
        );
        s.apply(&up());
        assert!(
            matches!(s.rotations[c], crate::state::Rotation::Fresh { .. }),
            "a new session came up"
        );
    }

    #[test]
    fn a_nudged_session_is_not_nudged_again() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("nudged.json");
        assert!(!crate::signal::reported(&file, "sess-1"));
        crate::signal::remember(&file, "sess-1");
        assert!(crate::signal::reported(&file, "sess-1"));
        assert!(!crate::signal::reported(&file, "sess-2"));
    }
}
