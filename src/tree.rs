//! A worktree's ownership as one explicit state (issue #505, the host's judgement).
//!
//! The host used to answer "is this tree dead?" from about a dozen facts, three ways. This
//! module is the one answer: a `Tree` value, one transition table (`next`), and refusal of every
//! move the table does not list. `next` is pure: no I/O, no clock. The caller passes the time in
//! the event.

use crate::state::State;
use chrono::{DateTime, Duration, Utc};
use std::collections::{BTreeMap, BTreeSet};

/// How long a tree must be dead before a retire may start on it. Matches `presence::DOWN_FOR`.
pub const DEAD_AFTER: Duration = Duration::hours(1);

#[derive(Debug, Clone, PartialEq)]
pub enum Tree {
    /// Nothing the fleet owns answers for it: never killed, and retired only through
    /// `Orphaned` — the records' own proof that its last worker went down (#903).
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
    /// `after` is how long the tree must have been dead: the caller's policy, at least
    /// `DEAD_AFTER` unless a successful retire of the owner is the proof (`reap_extras`), or
    /// the tree's own filesystem is under the disk floor (`sweep::FLOOR_DOWN`, #577).
    RetireStart {
        by: String,
        at: DateTime<Utc>,
        after: Duration,
    },
    /// The spawn's agent never came up within `DEAD_AFTER` of the answer: dead since `at`.
    BootTimeout {
        at: DateTime<Utc>,
    },
    /// No spawn or marker owns the tree, but the records prove its last worker went down
    /// at `at` — a `worktree.state` whose head a fleet PR ended on carries the
    /// `agentless_since` clock (#903).
    Orphaned {
        at: DateTime<Utc>,
    },
    RetireRefused {
        reason: String,
    },
    RetireDone {
        at: DateTime<Utc>,
    },
    // ponytail: no writer yet; the worktree.gone writer joins when it asks the table.
    #[allow(dead_code)]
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
        (T::Booting { .. }, E::BootTimeout { at }) => Some(T::Dead { since: *at }),
        // Only a tree nothing claims may take a record's clock: a spawn or an owner up or
        // down answers for it first.
        (T::Foreign, E::Orphaned { at }) => Some(T::Dead { since: *at }),
        (T::Dead { since }, E::RetireStart { by, at, after }) if *at - *since >= *after => {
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

/// The agents that own each tree on `host`, by its path: the one its marker names (`marks`, as
/// `(path, agent)`: a new-tree spawn names no path until it answers), then every spawn that names
/// it, in its request or in its answer. A failed answer that names a tree counts too: the undo
/// left it (#196). A path is one machine's: another host's spawns say nothing here (#638).
/// `real` gives a recorded path its one spelling; the paths in `marks` have it already.
///
/// Who asks a narrower question starts from the same `Spawn::trees` and names its condition:
/// `claims_on` and `came_alive` (a tree inside this one counts), `spawn_claims` (what the kill
/// scan may stand on), `spawned_trees` (what a sweep may remove), `handed_tree_problem` and
/// `State::hold_in_tree` (who else holds it).
pub fn owners(
    s: &State,
    host: &str,
    real: &dyn Fn(&str) -> String,
    marks: impl IntoIterator<Item = (String, String)>,
) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut add = |path: String, agent: &str| {
        let owners = out.entry(path).or_default();
        if !owners.iter().any(|a| a == agent) {
            owners.push(agent.to_string());
        }
    };
    for (path, agent) in marks {
        add(path, &agent);
    }
    for sp in s.spawns.values().filter(|sp| sp.request.host == host) {
        for w in sp.trees() {
            add(real(w), &sp.request.agent);
        }
    }
    out
}

/// The tree of the agents `owners` as of `now`, read from the hub's facts by folding them
/// through `next`: an agent up holds it, a spawn claims it, a down kills it. One owner up holds
/// the tree; with none up, one claiming or booting keeps it alive; an owner nothing remembers
/// (no spawn, no down) is unproven and makes it `Foreign`; otherwise it is `Dead` since the
/// latest owner's death. A claim nobody answered or a boot that never came up for
/// `DEAD_AFTER` counts as dead since its last activity. No owners:
/// `Foreign`.
pub fn tree_of(s: &State, owners: &[String], now: DateTime<Utc>) -> Tree {
    let each: Vec<Tree> = owners.iter().map(|o| owner_tree(s, o, now)).collect();
    let up: BTreeSet<String> = each
        .iter()
        .filter_map(|t| match t {
            Tree::Held { owners } => Some(owners.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect();
    if !up.is_empty() {
        return Tree::Held { owners: up };
    }
    if let Some(t) = each
        .iter()
        .find(|t| matches!(t, Tree::Claimed { .. } | Tree::Booting { .. }))
    {
        return t.clone();
    }
    let mut since = None;
    for t in &each {
        match t {
            Tree::Dead { since: d } => since = since.max(Some(*d)),
            _ => return Tree::Foreign,
        }
    }
    since.map_or(Tree::Foreign, |since| Tree::Dead { since })
}

/// Whether a retire may start on `tree` at `now` once it has been dead `after`: the table asked.
pub fn may_retire(tree: &Tree, now: DateTime<Utc>, after: Duration) -> bool {
    let start = Event::RetireStart {
        by: String::new(),
        at: now,
        after,
    };
    next(tree, &start).is_some()
}

fn owner_tree(s: &State, agent: &str, now: DateTime<Utc>) -> Tree {
    let me = || BTreeSet::from([agent.to_string()]);
    if s.agents.contains_key(agent) {
        return Tree::Held { owners: me() };
    }
    let spawn = crate::spawn::find_spawn_entry(s, agent);
    let gone = s.agents.away_since(agent);
    let fold = |t: Tree, e: Event| next(&t, &e).unwrap_or(Tree::Foreign);
    let Some((id, sp)) = spawn else {
        // Down with no spawn record: it was up.
        return gone.map_or(Tree::Foreign, |at| {
            fold(
                Tree::Held { owners: me() },
                Event::AgentDown {
                    agent: agent.into(),
                    at,
                },
            )
        });
    };
    let mut t = fold(Tree::Foreign, Event::SpawnRequested { spawn: id.clone() });
    if let Some(r) = sp.result() {
        let at = sp.answered().unwrap_or(sp.since);
        t = fold(
            t,
            Event::SpawnResult {
                spawn: id.clone(),
                ok: r.ok,
                at,
            },
        );
    }
    if let Some(g) = gone.filter(|g| *g >= sp.since) {
        // It was up, then went down; a down recorded before the answer counts from the answer.
        let at = g.max(sp.answered().unwrap_or(sp.since));
        let down = Event::AgentDown {
            agent: agent.into(),
            at,
        };
        return fold(Tree::Held { owners: me() }, down);
    }
    // No down since the spawn: an unanswered claim or a boot that never came up goes stale,
    // counted from its last activity — the request, a `spawn.started`, or the answer (#536).
    let last = [Some(sp.since), sp.start().map(|st| st.at), sp.answered()]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(sp.since);
    if now - last >= DEAD_AFTER {
        t = match t {
            Tree::Claimed { spawn } => fold(
                Tree::Claimed {
                    spawn: spawn.clone(),
                },
                Event::SpawnResult {
                    spawn,
                    ok: false,
                    at: last,
                },
            ),
            Tree::Booting { .. } => fold(t, Event::BootTimeout { at: last }),
            t => t,
        };
    }
    t
}

/// `derived` (what `tree_of` read), unless the log says a retire owns the tree: then
/// `Retiring`, so the table refuses a second retire and a late spawn result (#505).
pub fn owned(s: &State, host: &str, path: &str, derived: Tree) -> Tree {
    match s.retiring.get(&crate::state::worktree_key(host, path)) {
        Some(r) => Tree::Retiring {
            by: r.by.clone(),
            since: r.at,
            started: r.at,
        },
        None => derived,
    }
}

/// How a retire ends: the table's answer, or why it refuses it. A refusal means the retire is
/// not treated as ended and the tree stays.
pub fn end(retiring: &Tree, ended: &Event) -> Result<Tree, String> {
    next(retiring, ended).ok_or_else(|| format!("{ended:?} is not a legal end from {retiring:?}"))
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
            after: DEAD_AFTER,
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
            Event::BootTimeout { at: at(1) },
            Event::Orphaned { at: at(1) },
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
            ("foreign", "orphaned", "dead"),
            ("claimed", "spawn-result-ok", "booting"),
            ("claimed", "spawn-result-failed", "dead"),
            ("claimed", "missing", "gone"),
            ("booting", "agent-up", "held"),
            ("booting", "boot-timeout", "dead"),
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

    fn spawn_of(
        agent: &str,
        since: DateTime<Utc>,
        answered: Option<(bool, DateTime<Utc>)>,
    ) -> crate::state::Spawn {
        crate::state::Spawn::requested(
            crate::event::SpawnRequested {
                name: "x".into(),
                agent: agent.into(),
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: None,
                branch: "b".into(),
                profile: "p".into(),
                brief: "b".into(),
                level: None,
                lead: None,
                worktree: None,
                in_place: false,
                replaces: None,
                handoff: None,
                takes_name: None,
                expect: None,
                mcp: Vec::new(),
                why: String::new(),
            },
            "agent:h/s/q".into(),
            "p".into(),
            since,
        )
        .with_answer_for_test(
            answered.map(|(ok, _)| crate::event::SpawnResult {
                branch: None,
                agent: agent.into(),
                ok,
                pane: None,
                worktree: None,
                error: None,
            }),
            answered.map(|(_, t)| t),
        )
    }

    fn of(s: &crate::state::State, owners: &[&str], now: i64) -> Tree {
        let owners: Vec<String> = owners.iter().map(|o| o.to_string()).collect();
        tree_of(s, &owners, at(now))
    }

    #[test]
    fn tree_of_reads_the_facts_as_the_table_would_fold_them() {
        let mut s = crate::state::State::default();
        // Nothing remembers it: unproven, so not dead.
        assert_eq!(of(&s, &["a"], 10), Tree::Foreign);
        // A fresh claim is claimed; an hour on with no answer, its claim is dead since the request.
        s.spawns.insert("e1".into(), spawn_of("a", at(8), None));
        assert_eq!(of(&s, &["a"], 8), claimed("e1"));
        assert_eq!(of(&s, &["a"], 9), dead(8));
        // Answered ok, not up: booting, then dead since the answer once it timed out.
        s.spawns
            .insert("e1".into(), spawn_of("a", at(0), Some((true, at(1)))));
        assert_eq!(of(&s, &["a"], 1), Tree::Booting { spawn: "e1".into() });
        assert_eq!(of(&s, &["a"], 5), dead(1));
        // A failed spawn is dead since it was answered.
        s.spawns
            .insert("e1".into(), spawn_of("a", at(0), Some((false, at(2)))));
        assert_eq!(of(&s, &["a"], 3), dead(2));
        // Down after the spawn: dead since the down. A later respawn is claimed again.
        s.agents.insert_away("a".into(), at(4));
        assert_eq!(of(&s, &["a"], 6), dead(4));
        s.spawns.insert("e2".into(), spawn_of("a", at(5), None));
        assert_eq!(of(&s, &["a"], 5), claimed("e2"));
    }

    /// #536: a `spawn.started` is the claim's last activity — the dead clock runs from it, not
    /// from the request, so a spawn still executing past the request's hour is never dead.
    #[test]
    fn a_started_claim_is_dead_since_its_start_not_its_request() {
        let mut s = crate::state::State::default();
        let started = at(0) + Duration::minutes(50);
        s.spawns.insert("e1".into(), spawn_of("a", at(0), None));
        s.spawns
            .get_mut("e1")
            .unwrap()
            .set_start_for_test("r", started);
        // Past the request's `DEAD_AFTER`, not the start's: still claimed.
        assert_eq!(of(&s, &["a"], 1), claimed("e1"));
        assert_eq!(
            of(&s, &["a"], 2),
            Tree::Dead { since: started },
            "dead an hour after the start"
        );
    }

    #[test]
    fn tree_of_many_owners_is_held_by_any_one_up_and_dead_only_when_all_are() {
        let mut s = crate::state::State::default();
        s.agents.insert_away("a".into(), at(1));
        s.agents.insert_away("b".into(), at(3));
        assert_eq!(of(&s, &["a", "b"], 6), dead(3), "the shortest stretch");
        assert_eq!(
            of(&s, &["a", "c"], 6),
            Tree::Foreign,
            "one unproven keeps it"
        );
        s.agents.insert(
            "b".into(),
            crate::state::Agent {
                bg_job: false,
                host: "h".into(),
                kind: None,
                pane: None,
                state: crate::event::AgentState::Working,
                since: at(4),
                worked: None,
                finished: None,
                session: String::new(),
                life: String::new(),
                usage: None,
            },
        );
        assert_eq!(of(&s, &["a", "b"], 6), held(&["b"]));
    }

    #[test]
    fn a_retire_needs_the_callers_after_and_a_boot_that_never_came_up_times_out() {
        let early = |after| Event::RetireStart {
            by: "r".into(),
            at: at(1),
            after,
        };
        assert!(next(&dead(0), &early(DEAD_AFTER)).is_some());
        assert!(next(&dead(0), &early(Duration::hours(6))).is_none());
        assert!(next(&dead(1), &early(Duration::zero())).is_some());
        assert_eq!(
            next(
                &Tree::Booting { spawn: "s".into() },
                &Event::BootTimeout { at: at(3) }
            ),
            Some(dead(3))
        );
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
            Event::BootTimeout { .. } => "boot-timeout",
            Event::Orphaned { .. } => "orphaned",
        }
    }

    #[test]
    fn a_retire_ends_through_the_table_and_a_refused_end_changes_nothing() {
        let retiring = Tree::Retiring {
            by: "h".into(),
            since: at(0),
            started: at(2),
        };
        assert_eq!(
            end(&retiring, &Event::RetireDone { at: at(3) }),
            Ok(Tree::Retired { at: at(3) })
        );
        assert_eq!(
            end(&retiring, &Event::RetireRefused { reason: "x".into() }),
            Ok(dead(0))
        );
        // Not retiring: no end is legal.
        for t in [
            dead(0),
            held(&["a"]),
            Tree::Foreign,
            Tree::Retired { at: at(1) },
        ] {
            let r = end(&t, &Event::RetireDone { at: at(3) });
            assert!(r.is_err(), "{t:?} -> {r:?}");
        }
    }

    #[test]
    fn a_tree_the_log_says_is_retiring_is_retiring_whatever_was_derived() {
        let mut s = State::default();
        assert_eq!(owned(&s, "h", "/w", dead(0)), dead(0));
        s.retiring.insert(
            "h:/w".into(),
            crate::state::RetiringTree {
                by: "h".into(),
                at: at(2),
                agent: None,
            },
        );
        let t = owned(&s, "h", "/w", dead(0));
        assert!(matches!(t, Tree::Retiring { .. }), "{t:?}");
        assert!(
            next(&t, &retire_start("h", 5)).is_none(),
            "no second retire"
        );
        assert_eq!(owned(&s, "h", "/other", dead(0)), dead(0));
    }

    /// A spawn of agent `a` on `host`, asked into `asked` and answered `(ok, tree)`.
    fn spawn(a: &str, host: &str, asked: Option<&str>, answer: Option<(bool, &str)>) -> State {
        use crate::event::{Actor, ActorKind, Envelope, Known, SpawnRequested, SpawnResult};
        let agent = format!("agent:{host}/s/{a}");
        let by_host = |k: Known| {
            let id = format!("host:{host}");
            let kind = ActorKind::Host;
            Envelope::new(Actor { kind, id }, "p", k)
        };
        let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": a, "agent": agent, "host": host, "session": "s", "repo": "o/r",
            "branch": a, "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        req.worktree = asked.map(Into::into);
        let req = by_host(Known::SpawnRequested(Box::new(req)));
        let mut events = vec![req.clone().into_event()];
        if let Some((ok, tree)) = answer {
            let result = SpawnResult {
                branch: None,
                agent,
                ok,
                pane: None,
                worktree: Some(tree.into()),
                error: None,
            };
            events.push(by_host(Known::SpawnResult(result)).re(&req.id).into_event());
        }
        State::fold(&events)
    }

    #[test]
    fn a_trees_owners_are_its_marker_and_every_spawn_here_that_names_it() {
        // `/link` is another spelling of `/w/a`.
        let real = |p: &str| p.replace("/link", "/w/a");
        let of = |s: &State, mark: Option<&str>| {
            let marks = mark.map(|a| ("/w/a".to_string(), a.to_string()));
            owners(s, "h", &real, marks)
                .remove("/w/a")
                .unwrap_or_default()
        };
        let a = "agent:h/s/a";
        for (what, s, mark, want) in [
            ("nobody", State::default(), None, vec![]),
            ("asked", spawn("a", "h", Some("/w/a"), None), None, vec![a]),
            (
                "a link",
                spawn("a", "h", Some("/link"), None),
                None,
                vec![a],
            ),
            (
                "ok",
                spawn("a", "h", None, Some((true, "/w/a"))),
                None,
                vec![a],
            ),
            (
                "failed",
                spawn("a", "h", None, Some((false, "/w/a"))),
                None,
                vec![a],
            ),
            (
                "elsewhere",
                spawn("a", "h", Some("/w/b"), None),
                None,
                vec![],
            ),
            (
                "another host",
                spawn("a", "g", Some("/w/a"), None),
                None,
                vec![],
            ),
            ("in flight", spawn("a", "h", None, None), None, vec![]),
            (
                "in flight, marked",
                spawn("a", "h", None, None),
                Some(a),
                vec![a],
            ),
            (
                "both once",
                spawn("a", "h", Some("/w/a"), None),
                Some(a),
                vec![a],
            ),
            (
                "an unknown mark",
                State::default(),
                Some("agent:h/s/z"),
                vec!["agent:h/s/z"],
            ),
            (
                "a mark beside a spawn",
                spawn("a", "h", Some("/w/a"), None),
                Some("agent:h/s/z"),
                vec!["agent:h/s/z", a],
            ),
        ] {
            assert_eq!(of(&s, mark), want, "{what}");
        }
    }
}

/// #1541 slice 2, removed in the next commit: states of one, two and three spawns over every
/// path, answer and life, for the tests that run each old copy beside the shared rule.
#[cfg(test)]
pub(crate) mod grid {
    use crate::event::{SpawnRequested, SpawnResult};
    use crate::state::{Spawn, State};
    use chrono::{DateTime, Duration, Utc};

    pub const T: &str = "/w/a";
    pub fn t0() -> DateTime<Utc> {
        "2026-01-01T00:00:00Z".parse().unwrap()
    }

    /// Every spawn of `agent`: where it was asked, what came back, and its kind.
    fn spawns(agent: &str, mins: i64) -> Vec<Spawn> {
        let paths = [None, Some(T), Some("/w/a/sub"), Some("/w/b")];
        let mut out = vec![];
        for host in ["h", "g"] {
            for asked in paths {
                for kind in ["plain", "in_place", "adopted", "reviewer"] {
                    let mut answers = vec![None];
                    for ok in [true, false] {
                        answers.extend(paths.map(|p| Some((ok, p))));
                    }
                    for answer in answers {
                        let why = if kind == "reviewer" {
                            "agent:h/s/a READY o/r#1 at 0123456789012345678901234567890123456789; profile p has review = x"
                        } else {
                            "t"
                        };
                        let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
                            "name": crate::agent_id::short(agent), "agent": agent, "host": host,
                            "session": "s", "repo": "o/r", "branch": "b", "profile": "p",
                            "brief": "x", "why": why
                        }))
                        .unwrap();
                        req.worktree = asked.map(Into::into);
                        req.in_place = kind == "in_place";
                        let since = t0() + Duration::minutes(mins);
                        let mut sp = Spawn::requested(req, "host:h".into(), "p".into(), since);
                        sp.adopted = kind == "adopted";
                        if let Some((ok, w)) = answer {
                            let result = SpawnResult {
                                branch: None,
                                agent: agent.into(),
                                ok,
                                pane: None,
                                worktree: w.map(Into::into),
                                error: None,
                            };
                            let at = since + Duration::minutes(1);
                            sp = sp.with_answer_for_test(Some(result), Some(at));
                        }
                        out.push(sp);
                    }
                }
            }
        }
        out
    }

    /// Calls `f` with every state: `a`'s spawn made or was given `/w/a`, `b`'s is any, before or
    /// after it; each agent up or not. `/w/a` is scanned, clean.
    pub fn each(mut f: impl FnMut(&State)) -> usize {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let up = |id: &str| {
            let v = serde_json::json!({ "agent": id, "host": "h", "state": "idle" });
            let up = crate::event::Known::AgentUp(serde_json::from_value(v).unwrap());
            let by = crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            };
            let mut e = crate::event::Envelope::new(by, "p", up);
            e.ts = t0();
            e.into_event()
        };
        let scan = serde_json::json!({
            "since": t0(), "state": {
                "host": "h", "repo": "/r", "path": T, "branch": "b", "head": "x",
                "dirty": 0, "unpushed": 0, "files": [],
                "last_commit": t0()
            }
        });
        let bases: Vec<State> = [vec![], vec![up(a)], vec![up(b)], vec![up(a), up(b)]]
            .iter()
            .map(|ev| {
                let mut s = State::fold(ev);
                let mut v = serde_json::to_value(&s).unwrap();
                v["worktrees"][format!("h:{T}")] = scan.clone();
                s = serde_json::from_value(v).unwrap();
                s
            })
            .collect();
        let mut n = 0;
        for first in spawns(a, 0)
            .iter()
            .filter(|s| s.request.host == "h" && !s.adopted)
        {
            for second in spawns(b, 5).into_iter().chain(spawns(b, -5)) {
                for base in &bases {
                    let mut s = base.clone();
                    s.spawns.insert("1".into(), first.clone());
                    s.spawns.insert("2".into(), second.clone());
                    f(&s);
                    n += 1;
                }
            }
        }
        n
    }
}
