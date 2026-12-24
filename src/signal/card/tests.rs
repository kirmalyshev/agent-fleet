//! The check over turns of real coordinator transcripts of 23 Dec 2026, cut to the lines it
//! reads, names and paths replaced.

use super::*;
use crate::event::*;

const ME: &str = "agent:h/s/coordinator";

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("fixtures/", $name, ".jsonl"))
    };
}

fn apply(s: &mut State, at: &str, body: Known) -> String {
    let actor = Actor {
        kind: ActorKind::Agent,
        id: ME.into(),
    };
    let mut e = Envelope::new(actor, "p", body);
    e.ts = at.parse().unwrap();
    s.apply(&e.clone().into_event());
    e.id
}

fn state(level: Level) -> State {
    let mut s = State::default();
    let role = AgentRole {
        agent: ME.into(),
        level: Some(level),
        lead: None,
        domain: None,
    };
    apply(&mut s, "2026-12-23T00:00:00Z", Known::AgentRole(role));
    s
}

fn raise(s: &mut State, at: &str) -> String {
    let ask = serde_json::from_value(json!({ "question": "which?" })).unwrap();
    apply(s, at, Known::AskRaised(ask))
}

/// The fixture's last text: what the `Stop` input's `last_assistant_message` holds.
fn last_message(transcript: &str) -> String {
    let e: Value = serde_json::from_str(transcript.lines().last().unwrap()).unwrap();
    e["message"]["content"][0]["text"].as_str().unwrap().into()
}

fn refused(s: &State, transcript: &str) -> bool {
    let message = last_message(transcript);
    asks_question(&message) && uncarded(s, ME, &message, &turn(transcript).unwrap())
}

const MISSED: [&str; 4] = [
    fixture!("missed-description"),
    fixture!("missed-description-again"),
    fixture!("missed-history"),
    fixture!("missed-limit"),
];

#[test]
fn the_missed_questions_are_caught() {
    for level in [
        Level::RootCoordinator,
        Level::DomainLead,
        Level::ImplementationLead,
    ] {
        let mut s = state(level);
        // An older card of another question is open, and the turn does not name it.
        raise(&mut s, "2026-12-23T10:00:00Z");
        for t in MISSED {
            assert!(refused(&s, t), "{level:?}: {t}");
        }
    }
}

#[test]
fn ordinary_reports_pass() {
    let s = state(Level::RootCoordinator);
    for t in [
        fixture!("report-nothing-needed"),
        fixture!("report-link-later"),
        fixture!("report-offer"),
        fixture!("report-cards-left"),
    ] {
        assert!(!refused(&s, t), "{t}");
    }
}

#[test]
fn a_card_raised_in_the_turn_passes() {
    let t = fixture!("carded");
    let mut s = state(Level::RootCoordinator);
    assert!(refused(&s, t));
    raise(&mut s, "2026-12-23T22:15:22Z");
    assert!(!refused(&s, t));
}

#[test]
fn an_open_card_named_in_the_turn_or_the_message_passes() {
    let mut s = state(Level::RootCoordinator);
    let id = raise(&mut s, "2026-12-23T10:00:00Z");
    let t = fixture!("missed-limit");
    let turn = turn(t).unwrap();
    let message = format!("{} ({id})", last_message(t));
    assert!(!uncarded(&s, ME, &message, &turn));
    let called = Turn {
        said: format!("agent-fleet ask ls | grep {id}"),
        ..turn
    };
    assert!(!uncarded(&s, ME, &last_message(t), &called));
}

#[test]
fn implementers_and_agents_without_a_role_are_not_checked() {
    for s in [state(Level::Implementer), State::default()] {
        for t in MISSED {
            assert!(!refused(&s, t));
        }
    }
}

#[test]
fn the_turn_starts_at_the_last_prompt_not_at_a_note_or_a_tool_result() {
    let t = [
        r#"{"type":"user","timestamp":"2026-12-23T10:00:00Z","isMeta":true,"promptSource":"system","message":{"content":"scheduled check"}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"first"}]}}"#,
        r#"{"type":"user","timestamp":"2026-12-23T11:00:00Z","isMeta":true,"message":{"content":[{"type":"text","text":"a skill's body"}]}}"#,
        r#"{"type":"user","timestamp":"2026-12-23T12:00:00Z","message":{"content":[{"type":"tool_result","content":"ask ls: 01X"}]}}"#,
    ]
    .join("\n");
    let turn = turn(&t).unwrap();
    assert_eq!(turn.start.to_rfc3339(), "2026-12-23T10:00:00+00:00");
    assert_eq!(turn.said, "first\n");
}

#[test]
fn only_a_question_of_the_message_itself_counts() {
    for yes in [
        "Merge it?",
        "**Ship it?** My advice: yes.",
        "Ставим три? Да.",
        "- the limit: five?\n- no more",
    ] {
        assert!(asks_question(yes), "{yes}");
    }
    for no in [
        "Done.",
        "```\nis it?\n```",
        "> why?",
        "He asked \"why?\" and I answered.",
        "The card «Ставим три?» is answered.",
        "Run `test -f x ?` now.",
        "[the page](https://example.com/a?b=1) is up: https://example.com/?c=2",
    ] {
        assert!(!asks_question(no), "{no}");
    }
}

/// Once a turn, and never for a subagent or another event: refused before anything is asked of
/// herdr or the hub.
#[tokio::test]
async fn the_hook_is_silent_on_a_retry_a_subagent_and_other_events() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        dir: dir.path().into(),
    };
    let stop = json!({ "hook_event_name": "Stop", "last_assistant_message": "Merge it?",
        "transcript_path": "/nowhere" });
    for (key, value) in [
        ("stop_hook_active", json!(true)),
        ("agent_id", json!("a1")),
        ("hook_event_name", json!("SubagentStop")),
    ] {
        let mut v = stop.clone();
        v[key] = value;
        let got = hook(&paths, None, None, "h", &v.to_string(), |_| {
            panic!("{key}: nothing is looked up")
        })
        .await;
        assert_eq!(got, None, "{key}");
    }
}
