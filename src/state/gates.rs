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

/// The root-cause task a red run opens: one per run, never owned (the coordinator routes it).
pub(crate) fn red_task(run: &str) -> String {
    format!("gate-red-{}", run.to_lowercase())
}

const RED_TITLE: &str = "release gate red at ";
const RED_ASKS: &str = ": find the root cause";

/// The title of that task.
pub(crate) fn red_title(sha: &str, lanes: &[String]) -> String {
    let short = &sha[..sha.len().min(10)];
    let lanes = if lanes.is_empty() {
        String::new()
    } else {
        format!(" ({})", lanes.join(", "))
    };
    format!("{RED_TITLE}{short}{lanes}{RED_ASKS}")
}

/// An open root-cause task and the later runs of its gate that passed (#3030). Whether their
/// commit holds the red one is git's to say, outside the state.
#[derive(Debug, Clone, PartialEq)]
pub struct RedAgain {
    pub task: String,
    pub project: String,
    pub gate: String,
    pub run: String,
    pub sha: String,
    /// The task says a cause itself: its title was rewritten, or something is linked to it.
    pub cause_named: bool,
    /// Oldest first.
    pub greens: Vec<Green>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Green {
    pub run: String,
    pub sha: String,
    pub at: DateTime<Utc>,
}

impl State {
    /// The open tasks of red runs that the same gate has passed since: same project, gate name
    /// and lane names, ended after the red run began, every lane that was red now green (a
    /// waived one did not pass). A run the state no longer keeps ([`MAX_GATES`]) is in none.
    pub fn red_again(&self) -> Vec<RedAgain> {
        let finished = |g: &GateRun| match g {
            GateRun::Finished { .. } => Some(g.clone()),
            GateRun::Running { .. } => None,
        };
        let runs: Vec<(&String, GateRun)> = (self.gates.iter())
            .filter_map(|(id, g)| Some((id, finished(g)?)))
            .collect();
        let mut out = Vec::new();
        for (run, red) in &runs {
            let GateRun::Finished {
                gate,
                project,
                since,
                lanes,
                sha,
                verdict: GateVerdict::Red,
                ..
            } = red
            else {
                continue;
            };
            let id = format!("task:{project}/{}", red_task(run));
            let id = self.renamed_to(&id).cloned().unwrap_or(id);
            let Some(task) = self.tasks.get(&id).filter(|t| !t.state().is_terminal()) else {
                continue;
            };
            let passes = |later: &BTreeMap<String, Lane>| {
                later.keys().eq(lanes.keys())
                    && lanes.iter().all(|(name, l)| {
                        l.result != LaneResult::Red || later[name].result == LaneResult::Green
                    })
            };
            let mut greens: Vec<Green> = (runs.iter())
                .filter_map(|(other, g)| match g {
                    GateRun::Finished {
                        gate: g,
                        project: p,
                        lanes,
                        sha,
                        verdict: GateVerdict::Green,
                        at,
                        ..
                    } if g == gate && p == project && at > since && passes(lanes) => Some(Green {
                        run: (*other).clone(),
                        sha: sha.clone(),
                        at: *at,
                    }),
                    _ => None,
                })
                .collect();
            if greens.is_empty() {
                continue;
            }
            greens.sort_by_key(|g| g.at);
            let generated = task.title.starts_with(RED_TITLE) && task.title.ends_with(RED_ASKS);
            out.push(RedAgain {
                task: id,
                project: task.project.clone(),
                gate: gate.clone(),
                run: (*run).clone(),
                sha: sha.clone(),
                cause_named: !generated || !task.links.is_empty(),
                greens,
            });
        }
        out
    }

    /// The fold of `gate.started`, `gate.lane` and `gate.finished`. A lane or a finish folds
    /// only into a run of its own project that the same actor started: `re` names it.
    pub(super) fn fold_gates(&mut self, e: &Event, k: &Known) {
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

    /// A finished run of `gate` with these lanes, and for a red one its root-cause task.
    fn ran(
        s: &mut State,
        gate: &str,
        sha: &str,
        lanes: &[(&str, LaneResult)],
        red: bool,
    ) -> String {
        let e = ev(
            ActorKind::Agent,
            Known::GateStarted(GateStarted { gate: gate.into() }),
        )
        .into_event();
        s.apply(&e);
        for (name, result) in lanes {
            s.apply(&lane(&e.id, name, *result, 1));
        }
        let verdict = if red {
            GateVerdict::Red
        } else {
            GateVerdict::Green
        };
        let done = Known::GateFinished(GateFinished {
            sha: sha.into(),
            verdict,
        });
        let mut done = ev(ActorKind::Agent, done).re(&e.id).into_event();
        done.ts = e.ts + chrono::Duration::seconds(1);
        s.apply(&done);
        if red {
            let title = red_title(sha, &[]);
            let created = Known::TaskCreated(TaskCreated { title, url: None });
            let project = e.project.clone();
            let task = format!("task:{project}/{}", red_task(&e.id));
            s.apply(&ev(ActorKind::Agent, created).task(&task).into_event());
        }
        e.id
    }

    #[test]
    fn only_a_later_pass_of_the_same_gate_and_lanes_is_a_candidate() {
        use LaneResult::{Green, Red, Waived};
        let red = [("ui", Red), ("unit", Green)];
        let mut s = State::default();
        ran(
            &mut s,
            "release",
            "aaaaaaa",
            &[("ui", Green), ("unit", Green)],
            false,
        );
        // Ended before the red run began.
        let first = &mut s.gates.values_mut().next().unwrap();
        if let GateRun::Finished { at, .. } = first {
            *at -= chrono::Duration::hours(1);
        }
        let run = ran(&mut s, "release", "bbbbbbb", &red, true);
        ran(
            &mut s,
            "nightly",
            "ccccccc",
            &[("ui", Green), ("unit", Green)],
            false,
        );
        ran(&mut s, "release", "ddddddd", &[("unit", Green)], false);
        ran(
            &mut s,
            "release",
            "eeeeeee",
            &[("ui", Waived), ("unit", Green)],
            false,
        );
        assert_eq!(s.red_again(), []);
        let pass = ran(
            &mut s,
            "release",
            "fffffff",
            &[("ui", Green), ("unit", Green)],
            false,
        );
        let found = s.red_again();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((&found[0].run, found[0].cause_named), (&run, false));
        let greens: Vec<&String> = found[0].greens.iter().map(|g| &g.run).collect();
        assert_eq!(greens, [&pass]);

        // A rewritten title says a cause; an ended task is no candidate.
        let task = found[0].task.clone();
        s.tasks.get_mut(&task).unwrap().title = "the ui lane raced the server".into();
        assert!(s.red_again()[0].cause_named);
        let end = Known::TaskState(TaskStateChanged {
            state: TaskState::Canceled,
            reason: None,
        });
        s.apply(&ev(ActorKind::Agent, end).task(&task).into_event());
        assert_eq!(s.red_again(), []);
    }

    #[test]
    fn a_gate_with_no_lanes_matches_only_a_run_with_none() {
        let mut s = State::default();
        ran(&mut s, "release", "aaaaaaa", &[], true);
        ran(
            &mut s,
            "release",
            "bbbbbbb",
            &[("unit", LaneResult::Green)],
            false,
        );
        assert_eq!(s.red_again(), []);
        ran(&mut s, "release", "ccccccc", &[], false);
        assert_eq!(s.red_again().len(), 1);
    }
}
