//! The failed answers of spawn requests a host process still owes: one state per request, one
//! table of moves (docs/STATE-MACHINES.md). `spawn` writes the answers; the host keeps this.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

use crate::event::new_id;
use crate::state::State;

/// How long after a failed reject answer attempt `attempt` the next one is due: 1 min,
/// doubling to a 15-minute cap.
pub(crate) fn reject_retry_after(attempt: u32) -> chrono::Duration {
    let minutes = match attempt {
        0 | 1 => 1,
        2 => 2,
        3 => 4,
        4 => 8,
        _ => 15,
    };
    chrono::Duration::minutes(minutes)
}

/// How many times one failed answer is sent before this process stops retrying it. At the
/// backoff above, the eighth send is one hour after the first; the spool itself still replays
/// anything it holds, so more copies of the same answer do not help a fold that never took it.
pub(crate) const REJECT_RETRY_MAX: u32 = 8;

/// One spawn's failed answer. `Ready` is no attempt yet, `Writing` is the publish in this
/// scan, `Cooling` waits out the backoff after it, and `Refused` and `Capped` are terminal:
/// the hub gave a verdict retrying cannot change, or the answer never folded by the cap. The
/// answer text lives on the attempt so a later scan can re-send the same answer rather than
/// reinterpret the request.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RejectPhase {
    Ready,
    Writing {
        attempt: u32,
        at: DateTime<Utc>,
        error: String,
        event: String,
    },
    Cooling {
        attempt: u32,
        at: DateTime<Utc>,
        error: String,
        event: String,
    },
    Refused {
        attempt: u32,
        event: String,
        why: String,
    },
    Capped {
        attempt: u32,
        event: String,
    },
}

/// What happens to one reject answer attempt.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RejectMove {
    /// A scan begins an answer at `at`, as event `event`.
    Begin {
        at: DateTime<Utc>,
        error: String,
        event: String,
    },
    /// Its `spawn.result` reached the hub or the spool.
    Written { event: String },
    /// Its `spawn.result` did not reach the replica, for a reason a retry may repair.
    Unwritten { event: String },
    /// The hub refused this answer event outright, now or when its spool replayed.
    Refused { event: String, why: String },
}

/// The reject-answer transition table. `None` is a move it does not list; no side effects.
/// A verdict or completion names its event, so one attempt never ends another.
pub(crate) fn reject_next(phase: &RejectPhase, mv: &RejectMove) -> Option<RejectPhase> {
    use RejectMove as M;
    use RejectPhase as P;
    match (phase, mv) {
        (P::Ready, M::Begin { at, error, event }) => Some(P::Writing {
            attempt: 1,
            at: *at,
            error: error.clone(),
            event: event.clone(),
        }),
        (
            P::Cooling {
                attempt,
                at: since,
                error,
                ..
            },
            M::Begin { at, event, .. },
        ) if *attempt < REJECT_RETRY_MAX && *at >= *since + reject_retry_after(*attempt) => {
            Some(P::Writing {
                attempt: attempt + 1,
                at: *at,
                error: error.clone(),
                event: event.clone(),
            })
        }
        (
            P::Writing {
                attempt,
                at,
                error,
                event: writing,
            },
            M::Written { event } | M::Unwritten { event },
        ) if writing == event => {
            if *attempt >= REJECT_RETRY_MAX {
                Some(P::Capped {
                    attempt: *attempt,
                    event: event.clone(),
                })
            } else {
                Some(P::Cooling {
                    attempt: *attempt,
                    at: *at,
                    error: error.clone(),
                    event: event.clone(),
                })
            }
        }
        (
            P::Writing {
                attempt,
                event: writing,
                ..
            },
            M::Refused { event, why },
        ) if writing == event => Some(P::Refused {
            attempt: *attempt,
            event: event.clone(),
            why: why.clone(),
        }),
        (
            P::Cooling {
                attempt,
                event: written,
                ..
            },
            M::Refused { event, why },
        ) if written == event => Some(P::Refused {
            attempt: *attempt,
            event: event.clone(),
            why: why.clone(),
        }),
        _ => None,
    }
}

pub(crate) fn reject_apply(phase: &mut RejectPhase, mv: &RejectMove) -> bool {
    let Some(next) = reject_next(phase, mv) else {
        return false;
    };
    *phase = next;
    true
}

/// The reject attempts this host process has begun, keyed by spawn request id.
#[derive(Default)]
pub(crate) struct Rejects {
    pub(crate) inner: BTreeMap<String, RejectPhase>,
}

impl Rejects {
    /// Begin a first answer attempt if the phase table lists the move. False means not due,
    /// already being written, or terminal.
    pub(crate) fn begin(&mut self, id: &str, error: &str, at: DateTime<Utc>) -> bool {
        let phase = self
            .inner
            .entry(id.to_string())
            .or_insert(RejectPhase::Ready);
        reject_apply(
            phase,
            &RejectMove::Begin {
                at,
                error: error.into(),
                event: new_id(),
            },
        )
    }

    /// Begin the next attempt of an answer already recorded, keeping its original text. False
    /// means no such answer, not due, already being written, or terminal.
    pub(crate) fn begin_retry(&mut self, id: &str, at: DateTime<Utc>) -> bool {
        let Some(error) = self.error(id) else {
            return false;
        };
        self.inner.get_mut(id).is_some_and(|phase| {
            reject_apply(
                phase,
                &RejectMove::Begin {
                    at,
                    error,
                    event: new_id(),
                },
            )
        })
    }

    /// The event and answer text of the attempt already in `Writing` (this scan chose it), or
    /// of an attempt a direct writer may begin now. `None` means not due or terminal. The text
    /// comes from the attempt, so a retry re-sends the first answer even when its caller names a
    /// newer failure.
    pub(crate) fn writing_or_begin(
        &mut self,
        id: &str,
        error: &str,
        at: DateTime<Utc>,
    ) -> Option<(String, String)> {
        if let Some(answer) = self.writing_answer(id) {
            return Some(answer);
        }
        let began = if self.contains(id) {
            self.begin_retry(id, at)
        } else {
            self.begin(id, error, at)
        };
        if began { self.writing_answer(id) } else { None }
    }

    /// The event and answer text of an attempt in flight.
    pub(crate) fn writing_answer(&self, id: &str) -> Option<(String, String)> {
        match self.inner.get(id) {
            Some(RejectPhase::Writing { event, error, .. }) => Some((event.clone(), error.clone())),
            _ => None,
        }
    }

    /// Whether this answer reached its retry cap without folding.
    pub(crate) fn capped(&self, id: &str) -> bool {
        matches!(self.inner.get(id), Some(RejectPhase::Capped { .. }))
    }

    /// Whether a recorded answer is due for its next attempt now. Pure selection uses this;
    /// only the writer, after it re-takes the spawn record, applies the `Begin` move.
    pub(crate) fn retry_due(&self, id: &str, now: DateTime<Utc>) -> bool {
        match self.inner.get(id) {
            Some(RejectPhase::Cooling { attempt, at, .. }) => {
                *attempt < REJECT_RETRY_MAX && now >= *at + reject_retry_after(*attempt)
            }
            _ => false,
        }
    }

    /// Whether this request already has a reject attempt, due or not.
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.inner.contains_key(id)
    }

    /// The answer text of an attempt in flight or cooling.
    pub(crate) fn error(&self, id: &str) -> Option<String> {
        match self.inner.get(id) {
            Some(RejectPhase::Writing { error, .. } | RejectPhase::Cooling { error, .. }) => {
                Some(error.clone())
            }
            _ => None,
        }
    }

    /// Record how the attempt begun in this scan ended. False means it was not `Writing`.
    pub(crate) fn finish(&mut self, id: &str, mv: RejectMove) -> bool {
        self.inner
            .get_mut(id)
            .is_some_and(|phase| reject_apply(phase, &mv))
    }

    /// Move every spooled answer the hub has since refused to `Refused`. Returns the requests
    /// newly terminal, for one log line each.
    pub(crate) fn apply_verdicts(
        &mut self,
        verdicts: &[crate::client::Verdict],
    ) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (id, phase) in &mut self.inner {
            for v in verdicts {
                let mv = RejectMove::Refused {
                    event: v.id.clone(),
                    why: v.why.clone(),
                };
                if reject_apply(phase, &mv) {
                    out.push((id.clone(), v.why.clone()));
                }
            }
        }
        out
    }

    /// A spawn record is the bound of the retry's meaning: once it prunes, this process can
    /// forget its answer attempts too.
    pub(crate) fn retain_spawns(&mut self, state: &State) {
        self.inner.retain(|id, _| state.spawns.contains_key(id));
    }
}
