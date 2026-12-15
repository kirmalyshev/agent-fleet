//! What one up agent's idle episode has already said to its lead (#642).
//!
//! `Ring`: `Quiet -> Idle | Held{n}`, back to `Quiet` when the agent works, changes state or
//! goes down (`Episode` itself is dropped with the incarnation). Asking to retire is not kept
//! here: it is the `Retire` of `retire_state`. `finished` is derived, not stored.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "ring", rename_all = "snake_case")]
pub enum Ring {
    #[default]
    Quiet,
    Idle {
        at: DateTime<Utc>,
    },
    /// The same `HELD` text rung `n` times in a row: the host backs off.
    Held {
        text: String,
        n: u32,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, Copy)]
pub enum RingEvent<'a> {
    HostIdle {
        at: DateTime<Utc>,
    },
    HostHeld {
        at: DateTime<Utc>,
        text: &'a str,
    },
    /// The agent works or changes state.
    Reset,
}

impl Ring {
    /// The transition table; `None`: not a legal move, nothing changes. Whether the host's ring
    /// is about this stretch of an up agent is the writer's guard (`State::apply`).
    pub fn next(&self, e: RingEvent) -> Option<Ring> {
        match (self, e) {
            (_, RingEvent::HostIdle { at }) => Some(Ring::Idle { at }),
            (Ring::Held { text: t, n, .. }, RingEvent::HostHeld { at, text }) if t == text => {
                Some(Ring::Held {
                    text: t.clone(),
                    n: n.saturating_add(1),
                    at,
                })
            }
            (_, RingEvent::HostHeld { at, text }) => Some(Ring::Held {
                text: text.into(),
                n: 1,
                at,
            }),
            (Ring::Idle { .. } | Ring::Held { .. }, RingEvent::Reset) => Some(Ring::Quiet),
            (Ring::Quiet, RingEvent::Reset) => None,
        }
    }

    /// When the host last rang, if the ring still stands.
    pub fn at(&self) -> Option<DateTime<Utc>> {
        match self {
            Ring::Quiet => None,
            Ring::Idle { at } | Ring::Held { at, .. } => Some(*at),
        }
    }
}

/// One incarnation of an agent: gone with `agent.down` or a new one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Episode {
    #[serde(default)]
    ring: Ring,
    /// Rung `IDLE` since it came up: a standing lead is asked once.
    #[serde(default)]
    pub asked_once: bool,
    /// When the host said it runs with no spawn record; said once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmanaged: Option<DateTime<Utc>>,
}

impl Episode {
    pub fn ring(&self) -> &Ring {
        &self.ring
    }

    /// The only writer of the ring. A standing lead (`lead`) already asked is not rung `IDLE`.
    pub fn apply(&mut self, e: RingEvent, lead: bool) -> bool {
        let idle = matches!(e, RingEvent::HostIdle { .. });
        if idle && lead && self.asked_once {
            return false;
        }
        let Some(next) = self.ring.next(e) else {
            return false;
        };
        self.ring = next;
        self.asked_once |= idle;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table() {
        let t: DateTime<Utc> = "2026-11-22T10:00:00Z".parse().unwrap();
        let held = |text: &str, n| Ring::Held {
            text: text.into(),
            n,
            at: t,
        };
        let states = [Ring::Quiet, Ring::Idle { at: t }, held("x", 2)];
        let events = [
            RingEvent::HostIdle { at: t },
            RingEvent::HostHeld { at: t, text: "x" },
            RingEvent::HostHeld { at: t, text: "y" },
            RingEvent::Reset,
        ];
        let got: Vec<Vec<Option<Ring>>> = states
            .iter()
            .map(|s| events.iter().map(|e| s.next(*e)).collect())
            .collect();
        let idle = Some(Ring::Idle { at: t });
        let quiet = Some(Ring::Quiet);
        assert_eq!(
            got,
            [
                [idle.clone(), Some(held("x", 1)), Some(held("y", 1)), None],
                [
                    idle.clone(),
                    Some(held("x", 1)),
                    Some(held("y", 1)),
                    quiet.clone()
                ],
                [idle, Some(held("x", 3)), Some(held("y", 1)), quiet],
            ]
        );
    }

    #[test]
    fn a_lead_is_rung_idle_once_per_incarnation() {
        let at = Utc::now();
        let mut e = Episode::default();
        assert!(e.apply(RingEvent::HostIdle { at }, true));
        assert!(e.apply(RingEvent::Reset, true));
        assert!(!e.apply(RingEvent::HostIdle { at }, true), "already asked");
        assert_eq!(*e.ring(), Ring::Quiet);
        assert!(e.apply(RingEvent::HostHeld { at, text: "w" }, true));
    }
}
