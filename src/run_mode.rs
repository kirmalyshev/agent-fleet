//! The host's run mode while a self-update replaces its binary: one explicit state, with the
//! work a restart would cut short kept behind the same mutex.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

/// Whether this host serves new work, drains for a replaced binary, or is on its way out.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Mode {
    Serving {
        behind_since: Option<DateTime<Utc>>,
    },
    Draining {
        behind_since: Option<DateTime<Utc>>,
        since: DateTime<Utc>,
        deadline: tokio::time::Instant,
        for_commit: String,
    },
    Exiting,
}

/// The only inputs that may move `Mode`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ModeEvent {
    Ahead {
        at: DateTime<Utc>,
    },
    CaughtUp,
    Replaced {
        at: DateTime<Utc>,
        deadline: tokio::time::Instant,
        for_commit: String,
    },
    BusyEmpty,
    Deadline,
}

impl Mode {
    /// The one transition table. It is pure: the caller starts no work and exits no process here.
    fn next(&self, event: &ModeEvent) -> Option<Self> {
        match (self, event) {
            (Self::Serving { behind_since }, ModeEvent::Ahead { at }) => Some(Self::Serving {
                behind_since: Some(behind_since.unwrap_or(*at)),
            }),
            (Self::Serving { .. }, ModeEvent::CaughtUp) => {
                Some(Self::Serving { behind_since: None })
            }
            (
                Self::Serving { behind_since },
                ModeEvent::Replaced {
                    at,
                    deadline,
                    for_commit,
                },
            ) => Some(Self::Draining {
                behind_since: *behind_since,
                since: *at,
                deadline: *deadline,
                for_commit: for_commit.clone(),
            }),
            (Self::Draining { .. }, ModeEvent::BusyEmpty | ModeEvent::Deadline) => {
                Some(Self::Exiting)
            }
            _ => None,
        }
    }
}

/// The longest a doorbell takes: its waits for `working` and for its program's `prompt`.
const RING_TAKES: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a due update goes before new merges on this host, and how long merges then run
/// freely before it may go first again. One running gate (7 to 11 min) and a build fit in it;
/// with the gate it delayed, it stays under `merge::WAIT`.
pub(crate) const HOLD_MAX: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Who goes first on this host, a due self-update or a new merge (#1468). Decided here because
/// several leads send merges to one host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum MergeOrder {
    /// Merge gates start as they come.
    Open,
    /// An update is due or running: no new merge gate starts. Running ones are left to end.
    UpdateNext { since: tokio::time::Instant },
    /// The update did not get through in `HOLD_MAX`: merges start again.
    GaveUp { since: tokio::time::Instant },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum OrderEvent {
    /// An update is due, held by a merge or running.
    Due { at: tokio::time::Instant },
    /// No update is due: it ended without a restart, or the host is not behind.
    Clear,
    /// Time passed.
    Expire { at: tokio::time::Instant },
}

impl MergeOrder {
    /// The one transition table. `None` refuses the move.
    fn next(self, event: OrderEvent) -> Option<Self> {
        let over = |since, at: tokio::time::Instant| at.duration_since(since) >= HOLD_MAX;
        match (self, event) {
            (Self::Open, OrderEvent::Due { at }) => Some(Self::UpdateNext { since: at }),
            (Self::GaveUp { since }, OrderEvent::Due { at }) if over(since, at) => {
                Some(Self::UpdateNext { since: at })
            }
            (Self::UpdateNext { since }, OrderEvent::Expire { at }) if over(since, at) => {
                Some(Self::GaveUp { since: at })
            }
            (Self::UpdateNext { .. } | Self::GaveUp { .. }, OrderEvent::Clear) => Some(Self::Open),
            _ => None,
        }
    }
}

/// `Mode` plus the in-flight work, behind the one lock a host uses for both. `next_id` staying
/// inside this value makes a dropped guard's id impossible to confuse with a later one's.
#[derive(Debug)]
pub(crate) struct Run {
    mode: Mode,
    order: MergeOrder,
    busy: BTreeMap<u64, String>,
    next_id: u64,
}

impl Default for Run {
    fn default() -> Self {
        Self {
            mode: Mode::Serving { behind_since: None },
            order: MergeOrder::Open,
            busy: BTreeMap::new(),
            next_id: 0,
        }
    }
}

impl Run {
    /// Start guarded work only in `Serving`. This check and the registration are one locked
    /// write, so a drain cannot slip between them.
    pub(crate) fn guard(&mut self, what: String) -> Option<u64> {
        if !matches!(self.mode, Mode::Serving { .. }) {
            return None;
        }
        Some(self.register(what))
    }

    /// `guard` for a doorbell, which a drain that still waits for other work, with `RING_TAKES`
    /// left, lets through: held back, every tell waits out the whole drain (#1930).
    pub(crate) fn guard_ring(&mut self, what: String, now: tokio::time::Instant) -> Option<u64> {
        match self.mode {
            Mode::Draining { deadline, .. }
                if !self.busy.is_empty() && now + RING_TAKES < deadline =>
            {
                Some(self.register(what))
            }
            _ => self.guard(what),
        }
    }

    fn register(&mut self, what: String) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.busy.insert(id, what);
        id
    }

    /// Apply an order event through the table. A refused move changes nothing.
    pub(crate) fn order(&mut self, event: OrderEvent) -> bool {
        let Some(to) = self.order.next(event) else {
            return false;
        };
        self.order = to;
        true
    }

    /// Whether a due update still goes before new merges; past its bound it no longer does,
    /// which is logged once.
    pub(crate) fn holds_merges(&mut self, now: tokio::time::Instant) -> bool {
        if self.order(OrderEvent::Expire { at: now }) {
            eprintln!(
                "agent-fleet host: update: it did not get through in {} min: merges start again",
                HOLD_MAX.as_secs() / 60
            );
        }
        matches!(self.order, MergeOrder::UpdateNext { .. })
    }

    pub(crate) fn unguard(&mut self, id: u64) {
        self.busy.remove(&id);
    }

    pub(crate) fn busy(&self) -> bool {
        !self.busy.is_empty()
    }

    pub(crate) fn busy_work(&self) -> Vec<String> {
        self.busy.values().cloned().collect()
    }

    /// Apply a mode event through the table. A refused move changes nothing and answers false.
    pub(crate) fn apply(&mut self, event: ModeEvent) -> bool {
        let Some(to) = self.mode.next(&event) else {
            return false;
        };
        self.mode = to;
        true
    }

    pub(crate) fn serving(&self) -> bool {
        matches!(self.mode, Mode::Serving { .. })
    }

    pub(crate) fn behind_since(&self) -> Option<DateTime<Utc>> {
        match self.mode {
            Mode::Serving { behind_since } | Mode::Draining { behind_since, .. } => behind_since,
            Mode::Exiting => None,
        }
    }

    /// Finish draining when the busy list is empty or the deadline has passed.
    pub(crate) fn finish_drain(&mut self, now: tokio::time::Instant) -> bool {
        let event = match self.mode {
            Mode::Draining { deadline, .. } if now >= deadline => ModeEvent::Deadline,
            Mode::Draining { .. } if self.busy.is_empty() => ModeEvent::BusyEmpty,
            _ => return false,
        };
        self.apply(event)
    }

    #[cfg(test)]
    fn mode(&self) -> &Mode {
        &self.mode
    }
}

/// How the busy label of a merge the host runs starts: the update knows a merge by it.
pub(crate) const MERGE_WORK: &str = "merge of ";

pub(crate) fn merge_work(repo: &str, pr: u64) -> String {
    format!("{MERGE_WORK}{repo}#{pr}")
}

/// The lock a host holds, beside the gate's own, while its due self-update goes first (#1468). It
/// frees itself when the host restarts or dies.
pub(crate) const UPDATE_LOCK: &str = "agent-fleet-merge-update.lock";

/// `checkout`'s `UPDATE_LOCK`.
pub(crate) async fn update_lock(checkout: &Path) -> anyhow::Result<PathBuf> {
    let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let common = crate::git::answer(checkout, &args)
        .await
        .map_err(|e| anyhow::anyhow!("git rev-parse in {}: {e}", checkout.display()))?;
    Ok(PathBuf::from(common).join(UPDATE_LOCK))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn serving() -> Mode {
        Mode::Serving { behind_since: None }
    }

    fn draining() -> Mode {
        Mode::Draining {
            behind_since: None,
            since: Utc::now(),
            deadline: tokio::time::Instant::now(),
            for_commit: "abc".into(),
        }
    }

    /// #1930: a drain that waits for other work lets a doorbell through, until too little of
    /// it is left.
    #[test]
    fn a_doorbell_passes_a_drain_that_waits_for_other_work() {
        let now = tokio::time::Instant::now();
        let drain = |run: &mut Run| {
            run.apply(ModeEvent::Replaced {
                at: Utc::now(),
                deadline: now + Duration::from_secs(600),
                for_commit: "abc".into(),
            })
        };
        let mut idle = Run::default();
        assert!(drain(&mut idle));
        assert_eq!(idle.guard_ring("doorbell".into(), now), None);
        let mut run = Run::default();
        assert!(run.guard("spawn".into()).is_some());
        assert!(drain(&mut run));
        assert_eq!(run.guard("spawn".into()), None);
        assert!(run.guard_ring("doorbell".into(), now).is_some());
        let late = now + Duration::from_secs(600) - RING_TAKES;
        assert_eq!(run.guard_ring("doorbell".into(), late), None);
    }

    #[test]
    fn every_mode_event_pair_is_the_written_table() {
        let at = Utc::now();
        let deadline = tokio::time::Instant::now();
        let states = [
            ("serving", serving()),
            ("draining", draining()),
            ("exiting", Mode::Exiting),
        ];
        let events = [
            ("ahead", ModeEvent::Ahead { at }),
            ("caught-up", ModeEvent::CaughtUp),
            (
                "replaced",
                ModeEvent::Replaced {
                    at,
                    deadline,
                    for_commit: "abc".into(),
                },
            ),
            ("busy-empty", ModeEvent::BusyEmpty),
            ("deadline", ModeEvent::Deadline),
        ];
        let legal = [
            ("serving", "ahead"),
            ("serving", "caught-up"),
            ("serving", "replaced"),
            ("draining", "busy-empty"),
            ("draining", "deadline"),
        ];
        for (sn, state) in &states {
            for (en, event) in &events {
                assert_eq!(
                    state.next(event).is_some(),
                    legal.contains(&(*sn, *en)),
                    "{sn} + {en}"
                );
            }
        }
    }

    #[test]
    fn every_order_event_pair_is_the_written_table() {
        let t = tokio::time::Instant::now();
        let late = t + HOLD_MAX;
        let states = [
            ("open", MergeOrder::Open),
            ("next", MergeOrder::UpdateNext { since: t }),
            ("gave-up", MergeOrder::GaveUp { since: t }),
        ];
        let events = [
            ("due", OrderEvent::Due { at: t }),
            ("due-late", OrderEvent::Due { at: late }),
            ("clear", OrderEvent::Clear),
            ("expire", OrderEvent::Expire { at: t }),
            ("expire-late", OrderEvent::Expire { at: late }),
        ];
        let legal = [
            ("open", "due"),
            ("open", "due-late"),
            ("next", "clear"),
            ("next", "expire-late"),
            ("gave-up", "due-late"),
            ("gave-up", "clear"),
        ];
        for (sn, state) in states {
            for (en, event) in events {
                assert_eq!(
                    state.next(event).is_some(),
                    legal.contains(&(sn, en)),
                    "{sn} + {en}"
                );
            }
        }
    }

    #[test]
    fn a_due_update_holds_new_merges_and_no_longer_than_its_bound() {
        let t = tokio::time::Instant::now();
        let mut run = Run::default();
        assert!(!run.holds_merges(t));
        assert!(run.order(OrderEvent::Due { at: t }));
        // Due again does not restart the clock.
        let almost = t + HOLD_MAX - Duration::from_secs(1);
        run.order(OrderEvent::Due { at: almost });
        assert!(run.holds_merges(almost));
        let late = t + HOLD_MAX;
        assert!(!run.holds_merges(late));
        assert!(
            !run.order(OrderEvent::Due { at: late }),
            "merges get a turn"
        );
        assert!(run.order(OrderEvent::Due {
            at: late + HOLD_MAX
        }));
    }

    #[test]
    fn the_first_ahead_keeps_the_first_seen_clock_and_draining_never_returns() {
        let first = Utc::now();
        let later = first + chrono::Duration::minutes(5);
        let mut run = Run::default();
        run.apply(ModeEvent::Ahead { at: first });
        run.apply(ModeEvent::Ahead { at: later });
        assert_eq!(run.behind_since(), Some(first));
        assert!(run.apply(ModeEvent::Replaced {
            at: later,
            deadline: tokio::time::Instant::now(),
            for_commit: "abc".into(),
        }));
        assert!(
            !run.apply(ModeEvent::CaughtUp),
            "draining cannot serve again"
        );
        assert_eq!(run.behind_since(), Some(first), "kept for host.health");
        assert!(matches!(run.mode(), Mode::Draining { .. }));
    }

    #[test]
    fn guards_are_registered_atomically_with_the_mode_and_close_the_drain() {
        let mut run = Run::default();
        let a = run.guard("a".into()).unwrap();
        assert!(run.busy());
        assert!(
            !run.finish_drain(tokio::time::Instant::now()),
            "not draining"
        );
        assert!(run.apply(ModeEvent::Replaced {
            at: Utc::now(),
            deadline: tokio::time::Instant::now() + Duration::from_secs(60),
            for_commit: "abc".into(),
        }));
        assert!(run.guard("late".into()).is_none());
        assert!(
            !run.finish_drain(tokio::time::Instant::now()),
            "a is in flight"
        );
        run.unguard(a);
        assert!(run.finish_drain(tokio::time::Instant::now()));
        assert_eq!(run.mode(), &Mode::Exiting);
    }
}
