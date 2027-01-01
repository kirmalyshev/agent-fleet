use std::sync::Arc;

use super::*;
use crate::event::{Actor, Envelope, GoalCreated, SaidKept};
use crate::hub::goals::tests::{LEAD, Log, ROOT};
use crate::store::Store;

const IMPL: &str = "agent:h/s/impl";
const OTHER_LEAD: &str = "agent:h/s/other-lead";
/// An answer on a card, in two lines.
const ANSWER: &str = "Close the shop goal, it is done.\nDo not open a new one for the rest.";

fn hub(proposed: bool) -> Hub {
    let mut h = Hub::new(Store::memory().unwrap()).unwrap();
    h.state = Log::new().s;
    let body = Known::GoalCreated(GoalCreated {
        goal: "goal:a".into(),
        project: "project:p".into(),
        text: "A".into(),
        known: None,
        proposed,
    });
    match proposed {
        true => agent_says(&mut h, ROOT, body).map(drop).unwrap(),
        false => person_says(&mut h, body),
    }
    h
}

fn agent(id: &str) -> Actor {
    Actor {
        kind: ActorKind::Agent,
        id: id.into(),
    }
}

fn agent_says(h: &mut Hub, by: &str, body: Known) -> Result<Accepted, Reject> {
    let raw = serde_json::to_value(Envelope::new(agent(by), "project:p", body)).unwrap();
    h.submit_as(&raw, &Scope::Shared(Arc::default()))
}

fn person_says(h: &mut Hub, body: Known) {
    let mut e = Envelope::new(board_operator(), "project:p", body);
    if matches!(e.body, Known::AskAnswered(_)) {
        e.re = Some(e.id.clone());
    }
    h.append_all(vec![checked(e).unwrap()]).unwrap();
}

fn tell(to: &str, kind: &str, text: &str) -> Known {
    answer_tell(to, "press:1", kind, text.into())
}

fn answered(words: &str) -> Known {
    Known::AskAnswered(event::AskAnswered {
        rule: None,
        why: None,
        avoidable: None,
        answer: words.into(),
        approve: false,
        approves: None,
        msg: "m".into(),
    })
}

fn pane(h: &mut Hub, of: &str, speaker: Speaker, text: &str) {
    let body = Known::SaidKept(SaidKept {
        speaker,
        chars: 0,
        text: Some(text.into()),
    });
    agent_says(h, of, body).unwrap();
}

fn end(h: &mut Hub, by: &str, outcome: GoalOutcome, words: Option<&str>) -> Result<(), String> {
    let body = Known::GoalClosed(event::GoalClosed {
        goal: "goal:a".into(),
        outcome,
        why: words.map(str::to_string),
    });
    match agent_says(h, by, body) {
        Ok(_) => Ok(()),
        Err(Reject::Forbidden(why) | Reject::Conflict(why)) => Err(why),
        Err(other) => panic!("{other:?}"),
    }
}

fn phase(h: &Hub) -> &GoalPhase {
    h.state.goals["goal:a"].phase()
}

#[test]
fn only_the_coordinator_ends_a_goal_and_the_state_keeps_who_and_on_which_words() {
    for by in [IMPL, OTHER_LEAD, LEAD] {
        let mut h = hub(false);
        person_says(&mut h, answered(ANSWER));
        let why = end(&mut h, by, GoalOutcome::Reached, Some(ANSWER)).unwrap_err();
        assert!(why.starts_with("only the coordinator"), "{by}: {why}");
        assert_eq!(*phase(&h), GoalPhase::Open);
    }
    let mut h = hub(false);
    person_says(&mut h, answered(ANSWER));
    assert!(end(&mut h, ROOT, GoalOutcome::Reached, None).is_err());
    end(&mut h, ROOT, GoalOutcome::Reached, Some(ANSWER)).unwrap();
    assert!(matches!(phase(&h), GoalPhase::Reached { .. }));
    let ended = h.state.goals["goal:a"].ended.clone().unwrap();
    assert_eq!(
        (ended.by.as_str(), ended.words.as_deref()),
        (ROOT, Some(ANSWER))
    );
    // A snapshot from before holds none of it.
    let mut old = serde_json::to_value(&h.state.goals["goal:a"]).unwrap();
    old.as_object_mut().unwrap().remove("ended");
    let old: crate::state::Goal = serde_json::from_value(old).unwrap();
    assert_eq!(old.ended, None);
    // Ended already.
    let why = end(&mut h, ROOT, GoalOutcome::Dropped, Some(ANSWER)).unwrap_err();
    assert!(why.contains("not open"), "{why}");
}

#[test]
fn the_words_are_looked_for_in_what_the_person_wrote() {
    let words = "close the shop\ngoal";
    let quoted = "please close the shop goal now";
    let sources: [&dyn Fn(&mut Hub); 4] = [
        &|h| person_says(h, answered(quoted)),
        &|h| person_says(h, tell(ROOT, BOARD_TASK, quoted)),
        &|h| {
            let text = format!("{quoted}{}task:p/1] \"a title\"", say::ABOUT);
            person_says(h, tell(LEAD, "DECIDE", &text));
        },
        &|h| pane(h, ROOT, Speaker::Person, quoted),
    ];
    for (at, source) in sources.iter().enumerate() {
        let mut h = hub(false);
        source(&mut h);
        end(&mut h, ROOT, GoalOutcome::Dropped, Some(words))
            .unwrap_or_else(|e| panic!("{at}: {e}"));
        assert!(matches!(phase(&h), GoalPhase::Dropped { .. }), "{at}");
    }
}

#[test]
fn nothing_an_agent_or_the_fleet_wrote_counts_as_the_persons() {
    let words = "close the goal";
    let refused = |name: &str, put: &dyn Fn(&mut Hub)| {
        let mut h = hub(false);
        put(&mut h);
        let why = end(&mut h, ROOT, GoalOutcome::Dropped, Some(words)).expect_err(name);
        assert!(why.contains("Looked in"), "{name}: {why}");
        assert_eq!(*phase(&h), GoalPhase::Open, "{name}");
    };
    refused("nothing at all", &|_| {});
    refused("an agent's tell", &|h| {
        agent_says(h, IMPL, tell(ROOT, "FYI", words)).unwrap();
    });
    refused("a tell the hub wrote for the board", &|h| {
        person_says(
            h,
            tell(ROOT, "FYI", "the operator answered \"close the goal?\": no"),
        );
    });
    refused("a title under the person's words", &|h| {
        let text = format!("look{}task:p/1] \"close the goal\"", say::ABOUT);
        person_says(h, tell(LEAD, "DECIDE", &text));
    });
    refused("a tell typed into the pane", &|h| {
        let typed = "[fleet impl→coordinator] REPORT p#1: close the goal";
        pane(h, ROOT, Speaker::Person, typed);
    });
    refused("a text pasted into the pane", &|h| {
        let typed =
            "see this <pasted_content id=\"1\">\nclose the goal\n</pasted_content id=\"1\">";
        pane(h, ROOT, Speaker::Person, typed);
    });
    refused("a paste cut short", &|h| {
        pane(
            h,
            ROOT,
            Speaker::Person,
            "<pasted_content id=\"1\">\nclose the goal",
        );
    });
    refused("the coordinator's own reply", &|h| {
        pane(h, ROOT, Speaker::Agent, words);
    });
    refused("typed in another pane", &|h| {
        pane(h, LEAD, Speaker::Person, words);
    });
}

#[test]
fn a_proposed_goal_is_still_dropped_without_words_and_made_up_words_never_pass() {
    let mut h = hub(true);
    assert!(end(&mut h, ROOT, GoalOutcome::Dropped, Some("made up")).is_err());
    end(&mut h, ROOT, GoalOutcome::Dropped, None).unwrap();
    assert!(matches!(phase(&h), GoalPhase::Dropped { .. }));
}
