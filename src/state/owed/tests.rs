use super::*;
use crate::event::*;

const ME: &str = "agent:h/s/asker";
const LEAD: &str = "agent:h/s/lead";
const OTHER: &str = "agent:h/s/other";
const ROOT: &str = "agent:h/s/root";

/// A log written by hand: every event at a minute of its own choosing.
struct Log {
    s: State,
    events: Vec<Event>,
}

fn t(min: i64) -> DateTime<Utc> {
    "2026-12-30T00:00:00Z".parse::<DateTime<Utc>>().unwrap() + chrono::Duration::minutes(min)
}

impl Log {
    fn put(&mut self, min: i64, by: &str, re: Option<&str>, body: Known) -> String {
        let kind = match by.split(':').next() {
            Some("agent") => ActorKind::Agent,
            Some("host") => ActorKind::Host,
            Some("human") => ActorKind::Human,
            _ => ActorKind::Hub,
        };
        let mut e = Envelope::new(
            Actor {
                kind,
                id: by.into(),
            },
            "p",
            body,
        );
        e.ts = t(min);
        // The life of an agent is read off the id of its `agent.up`.
        e.id = ulid::Ulid::from_parts(
            e.ts.timestamp_millis() as u64,
            self.events.len() as u128 + 1,
        )
        .to_string();
        if let Some(re) = re {
            e = e.re(re);
        }
        let e = e.into_event();
        self.s.apply(&e);
        self.events.push(e.clone());
        e.id
    }

    fn up(&mut self, min: i64, agent: &str, lead: Option<&str>) {
        let up = AgentUp {
            agent: agent.into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: Some(format!("pane-{agent}")),
        };
        self.put(min, "host:h", None, Known::AgentUp(up));
        let level = match lead {
            None => Level::RootCoordinator,
            Some(_) => Level::Implementer,
        };
        let since = t(min);
        self.s.roles.insert(
            agent.into(),
            Role {
                level,
                lead: lead.map(Into::into),
                domain: None,
                by: ROOT.into(),
                since,
            },
        );
    }

    fn new() -> Self {
        let mut l = Log {
            s: State::default(),
            events: Vec::new(),
        };
        l.up(0, ROOT, None);
        for a in [LEAD, ME, OTHER] {
            l.up(0, a, Some(ROOT));
        }
        l
    }

    fn tell(&mut self, min: i64, from: &str, to: &str, kind: &str, reference: &str) -> String {
        self.put(min, from, None, sent(to, kind, reference, None, None))
    }

    fn delivered(&mut self, min: i64, id: &str, to: &str) {
        let body = MsgDelivered {
            to: to.into(),
            observed: AgentState::Working,
            rung: None,
            attempts: Some(1),
            ack: true,
            session: None,
            taken: false,
        };
        self.put(min, "host:h", Some(id), Known::MsgDelivered(body));
    }

    fn read(&mut self, min: i64, id: &str, by: &str) {
        self.put(min, by, Some(id), Known::MsgRead(MsgRead {}));
    }

    fn state(&mut self, min: i64, agent: &str, state: AgentState) {
        let body = AgentStateChanged {
            bg_job: None,
            agent: agent.into(),
            state,
            session: None,
        };
        self.put(min, "host:h", None, Known::AgentState(body));
    }

    fn down(&mut self, min: i64, agent: &str) {
        let body = serde_json::from_value(serde_json::json!({"agent": agent})).unwrap();
        self.put(min, "host:h", None, Known::AgentDown(body));
    }

    /// A question that `to` read a minute after it was asked.
    fn asked(&mut self, min: i64, to: &str, kind: &str, reference: &str) -> String {
        let id = self.tell(min, ME, to, kind, reference);
        self.delivered(min, &id, to);
        self.read(min + 1, &id, to);
        id
    }

    /// Writes what the hub would at `min`, as `(kind, to, text)`.
    fn hub(&mut self, min: i64) -> Vec<(String, String, String)> {
        let due = self.s.owed_reminders(t(min));
        (due.into_iter())
            .map(|(re, d)| {
                let said = (d.kind.clone(), d.to.clone(), d.text.clone());
                self.put(min, "hub", Some(&re), Known::MsgSent(d));
                said
            })
            .collect()
    }

    /// The kinds and recipients the hub writes from `from` to `to`, looking each minute.
    fn run(&mut self, from: i64, to: i64) -> Vec<(i64, String, String)> {
        (from..=to)
            .flat_map(|m| {
                let said = self.hub(m);
                said.into_iter().map(move |(k, to, _)| (m, k, to))
            })
            .collect()
    }

    fn open(&self, id: &str) -> bool {
        self.s.still_owed(&self.s.owed[id])
    }
}

fn sent(to: &str, kind: &str, reference: &str, group: Option<&str>, by: Option<i64>) -> Known {
    Known::MsgSent(MsgSent {
        to: to.into(),
        kind: kind.into(),
        reference: reference.into(),
        text: "which way?".into(),
        closes: Vec::new(),
        group: group.map(Into::into),
        answer_by: by.map(t),
    })
}

fn said(min: i64, kind: &str, to: &str) -> (i64, String, String) {
    (min, kind.into(), to.into())
}

#[test]
fn a_question_read_and_not_answered_rings_once_then_its_sender_is_told_once() {
    for kind in ["ASK", "QUESTION"] {
        let mut l = Log::new();
        let id = l.asked(1, LEAD, kind, "o/r#1");
        assert!(l.s.waiting.is_empty(), "the old rule has no part in it");
        assert_eq!(l.run(2, 11), []);
        let ring = l.hub(12);
        let [(what, to, text)] = ring.as_slice() else {
            panic!("{ring:?}")
        };
        assert_eq!((what.as_str(), to.as_str()), (STILL_WAITING, LEAD));
        assert!(text.contains("which way?"), "{text}");
        assert!(
            text.contains("`agent-fleet tell asker ANSWER 'o/r#1' \"<text>\"`"),
            "{text}"
        );
        // The ring is never delivered here, so the second term is the longest one.
        assert_eq!(l.run(13, 41), []);
        let told = l.hub(42);
        let [(what, to, text)] = told.as_slice() else {
            panic!("{told:?}")
        };
        assert_eq!((what.as_str(), to.as_str()), (UNANSWERED, ME));
        assert!(text.contains("idle 42 min"), "{text}");
        assert_eq!(l.run(43, 600), [], "nothing more, ever");
        assert!(l.open(&id), "still owed all the same");
    }
}

#[test]
fn the_second_term_counts_from_the_rings_delivery() {
    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r");
    assert_eq!(l.run(2, 12), [said(12, STILL_WAITING, LEAD)]);
    let ring = l.events.last().unwrap().id.clone();
    l.delivered(13, &ring, LEAD);
    assert_eq!(l.run(13, 60), [said(23, UNANSWERED, ME)]);
}

#[test]
fn a_turn_counts_from_its_end_and_thirty_minutes_at_most() {
    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r");
    l.state(3, LEAD, AgentState::Working);
    l.state(15, LEAD, AgentState::Idle);
    assert_eq!(l.run(4, 25), [said(25, STILL_WAITING, LEAD)]);

    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r");
    l.state(3, LEAD, AgentState::Working);
    assert_eq!(l.run(4, 40), [said(32, STILL_WAITING, LEAD)]);

    // A program whose state is not known: only the thirty minutes count.
    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r");
    l.state(3, LEAD, AgentState::Unknown);
    assert_eq!(l.run(4, 40), [said(32, STILL_WAITING, LEAD)]);
}

#[test]
fn a_named_time_counts_whatever_the_turn_does() {
    let mut l = Log::new();
    let id = l.put(1, ME, None, sent(LEAD, "ASK", "r", None, Some(6)));
    l.delivered(1, &id, LEAD);
    l.read(2, &id, LEAD);
    l.state(3, LEAD, AgentState::Working);
    assert_eq!(l.run(3, 20), [said(6, STILL_WAITING, LEAD)]);
}

#[test]
fn an_answer_on_the_ref_closes_and_an_ack_does_not() {
    for (kind, closes) in [
        ("ANSWER", true),
        ("GO", true),
        ("INFO", true),
        // A question back on the same ref is a reply to it.
        ("QUESTION", true),
        ("ASK", true),
        ("ACK", false),
    ] {
        let mut l = Log::new();
        let id = l.asked(1, LEAD, "ASK", "r");
        l.tell(3, LEAD, ME, kind, "r");
        assert_eq!(l.open(&id), !closes, "{kind}");
        if closes {
            assert_eq!(l.s.owed[&id].phase, TellPhase::Answered { at: t(3) });
        }
        let rings = l.run(4, 20).iter().filter(|(_, _, to)| to == LEAD).count();
        assert_eq!(rings, usize::from(!closes), "{kind}");
    }
}

#[test]
fn an_answer_on_another_ref_closes_the_only_open_question() {
    for (kind, closes) in [
        ("ANSWER", true),
        ("GO", true),
        ("INFO", false),
        ("FYI", false),
        ("ACK", false),
        // Two agents that ask each other do not answer each other.
        ("QUESTION", false),
        ("ASK", false),
        ("BLOCKED", false),
    ] {
        let mut l = Log::new();
        let id = l.asked(1, LEAD, "ASK", "r");
        l.tell(3, LEAD, ME, kind, "elsewhere");
        assert_eq!(l.open(&id), !closes, "{kind}");
    }
}

#[test]
fn with_several_open_another_ref_closes_none_and_tell_names_them() {
    let mut l = Log::new();
    let one = l.asked(1, LEAD, "ASK", "r1");
    let two = l.asked(2, LEAD, "QUESTION", "r 2");
    let hint = |l: &Log, to: &str, kind: &str, reference: &str| {
        l.s.owed_hint(LEAD, to, kind, reference, t(5))
    };
    let said = hint(&l, ME, "ANSWER", "x").unwrap();
    assert!(said.contains("tell asker ANSWER r1 \"<text>\""), "{said}");
    assert!(
        said.contains("tell asker ANSWER 'r 2' \"<text>\""),
        "{said}"
    );
    assert_eq!(hint(&l, ME, "ANSWER", "r1"), None);
    // The answer went to somebody else: the one who asked is named.
    let said = hint(&l, OTHER, "ANSWER", "r1").unwrap();
    assert!(said.contains("asker still waits"), "{said}");
    assert!(!said.contains("r 2"), "{said}");
    assert_eq!(hint(&l, OTHER, "ANSWER", "x"), None);

    l.tell(5, LEAD, ME, "ANSWER", "x");
    assert!(l.open(&one) && l.open(&two));
    l.tell(6, LEAD, OTHER, "ANSWER", "r1");
    assert!(l.open(&one), "an answer to another agent closes nothing");
    l.tell(7, LEAD, ME, "ANSWER", "r1");
    assert!(!l.open(&one) && l.open(&two));
}

#[test]
fn one_answer_closes_every_question_of_one_sender_on_that_ref_and_a_named_one_alone() {
    let mut l = Log::new();
    let ids = [
        l.asked(1, LEAD, "ASK", "r"),
        l.asked(2, LEAD, "QUESTION", "r"),
    ];
    l.tell(5, LEAD, ME, "ANSWER", "r");
    assert!(ids.iter().all(|id| !l.open(id)));

    let mut l = Log::new();
    let ids = [
        l.asked(1, LEAD, "ASK", "r"),
        l.asked(2, LEAD, "QUESTION", "r"),
    ];
    l.tell(5, LEAD, ME, "ANSWER", &ids[1]);
    assert!(l.open(&ids[0]) && !l.open(&ids[1]));
}

#[test]
fn an_answer_written_before_the_question_does_not_close_it() {
    let mut l = Log::new();
    let id = l.asked(10, LEAD, "ASK", "r");
    l.tell(9, LEAD, ME, "ANSWER", "r");
    assert!(l.open(&id));
    l.tell(12, LEAD, ME, "ANSWER", "r");
    assert!(!l.open(&id));
}

#[test]
fn only_an_agents_ask_or_question_to_an_agent_owes_an_answer() {
    let mut l = Log::new();
    for by in ["host:h", "hub", "human:kim"] {
        l.tell(1, by, LEAD, "ASK", "r");
    }
    for kind in ["BLOCKED", "READY", "INFO", "UNANSWERED", "STILL-WAITING"] {
        l.tell(1, ME, LEAD, kind, "r");
    }
    l.tell(1, ME, ME, "ASK", "r");
    l.tell(1, ME, "peer:b/lead", "ASK", "r");
    assert!(l.s.owed.is_empty(), "{:?}", l.s.owed);
    assert!(l.s.waiting.contains_key(ME), "BLOCKED stays with Waiting");
}

#[test]
fn a_question_withdrawn_or_answered_by_a_third_agent_is_bounded() {
    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r");
    l.tell(3, ME, LEAD, "INFO", "r");
    l.tell(4, OTHER, ME, "ANSWER", "r");
    let got = l.run(5, 600);
    let kinds: Vec<&str> = got.iter().map(|(_, k, _)| k.as_str()).collect();
    assert_eq!(kinds, [STILL_WAITING, UNANSWERED]);
}

#[test]
fn an_unread_question_is_not_rung_and_its_sender_is_told_unless_an_unread_letter_did() {
    // The recipient's host is away: it wrote nothing in the time it has for its letter.
    let mut l = Log::new();
    l.tell(1, ME, LEAD, "ASK", "r");
    let mut got = Vec::new();
    for m in 2..=100 {
        got.extend(l.hub(m).into_iter().map(|s| (m, s)));
    }
    let [(31, (kind, to, text))] = got.as_slice() else {
        panic!("{got:?}")
    };
    assert_eq!((kind.as_str(), to.as_str()), (UNANSWERED, ME));
    assert!(text.contains("never delivered"), "{text}");

    let mut l = Log::new();
    let id = l.tell(1, ME, LEAD, "ASK", "r");
    l.delivered(2, &id, LEAD);
    assert_eq!(l.run(3, 16), []);
    let told = l.hub(17);
    assert!(told[0].2.contains("not read, idle"), "{told:?}");

    // At rest only since a moment ago: its host writes first.
    let mut l = Log::new();
    let id = l.tell(1, ME, LEAD, "ASK", "r");
    l.delivered(2, &id, LEAD);
    l.state(3, LEAD, AgentState::Working);
    l.state(20, LEAD, AgentState::Idle);
    assert_eq!(l.run(4, 30), [said(25, UNANSWERED, ME)]);

    // A turn of 40 minutes: no letter of its host, none of the hub, and it is rung once read.
    let mut l = Log::new();
    l.state(1, LEAD, AgentState::Working);
    let id = l.tell(1, ME, LEAD, "ASK", "r");
    l.delivered(2, &id, LEAD);
    l.state(41, LEAD, AgentState::Idle);
    l.read(42, &id, LEAD);
    assert_eq!(l.run(3, 60), [said(52, STILL_WAITING, LEAD)]);

    // Its host died in the middle of the turn.
    let mut l = Log::new();
    l.state(1, LEAD, AgentState::Working);
    let id = l.tell(1, ME, LEAD, "ASK", "r");
    l.delivered(2, &id, LEAD);
    assert_eq!(l.run(3, 200), [said(67, UNANSWERED, ME)]);

    // The letter is in the log: the sender knows. Once read, the terms run as ever.
    let mut l = Log::new();
    let id = l.tell(1, ME, LEAD, "ASK", "r");
    l.delivered(2, &id, LEAD);
    let letter = sent(ME, UNREAD, "r", None, None);
    l.put(11, "host:h", Some(&id), letter);
    assert_eq!(l.run(12, 60), []);
    l.read(61, &id, LEAD);
    assert_eq!(l.run(61, 80), [said(71, STILL_WAITING, LEAD)]);
}

#[test]
fn an_agent_at_a_prompt_or_stopped_is_not_rung_and_its_sender_is_told() {
    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r");
    l.state(3, LEAD, AgentState::Blocked);
    assert_eq!(l.run(4, 12), []);
    let told = l.hub(13);
    let [(kind, to, text)] = told.as_slice() else {
        panic!("{told:?}")
    };
    assert_eq!((kind.as_str(), to.as_str()), (UNANSWERED, ME));
    assert!(text.contains("at a prompt"), "{text}");
    assert_eq!(l.run(14, 200), []);
}

#[test]
fn all_that_one_agent_owes_goes_in_one_ring() {
    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r1");
    l.asked(1, LEAD, "QUESTION", "r2");
    let id = l.tell(1, OTHER, LEAD, "ASK", "r3");
    l.delivered(1, &id, LEAD);
    l.read(2, &id, LEAD);
    let ring = l.hub(12);
    let [(_, _, text)] = ring.as_slice() else {
        panic!("{ring:?}")
    };
    for reference in ["r1", "r2", "r3"] {
        assert!(text.contains(reference), "{text}");
    }
    assert!(l.s.owed.values().all(|o| !o.chase.is_quiet()));
    let told = l.run(13, 200);
    assert_eq!(told.len(), 3, "one a question: {told:?}");
}

#[test]
fn an_agent_that_ended_is_not_rung_and_a_restart_is_waited_for() {
    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r");
    l.down(3, LEAD);
    assert_eq!(l.run(3, 12), [], "it may come back");
    let told = l.hub(13);
    let [(kind, to, text)] = told.as_slice() else {
        panic!("{told:?}")
    };
    assert_eq!((kind.as_str(), to.as_str()), (UNANSWERED, ME));
    assert!(text.contains("ended"), "{text}");

    // The sender is gone: silence.
    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r");
    l.down(3, ME);
    assert_eq!(l.run(3, 200), []);
}

#[test]
fn a_successor_owes_what_its_predecessor_did_and_its_time_begins_anew() {
    let next = "agent:h/s/lead-2";
    let mut l = Log::new();
    let id = l.asked(1, LEAD, "ASK", "r");
    l.up(8, next, Some(ROOT));
    l.down(8, LEAD);
    l.s.successors.insert(LEAD.into(), next.into());
    assert_eq!(l.run(8, 18), [said(18, STILL_WAITING, next)]);
    l.tell(19, next, ME, "ANSWER", "r");
    assert!(!l.open(&id));

    // The sender's successor hears that no answer came, and gets the answer.
    let mut l = Log::new();
    let id = l.asked(1, LEAD, "ASK", "r");
    l.up(3, next, Some(ROOT));
    l.down(3, ME);
    l.s.successors.insert(ME.into(), next.into());
    let got = l.run(4, 200);
    assert_eq!(got.last().unwrap(), &said(42, UNANSWERED, next));
    l.tell(201, LEAD, next, "ANSWER", "r");
    assert!(!l.open(&id));
}

#[test]
fn a_question_to_the_role_is_owed_by_whoever_holds_it() {
    let mut l = Log::new();
    let id = l.tell(1, ME, COORDINATOR, "QUESTION", "r");
    l.delivered(1, &id, ROOT);
    l.read(2, &id, ROOT);
    assert_eq!(l.run(3, 12), [said(12, STILL_WAITING, ROOT)]);
    l.tell(13, ROOT, ME, "ANSWER", "r");
    assert!(!l.open(&id));
}

#[test]
fn a_question_in_a_digest_counts_from_the_digests_delivery() {
    let mut l = Log::new();
    let id = l.tell(1, ME, COORDINATOR, "QUESTION", "r");
    let digest = Known::MsgSent(MsgSent {
        to: COORDINATOR.into(),
        kind: TELL_DIGEST.into(),
        reference: "digest".into(),
        text: "one tell".into(),
        closes: vec![id.clone()],
        group: None,
        answer_by: None,
    });
    let digest = l.put(5, "host:h", None, digest);
    assert_eq!(l.s.owed[&id].phase, TellPhase::Sent);
    l.delivered(6, &digest, ROOT);
    assert_eq!(l.s.owed[&id].phase, TellPhase::Delivered { at: t(6) });
    l.read(7, &digest, ROOT);
    assert_eq!(l.s.owed[&id].phase, TellPhase::Read { at: t(7) });
}

#[test]
fn a_broadcast_rings_the_missing_alone_and_its_sender_hears_once() {
    let mut l = Log::new();
    let ids: Vec<String> = [LEAD, OTHER, ROOT]
        .into_iter()
        .map(|to| {
            let id = l.put(1, ME, None, sent(to, "ASK", "r", Some("g"), None));
            l.delivered(1, &id, to);
            l.read(2, &id, to);
            id
        })
        .collect();
    l.tell(3, ROOT, ME, "ANSWER", "r");
    l.down(4, OTHER);
    // One of them ended, the other is still rung: the sender hears of both at once.
    assert_eq!(l.run(4, 41), [said(12, STILL_WAITING, LEAD)]);
    let told = l.hub(42);
    let [(kind, to, text)] = told.as_slice() else {
        panic!("{told:?}")
    };
    assert_eq!((kind.as_str(), to.as_str()), (UNANSWERED, ME));
    assert!(text.contains("1 of 3 answered"), "{text}");
    assert!(text.contains("lead (idle 42 min)"), "{text}");
    assert!(text.contains("other (ended)"), "{text}");
    assert!(l.s.owed[&ids[0]].chase.told() && l.s.owed[&ids[1]].chase.told());
    assert_eq!(l.run(43, 600), []);
}

/// `tell <lead> ASK` with its `ask.raised`, read by the lead.
fn recorded(l: &mut Log) -> (String, String) {
    let raised = serde_json::from_value(serde_json::json!({
        "question": "which way?", "options": [], "addressee": LEAD
    }));
    let ask = l.put(1, ME, None, Known::AskRaised(raised.unwrap()));
    let tell = l.tell(1, ME, LEAD, "ASK", &ask);
    l.delivered(1, &tell, LEAD);
    l.read(2, &tell, LEAD);
    (ask, tell)
}

#[test]
fn a_question_with_a_record_is_rung_by_its_host_alone_and_its_sender_told_once() {
    let mut l = Log::new();
    let (ask, tell) = recorded(&mut l);
    assert_eq!(l.s.owed[&tell].ask.as_ref(), Some(&ask));
    assert_eq!(l.run(3, 15), [], "the hub does not ring it");
    let due =
        l.s.asks_to_ring("agent:h/", t(15), chrono::Duration::minutes(10));
    assert_eq!(due.len(), 1, "its host does");
    let ring = sent(LEAD, STILL_WAITING, &ask, None, None);
    let ring = l.put(15, "host:h", Some(&ask), ring);
    l.delivered(15, &ring, LEAD);
    // Its host rings the coordinator next; the sender is told once all the same.
    l.put(
        26,
        "host:h",
        Some(&ask),
        sent(ROOT, STILL_WAITING, &ask, None, None),
    );
    assert_eq!(l.run(16, 300), [said(25, UNANSWERED, ME)]);

    // Its host is away and never rings.
    let mut l = Log::new();
    recorded(&mut l);
    assert_eq!(l.run(3, 300), [said(42, UNANSWERED, ME)]);

    // Withdrawn: nothing.
    let mut l = Log::new();
    let (ask, tell) = recorded(&mut l);
    let gone = serde_json::from_value(serde_json::json!({"reason": "found it"})).unwrap();
    l.put(3, ME, Some(&ask), Known::AskWithdrawn(gone));
    assert!(!l.open(&tell));
    assert_eq!(l.run(3, 300), []);
}

#[test]
fn an_older_hosts_ring_of_a_question_is_the_one_ring() {
    let mut l = Log::new();
    let id = l.asked(1, LEAD, "QUESTION", "r");
    let ring = sent(LEAD, STILL_WAITING, "asker", None, None);
    l.put(11, "host:h", Some(&id), ring);
    let got = l.run(12, 300);
    assert_eq!(got, [said(41, UNANSWERED, ME)]);
}

#[test]
fn a_restart_between_the_ring_and_the_word_to_the_sender_repeats_neither() {
    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r");
    assert_eq!(l.run(2, 20).len(), 1);
    // From a snapshot, and from the log.
    let wire = serde_json::to_value(&l.s).unwrap();
    let back: State = serde_json::from_value(wire).unwrap();
    assert_eq!(back.owed, l.s.owed);
    assert_eq!(State::fold(&l.events).owed, l.s.owed);
    l.s = back;
    assert_eq!(l.run(21, 300), [said(42, UNANSWERED, ME)]);
}

#[test]
fn an_old_log_is_quiet_and_an_old_snapshot_loads() {
    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r");
    let late = 2 + 6 * 60 + 1;
    assert_eq!(l.run(late, late + 600), []);

    let mut v = serde_json::to_value(State::default()).unwrap();
    assert!(v.get("owed").is_none(), "nothing written while empty");
    // A QUESTION open under the old rule stays there: rung by its host, shown by `doctor`.
    v["waiting"] = serde_json::json!({ME: {
        "id": "q", "to": LEAD, "kind": "QUESTION", "text": "which way?", "since": t(1)
    }});
    let mut old: State = serde_json::from_value(v).unwrap();
    let up = Log::new().s;
    old.agents = up.agents;
    old.roles = up.roles;
    let ten = chrono::Duration::minutes(10);
    assert_eq!(old.unanswered("h", t(12), ten).len(), 1);
    assert_eq!(old.owed_reminders(t(12)), [], "and not rung by both");
    old.waiting.get_mut(ME).unwrap().rung = true;
    let shown = |s: &State, m: i64| {
        (crate::doctor::findings(s, t(m)).iter())
            .filter(|f| f.kind == "unanswered" && f.subject == ME)
            .count()
    };
    assert_eq!(shown(&old, 13), 1);

    // And a new one is shown once its reminder is out.
    let mut l = Log::new();
    l.asked(1, LEAD, "QUESTION", "r");
    assert_eq!(shown(&l.s, 11), 0);
    l.hub(12);
    assert_eq!(shown(&l.s, 13), 1);
}

#[test]
fn records_leave_in_their_time() {
    let mut l = Log::new();
    let answered = l.asked(1, LEAD, "ASK", "r1");
    let open = l.asked(1, OTHER, "ASK", "r2");
    l.tell(3, LEAD, ME, "ANSWER", "r1");
    l.s.prune_owed(t(3) + ANSWERED_KEPT + chrono::Duration::minutes(1));
    assert!(!l.s.owed.contains_key(&answered) && l.s.owed.contains_key(&open));
    l.s.prune_owed(t(1) + OWED_KEPT + chrono::Duration::minutes(1));
    assert!(l.s.owed.is_empty());
}

#[test]
fn a_question_past_its_time_does_not_keep_an_answer_from_the_fresh_one() {
    let mut l = Log::new();
    let old = l.asked(1, LEAD, "ASK", "r1");
    let week = OWED_KEPT.num_minutes();
    let fresh = l.asked(week, LEAD, "ASK", "r2");
    assert!(l.open(&old) && l.open(&fresh), "both within their time");
    // Nor stands in what `tell` says, before the tell itself is folded.
    let at = t(week + 5);
    let said = l.s.owed_hint(LEAD, ME, "INFO", "elsewhere", at).unwrap();
    assert!(said.contains("r2") && !said.contains("r1"), "{said}");
    assert_eq!(l.s.owed_hint(LEAD, OTHER, "ANSWER", "r1", at), None);
    l.tell(week + 5, LEAD, ME, "ANSWER", "elsewhere");
    assert!(!l.s.owed.contains_key(&old));
    assert!(!l.open(&fresh));
}

#[test]
fn an_old_question_is_not_chased_when_the_one_who_owes_comes_up_again() {
    let day = 24 * 60;
    let mut l = Log::new();
    for n in 0..5 {
        l.asked(1, LEAD, "ASK", &format!("r{n}"));
    }
    l.down(3 * day, LEAD);
    l.up(3 * day + 5, LEAD, Some(ROOT));
    assert_eq!(l.run(3 * day, 3 * day + 120), []);

    // Read long after its send: the hours count from the read.
    let mut l = Log::new();
    let id = l.tell(1, ME, LEAD, "ASK", "r");
    l.delivered(2, &id, LEAD);
    let letter = sent(ME, UNREAD, "r", None, None);
    l.put(11, "host:h", Some(&id), letter);
    l.read(420, &id, LEAD);
    let got = l.run(12, 900);
    assert_eq!(
        got,
        [said(430, STILL_WAITING, LEAD), said(460, UNANSWERED, ME)]
    );

    // Rung just before six hours are over: its sender is still told.
    let mut l = Log::new();
    l.asked(1, LEAD, "ASK", "r");
    let ring = l.s.owed_reminders(t(350)).remove(0);
    l.put(350, "hub", Some(&ring.0), Known::MsgSent(ring.1));
    assert_eq!(l.run(351, 900), [said(380, UNANSWERED, ME)]);

    // Within the hours, but its words are gone.
    let mut l = Log::new();
    let id = l.asked(1, LEAD, "ASK", "r");
    l.s.mail.remove(&id);
    assert_eq!(l.run(2, 120), []);
}

#[test]
fn the_printed_command_is_one_a_shell_runs_as_it_was_meant() {
    for reference in ["#12", "$(id)", "a;b", "a \"b\" $HOME", "it's", ""] {
        let mut l = Log::new();
        l.asked(1, LEAD, "ASK", reference);
        let ring = l.hub(12).remove(0).2;
        let command = ring.split('`').nth(1).unwrap();
        let words = std::process::Command::new("sh")
            .arg("-c")
            .arg(
                format!("agent_fleet() {{ printf '%s\\n' \"$@\"; }}; {command}")
                    .replace("; agent-fleet", "; agent_fleet"),
            )
            .output()
            .unwrap();
        let words = String::from_utf8(words.stdout).unwrap();
        let want = ["tell", "asker", "ANSWER", reference, "<text>"];
        assert_eq!(words.lines().collect::<Vec<_>>(), want, "{command}");
    }
}

#[test]
fn a_question_that_only_names_an_ask_is_one_of_its_own() {
    let both = [said(12, STILL_WAITING, ROOT), said(42, UNANSWERED, LEAD)];
    let put = |l: &mut Log, to: &str, reference: &str, text: &str| {
        let Known::MsgSent(mut d) = sent(to, "ASK", reference, None, None) else {
            unreachable!()
        };
        d.text = text.into();
        let id = l.put(1, LEAD, None, Known::MsgSent(d));
        l.delivered(1, &id, to);
        l.read(2, &id, to);
        id
    };
    // The reminders of the first question itself are the other tests'.
    let of_lead = |l: &mut Log| -> Vec<_> {
        let all = l.run(3, 100);
        (all.into_iter())
            .filter(|(_, k, to)| !(k == UNANSWERED && to == ME))
            .collect()
    };

    // A lead passes its agent's open ask on, by its id.
    let mut l = Log::new();
    let (ask, first) = recorded(&mut l);
    let id = put(&mut l, COORDINATOR, &ask, "yours?");
    assert_eq!(l.s.owed[&first].ask.as_ref(), Some(&ask));
    assert_eq!(l.s.owed[&id].ask, None);
    assert_eq!(of_lead(&mut l), both);

    // It quotes the ask in the text, to a third agent.
    let mut l = Log::new();
    let (ask, _) = recorded(&mut l);
    let text = format!("see {}", how_to_answer(&ask));
    let id = put(&mut l, OTHER, "r", &text);
    assert_eq!(l.s.owed[&id].ask, None);
    let got = of_lead(&mut l);
    assert_eq!(got, [said(12, STILL_WAITING, OTHER), both[1].clone()]);

    // It asks about one that was withdrawn.
    let mut l = Log::new();
    let (ask, _) = recorded(&mut l);
    let gone = serde_json::from_value(serde_json::json!({"reason": "found it"})).unwrap();
    l.put(1, ME, Some(&ask), Known::AskWithdrawn(gone));
    let id = put(&mut l, COORDINATOR, &ask, "why was it withdrawn?");
    assert_eq!(l.s.owed[&id].ask, None);
    assert_eq!(of_lead(&mut l), both);
}

#[test]
fn the_sender_is_told_whose_state_it_reads() {
    let mut l = Log::new();
    recorded(&mut l);
    l.down(3, LEAD);
    let mut got = Vec::new();
    for m in 3..=100 {
        got.extend(l.hub(m));
    }
    let [(_, to, text)] = got.as_slice() else {
        panic!("{got:?}")
    };
    assert_eq!(to, ME);
    assert!(
        text.contains("lead has ended; it waits on root, idle"),
        "{text}"
    );
}

#[test]
fn an_ask_that_went_to_the_coordinator_past_a_project_lead_is_carried() {
    let raise = |l: &mut Log| {
        l.s.project_leads.insert("p".into(), OTHER.into());
        let raised = serde_json::from_value(serde_json::json!({
            "question": "which way?", "options": [], "addressee": LEAD
        }));
        l.put(1, ME, None, Known::AskRaised(raised.unwrap()))
    };
    let mut l = Log::new();
    l.down(0, LEAD);
    let ask = raise(&mut l);
    let tell = l.tell(1, ME, COORDINATOR, "ASK", &ask);
    assert_eq!(l.s.owed[&tell].ask.as_ref(), Some(&ask));
    let AskState::Open(a) = &l.s.asks[&ask] else {
        panic!("{:?}", l.s.asks[&ask])
    };
    assert_eq!(l.s.answerer(a).as_deref(), Some(OTHER));
    let carried = Reminder::Asked {
        tell: Some(tell.clone()),
    };
    assert_eq!(a.reminder, carried);
    l.delivered(1, &tell, ROOT);
    l.read(2, &tell, ROOT);
    let mut got = Vec::new();
    for m in 3..=200 {
        got.extend(l.hub(m));
    }
    let [(kind, to, text)] = got.as_slice() else {
        panic!("not rung, and told once: {got:?}")
    };
    assert_eq!((kind.as_str(), to.as_str()), (UNANSWERED, ME));
    let both = "root has it, and other can answer it too: idle";
    assert!(text.contains(both), "{text}");

    // While the lead is up, what the agent asks the coordinator about it is a question of its own.
    let mut l = Log::new();
    let ask = raise(&mut l);
    let first = l.tell(1, ME, LEAD, "ASK", &ask);
    let own = l.tell(2, ME, COORDINATOR, "ASK", &ask);
    assert_eq!(l.s.owed[&first].ask.as_ref(), Some(&ask));
    assert_eq!(l.s.owed[&own].ask, None);
    assert_eq!(l.s.owed[&own].about.as_ref(), Some(&ask));
}

#[test]
fn a_late_letter_about_a_question_rings_until_it_is_answered() {
    for kind in ["BLOCKED", "QUESTION"] {
        let mut l = Log::new();
        let id = l.tell(1, ME, LEAD, kind, "r");
        assert!(l.s.rings_late(&id), "{kind} is open");
        l.tell(2, LEAD, ME, "ANSWER", "r");
        assert!(!l.s.rings_late(&id), "{kind} is answered");
    }
}

#[test]
fn whoever_was_handed_the_dead_letter_can_answer() {
    let mut l = Log::new();
    let id = l.tell(1, ME, LEAD, "ASK", "r");
    l.down(2, LEAD);
    let letter = sent(COORDINATOR, DEADLETTER, "r", None, None);
    l.put(13, "host:h", Some(&id), letter);
    assert_eq!(l.s.owed[&id].phase, TellPhase::Failed { at: t(13) });
    l.tell(14, OTHER, ME, "ANSWER", "r");
    assert!(l.open(&id), "nobody handed it to that one");
    for kind in ["DONE", "GO", "ANSWER"] {
        l.tell(15, ROOT, ME, kind, "elsewhere");
        assert!(l.open(&id), "{kind} about something else");
    }
    l.tell(16, ROOT, ME, "ANSWER", "r");
    assert!(!l.open(&id));
}

#[test]
fn a_question_about_an_ask_ends_with_it_only_if_that_was_open() {
    let end = |l: &mut Log, ask: &str, answered: bool| {
        let body = match answered {
            true => Known::AskAnswered(
                serde_json::from_value(
                    serde_json::json!({"answer": "keep it", "approve": false, "msg": "m"}),
                )
                .unwrap(),
            ),
            false => Known::AskWithdrawn(
                serde_json::from_value(serde_json::json!({"reason": "found it"})).unwrap(),
            ),
        };
        l.put(5, if answered { LEAD } else { ME }, Some(ask), body);
    };
    for answered in [true, false] {
        let mut l = Log::new();
        let (ask, _) = recorded(&mut l);
        let before = l.tell(3, LEAD, COORDINATOR, "ASK", &ask);
        assert!(l.open(&before));
        end(&mut l, &ask, answered);
        assert!(!l.open(&before), "nothing is left to answer");
        let after = l.tell(6, LEAD, COORDINATOR, "ASK", &ask);
        assert!(l.open(&after), "it is about how that one ended");
    }
}

#[test]
fn an_ask_told_about_another_agents_ask_carries_its_own() {
    let mut l = Log::new();
    let (theirs, first) = recorded(&mut l);
    let raised = serde_json::from_value(serde_json::json!({
        "question": "yours?", "options": [], "addressee": COORDINATOR
    }));
    let own = l.put(2, LEAD, None, Known::AskRaised(raised.unwrap()));
    let Known::MsgSent(mut d) = sent(COORDINATOR, "ASK", &theirs, None, None) else {
        unreachable!()
    };
    d.text = format!("yours? {}", how_to_answer(&own));
    let id = l.put(2, LEAD, None, Known::MsgSent(d));
    assert_eq!(l.s.owed[&id].ask.as_ref(), Some(&own));
    let carried = |l: &Log, ask: &str| match &l.s.asks[ask] {
        AskState::Open(a) => a.reminder.clone(),
        other => panic!("{other:?}"),
    };
    let tell = |id: &str| Reminder::Asked {
        tell: Some(id.into()),
    };
    assert_eq!(carried(&l, &own), tell(&id));
    assert_eq!(carried(&l, &theirs), tell(&first), "not moved by it");
    l.delivered(2, &id, ROOT);
    l.read(3, &id, ROOT);
    let rung = l.run(4, 30);
    assert_eq!(rung, [], "its host rings it, not the hub");
}

#[test]
fn an_old_msg_sent_reads_and_writes_as_before_and_a_newer_one_is_read() {
    let old = serde_json::json!({"to": LEAD, "kind": "ASK", "ref": "r", "text": "?"});
    let d: MsgSent = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(&d).unwrap(), old);
    let mut new = old;
    new["answer_by"] = serde_json::json!(t(6));
    let d: MsgSent = serde_json::from_value(new).unwrap();
    assert_eq!(d.answer_by, Some(t(6)));
}

#[test]
fn a_long_question_is_cut_in_its_reminder_and_the_rest_comes_with_the_next() {
    let mut l = Log::new();
    for n in 0..12 {
        let id = l.asked(1, LEAD, "ASK", &format!("r{n}"));
        l.s.mail.get_mut(&id).unwrap().msg.text = "x".repeat(20_000);
    }
    let first = l.hub(12);
    assert_eq!(first.len(), 1);
    assert!(first[0].2.len() < MAX_EVENT_BYTES, "{}", first[0].2.len());
    let second = l.hub(13);
    assert_eq!(second.len(), 1, "what did not fit");
    assert!(l.s.owed.values().all(|o| !o.chase.is_quiet()) || l.hub(14).len() == 1);
}
