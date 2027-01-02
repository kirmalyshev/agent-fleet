use chrono::{DateTime, Duration, Utc};

use super::*;
use crate::event::*;

const ROOT: &str = "agent:h/s/root";
const LEAD: &str = "agent:h/s/lead";
const OTHER: &str = "agent:h/s/other";
const WORKER: &str = "agent:h/s/worker";
const PERSON: &str = BOARD_ACTOR;
const G: &str = "goal:g";
const T: &str = "task:p/1";

struct Log {
    s: State,
    book: Book,
    at: DateTime<Utc>,
}

impl Log {
    /// A root, two leads, a worker under the first, and a goal of the first.
    fn new() -> Self {
        let mut l = Log {
            s: State::default(),
            book: Book::default(),
            at: "2026-01-05T10:00:00Z".parse().unwrap(),
        };
        for (agent, level, lead) in [
            (ROOT, Level::RootCoordinator, None),
            (LEAD, Level::DomainLead, Some(ROOT)),
            (OTHER, Level::DomainLead, Some(ROOT)),
            (WORKER, Level::Implementer, Some(LEAD)),
        ] {
            let up = Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: Some("w".into()),
            });
            l.say("host:h", up);
            let role = Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(str::to_string),
                domain: None,
            });
            l.say(ROOT, role);
        }
        let goal = Known::GoalCreated(GoalCreated {
            goal: G.into(),
            project: "p".into(),
            text: "t".into(),
            known: None,
            proposed: false,
        });
        l.say(LEAD, goal);
        l
    }

    fn event(&mut self, actor: &str, body: Known, re: Option<&str>) -> Event {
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
        e.re = re.map(str::to_string);
        if matches!(e.body, Known::AskRaised(_)) {
            e.task = Some(T.into());
        }
        e.into_event()
    }

    fn apply(&mut self, e: &Event) {
        self.s.apply(e);
        self.book.apply(&self.s, e);
    }

    fn say(&mut self, actor: &str, body: Known) -> String {
        self.re(actor, body, None)
    }

    fn re<'a>(&mut self, actor: &str, body: Known, re: impl Into<Option<&'a str>>) -> String {
        let e = self.event(actor, body, re.into());
        self.apply(&e);
        e.id
    }

    fn refused<'a>(&mut self, actor: &str, body: Known, re: impl Into<Option<&'a str>>) {
        let before = self.book.clone();
        let re = re.into();
        let what = format!("{actor} {body:?} re={re:?}");
        self.re(actor, body, re);
        assert_eq!(self.book, before, "{what}");
    }

    fn holding(&self) -> Vec<&str> {
        let ids = self.book.entries.keys().filter(|id| self.book.holds(id));
        ids.map(|id| self.book.entries[id].words.as_str()).collect()
    }

    /// A question of the worker, answered by the person.
    fn answered(&mut self, answer: &str) -> (String, String) {
        let ask = self.say(WORKER, raised());
        let id = self.re(PERSON, answer_of(answer), ask.as_str());
        (ask, id)
    }
}

fn raised() -> Known {
    Known::AskRaised(AskRaised {
        goal_yes: None,
        question: "ship?".into(),
        options: vec![],
        recommendation: None,
        context: None,
        cause: None,
        note_options: vec![],
        not_urgent: false,
        lead: None,
        reference: None,
        rule: None,
        why: None,
        addressee: None,
        passes: vec![],
        merge_yes: None,
        builds: None,
    })
}

fn answer_of(answer: &str) -> Known {
    Known::AskAnswered(AskAnswered {
        said: None,
        rule: None,
        why: None,
        answer: answer.into(),
        approve: false,
        approves: None,
        msg: format!("m-{answer}"),
        avoidable: None,
    })
}

fn chat_answer(answer: &str) -> Known {
    Known::AskWithdrawn(AskWithdrawn {
        reason: "said in chat".into(),
        answer: Some(answer.into()),
        standing: None,
        quoted: None,
    })
}

fn note(words: &str) -> DecisionNoted {
    DecisionNoted {
        words: words.into(),
        question: None,
        goal: Some(G.into()),
        said: "chat".into(),
        corrects: None,
        changes: None,
        standing: None,
        quoted: None,
    }
}

fn noted(words: &str) -> Known {
    Known::DecisionNoted(note(words))
}

fn changing(words: &str, changes: &str) -> Known {
    Known::DecisionNoted(DecisionNoted {
        changes: Some(changes.into()),
        ..note(words)
    })
}

fn correcting(words: &str, corrects: &str) -> Known {
    Known::DecisionNoted(DecisionNoted {
        corrects: Some(corrects.into()),
        ..note(words)
    })
}

fn struck() -> Known {
    Known::DecisionStruck(DecisionStruck { said: None })
}

fn restored() -> Known {
    Known::DecisionRestored(DecisionRestored {})
}

fn marked(decision: bool) -> Known {
    Known::AnswerMarked(AnswerMarked { decision })
}

#[test]
fn the_standing_table_lists_every_legal_move_and_no_other() {
    use Standing::*;
    use StandingEvent as E;
    let at: DateTime<Utc> = "2026-01-05T10:00:00Z".parse().unwrap();
    let struck = Struck {
        strike: "s2".into(),
        at,
    };
    let states = [Stands, Corrected { by: "n".into() }, struck.clone()];
    let events = [
        E::Correct { by: "n" },
        E::Strike { id: "s2", at },
        E::Restore { re: "s2" },
        E::Restore { re: "s1" },
    ];
    for state in &states {
        for e in events {
            for (person, writer) in [(false, false), (true, false), (false, true), (true, true)] {
                let want = match (state, e) {
                    (Stands, E::Correct { .. }) if writer => Some(Corrected { by: "n".into() }),
                    (Stands, E::Strike { .. }) if person => Some(struck.clone()),
                    (Struck { .. }, E::Restore { re: "s2" }) if person => Some(Stands),
                    _ => None,
                };
                let got = state.next(e, person, writer);
                assert_eq!(got, want, "{state:?} {e:?} {person} {writer}");
            }
        }
    }
}

#[test]
fn the_mark_table_lists_every_legal_move_and_no_other() {
    use Mark::*;
    let states = [
        Decision,
        Comment,
        Settled { decision: true },
        Settled { decision: false },
    ];
    for state in states {
        for decision in [true, false] {
            for person in [true, false] {
                let want = match (state, decision) {
                    _ if person => Some(Settled { decision }),
                    (Decision, false) => Some(Comment),
                    (Comment, true) => Some(Decision),
                    _ => None,
                };
                assert_eq!(state.next(decision, person), want, "{state:?} {decision}");
            }
        }
    }
}

#[test]
fn an_answer_is_a_decision_and_a_changed_one_takes_its_place() {
    let mut l = Log::new();
    let (ask, first) = l.answered("yes");
    assert_eq!(l.holding(), ["yes"]);
    let entry = &l.book.entries[&first];
    assert_eq!(entry.task.as_deref(), Some(T));
    assert_eq!(entry.asker.as_deref(), Some(WORKER));
    // An answer nobody may give changes nothing.
    l.refused(OTHER, answer_of("no"), ask.as_str());
    l.re(PERSON, answer_of("no"), ask.as_str());
    assert_eq!(l.holding(), ["no"]);
    // An answer is not struck out.
    let now = l.book.entries.keys().last().unwrap().clone();
    l.refused(PERSON, struck(), now.as_str());
}

#[test]
fn only_who_has_to_do_with_the_question_marks_its_answer_until_the_person_does() {
    let mut l = Log::new();
    let (_, id) = l.answered("why?");
    let id = id.as_str();
    l.refused(OTHER, marked(false), id);
    for actor in [WORKER, LEAD, ROOT] {
        l.re(actor, marked(false), id);
        assert!(l.holding().is_empty(), "{actor}");
        l.re(actor, marked(true), id);
        assert_eq!(l.holding(), ["why?"], "{actor}");
    }
    l.re(PERSON, marked(true), id);
    l.refused(LEAD, marked(false), id);
    l.re(PERSON, marked(false), id);
    l.refused(ROOT, marked(true), id);
    assert!(l.holding().is_empty());
}

#[test]
fn a_note_is_written_by_the_coordinator_or_the_lead_of_its_goal_or_project() {
    let mut l = Log::new();
    l.refused(WORKER, noted("a"), None);
    l.refused(OTHER, noted("a"), None);
    let unknown = DecisionNoted {
        goal: Some("goal:none".into()),
        ..note("a")
    };
    l.refused(ROOT, Known::DecisionNoted(unknown), None);
    l.refused(ROOT, noted("  "), None);
    l.refused(ROOT, noted(&"x".repeat(MAX_GOAL_WORDS + 1)), None);
    l.say(LEAD, noted("a"));
    l.say(ROOT, noted("b"));
    let whole = DecisionNoted {
        goal: None,
        ..note("c")
    };
    l.refused(OTHER, Known::DecisionNoted(whole.clone()), None);
    l.say(LEAD, Known::DecisionNoted(whole));
    assert_eq!(l.holding(), ["a", "b", "c"]);
    // A retry writes nothing.
    l.refused(LEAD, noted("a"), None);
}

#[test]
fn only_one_decision_of_a_line_of_changes_holds() {
    let mut l = Log::new();
    let (_, a) = l.answered("A");
    let b = l.say(LEAD, changing("B", &a));
    assert_eq!(l.holding(), ["B"]);
    // A no longer holds.
    l.refused(LEAD, changing("X", &a), None);
    let c = l.say(LEAD, changing("C", &b));
    // Else A and C would both hold.
    l.refused(PERSON, struck(), b.as_str());
    l.refused(LEAD, struck(), c.as_str());
    let strike_c = l.re(PERSON, struck(), c.as_str());
    let strike_b = l.re(PERSON, struck(), b.as_str());
    assert_eq!(l.holding(), ["A"]);
    l.refused(PERSON, struck(), b.as_str());
    // Struck words are refused from every agent.
    l.refused(ROOT, noted("B"), None);
    l.re(PERSON, restored(), strike_b.as_str());
    assert_eq!(l.holding(), ["B"]);
    // The same strike again, and a late one.
    l.refused(PERSON, restored(), strike_b.as_str());
    let again = l.re(PERSON, struck(), b.as_str());
    l.refused(PERSON, restored(), strike_b.as_str());
    // B is struck, and A is changed once more: B stays out.
    l.say(LEAD, changing("D", &a));
    l.refused(PERSON, restored(), again.as_str());
    // C changes B, which is struck.
    l.refused(PERSON, restored(), strike_c.as_str());
    assert_eq!(l.holding(), ["D"]);
}

#[test]
fn a_corrected_note_takes_the_place_of_the_old_one() {
    let mut l = Log::new();
    let (_, a) = l.answered("A");
    let b = l.say(LEAD, changing("B", &a));
    l.refused(ROOT, correcting("root's", &b), None);
    let b2 = l.say(LEAD, correcting("B2", &b));
    assert_eq!(l.holding(), ["B2"]);
    assert_eq!(l.book.entries[&b2].changes.as_deref(), Some(a.as_str()));
    // The end: nothing more happens to the old one.
    l.refused(PERSON, struck(), b.as_str());
    l.refused(LEAD, correcting("B3", &b), None);

    // B struck, then the writer corrects A: Undo names a note that changed since.
    let mut l = Log::new();
    let a = l.say(LEAD, noted("A"));
    let b = l.say(LEAD, changing("B", &a));
    let strike = l.re(PERSON, struck(), b.as_str());
    l.say(LEAD, correcting("A2", &a));
    l.refused(PERSON, restored(), strike.as_str());
    assert_eq!(l.holding(), ["A2"]);
}

#[test]
fn a_chat_answer_stands_like_a_note() {
    let mut l = Log::new();
    let ask = l.say(WORKER, raised());
    let id = l.re(WORKER, chat_answer("wait"), ask.as_str());
    assert_eq!(l.holding(), ["wait"]);
    assert_eq!(l.book.entries[&id].by, WORKER);
    l.refused(WORKER, chat_answer("go"), ask.as_str());
    let strike = l.re(PERSON, struck(), id.as_str());
    assert!(l.holding().is_empty());
    l.re(PERSON, restored(), strike.as_str());
    assert_eq!(l.holding(), ["wait"]);
}

#[test]
fn the_state_keeps_no_decision_and_counts_none_as_unknown() {
    let mut l = Log::new();
    let before = l.s.clone();
    let e = l.event(LEAD, noted("a"), None);
    l.s.apply(&e);
    assert_eq!(l.s.goals, before.goals);
    assert_eq!(l.s.unknown, before.unknown);
}

#[test]
fn every_decision_event_is_written_only_as_the_protocol_says() {
    let mut l = Log::new();
    let mut parse = |actor: &str, body: Known, re: Option<&str>| {
        let e = l.event(actor, body, re);
        parse_human(&serde_json::to_value(e).unwrap()).is_ok()
    };
    let re = new_id();
    let re = Some(re.as_str());
    assert!(parse(LEAD, noted("a"), None));
    assert!(!parse(PERSON, noted("a"), None));
    assert!(!parse(LEAD, noted(&"ц".repeat(MAX_GOAL_WORDS + 1)), None));
    assert!(parse(LEAD, noted(&"ц".repeat(MAX_GOAL_WORDS)), None));
    for body in [struck(), restored()] {
        assert!(parse(PERSON, body.clone(), re));
        assert!(!parse(PERSON, body.clone(), None), "needs re");
        assert!(!parse(LEAD, body, re), "the person's");
    }
    for bad in ["", "x", &new_id().to_lowercase(), &"1".repeat(1000)] {
        assert!(!parse(LEAD, changing("a", bad), None), "{bad}");
        assert!(!parse(LEAD, correcting("a", bad), None), "{bad}");
    }
    assert!(parse(LEAD, changing("a", &new_id()), None));
    assert!(parse(LEAD, marked(true), re));
    assert!(!parse(LEAD, marked(true), None));
}

fn asking(words: &str, question: Option<&str>) -> Known {
    Known::DecisionNoted(DecisionNoted {
        question: question.map(str::to_string),
        ..note(words)
    })
}

#[test]
fn a_changed_answer_takes_over_the_line_of_the_old_one() {
    for chain in [false, true] {
        let mut l = Log::new();
        let (ask, a1) = l.answered("A1");
        let mut newest = l.say(LEAD, changing("B", &a1));
        if chain {
            newest = l.say(LEAD, changing("C", &newest));
        }
        let a2 = l.re(PERSON, answer_of("A2"), ask.as_str());
        assert_eq!(l.holding(), ["A2"], "{chain}");
        assert_eq!(l.book.entries[&a2].changes.as_ref(), Some(&newest));
        // Only a comment: what it changed holds again, and only that.
        l.re(PERSON, marked(false), a2.as_str());
        assert_eq!(l.holding(), [if chain { "C" } else { "B" }]);
        l.re(PERSON, marked(true), a2.as_str());
        assert_eq!(l.holding(), ["A2"]);
        // Changed once more while it is a comment: a decision again, but the newer one holds.
        l.re(PERSON, marked(false), a2.as_str());
        l.say(LEAD, changing("D", &newest));
        l.re(PERSON, marked(true), a2.as_str());
        assert!(l.book.entries[&a2].mark.is_decision());
        assert_eq!(l.holding(), ["D"]);
    }
}

#[test]
fn an_answer_changed_twice_keeps_one_of_its_line_holding() {
    let mut l = Log::new();
    let (_, a0) = l.answered("A0");
    // A second question whose answer a note turns into the line of the first.
    let (ask, a1) = l.answered("A1");
    let b = l.say(LEAD, changing("B", &a1));
    l.re(PERSON, answer_of("A2"), ask.as_str());
    l.re(PERSON, answer_of("A3"), ask.as_str());
    assert_eq!(l.holding(), ["A0", "A3"]);
    l.refused(LEAD, changing("X", &b), None);
    l.refused(LEAD, changing("X", &a1), None);
    l.say(LEAD, changing("E", &a0));
    assert_eq!(l.holding(), ["A3", "E"]);
}

#[test]
fn the_question_is_part_of_what_makes_two_notes_the_same() {
    let mut l = Log::new();
    let first = l.say(LEAD, asking("Yes.", Some("Ship it?")));
    l.say(LEAD, asking("Yes.", Some("And the docs?")));
    l.refused(LEAD, asking("Yes.", Some("Ship it?")), None);
    assert_eq!(l.holding(), ["Yes.", "Yes."]);
    l.re(PERSON, struck(), first.as_str());
    // The struck question, or none at all.
    l.refused(ROOT, asking("Yes.", Some("Ship it?")), None);
    l.refused(ROOT, asking("Yes.", None), None);
    l.say(ROOT, asking("Yes.", Some("Another one?")));
    assert_eq!(l.holding(), ["Yes.", "Yes."]);

    let mut l = Log::new();
    let bare = l.say(LEAD, asking("No.", None));
    l.re(PERSON, struck(), bare.as_str());
    l.refused(LEAD, asking("No.", Some("Now?")), None);
}

#[test]
fn a_note_may_put_right_only_what_it_changes() {
    let mut l = Log::new();
    let a = l.say(LEAD, noted("A"));
    let c = l.say(LEAD, noted("C"));
    let b = l.say(LEAD, changing("B", &a));
    let again = Known::DecisionNoted(DecisionNoted {
        corrects: Some(b),
        changes: Some(c),
        ..note("B")
    });
    l.say(LEAD, again);
    assert_eq!(l.holding(), ["A", "B"]);
}

#[test]
fn a_goal_that_moved_to_another_project_takes_its_decisions_along() {
    let mut l = Log::new();
    let a = l.say(LEAD, noted("A"));
    let moved = Known::GoalMoved(GoalMoved {
        goal: G.into(),
        project: "q".into(),
    });
    l.say(ROOT, moved);
    l.say(LEAD, changing("B", &a));
    assert_eq!(l.holding(), ["B"]);
}

#[test]
fn an_agents_answer_is_no_decision_of_the_person_and_no_note_changes_it() {
    let mut l = Log::new();
    let Known::AskRaised(mut to_lead) = raised() else {
        unreachable!()
    };
    to_lead.addressee = Some(LEAD.into());
    let ask = l.say(WORKER, Known::AskRaised(to_lead));
    let by_lead = l.re(LEAD, answer_of("rebase"), ask.as_str());
    assert_eq!(l.book.entries[&by_lead].whose(), Whose::Agent);
    l.refused(LEAD, changing("B", &by_lead), None);
    let (_, pressed) = l.answered("yes");
    assert_eq!(l.book.entries[&pressed].whose(), Whose::Person);
    let chat = l.say(LEAD, noted("said"));
    assert_eq!(l.book.entries[&chat].whose(), Whose::Chat);
}

/// Every order of up to `left` more events on one line; a refused one changes nothing.
fn every_order(l: &mut Log, ask: &str, left: usize, path: &mut Vec<String>) {
    if let Some(held) = holding_twice(&l.book) {
        panic!("{held:?} hold in one line after {path:?}");
    }
    if left == 0 {
        return;
    }
    let ids: Vec<String> = l.book.entries.keys().cloned().collect();
    let strikes: Vec<String> = (l.book.entries.values())
        .filter_map(|e| match &e.standing {
            Standing::Struck { strike, .. } => Some(strike.clone()),
            _ => None,
        })
        .collect();
    // The n-th event of an order has its own words and time, so a name of it reads well.
    let n = path.len() + 1;
    let mut moves = vec![(format!("answer {n}"), PERSON, None, None)];
    for (i, id) in ids.iter().enumerate() {
        let on = |what: &str, actor, body| (format!("{what} #{i}"), actor, Some(body), None);
        moves.push(on("note on", LEAD, changing(&format!("n{n}"), id)));
        moves.push(on("correct", LEAD, correcting(&format!("n{n}"), id)));
        for (what, body) in [
            ("strike", struck()),
            ("comment", marked(false)),
            ("decision", marked(true)),
        ] {
            moves.push((format!("{what} #{i}"), PERSON, Some(body), Some(id.clone())));
        }
    }
    for s in strikes {
        moves.push(("undo".into(), PERSON, Some(restored()), Some(s)));
    }
    for (name, actor, body, re) in moves {
        let (before, at) = (l.book.clone(), l.at);
        match body {
            Some(body) => {
                let e = l.event(actor, body, re.as_deref());
                l.book.apply(&l.s, &e);
            }
            None => {
                let e = l.event(actor, answer_of(&format!("a{n}")), Some(ask));
                let Some(AskState::Open(a)) = l.s.asks.get(ask) else {
                    panic!("the ask is open")
                };
                l.book.answered(&e, Kind::Answer, ask, a, &name, None);
            }
        }
        if l.book != before {
            path.push(name);
            every_order(l, ask, left - 1, path);
            path.pop();
            l.book = before;
        }
        l.at = at;
    }
}

#[test]
fn no_order_of_events_lets_two_of_a_line_hold() {
    let mut l = Log::new();
    let ask = l.say(WORKER, raised());
    every_order(&mut l, &ask, DEPTH, &mut vec![]);
}

const DEPTH: usize = 7;

#[test]
fn a_new_answer_takes_over_what_the_old_one_stood_on() {
    let mut l = Log::new();
    let (ask, a) = l.answered("A");
    let b = l.say(LEAD, changing("B", &a));
    l.re(PERSON, answer_of("A1"), ask.as_str());
    let a2 = l.re(PERSON, answer_of("A2"), ask.as_str());
    assert_eq!(l.book.entries[&a2].changes.as_ref(), Some(&b));
    l.re(PERSON, marked(false), a2.as_str());
    assert_eq!(l.holding(), ["B"]);
    l.say(LEAD, changing("C", &b));
    l.re(PERSON, marked(true), a2.as_str());
    assert_eq!(l.holding(), ["C"]);
}

#[test]
fn an_answer_whose_changes_was_struck_is_made_a_decision_again() {
    let mut l = Log::new();
    let (ask, a) = l.answered("A");
    let b = l.say(LEAD, changing("B", &a));
    let a2 = l.re(PERSON, answer_of("A2"), ask.as_str());
    l.re(PERSON, marked(false), a2.as_str());
    l.re(PERSON, struck(), b.as_str());
    l.re(PERSON, marked(true), a2.as_str());
    assert_eq!(l.holding(), ["A2"]);
}

/// A line as a reader of the entries sees it: joined by the same question, by `changes`, and by
/// `corrects` where the new note changes what the old one did (one that names another moves to
/// that line and lets the old one go). Returns a line that two or more hold in.
fn holding_twice(book: &Book) -> Option<Vec<&str>> {
    fn root<'a>(up: &BTreeMap<&'a str, &'a str>, mut id: &'a str) -> &'a str {
        while let Some(next) = up.get(id) {
            id = next;
        }
        id
    }
    let mut up = BTreeMap::new();
    let mut join = |a, b| {
        let (a, b) = (root(&up, a), root(&up, b));
        if a != b {
            up.insert(a, b);
        }
    };
    let mut asks = BTreeMap::new();
    for (id, e) in &book.entries {
        match &e.standing {
            Standing::Corrected { by } if e.kind == Kind::Note => {
                if book.entries[by].changes == e.changes {
                    join(id.as_str(), by.as_str());
                }
            }
            _ => {
                if let Some(target) = &e.changes {
                    join(id, target);
                }
            }
        }
        if let Some(ask) = &e.ask {
            join(id, asks.entry(ask.as_str()).or_insert(id.as_str()));
        }
    }
    let mut lines: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (id, e) in &book.entries {
        if book.holds(id) {
            let line = lines.entry(root(&up, id)).or_default();
            line.push(&e.words);
        }
    }
    lines.into_values().find(|held| held.len() > 1)
}

/// xorshift64: the same seed gives the same order.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn of(&mut self, all: &[String]) -> Option<String> {
        (!all.is_empty()).then(|| all[self.below(all.len())].clone())
    }
}

fn random_order(seed: u64) {
    let mut r = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut l = Log::new();
    let asks: Vec<String> = (0..3).map(|_| l.say(WORKER, raised())).collect();
    let mut order: Vec<String> = vec![];
    for n in 0..40 {
        let ids: Vec<String> = l.book.entries.keys().cloned().collect();
        let holding: Vec<String> = ids.iter().filter(|i| l.book.holds(i)).cloned().collect();
        let strikes: Vec<String> = (l.book.entries.values())
            .filter_map(|e| match &e.standing {
                Standing::Struck { strike, .. } => Some(strike.clone()),
                _ => None,
            })
            .collect();
        // Mostly what the book takes, sometimes anything.
        let pick = |r: &mut Random| {
            let from = if r.below(4) == 0 { &ids } else { &holding };
            r.of(from)
        };
        let name = |id: &Option<String>| {
            let at = |id| ids.iter().position(|i| i == id);
            id.as_ref()
                .and_then(at)
                .map_or("-".into(), |n| n.to_string())
        };
        let words = format!("n{n}");
        let kind = r.below(8);
        if kind < 2 {
            let ask = &asks[r.below(asks.len())];
            let Some(AskState::Open(a)) = l.s.asks.get(ask) else {
                panic!("the ask is open")
            };
            let a = a.clone();
            let e = l.event(PERSON, answer_of(&words), Some(ask));
            l.book.answered(&e, Kind::Answer, ask, &a, &words, None);
            let q = asks.iter().position(|q| q == ask).unwrap();
            order.push(format!("answer {words} of question {q}"));
        } else {
            let target = pick(&mut r);
            let (actor, body, re, what) = match kind {
                2 => {
                    let mut d = note(&words);
                    d.changes = target.filter(|_| r.below(5) > 0);
                    let what = format!("note {words} changes {}", name(&d.changes));
                    (LEAD, Known::DecisionNoted(d), None, what)
                }
                3 => {
                    let mut d = note(&words);
                    d.corrects = target;
                    d.changes = pick(&mut r).filter(|_| r.below(2) == 0);
                    let what = format!(
                        "note {words} corrects {} changes {}",
                        name(&d.corrects),
                        name(&d.changes)
                    );
                    (LEAD, Known::DecisionNoted(d), None, what)
                }
                4 => {
                    let what = format!("strike {}", name(&target));
                    (PERSON, struck(), target, what)
                }
                5 => {
                    let strike = r.of(&strikes);
                    let at = strikes.iter().position(|s| Some(s) == strike.as_ref());
                    (PERSON, restored(), strike, format!("undo strike {at:?}"))
                }
                k => {
                    let id = r.of(&ids);
                    let actor = [PERSON, LEAD, ROOT, WORKER, OTHER][r.below(5)];
                    let what = format!("{actor} marks {} {}", name(&id), k == 6);
                    (actor, marked(k == 6), id, what)
                }
            };
            let e = l.event(actor, body, re.as_deref());
            l.book.apply(&l.s, &e);
            order.push(what);
        }
        if let Some(held) = holding_twice(&l.book) {
            panic!("seed {seed}: {held:?} hold in one line after {order:#?}");
        }
    }
}

#[test]
fn no_random_order_lets_two_of_a_line_hold() {
    for seed in 1..=3000 {
        random_order(seed);
    }
}
