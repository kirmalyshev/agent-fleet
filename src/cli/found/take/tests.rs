use serde_json::json;

use super::*;
use crate::event::{AskAnswered, AskRaised};

const LINE: Line = Line {
    id: "c1",
    started: "2026-12-26T01:00:00Z",
    name: "fix-a1",
    repo: "o/r",
    profile: "implementer",
    lead: "agent:h/s/lead",
};

fn put(s: &mut State, kind: ActorKind, id: &str, body: Known) -> String {
    let actor = Actor {
        kind,
        id: id.into(),
    };
    let e = Envelope::new(actor, "p", body).into_event();
    let id = e.id.clone();
    s.apply(&e);
    id
}

fn card(s: &mut State, lines: &str) -> String {
    let body: AskRaised = serde_json::from_value(json!({
        "question": "Take these chats in?",
        "context": lines,
        "options": [YES, "No"],
    }))
    .unwrap();
    put(
        s,
        ActorKind::Agent,
        "agent:h/s/setup",
        Known::AskRaised(body),
    )
}

fn answer(s: &mut State, card: &str, kind: ActorKind, by: &str, text: &str) {
    let body: AskAnswered = serde_json::from_value(json!({ "answer": text, "msg": "m1" })).unwrap();
    let actor = Actor {
        kind,
        id: by.into(),
    };
    s.apply(
        &Envelope::new(actor, "p", Known::AskAnswered(body))
            .re(card)
            .into_event(),
    );
}

#[test]
fn only_the_persons_yes_to_the_newest_card_that_names_the_line_counts() {
    let text = LINE.text();
    let mut s = State::default();
    let asked = card(&mut s, &format!("- {text}"));
    let why = |s: &State, c: &str| format!("{:#}", said_yes(s, c, &LINE).unwrap_err());
    assert!(why(&s, &asked).contains("not answered"));
    assert!(why(&s, "nothing").contains("not answered"));
    answer(&mut s, &asked, ActorKind::Human, "human:op", YES);
    said_yes(&s, &asked, &LINE).unwrap();
    // Every part of the line is part of the yes.
    let other = Line {
        lead: "agent:h/s/other",
        ..LINE
    };
    assert!(format!("{:#}", said_yes(&s, &asked, &other).unwrap_err()).contains("does not hold"));

    let mut s = State::default();
    let asked = card(&mut s, &format!("- {text}"));
    answer(&mut s, &asked, ActorKind::Human, "human:op", "No");
    assert!(why(&s, &asked).contains("was answered"));

    let mut s = State::default();
    let asked = card(&mut s, &format!("- {text}"));
    answer(&mut s, &asked, ActorKind::Human, "human:op", YES);
    std::thread::sleep(std::time::Duration::from_millis(5));
    card(&mut s, &format!("- take {} started x as y", LINE.id));
    assert!(why(&s, &asked).contains("older than card"));
}

#[test]
fn a_chat_that_changed_or_is_the_fleets_own_is_not_taken() {
    let dir = tempfile::tempdir().unwrap();
    let chat = Chat {
        id: "c1".into(),
        program: "claude".into(),
        title: None,
        folder: Some("/w".into()),
        branch: None,
        status: "done",
        since: Some("2026-12-26T01:00:00Z".parse().unwrap()),
        active: None,
    };
    let listed = [chat];
    let own = [("c2".to_string(), "claude".to_string())];
    let ok = |id: &str, at: &str| takeable(&listed, &own, dir.path(), id, at).map(|_| ());
    ok("c1", "2026-12-26T01:00:00Z").unwrap();
    assert!(ok("c1", "2026-12-26T02:00:00Z").is_err(), "changed");
    assert!(ok("c2", "2026-12-26T01:00:00Z").is_err(), "the fleet's own");
    assert!(ok("c3", "2026-12-26T01:00:00Z").is_err(), "gone");
}
