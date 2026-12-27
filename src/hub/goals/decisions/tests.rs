use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::*;
use crate::event::{Actor, ActorKind, BOARD_ACTOR, Envelope, Event, Known};

const LEAD: &str = "agent:h/s/lead";

struct Log {
    s: State,
    book: Book,
    at: DateTime<Utc>,
}

impl Log {
    /// The lead of `goal:g` in `p`.
    fn new() -> Self {
        let mut l = Log {
            s: State::default(),
            book: Book::default(),
            at: "2026-01-05T10:00:00Z".parse().unwrap(),
        };
        let up = json!({"agent": LEAD, "host": "h", "state": "idle", "pane": "w"});
        l.say("host:h", "agent.up", up, None);
        let role = json!({"agent": LEAD, "level": "domain-lead"});
        l.say(LEAD, "agent.role", role, None);
        let goal = json!({"goal": "goal:g", "project": "p", "text": "t"});
        l.say(LEAD, "goal.created", goal, None);
        l
    }

    fn say(&mut self, actor: &str, ty: &str, data: Value, re: Option<&str>) -> String {
        self.at += Duration::minutes(1);
        let kind = match actor.split(':').next() {
            Some("human") => ActorKind::Human,
            Some("host") => ActorKind::Host,
            _ => ActorKind::Agent,
        };
        let body: Known = serde_json::from_value(json!({"type": ty, "data": data})).unwrap();
        let actor = Actor {
            kind,
            id: actor.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        e.id = ulid::Ulid::from_datetime(self.at.into()).to_string();
        e.ts = self.at;
        e.re = re.map(str::to_string);
        let e: Event = serde_json::from_value(serde_json::to_value(e).unwrap()).unwrap();
        self.s.apply(&e);
        self.book.apply(&self.s, &e);
        e.id
    }

    fn note(&mut self, words: &str, goal: Option<&str>, more: Value) -> String {
        let mut data = json!({"words": words, "said": "chat"});
        if let Some(goal) = goal {
            data["goal"] = goal.into();
        }
        for (k, v) in more.as_object().into_iter().flatten() {
            data[k] = v.clone();
        }
        self.say(LEAD, "decision.noted", data, None)
    }

    fn page(&self, leads: bool) -> Value {
        serde_json::to_value(page(&self.s, &self.book, "p", leads)).unwrap()
    }
}

#[test]
fn the_page_groups_what_holds_and_what_is_struck() {
    let mut l = Log::new();
    let first = l.note("one", Some("goal:g"), json!({}));
    let second = l.note("two", Some("goal:g"), json!({"changes": first}));
    let wrong = l.note("thre", None, json!({}));
    let third = l.note("three", None, json!({"corrects": wrong}));
    let out = l.note("four", None, json!({}));
    let strike = l.say(BOARD_ACTOR, "decision.struck", json!({}), Some(&out));

    let p = l.page(false);
    assert_eq!(p["counts"], json!({"open": 0, "made": 2, "struck": 1}));
    assert!(p["chatSince"].is_string());
    let groups = p["groups"].as_array().unwrap();
    assert_eq!(groups[0]["goal"]["id"], "goal:g");
    let of_goal = &groups[0]["decisions"];
    assert_eq!(of_goal.as_array().unwrap().len(), 1);
    assert_eq!(of_goal[0]["id"], second.as_str());
    assert_eq!(of_goal[0]["changes"]["words"], "one");
    assert_eq!(of_goal[0]["noted"], json!({"by": LEAD, "said": "chat"}));
    assert_eq!(of_goal[0]["canStrike"], true);
    assert!(groups[1].get("goal").is_none());
    let rest = &groups[1]["decisions"];
    assert_eq!(rest[0]["struck"]["id"], strike.as_str());
    assert_eq!(rest[0]["canUndo"], true);
    assert_eq!(rest[1]["id"], third.as_str());
    assert_eq!(rest[1]["was"], "thre");

    // A struck one is in "All notes", marked; the board's new ones are without it.
    let noted: Vec<_> = (noted(&l.s, &l.book).into_iter())
        .map(|n| (n.is_struck(), n.id))
        .collect();
    assert_eq!(noted, [(true, out), (false, third), (false, second)]);
    assert_eq!(made(&l.s, &l.book)["p"], 2);
}

#[test]
fn a_comment_says_who_marked_it_and_a_goal_shows_its_newest_three() {
    let mut l = Log::new();
    let comment = l.note("?", None, json!({}));
    let ask = json!({"question": "q"});
    let ask = l.say(LEAD, "ask.raised", ask, None);
    let answer = json!({"answer": "what do you mean", "msg": ask});
    let answer = l.say(BOARD_ACTOR, "ask.answered", answer, Some(&ask));
    l.say(
        LEAD,
        "answer.marked",
        json!({"decision": false}),
        Some(&answer),
    );
    for words in ["a", "b", "c", "d"] {
        l.note(words, Some("goal:g"), json!({}));
    }
    l.say(
        LEAD,
        "goal.changed",
        json!({"goal": "goal:g", "on": 1, "text": "u"}),
        None,
    );

    let p = l.page(false);
    assert_eq!(p["comments"][0]["id"], answer.as_str());
    assert_eq!(p["comments"][0]["markedBy"], LEAD);
    assert_eq!(p["groups"][0]["decisions"][0]["version"], 1);
    assert_eq!(p["groups"][1]["decisions"][0]["id"], comment.as_str());
    let (newest, all) = of_goal(&l.s, &l.book, "goal:g");
    let words: Vec<_> = newest.iter().map(|d| d.words.as_str()).collect();
    assert_eq!((words, all), (vec!["d", "c", "b"], 4));
}

#[test]
fn an_answer_of_a_lead_says_who_gave_it() {
    let mut l = Log::new();
    let worker = "agent:h/s/worker";
    let up = json!({"agent": worker, "host": "h", "state": "idle", "pane": "w2"});
    l.say("host:h", "agent.up", up, None);
    let role = json!({"agent": worker, "level": "implementer", "lead": LEAD});
    l.say(LEAD, "agent.role", role, None);
    let ask = l.say(
        worker,
        "ask.raised",
        json!({"question": "q", "addressee": LEAD}),
        None,
    );
    let answer = json!({"answer": "do it", "msg": ask});
    let answer = l.say(LEAD, "ask.answered", answer, Some(&ask));
    l.note("mine", None, json!({}));
    let leads = l.page(true);
    let theirs = &leads["groups"][0]["decisions"][0];
    assert_eq!(theirs["id"], answer.as_str());
    assert_eq!(theirs["answeredBy"], LEAD);
    let persons = l.page(false);
    assert!(
        persons["groups"][0]["decisions"][0]
            .get("answeredBy")
            .is_none()
    );
}

#[test]
fn the_inbox_has_only_what_was_written_down_since_there_are_goals() {
    let mut l = Log::new();
    let ask = l.say(LEAD, "ask.raised", json!({"question": "q"}), None);
    let told = json!({"answer": "old", "reason": "said in chat"});
    l.say(LEAD, "ask.withdrawn", told, Some(&ask));
    assert_eq!(noted(&l.s, &l.book).len(), 1);
    for g in l.s.goals.values_mut() {
        g.versions[0].at = l.at + Duration::minutes(1);
    }
    l.at += Duration::minutes(1);
    let new = l.note("new", None, json!({}));
    let shown: Vec<_> = (noted(&l.s, &l.book).into_iter()).map(|n| n.id).collect();
    assert_eq!(shown, [new]);
    assert_eq!(l.page(false)["counts"]["made"], 2);
}

#[test]
fn a_leads_marked_answer_is_no_comment_of_the_person() {
    let mut l = Log::new();
    let worker = "agent:h/s/worker";
    let up = json!({"agent": worker, "host": "h", "state": "idle", "pane": "w2"});
    l.say("host:h", "agent.up", up, None);
    let role = json!({"agent": worker, "level": "implementer", "lead": LEAD});
    l.say(LEAD, "agent.role", role, None);
    let ask = json!({"question": "q", "addressee": LEAD});
    let ask = l.say(worker, "ask.raised", ask, None);
    let answer = json!({"answer": "why?", "msg": ask});
    let answer = l.say(LEAD, "ask.answered", answer, Some(&ask));
    l.say(
        worker,
        "answer.marked",
        json!({"decision": false}),
        Some(&answer),
    );
    assert_eq!(l.page(false)["comments"], json!([]));
    assert_eq!(l.page(true)["comments"][0]["id"], answer.as_str());
}
