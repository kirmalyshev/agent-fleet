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
    // Goals with no stages, as those from before them. A test of the stages turns them on.
    h.state.stages_off = true;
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

fn says_of(h: &mut Hub, agent: &str, task: &str, body: Known) {
    let actor = crate::event::Actor {
        kind: crate::event::ActorKind::Agent,
        id: agent.into(),
    };
    let mut e = Envelope::new(actor, "project:p", body).task(task);
    e.ts = now();
    h.append_all(vec![checked(e).unwrap()]).unwrap();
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
    let row = serde_json::to_value(board(&h.state, &h.goal_presses.held, None, now())).unwrap();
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

fn task(h: &mut Hub, id: &str) {
    let actor = crate::event::Actor {
        kind: crate::event::ActorKind::Agent,
        id: LEAD.into(),
    };
    let created = Known::TaskCreated(crate::event::TaskCreated {
        title: id.into(),
        url: None,
    });
    let mut e = Envelope::new(actor, "project:p", created);
    e.ts = now();
    e.task = Some(id.into());
    h.append_all(vec![checked(e).unwrap()]).unwrap();
}

fn under(h: &Hub, task: &str) -> Option<String> {
    h.state.goal_of(&h.state.tasks[task]).map(str::to_string)
}

#[test]
fn an_older_version_is_taken_again_and_the_history_shows_each() {
    let mut h = hub();
    lead_says(&mut h, created(false));
    let reword = json!({"do": "reword", "goal": "goal:a", "on": 1, "text": "B", "known": "k"});
    press(&mut h, "p1", now(), reword).unwrap();
    let again =
        |version: u32| json!({"do": "again", "goal": "goal:a", "on": 2, "version": version});
    why(press(&mut h, "p2", now(), again(2)));
    press(&mut h, "p3", now(), again(1)).unwrap();
    let w = &h.state.goals["goal:a"].words;
    assert_eq!((w.text.as_str(), &w.known, w.version), ("A", &None, 3));
    let history = serde_json::to_value(h.goal_history("goal:a").unwrap().unwrap()).unwrap();
    let versions = history["versions"].as_array().unwrap();
    let texts: Vec<&Value> = versions.iter().map(|v| &v["text"]).collect();
    assert_eq!(texts, ["A", "B", "A"]);
    assert_eq!(versions[2]["how"], "written");
    assert!(versions[0].get("again").is_none() && versions[2].get("again").is_none());
    assert_eq!(versions[1]["again"]["text"]["now"][0]["text"], "B");
}

#[test]
fn a_goal_is_given_moved_and_reopened_by_a_press() {
    let mut h = hub();
    proposed_goal(&mut h);
    press(&mut h, "p0", now(), accept(1)).unwrap();
    let choose = json!({"do": "give", "goal": "goal:a"});
    // What the goals' list says of the row (#2881).
    let row = |h: &Hub| serde_json::to_value(h.goals_board(now())).unwrap()["rows"][0].clone();
    assert!(row(&h)["askedAt"].is_null() && row(&h)["lead"].is_null());
    let answer = press(&mut h, "p1", now(), choose).unwrap();
    assert_eq!(answer["said"], "coordinator");
    assert!(row(&h)["askedAt"].is_string(), "{}", row(&h));
    let give = |lead: &str| json!({"do": "give", "goal": "goal:a", "lead": lead});
    let refused = why(press(&mut h, "p2", now(), give("agent:h/s/worker")));
    assert!(refused.contains("is no lead"), "{refused}");
    press(&mut h, "p3", now(), give(LEAD)).unwrap();
    assert_eq!(row(&h)["lead"]["agent"], LEAD);
    assert!(row(&h)["askedAt"].is_null(), "somebody answers for it now");
    assert!(
        told(&h)
            .iter()
            .any(|(to, text)| to == LEAD && text.contains("goal confirm goal:a 1"))
    );
    assert!(why(press(&mut h, "p4", now(), give(LEAD))).contains("has goal:a already"));

    let to = json!({"do": "move", "goal": "goal:a", "project": "project:q"});
    press(&mut h, "p5", now(), to.clone()).unwrap();
    assert_eq!(h.state.goals["goal:a"].project, "project:q");
    why(press(&mut h, "p6", now(), to));
    for name in ["  ", &"x".repeat(101)] {
        let to = json!({"do": "move", "goal": "goal:a", "project": name});
        assert_eq!(why(press(&mut h, "p6b", now(), to)), "name a project");
    }
    let padded = json!({"do": "move", "goal": "goal:a", "project": " project:q "});
    assert_eq!(
        why(press(&mut h, "p6c", now(), padded)),
        "name another project"
    );

    let reopen = json!({"do": "reopen", "goal": "goal:a"});
    why(press(&mut h, "p7", now(), reopen.clone()));
    let close = json!({"do": "close", "goal": "goal:a", "outcome": "reached"});
    press(&mut h, "p8", now(), close).unwrap();
    press(&mut h, "p9", now(), reopen).unwrap();
    assert_eq!(*h.state.goals["goal:a"].phase(), GoalPhase::Open);
}

#[test]
fn a_task_is_put_under_a_goal_and_taken_off() {
    let mut h = hub();
    lead_says(&mut h, created(false));
    task(&mut h, "task:p/1");
    let put = json!({"do": "task", "task": "task:p/1", "goal": "goal:a"});
    press(&mut h, "p1", now(), put.clone()).unwrap();
    assert_eq!(under(&h, "task:p/1").as_deref(), Some("goal:a"));
    // An Inbox card of the task says which goal it is for (#2881).
    let actor = crate::event::Actor {
        kind: crate::event::ActorKind::Agent,
        id: LEAD.into(),
    };
    let ask: crate::event::AskRaised = serde_json::from_value(json!({"question": "q?"})).unwrap();
    let mut e = Envelope::new(actor, "project:p", Known::AskRaised(ask));
    e.ts = now();
    e.task = Some("task:p/1".into());
    h.append_all(vec![checked(e).unwrap()]).unwrap();
    let shown = serde_json::to_value(h.inbox_shown(h.state.inbox())).unwrap();
    assert_eq!(
        shown[0]["goal"],
        json!({"id": "goal:a", "text": "A"}),
        "{shown}"
    );
    assert!(shown[0].get("rules").is_none(), "no repository on this hub");
    why(press(&mut h, "p2", now(), put));
    let off = json!({"do": "task", "task": "task:p/1"});
    press(&mut h, "p3", now(), off).unwrap();
    assert_eq!(under(&h, "task:p/1"), None);
}

#[test]
fn a_press_puts_no_task_on_a_goal_that_waits_for_the_persons_yes() {
    let mut h = hub();
    h.state.stages_off = false;
    lead_says(&mut h, created(false));
    let interview = Known::GoalWorkflow(crate::event::GoalWorkflow {
        goal: "goal:a".into(),
        mode: crate::event::WorkflowMode::Interview,
        words: None,
    });
    the_person_says(&mut h, interview);
    task(&mut h, "task:p/1");
    let put = json!({"do": "task", "task": "task:p/1", "goal": "goal:a"});
    let no = why(press(&mut h, "p1", now(), put));
    assert!(no.contains("has not confirmed"), "{no}");
    assert_eq!(under(&h, "task:p/1"), None);
}

/// #3035: with the switch on, the hub writes what a goal's stages bring along, and the person's
/// presses move them.
#[test]
fn the_hub_writes_a_goals_stages_and_the_person_answers_by_press() {
    let mut h = hub();
    h.state.stages_off = false;
    let submit = |h: &mut Hub, agent: &str, body: Known| {
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: agent.into(),
        };
        let mut e = Envelope::new(actor, "project:p", body);
        e.ts = now();
        let id = e.id.clone();
        let raw = serde_json::to_value(e).unwrap();
        h.submit_as(&raw, &Scope::Shared(Default::default()))
            .unwrap();
        id
    };
    let waits = |h: &Hub| {
        let waits = &h.state.goals["goal:a"].waits;
        waits.values().map(|w| w.what.clone()).collect::<Vec<_>>()
    };
    let stage = |h: &Hub| serde_json::to_value(h.state.goals["goal:a"].course()).unwrap();
    submit(&mut h, ROOT, created(false));
    assert_eq!(stage(&h)["at"]["stage"], "placed");
    submit(
        &mut h,
        ROOT,
        Known::GoalGiven(GoalGiven {
            goal: "goal:a".into(),
            lead: LEAD.into(),
        }),
    );
    let asked = |n: u32| {
        let data = json!({"goal": "goal:a", "round": n, "questions": [
            {"q": 1, "title": "t", "text": "x", "recommended": ["r"]},
        ]});
        let body = json!({"type": "goal.round_asked", "data": data});
        serde_json::from_value::<Known>(body).unwrap()
    };
    let round = submit(&mut h, LEAD, asked(1));
    assert_eq!(waits(&h), ["Questions on the board: round 1"]);
    let press_it = |h: &mut Hub, id: &str, action: Value| press(h, id, now(), action);
    let answer = json!({"do": "round", "goal": "goal:a", "round": round, "rest": true,
        "via": "board"});
    press_it(&mut h, "s1", answer.clone()).unwrap();
    assert!(waits(&h).is_empty());
    assert_eq!(told(&h).last().unwrap().0, LEAD);
    why(press_it(&mut h, "s2", answer));
    let summed = json!({"goal": "goal:a", "means": "m", "reached_when": "r", "form": "f",
        "not_wanted": "n", "risks": "k"});
    let summed_up = |h: &mut Hub| {
        let body = json!({"type": "goal.summed_up", "data": summed});
        submit(h, LEAD, serde_json::from_value(body).unwrap())
    };
    let first = summed_up(&mut h);
    assert_eq!(waits(&h), ["The summary on the board waits for your yes"]);
    let no = json!({"do": "not-understood", "goal": "goal:a", "summary": first,
        "words": "not that", "via": "phone"});
    press_it(&mut h, "s3", no).unwrap();
    assert_eq!(stage(&h)["at"]["stage"], "interview");
    let second = summed_up(&mut h);
    let yes = |summary: &str| json!({"do": "understood", "goal": "goal:a", "summary": summary});
    why(press_it(&mut h, "s4", yes(&first)));
    press_it(&mut h, "s5", yes(&second)).unwrap();
    assert_eq!(stage(&h)["at"]["stage"], "understood");
    let change = |act: &str| json!({"do": "stages", "goal": "goal:a", "act": act, "why": "the bank", "ends": "its word"});
    assert!(waits(&h).is_empty(), "the yes ends the summary's wait");
    press_it(&mut h, "s6", change("pause")).unwrap();
    assert_eq!(stage(&h)["state"], "paused");
    press_it(&mut h, "s7", change("resume")).unwrap();
    press_it(&mut h, "s8", change("interview")).unwrap();
    submit(&mut h, LEAD, asked(2));
    press_it(&mut h, "s9a", change("pause")).unwrap();
    assert!(waits(&h).is_empty(), "a paused goal calls for no answer");
    press_it(&mut h, "s9b", change("resume")).unwrap();
    assert_eq!(waits(&h), ["Questions on the board: round 2"]);
    press_it(&mut h, "s9", change("skip")).unwrap();
    assert_eq!(stage(&h)["at"]["stage"], "work");
    assert!(waits(&h).is_empty(), "a skip ends the round's wait");
}

/// A goal the hub writes itself, not from a submitted event (a proposal started, a new goal for
/// a sent text), begins with its interview too.
#[test]
fn a_goal_the_hub_writes_itself_begins_with_its_interview() {
    let mut h = hub();
    h.state.stages_off = false;
    let actor = crate::event::Actor {
        kind: crate::event::ActorKind::Human,
        id: "human:board".into(),
    };
    let e = Envelope::new(actor, "project:p", created(false)).into_event();
    let id = e.id.clone();
    assert_eq!(h.append_all(vec![e]).unwrap().id, id);
    let written = serde_json::to_value(h.state.goals["goal:a"].course()).unwrap();
    // No lead yet: it waits for one, and its interview begins with the lead.
    assert_eq!(written["at"]["stage"], "placed");
}

/// A goal that works already, from before the switch: it has a lead and no stages.
fn working_goal() -> Hub {
    let mut h = hub();
    says(&mut h, ROOT, created(false));
    let given = GoalGiven {
        goal: "goal:a".into(),
        lead: LEAD.into(),
    };
    says(&mut h, ROOT, Known::GoalGiven(given));
    h.state.stages_off = false;
    h
}

/// No interview came of what was just done, and new work still goes on the goal.
fn works_as_before(h: &Hub) {
    let written = serde_json::to_value(h.state.goals["goal:a"].course()).unwrap();
    assert_eq!(written["state"], "none", "{written}");
    let held = h
        .state
        .refuses_holding("goal:a", "task:p/1", Some(ROOT), false);
    assert_eq!(held, None);
}

#[test]
fn the_persons_accept_of_a_working_goals_words_starts_no_interview() {
    let mut h = working_goal();
    let accept = json!({"do": "accept", "goal": "goal:a", "version": 1});
    press(&mut h, "p1", now(), accept).unwrap();
    works_as_before(&h);
}

#[test]
fn a_reword_with_accept_of_a_working_goal_starts_no_interview() {
    let mut h = working_goal();
    let reword = json!({"do": "reword", "goal": "goal:a", "on": 1, "text": "other words",
        "why": "w", "accept": true});
    press(&mut h, "p1", now(), reword).unwrap();
    assert_eq!(h.state.goals["goal:a"].words.version, 2);
    works_as_before(&h);
}

#[test]
fn a_second_goal_created_of_a_working_goals_id_starts_no_interview() {
    let mut h = working_goal();
    says(&mut h, ROOT, created(false));
    works_as_before(&h);
}

#[test]
fn a_proposed_goal_the_person_accepts_begins_with_its_interview() {
    let mut h = hub();
    h.state.stages_off = false;
    says(&mut h, ROOT, created(true));
    let accept = json!({"do": "accept", "goal": "goal:a", "version": 1});
    press(&mut h, "p1", now(), accept).unwrap();
    let written = serde_json::to_value(h.state.goals["goal:a"].course()).unwrap();
    assert_eq!(written["at"]["stage"], "placed", "{written}");
}

/// "Start without questions" at a Start new text is kept by the text. With the switch off the
/// press is refused.
#[test]
fn a_start_without_questions_is_pressed_and_refused_with_the_switch_off() {
    let mut h = hub();
    let press_it = json!({"do": "no-questions", "start": "01TEXT"});
    let no = why(press(&mut h, "p1", now(), press_it.clone()));
    assert!(no.contains("does not write"), "{no}");
    h.state.stages_off = false;
    press(&mut h, "p2", now(), press_it).unwrap();
    assert!(h.state.no_questions.contains("01TEXT"));
}

/// A Start new text with `tasks` given for it.
fn sent(h: &mut Hub, tasks: &[&str]) {
    let work = json!({ "text": "A", "since": now(), "agents": {
        LEAD: { "by": ROOT, "is_new": false, "tasks": tasks } } });
    let work = serde_json::from_value(work).unwrap();
    h.state.given_work.insert("given".into(), work);
}

fn moved(to: Value) -> Value {
    json!({"do": "given", "given": "given", "to": to})
}

#[test]
fn the_work_of_a_sent_text_moves_and_the_goal_it_made_is_dropped() {
    let mut h = hub();
    sent(&mut h, &[]);
    lead_says(&mut h, created(false));
    let other = Known::GoalCreated(GoalCreated {
        goal: "goal:b".into(),
        project: "project:p".into(),
        text: "B".into(),
        known: None,
        proposed: false,
    });
    lead_says(&mut h, other);
    let to_b = moved(json!({"goal": "goal:b"}));
    assert_eq!(
        why(press(&mut h, "p1", now(), to_b.clone())),
        "No task has been made of it yet"
    );
    h.state.goals.get_mut("goal:a").unwrap().start = Some("given".into());
    task(&mut h, "task:p/1");
    task(&mut h, "task:p/2");
    sent(&mut h, &["task:p/1"]);
    for (i, t) in ["task:p/1", "task:p/2"].iter().enumerate() {
        let put = json!({"do": "task", "task": t, "goal": "goal:a"});
        press(&mut h, &format!("put{i}"), now(), put).unwrap();
    }
    let refused = why(press(&mut h, "p2", now(), to_b.clone()));
    assert!(refused.contains("task:p/2"), "{refused}");
    assert_eq!(under(&h, "task:p/1").as_deref(), Some("goal:a"));
    let off = json!({"do": "task", "task": "task:p/2"});
    press(&mut h, "p3", now(), off).unwrap();
    press(&mut h, "p4", now(), to_b).unwrap();
    assert_eq!(under(&h, "task:p/1").as_deref(), Some("goal:b"));
    assert!(matches!(
        h.state.goals["goal:a"].phase(),
        GoalPhase::Dropped { .. }
    ));
    let new = moved(json!({"new": "project:q"}));
    let answer = press(&mut h, "p5", now(), new).unwrap();
    assert_eq!(answer["said"], "coordinator");
    let (goal, made) = h.state.goal_of_given("given").unwrap();
    assert!(made);
    assert_eq!(under(&h, "task:p/1").as_deref(), Some(goal));
    assert_eq!(h.state.goals[goal].words.text, "A");
    press(&mut h, "p6", now(), moved(json!("none"))).unwrap();
    assert_eq!(under(&h, "task:p/1"), None);
}

#[test]
fn the_work_of_a_text_whose_goal_is_reached_stays() {
    let mut h = hub();
    lead_says(&mut h, created(false));
    sent(&mut h, &[]);
    h.state.goals.get_mut("goal:a").unwrap().start = Some("given".into());
    let close = json!({"do": "close", "goal": "goal:a", "outcome": "reached"});
    press(&mut h, "p1", now(), close).unwrap();
    let refused = why(press(
        &mut h,
        "p2",
        now(),
        moved(json!({"new": "project:q"})),
    ));
    assert_eq!(refused, "goal:a is reached");
}

#[test]
fn a_text_with_no_task_is_not_lost_when_it_is_moved() {
    let mut h = hub();
    sent(&mut h, &[]);
    lead_says(&mut h, created(false));
    let other = Known::GoalCreated(GoalCreated {
        goal: "goal:b".into(),
        project: "project:p".into(),
        text: "B".into(),
        known: None,
        proposed: false,
    });
    lead_says(&mut h, other);
    h.state.goals.get_mut("goal:a").unwrap().start = Some("given".into());
    for (i, to) in [json!({"goal": "goal:b"}), json!({"new": "project:p"})]
        .into_iter()
        .enumerate()
    {
        let refused = why(press(&mut h, &format!("p{i}"), now(), moved(to)));
        assert_eq!(refused, "No task has been made of it yet");
    }
    press(&mut h, "p2", now(), moved(json!({"new": "project:q"}))).unwrap();
    let (goal, _) = h.state.goal_of_given("given").unwrap();
    assert_eq!(h.state.goals[goal].project, "project:q");
    assert_eq!(h.state.goals[goal].words.text, "A");
    press(&mut h, "p3", now(), moved(json!("none"))).unwrap();
}

/// `task` ends: its owner reports it done.
fn finished(h: &mut Hub, task: &str) {
    for body in [
        json!({"type": "task.assigned", "data": {"agent": LEAD}}),
        json!({"type": "task.state", "data": {"state": "completed"}}),
    ] {
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: LEAD.into(),
        };
        let mut e = Envelope::new(actor, "project:p", serde_json::from_value(body).unwrap());
        e.ts = now();
        e.task = Some(task.into());
        h.append_all(vec![checked(e).unwrap()]).unwrap();
    }
    assert!(h.state.tasks[task].state().is_terminal());
}

#[test]
fn a_text_with_a_finished_task_still_moves() {
    for done in [1, 2] {
        let mut h = hub();
        sent(&mut h, &["task:p/1", "task:p/2"]);
        // A chat's text stays in the state when its tasks have ended; a board one, as long as
        // its tell is held.
        h.state.given_work.get_mut("given").unwrap().chat = Some("c".into());
        lead_says(&mut h, created(false));
        let other = Known::GoalCreated(GoalCreated {
            goal: "goal:b".into(),
            project: "project:p".into(),
            text: "B".into(),
            known: None,
            proposed: false,
        });
        lead_says(&mut h, other);
        h.state.goals.get_mut("goal:a").unwrap().start = Some("given".into());
        for t in ["task:p/1", "task:p/2"] {
            task(&mut h, t);
            let put = json!({"do": "task", "task": t, "goal": "goal:a"});
            press(&mut h, t, now(), put).unwrap();
        }
        for t in ["task:p/1", "task:p/2"].iter().take(done) {
            finished(&mut h, t);
        }
        let to_b = press(&mut h, "p1", now(), moved(json!({"goal": "goal:b"})));
        if done == 2 {
            let why = why(to_b);
            assert_eq!(
                why,
                "every task made of it has ended: there is nothing to move"
            );
            continue;
        }
        to_b.unwrap();
        assert_eq!(under(&h, "task:p/2").as_deref(), Some("goal:b"));
        assert_eq!(under(&h, "task:p/1").as_deref(), Some("goal:a"));
        assert!(h.state.goals["goal:a"].phase().ended());
        // The finished task stays behind: the sent text is under where its open one is.
        assert_eq!(h.state.goal_of_given("given"), Some(("goal:b", false)));
        press(&mut h, "p2", now(), moved(json!("none"))).unwrap();
        assert_eq!(under(&h, "task:p/2"), None);
        assert_eq!(h.state.goal_of_given("given"), None);
        press(&mut h, "p3", now(), moved(json!({"goal": "goal:b"}))).unwrap();
        assert_eq!(h.state.goal_of_given("given"), Some(("goal:b", false)));
    }
}

#[test]
fn the_book_has_what_was_written_before_it_was_read_and_after() {
    let mut h = hub();
    let note = |words: &str| {
        Known::DecisionNoted(crate::event::DecisionNoted {
            words: words.into(),
            question: None,
            goal: Some("goal:a".into()),
            said: "chat".into(),
            corrects: None,
            changes: None,
            standing: None,
            quoted: None,
        })
    };
    let state = h.state.clone();
    lead_says(&mut h, created(false));
    let before = lead_says(&mut h, note("before"));
    assert!(h.book.get().is_none());
    h.take_book(state, Default::default(), None).unwrap();
    let after = lead_says(&mut h, note("after"));
    let book = h.book.get().unwrap();
    assert!(book.holds(&before) && book.holds(&after));
}

#[test]
fn a_note_is_struck_taken_back_and_cleared_by_a_press() {
    let mut h = hub();
    let state = h.state.clone();
    lead_says(&mut h, created(false));
    let note = lead_says(
        &mut h,
        Known::DecisionNoted(crate::event::DecisionNoted {
            words: "yes".into(),
            question: None,
            goal: Some("goal:a".into()),
            said: "chat".into(),
            corrects: None,
            changes: None,
            standing: None,
            quoted: None,
        }),
    );
    let strike = json!({"do": "strike", "note": note});
    assert_eq!(
        why(press(&mut h, "p0", now(), strike.clone())),
        "reading the log"
    );
    h.take_book(state, Default::default(), None).unwrap();
    press(&mut h, "p1", now(), strike.clone()).unwrap();
    assert!(!h.book.get().unwrap().holds(&note));
    assert!(h.cleared_notes().contains(&note));
    why(press(&mut h, "p2", now(), strike));
    let entry = h.book.get().unwrap().entries[&note].standing.clone();
    let crate::state::decisions::Standing::Struck { strike, .. } = entry else {
        panic!("{entry:?}");
    };
    let undo = json!({"do": "undo", "strike": strike});
    press(&mut h, "p3", now(), undo.clone()).unwrap();
    assert!(h.book.get().unwrap().holds(&note));
    why(press(&mut h, "p4", now(), undo));
    let told: Vec<&str> = (h.state.mail.values()).map(|m| m.msg.to.as_str()).collect();
    assert_eq!(told, [LEAD, LEAD]);
    press(&mut h, "p5", now(), json!({"do": "seen", "notes": [note]})).unwrap();
    why(press(
        &mut h,
        "p6",
        now(),
        json!({"do": "seen", "notes": ["x"]}),
    ));
    // What is right goes to who wrote it down, and only for a note said to be wrong.
    let tell = json!({"do": "tell", "note": note, "words": "only for firms"});
    why(press(&mut h, "p7", now(), tell.clone()));
    let strike = json!({"do": "strike", "note": note});
    let struck = press(&mut h, "p8", now(), strike).unwrap();
    assert!(struck["strike"].is_string(), "{struck}");
    assert_eq!(struck["told"], json!([LEAD]));
    for (id, words) in [("p9", " ".to_string()), ("p9b", "a".repeat(501))] {
        let refused = json!({"do": "tell", "note": note, "words": words});
        why(press(&mut h, id, now(), refused));
    }
    let answer = press(&mut h, "p10", now(), tell).unwrap();
    assert_eq!(answer["told"], json!([LEAD]));
    let last = h.state.mail.values().map(|m| &m.msg);
    let told: Vec<_> = last.filter(|m| m.text.contains("only for firms")).collect();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].to, LEAD);
}

#[test]
fn an_answer_is_marked_and_the_person_settles_it() {
    let mut h = hub();
    let state = h.state.clone();
    let raised = json!({"type": "ask.raised", "data": {"question": "q"}});
    let actor = crate::event::Actor {
        kind: crate::event::ActorKind::Agent,
        id: LEAD.into(),
    };
    let mut e = Envelope::new(actor, "project:p", serde_json::from_value(raised).unwrap());
    e.task = Some("task:p/1".into());
    let ask = h.append(checked(e).unwrap()).unwrap().id;
    let answered = json!({"type": "ask.answered", "data": {"answer": "what?", "msg": ask}});
    let e = event(
        "project:p",
        now(),
        serde_json::from_value(answered).unwrap(),
        Some(&ask),
    );
    let answer = h.append_all(vec![checked(e).unwrap()]).unwrap().id;
    let mark = |h: &mut Hub, decision| {
        let body = Known::AnswerMarked(crate::event::AnswerMarked { decision });
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: LEAD.into(),
        };
        let mut e = Envelope::new(actor, "project:p", body);
        e.re = Some(answer.clone());
        h.refuses_mark(&e)
            .map(|()| h.append(checked(e).unwrap()).unwrap())
    };
    let press_it = json!({"do": "is-decision", "answer": answer});
    assert!(mark(&mut h, false).is_err(), "the book is not read yet");
    h.take_book(state, Default::default(), None).unwrap();
    assert_eq!(
        why(press(&mut h, "p1", now(), press_it.clone())),
        "it is a decision already"
    );
    mark(&mut h, false).unwrap();
    press(&mut h, "p2", now(), press_it).unwrap();
    assert!(h.book.get().unwrap().holds(&answer));
    let Err(Reject::Conflict(refused)) = mark(&mut h, false) else {
        panic!("the person settled it");
    };
    assert_eq!(
        refused,
        "the operator has said which it is: only they change it"
    );
}

#[test]
fn a_note_is_refused_with_the_reason_and_a_retry_gets_its_id() {
    let mut h = hub();
    let state = h.state.clone();
    lead_says(&mut h, created(false));
    h.take_book(state, Default::default(), None).unwrap();
    let note = |words: &str, said: &str| {
        Known::DecisionNoted(crate::event::DecisionNoted {
            words: words.into(),
            question: None,
            goal: Some("goal:a".into()),
            said: said.into(),
            corrects: None,
            changes: None,
            standing: None,
            quoted: None,
        })
    };
    let envelope = |body| {
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: LEAD.into(),
        };
        Envelope::new(actor, "project:p", body)
    };
    let id = lead_says(&mut h, note("yes", "chat"));
    let retry = h.refuses_note(&envelope(note("yes", "chat"))).unwrap();
    assert_eq!(retry, Some(id.clone()));
    let strike = json!({"do": "strike", "note": id});
    press(&mut h, "p1", now(), strike).unwrap();
    for (body, why) in [
        (note("yes", "chat"), "Undo is the way back"),
        (note("no", "nowhere"), "is no text the person sent"),
    ] {
        let Err(Reject::Conflict(refused)) = h.refuses_note(&envelope(body)) else {
            panic!("taken");
        };
        assert!(refused.contains(why), "{refused}");
    }
}

#[test]
fn a_refusal_names_the_note_in_the_way_and_a_goals_lead_hears_of_a_chat_answer() {
    assert_eq!(
        said("struck out", "yes", true, true),
        "the operator struck out what you wrote down as theirs: \"yes\""
    );
    let mut h = hub();
    let state = h.state.clone();
    lead_says(&mut h, created(false));
    h.take_book(state, Default::default(), None).unwrap();
    let note = |words: &str, changes: Option<String>| {
        Known::DecisionNoted(crate::event::DecisionNoted {
            words: words.into(),
            question: None,
            goal: Some("goal:a".into()),
            said: "chat".into(),
            corrects: None,
            changes,
            standing: None,
            quoted: None,
        })
    };
    let first = lead_says(&mut h, note("one", None));
    let second = lead_says(&mut h, note("two", Some(first.clone())));
    let refused = why(press(
        &mut h,
        "p1",
        now(),
        json!({"do": "strike", "note": first}),
    ));
    // A person's press quotes the note in the way, and names no id.
    assert!(
        refused.contains("\"two\"") && !refused.contains(&second),
        "{refused}"
    );
    let long = "é日🙂".repeat(100);
    let third = lead_says(&mut h, note(&long, Some(second)));
    let strike = json!({"do": "strike", "note": first});
    let refused = why(press(&mut h, "p2", now(), strike));
    let quoted: String = long.chars().take(80).collect();
    let end = format!(": \"{quoted}…\" holds in its place");
    assert!(refused.ends_with(&end), "{refused}");
    let book = h.book().unwrap();
    assert!(book.in_the_way(&first, true).unwrap().contains(&third));
    assert_eq!(book.in_the_way(&third, true), None);
}

#[test]
fn a_book_that_failed_says_so_where_the_decisions_would_stand() {
    let mut h = hub();
    lead_says(&mut h, created(false));
    let shown = |h: &Hub| {
        let board = serde_json::to_value(h.goals_board(now())).unwrap();
        let page = serde_json::to_value(h.goal_page("goal:a", now()).unwrap()).unwrap();
        [board, page].map(|v| v.get("decisionsFailed").cloned())
    };
    assert_eq!(shown(&h), [None, None]);
    h.book_failed("no file".into());
    let said = Some(json!("the decisions cannot be read: no file"));
    assert_eq!(shown(&h), [said.clone(), said]);
}

/// The fleet of the view's tests over a log on disk, the book read; `closed` then holds commits.
fn held_bed() -> crate::hub::commit::tests::Bed {
    let bed = crate::hub::commit::tests::bed();
    let mut h = bed.hub.lock().unwrap();
    h.state = Log::new().s;
    let state = h.state.clone();
    h.take_book(state, Default::default(), None).unwrap();
    drop(h);
    bed
}

/// #2649: the book is a check, so it is fed at the fold: of two strikes, or two marks, that
/// exclude each other, the second sees the first while it waits for its commit.
#[tokio::test]
async fn the_second_of_two_strikes_or_marks_is_refused_while_the_first_waits() {
    let bed = held_bed();
    let mut h = bed.hub.lock().unwrap();
    lead_says(&mut h, created(false));
    let note = lead_says(
        &mut h,
        Known::DecisionNoted(crate::event::DecisionNoted {
            words: "yes".into(),
            question: None,
            goal: Some("goal:a".into()),
            said: "chat".into(),
            corrects: None,
            changes: None,
            standing: None,
            quoted: None,
        }),
    );
    bed.closed.store(true, std::sync::atomic::Ordering::SeqCst);
    let strike = json!({"do": "strike", "note": note});
    press(&mut h, "p1", now(), strike.clone()).unwrap();
    why(press(&mut h, "p2", now(), strike));
    assert!(!h.store.waiting().is_empty());
    drop(h);
    bed.closed.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// #2649: what the hub remembers beside the state falls with a failed commit: the press is
/// taken again, not answered as written already.
#[tokio::test]
async fn a_press_whose_commit_failed_is_taken_again() {
    use std::sync::atomic::Ordering;
    let bed = held_bed();
    proposed_goal(&mut bed.hub.lock().unwrap());
    while !bed.hub.lock().unwrap().store.waiting().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    bed.closed.store(true, Ordering::SeqCst);
    bed.fail.store(true, Ordering::SeqCst);
    {
        let mut h = bed.hub.lock().unwrap();
        press(&mut h, "p1", now(), not_a_goal()).unwrap();
        assert_eq!(h.goal_presses.taken.len(), 1);
        // Something for the commit that fails: a held close writes nothing yet.
        h.clear_notes(&["x".into()]).unwrap();
    }
    bed.closed.store(false, Ordering::SeqCst);
    while bed.hub.lock().unwrap().progress.borrow().failed == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    bed.fail.store(false, Ordering::SeqCst);
    crate::hub::commit::tests::until_open(&bed).await;
    let mut h = bed.hub.lock().unwrap();
    assert!(h.goal_presses.taken.is_empty());
    // A held close is no event: the person was answered, and it stays.
    assert_eq!(h.goal_presses.held.len(), 1);
    // The fleet of this test is in no log, so the rebuilt state may refuse it: not as a
    // press written already.
    let again = press(&mut h, "p1", now(), not_a_goal());
    assert!(!matches!(&again, Ok(a) if a.get("duplicate").is_some()));
}

/// A question of a worker that `decider` answered, in a project whose lead is `lead`.
fn a_leads_answer(h: &mut Hub, decider: &str, lead: Option<&str>) -> String {
    let actor = |id: &str| crate::event::Actor {
        kind: crate::event::ActorKind::Agent,
        id: id.into(),
    };
    let raised = json!({ "question": "Keep the old form", "addressee": decider });
    let body = Known::AskRaised(serde_json::from_value(raised).unwrap());
    let worker = actor("agent:h/s/w");
    let mut e = Envelope::new(worker, "project:p", body).task("task:p/1");
    e.ts = now();
    let ask = e.id.clone();
    h.append_all(vec![checked(e).unwrap()]).unwrap();
    let answered = json!({ "answer": "yes", "msg": "m" });
    let body = Known::AskAnswered(serde_json::from_value(answered).unwrap());
    let mut e = Envelope::new(actor(decider), "project:p", body);
    (e.ts, e.re) = (now(), Some(ask.clone()));
    h.append_all(vec![checked(e).unwrap()]).unwrap();
    if let Some(lead) = lead {
        h.state
            .project_leads
            .insert("project:p".into(), lead.into());
    }
    ask
}

#[test]
fn a_leads_decision_is_claimed_once_and_those_who_made_it_hear() {
    let mut h = hub();
    let ask = a_leads_answer(&mut h, LEAD, Some(ROOT));
    assert!(
        h.press_claim(&ask, None, "p1", now(), false).is_err(),
        "off"
    );
    let got = h.press_claim(&ask, None, "p1", now(), true).unwrap();
    assert_eq!(got["told"], json!([LEAD, ROOT]));
    let AskState::Answered(kept) = &h.state.asks[&ask] else {
        panic!("answered");
    };
    assert_eq!(kept.claimed_at, Some(now()));
    let heard = h.state.mail.values();
    let heard: Vec<_> = (heard.filter(|m| m.msg.reference == format!("{PRESS_REF}p1")))
        .map(|m| (m.msg.kind.as_str(), m.msg.text.as_str()))
        .collect();
    assert_eq!(heard.len(), 2);
    assert_eq!(heard[0].0, "DECIDE");
    // Who was told stands on the answer, tied by the tells' `re`.
    assert_eq!(kept.claimed_to, [LEAD, ROOT]);
    assert_eq!(kept.claimed_words, None);
    assert!(heard[0].1.contains("Leave it as you decided"), "{heard:?}");
    assert!(
        heard[0]
            .1
            .contains("theirs to make: Keep the old form. Leave"),
        "{heard:?}"
    );
    assert_eq!(
        why(h.press_claim(&ask, None, "p2", now(), true)),
        "you said that of this decision already"
    );
    assert_eq!(
        why(h.press_claim("unknown", None, "p3", now(), true)),
        "this answer is not kept any more"
    );
}

#[test]
fn a_claims_words_reach_the_lead_and_stay_on_the_answer() {
    let mut h = hub();
    let ask = a_leads_answer(&mut h, LEAD, None);
    let long = "x".repeat(MAX_WORDS + 1);
    let refused = why(h.press_claim(&ask, Some(&long), "p0", now(), true));
    assert!(
        refused.contains("say it shorter and press Send"),
        "{refused}"
    );
    h.press_claim(&ask, Some(" Say Order and pay. "), "p1", now(), true)
        .unwrap();
    let AskState::Answered(kept) = &h.state.asks[&ask] else {
        panic!("answered");
    };
    assert_eq!(kept.claimed_words.as_deref(), Some("Say Order and pay."));
    assert_eq!(kept.claimed_to, [LEAD]);
    let mut heard = h.state.mail.values().map(|m| m.msg.text.as_str());
    assert!(heard.any(|t| t.contains("What they want: Say Order and pay.")));
}

#[test]
fn a_decider_who_is_gone_is_passed_over_and_the_coordinator_hears_last() {
    let gone = "agent:h/s/gone";
    for (lead, told) in [
        (Some(ROOT), ROOT),
        (None, crate::event::COORDINATOR),
        (Some(gone), crate::event::COORDINATOR),
    ] {
        let mut h = hub();
        let ask = a_leads_answer(&mut h, gone, lead);
        let got = h.press_claim(&ask, None, "p1", now(), true).unwrap();
        assert_eq!(got["told"], json!([told]), "{lead:?}");
    }
}

fn persons(h: &Hub) -> Vec<String> {
    let all = h
        .store
        .of_types(&["lead.project", "project.ordered"], 0, "", 100);
    let all = all.unwrap();
    assert!(
        all.iter()
            .all(|(_, e)| e.actor.id == crate::event::BOARD_ACTOR)
    );
    all.into_iter()
        .map(|(_, e)| serde_json::to_value(e).unwrap()["data"].to_string())
        .collect()
}

#[test]
fn the_person_names_who_leads_a_project_and_nobody_again() {
    let mut h = hub();
    proposed_goal(&mut h);
    let off = h.press_lead("project:p", Some(LEAD), "p0", now(), false);
    assert_eq!(why(off), "this release does not write that yet");
    for (project, lead, refused) in [
        ("project:p", "agent:h/s/worker", "has no lead's role"),
        ("project:p", "agent:h/s/ghost", "the hub knows no agent"),
        ("other", LEAD, "the hub has no such project"),
    ] {
        let got = why(h.press_lead(project, Some(lead), "p0", now(), true));
        assert!(got.contains(refused), "{got}");
    }
    assert!(persons(&h).is_empty(), "a refused press writes nothing");
    let got = h.press_lead("project:p", Some(LEAD), "p1", now(), true);
    assert_eq!(got.unwrap()["told"], json!([LEAD]));
    assert_eq!(h.state.project_lead("project:p").as_deref(), Some(LEAD));
    h.press_lead("project:p", Some(LEAD), "p2", now(), true)
        .unwrap();
    assert_eq!(persons(&h).len(), 1, "it is so already");
    let other = "agent:h/s/idle";
    let got = h.press_lead("project:p", Some(other), "p3", now(), true);
    assert_eq!(got.unwrap()["told"], json!([other, LEAD]));
    let got = h.press_lead("project:p", None, "p4", now(), true);
    assert_eq!(got.unwrap()["told"], json!([other]));
    assert_eq!(h.state.project_lead("project:p"), None);
    assert_eq!(persons(&h).len(), 3);
    let heard = |press: &str| {
        let mail = h.state.mail.values();
        mail.filter(|m| m.msg.reference == format!("{PRESS_REF}{press}"))
            .map(|m| (m.msg.kind.clone(), m.msg.to.clone(), m.msg.text.clone()))
            .collect::<Vec<_>>()
    };
    let named = heard("p1");
    assert_eq!(
        (named[0].0.as_str(), named[0].1.as_str()),
        ("FYI", LEAD),
        "{named:?}"
    );
    assert_eq!(
        named[0].2,
        "the operator named you to lead the project project:p: its leads' questions come to \
         you, and you check its new goals before the operator's yes"
    );
    let replaced = heard("p4");
    assert_eq!(
        replaced[0].2,
        "the operator named nobody to lead the project project:p in your place"
    );
}

/// Saved as the window opened, on a lead who is gone: nothing to refuse.
#[test]
fn a_gone_lead_saved_unchanged_is_not_refused() {
    let mut h = hub();
    proposed_goal(&mut h);
    let gone = "agent:h/s/ghost";
    (h.state.project_leads).insert("project:p".into(), gone.into());
    h.press_lead("project:p", Some(gone), "p1", now(), true)
        .unwrap();
    assert!(persons(&h).is_empty());
    let got = h.press_lead("project:p", None, "p2", now(), true).unwrap();
    assert_eq!(got["told"], json!([]), "the one gone hears nothing");
}

#[test]
fn a_saved_order_of_projects_holds_in_the_queue_whatever_the_rows_do() {
    let mut h = hub();
    for p in ["a", "b", "c"] {
        let body = Known::GoalCreated(GoalCreated {
            goal: format!("goal:{p}"),
            project: p.into(),
            text: "A".into(),
            known: None,
            proposed: false,
        });
        says(&mut h, ROOT, body);
        let task = format!("task:{p}/1");
        let created = json!({ "title": p });
        let body = Known::TaskCreated(serde_json::from_value(created).unwrap());
        says_of(&mut h, ROOT, &task, body);
        let under = Known::TaskGoalSet(crate::event::TaskGoalSet {
            goal: Some(format!("goal:{p}")),
        });
        says_of(&mut h, ROOT, &task, under);
    }
    let shown = |h: &Hub| board(&h.state, &Default::default(), None, now()).order;
    // The projects as the queue ranks their tasks.
    let queued = |h: &Hub| {
        let places = crate::priority::places(&h.state);
        let mut all: Vec<(usize, String)> = (places.iter())
            .map(|(task, (at, _))| (*at, task[5..task.len() - 2].to_string()))
            .collect();
        all.sort();
        all.into_iter().map(|(_, p)| p).collect::<Vec<_>>()
    };
    let was = shown(&h);
    let named = |order: &[usize]| order.iter().map(|i| was[*i].clone()).collect::<Vec<_>>();
    let off = h.press_order(&named(&[1, 0, 2]), now(), false);
    assert_eq!(why(off), "this release does not write that yet");
    let fewer = h.press_order(&named(&[1, 0]), now(), true);
    assert_eq!(why(fewer), "the projects changed; look again");
    // Saved as it stands: what nobody placed is placed, all but the last.
    h.press_order(&named(&[0, 1, 2]), now(), true).unwrap();
    assert_eq!(persons(&h).len(), 2);
    h.press_order(&named(&[0, 1, 2]), now(), true).unwrap();
    assert_eq!(persons(&h).len(), 2, "it is so already");
    for order in [[1, 0, 2], [2, 1, 0], [0, 2, 1], [1, 2, 0]] {
        h.press_order(&named(&order), now(), true).unwrap();
        assert_eq!(shown(&h), named(&order));
        assert_eq!(queued(&h), named(&order));
    }
    // A question for the person ranks its row first; the saved order stays.
    let last = named(&[0])[0].clone();
    let ask = json!({ "question": "which?" });
    let ask = Known::AskRaised(serde_json::from_value(ask).unwrap());
    says_of(&mut h, ROOT, &format!("task:{last}/1"), ask);
    assert_eq!(shown(&h), named(&[1, 2, 0]));
    assert_eq!(queued(&h), named(&[1, 2, 0]));
}

/// Written as the person only from a signed-in board: a command of an agent writes through
/// `/events`, which takes no person's event, and the board takes no other token.
#[tokio::test]
async fn nobody_but_a_signed_in_board_writes_a_lead_or_an_order_as_the_person() {
    let dir = tempfile::tempdir().unwrap();
    let table = dir.path().join("hub-tokens");
    std::fs::write(&table, "host:a hosttok\nagent:a agenttok\n").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let tokens = crate::hub::Tokens::load("tok".into(), &table).unwrap();
    let app = crate::hub::scoped_router(hub(), tokens);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::new();

    for (kind, data) in [
        ("lead.project", json!({"project": "p", "lead": LEAD})),
        ("project.ordered", json!({"project": "p"})),
        ("proposal.accepted", json!({"proposal": "one"})),
        ("proposal.declined", json!({"proposal": "one"})),
    ] {
        let mut e = json!({"id": crate::event::new_id(), "v": 1, "ts": now(), "type": kind,
            "actor": {"kind": "human", "id": crate::event::BOARD_ACTOR},
            "project": "p", "data": data});
        // The shared token too: the hub's own computer has it.
        for token in ["tok", "hosttok", "agenttok"] {
            e["id"] = json!(crate::event::new_id());
            let sent = http.post(format!("{base}/events")).bearer_auth(token);
            let got = sent.json(&e).send().await.unwrap().status();
            assert_eq!(got, 403, "{kind} with {token}");
        }
    }
    for press in [
        json!({"press": "p1", "do": "lead", "project": "p", "lead": LEAD}),
        json!({"press": "p2", "do": "order", "projects": ["p"]}),
        json!({"press": "p3", "do": "proposal", "proposal": "one", "accept": true}),
        json!({"press": "p4", "do": "place", "goal": "goal:a", "up": true, "past": "goal:b"}),
    ] {
        let post = || http.post(format!("{base}/board/goals")).json(&press);
        assert_eq!(post().send().await.unwrap().status(), 401, "no sign-in");
        let wrong = post().bearer_auth("wrong").send().await.unwrap();
        assert_eq!(wrong.status(), 401);
        for token in ["hosttok", "agenttok"] {
            let got = post().bearer_auth(token).send().await.unwrap().status();
            assert_eq!(got, 403, "{token}");
        }
    }
    // The models are written to a file, not to the log: for the same ones alone.
    let models = json!({"project": "p", "roles": {"goal-lead": "strong"}});
    let post = || {
        let url = format!("{base}/board/goals/rules/models");
        http.post(url).json(&models)
    };
    assert_eq!(post().send().await.unwrap().status(), 401);
    for token in ["hosttok", "agenttok"] {
        let got = post().bearer_auth(token).send().await.unwrap().status();
        assert_eq!(got, 403, "{token}");
    }
    // A row's Save opens a pull request and records the yes: the same ones, and not yet.
    let row = json!({"project": "p", "key": "user_sees", "who": "lead"});
    let post = || {
        http.post(format!("{base}/board/goals/rules/save"))
            .json(&row)
    };
    assert_eq!(post().send().await.unwrap().status(), 401);
    for token in ["hosttok", "agenttok"] {
        let got = post().bearer_auth(token).send().await.unwrap().status();
        assert_eq!(got, 403, "{token}");
    }
}

/// Goals `a`, `b` and `c`, each in a project of its own, `a` with three tasks nobody has begun.
fn ordered() -> Hub {
    let mut h = hub();
    for p in ["a", "b", "c"] {
        let body = Known::GoalCreated(GoalCreated {
            goal: format!("goal:{p}"),
            project: p.into(),
            text: p.into(),
            known: None,
            proposed: false,
        });
        says(&mut h, ROOT, body);
    }
    for n in ["1", "2", "3"] {
        let task = format!("task:a/{n}");
        let body = Known::TaskCreated(serde_json::from_value(json!({ "title": n })).unwrap());
        says_of(&mut h, ROOT, &task, body);
        let under = Known::TaskGoalSet(crate::event::TaskGoalSet {
            goal: Some("goal:a".into()),
        });
        says_of(&mut h, ROOT, &task, under);
    }
    h
}

/// The goals as "In order" lists them, and the first one's tasks nobody has begun.
fn listed(h: &Hub) -> (Vec<String>, Vec<String>) {
    let view = serde_json::to_value(board(&h.state, &Default::default(), None, now())).unwrap();
    let goals = view["inOrder"]["goals"].as_array().unwrap();
    let id = |x: &Value| x["id"].as_str().unwrap().to_string();
    let a = goals.iter().find(|g| g["id"] == "goal:a").unwrap();
    (
        goals.iter().map(id).collect(),
        a["free"].as_array().unwrap().iter().map(id).collect(),
    )
}

fn place(
    h: &mut Hub,
    n: u32,
    what: &str,
    id: &str,
    up: bool,
    past: &str,
) -> Result<Value, Refused> {
    let mut action = json!({"do": "place", "up": up, "past": past});
    action[what] = json!(id);
    press(h, &format!("press-{n}"), now(), action)
}

fn written(h: &Hub) -> Vec<crate::event::Event> {
    let all = h
        .store
        .of_types(&["goal.ordered", "task.ordered"], 0, "", 100);
    all.unwrap().into_iter().map(|(_, e)| e).collect()
}

#[test]
fn an_arrow_moves_one_row_past_the_one_the_page_showed_beside_it() {
    let mut h = ordered();
    let (goals, tasks) = listed(&h);
    assert_eq!(goals, ["goal:a", "goal:b", "goal:c"]);
    assert_eq!(tasks, ["task:a/1", "task:a/2", "task:a/3"]);
    place(&mut h, 1, "goal", "goal:c", true, "goal:b").unwrap();
    assert_eq!(listed(&h).0, ["goal:a", "goal:c", "goal:b"]);
    place(&mut h, 2, "goal", "goal:a", false, "goal:c").unwrap();
    assert_eq!(listed(&h).0, ["goal:c", "goal:a", "goal:b"]);
    // Down with one row left below: that one is written above instead.
    place(&mut h, 3, "goal", "goal:a", false, "goal:b").unwrap();
    assert_eq!(listed(&h).0, ["goal:c", "goal:b", "goal:a"]);
    place(&mut h, 4, "task", "task:a/1", false, "task:a/2").unwrap();
    assert_eq!(listed(&h).1, ["task:a/2", "task:a/1", "task:a/3"]);
    place(&mut h, 5, "task", "task:a/1", false, "task:a/3").unwrap();
    assert_eq!(listed(&h).1, ["task:a/2", "task:a/3", "task:a/1"]);
    place(&mut h, 6, "task", "task:a/1", true, "task:a/3").unwrap();
    assert_eq!(listed(&h).1, ["task:a/2", "task:a/1", "task:a/3"]);
    let all = written(&h);
    assert_eq!(all.len(), 6);
    assert!(all.iter().all(|e| e.actor.id == crate::event::BOARD_ACTOR));
}

#[test]
fn an_arrow_on_an_old_page_moves_nothing() {
    let mut h = ordered();
    place(&mut h, 1, "task", "task:a/3", true, "task:a/2").unwrap();
    // The page that still shows 1, 2, 3: what it showed beside the row is not there.
    for (what, id, up, past) in [
        ("task", "task:a/2", true, "task:a/1"),
        ("task", "task:a/2", false, "task:a/3"),
        ("task", "task:a/1", true, "task:a/2"),
        ("task", "task:a/9", true, "task:a/1"),
        ("goal", "goal:a", true, "goal:b"),
        ("goal", "goal:c", false, "goal:b"),
    ] {
        let got = place(&mut h, 2, what, id, up, past);
        assert_eq!(
            why(got),
            "the order changed; look again",
            "{id} past {past}"
        );
    }
    assert_eq!(written(&h).len(), 1);
    assert_eq!(listed(&h).1, ["task:a/1", "task:a/3", "task:a/2"]);
}

#[test]
fn a_goal_arrow_does_not_cross_the_place_of_a_project() {
    let mut h = ordered();
    // One project placed, two not: those two share a place.
    let first = Known::ProjectOrdered(crate::event::ProjectOrdered {
        said: None,
        project: "b".into(),
        before: None,
    });
    the_person_says(&mut h, first);
    assert_eq!(listed(&h).0, ["goal:b", "goal:a", "goal:c"]);
    for (id, up, past) in [("goal:a", true, "goal:b"), ("goal:b", false, "goal:a")] {
        let got = place(&mut h, 1, "goal", id, up, past);
        let said = "projects stand in their own order first; change it there";
        assert_eq!(why(got), said);
    }
    assert!(written(&h).is_empty());
    place(&mut h, 2, "goal", "goal:c", true, "goal:a").unwrap();
    assert_eq!(listed(&h).0, ["goal:b", "goal:c", "goal:a"]);
}

#[test]
fn the_person_takes_or_turns_down_a_proposal_once() {
    let mut h = hub();
    for name in ["one", "two"] {
        let made = Known::ProposalMade(crate::event::ProposalMade {
            proposal: name.into(),
            project: "p".into(),
            text: "Cache the pages".into(),
            gain: None,
            cost: None,
        });
        says(&mut h, LEAD, made);
    }
    let waiting = |h: &Hub| {
        let board = board(&h.state, &Default::default(), None, now());
        serde_json::to_value(board).unwrap()["projects"][0]["proposals"].clone()
    };
    assert_eq!(
        waiting(&h),
        json!(2),
        "a project with proposals alone shows"
    );
    let start = |h: &mut Hub, name: &str, press: &str, on| {
        h.press_start(name, (None, None), press, now(), on)
    };
    let off = start(&mut h, "one", "p0", false);
    assert_eq!(why(off), "this release does not write that yet");
    let got = start(&mut h, "one", "p1", true).unwrap();
    assert_eq!(got["goal"], json!("goal:cache-the-pages"));
    assert_eq!(got["told"], json!([crate::event::COORDINATOR, LEAD]));
    h.press_no("two", "p2", now(), true).unwrap();
    assert_eq!(
        heard(&h, "p1"),
        [
            (
                crate::event::COORDINATOR.to_string(),
                "the operator started proposal one as goal:cache-the-pages in p: \"Cache \
                 the pages\". It is accepted: give it a lead, and ask for no further yes."
                    .to_string()
            ),
            (
                LEAD.to_string(),
                "the operator started your proposal one as goal:cache-the-pages in p. The \
                 coordinator gives it a lead."
                    .to_string()
            )
        ]
    );
    assert_eq!(
        heard(&h, "p2"),
        [(
            LEAD.to_string(),
            "the operator declined your proposal two \"Cache the pages\"".to_string()
        )]
    );
    // The goal has the person's yes: it is no goal that still waits for one.
    assert_eq!(
        *h.state.goals["goal:cache-the-pages"].phase(),
        GoalPhase::Open
    );
    assert!(matches!(
        &h.state.proposals["one"].state,
        WorkProposalState::Accepted { goal: Some(g), .. } if g == "goal:cache-the-pages"
    ));
    assert!(matches!(
        h.state.proposals["two"].state,
        WorkProposalState::Declined { .. }
    ));

    // The very press again, as after a restart: the person's own start.
    let retried = start(&mut h, "one", "p1", true).unwrap();
    assert_eq!(retried.get("already"), None);
    // Another screen presses it, with other words: the goal that is there, and nothing written.
    let words = (Some("Other words"), None);
    let again = h.press_start("one", words, "p3", now(), true).unwrap();
    assert_eq!(again["goal"], json!("goal:cache-the-pages"));
    assert_eq!(again["text"], json!("Cache the pages"));
    assert_eq!(again["already"], json!(true));
    assert_eq!(h.state.goals.len(), 1);
    let no = h.press_no("one", "p4", now(), true);
    assert_eq!(
        why(no),
        "this proposal is decided already: see \"Decided\" in its project"
    );
    let declined = start(&mut h, "two", "p5", true);
    assert_eq!(
        why(declined),
        "this proposal is decided already: see \"Decided\" in its project"
    );
    let unknown = start(&mut h, "three", "p6", true);
    assert_eq!(why(unknown), "there is no such proposal: reload the page");
}

fn heard(h: &Hub, press: &str) -> Vec<(String, String)> {
    let mail = h.state.mail.values();
    let mut heard: Vec<_> = mail
        .filter(|m| m.msg.reference == format!("{PRESS_REF}{press}"))
        .map(|m| (m.msg.to.clone(), m.msg.text.clone()))
        .collect();
    heard.sort_by_key(|(to, _)| to != crate::event::COORDINATOR);
    heard
}

/// A hub with the proposal `one` of `LEAD`.
fn proposed(text: &str) -> Hub {
    let mut h = hub();
    let made = Known::ProposalMade(crate::event::ProposalMade {
        proposal: "one".into(),
        project: "p".into(),
        text: text.into(),
        gain: None,
        cost: None,
    });
    says(&mut h, LEAD, made);
    h
}

#[test]
fn a_start_takes_the_persons_words_and_writes_nothing_where_they_cannot_be_a_goals() {
    let mut h = proposed("Cache the pages");
    let empty = h.press_start("one", (Some("  "), None), "p1", now(), true);
    assert_eq!(why(empty), "a goal needs words: write what should be true");
    let long = "x".repeat(100_000);
    let long = h.press_start("one", (Some(&long), None), "p2", now(), true);
    assert_eq!(
        why(long),
        "these words are too long for a goal: shorten them"
    );
    assert!(h.state.goals.is_empty());
    assert_eq!(h.state.proposals["one"].state, WorkProposalState::Made);
    let words = (Some(" Pages open at once "), Some("Under a second"));
    let got = h.press_start("one", words, "p3", now(), true).unwrap();
    let goal = &h.state.goals[got["goal"].as_str().unwrap()];
    assert_eq!(goal.words.text, "Pages open at once");
    assert_eq!(goal.words.known.as_deref(), Some("Under a second"));
    assert_eq!(goal.project, "p");
}

#[test]
fn a_start_is_undone_only_while_nobody_has_the_goal() {
    let mut h = proposed("Cache the pages");
    let not = h.press_unstart("one", "p0", now(), true);
    assert_eq!(why(not), "this proposal was not started as a goal");
    h.press_start("one", (None, None), "p1", now(), true)
        .unwrap();
    let off = h.press_unstart("one", "p2", now(), false);
    assert_eq!(why(off), "this release does not write that yet");
    let got = h.press_unstart("one", "p3", now(), true).unwrap();
    assert_eq!(got["goal"], json!("goal:cache-the-pages"));
    assert!(matches!(
        h.state.goals["goal:cache-the-pages"].phase(),
        GoalPhase::Dropped { .. }
    ));
    assert!(heard(&h, "p3")[0].1.contains("give it to nobody"));
    let again = h.press_unstart("one", "p4", now(), true).unwrap();
    assert_eq!(again["duplicate"], json!(true));
    // Another screen, which still shows the card: nobody would lead a dropped goal.
    let start = h.press_start("one", (None, None), "p5", now(), true);
    assert_eq!(
        why(start),
        "it was started and the goal is dropped: see \"Decided\" in its project"
    );

    let mut h = proposed("Cache the pages");
    h.press_start("one", (None, None), "p1", now(), true)
        .unwrap();
    let given = Known::GoalGiven(GoalGiven {
        goal: "goal:cache-the-pages".into(),
        lead: LEAD.into(),
    });
    says(&mut h, ROOT, given);
    let held = h.press_unstart("one", "p2", now(), true);
    assert_eq!(
        why(held),
        "lead has the goal already: open it to give it up"
    );
    assert_eq!(
        *h.state.goals["goal:cache-the-pages"].phase(),
        GoalPhase::Open
    );
}

/// The one who proposed it is gone: only the coordinator hears.
#[test]
fn a_gone_proposers_answer_goes_to_the_coordinator() {
    let mut h = proposed(&"x".repeat(300));
    h.state.proposals.get_mut("one").unwrap().by = "agent:h/s/ghost".into();
    let got = h
        .press_start("one", (None, None), "p1", now(), true)
        .unwrap();
    assert_eq!(got["told"], json!([crate::event::COORDINATOR]));
    assert!(heard(&h, "p1")[0].1.contains("x…\""));
    let mut h = proposed(&"x".repeat(300));
    h.state.proposals.get_mut("one").unwrap().by = "agent:h/s/ghost".into();
    h.press_no("one", "p1", now(), true).unwrap();
    let start = "the operator declined agent:h/s/ghost's proposal one \"xxx";
    assert!(heard(&h, "p1")[0].1.starts_with(start));
}

#[test]
fn the_person_adds_a_web_link_to_a_goal() {
    let mut h = hub();
    proposed_goal(&mut h);
    let add = |h: &mut Hub, url: &str, on| {
        h.press_link("goal:a", url, Some("  Ticket "), true, now(), on)
    };
    let off = add(&mut h, "https://example.com/1", false);
    assert_eq!(why(off), "this release does not write that yet");
    let odd = add(&mut h, "javascript:alert(1)", true);
    assert_eq!(why(odd), "a link is an http:// or https:// address");
    add(&mut h, " https://example.com/1 ", true).unwrap();
    let links = &h.state.goals["goal:a"].links;
    assert_eq!(
        serde_json::to_value(links).unwrap(),
        json!([{"url": "https://example.com/1", "title": "Ticket", "role": "source"}])
    );
    for n in 2..=MAX_LINKS {
        add(&mut h, &format!("https://example.com/{n}"), true).unwrap();
    }
    let full = add(&mut h, "https://example.com/more", true);
    assert_eq!(why(full), "this goal has as many links as it can");
    add(&mut h, "https://example.com/1", true).unwrap();
}

/// The goal page is sent the goal's stages as the state holds them, and nothing where it has none.
#[test]
fn the_goal_page_carries_the_goals_stages() {
    let mut h = working_goal();
    let page = |h: &Hub| serde_json::to_value(h.goal_page("goal:a", now()).unwrap()).unwrap();
    assert!(page(&h).get("course").is_none());
    assert_eq!(page(&h)["stages"], true);
    assert!(!page(&h)["behind"].is_null(), "the lead has not confirmed");
    let stages = json!({"do": "stages", "goal": "goal:a", "act": "interview"});
    press(&mut h, "p1", now(), stages).unwrap();
    assert_eq!(page(&h)["course"]["at"]["stage"], "placed");
    // Before the yes the interview is the confirming: nothing says the lead has not.
    assert!(page(&h)["behind"].is_null(), "{}", page(&h)["behind"]);
}

#[test]
fn an_answer_to_one_case_is_among_all_the_notes_and_does_not_stand_open() {
    let mut h = hub();
    let state = h.state.clone();
    lead_says(&mut h, created(false));
    h.take_book(state, Default::default(), None).unwrap();
    for (words, standing) in [
        ("from now on", Some(true)),
        ("this once", Some(false)),
        ("old", None),
    ] {
        lead_says(
            &mut h,
            Known::DecisionNoted(crate::event::DecisionNoted {
                words: words.into(),
                question: None,
                goal: Some("goal:a".into()),
                said: "chat".into(),
                corrects: None,
                changes: None,
                standing,
                quoted: None,
            }),
        );
    }
    let board = serde_json::to_value(h.goals_board(Utc::now())).unwrap();
    let open: Vec<&str> = (board["noted"].as_array().unwrap().iter())
        .map(|n| n["words"].as_str().unwrap())
        .collect();
    assert_eq!(board["notedAll"], 3);
    assert_eq!(open.len(), 2, "{open:?}");
    assert!(open.contains(&"from now on") && open.contains(&"old"));
    // The mark hides it nowhere else: the decisions page and `agent-fleet decisions` have it.
    let book = h.book.get().unwrap();
    let page = super::super::decisions::page(&h.state, book, "project:p", false);
    let page = serde_json::to_value(page).unwrap();
    assert!(page["groups"].to_string().contains("this once"), "{page}");
    let sought = crate::state::decisions::search::Sought {
        words: "this once",
        all: true,
        ..Default::default()
    };
    let found = book.search(&h.state, &sought);
    assert!(found.iter().any(|f| f.words == "this once"), "{found:?}");
    // Under "All notes" it is struck as any other, and stays there, struck.
    let id = (h.book.get().unwrap().entries.iter())
        .find(|(_, e)| e.words == "this once")
        .map(|(id, _)| id.clone())
        .unwrap();
    press(&mut h, "p1", now(), json!({"do": "strike", "note": id})).unwrap();
    let book = h.book.get().unwrap();
    assert!(!book.holds(&id));
    let all = serde_json::to_value(super::super::decisions::noted(&h.state, book)).unwrap();
    let line = (all.as_array().unwrap().iter()).find(|n| n["id"] == id.as_str());
    assert!(line.unwrap()["struck"].is_string(), "{all}");
}

/// #2584: the person's standing word stays open when its note is put right without the flag.
#[test]
fn a_note_that_takes_a_standing_ones_place_holds_from_now_on_too() {
    let mut h = hub();
    let state = h.state.clone();
    lead_says(&mut h, created(false));
    h.take_book(state, Default::default(), None).unwrap();
    let mut note = |words: &str, standing, corrects: Option<&str>, changes: Option<&str>| {
        let body = Known::DecisionNoted(crate::event::DecisionNoted {
            words: words.into(),
            question: None,
            goal: Some("goal:a".into()),
            said: "chat".into(),
            corrects: corrects.map(Into::into),
            changes: changes.map(Into::into),
            standing: Some(standing),
            quoted: None,
        });
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: LEAD.into(),
        };
        let e = Envelope::new(actor, "project:p", body);
        let raw = serde_json::to_value(&e).unwrap();
        h.submit_as(&raw, &crate::hub::Scope::Shared(Default::default()))
            .unwrap();
        let holds = h.book.get().unwrap().entries[&e.id].holds;
        (e.id, holds)
    };
    let (first, _) = note("tabs", true, None, None);
    let (fixed, holds) = note("tabs, four wide", false, Some(&first), None);
    assert_eq!(holds, Some(true), "a correction");
    let (_, holds) = note("spaces", false, None, Some(&fixed));
    assert_eq!(holds, Some(true), "a change");
    let (once, _) = note("today only", false, None, None);
    let (_, holds) = note("tonight only", false, Some(&once), None);
    assert_eq!(holds, Some(false), "one case stays one case");
}

/// #2584: a note said again to add the flag is written as a correction of the first, so the
/// person's standing word is not answered "written down already" and dropped.
#[test]
fn a_note_said_again_with_the_flag_corrects_the_first() {
    // The flag forgotten, and a note written before there was one.
    for unmarked in [Some(false), None] {
        let mut h = hub();
        let state = h.state.clone();
        lead_says(&mut h, created(false));
        h.take_book(state, Default::default(), None).unwrap();
        let mut note = |words: &str, standing, corrects: Option<&str>| {
            let body = Known::DecisionNoted(crate::event::DecisionNoted {
                words: words.into(),
                question: None,
                goal: Some("goal:a".into()),
                said: "chat".into(),
                corrects: corrects.map(Into::into),
                changes: None,
                standing,
                quoted: None,
            });
            let actor = crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: LEAD.into(),
            };
            let e = Envelope::new(actor, "project:p", body);
            let raw = serde_json::to_value(&e).unwrap();
            h.submit_as(&raw, &crate::hub::Scope::Shared(Default::default()))
                .unwrap()
        };
        let first = note("tabs", unmarked, None);
        assert!(note("tabs", unmarked, None).duplicate, "a retry");
        let marked = note("tabs", Some(true), None);
        assert!(!marked.duplicate && marked.id != first.id);
        // With the flag or without it, the marked one is a retry and keeps its mark.
        for again in [Some(true), Some(false)] {
            let got = note("tabs", again, None);
            assert!(got.duplicate && got.id == marked.id, "{again:?}");
        }
        let board = serde_json::to_value(h.goals_board(Utc::now())).unwrap();
        let open = board["noted"].as_array().unwrap();
        assert_eq!(open.len(), 1, "{board}");
        assert_eq!(open[0]["id"], marked.id.as_str());
        assert_eq!(open[0]["standing"], true);
        assert_eq!(board["notedAll"], 1);
        let book = h.book.get().unwrap();
        assert!(!book.holds(&first.id) && book.holds(&marked.id));
    }
    // Corrected without the flag, then the same command with it: it names the first one, and
    // what it replaces is the note that stands now.
    let mut h = hub();
    let state = h.state.clone();
    lead_says(&mut h, created(false));
    h.take_book(state, Default::default(), None).unwrap();
    let mut note = |words: &str, standing, corrects: Option<&str>| {
        let body = Known::DecisionNoted(crate::event::DecisionNoted {
            words: words.into(),
            question: None,
            goal: Some("goal:a".into()),
            said: "chat".into(),
            corrects: corrects.map(Into::into),
            changes: None,
            standing,
            quoted: None,
        });
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: LEAD.into(),
        };
        let e = Envelope::new(actor, "project:p", body);
        let raw = serde_json::to_value(&e).unwrap();
        h.submit_as(&raw, &crate::hub::Scope::Shared(Default::default()))
            .unwrap()
    };
    let a = note("spaces", Some(false), None);
    let b = note("tabs", Some(false), Some(&a.id));
    let c = note("tabs", Some(true), Some(&a.id));
    assert!(!c.duplicate && c.id != b.id);
    let board = serde_json::to_value(h.goals_board(Utc::now())).unwrap();
    let open = board["noted"].as_array().unwrap();
    assert_eq!(open.len(), 1, "{board}");
    assert_eq!(open[0]["id"], c.id.as_str());
    assert_eq!(board["notedAll"], 1);
    let book = h.book.get().unwrap();
    assert!(!book.holds(&a.id) && !book.holds(&b.id) && book.holds(&c.id));
}

/// #2584: what is written for every old note, way of writing on it, and flag.
#[test]
fn what_a_note_on_an_older_one_comes_to() {
    const T: Option<bool> = Some(true);
    const F: Option<bool> = Some(false);
    const NONE: Option<bool> = None;
    #[derive(Debug, Clone, Copy)]
    enum Way {
        Correction,
        Change,
        Retry,
        /// The same words, with `--changes` naming the very note that says them.
        RetryNamed,
    }
    use Way::*;
    // The old note's mark, the way, then what stands without the flag and with it.
    for (old, way, without, with) in [
        (T, Correction, T, T),
        (T, Change, T, T),
        (T, Retry, T, T),
        (T, RetryNamed, T, T),
        (F, Correction, F, T),
        (F, Change, F, T),
        (F, Retry, F, T),
        (F, RetryNamed, F, T),
        (NONE, Correction, NONE, T),
        (NONE, Change, F, T),
        (NONE, Retry, NONE, T),
        (NONE, RetryNamed, NONE, T),
    ] {
        for (flag, expected) in [(false, without), (true, with)] {
            let case = format!("{old:?} {way:?} flag {flag}");
            let mut h = hub();
            let state = h.state.clone();
            lead_says(&mut h, created(false));
            h.take_book(state, Default::default(), None).unwrap();
            let mut note = |words: &str, standing, corrects, changes| {
                let body = Known::DecisionNoted(crate::event::DecisionNoted {
                    words: words.into(),
                    question: None,
                    goal: Some("goal:a".into()),
                    said: "chat".into(),
                    corrects,
                    changes,
                    standing,
                    quoted: None,
                });
                let actor = crate::event::Actor {
                    kind: crate::event::ActorKind::Agent,
                    id: LEAD.into(),
                };
                let e = Envelope::new(actor, "project:p", body);
                let raw = serde_json::to_value(&e).unwrap();
                h.submit_as(&raw, &crate::hub::Scope::Shared(Default::default()))
                    .unwrap()
            };
            let first = note("tabs", old, None, None).id;
            let (words, corrects, changes) = match way {
                Correction => ("spaces", Some(first.clone()), None),
                Change => ("spaces", None, Some(first.clone())),
                Retry => ("tabs", None, None),
                RetryNamed => ("tabs", None, Some(first.clone())),
            };
            let got = note(words, Some(flag), corrects.clone(), changes.clone());
            // The same command once more writes nothing.
            let twice = note(words, Some(flag), corrects, changes);
            assert!(twice.duplicate && twice.id == got.id, "{case}");
            // Only a retry that adds nothing is no new note.
            let is_new = !matches!(way, Retry | RetryNamed) || (flag && old != T);
            assert_eq!(!got.duplicate, is_new, "{case}");
            let book = h.book.get().unwrap();
            assert!(book.holds(&got.id), "{case}");
            assert_eq!(book.entries[&got.id].holds, expected, "{case}");
        }
    }
}

/// #2584: the flag does not bring back a note the person struck out.
#[test]
fn a_struck_note_said_again_with_the_flag_stays_struck() {
    let mut h = hub();
    let state = h.state.clone();
    lead_says(&mut h, created(false));
    h.take_book(state, Default::default(), None).unwrap();
    let body = |standing| {
        Known::DecisionNoted(crate::event::DecisionNoted {
            words: "tabs".into(),
            question: None,
            goal: Some("goal:a".into()),
            said: "chat".into(),
            corrects: None,
            changes: None,
            standing,
            quoted: None,
        })
    };
    let first = lead_says(&mut h, body(Some(false)));
    press(&mut h, "p1", now(), json!({"do": "strike", "note": first})).unwrap();
    let actor = crate::event::Actor {
        kind: crate::event::ActorKind::Agent,
        id: LEAD.into(),
    };
    let e = Envelope::new(actor, "project:p", body(Some(true)));
    let raw = serde_json::to_value(&e).unwrap();
    let why = h.submit_as(&raw, &crate::hub::Scope::Shared(Default::default()));
    let why = format!("{:?}", why.unwrap_err());
    assert!(why.contains("Undo is the way back"), "{why}");
    let board = serde_json::to_value(h.goals_board(Utc::now())).unwrap();
    assert_eq!(board["noted"].as_array().unwrap().len(), 0, "{board}");
}

/// #2584: the flag on words another note says, naming one that still stands: nothing written.
#[test]
fn a_flagged_retry_that_names_a_note_still_standing_is_refused() {
    // Marked or not, the note that says the words is left as it is.
    for of_the_retried in [Some(false), Some(true)] {
        let mut h = hub();
        let state = h.state.clone();
        lead_says(&mut h, created(false));
        h.take_book(state, Default::default(), None).unwrap();
        let body = |words: &str, standing, corrects: Option<&str>| {
            Known::DecisionNoted(crate::event::DecisionNoted {
                words: words.into(),
                question: None,
                goal: Some("goal:a".into()),
                said: "chat".into(),
                corrects: corrects.map(Into::into),
                changes: None,
                standing,
                quoted: None,
            })
        };
        let a = lead_says(&mut h, body("spaces", Some(false), None));
        let b = lead_says(&mut h, body("tabs", of_the_retried, None));
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: LEAD.into(),
        };
        let e = Envelope::new(actor, "project:p", body("tabs", Some(true), Some(&a)));
        let raw = serde_json::to_value(&e).unwrap();
        let why = h.submit_as(&raw, &crate::hub::Scope::Shared(Default::default()));
        let why = format!("{:?}", why.unwrap_err());
        assert!(why.contains(&a) && why.contains(&b), "{why}");
        let book = h.book.get().unwrap();
        assert_eq!(book.entries.len(), 2);
        assert!(book.holds(&a) && book.holds(&b));
        assert_eq!(book.entries[&b].holds, of_the_retried);
    }
}

/// #3035: rolled back to the switch off, a hub still takes the person's resume and yes on a goal
/// that has stages, and no other press of them.
#[test]
fn with_the_switch_off_a_resume_and_the_yes_are_still_pressed() {
    let mut h = working_goal();
    let stages = |act: &str| json!({"do": "stages", "goal": "goal:a", "act": act, "why": "w"});
    press(&mut h, "p1", now(), stages("interview")).unwrap();
    let sum = Known::GoalSummedUp(crate::event::GoalSummedUp {
        goal: "goal:a".into(),
        means: "m".into(),
        reached_when: "r".into(),
        form: "f".into(),
        not_wanted: "n".into(),
        risks: "k".into(),
    });
    let summary = says(&mut h, LEAD, sum);
    press(&mut h, "p2", now(), stages("pause")).unwrap();
    h.state.stages_off = true;
    press(&mut h, "p3", now(), stages("resume")).unwrap();
    let yes = json!({"do": "understood", "goal": "goal:a", "summary": summary});
    press(&mut h, "p4", now(), yes).unwrap();
    for (i, act) in ["interview", "pause", "skip"].iter().enumerate() {
        let no = why(press(&mut h, &format!("no{i}"), now(), stages(act)));
        assert!(no.contains("does not write"), "{act}: {no}");
    }
    h.state.stages_off = false;
    let written = serde_json::to_value(h.state.goals["goal:a"].course()).unwrap();
    assert_eq!(written["at"]["stage"], "understood", "{written}");
}

/// The stage waits of `goal:a`, by their words.
fn stage_waits_of(h: &Hub) -> Vec<String> {
    let waits = h.state.goals["goal:a"].waits.values();
    waits.map(|w| w.what.clone()).collect()
}

/// #3035: a hub with the switch off wrote no waits. The next start with it on brings them in line
/// with each goal's stage, and a start after that writes nothing.
#[test]
fn a_start_with_the_switch_on_brings_the_stage_waits_in_line() {
    for proposes_close in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("log.db");
        let start = || Hub::new(Store::open(&db).unwrap()).unwrap();
        let stages = |act: &str| json!({"do": "stages", "goal": "goal:a", "act": act, "why": "w"});
        let mut h = start();
        the_person_says(&mut h, created(false));
        let given = GoalGiven {
            goal: "goal:a".into(),
            lead: LEAD.into(),
        };
        the_person_says(&mut h, Known::GoalGiven(given));
        let sum = Known::GoalSummedUp(crate::event::GoalSummedUp {
            goal: "goal:a".into(),
            means: "m".into(),
            reached_when: "r".into(),
            form: "f".into(),
            not_wanted: "n".into(),
            risks: "k".into(),
        });
        says(&mut h, LEAD, sum);
        let summary_waits = stage_waits_of(&h);
        assert_eq!(summary_waits.len(), 1);
        // Switch on: paused. Off: resumed, with no wait written beside it.
        if !proposes_close {
            press(&mut h, "p1", now(), stages("pause")).unwrap();
        }
        h.state.stages_off = true;
        let wanted = if proposes_close {
            // Proposed while off: nothing ends the summary's wait.
            let confirmed = GoalConfirmed {
                goal: "goal:a".into(),
                version: 1,
            };
            says(&mut h, LEAD, Known::GoalConfirmed(confirmed));
            let ask = GoalCloseProposed {
                goal: "goal:a".into(),
                version: 1,
                reached: vec!["done".into()],
                left: None,
            };
            says(&mut h, LEAD, Known::GoalCloseProposed(ask));
            let phase = h.state.goals["goal:a"].phase();
            assert!(matches!(phase, GoalPhase::Closing(_)), "{phase:?}");
            assert_eq!(stage_waits_of(&h), summary_waits);
            vec![]
        } else {
            press(&mut h, "p2", now(), stages("resume")).unwrap();
            assert!(stage_waits_of(&h).is_empty());
            summary_waits
        };
        drop(h);
        let h = start();
        assert_eq!(stage_waits_of(&h), wanted, "close: {proposes_close}");
        let logged = h.store.len().unwrap();
        drop(h);
        let h = start();
        assert_eq!(h.store.len().unwrap(), logged);
        assert_eq!(stage_waits_of(&h), wanted);
    }
}

/// #3035: a log that takes no write keeps no hub down at its start; the next start tries again.
#[test]
fn a_start_that_cannot_write_the_stage_waits_still_starts() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("log.db");
    let mut h = Hub::new(Store::open(&db).unwrap()).unwrap();
    the_person_says(&mut h, created(false));
    let given = GoalGiven {
        goal: "goal:a".into(),
        lead: LEAD.into(),
    };
    the_person_says(&mut h, Known::GoalGiven(given));
    // Written with the switch off: the summary brings no wait with it.
    h.state.stages_off = true;
    let sum = Known::GoalSummedUp(crate::event::GoalSummedUp {
        goal: "goal:a".into(),
        means: "m".into(),
        reached_when: "r".into(),
        form: "f".into(),
        not_wanted: "n".into(),
        risks: "k".into(),
    });
    says(&mut h, LEAD, sum);
    assert!(stage_waits_of(&h).is_empty());
    drop(h);
    let h = Hub::new(Store::open_readonly(&db).unwrap()).unwrap();
    assert!(stage_waits_of(&h).is_empty());
    drop(h);
    let h = Hub::new(Store::open(&db).unwrap()).unwrap();
    assert_eq!(stage_waits_of(&h).len(), 1);
}
