//! Gates: a release gate run as one state, `gate.started` to `gate.finished` (#1167).

use super::*;
use crate::event::{GateVerdict, LaneResult};

/// How many gate runs the state remembers; the oldest run goes first (the key is a ULID).
pub const MAX_GATES: usize = 64;

/// One lane of a run: how it ended and how long it took.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Lane {
    pub result: LaneResult,
    pub secs: u64,
}

/// A gate run, keyed in `State.gates` by its `gate.started` event id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GateRun {
    /// Started; lanes report as they end.
    Running {
        gate: String,
        project: String,
        by: String,
        since: DateTime<Utc>,
        lanes: BTreeMap<String, Lane>,
    },
    /// Ended with a verdict at a commit; final, takes no more lanes.
    Finished {
        gate: String,
        project: String,
        by: String,
        since: DateTime<Utc>,
        lanes: BTreeMap<String, Lane>,
        sha: String,
        verdict: GateVerdict,
        at: DateTime<Utc>,
    },
}

/// What may move a run.
pub enum GateMove<'a> {
    Lane {
        name: &'a str,
        lane: Lane,
    },
    Finish {
        sha: &'a str,
        verdict: GateVerdict,
        at: DateTime<Utc>,
    },
}

impl GateRun {
    /// The transition table: a running run takes lanes (a name again replaces its lane) and
    /// finishes; a finished one moves no more. `None`: refused.
    pub fn next(&self, m: GateMove) -> Option<GateRun> {
        let Self::Running {
            gate,
            project,
            by,
            since,
            lanes,
        } = self
        else {
            return None;
        };
        let (gate, project, by, since, mut lanes) = (
            gate.clone(),
            project.clone(),
            by.clone(),
            *since,
            lanes.clone(),
        );
        Some(match m {
            GateMove::Lane { name, lane } => {
                lanes.insert(name.to_string(), lane);
                Self::Running {
                    gate,
                    project,
                    by,
                    since,
                    lanes,
                }
            }
            GateMove::Finish { sha, verdict, at } => Self::Finished {
                gate,
                project,
                by,
                since,
                lanes,
                sha: sha.to_string(),
                verdict,
                at,
            },
        })
    }
}

impl State {
    /// The fold of `gate.started`, `gate.lane` and `gate.finished`. A lane or a finish folds
    /// only into a run of its own project that the same actor started: `re` names it.
    pub(super) fn fold_gates(&mut self, e: &Event, k: &Known) {
        #[cfg(test)]
        let _p = crate::state::prof::Span::new("fold_gates");
        match k {
            Known::GateStarted(d) => {
                self.gates.insert(
                    e.id.clone(),
                    GateRun::Running {
                        gate: d.gate.clone(),
                        project: e.project.clone(),
                        by: e.actor.id.clone(),
                        since: e.ts,
                        lanes: BTreeMap::new(),
                    },
                );
                while self.gates.len() > MAX_GATES {
                    self.gates.pop_first();
                }
            }
            Known::GateLane(d) => self.move_gate(
                e,
                GateMove::Lane {
                    name: &d.name,
                    lane: Lane {
                        result: d.result,
                        secs: d.secs,
                    },
                },
            ),
            Known::GateFinished(d) => self.move_gate(
                e,
                GateMove::Finish {
                    sha: &d.sha,
                    verdict: d.verdict,
                    at: e.ts,
                },
            ),
            _ => {}
        }
    }

    fn move_gate(&mut self, e: &Event, m: GateMove) {
        let Some(re) = &e.re else { return };
        let Some(run) = self.gates.get_mut(re) else {
            return;
        };
        let (GateRun::Running { project, by, .. } | GateRun::Finished { project, by, .. }) = &*run;
        if *project != e.project || *by != e.actor.id {
            return;
        }
        if let Some(next) = run.next(m) {
            *run = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::tests::ev;

    fn started(s: &mut State) -> String {
        let e = ev(
            ActorKind::Agent,
            Known::GateStarted(GateStarted {
                gate: "release".into(),
            }),
        )
        .into_event();
        s.apply(&e);
        e.id
    }

    fn lane(re: &str, name: &str, result: LaneResult, secs: u64) -> Event {
        ev(
            ActorKind::Agent,
            Known::GateLane(GateLane {
                name: name.into(),
                result,
                secs,
            }),
        )
        .re(re)
        .into_event()
    }

    fn finish(re: &str, verdict: GateVerdict) -> Event {
        ev(
            ActorKind::Agent,
            Known::GateFinished(GateFinished {
                sha: "abc1234".into(),
                verdict,
            }),
        )
        .re(re)
        .into_event()
    }

    #[test]
    fn a_run_collects_lanes_then_finishes_and_a_late_event_changes_nothing() {
        let mut s = State::default();
        let id = started(&mut s);
        s.apply(&lane(&id, "unit", LaneResult::Green, 5));
        s.apply(&lane(&id, "ui", LaneResult::Red, 9));
        s.apply(&lane(&id, "ui", LaneResult::Waived, 1));
        let GateRun::Running { lanes, .. } = &s.gates[&id] else {
            panic!("still running")
        };
        assert_eq!(lanes.len(), 2);
        assert_eq!(lanes["ui"].result, LaneResult::Waived);
        s.apply(&finish(&id, GateVerdict::Red));
        let done = s.gates[&id].clone();
        assert!(matches!(
            &done,
            GateRun::Finished { verdict: GateVerdict::Red, sha, lanes, .. }
                if sha == "abc1234" && lanes.len() == 2
        ));
        s.apply(&lane(&id, "late", LaneResult::Green, 1));
        s.apply(&finish(&id, GateVerdict::Green));
        assert_eq!(s.gates[&id], done);
    }

    #[test]
    fn a_lane_for_an_unknown_run_or_from_another_actor_folds_nothing() {
        let mut s = State::default();
        let id = started(&mut s);
        s.apply(&lane("01NOSUCH", "unit", LaneResult::Green, 1));
        let mut other = lane(&id, "unit", LaneResult::Green, 1);
        other.actor.id = "agent:h/s/other".into();
        s.apply(&other);
        let mut elsewhere = finish(&id, GateVerdict::Green);
        elsewhere.project = "other".into();
        s.apply(&elsewhere);
        assert_eq!(s.gates.len(), 1);
        assert!(matches!(&s.gates[&id], GateRun::Running { lanes, .. } if lanes.is_empty()));
    }

    #[test]
    fn the_state_keeps_the_newest_runs_and_an_old_state_loads() {
        let mut s = State::default();
        let mut first = String::new();
        for i in 0..=MAX_GATES {
            let id = started(&mut s);
            if i == 0 {
                first = id;
            }
        }
        assert_eq!(s.gates.len(), MAX_GATES);
        assert!(!s.gates.contains_key(&first));
        let mut old = serde_json::to_value(&s).unwrap();
        old.as_object_mut().unwrap().remove("gates");
        let old: State = serde_json::from_value(old).unwrap();
        assert!(old.gates.is_empty());
    }

    #[test]
    fn the_wire_shapes_read_and_the_hub_wants_re_and_a_hex_sha() {
        let g: GateLane =
            serde_json::from_str(r#"{"name":"unit","result":"waived","secs":3}"#).unwrap();
        assert_eq!(g.result, LaneResult::Waived);
        assert!(
            serde_json::from_str::<GateLane>(r#"{"name":"u","result":"green","secs":1,"x":1}"#)
                .is_err()
        );
        let f: GateFinished =
            serde_json::from_str(r#"{"sha":"abc1234","verdict":"green"}"#).unwrap();
        assert_eq!(f.verdict, GateVerdict::Green);
        let raw = |t: &str, data: serde_json::Value, re: Option<&str>| {
            let mut v = serde_json::json!({
                "id": crate::event::new_id(), "v": 1, "ts": "2026-01-01T00:00:00Z",
                "type": t, "actor": {"kind": "agent", "id": "agent:h/s/a"},
                "project": "o/r", "data": data,
            });
            if let Some(re) = re {
                v["re"] = re.into();
            }
            crate::event::parse_strict(&v)
        };
        assert!(raw("gate.started", serde_json::json!({"gate":"release"}), None).is_ok());
        assert!(
            raw(
                "gate.lane",
                serde_json::json!({"name":"u","result":"red","secs":1}),
                None
            )
            .is_err()
        );
        assert!(
            raw(
                "gate.finished",
                serde_json::json!({"sha":"zz","verdict":"red"}),
                Some("R")
            )
            .is_err()
        );
        assert!(
            raw(
                "gate.finished",
                serde_json::json!({"sha":"abc1234","verdict":"red"}),
                Some("R")
            )
            .is_ok()
        );
    }
}
