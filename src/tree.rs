//! A worktree's ownership as one explicit state (issue #505, the host's judgement).
//!
//! The host used to answer "is this tree dead?" from about a dozen facts, three ways. This
//! module is the one answer: a `Tree` value, one transition table (`next`), and refusal of every
//! move the table does not list. `next` is pure: no I/O, no clock. The caller passes the time in
//! the event.

// Not wired into the host yet (see the PR): the callers still derive ownership their old way.
#![allow(dead_code)]

use chrono::{DateTime, Duration, Utc};
use std::collections::BTreeSet;

/// How long a tree must be dead before a retire may start on it. Matches `sweep::DOWN_FOR`.
pub const DEAD_AFTER: Duration = Duration::hours(1);

#[derive(Debug, Clone, PartialEq)]
pub enum Tree {
    /// Not made by the fleet: never killed, never retired.
    Foreign,
    /// A spawn asked for this tree; its result is not in yet.
    Claimed {
        spawn: String,
    },
    /// The spawn succeeded; its agent is not up yet.
    Booting {
        spawn: String,
    },
    /// At least one agent is up in it.
    Held {
        owners: BTreeSet<String>,
    },
    /// Every owner is down (or the spawn failed) since `since`.
    Dead {
        since: DateTime<Utc>,
    },
    /// A retire owns the tree. `since` is kept so a refusal returns to `Dead`.
    Retiring {
        by: String,
        since: DateTime<Utc>,
        started: DateTime<Utc>,
    },
    Retired {
        at: DateTime<Utc>,
    },
    /// Recorded but not on disk.
    Gone {
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    SpawnRequested {
        spawn: String,
    },
    SpawnResult {
        spawn: String,
        ok: bool,
        at: DateTime<Utc>,
    },
    AgentUp {
        agent: String,
    },
    AgentDown {
        agent: String,
        at: DateTime<Utc>,
    },
    RetireStart {
        by: String,
        at: DateTime<Utc>,
    },
    RetireRefused {
        reason: String,
    },
    RetireDone {
        at: DateTime<Utc>,
    },
    Missing {
        at: DateTime<Utc>,
    },
}

/// The transition table. A pair it does not list is refused (`None`) and the state stays.
pub fn next(state: &Tree, event: &Event) -> Option<Tree> {
    use Event as E;
    use Tree as T;
    match (state, event) {
        (
            T::Foreign | T::Dead { .. } | T::Retired { .. } | T::Gone { .. },
            E::SpawnRequested { spawn },
        ) => Some(T::Claimed {
            spawn: spawn.clone(),
        }),
        // A result for any spawn but the claiming one is a late event: refused.
        (
            T::Claimed { spawn: now },
            E::SpawnResult {
                spawn, ok: true, ..
            },
        ) if spawn == now => Some(T::Booting {
            spawn: spawn.clone(),
        }),
        (
            T::Claimed { spawn: now },
            E::SpawnResult {
                spawn,
                ok: false,
                at,
            },
        ) if spawn == now => Some(T::Dead { since: *at }),
        (T::Booting { .. }, E::AgentUp { agent }) => Some(T::Held {
            owners: BTreeSet::from([agent.clone()]),
        }),
        (T::Dead { .. }, E::AgentUp { agent }) => Some(T::Held {
            owners: BTreeSet::from([agent.clone()]),
        }),
        (T::Held { owners }, E::AgentUp { agent }) => {
            let mut owners = owners.clone();
            owners.insert(agent.clone());
            Some(T::Held { owners })
        }
        (T::Held { owners }, E::AgentDown { agent, at }) if owners.contains(agent) => {
            let mut owners = owners.clone();
            owners.remove(agent);
            if owners.is_empty() {
                Some(T::Dead { since: *at })
            } else {
                Some(T::Held { owners })
            }
        }
        (T::Dead { since }, E::RetireStart { by, at }) if *at - *since >= DEAD_AFTER => {
            Some(T::Retiring {
                by: by.clone(),
                since: *since,
                started: *at,
            })
        }
        (T::Retiring { since, .. }, E::RetireRefused { .. }) => Some(T::Dead { since: *since }),
        (T::Retiring { .. }, E::RetireDone { at }) => Some(T::Retired { at: *at }),
        // Missing from disk is news for any tree except one a retire is removing or one already gone.
        (s, E::Missing { at }) if !matches!(s, T::Retiring { .. } | T::Gone { .. }) => {
            Some(T::Gone { at: *at })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn at(hours: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 14, 0, 0, 0).unwrap() + Duration::hours(hours)
    }

    fn claimed(spawn: &str) -> Tree {
        Tree::Claimed {
            spawn: spawn.into(),
        }
    }

    fn held(agents: &[&str]) -> Tree {
        Tree::Held {
            owners: agents.iter().map(|a| a.to_string()).collect(),
        }
    }

    fn dead(since: i64) -> Tree {
        Tree::Dead { since: at(since) }
    }

    fn retire_start(by: &str, when: i64) -> Event {
        Event::RetireStart {
            by: by.into(),
            at: at(when),
        }
    }

    fn spawn_result(spawn: &str, ok: bool, when: i64) -> Event {
        Event::SpawnResult {
            spawn: spawn.into(),
            ok,
            at: at(when),
        }
    }

    /// One value of every state.
    fn all_states() -> Vec<Tree> {
        vec![
            Tree::Foreign,
            claimed("s1"),
            Tree::Booting { spawn: "s1".into() },
            held(&["a"]),
            dead(0),
            Tree::Retiring {
                by: "r".into(),
                since: at(0),
                started: at(2),
            },
            Tree::Retired { at: at(2) },
            Tree::Gone { at: at(2) },
        ]
    }

    #[test]
    fn a_spawn_claims_its_tree_then_an_agent_holds_it() {
        let t = next(
            &Tree::Foreign,
            &Event::SpawnRequested { spawn: "s1".into() },
        )
        .unwrap();
        let t = next(&t, &spawn_result("s1", true, 0)).unwrap();
        assert_eq!(t, Tree::Booting { spawn: "s1".into() });
        let t = next(&t, &Event::AgentUp { agent: "a".into() }).unwrap();
        assert_eq!(t, held(&["a"]));
    }

    #[test]
    fn a_failed_spawn_is_dead_from_when_it_was_answered() {
        assert_eq!(
            next(&claimed("s1"), &spawn_result("s1", false, 5)),
            Some(dead(5))
        );
    }

    #[test]
    fn the_last_owner_down_makes_the_tree_dead_and_an_earlier_one_does_not() {
        let t = next(
            &held(&["a", "b"]),
            &Event::AgentDown {
                agent: "a".into(),
                at: at(3),
            },
        )
        .unwrap();
        assert_eq!(t, held(&["b"]));
        assert_eq!(
            next(
                &t,
                &Event::AgentDown {
                    agent: "b".into(),
                    at: at(4)
                }
            ),
            Some(dead(4))
        );
    }

    #[test]
    fn a_dead_tree_is_retired_only_after_it_has_been_dead_long_enough() {
        assert!(next(&dead(0), &retire_start("r", 0)).is_none());
        let t = next(&dead(0), &retire_start("r", 2)).unwrap();
        assert_eq!(
            t,
            Tree::Retiring {
                by: "r".into(),
                since: at(0),
                started: at(2)
            }
        );
        // A refused retire goes back to dead, keeping the dead time.
        assert_eq!(
            next(
                &t,
                &Event::RetireRefused {
                    reason: "dirty".into()
                }
            ),
            Some(dead(0))
        );
        assert_eq!(
            next(&t, &Event::RetireDone { at: at(3) }),
            Some(Tree::Retired { at: at(3) })
        );
    }

    #[test]
    fn a_retire_never_starts_on_a_tree_that_is_not_dead() {
        for t in [
            claimed("s1"),
            Tree::Booting { spawn: "s1".into() },
            held(&["a"]),
        ] {
            assert!(next(&t, &retire_start("r", 9)).is_none(), "{t:?}");
        }
    }

    #[test]
    fn a_second_retire_is_refused_while_one_owns_the_tree() {
        let t = next(&dead(0), &retire_start("r1", 2)).unwrap();
        assert!(next(&t, &retire_start("r2", 3)).is_none());
    }

    #[test]
    fn a_late_spawn_result_of_an_older_spawn_is_refused() {
        let late = spawn_result("s1", true, 1);
        assert!(next(&claimed("s2"), &late).is_none());
        assert!(next(&Tree::Booting { spawn: "s2".into() }, &late).is_none());
    }

    #[test]
    fn a_spawn_result_is_refused_while_a_retire_owns_the_tree() {
        // The race in #505: a second writer answering the spawn must not change a tree being
        // retired.
        let t = Tree::Retiring {
            by: "r".into(),
            since: at(0),
            started: at(2),
        };
        assert!(next(&t, &spawn_result("s1", true, 3)).is_none());
    }

    #[test]
    fn a_gone_tree_is_not_revived_by_a_late_state_but_by_a_new_spawn() {
        let gone = Tree::Gone { at: at(2) };
        assert!(next(&gone, &Event::AgentUp { agent: "a".into() }).is_none());
        assert!(
            next(
                &gone,
                &Event::AgentDown {
                    agent: "a".into(),
                    at: at(3)
                }
            )
            .is_none()
        );
        assert_eq!(
            next(&gone, &Event::SpawnRequested { spawn: "s9".into() }),
            Some(claimed("s9"))
        );
    }

    #[test]
    fn a_tree_missing_from_disk_is_gone_unless_a_retire_is_removing_it() {
        for t in all_states() {
            let missing = next(&t, &Event::Missing { at: at(7) });
            match &t {
                Tree::Retiring { .. } | Tree::Gone { .. } => assert!(missing.is_none(), "{t:?}"),
                _ => assert_eq!(missing, Some(Tree::Gone { at: at(7) }), "{t:?}"),
            }
        }
    }

    /// Every state against every event: the moves the table makes are exactly the list below.
    /// Adding a move by accident fails here.
    #[test]
    fn only_the_listed_moves_are_allowed() {
        let events = [
            Event::SpawnRequested { spawn: "s1".into() },
            spawn_result("s1", true, 1),
            spawn_result("s1", false, 1),
            Event::AgentUp { agent: "a".into() },
            Event::AgentDown {
                agent: "a".into(),
                at: at(1),
            },
            retire_start("r", 2),
            Event::RetireRefused {
                reason: "dirty".into(),
            },
            Event::RetireDone { at: at(1) },
            Event::Missing { at: at(1) },
        ];
        let mut moved: Vec<(&str, &str, &str)> = Vec::new();
        for t in all_states() {
            for e in &events {
                if let Some(n) = next(&t, e) {
                    moved.push((label(&t), event_label(e), label(&n)));
                }
            }
        }
        let mut expected = vec![
            ("foreign", "spawn-requested", "claimed"),
            ("foreign", "missing", "gone"),
            ("claimed", "spawn-result-ok", "booting"),
            ("claimed", "spawn-result-failed", "dead"),
            ("claimed", "missing", "gone"),
            ("booting", "agent-up", "held"),
            ("booting", "missing", "gone"),
            ("held", "agent-up", "held"),
            ("held", "agent-down", "dead"),
            ("held", "missing", "gone"),
            ("dead", "spawn-requested", "claimed"),
            ("dead", "agent-up", "held"),
            ("dead", "retire-start", "retiring"),
            ("dead", "missing", "gone"),
            ("retiring", "retire-refused", "dead"),
            ("retiring", "retire-done", "retired"),
            ("retired", "spawn-requested", "claimed"),
            ("retired", "missing", "gone"),
            ("gone", "spawn-requested", "claimed"),
        ];
        moved.sort();
        expected.sort();
        assert_eq!(moved, expected);
    }

    fn label(t: &Tree) -> &'static str {
        match t {
            Tree::Foreign => "foreign",
            Tree::Claimed { .. } => "claimed",
            Tree::Booting { .. } => "booting",
            Tree::Held { .. } => "held",
            Tree::Dead { .. } => "dead",
            Tree::Retiring { .. } => "retiring",
            Tree::Retired { .. } => "retired",
            Tree::Gone { .. } => "gone",
        }
    }

    fn event_label(e: &Event) -> &'static str {
        match e {
            Event::SpawnRequested { .. } => "spawn-requested",
            Event::SpawnResult { ok: true, .. } => "spawn-result-ok",
            Event::SpawnResult { ok: false, .. } => "spawn-result-failed",
            Event::AgentUp { .. } => "agent-up",
            Event::AgentDown { .. } => "agent-down",
            Event::RetireStart { .. } => "retire-start",
            Event::RetireRefused { .. } => "retire-refused",
            Event::RetireDone { .. } => "retire-done",
            Event::Missing { .. } => "missing",
        }
    }
}
