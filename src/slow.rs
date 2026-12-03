//! Slow open tasks are rung owner-first: `[slow]` in fleet.toml. The decisions are pure
//! (`due`); the host runs them against the log.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::state::State;

/// `[slow]` in fleet.toml.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Multipliers of the expected duration at which the owner, its lead and the root are rung.
    pub k: [f64; 3],
    /// Minutes a task is expected to take when neither a flag nor the profile's history says.
    pub default_expect: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            k: [1.0, 1.5, 2.0],
            default_expect: 60,
        }
    }
}

/// A `SLOW` tell due now: `ref` is the task id.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub task: String,
    pub owner: String,
    pub to: String,
    pub text: String,
}

/// The expected duration a spawn carries. The flag wins; without one, the profile's p90
/// minutes-to-done over 14 days; without that history, the project's default.
pub fn resolve(
    events: &[crate::event::Event],
    now: DateTime<Utc>,
    profile: &str,
    flag: Option<u64>,
    cfg: &Config,
) -> crate::event::Expect {
    use crate::event::{Expect, ExpectSource};
    if let Some(seconds) = flag {
        return Expect {
            seconds,
            source: ExpectSource::Flag,
        };
    }
    let card = crate::scorecard::compute(
        events,
        now,
        chrono::Duration::days(14),
        crate::scorecard::By::Profile,
    );
    if let Some(row) = card.rows.iter().find(|r| r.key == profile)
        && row.to_done_min.n > 0
    {
        return Expect {
            seconds: row.to_done_min.p90.max(1).saturating_mul(60),
            source: ExpectSource::ProfileP90,
        };
    }
    Expect {
        seconds: cfg.default_expect.saturating_mul(60),
        source: ExpectSource::Default,
    }
}

fn source(source: crate::event::ExpectSource) -> &'static str {
    match source {
        crate::event::ExpectSource::Flag => "flag",
        crate::event::ExpectSource::ProfileP90 => "profile p90",
        crate::event::ExpectSource::Default => "default",
    }
}

fn root(s: &State) -> Option<&str> {
    s.agents
        .keys()
        .find(|a| {
            s.roles
                .get(*a)
                .is_some_and(|r| r.level == crate::event::Level::RootCoordinator)
        })
        .map(String::as_str)
}

fn text(
    s: &State,
    owner: &str,
    assigned_at: DateTime<Utc>,
    expect: crate::event::Expect,
    now: DateTime<Utc>,
) -> String {
    let state = s
        .agents
        .get(owner)
        .map(|a| format!("{:?}", a.state).to_lowercase())
        .unwrap_or_else(|| "down".into());
    let report = s.reports.get(owner).map_or_else(
        || "no report yet".to_string(),
        |r| {
            format!(
                "last {} {} ago: {}",
                r.kind,
                crate::ui::ago(now, r.since),
                r.text
            )
        },
    );
    let expected = crate::ui::ago(now, now - chrono::Duration::seconds(expect.seconds as i64));
    format!(
        "open {}; expected {} ({}); owner {} {state}; {report}",
        crate::ui::ago(now, assigned_at),
        expected,
        source(expect.source),
        crate::spawn::short(owner),
    )
}

/// The slow-task notices due now. Pure: no I/O, no clock past the `now` it is given. `cfg`
/// gives a task's project config. Every recipient rung fires at most once per task: `unsent`
/// over the log is the memory.
pub fn due(
    s: &State,
    events: &[crate::event::Event],
    host: &str,
    now: DateTime<Utc>,
    cfg: &dyn Fn(&str) -> Config,
) -> Vec<Notice> {
    let mut out = Vec::new();
    for (task_id, t) in &s.tasks {
        if t.state.is_terminal() {
            continue;
        }
        let Some(owner) = t.owner.as_deref() else {
            continue;
        };
        let Some(a) = s.agents.get(owner) else {
            continue;
        };
        if a.host != host {
            continue;
        }
        if matches!(
            s.roles.get(owner).map(|r| r.level),
            Some(crate::event::Level::DomainLead | crate::event::Level::RootCoordinator)
        ) {
            continue;
        }
        let Some(assigned_at) = t.assigned_at else {
            continue;
        };
        let c = cfg(&t.project);
        let expect = t.expect.unwrap_or(crate::event::Expect {
            seconds: c.default_expect.saturating_mul(60),
            source: crate::event::ExpectSource::Default,
        });
        if expect.seconds == 0 {
            continue;
        }
        let age_s = (now - assigned_at).num_seconds().max(0) as f64;
        let over = age_s / expect.seconds as f64;
        let rung =
            c.k.iter()
                .enumerate()
                .rev()
                .find(|(_, k)| over > **k)
                .map(|(i, _)| i);
        let Some(rung) = rung else { continue };
        let lead = s
            .roles
            .get(owner)
            .and_then(|r| r.lead.as_deref())
            .or(t.lead.as_deref());
        let recipients = [Some(owner), lead, root(s)];
        let text = text(s, owner, assigned_at, expect, now);
        let mut seen = std::collections::BTreeSet::new();
        for to in recipients
            .iter()
            .take(rung + 1)
            .flatten()
            .map(|to| to.to_string())
        {
            if !seen.insert(to.clone()) {
                continue;
            }
            if crate::watch::unsent(
                events,
                vec![to.clone()],
                "SLOW",
                task_id,
                DateTime::<Utc>::MIN_UTC,
            )
            .is_empty()
            {
                continue;
            }
            out.push(Notice {
                task: task_id.clone(),
                owner: owner.to_string(),
                to,
                text: text.clone(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::State;
    use chrono::Duration;

    const WORKER: &str = "agent:h/s/worker";
    const LEAD: &str = "agent:h/s/lead";
    const ROOT: &str = "agent:h/s/root";
    const TASK: &str = "task:r/1";

    fn at(mins: i64) -> DateTime<Utc> {
        "2026-12-03T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + Duration::minutes(mins)
    }

    fn actor() -> Actor {
        Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        }
    }

    fn event(id: &str, mins: i64, project: &str, body: Known) -> Event {
        let mut e = Envelope::new(actor(), project, body);
        e.id = id.into();
        e.ts = at(mins);
        e.into_event()
    }

    fn up(id: &str, mins: i64, agent: &str) -> Event {
        event(
            id,
            mins,
            "p",
            Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Working,
                pane: None,
            }),
        )
    }

    fn role(id: &str, mins: i64, agent: &str, level: Level, lead: Option<&str>) -> Event {
        event(
            id,
            mins,
            "p",
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(str::to_string),
                domain: None,
            }),
        )
    }

    fn assigned(mins: i64) -> Event {
        assigned_with_expect(mins, None)
    }

    fn assigned_with_expect(mins: i64, seconds: Option<u64>) -> Event {
        let expect = seconds.map(|seconds| Expect {
            seconds,
            source: ExpectSource::Flag,
        });
        let mut e = Envelope::new(
            actor(),
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect,
                agent: WORKER.into(),
                lead: Some(LEAD.into()),
            }),
        )
        .task(TASK);
        e.id = "assign".into();
        e.ts = at(mins);
        e.into_event()
    }

    fn fixture() -> Vec<Event> {
        vec![
            up("up-worker", 0, WORKER),
            up("up-lead", 0, LEAD),
            up("up-root", 0, ROOT),
            role("role-worker", 0, WORKER, Level::Implementer, Some(LEAD)),
            role("role-lead", 0, LEAD, Level::DomainLead, Some(ROOT)),
            role("role-root", 0, ROOT, Level::RootCoordinator, None),
            assigned(0),
        ]
    }

    fn fold(events: &[Event]) -> State {
        let mut s = State::default();
        for e in events {
            s.apply(e);
        }
        s
    }

    fn due_at(s: &State, events: &[Event], mins: i64) -> Vec<Notice> {
        due(s, events, "h", at(mins), &|_| Config::default())
    }

    fn slow_msg(id: &str, mins: i64, to: &str) -> Event {
        event(
            id,
            mins,
            "r",
            Known::MsgSent(MsgSent {
                to: to.into(),
                kind: "SLOW".into(),
                reference: TASK.into(),
                text: "slow".into(),
                closes: Vec::new(),
            }),
        )
    }

    fn report(id: &str, mins: i64, from: &str, kind: &str) -> Event {
        let mut e = event(
            id,
            mins,
            "r",
            Known::MsgSent(MsgSent {
                to: LEAD.into(),
                kind: kind.into(),
                reference: TASK.into(),
                text: "halfway".into(),
                closes: Vec::new(),
            }),
        );
        e.actor = Actor {
            kind: ActorKind::Agent,
            id: from.into(),
        };
        e
    }

    fn spawn_with_expect(seconds: u64) -> Event {
        event(
            "spawn",
            0,
            "r",
            Known::SpawnRequested(Box::new(SpawnRequested {
                name: "worker".into(),
                agent: WORKER.into(),
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: Some(1),
                branch: "b".into(),
                profile: "p".into(),
                brief: "b".into(),
                level: None,
                lead: Some(LEAD.into()),
                worktree: None,
                replaces: None,
                in_place: false,
                expect: Some(Expect {
                    seconds,
                    source: ExpectSource::Flag,
                }),
                why: "w".into(),
            })),
        )
    }

    fn fixture_with_spawn(seconds: u64) -> Vec<Event> {
        let mut events = fixture();
        events.pop();
        events.push(spawn_with_expect(seconds));
        events.push(assigned_with_expect(0, Some(seconds)));
        events
    }

    #[test]
    fn escalation_reaches_the_lead_then_the_root_and_never_repeats_a_recipient() {
        let mut events = fixture();
        let s = fold(&events);
        assert_eq!(due_at(&s, &events, 61)[0].to, WORKER);

        events.push(slow_msg("slow-owner", 61, WORKER));
        let s = fold(&events);
        let got = due_at(&s, &events, 91);
        assert_eq!(
            got.iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            vec![LEAD],
            "the owner is already rung; past 1.5x the lead hears"
        );

        events.push(slow_msg("slow-lead", 91, LEAD));
        let s = fold(&events);
        let got = due_at(&s, &events, 121);
        assert_eq!(
            got.iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            vec![ROOT],
            "past 2x only the root rung is left"
        );

        events.push(slow_msg("slow-root", 121, ROOT));
        let s = fold(&events);
        assert!(due_at(&s, &events, 240).is_empty(), "once per task");
    }

    #[test]
    fn age_is_the_current_assignment_not_the_tasks_age() {
        let mut events = fixture();
        events.push(event(
            "unassign",
            30,
            "r",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        ));
        let mut again = assigned_with_expect(40, None);
        again.id = "assign-again".into();
        events.push(again);
        let s = fold(&events);
        assert!(due_at(&s, &events, 100).is_empty(), "strictly past");
        assert_eq!(due_at(&s, &events, 101)[0].to, WORKER);
    }

    #[test]
    fn a_domain_lead_or_root_owner_is_exempt() {
        for level in [Level::DomainLead, Level::RootCoordinator] {
            let mut events = fixture();
            events.push(role("role-again", 1, WORKER, level, Some(LEAD)));
            let s = fold(&events);
            assert!(due_at(&s, &events, 121).is_empty(), "{level:?}");
        }
    }

    #[test]
    fn a_terminal_or_ownerless_task_is_not_slow() {
        let mut events = fixture();
        let mut terminal = Envelope::new(
            actor(),
            "r",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
            }),
        )
        .task(TASK);
        terminal.id = "terminal".into();
        terminal.ts = at(62);
        events.push(terminal.into_event());
        let s = fold(&events);
        assert!(due_at(&s, &events, 121).is_empty());

        let mut events = fixture();
        events.push(event(
            "down",
            62,
            "p",
            Known::AgentDown(AgentDown {
                agent: WORKER.into(),
                reason: None,
            }),
        ));
        let s = fold(&events);
        assert!(due_at(&s, &events, 121).is_empty(), "owner not live");
    }

    #[test]
    fn the_project_config_sets_the_default_expect_and_the_rungs() {
        let events = fixture();
        let s = fold(&events);
        let cfg = |_: &str| Config {
            k: [1.0, 2.0, 3.0],
            default_expect: 30,
        };
        let due_at = |mins| due(&s, &events, "h", at(mins), &cfg);
        assert_eq!(due_at(31)[0].to, WORKER);
        assert_eq!(
            due_at(61).iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            vec![WORKER, LEAD],
            "nothing sent yet, so both due rungs are returned"
        );
        assert!(
            due(&s, &events, "h", at(90), &cfg)
                .iter()
                .all(|n| n.to != ROOT)
        );
        assert!(
            due(&s, &events, "h", at(91), &cfg)
                .iter()
                .any(|n| n.to == ROOT)
        );
    }

    #[test]
    fn a_lead_who_is_also_the_root_is_not_rung_twice_in_one_tick() {
        let mut events = fixture();
        events.push(role(
            "worker-to-root",
            1,
            WORKER,
            Level::Implementer,
            Some(ROOT),
        ));
        let s = fold(&events);
        let got = due_at(&s, &events, 121);
        assert_eq!(
            got.iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            vec![WORKER, ROOT],
            "the root hears once, not once as lead and once as root"
        );
    }

    #[test]
    fn another_host_does_not_ring_the_task() {
        let events = fixture();
        let s = fold(&events);
        let got = due(&s, &events, "other", at(121), &|_| Config::default());
        assert!(got.is_empty());
    }

    #[test]
    fn an_unrelated_spawn_does_not_lend_a_manual_assignment_its_expect() {
        let mut events = fixture();
        events.insert(events.len() - 1, spawn_with_expect(30 * 60));
        let s = fold(&events);
        assert!(
            due_at(&s, &events, 31).is_empty(),
            "the spawn was for other work; the manual assignment still defaults to 60m"
        );
    }

    #[test]
    fn an_explicit_expect_is_carried_by_the_assignment_and_explained_in_the_text() {
        let mut events = fixture_with_spawn(30 * 60);
        events.push(report("report", 20, WORKER, "OPEN"));
        let s = fold(&events);
        assert!(due_at(&s, &events, 30).is_empty(), "strictly past");
        let got = due_at(&s, &events, 31);
        assert_eq!(got.len(), 1);
        assert!(got[0].text.contains("open 31m"), "{}", got[0].text);
        assert!(
            got[0].text.contains("expected 30m (flag)"),
            "{}",
            got[0].text
        );
        assert!(
            got[0].text.contains("owner worker working"),
            "{}",
            got[0].text
        );
        assert!(
            got[0].text.contains("last OPEN 11m ago: halfway"),
            "{}",
            got[0].text
        );
    }

    #[test]
    fn an_open_task_past_expect_rings_its_owner_first() {
        let events = fixture();
        let s = fold(&events);
        assert!(due_at(&s, &events, 60).is_empty(), "strictly past, not at");
        let got = due_at(&s, &events, 61);
        assert_eq!(
            got.iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            vec![WORKER]
        );
        assert_eq!(got[0].task, TASK);
    }

    fn json_ev(id: &str, mins: i64, actor: &str, ty: &str, data: serde_json::Value) -> Event {
        let kind = actor.split(':').next().unwrap();
        serde_json::from_value(serde_json::json!({
            "id": id, "v": 1, "ts": at(mins), "project": "p",
            "actor": {"kind": kind, "id": actor},
            "type": ty, "data": data,
        }))
        .unwrap()
    }

    fn finished_profile_run() -> Vec<Event> {
        vec![
            json_ev(
                "h1",
                0,
                "agent:h/s/lead",
                "spawn.requested",
                serde_json::json!({"name": "x", "agent": "agent:h/s/x", "host": "h", "session": "s",
                    "repo": "o/r", "issue": 1, "branch": "x", "profile": "fast",
                    "brief": "b", "why": "w"}),
            ),
            json_ev(
                "h2",
                0,
                "host:h",
                "spawn.result",
                serde_json::json!({"agent": "agent:h/s/x", "ok": true}),
            ),
            json_ev(
                "h3",
                1,
                "host:h",
                "agent.up",
                serde_json::json!({"agent": "agent:h/s/x", "host": "h", "kind": "claude", "state": "working"}),
            ),
            json_ev(
                "h4",
                40,
                "agent:h/s/x",
                "msg.sent",
                serde_json::json!({"to": "coordinator", "kind": "DONE", "ref": "r", "text": "done"}),
            ),
        ]
    }

    #[test]
    fn a_subminute_profile_p90_rounds_up_to_one_minute() {
        let mut events = finished_profile_run();
        events[3].ts = at(0);
        let got = resolve(&events, at(100), "fast", None, &Config::default());
        assert_eq!(got.source, ExpectSource::ProfileP90);
        assert_eq!(got.seconds, 60, "zero would switch the notice off");
    }

    #[test]
    fn expect_resolution_prefers_the_flag_then_profile_p90_then_the_default() {
        let cfg = Config::default();
        let events = finished_profile_run();
        let got = resolve(&events, at(100), "fast", Some(600), &cfg);
        assert_eq!(
            got,
            Expect {
                seconds: 600,
                source: ExpectSource::Flag
            }
        );

        let got = resolve(&events, at(100), "fast", None, &cfg);
        assert_eq!(
            got,
            Expect {
                seconds: 40 * 60,
                source: ExpectSource::ProfileP90
            },
            "the profile's 14-day p90 minutes-to-done"
        );

        let got = resolve(&events, at(100), "never-finished", None, &cfg);
        assert_eq!(
            got,
            Expect {
                seconds: 60 * 60,
                source: ExpectSource::Default
            }
        );
    }
}
