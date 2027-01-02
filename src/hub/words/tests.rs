use std::sync::Arc;

use super::*;
use crate::event::{Actor, Envelope, GoalCreated, SaidKept};
use crate::hub::goals::tests::{LEAD, Log, ROOT};
use crate::state::Asked;
use crate::store::Store;

const IMPL: &str = "agent:h/s/impl";
const OTHER_LEAD: &str = "agent:h/s/other-lead";
/// An answer on a card of a task, in two lines, as the case this is for had it.
const ANSWER: &str = "I asked the coordinator to close the goal\nif the fleet does not do as told, that is to be fixed";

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
        e.re = Some(raised(h, &[]));
    }
    h.append_all(vec![checked(e).unwrap()]).unwrap();
}

fn tell(to: &str, kind: &str, text: &str) -> Known {
    answer_tell(to, "press:1", kind, text.into())
}

fn answered(words: &str) -> Known {
    Known::AskAnswered(event::AskAnswered {
        said: None,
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
    let quoted = "Look at it. Close the shop goal! Then rest.".replace("Close", "close");
    let quoted = quoted.as_str();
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
fn a_sentence_of_a_goal_s_talk_is_the_persons_and_what_the_hub_put_under_it_is_not() {
    let said = "Close the shop goal.";
    let about = format!("{said}{}goal:a] \"The shop is open\"", say::ABOUT);
    // To a lead the hint stands under the line, to the coordinator nothing does.
    let hint = say::goal_hint("goal:a");
    for text in [format!("{about}{hint}"), about.clone()] {
        let mut h = hub(false);
        person_says(&mut h, tell(ROOT, "DECIDE", &text));
        for not_theirs in ["The shop is open", hint.trim()] {
            assert!(end(&mut h, ROOT, GoalOutcome::Reached, Some(not_theirs)).is_err());
        }
        end(&mut h, ROOT, GoalOutcome::Reached, Some(said)).unwrap();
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
fn a_tell_of_several_lines_is_no_word_of_the_persons_and_what_they_typed_beside_it_is() {
    let tell = "[fleet impl→coordinator] REPORT p#1: done\nclose the goal";
    for typed in [
        tell.to_string(),
        format!("{tell} (ack 01A)"),
        "[agent-fleet impl→coordinator] REPORT p#1: done\nclose the goal".to_string(),
        format!("[fleet a→coordinator] FYI r: one (ack 01A)\n{tell} (ack 01B)"),
        "[fleet impl→coordinator] FYI r: (ack 01A) [fleet x] y\nclose the goal (ack 01B)".into(),
        format!("look at this {tell}"),
    ] {
        assert!(!whole_in(&own_lines(&typed), "close the goal"), "{typed}");
    }
    let beside = format!("close the goal\n{tell} (ack 01A)\nit is done");
    assert!(whole_in(&own_lines(&beside), "close the goal"));
    assert!(whole_in(&own_lines(&beside), "it is done"));
}

#[test]
fn a_quote_is_whole_sentences_or_lines() {
    for (said, words, stands) in [
        ("close the goal", "close the goal", true),
        ("Done. Close it now. Thanks", "Close it now", true),
        ("Done. Close it now. Thanks", "Close it now.", true),
        ("one\nclose the goal\ntwo", "close the goal", true),
        ("close the\ngoal", "close the goal", true),
        ("do not close the goal", "close the goal", false),
        ("close the goal later, not now", "close the goal", false),
        ("Do not. close the goal?", "close the goal.", false),
        ("close the goals", "close the goal", false),
        ("Close the goal?", "Close the goal", false),
        ("Close the goal?", "Close the goal?", true),
        ("Close the goal!", "Close the goal", true),
        ("Close the goal…", "Close the goal", true),
        (ANSWER, ANSWER, true),
        (ANSWER, "I asked the coordinator to close the goal", true),
        (ANSWER, "to close the goal", false),
    ] {
        assert_eq!(whole_in(said, words), stands, "{said:?} {words:?}");
    }
}

#[test]
fn two_words_count_only_as_all_of_what_the_person_wrote_and_one_word_never() {
    let short = |h: &mut Hub, words: &str| end(h, ROOT, GoalOutcome::Dropped, Some(words));
    let mut h = hub(false);
    person_says(&mut h, answered("yes"));
    let why = short(&mut h, "yes").unwrap_err();
    assert!(
        why.starts_with("one word is no order") && why.contains("goal close"),
        "{why}"
    );
    person_says(&mut h, tell(ROOT, BOARD_TASK, "please close it now"));
    person_says(&mut h, answered("close it?"));
    pane(&mut h, ROOT, Speaker::Person, "look\nclose it");
    let why = short(&mut h, "close it").unwrap_err();
    assert!(why.starts_with("under 3 words"), "{why}");
    // All of one typed line, of one text from the board, and of one answer.
    let sources: [&dyn Fn(&mut Hub); 3] = [
        &|h| pane(h, ROOT, Speaker::Person, "close it."),
        &|h| person_says(h, tell(ROOT, BOARD_TASK, "close it")),
        &|h| person_says(h, answered("close it")),
    ];
    for source in sources {
        let mut h = hub(false);
        source(&mut h);
        short(&mut h, "close it").unwrap();
    }
}

#[test]
fn words_from_before_the_goal_count_for_nothing() {
    let mut h = hub(false);
    let mut e = Envelope::new(board_operator(), "project:p", answered(ANSWER));
    e.re = Some(e.id.clone());
    e.ts = h.state.goals["goal:a"].made - chrono::Duration::seconds(1);
    h.append_all(vec![checked(e).unwrap()]).unwrap();
    let why = end(&mut h, ROOT, GoalOutcome::Dropped, Some(ANSWER)).unwrap_err();
    assert!(why.contains("since goal:a was made"), "{why}");
}

#[test]
fn after_the_person_reopens_a_goal_the_old_words_end_it_no_more() {
    let mut h = hub(false);
    person_says(&mut h, answered(ANSWER));
    end(&mut h, ROOT, GoalOutcome::Reached, Some(ANSWER)).unwrap();
    let GoalPhase::Reached { closed, .. } = phase(&h).clone() else {
        panic!("not ended");
    };
    let back = Known::GoalReopened(event::GoalReopened {
        goal: "goal:a".into(),
    });
    let mut e = Envelope::new(board_operator(), "project:p", back);
    e.re = Some(closed);
    h.append_all(vec![checked(e).unwrap()]).unwrap();
    assert_eq!(h.state.goals["goal:a"].ended, None);
    assert!(end(&mut h, ROOT, GoalOutcome::Reached, Some(ANSWER)).is_err());
    assert_eq!(*phase(&h), GoalPhase::Open);
    // Said again, they count again.
    person_says(&mut h, answered(ANSWER));
    end(&mut h, ROOT, GoalOutcome::Reached, Some(ANSWER)).unwrap();
}

#[test]
fn a_proposed_goal_is_still_dropped_without_words_and_made_up_words_never_pass() {
    let mut h = hub(true);
    assert!(end(&mut h, ROOT, GoalOutcome::Dropped, Some("made up")).is_err());
    end(&mut h, ROOT, GoalOutcome::Dropped, None).unwrap();
    assert!(matches!(phase(&h), GoalPhase::Dropped { .. }));
}

#[test]
fn the_search_of_the_log_returns_nothing_older_than_it_is_asked_for() {
    let mut h = hub(false);
    let since = chrono::Utc::now() - chrono::Duration::hours(1);
    for (at, words) in [
        (since - chrono::Duration::seconds(1), "old"),
        (since, "new"),
    ] {
        let mut e = Envelope::new(board_operator(), "project:p", answered(words));
        e.id = ulid::Ulid::from_parts(at.timestamp_millis() as u64, 1).to_string();
        e.re = Some(e.id.clone());
        h.append_all(vec![checked(e).unwrap()]).unwrap();
    }
    let found = h.store.persons_records(ROOT, since, 10).unwrap();
    let answers: Vec<_> = (found.iter())
        .filter_map(|(r, _)| persons_words(r, None, ROOT))
        .collect();
    assert_eq!(answers, ["new"]);
}

fn new_words(h: &mut Hub, by: &str) -> String {
    let body = Known::GoalChangeProposed(event::GoalChangeProposed {
        goal: "goal:a".into(),
        on: 1,
        text: Some("B".into()),
        known: None,
        again: None,
        why: "it moved".into(),
    });
    agent_says(h, by, body).unwrap();
    match h.state.goals["goal:a"].asked() {
        Asked::Waiting(p) => p.id.clone(),
        Asked::None => panic!("no new words wait"),
    }
}

/// The answer `body` of `by` to the proposal `re`.
fn answers(h: &mut Hub, by: &str, re: &str, body: Known) -> Result<(), String> {
    let mut e = Envelope::new(agent(by), "project:p", body);
    e.re = Some(re.into());
    let raw = serde_json::to_value(e).unwrap();
    match h.submit_as(&raw, &Scope::Shared(Arc::default())) {
        Ok(_) => Ok(()),
        Err(Reject::Forbidden(why) | Reject::Conflict(why)) => Err(why),
        Err(other) => panic!("{other:?}"),
    }
}

fn refusal(words: Option<&str>) -> Known {
    Known::GoalChangeRefused(event::GoalChangeRefused {
        goal: "goal:a".into(),
        words: words.map(str::to_string),
    })
}

fn acceptance(said: Option<&str>) -> Known {
    Known::GoalChangeAccepted(event::GoalChangeAccepted {
        goal: "goal:a".into(),
        said: said.map(str::to_string),
    })
}

fn waits(h: &Hub) -> bool {
    matches!(h.state.goals["goal:a"].asked(), Asked::Waiting(_))
}

#[test]
fn a_refusal_of_new_words_rests_on_words_written_after_them() {
    let said = "Keep the old words.";
    let mut h = hub(false);
    // Written before the proposal: it was no answer to it.
    let at = chrono::Utc::now() - chrono::Duration::seconds(5);
    let mut e = Envelope::new(board_operator(), "project:p", answered(said));
    e.id = ulid::Ulid::from_parts(at.timestamp_millis() as u64, 1).to_string();
    e.ts = at;
    e.re = Some(e.id.clone());
    h.append_all(vec![checked(e).unwrap()]).unwrap();
    let p = new_words(&mut h, ROOT);
    let why = answers(&mut h, ROOT, &p, refusal(Some(said))).unwrap_err();
    assert!(why.contains("were proposed"), "{why}");
    assert!(waits(&h));
    person_says(&mut h, answered(said));
    answers(&mut h, ROOT, &p, refusal(Some(said))).unwrap();
    assert!(!waits(&h));
}

#[test]
fn words_nobody_said_are_kept_for_no_agent() {
    let said = "Keep the old words.";
    // A lead's proposal: the coordinator answers it on no words, and no other agent does.
    let mut h = hub(false);
    person_says(
        &mut h,
        Known::GoalGiven(event::GoalGiven {
            goal: "goal:a".into(),
            lead: LEAD.into(),
        }),
    );
    let p = new_words(&mut h, LEAD);
    person_says(&mut h, answered(said));
    for (by, body, starts) in [
        (LEAD, refusal(Some(said)), "only the coordinator"),
        (IMPL, refusal(Some(said)), "only the coordinator"),
        (ROOT, refusal(Some(said)), "the new words of goal:a are"),
        (ROOT, acceptance(Some(said)), "the new words of goal:a are"),
        (ROOT, acceptance(None), "new words of goal:a are accepted"),
    ] {
        let why = answers(&mut h, by, &p, body).unwrap_err();
        assert!(why.starts_with(starts), "{by}: {why}");
        assert!(waits(&h));
    }
    // A take-back carries none.
    answers(&mut h, LEAD, &p, refusal(None)).unwrap();
    assert!(!waits(&h));
}

/// Read by this hub, written by no command yet (the wire rule).
#[test]
fn the_coordinators_own_words_are_accepted_on_the_persons() {
    let said = "Yes, take the new words.";
    let mut h = hub(false);
    let p = new_words(&mut h, ROOT);
    assert!(answers(&mut h, ROOT, &p, acceptance(Some(said))).is_err());
    person_says(&mut h, answered(said));
    answers(&mut h, ROOT, &p, acceptance(Some(said))).unwrap();
    assert!(!waits(&h));
    assert_eq!(h.state.goals["goal:a"].words.version, 2);
}

/// `goal:s`, whose words are "Open the shop.", made from the text `start` and waiting for its
/// first questions.
fn asks_first(h: &mut Hub, start: Option<&str>) {
    let mut e = Envelope::new(
        board_operator(),
        "project:p",
        Known::GoalCreated(GoalCreated {
            goal: "goal:s".into(),
            project: "project:p".into(),
            text: "Open the shop.".into(),
            known: None,
            proposed: false,
        }),
    );
    e.re = start.map(str::to_string);
    h.append_all(vec![checked(e).unwrap()]).unwrap();
    // The hub's own, as a goal begins.
    let body = workflow(event::WorkflowMode::Interview, None);
    let hub = Actor {
        kind: ActorKind::Hub,
        id: "hub".into(),
    };
    // `checked` takes no writer's event in the hub's own name.
    let e = Envelope::new(hub, "project:p", body).into_event();
    h.append_all(vec![e]).unwrap();
}

fn workflow(mode: event::WorkflowMode, words: Option<&str>) -> Known {
    Known::GoalWorkflow(event::GoalWorkflow {
        goal: "goal:s".into(),
        mode,
        words: words.map(str::to_string),
    })
}

fn skip(h: &mut Hub, words: &str) -> Result<(), String> {
    let body = workflow(event::WorkflowMode::None, Some(words));
    match agent_says(h, ROOT, body) {
        Ok(_) => Ok(()),
        Err(Reject::Forbidden(why) | Reject::Conflict(why)) => Err(why),
        Err(other) => panic!("{other:?}"),
    }
}

/// A text of Start new; its id.
fn start_new(h: &mut Hub, text: &str) -> String {
    let e = Envelope::new(board_operator(), "project:p", tell(ROOT, BOARD_TASK, text));
    let id = e.id.clone();
    h.append_all(vec![checked(e).unwrap()]).unwrap();
    id
}

/// A card with `options`, answered by the person with `answer`.
/// A card the coordinator raised: its id.
fn raised(h: &mut Hub, options: &[&str]) -> String {
    let raw = serde_json::json!({"type": "ask.raised", "data": {
        "question": "How shall the shop begin?", "options": options}});
    let body: Known = serde_json::from_value(raw).unwrap();
    let raised = Envelope::new(agent(ROOT), "project:p", body).task("task:p/1");
    let id = raised.id.clone();
    h.append_all(vec![checked(raised).unwrap()]).unwrap();
    id
}

fn card(h: &mut Hub, options: &[&str], answer: &str) {
    let id = raised(h, options);
    let mut e = Envelope::new(board_operator(), "project:p", answered(answer));
    e.re = Some(id);
    h.append_all(vec![checked(e).unwrap()]).unwrap();
}

const SKIP: &str = "Start without questions.";

#[test]
fn a_skip_rests_on_words_the_person_wrote() {
    let mut h = hub(false);
    asks_first(&mut h, None);
    card(&mut h, &[], "Look at the numbers first.");
    let why = skip(&mut h, SKIP).unwrap_err();
    assert!(
        why.contains("\"Start without questions\" on the goal's page") && why.contains("card"),
        "{why}"
    );
    assert!(skip(&mut h, "yes").is_err());
    // Written after the goal was made.
    card(&mut h, &[], SKIP);
    skip(&mut h, SKIP).unwrap();
}

#[test]
fn a_skip_may_quote_the_text_the_goal_s_words_stand_in() {
    let text = "Open the shop. Start without questions.";
    // The Start new text it was made from.
    let mut h = hub(false);
    let start = start_new(&mut h, text);
    asks_first(&mut h, Some(&start));
    skip(&mut h, SKIP).unwrap();
    // A line typed before the goal was written down from it.
    let mut h = hub(false);
    pane(&mut h, ROOT, Speaker::Person, text);
    asks_first(&mut h, None);
    skip(&mut h, SKIP).unwrap();
}

#[test]
fn a_skip_does_not_quote_the_text_of_another_goal() {
    let mut h = hub(false);
    start_new(&mut h, "Close the stall. Start without questions.");
    let start = start_new(&mut h, "Open the shop.");
    asks_first(&mut h, Some(&start));
    assert!(skip(&mut h, SKIP).is_err());
}

#[test]
fn an_option_pressed_on_a_card_skips_nothing_and_a_note_under_it_does() {
    let options = ["Start without questions.", "Ask me — five questions"];
    for pressed in [options[0], "Ask me", "Ask me — five questions"] {
        let mut h = hub(false);
        asks_first(&mut h, None);
        card(&mut h, &options, pressed);
        let words = match pressed {
            "Ask me" | "Ask me — five questions" => pressed,
            _ => SKIP,
        };
        assert!(skip(&mut h, words).is_err(), "{pressed}");
    }
    let mut h = hub(false);
    asks_first(&mut h, None);
    card(
        &mut h,
        &options,
        &format!("Ask me — five questions — {SKIP}"),
    );
    skip(&mut h, SKIP).unwrap();
}

#[test]
fn after_the_person_reopens_a_goal_no_older_text_skips_its_questions() {
    let mut h = hub(false);
    let start = start_new(&mut h, "Open the shop. Start without questions.");
    asks_first(&mut h, Some(&start));
    let closed = Envelope::new(
        board_operator(),
        "project:p",
        Known::GoalClosed(event::GoalClosed {
            goal: "goal:s".into(),
            outcome: GoalOutcome::Dropped,
            why: None,
        }),
    );
    let id = closed.id.clone();
    h.append_all(vec![checked(closed).unwrap()]).unwrap();
    let back = Known::GoalReopened(event::GoalReopened {
        goal: "goal:s".into(),
    });
    let mut e = Envelope::new(board_operator(), "project:p", back);
    e.re = Some(id);
    h.append_all(vec![checked(e).unwrap()]).unwrap();
    person_says(&mut h, workflow(event::WorkflowMode::Interview, None));
    assert!(skip(&mut h, SKIP).is_err());
}

/// A note of `by`'s put in the log as it stands: the hub's own checks of one are not at issue.
fn noted(h: &mut Hub, by: &str, text: &str) {
    let e = Envelope::new(agent(by), "project:p", note(text));
    h.append_all(vec![checked(e).unwrap()]).unwrap();
}

fn note(text: &str) -> Known {
    Known::DecisionNoted(event::DecisionNoted {
        words: text.into(),
        question: None,
        goal: None,
        said: "chat".into(),
        corrects: None,
        changes: None,
        standing: None,
        quoted: None,
    })
}

/// #3306: a short text an agent wrote and somebody pasted into the pane carries no mark, so a
/// pane line proves nothing with a sentence an agent had written before it.
#[test]
fn a_pane_line_proves_nothing_with_a_sentence_an_agent_wrote_before_it() {
    let words = "Close the goal now.";
    type Source = fn(&mut Hub);
    let agents: [(&str, Source); 3] = [
        ("a note", |h| {
            noted(h, LEAD, "Do this.\nClose the goal now.")
        }),
        ("a reply", |h| {
            pane(h, LEAD, Speaker::Agent, "Say it. Close the goal now.")
        }),
        ("a sentence among others of the quote", |h| {
            noted(h, LEAD, "Close the goal now.")
        }),
    ];
    for (what, writes) in agents {
        let mut h = hub(false);
        writes(&mut h);
        let line = format!("I think so. {words}");
        pane(&mut h, ROOT, Speaker::Person, &line);
        let quote = match what {
            "a sentence among others of the quote" => line.as_str(),
            _ => words,
        };
        let why = end(&mut h, ROOT, GoalOutcome::Dropped, Some(quote)).unwrap_err();
        assert!(why.contains("an agent wrote"), "{what}: {why}");
        assert_eq!(*phase(&h), GoalPhase::Open, "{what}");
    }
    // Written after the line, as a note that quotes the person is: it takes nothing away.
    let mut h = hub(false);
    pane(&mut h, ROOT, Speaker::Person, words);
    noted(&mut h, ROOT, words);
    end(&mut h, ROOT, GoalOutcome::Dropped, Some(words)).unwrap();
    // The board is the person's own: what they write there is not looked for in agents' texts.
    let mut h = hub(false);
    noted(&mut h, LEAD, words);
    person_says(&mut h, tell(ROOT, BOARD_TASK, words));
    end(&mut h, ROOT, GoalOutcome::Dropped, Some(words)).unwrap();
}

/// A record made long after its line was typed carries the typed time, and what an agent wrote
/// in between stays after it.
#[test]
fn a_line_recorded_late_is_judged_by_when_it_was_typed() {
    let words = "Close the goal now.";
    let mut h = hub(false);
    let typed = chrono::Utc::now();
    std::thread::sleep(std::time::Duration::from_millis(5));
    noted(&mut h, ROOT, words);
    let body = Known::SaidKept(SaidKept {
        speaker: Speaker::Person,
        chars: 0,
        text: Some(words.into()),
    });
    let mut e = Envelope::new(agent(ROOT), "project:p", body);
    e.id = ulid::Ulid::from_datetime(typed.into()).to_string();
    e.ts = typed;
    let raw = serde_json::to_value(e).unwrap();
    h.submit_as(&raw, &Scope::Shared(Arc::default())).unwrap();
    // The goal is older than the line, or the line would end nothing.
    h.state.goals.get_mut("goal:a").unwrap().made = typed - chrono::Duration::minutes(1);
    end(&mut h, ROOT, GoalOutcome::Dropped, Some(words)).unwrap();
}

/// #3306: after "Ask me first" only words written later skip, not the goal's own either.
#[test]
fn after_the_person_asks_to_be_asked_first_only_later_words_skip() {
    let mut h = hub(false);
    let start = start_new(&mut h, "Open the shop. Start without questions.");
    asks_first(&mut h, Some(&start));
    std::thread::sleep(std::time::Duration::from_millis(2));
    let press = workflow(event::WorkflowMode::Interview, None);
    // From the work it was skipped into, back to the questions.
    skip(&mut h, SKIP).unwrap();
    person_says(&mut h, press);
    assert!(h.state.goals["goal:s"].asked_first.is_some());
    assert!(skip(&mut h, SKIP).is_err());
    std::thread::sleep(std::time::Duration::from_millis(2));
    // Other words: the skip above stands in the log as the coordinator's text.
    let later = "Just start this one now.";
    pane(&mut h, ROOT, Speaker::Person, later);
    skip(&mut h, later).unwrap();
}

/// #3306: "change it to: ...", written down as a proposal and accepted on that line.
#[test]
fn a_line_that_dictated_the_new_words_accepts_them_though_it_is_older() {
    let dictated = "Change the goal.\nOpen two shops.";
    let proposes = |h: &mut Hub| {
        let body = Known::GoalChangeProposed(event::GoalChangeProposed {
            goal: "goal:a".into(),
            on: 1,
            text: Some("Open two shops.".into()),
            known: None,
            again: None,
            why: "they said so".into(),
        });
        agent_says(h, ROOT, body).unwrap();
        match h.state.goals["goal:a"].asked() {
            Asked::Waiting(p) => p.id.clone(),
            Asked::None => panic!("no new words wait"),
        }
    };
    let mut h = hub(false);
    pane(&mut h, ROOT, Speaker::Person, dictated);
    std::thread::sleep(std::time::Duration::from_millis(2));
    let p = proposes(&mut h);
    answers(&mut h, ROOT, &p, acceptance(Some("Open two shops."))).unwrap();
    // An older line without all of the new words, or with them inside another sentence.
    for line in [
        "Change the goal.\nOpen more shops.",
        "Do not ever Open two shops.",
    ] {
        let mut h = hub(false);
        pane(&mut h, ROOT, Speaker::Person, line);
        std::thread::sleep(std::time::Duration::from_millis(2));
        let p = proposes(&mut h);
        let said = line.lines().last().unwrap();
        let why = answers(&mut h, ROOT, &p, acceptance(Some(said))).unwrap_err();
        assert!(why.contains("were proposed"), "{line}: {why}");
    }
}

/// Who wrote a sentence first decides: what the person wrote before any agent, agents quote.
#[test]
fn what_the_person_wrote_first_stays_theirs_when_an_agent_repeats_it() {
    let words = "Close the goal now.";
    let tick = || std::thread::sleep(std::time::Duration::from_millis(2));
    // The first line is older than the goal, and still says who wrote it first.
    let mut h = hub(false);
    pane(&mut h, ROOT, Speaker::Person, words);
    tick();
    noted(&mut h, LEAD, words);
    tick();
    h.state.goals.get_mut("goal:a").unwrap().made = chrono::Utc::now();
    tick();
    pane(&mut h, ROOT, Speaker::Person, words);
    end(&mut h, ROOT, GoalOutcome::Dropped, Some(words)).unwrap();
    // The agent first: typed twice, it is refused all the same.
    let mut h = hub(false);
    noted(&mut h, LEAD, words);
    tick();
    pane(&mut h, ROOT, Speaker::Person, words);
    pane(&mut h, ROOT, Speaker::Person, words);
    let why = end(&mut h, ROOT, GoalOutcome::Dropped, Some(words)).unwrap_err();
    assert!(why.contains("an agent wrote"), "{why}");
}

/// A pressed option is the asker's wording: it ends no goal.
#[test]
fn a_pressed_option_ends_no_goal_and_the_note_under_it_does() {
    let option = "Close the goal now.";
    let mut h = hub(false);
    card(&mut h, &[option], option);
    assert!(end(&mut h, ROOT, GoalOutcome::Dropped, Some(option)).is_err());
    let note = "And tell the lead why.";
    card(&mut h, &[option], &format!("{option} — {note}"));
    assert!(end(&mut h, ROOT, GoalOutcome::Dropped, Some(option)).is_err());
    end(&mut h, ROOT, GoalOutcome::Dropped, Some(note)).unwrap();
}

/// The person, an agent's tell with their sentence, the proposal, the person again.
#[test]
fn an_agents_tell_between_two_of_the_persons_lines_takes_nothing_from_the_second() {
    let said = "Keep the old words.";
    let tick = || std::thread::sleep(std::time::Duration::from_millis(2));
    let mut h = hub(false);
    pane(&mut h, ROOT, Speaker::Person, said);
    tick();
    let e = Envelope::new(agent(LEAD), "project:p", tell(ROOT, "INFO", said));
    h.append_all(vec![checked(e).unwrap()]).unwrap();
    tick();
    let p = new_words(&mut h, ROOT);
    tick();
    pane(&mut h, ROOT, Speaker::Person, said);
    answers(&mut h, ROOT, &p, refusal(Some(said))).unwrap();
}

/// #3306: their no, pressed or quoted, ends what a dictating line from before it proves. A
/// writer that takes its own proposal back says nothing of the line.
#[test]
fn a_dictating_line_from_before_their_no_accepts_nothing() {
    let dictated = "Change the goal.\nOpen two shops.";
    let tick = || std::thread::sleep(std::time::Duration::from_millis(2));
    let proposes = |h: &mut Hub| {
        let body = Known::GoalChangeProposed(event::GoalChangeProposed {
            goal: "goal:a".into(),
            on: 1,
            text: Some("Open two shops.".into()),
            known: None,
            again: None,
            why: "they said so".into(),
        });
        agent_says(h, ROOT, body).unwrap();
        match h.state.goals["goal:a"].asked() {
            Asked::Waiting(p) => p.id.clone(),
            Asked::None => panic!("no new words wait"),
        }
    };
    let pressed = |h: &mut Hub, re: &str| {
        let mut e = Envelope::new(board_operator(), "project:p", refusal(None));
        e.re = Some(re.to_string());
        h.append_all(vec![checked(e).unwrap()]).unwrap();
    };
    type No<'a> = &'a dyn Fn(&mut Hub, &str);
    let nos: [(&str, No, bool); 3] = [
        ("their press", &pressed, false),
        (
            "their quoted no",
            &|h, re| {
                let said = "No, not that.";
                person_says(h, answered(said));
                answers(h, ROOT, re, refusal(Some(said))).unwrap();
            },
            false,
        ),
        (
            "the writer takes it back",
            &|h, re| {
                answers(h, ROOT, re, refusal(None)).unwrap();
            },
            true,
        ),
    ];
    for (what, no, accepts) in nos {
        let mut h = hub(false);
        pane(&mut h, ROOT, Speaker::Person, dictated);
        tick();
        let p = proposes(&mut h);
        tick();
        no(&mut h, &p);
        assert_eq!(
            h.state.goals["goal:a"].words_refused.is_some(),
            !accepts,
            "{what}"
        );
        tick();
        let p = proposes(&mut h);
        let got = answers(&mut h, ROOT, &p, acceptance(Some("Open two shops.")));
        assert_eq!(got.is_ok(), accepts, "{what}: {got:?}");
    }
    // A snapshot from before holds neither time.
    let h = hub(false);
    let mut old = serde_json::to_value(&h.state.goals["goal:a"]).unwrap();
    for field in ["words_refused", "asked_first"] {
        old.as_object_mut().unwrap().remove(field);
    }
    let old: crate::state::Goal = serde_json::from_value(old).unwrap();
    assert_eq!((old.words_refused, old.asked_first), (None, None));
}

/// #3306: until their checks are built no writer gets `said` or `goal_yes` into the log. The
/// fold takes them.
#[test]
fn a_field_with_no_check_yet_is_taken_from_no_writer() {
    let writes = [
        (
            "ask.answered",
            serde_json::json!({"answer": "y", "msg": "m", "said": "w"}),
        ),
        (
            "goal.accepted",
            serde_json::json!({"goal": "goal:a", "version": 1, "said": "w"}),
        ),
        (
            "goal.resumed",
            serde_json::json!({"goal": "goal:a", "said": "w"}),
        ),
        (
            "goal.ordered",
            serde_json::json!({"goal": "goal:a", "said": "w"}),
        ),
        (
            "project.ordered",
            serde_json::json!({"project": "p", "said": "w"}),
        ),
        (
            "proposal.accepted",
            serde_json::json!({"proposal": "x", "said": "w"}),
        ),
        ("decision.struck", serde_json::json!({"said": "w"})),
        (
            "ask.raised",
            serde_json::json!({"question": "?", "goal_yes": {"option": "y", "goal": "goal:a"}}),
        ),
    ];
    let mut h = hub(false);
    for (kind, data) in writes {
        let body: Known =
            serde_json::from_value(serde_json::json!({"type": kind, "data": data})).unwrap();
        let mut e = Envelope::new(agent(ROOT), "project:p", body);
        e.re = Some(e.id.clone());
        e.task = (kind == "ask.raised").then(|| "task:p/1".to_string());
        h.state.apply(&e.clone().into_event());
        assert!(h.refuses_unchecked(&e).is_err(), "{kind}");
        // The person's alone so far: no agent writes these at all.
        if ["goal.accepted", "decision.struck"].contains(&kind) {
            continue;
        }
        let raw = serde_json::to_value(e).unwrap();
        let got = h.submit_as(&raw, &Scope::Shared(Arc::default()));
        match got {
            Err(Reject::BadRequest(why)) => assert!(why.contains("yet"), "{kind}: {why}"),
            other => panic!("{kind}: {:?}", other.map(|a| a.id)),
        }
    }
}
