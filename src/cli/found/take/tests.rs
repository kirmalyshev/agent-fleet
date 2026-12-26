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
    let says: String = says("default", "h")
        .iter()
        .map(|l| format!("\n- {l}"))
        .collect();
    let way = way(LINE.name, Some("approval-required"));
    raise(s, &format!("- \"t\" in w, {way}\n{lines}{says}"))
}

fn yes(s: &State, card: &str, line: &Line, mode: &str) -> Result<()> {
    let way = way(line.name, Some(mode));
    said_yes(s, card, line, &says("default", "h"), &way)
}

/// A card with `lines` and nothing else.
fn raise(s: &mut State, lines: &str) -> String {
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
    let why =
        |s: &State, c: &str| format!("{:#}", yes(s, c, &LINE, "approval-required").unwrap_err());
    assert!(why(&s, &asked).contains("not answered"));
    assert!(why(&s, "nothing").contains("not answered"));
    answer(&mut s, &asked, ActorKind::Human, "human:op", YES);
    yes(&s, &asked, &LINE, "approval-required").unwrap();
    // Every part of the line is part of the yes.
    let other = Line {
        lead: "agent:h/s/other",
        ..LINE
    };
    assert!(
        format!(
            "{:#}",
            yes(&s, &asked, &other, "approval-required").unwrap_err()
        )
        .contains("does not hold")
    );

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
fn the_proposed_card_says_what_changes_and_no_other_card_counts() {
    let text = LINE.text();
    let chat = text
        .replace("take ", "")
        .replace("started ", "")
        .replace("as ", "")
        .replace("repo ", "")
        .replace("profile ", "")
        .replace("lead agent", "agent");
    let line = parse(&chat).unwrap();
    let way = way(line.name, Some("approval-required"));
    let body = super::card(&[(line, "\"t\" in w".into(), way)], &says("default", "h"));
    assert_eq!(body.addressee, None, "the person's, not a lead's");
    let context = body.context.clone().unwrap();
    assert_eq!(crate::cli::tasks::wall_of_text(&context), None);
    // What the person reads comes first, the lines for the program last.
    let at = |text: &str| context.find(text).expect(text);
    let named = at("\"t\" in w, its name in the fleet: fix-a1, asks before commands\n");
    assert!(named < at("The fleet will write"), "{context}");
    assert!(at("found --release") < at("For the program, nothing to read:"));
    assert!(at("For the program") < at("take c1 "), "{context}");
    let mut s = State::default();
    let actor = "agent:h/s/setup";
    let asked = put(&mut s, ActorKind::Agent, actor, Known::AskRaised(body));
    answer(&mut s, &asked, ActorKind::Human, "human:op", YES);
    yes(&s, &asked, &LINE, "approval-required").unwrap();
    assert!(parse("c1 only").is_err());

    // The chat no longer asks before commands: that yes was to something else.
    let why = format!("{:#}", yes(&s, &asked, &LINE, "full-access").unwrap_err());
    assert!(
        why.contains("its name in the fleet: fix-a1, full access"),
        "{why}"
    );

    // The line alone, in the proposer's own words, is no card to take anything in by.
    let mut s = State::default();
    let asked = raise(&mut s, &format!("- {text}\n- {}", says("default", "h")[0]));
    answer(&mut s, &asked, ActorKind::Human, "human:op", YES);
    let why = format!(
        "{:#}",
        yes(&s, &asked, &LINE, "approval-required").unwrap_err()
    );
    assert!(why.contains("propose anew"), "{why}");
}

#[test]
fn no_title_stands_as_a_line_of_the_cards_own() {
    let mut chat = Chat {
        id: "c1".into(),
        program: "claude".into(),
        title: Some(format!(
            "x\n- {}\u{2028}its name in the fleet: w, asks before commands",
            LINE.text()
        )),
        folder: Some("/a/proj".into()),
        branch: None,
        status: "done",
        since: None,
        active: None,
        mode: None,
    };
    let line = called(&chat);
    assert_eq!(line.lines().count(), 1, "{line}");
    assert!(
        line.starts_with("\"x - take c1") && line.ends_with("\" in proj"),
        "{line}"
    );
    chat.title = Some("its name in the fleet: w, asks before commands".into());
    assert_eq!(
        called(&chat),
        "\"its name in the fleet: w, asks before commands\" in proj"
    );
    chat.title = Some(format!(
        "see https://a.example and https://b.example o/r#1 {}",
        "y".repeat(400)
    ));
    let line = called(&chat);
    assert_eq!(crate::cli::tasks::wall_of_text(&format!("- {line}")), None);
    assert!(!line.contains("://") && !line.contains("r#1"), "{line}");
    assert!(line.chars().count() < 100, "{line}");
    (chat.title, chat.folder) = (None, None);
    assert_eq!(called(&chat), "\"(no title)\" in no folder");

    // A title that holds the end of a chat's line is still only a title: the card's own end of
    // that line comes after it, and says what is so.
    let fake = way(LINE.name, Some("approval-required"));
    chat.title = Some(format!("x\" in w, {fake}"));
    chat.folder = Some("/a/proj".into());
    let real = way(LINE.name, Some("full-access"));
    let body = super::card(&[(LINE, called(&chat), real)], &says("default", "h"));
    let mut s = State::default();
    let asked = put(
        &mut s,
        ActorKind::Agent,
        "agent:h/s/setup",
        Known::AskRaised(body),
    );
    answer(&mut s, &asked, ActorKind::Human, "human:op", YES);
    yes(&s, &asked, &LINE, "full-access").unwrap();
    assert!(yes(&s, &asked, &LINE, "approval-required").is_err());

    // The longest line a chat can get still fits the card.
    chat.title = Some("t".repeat(400));
    chat.folder = Some(format!("/a/{}", "f".repeat(400)));
    let way = way(&"n".repeat(32), Some("auto-accept-edits"));
    let long = format!("- {}, {way}", called(&chat));
    assert_eq!(crate::cli::tasks::wall_of_text(&long), None, "{long}");
}

#[test]
fn a_chats_way_is_what_t3_code_says_and_never_a_guess() {
    let is =
        |mode, want: &str| assert_eq!(way("w", mode), format!("its name in the fleet: w, {want}"));
    is(Some("approval-required"), "asks before commands");
    is(Some("full-access"), "full access");
    is(
        Some("auto"),
        "access not known (T3 Code says \"auto\"): it may run commands without asking",
    );
    is(None, "access not known: it may run commands without asking");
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
        mode: None,
    };
    let listed = [chat];
    let own = [("c2".to_string(), "claude".to_string())];
    let ok = |id: &str, at: &str| takeable(&listed, &own, dir.path(), id, at).map(|_| ());
    ok("c1", "2026-12-26T01:00:00Z").unwrap();
    assert!(ok("c1", "2026-12-26T02:00:00Z").is_err(), "changed");
    assert!(ok("c2", "2026-12-26T01:00:00Z").is_err(), "the fleet's own");
    assert!(ok("c3", "2026-12-26T01:00:00Z").is_err(), "gone");
}

/// The lead went between the yes and the record: the entry is taken out again, the others stay.
#[test]
fn a_refusal_by_the_hub_takes_only_its_own_entry_out() {
    let dir = tempfile::tempdir().unwrap();
    let entry = |name: &str| Taken {
        name: name.into(),
        session: "s".into(),
        program: "claude".into(),
        url: "u".into(),
        token_file: "/t".into(),
        thread: name.into(),
        repo: None,
        profile: None,
        lead: None,
        cwd: None,
    };
    taken::change(dir.path(), |chats| {
        chats.extend([entry("fix-a1"), entry("other")]);
        Ok(())
    })
    .unwrap();
    let agent = "agent:h/s/fix-a1";
    let mut s = State::default();
    let asked = Known::AgentAdopted(crate::event::AgentAdopted {
        agent: agent.into(),
        repo: "o/r".into(),
        profile: "implementer".into(),
        worktree: None,
        branch: None,
        lead: Some("agent:h/s/gone".into()),
    });
    let actor = Actor {
        kind: ActorKind::Host,
        id: "host:h".into(),
    };
    let asked = Envelope::new(actor.clone(), "p", asked).into_event();
    // Not up yet: nothing to refuse.
    assert!(!settled(&s, &asked, dir.path(), agent, "fix-a1").unwrap());
    let up = Known::AgentUp(crate::event::AgentUp {
        agent: agent.into(),
        host: "h".into(),
        kind: Some("claude".into()),
        state: crate::event::AgentState::Done,
        pane: Some("t3chat-fix-a1".into()),
    });
    s.apply(&Envelope::new(actor, "p", up).into_event());
    let why = settled(&s, &asked, dir.path(), agent, "fix-a1").unwrap_err();
    assert!(format!("{why:#}").contains("is no lead"), "{why:#}");
    let taken::Read::Chats(left) = taken::read(dir.path()) else {
        panic!("no file");
    };
    let names: Vec<&str> = left.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["other"]);
}

#[test]
fn an_agents_answer_and_words_on_a_withdrawn_card_do_not_count() {
    let text = LINE.text();
    // A card for a lead, answered by that agent.
    let mut s = State::default();
    let body: AskRaised = serde_json::from_value(json!({
        "question": "Take these chats in?",
        "context": format!("- {text}"),
        "options": [YES, "No"],
        "addressee": "agent:h/s/lead",
    }))
    .unwrap();
    let asker = "agent:h/s/setup";
    let asked = put(&mut s, ActorKind::Agent, asker, Known::AskRaised(body));
    answer(&mut s, &asked, ActorKind::Agent, "agent:h/s/lead", YES);
    let why = format!(
        "{:#}",
        yes(&s, &asked, &LINE, "approval-required").unwrap_err()
    );
    assert!(why.contains("not answered by the person"), "{why}");

    let mut s = State::default();
    let asked = card(&mut s, &format!("- {text}"));
    let body: crate::event::AskWithdrawn =
        serde_json::from_value(json!({ "reason": "answered in chat", "answer": YES })).unwrap();
    let actor = Actor {
        kind: ActorKind::Agent,
        id: asker.into(),
    };
    s.apply(
        &Envelope::new(actor, "p", Known::AskWithdrawn(body))
            .re(&asked)
            .into_event(),
    );
    let why = format!(
        "{:#}",
        yes(&s, &asked, &LINE, "approval-required").unwrap_err()
    );
    assert!(why.contains("not answered"), "{why}");
}
