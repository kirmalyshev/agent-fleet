use chrono::Duration;

use super::*;
use crate::event::{GoalChangeProposed, GoalCloseProposed, GoalConfirmed, GoalCreated, GoalGiven};
use crate::hub::PRESS_REF;
use crate::hub::goals::board;
use crate::hub::goals::tests::{LEAD, Log, ROOT};
use crate::store::Store;

fn now() -> DateTime<Utc> {
    "2026-03-01T08:00:00Z".parse().unwrap()
}

/// A hub whose fold knows the fleet of the view's tests.
fn hub() -> Hub {
    let mut h = Hub::new(Store::memory().unwrap()).unwrap();
    h.state = Log::new().s;
    h
}

fn says(h: &mut Hub, agent: &str, body: Known) -> String {
    let actor = crate::event::Actor {
        kind: if agent.starts_with("host:") {
            crate::event::ActorKind::Host
        } else {
            crate::event::ActorKind::Agent
        },
        id: agent.into(),
    };
    let mut e = Envelope::new(actor, "project:p", body);
    e.ts = now();
    let id = e.id.clone();
    h.append_all(vec![checked(e).unwrap()]).unwrap();
    id
}

/// What a lead says of `goal:a`.
fn lead_says(h: &mut Hub, body: Known) -> String {
    says(h, LEAD, body)
}

fn the_person_says(h: &mut Hub, body: Known) {
    let e = event("project:p", now(), body, None);
    h.append_all(vec![checked(e).unwrap()]).unwrap();
}

/// Only the root coordinator proposes one.
fn proposed_goal(h: &mut Hub) {
    says(h, ROOT, created(true));
}

fn created(proposed: bool) -> Known {
    Known::GoalCreated(GoalCreated {
        goal: "goal:a".into(),
        project: "project:p".into(),
        text: "A".into(),
        known: None,
        proposed,
    })
}

fn press(h: &mut Hub, id: &str, at: DateTime<Utc>, action: Value) -> Result<Value, Refused> {
    let mut p = action;
    p["press"] = json!(id);
    h.goal_press(serde_json::from_value(p).unwrap(), at)
}

fn why(r: Result<Value, Refused>) -> String {
    match r.unwrap_err().why {
        Reject::Conflict(m) | Reject::BadRequest(m) => m,
        other => panic!("{other:?}"),
    }
}

fn accept(version: u32) -> Value {
    json!({"do": "accept", "goal": "goal:a", "version": version})
}

const NOT_A_GOAL: &str = r#"{"do":"close","goal":"goal:a","outcome":"dropped","hold":true}"#;

fn not_a_goal() -> Value {
    serde_json::from_str(NOT_A_GOAL).unwrap()
}

#[test]
fn a_press_is_taken_once_and_one_on_older_words_gets_the_newest() {
    let mut h = hub();
    proposed_goal(&mut h);
    let refused = press(&mut h, "p1", now(), accept(7)).unwrap_err();
    assert_eq!(refused.newest.unwrap(), json!({"version": 1, "text": "A"}));
    press(&mut h, "p2", now(), accept(1)).unwrap();
    assert_eq!(*h.state.goals["goal:a"].phase(), GoalPhase::Open);
    let again = press(&mut h, "p2", now(), accept(1)).unwrap();
    assert_eq!(again["duplicate"], true);
    // A second press on an accepted goal writes nothing.
    why(press(&mut h, "p3", now(), accept(1)));
}

#[test]
fn new_words_with_the_yes_are_both_written_or_neither() {
    let mut h = hub();
    proposed_goal(&mut h);
    let reword = |on: u32, text: &str| json!({"do": "reword", "goal": "goal:a", "on": on, "text": text, "accept": true});
    why(press(&mut h, "p1", now(), reword(1, &"x".repeat(501))));
    assert_eq!(*h.state.goals["goal:a"].phase(), GoalPhase::Proposed);
    press(&mut h, "p2", now(), reword(1, "B")).unwrap();
    let g = &h.state.goals["goal:a"];
    assert_eq!((g.words.text.as_str(), g.words.version), ("B", 2));
    assert_eq!(*g.phase(), GoalPhase::Open);
}

#[test]
fn not_a_goal_waits_for_an_undo_and_then_is_written() {
    let mut h = hub();
    proposed_goal(&mut h);
    let held = press(&mut h, "p1", now(), not_a_goal()).unwrap();
    assert_eq!(held["until"], json!(now() + HOLD));
    let row = serde_json::to_value(board(&h.state, &h.goal_presses.held, now())).unwrap();
    assert_eq!(row["rows"][0]["notAGoal"]["held"], held["held"]);
    why(press(&mut h, "p2", now(), accept(1)));
    let back = json!({"do": "take-back", "goal": "goal:a", "held": held["held"]});
    press(&mut h, "p3", now(), back.clone()).unwrap();
    assert!(h.close_held_goals(now() + HOLD));
    assert_eq!(*h.state.goals["goal:a"].phase(), GoalPhase::Proposed);

    press(&mut h, "p4", now(), not_a_goal()).unwrap();
    h.close_held_goals(now() + HOLD - Duration::seconds(1));
    assert_eq!(*h.state.goals["goal:a"].phase(), GoalPhase::Proposed);
    h.close_held_goals(now() + HOLD);
    let phase = h.state.goals["goal:a"].phase();
    assert!(
        !matches!(phase, GoalPhase::Proposed | GoalPhase::Open),
        "{phase:?}"
    );
    why(press(&mut h, "p5", now() + HOLD, back));
}

#[test]
fn a_held_drop_of_words_that_changed_since_writes_nothing() {
    let mut h = hub();
    proposed_goal(&mut h);
    press(&mut h, "p1", now(), not_a_goal()).unwrap();
    let changed = GoalChanged {
        goal: "goal:a".into(),
        on: 1,
        text: Some("B".into()),
        known: None,
        again: None,
        why: None,
    };
    the_person_says(&mut h, Known::GoalChanged(changed));
    assert_eq!(h.state.goals["goal:a"].words.version, 2);
    h.close_held_goals(now() + HOLD);
    assert!(h.goal_presses.held.is_empty());
    assert_eq!(*h.state.goals["goal:a"].phase(), GoalPhase::Proposed);
}

#[test]
fn a_change_and_a_request_to_close_are_answered() {
    let mut h = hub();
    proposed_goal(&mut h);
    press(&mut h, "p0", now(), accept(1)).unwrap();
    why(press(&mut h, "p1", now(), not_a_goal()));
    let given = GoalGiven {
        goal: "goal:a".into(),
        lead: LEAD.into(),
    };
    the_person_says(&mut h, Known::GoalGiven(given));
    let change = |h: &mut Hub| {
        let change = GoalChangeProposed {
            goal: "goal:a".into(),
            on: h.state.goals["goal:a"].words.version,
            text: Some("B".into()),
            known: None,
            again: None,
            why: "clearer".into(),
        };
        lead_says(h, Known::GoalChangeProposed(change))
    };
    let first = change(&mut h);
    let no = json!({"do": "change-no", "goal": "goal:a", "proposal": first});
    press(&mut h, "p2", now(), no).unwrap();
    let second = change(&mut h);
    let stale = json!({"do": "change-yes", "goal": "goal:a", "proposal": first});
    why(press(&mut h, "p3", now(), stale));
    let yes = json!({"do": "change-yes", "goal": "goal:a", "proposal": second});
    press(&mut h, "p4", now(), yes).unwrap();
    assert_eq!(h.state.goals["goal:a"].words.text, "B");

    // A lead asks to close only words it has confirmed.
    let confirmed = GoalConfirmed {
        goal: "goal:a".into(),
        version: 2,
    };
    lead_says(&mut h, Known::GoalConfirmed(confirmed));
    let ask = GoalCloseProposed {
        goal: "goal:a".into(),
        version: 2,
        reached: vec!["done".into()],
        left: None,
    };
    let asked = lead_says(&mut h, Known::GoalCloseProposed(ask));
    let not_yet =
        json!({"do": "not-yet", "goal": "goal:a", "proposal": asked, "words": "one more"});
    press(&mut h, "p5", now(), not_yet).unwrap();
    let close = json!({"do": "close", "goal": "goal:a", "outcome": "reached"});
    press(&mut h, "p6", now(), close).unwrap();
    let phase = h.state.goals["goal:a"].phase();
    assert!(
        !matches!(phase, GoalPhase::Proposed | GoalPhase::Open),
        "{phase:?}"
    );
}

/// What was told of goals: (to, text).
fn told(h: &Hub) -> Vec<(String, String)> {
    (h.state.mail.values())
        .filter(|m| m.msg.reference.starts_with(PRESS_REF))
        .map(|m| (m.msg.to.clone(), m.msg.text.clone()))
        .collect()
}

#[test]
fn the_lead_hears_a_press_and_the_coordinator_where_there_is_none() {
    let mut h = hub();
    lead_says(&mut h, created(false));
    let reword = json!({"do": "reword", "goal": "goal:a", "on": 1, "text": "B"});
    let answer = press(&mut h, "p1", now(), reword).unwrap();
    assert!(answer.get("said").is_none());
    let text = "the operator, on goal:a \"A\": changed its words to: B";
    assert_eq!(told(&h), [(LEAD.to_string(), text.to_string())]);
    // Down for hours: the coordinator hears it, and the page is told so.
    let down = crate::event::AgentDown {
        agent: LEAD.into(),
        reason: None,
        session: None,
    };
    says(&mut h, "host:h", Known::AgentDown(down));
    let close = json!({"do": "close", "goal": "goal:a", "outcome": "reached"});
    let answer = press(&mut h, "p2", now() + Duration::days(30), close).unwrap();
    assert_eq!(answer["said"], "coordinator");
    assert!(told(&h).iter().any(|(to, _)| to == "coordinator"));
}

#[test]
fn a_dropped_proposal_goes_to_who_proposed_it() {
    let mut h = hub();
    proposed_goal(&mut h);
    press(&mut h, "p1", now(), not_a_goal()).unwrap();
    assert!(told(&h).is_empty());
    h.close_held_goals(now() + HOLD);
    assert_eq!(told(&h)[0].0, ROOT);
}

#[test]
fn a_press_written_before_a_restart_is_a_duplicate_after_it() {
    let mut h = hub();
    proposed_goal(&mut h);
    press(&mut h, "p1", now(), accept(1)).unwrap();
    h.goal_presses = Presses::default();
    assert_eq!(
        press(&mut h, "p1", now(), accept(1)).unwrap()["duplicate"],
        true
    );
    why(press(&mut h, "p2", now(), accept(1)));
    assert_eq!(told(&h).len(), 1);
}

#[test]
fn a_reword_can_empty_known_or_accept_unchanged_words() {
    let mut h = hub();
    proposed_goal(&mut h);
    let reword = |on: u32, known: &str| json!({"do": "reword", "goal": "goal:a", "on": on, "text": "A", "known": known});
    press(&mut h, "p1", now(), reword(1, "seen")).unwrap();
    press(&mut h, "p2", now(), reword(2, "")).unwrap();
    assert_eq!(h.state.goals["goal:a"].words.known, None);
    let mut same = reword(3, "");
    same["accept"] = json!(true);
    press(&mut h, "p3", now(), same).unwrap();
    let g = &h.state.goals["goal:a"];
    assert_eq!((g.words.version, g.phase()), (3, &GoalPhase::Open));
}

#[test]
fn refused_presses_write_nothing() {
    let mut h = hub();
    proposed_goal(&mut h);
    let long = json!({"do": "reword", "goal": "goal:a", "on": 1, "text": "x".repeat(501)});
    let refused = press(&mut h, "p1", now(), long).unwrap_err();
    assert!(
        matches!(refused.why, Reject::BadRequest(_)),
        "{:?}",
        refused.why
    );
    let held = press(&mut h, "p2", now(), not_a_goal()).unwrap();
    let back = json!({"do": "take-back", "goal": "goal:a", "held": held["held"]});
    press(&mut h, "p3", now(), back.clone()).unwrap();
    // A second board takes the same back: nothing will be written, which is what it wants.
    press(&mut h, "p4", now(), back).unwrap();
    assert!(told(&h).is_empty());
    let close = json!({"do": "close", "goal": "goal:a", "outcome": "dropped"});
    press(&mut h, "p5", now(), close.clone()).unwrap();
    why(press(&mut h, "p6", now(), close));
    why(press(&mut h, "p7", now(), accept(1)));
    assert_eq!(told(&h).len(), 1);
}

#[test]
fn a_held_drop_that_is_refused_frees_the_goal() {
    let mut h = hub();
    proposed_goal(&mut h);
    press(&mut h, "p1", now(), not_a_goal()).unwrap();
    // No event of a goal with no project parses.
    h.state.goals.get_mut("goal:a").unwrap().project.clear();
    assert!(h.close_held_goals(now() + HOLD));
    assert!(h.goal_presses.held.is_empty());
    assert_eq!(*h.state.goals["goal:a"].phase(), GoalPhase::Proposed);
}
