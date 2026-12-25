use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::*;
use crate::event::*;

const ROOT: &str = "agent:h/s/root";
const LEAD: &str = "agent:h/s/lead";
const IDLE: &str = "agent:h/s/idle";
const WORKER: &str = "agent:h/s/worker";

struct Log {
    s: State,
    at: DateTime<Utc>,
}

impl Log {
    fn new() -> Self {
        let mut l = Log {
            s: State::default(),
            at: "2026-01-05T10:00:00Z".parse().unwrap(),
        };
        for (agent, level, lead) in [
            (ROOT, Level::RootCoordinator, None),
            (LEAD, Level::DomainLead, Some(ROOT)),
            (IDLE, Level::DomainLead, Some(ROOT)),
            (WORKER, Level::Implementer, Some(LEAD)),
        ] {
            let up = Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: Some("w".into()),
            });
            l.say("host:h", up, None);
            let role = Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(str::to_string),
                domain: None,
            });
            l.say(ROOT, role, None);
        }
        l
    }

    fn say(&mut self, actor: &str, body: Known, task: Option<&str>) -> String {
        self.at += Duration::minutes(1);
        let kind = match actor.split(':').next() {
            Some("human") => ActorKind::Human,
            Some("host") => ActorKind::Host,
            _ => ActorKind::Agent,
        };
        let actor = Actor {
            kind,
            id: actor.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        e.id = ulid::Ulid::from_datetime(self.at.into()).to_string();
        e.ts = self.at;
        e.task = task.map(str::to_string);
        let e = e.into_event();
        self.s.apply(&e);
        e.id
    }

    fn goal(&mut self, actor: &str, id: &str, text: &str, proposed: bool) {
        let created = Known::GoalCreated(GoalCreated {
            goal: id.into(),
            project: "p".into(),
            text: text.into(),
            known: None,
            proposed,
        });
        self.say(actor, created, None);
    }

    fn task(&mut self, id: &str, goal: Option<&str>) {
        let created = Known::TaskCreated(TaskCreated {
            title: id.into(),
            url: Some("https://github.com/o/r/issues/7".into()),
        });
        self.say(LEAD, created, Some(id));
        if let Some(goal) = goal {
            let set = Known::TaskGoalSet(TaskGoalSet {
                goal: Some(goal.into()),
            });
            self.say(LEAD, set, Some(id));
        }
    }

    fn board(&self) -> Value {
        serde_json::to_value(board(&self.s, &Default::default(), self.at).unwrap()).unwrap()
    }

    fn page(&self, id: &str) -> Value {
        serde_json::to_value(page(&self.s, id, self.at).unwrap()).unwrap()
    }
}

#[test]
fn with_no_goal_there_is_nothing_on_the_board() {
    let mut l = Log::new();
    l.task("task:p/1", None);
    assert!(board(&l.s, &Default::default(), l.at).is_none());
    assert!(page(&l.s, "goal:none", l.at).is_none());
}

#[test]
fn a_proposed_goal_is_counted_apart_and_waits_for_nothing() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.goal(ROOT, "goal:b", "B", true);
    let b = l.board();
    let order: Vec<&Value> = b["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["id"])
        .collect();
    // The proposed goal stands above the one in work.
    assert_eq!(order, ["goal:b", "goal:a"]);
    assert_eq!(b["rows"][0]["waits"], json!({"n": 0, "ask": "accept"}));
    assert_eq!(
        b["counts"],
        json!({"goals": 1, "proposed": 1, "waits": 0, "still": 0, "nobody": 0})
    );
    assert_eq!(b["inbox"], 0);
    // A lead's own words are shown as new until the person accepts them.
    assert_eq!(b["fresh"][0]["id"], "goal:a");
    assert_eq!(b["fresh"].as_array().unwrap().len(), 1);
    assert_eq!(l.page("goal:b")["words"]["canAccept"], true);
}

#[test]
fn every_row_is_in_one_group_by_lead_and_an_idle_lead_is_listed() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.goal(ROOT, "goal:b", "B", true);
    l.at += Duration::hours(1);
    let b = l.board();
    let groups = b["byLead"].as_array().unwrap();
    assert_eq!(groups[0]["goals"], json!(["goal:b"]));
    assert!(groups[0].get("lead").is_none());
    let of = |agent: &str| groups.iter().find(|g| g["lead"]["agent"] == agent).unwrap();
    assert_eq!(of(LEAD)["goals"], json!(["goal:a"]));
    assert_eq!(of(IDLE)["goals"], json!([]));
    assert!(of(IDLE)["noGoalSince"].is_string());
    assert_eq!(b["leads"], json!([IDLE, LEAD]));
}

#[test]
fn the_tasks_of_a_goal_are_counted_and_the_rest_are_work_with_no_goal() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.task("task:p/1", Some("goal:a"));
    l.task("task:p/2", None);
    let b = l.board();
    assert_eq!(
        b["rows"][0]["tasks"],
        json!({"done": 0, "all": 1, "blocked": 0})
    );
    assert_eq!(b["rows"][0]["mark"], "idle");
    assert_eq!(b["projects"][0]["noGoal"], json!({"open": 1, "working": 0}));
    let page = l.page("goal:a");
    assert_eq!(page["tasks"][0]["kind"], "todo");
    assert_eq!(page["tasks"][0]["ref"], "o/r#7");
    assert_eq!(page["counts"]["todo"], 1);
}

#[test]
fn a_change_asked_for_shows_its_words_beside_the_old_ones() {
    let mut l = Log::new();
    l.goal(BOARD_ACTOR, "goal:a", "Order in two minutes", false);
    let given = Known::GoalGiven(GoalGiven {
        goal: "goal:a".into(),
        lead: LEAD.into(),
    });
    l.say(BOARD_ACTOR, given, None);
    let proposed = Known::GoalChangeProposed(GoalChangeProposed {
        goal: "goal:a".into(),
        on: 1,
        text: Some("Order in one minute".into()),
        known: None,
        why: "faster".into(),
        again: None,
    });
    l.say(LEAD, proposed, None);
    let b = l.board();
    assert_eq!(b["rows"][0]["waits"], json!({"n": 1, "ask": "change"}));
    assert_eq!(b["waiting"][0]["kind"], "change");
    assert_eq!(b["inbox"], 1);
    let change = &l.page("goal:a")["change"];
    assert_eq!(
        change["diff"]["text"],
        json!({
            "was": [{"text": "Order in"}, {"text": "two minutes", "mark": "gone"}],
            "now": [{"text": "Order in"}, {"text": "one minute", "mark": "new"}],
        })
    );
    assert!(change["diff"].get("known").is_none());
}
