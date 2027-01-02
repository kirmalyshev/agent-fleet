use chrono::{DateTime, Duration, Utc};

use super::*;
use crate::event::*;

const ROOT: &str = "agent:h/s/root";
const LEAD: &str = "agent:h/s/lead";
const OTHER: &str = "agent:h/s/other";
const WORKER: &str = "agent:h/s/worker";
const PERSON: &str = BOARD_ACTOR;
const G: &str = "goal:fast-checks";
const T: &str = "task:p/1";

fn t0() -> DateTime<Utc> {
    "2026-01-05T10:00:00Z".parse().unwrap()
}

/// A fleet's log: every event one minute after the one before.
struct Log {
    s: State,
    events: Vec<Event>,
    at: DateTime<Utc>,
}

impl Log {
    /// A root, two leads, and a worker under the first.
    fn new() -> Self {
        let mut l = Log {
            s: State::default(),
            events: Vec::new(),
            at: t0(),
        };
        for (agent, level, lead) in [
            (ROOT, Level::RootCoordinator, None),
            (LEAD, Level::DomainLead, Some(ROOT)),
            (OTHER, Level::DomainLead, Some(ROOT)),
            (WORKER, Level::Implementer, Some(LEAD)),
        ] {
            l.up(agent, "w1");
            let role = Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(str::to_string),
                domain: None,
            });
            l.say(ROOT, role, None, None);
        }
        l
    }

    fn event(&mut self, actor: &str, body: Known, task: Option<&str>, re: Option<&str>) -> Event {
        self.at += Duration::minutes(1);
        let kind = match actor.split(':').next() {
            Some("human") => ActorKind::Human,
            Some("host") => ActorKind::Host,
            Some("hub") => ActorKind::Hub,
            _ => ActorKind::Agent,
        };
        let actor = Actor {
            kind,
            id: actor.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        e.id = ulid::Ulid::from_datetime(self.at.into()).to_string();
        e.ts = self.at;
        e.task = task.map(str::to_string);
        e.re = re.map(str::to_string);
        e.into_event()
    }

    fn apply(&mut self, e: &Event) {
        self.s.apply(e);
        self.events.push(e.clone());
    }

    fn say(&mut self, actor: &str, body: Known, task: Option<&str>, re: Option<&str>) -> String {
        let e = self.event(actor, body, task, re);
        self.apply(&e);
        e.id
    }

    fn by(&mut self, actor: &str, body: Known) -> String {
        self.say(actor, body, None, None)
    }

    fn re(&mut self, actor: &str, body: Known, re: &str) -> String {
        self.say(actor, body, None, Some(re))
    }

    fn up(&mut self, agent: &str, pane: &str) -> String {
        let up = Known::AgentUp(AgentUp {
            agent: agent.into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: Some(pane.into()),
        });
        self.by("host:h", up)
    }

    fn down(&mut self, agent: &str) {
        let down = Known::AgentDown(AgentDown {
            agent: agent.into(),
            reason: None,
            session: None,
        });
        self.by("host:h", down);
    }

    fn goal(&self) -> &Goal {
        &self.s.goals[G]
    }

    /// Changes nothing under `goals`, and nothing on a task.
    fn refused(&mut self, actor: &str, body: Known, task: Option<&str>, re: Option<&str>) {
        let (goals, tasks) = (self.s.goals.clone(), self.s.tasks.clone());
        let what = format!("{actor} {body:?} re={re:?}");
        self.say(actor, body, task, re);
        assert_eq!(self.s.goals, goals, "{what}");
        assert_eq!(self.s.tasks, tasks, "{what}");
    }

    /// The person's goal, given to `LEAD`.
    fn with_goal() -> Self {
        let mut l = Log::new();
        l.by(PERSON, created(G, false));
        l.by(ROOT, given(LEAD));
        l
    }

    fn task(&mut self, id: &str, by: &str) {
        let body = Known::TaskCreated(TaskCreated {
            title: id.into(),
            url: None,
        });
        self.say(by, body, Some(id), None);
    }

    fn set_goal(&mut self, by: &str, task: &str, goal: Option<&str>) {
        let body = Known::TaskGoalSet(TaskGoalSet {
            goal: goal.map(str::to_string),
        });
        self.say(by, body, Some(task), None);
    }

    fn assign(&mut self, task: &str, agent: &str) -> String {
        let body = Known::TaskAssigned(TaskAssigned {
            agent: agent.into(),
            lead: None,
            expect: None,
        });
        self.say(ROOT, body, Some(task), None)
    }
}

fn created(goal: &str, proposed: bool) -> Known {
    Known::GoalCreated(GoalCreated {
        goal: goal.into(),
        project: "p".into(),
        text: "Checks end in ten minutes".into(),
        known: Some("the slowest run of a week".into()),
        proposed,
    })
}

fn changed(on: u32, text: Option<&str>, known: Option<&str>) -> Known {
    Known::GoalChanged(GoalChanged {
        goal: G.into(),
        on,
        text: text.map(str::to_string),
        known: known.map(str::to_string),
        again: None,
        why: None,
    })
}

fn again(on: u32, n: u32, text: Option<&str>) -> Known {
    Known::GoalChanged(GoalChanged {
        goal: G.into(),
        on,
        text: text.map(str::to_string),
        known: Some(String::new()),
        again: Some(n),
        why: None,
    })
}

fn proposed_change(on: u32, text: &str) -> Known {
    Known::GoalChangeProposed(GoalChangeProposed {
        goal: G.into(),
        on,
        text: Some(text.into()),
        known: None,
        again: None,
        why: "it moved".into(),
    })
}

fn change_accepted() -> Known {
    Known::GoalChangeAccepted(GoalChangeAccepted {
        goal: G.into(),
        said: None,
    })
}

fn change_refused() -> Known {
    Known::GoalChangeRefused(GoalChangeRefused {
        goal: G.into(),
        words: None,
    })
}

fn accepted(version: u32) -> Known {
    Known::GoalAccepted(GoalAccepted {
        said: None,
        goal: G.into(),
        version,
    })
}

fn given(lead: &str) -> Known {
    Known::GoalGiven(GoalGiven {
        goal: G.into(),
        lead: lead.into(),
    })
}

fn confirmed(version: u32) -> Known {
    Known::GoalConfirmed(GoalConfirmed {
        goal: G.into(),
        version,
    })
}

fn close_proposed(version: u32) -> Known {
    Known::GoalCloseProposed(GoalCloseProposed {
        goal: G.into(),
        version,
        reached: vec!["done".into()],
        left: None,
    })
}

fn returned() -> Known {
    Known::GoalReturned(GoalReturned {
        goal: G.into(),
        words: None,
    })
}

fn closed(outcome: GoalOutcome) -> Known {
    Known::GoalClosed(GoalClosed {
        goal: G.into(),
        outcome,
        why: None,
    })
}

fn reopened() -> Known {
    Known::GoalReopened(GoalReopened { goal: G.into() })
}

fn looked(version: u32, outcome: LookOutcome) -> Known {
    Known::TaskLooked(TaskLooked {
        goal: G.into(),
        version,
        outcome,
    })
}

fn said(text: &str) -> Known {
    Known::GoalSaid(GoalSaid {
        goal: G.into(),
        text: text.into(),
    })
}

fn wait_added(on: &str) -> Known {
    Known::GoalWaitAdded(GoalWaitAdded {
        goal: G.into(),
        what: "a review".into(),
        on: on.into(),
        pr: Some("o/r#7".into()),
        since: None,
    })
}

fn moved_to(project: &str) -> Known {
    Known::GoalMoved(GoalMoved {
        goal: G.into(),
        project: project.into(),
    })
}

// The tables: every state with every event and every actor, against the moves written here.

fn actors() -> [(&'static str, By); 6] {
    let by = |person, root, lead, any_lead| By {
        person,
        root,
        lead,
        any_lead,
    };
    [
        ("person", by(true, false, false, false)),
        ("root", by(false, true, false, false)),
        ("lead", by(false, false, true, true)),
        ("root+lead", by(false, true, true, false)),
        ("another lead", by(false, false, false, true)),
        ("other", by(false, false, false, false)),
    ]
}

fn closing() -> Closing {
    Closing {
        id: "c2".into(),
        version: 1,
        by: LEAD.into(),
        at: t0(),
        reached: vec![],
        left: None,
    }
}

#[test]
fn the_phase_table_lists_every_legal_move_and_no_other() {
    use GoalOutcome::{Dropped, Reached};
    use PhaseEvent as E;
    let at = t0();
    let states = [
        ("proposed", GoalPhase::Proposed),
        ("open", GoalPhase::Open),
        ("closing", GoalPhase::Closing(closing())),
        (
            "reached",
            GoalPhase::Reached {
                closed: "x2".into(),
                at,
            },
        ),
        (
            "dropped",
            GoalPhase::Dropped {
                closed: "x2".into(),
                at,
            },
        ),
    ];
    let close = |re: Option<&'static str>, outcome| E::Close {
        re,
        outcome,
        id: "x3",
        at,
        quoted: false,
    };
    let quoted = |re: Option<&'static str>, outcome| E::Close {
        re,
        outcome,
        id: "x3",
        at,
        quoted: true,
    };
    // `c1` and `x1` are of an older attempt.
    let events = [
        ("accept", E::Accept),
        ("words", E::NewWords),
        ("given", E::Given),
        ("propose", E::Propose(closing())),
        (
            "return",
            E::Return {
                re: "c2",
                actor: OTHER,
            },
        ),
        (
            "return by writer",
            E::Return {
                re: "c2",
                actor: LEAD,
            },
        ),
        (
            "late return",
            E::Return {
                re: "c1",
                actor: LEAD,
            },
        ),
        ("check", E::Check),
        ("reach", close(None, Reached)),
        ("drop", close(None, Dropped)),
        ("reach c2", close(Some("c2"), Reached)),
        ("drop c2", close(Some("c2"), Dropped)),
        ("late close", close(Some("c1"), Reached)),
        ("reach quoted", quoted(None, Reached)),
        ("drop quoted", quoted(None, Dropped)),
        ("reach c2 quoted", quoted(Some("c2"), Reached)),
        ("drop c2 quoted", quoted(Some("c2"), Dropped)),
        ("late close quoted", quoted(Some("c1"), Reached)),
        ("reopen", E::Reopen { re: "x2" }),
        ("late reopen", E::Reopen { re: "x1" }),
    ];
    const P: &str = "person";
    const PR: &str = "person,root,root+lead";
    const L: &str = "lead,root+lead";
    const ANY: &str = "person,root,lead,root+lead,another lead,other";
    let legal: &[(&str, &str, &str, &str)] = &[
        ("proposed", "accept", "open", P),
        ("open", "accept", "open", P),
        ("closing", "accept", "closing", P),
        ("proposed", "words", "proposed", ANY),
        ("open", "words", "open", ANY),
        ("closing", "words", "open", ANY),
        ("proposed", "given", "proposed", PR),
        ("open", "given", "open", PR),
        ("closing", "given", "open", PR),
        ("open", "propose", "closing", L),
        // Who is the project lead is the fold's to check, not the table's.
        ("proposed", "check", "proposed", ANY),
        ("closing", "return", "open", P),
        ("closing", "return by writer", "open", ANY),
        ("open", "reach", "reached", P),
        ("closing", "reach", "reached", P),
        ("open", "drop", "dropped", P),
        ("closing", "drop", "dropped", P),
        ("closing", "reach c2", "reached", P),
        ("closing", "drop c2", "dropped", P),
        ("proposed", "drop", "dropped", PR),
        ("proposed", "drop quoted", "dropped", PR),
        // The coordinator, on the person's words.
        ("open", "reach quoted", "reached", PR),
        ("closing", "reach quoted", "reached", PR),
        ("open", "drop quoted", "dropped", PR),
        ("closing", "drop quoted", "dropped", PR),
        ("closing", "reach c2 quoted", "reached", PR),
        ("closing", "drop c2 quoted", "dropped", PR),
        ("reached", "reopen", "open", P),
        ("dropped", "reopen", "open", P),
    ];
    let name = |p: &GoalPhase| match p {
        GoalPhase::Proposed => "proposed",
        GoalPhase::Open => "open",
        GoalPhase::Closing(_) => "closing",
        GoalPhase::Reached { .. } => "reached",
        GoalPhase::Dropped { .. } => "dropped",
    };
    for (from, state) in &states {
        for (event, e) in &events {
            for (who, by) in actors() {
                let want = legal
                    .iter()
                    .find(|(f, v, _, may)| {
                        f == from && v == event && may.split(',').any(|m| m == who)
                    })
                    .map(|(_, _, to, _)| *to);
                let got = state.next(e, by);
                assert_eq!(got.as_ref().map(name), want, "{from} {event} by {who}");
            }
        }
    }
}

#[test]
fn the_answers_table_lists_every_legal_move_and_no_other() {
    use Answers::*;
    use AnswersEvent as E;
    let (a, b) = (LEAD, OTHER);
    let unconfirmed = |lead: &str| Unconfirmed { lead: lead.into() };
    let confirmed = |version| Confirmed {
        lead: a.into(),
        version,
    };
    let states = [Nobody, unconfirmed(a), confirmed(1), confirmed(2)];
    let confirm = |actor, version| E::Confirm {
        actor,
        version,
        current: 2,
    };
    let events = [
        E::Given { lead: a },
        E::Given { lead: b },
        confirm(a, 2),
        confirm(a, 1),
        confirm(b, 2),
        E::Wrote {
            actor: a,
            version: 3,
        },
        E::Wrote {
            actor: b,
            version: 3,
        },
        E::NewSession { agent: a },
        E::NewSession { agent: b },
        E::Ended,
    ];
    let mut legal = vec![
        (Nobody, E::Given { lead: a }, unconfirmed(a)),
        (Nobody, E::Given { lead: b }, unconfirmed(b)),
        (unconfirmed(a), confirm(a, 2), confirmed(2)),
        (confirmed(1), E::NewSession { agent: a }, unconfirmed(a)),
        (confirmed(2), E::NewSession { agent: a }, unconfirmed(a)),
    ];
    for from in [unconfirmed(a), confirmed(1), confirmed(2)] {
        let wrote = E::Wrote {
            actor: a,
            version: 3,
        };
        legal.push((from.clone(), wrote, confirmed(3)));
        legal.push((from.clone(), E::Given { lead: b }, unconfirmed(b)));
        legal.push((from, E::Ended, Nobody));
    }
    legal.push((confirmed(1), confirm(a, 2), confirmed(2)));
    legal.push((confirmed(2), confirm(a, 2), confirmed(2)));
    for from in &states {
        for e in events {
            let want = legal
                .iter()
                .find(|(f, v, _)| f == from && *v == e)
                .map(|(_, _, to)| to.clone());
            assert_eq!(from.next(e), want, "{from:?} {e:?}");
        }
    }
}

#[test]
fn the_asked_table_lists_every_legal_move_and_no_other() {
    use AskedEvent as E;
    let proposal = |id: &str| Proposal {
        id: id.into(),
        on: 1,
        text: "t".into(),
        known: None,
        why: "w".into(),
        by: LEAD.into(),
    };
    let accept = |re| E::Accept {
        re,
        actor: OTHER,
        quoted: false,
    };
    let quoted = |actor| E::Accept {
        re: "p2",
        actor,
        quoted: true,
    };
    let states = [Asked::None, Asked::Waiting(proposal("p2"))];
    let events = [
        ("propose", E::Propose(proposal("p3"))),
        ("accept", accept("p2")),
        ("late accept", accept("p1")),
        ("quoted, own", quoted(LEAD)),
        ("quoted, another's", quoted(OTHER)),
        (
            "refuse",
            E::Refuse {
                re: "p2",
                actor: OTHER,
            },
        ),
        (
            "take back",
            E::Refuse {
                re: "p2",
                actor: LEAD,
            },
        ),
        (
            "late refuse",
            E::Refuse {
                re: "p1",
                actor: LEAD,
            },
        ),
        ("fall", E::Fall),
    ];
    for state in &states {
        for (event, e) in &events {
            for (who, by) in actors() {
                let want = match (state, *event) {
                    (Asked::None, "propose") => Some(Asked::Waiting(proposal("p3"))),
                    (Asked::Waiting(_), "accept" | "refuse") if by.person => Some(Asked::None),
                    (Asked::Waiting(_), "quoted, own") if by.person || by.root => Some(Asked::None),
                    (Asked::Waiting(_), "quoted, another's") if by.person => Some(Asked::None),
                    (Asked::Waiting(_), "take back" | "fall") => Some(Asked::None),
                    _ => None,
                };
                assert_eq!(state.next(e, by), want, "{state:?} {event} by {who}");
            }
        }
    }
}

#[test]
fn who_may_change_the_words() {
    use MayChange::*;
    // The words are the person's / the lead's own.
    let want = [
        ("person", AtOnce, AtOnce),
        ("root", Asks, No),
        ("lead", Asks, AtOnce),
        ("root+lead", Asks, AtOnce),
        ("another lead", No, No),
        ("other", No, No),
    ];
    for ((who, by), (name, persons, leads)) in actors().into_iter().zip(want) {
        assert_eq!(who, name);
        assert_eq!(words_rule(true, by), persons, "{who}");
        assert_eq!(words_rule(false, by), leads, "{who}");
    }
}

// The fold.

#[test]
fn a_goal_is_made_once_and_only_by_who_may() {
    let mut l = Log::new();
    for actor in [WORKER, "host:h", "human:other"] {
        l.refused(actor, created(G, false), None, None);
    }
    // Only the coordinator proposes one for old work.
    l.refused(LEAD, created(G, true), None, None);
    l.refused(PERSON, created(G, true), None, None);
    l.refused(ROOT, created("goal:No Slug", false), None, None);
    l.by(LEAD, created(G, false));
    assert_eq!(l.goal().words.version, 1);
    assert!(!l.goal().words.persons);
    assert_eq!(
        *l.goal().answers(),
        Answers::Confirmed {
            lead: LEAD.into(),
            version: 1
        }
    );
    // One name in the whole fleet.
    l.refused(PERSON, created(G, false), None, None);

    for (actor, re, persons) in [
        (ROOT, None, false),
        (ROOT, Some("01TEXT"), true),
        (PERSON, None, true),
    ] {
        let mut l = Log::new();
        l.say(actor, created(G, false), None, re);
        assert_eq!(l.goal().words.persons, persons, "{actor} {re:?}");
        assert_eq!(*l.goal().answers(), Answers::Nobody, "{actor}");
    }
}

#[test]
fn a_version_is_numbered_by_the_fold_and_stands_on_the_newest() {
    let mut l = Log::with_goal();
    let first = l.event(PERSON, changed(1, Some("five minutes"), None), None, None);
    l.apply(&first);
    assert_eq!(l.goal().words.version, 2);
    assert_eq!(
        l.goal().words.known.as_deref(),
        Some("the slowest run of a week")
    );
    // The same event again, and another on the older version.
    let goals = l.s.goals.clone();
    l.apply(&first);
    assert_eq!(l.s.goals, goals);
    l.refused(PERSON, changed(1, Some("one minute"), None), None, None);
    l.refused(PERSON, changed(3, Some("one minute"), None), None, None);
    // The same words, an empty text, nothing at all.
    l.refused(PERSON, changed(2, Some("five minutes"), None), None, None);
    l.refused(PERSON, changed(2, Some("  "), None), None, None);
    l.refused(PERSON, changed(2, None, None), None, None);
    // The lead asks first for the person's words.
    l.refused(LEAD, changed(2, Some("one minute"), None), None, None);

    l.by(PERSON, changed(2, None, Some("")));
    assert_eq!(l.goal().words.known, None);
    assert_eq!(l.goal().words.text, "five minutes");
    assert_eq!(l.goal().words.version, 3);

    // An older one is taken again: it must be older, and its words in the event.
    l.refused(PERSON, again(3, 3, Some("x")), None, None);
    l.refused(PERSON, again(3, 0, Some("x")), None, None);
    l.refused(PERSON, again(3, 1, None), None, None);
    l.by(PERSON, again(3, 1, Some("Checks end in ten minutes")));
    assert_eq!(l.goal().words.version, 4);
    assert_eq!(l.goal().words.text, "Checks end in ten minutes");
}

#[test]
fn a_leads_words_are_the_leads_until_the_person_takes_them() {
    let mut l = Log::new();
    l.by(LEAD, created(G, false));
    l.refused(ROOT, changed(1, Some("the root's"), None), None, None);
    l.refused(ROOT, proposed_change(1, "the root's"), None, None);
    l.refused(LEAD, proposed_change(1, "not needed"), None, None);
    l.by(LEAD, changed(1, Some("mine"), None));
    assert_eq!(l.goal().words.version, 2);
    // Its own new version confirms it, so it can propose to close.
    assert_eq!(l.s.goal_works_to(G), None);
    let closing = l.by(LEAD, close_proposed(2));
    l.re(PERSON, returned(), &closing);
    l.refused(PERSON, accepted(1), None, None);
    l.refused(LEAD, accepted(2), None, None);
    l.by(PERSON, accepted(2));
    assert!(l.goal().words.persons);
    l.refused(LEAD, changed(2, Some("mine again"), None), None, None);
}

#[test]
fn a_proposed_goal_is_accepted_or_dropped() {
    let mut l = Log::new();
    l.by(ROOT, created(G, true));
    assert_eq!(*l.goal().phase(), GoalPhase::Proposed);
    l.refused(ROOT, accepted(1), None, None);
    l.by(PERSON, accepted(1));
    assert_eq!(*l.goal().phase(), GoalPhase::Open);
    assert!(l.goal().words.persons);

    let mut l = Log::new();
    l.by(ROOT, created(G, true));
    l.refused(ROOT, closed(GoalOutcome::Reached), None, None);
    l.by(ROOT, closed(GoalOutcome::Dropped));
    assert!(l.goal().phase().ended());
}

#[test]
fn a_change_asked_for_waits_for_the_person_and_an_older_one_changes_nothing() {
    let mut l = Log::with_goal();
    l.refused(OTHER, proposed_change(1, "theirs"), None, None);
    l.refused(LEAD, proposed_change(2, "ahead"), None, None);
    let first = l.by(LEAD, proposed_change(1, "first"));
    // One at a time, and no proposal to close beside it.
    l.refused(ROOT, proposed_change(1, "second"), None, None);
    l.by(LEAD, confirmed(1));
    l.refused(LEAD, close_proposed(1), None, None);
    l.refused(ROOT, change_refused(), None, Some(&first));
    // Its writer takes it back.
    l.re(LEAD, change_refused(), &first);
    assert_eq!(*l.goal().asked(), Asked::None);

    let second = l.by(ROOT, proposed_change(1, "second"));
    l.refused(PERSON, change_accepted(), None, Some(&first));
    l.refused(PERSON, change_refused(), None, Some(&first));
    l.refused(LEAD, change_accepted(), None, Some(&second));
    l.by(LEAD, confirmed(1));
    l.re(PERSON, change_accepted(), &second);
    // The lead has still to see the yes.
    assert_eq!(l.s.goal_works_to(G), Some(1));
    let words = &l.goal().words;
    assert_eq!((words.version, words.text.as_str()), (2, "second"));
    assert_eq!((words.by.as_str(), words.persons), (ROOT, true));
    l.refused(PERSON, change_accepted(), None, Some(&second));

    // It falls with new words and with another lead.
    let third = l.by(LEAD, proposed_change(2, "third"));
    l.by(PERSON, changed(2, Some("the person's own"), None));
    assert_eq!(*l.goal().asked(), Asked::None);
    l.refused(PERSON, change_accepted(), None, Some(&third));
    let fourth = l.by(LEAD, proposed_change(3, "fourth"));
    l.by(ROOT, given(OTHER));
    l.refused(PERSON, change_accepted(), None, Some(&fourth));
}

#[test]
fn a_proposal_to_close_is_about_one_version_and_one_lead() {
    let mut l = Log::with_goal();
    l.refused(LEAD, close_proposed(1), None, None);
    l.refused(OTHER, confirmed(1), None, None);
    l.refused(LEAD, confirmed(2), None, None);
    l.by(LEAD, confirmed(1));
    l.refused(OTHER, close_proposed(1), None, None);
    let first = l.by(LEAD, close_proposed(1));
    l.refused(LEAD, close_proposed(1), None, None);
    l.refused(LEAD, proposed_change(1, "while closing"), None, None);
    l.re(PERSON, returned(), &first);
    assert_eq!(*l.goal().phase(), GoalPhase::Open);

    let second = l.by(LEAD, close_proposed(1));
    l.refused(PERSON, returned(), None, Some(&first));
    l.refused(PERSON, closed(GoalOutcome::Reached), None, Some(&first));
    l.refused(LEAD, closed(GoalOutcome::Reached), None, Some(&second));
    // New words: it was about the old ones.
    l.by(PERSON, changed(1, Some("five minutes"), None));
    assert_eq!(*l.goal().phase(), GoalPhase::Open);
    l.refused(PERSON, closed(GoalOutcome::Reached), None, Some(&second));
    l.refused(LEAD, close_proposed(2), None, None);
    l.by(LEAD, confirmed(2));
    l.by(LEAD, close_proposed(2));
    // Another lead has not said it.
    l.by(ROOT, given(OTHER));
    assert_eq!(*l.goal().phase(), GoalPhase::Open);
    l.refused(LEAD, confirmed(2), None, None);
}

#[test]
fn an_ended_goal_keeps_its_words_and_counts_on_from_them() {
    let mut l = Log::with_goal();
    l.by(PERSON, changed(1, Some("five minutes"), None));
    l.by(LEAD, confirmed(2));
    l.by(LEAD, said("half way"));
    l.by(LEAD, wait_added("a reviewer"));
    let proposal = l.by(LEAD, close_proposed(2));
    let first = l.re(PERSON, closed(GoalOutcome::Reached), &proposal);
    let g = l.goal();
    assert_eq!(*g.answers(), Answers::Nobody);
    assert_eq!((g.said.clone(), g.waits.len()), (None, 0));
    assert_eq!((g.words.version, g.words.persons), (2, true));
    for (actor, body) in [
        (ROOT, given(LEAD)),
        (PERSON, changed(2, Some("new"), None)),
        (ROOT, wait_added("x")),
        (ROOT, moved_to("q")),
    ] {
        l.refused(actor, body, None, None);
    }
    l.refused(ROOT, reopened(), None, Some(&first));
    l.re(PERSON, reopened(), &first);
    let second = l.by(PERSON, closed(GoalOutcome::Dropped));
    // A late reopening of the first closure does not undo the second.
    l.refused(PERSON, reopened(), None, Some(&first));
    l.re(PERSON, reopened(), &second);
    l.by(PERSON, moved_to("q"));
    l.by(PERSON, changed(2, Some("three minutes"), None));
    assert_eq!(l.goal().words.version, 3);
    assert_eq!(l.goal().project, "q");
}

#[test]
fn only_a_new_life_of_the_lead_takes_the_confirmation() {
    let confirmed_1 = |lead: &str| Answers::Confirmed {
        lead: lead.into(),
        version: 1,
    };
    let mut l = Log::with_goal();
    l.by(LEAD, confirmed(1));
    // A host that restarts lists the same life again, and a `/clear` keeps it.
    l.up(LEAD, "w1");
    let cleared = Known::AgentCleared(AgentCleared { agent: LEAD.into() });
    l.by("host:h", cleared);
    l.up(OTHER, "w9");
    assert_eq!(*l.goal().answers(), confirmed_1(LEAD));
    l.down(LEAD);
    l.up(LEAD, "w1");
    assert_eq!(
        *l.goal().answers(),
        Answers::Unconfirmed { lead: LEAD.into() }
    );
}

#[test]
fn a_rename_moves_the_lead_and_keeps_the_confirmation() {
    const NEW: &str = "agent:h/s/renamed";
    let mut l = Log::with_goal();
    let health = serde_json::json!({
        "host": "h", "disk_free": 0, "disk_total": 0, "agents": 0, "renames": true,
    });
    let health = Known::HostHealth(serde_json::from_value(health).unwrap());
    l.by("host:h", health);
    l.task(T, LEAD);
    l.set_goal(LEAD, T, Some(G));
    l.by(PERSON, changed(1, Some("five minutes"), None));
    l.by(LEAD, confirmed(2));
    l.say(LEAD, looked(2, LookOutcome::Kept), Some(T), None);
    l.by(LEAD, proposed_change(2, "asked"));
    let rename = Known::AgentRenamed(AgentRenamed {
        agent: NEW.into(),
        pane: "w1".into(),
        from: Some(LEAD.into()),
        rule: "rename".into(),
        prev: None,
    });
    l.by(LEAD, rename);
    assert_eq!(
        *l.goal().answers(),
        Answers::Confirmed {
            lead: NEW.into(),
            version: 2
        }
    );
    assert!(matches!(l.goal().asked(), Asked::Waiting(p) if p.by == NEW));
    let on = l.s.tasks[T].goal.as_ref().unwrap();
    assert_eq!(on.looked.as_ref().unwrap().by, NEW);
    assert_eq!(l.s.tasks[T].created_by.as_deref(), Some(NEW));
    assert!(l.s.goal_not_looked(G).is_empty());

    // Another rule moves the ids, and the `agent.up` that follows is a new life.
    const ADOPTED: &str = "agent:h/s/adopted";
    let adopt = Known::AgentRenamed(AgentRenamed {
        agent: ADOPTED.into(),
        pane: "w1".into(),
        from: Some(NEW.into()),
        rule: "adopt".into(),
        prev: None,
    });
    l.by("host:h", adopt);
    assert_eq!(l.goal().answers().lead(), Some(ADOPTED));
    l.up(ADOPTED, "w1");
    assert_eq!(
        *l.goal().answers(),
        Answers::Unconfirmed {
            lead: ADOPTED.into()
        }
    );
}

#[test]
fn a_task_hangs_on_a_goal_by_who_has_to_do_with_it() {
    let mut l = Log::with_goal();
    l.task(T, ROOT);
    let goal_of = |l: &Log| l.s.tasks[T].goal.as_ref().map(|g| g.goal.clone());
    for actor in [OTHER, WORKER, "host:h"] {
        let body = Known::TaskGoalSet(TaskGoalSet {
            goal: Some(G.into()),
        });
        l.refused(actor, body, Some(T), None);
    }
    // Its maker, its owner, the lead above the owner, the person.
    l.task("task:p/2", WORKER);
    l.set_goal(WORKER, "task:p/2", Some(G));
    assert!(l.s.tasks["task:p/2"].goal.is_some());
    l.assign(T, WORKER);
    for actor in [WORKER, LEAD, ROOT, PERSON] {
        l.set_goal(actor, T, Some(G));
        assert_eq!(goal_of(&l).as_deref(), Some(G), "{actor}");
        l.set_goal(actor, T, None);
        assert_eq!(goal_of(&l), None, "{actor}");
    }
    let unknown = Known::TaskGoalSet(TaskGoalSet {
        goal: Some("goal:none".into()),
    });
    l.refused(ROOT, unknown, Some(T), None);
}

#[test]
fn what_the_lead_has_not_looked_at_is_worked_out() {
    let mut l = Log::with_goal();
    for t in ["task:p/1", "task:p/2", "task:p/3"] {
        l.task(t, ROOT);
        l.set_goal(ROOT, t, Some(G));
    }
    assert!(l.s.goal_not_looked(G).is_empty());
    l.by(PERSON, changed(1, Some("five minutes"), None));
    assert_eq!(l.s.goal_not_looked(G).len(), 3);
    l.task("task:p/4", ROOT);
    l.set_goal(ROOT, "task:p/4", Some(G));
    assert_eq!(l.s.goal_not_looked(G).len(), 3);
    let t1 = Some("task:p/1");
    l.refused(LEAD, looked(1, LookOutcome::Kept), t1, None);
    l.refused(ROOT, looked(2, LookOutcome::Kept), t1, None);
    l.say(LEAD, looked(2, LookOutcome::Changed), t1, None);
    l.say(
        LEAD,
        looked(2, LookOutcome::Dropped),
        Some("task:p/2"),
        None,
    );
    assert_eq!(l.s.tasks["task:p/2"].goal, None);
    assert_eq!(l.s.goal_not_looked(G), ["task:p/3"]);
    // Another lead has looked at none since the change.
    l.by(ROOT, given(OTHER));
    assert_eq!(l.s.goal_not_looked(G), ["task:p/1", "task:p/3"]);
}

#[test]
fn the_counts_add_up_and_an_ended_goal_lets_go_of_its_open_tasks() {
    let mut l = Log::with_goal();
    let ids: Vec<String> = (1..=7).map(|n| format!("task:p/{n}")).collect();
    for t in &ids {
        l.task(t, ROOT);
        l.set_goal(ROOT, t, Some(G));
    }
    let state = |l: &mut Log, t: &str, state| {
        let body = Known::TaskState(TaskStateChanged {
            state,
            reason: None,
        });
        let re = l.s.tasks[t].attempt().map(str::to_string);
        l.say(ROOT, body, Some(t), re.as_deref());
    };
    l.assign(&ids[0], WORKER);
    state(&mut l, &ids[0], TaskState::Completed);
    l.assign(&ids[1], WORKER);
    state(&mut l, &ids[1], TaskState::Failed);
    state(&mut l, &ids[2], TaskState::Canceled);
    l.assign(&ids[3], WORKER);
    let dep = Known::DepAdded(Dep { on: ids[4].clone() });
    l.say(ROOT, dep, Some(&ids[3]), None);
    let blocker = Known::BlockerRaised(BlockerRaised {
        agent: None,
        what: "x".into(),
        owner: Some("h".into()),
        unblocks_when: None,
        wake_at: None,
        pid: None,
        started: None,
    });
    l.say(ROOT, blocker, Some(&ids[5]), None);
    l.assign(&ids[6], LEAD);
    assert_eq!(
        l.s.goal_counts(G),
        Counts {
            done: 1,
            blocked: 3,
            in_work: 1,
            not_started: 1,
        }
    );
    let ended = l.by(PERSON, closed(GoalOutcome::Reached));
    assert_eq!(l.s.goal_counts(G).done, 1);
    assert_eq!(l.s.goal_of(&l.s.tasks[&ids[6]]), None);
    l.re(PERSON, reopened(), &ended);
    assert_eq!(l.s.goal_of(&l.s.tasks[&ids[6]]), Some(G));
}

#[test]
fn what_waits_for_the_person_is_counted_once() {
    let mut l = Log::with_goal();
    l.task(T, ROOT);
    l.set_goal(ROOT, T, Some(G));
    l.task("task:p/2", ROOT);
    let ask = || {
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
    };
    l.say(LEAD, ask(), Some(T), None);
    l.say(LEAD, ask(), Some("task:p/2"), None);
    l.by(LEAD, wait_added(OPERATOR));
    let wait = l.by(LEAD, wait_added("a reviewer"));
    l.by(LEAD, proposed_change(1, "asked"));
    assert_eq!(l.s.goal_waits_for_operator(G), 3);
    assert_eq!(l.s.waits_for_operator(), 4);
    l.refused(
        OTHER,
        Known::GoalWaitEnded(GoalWaitEnded {}),
        None,
        Some(&wait),
    );
    l.re("hub:h", Known::GoalWaitEnded(GoalWaitEnded {}), &wait);
    assert_eq!(l.goal().waits.len(), 1);
}

#[test]
fn a_goal_moves_with_its_work_and_not_with_words() {
    let mut l = Log::with_goal();
    let made = l.goal().moved;
    l.by(PERSON, changed(1, Some("five minutes"), None));
    l.by(LEAD, said("half way"));
    l.by(LEAD, confirmed(2));
    assert_eq!(l.goal().moved, made);
    l.task(T, ROOT);
    l.set_goal(ROOT, T, Some(G));
    let put = l.at;
    assert_eq!(l.goal().moved, put);
    l.assign(T, WORKER);
    assert_eq!(l.goal().moved, l.at);

    let later = l.at + STILL_AFTER;
    assert!(
        !l.s.goal_marks(G, later - Duration::seconds(1))
            .does_not_move
    );
    assert!(l.s.goal_marks(G, later).does_not_move);
}

#[test]
fn a_goal_with_nobody_or_whose_lead_is_gone_says_so() {
    let mut l = Log::new();
    l.by(PERSON, created(G, false));
    assert_eq!(l.s.goal_marks(G, l.at).no_lead, Some(NoLead::Nobody));
    l.by(ROOT, given(LEAD));
    assert_eq!(l.s.goal_marks(G, l.at).no_lead, None);
    assert!(!l.s.lead_without_goal(LEAD, l.at + GONE_AFTER));
    assert!(!l.s.lead_without_goal(OTHER, l.at));
    assert!(l.s.lead_without_goal(OTHER, l.at + GONE_AFTER));
    assert!(!l.s.lead_without_goal(WORKER, l.at + GONE_AFTER));
    l.down(LEAD);
    let down = l.at;
    let before = down + GONE_AFTER - Duration::seconds(1);
    assert_eq!(l.s.goal_marks(G, before).no_lead, None);
    assert_eq!(
        l.s.goal_marks(G, down + GONE_AFTER).no_lead,
        Some(NoLead::Gone)
    );
}

#[test]
fn a_state_from_before_goals_loads_and_one_log_folds_the_same_through_a_snapshot() {
    let mut v = serde_json::to_value(State::default()).unwrap();
    assert!(v.get("goals").is_none(), "none is not written");
    v.as_object_mut().unwrap().remove("goals");
    assert!(serde_json::from_value::<State>(v).unwrap().goals.is_empty());

    let mut l = Log::with_goal();
    l.task(T, ROOT);
    // A task as a snapshot of the step before wrote it.
    let mut old = serde_json::to_value(&l.s.tasks[T]).unwrap();
    old.as_object_mut().unwrap().remove("created_by");
    let old: Task = serde_json::from_value(old).unwrap();
    assert_eq!((old.goal, old.created_by), (None, None));

    l.set_goal(ROOT, T, Some(G));
    l.by(LEAD, confirmed(1));
    l.by(LEAD, proposed_change(1, "asked"));
    l.by(PERSON, changed(1, Some("five minutes"), None));
    l.say(LEAD, looked(2, LookOutcome::Kept), Some(T), None);
    l.by(LEAD, confirmed(2));
    l.by(LEAD, wait_added(OPERATOR));
    l.by(LEAD, close_proposed(2));
    l.by(PERSON, closed(GoalOutcome::Reached));
    for half in 0..l.events.len() {
        let first = State::fold(&l.events[..half]);
        let json = serde_json::to_string(&first).unwrap();
        let mut s: State = serde_json::from_str(&json).unwrap();
        for e in &l.events[half..] {
            s.apply(e);
        }
        assert_eq!(s.goals, l.s.goals, "split at {half}");
        assert_eq!(s.tasks, l.s.tasks, "split at {half}");
    }
}

#[test]
fn every_goal_event_is_written_only_as_the_protocol_says() {
    let parse = |actor: &str, body: Known, task: Option<&str>, re: Option<&str>| {
        let mut l = Log::new();
        let e = l.event(actor, body, task, re);
        parse_human(&serde_json::to_value(e).unwrap())
    };
    let re = new_id();
    let re = Some(re.as_str());
    assert!(parse(PERSON, created(G, false), None, None).is_ok());
    assert!(matches!(
        parse("host:h", created(G, false), None, None),
        Err(Reject::Forbidden(_))
    ));
    assert!(matches!(
        parse(PERSON, created("goal:Nope", false), None, None),
        Err(Reject::BadRequest(_))
    ));
    assert!(matches!(
        parse(LEAD, said(&"x".repeat(MAX_GOAL_SAID + 1)), None, None),
        Err(Reject::BadRequest(_))
    ));
    assert!(matches!(
        parse(ROOT, given("lead"), None, None),
        Err(Reject::BadRequest(_))
    ));
    for (actor, body) in [
        (PERSON, change_accepted()),
        (PERSON, change_refused()),
        (PERSON, returned()),
        (PERSON, reopened()),
        ("hub:h", Known::GoalWaitEnded(GoalWaitEnded {})),
    ] {
        assert!(parse(actor, body.clone(), None, re).is_ok(), "{body:?}");
        assert!(parse(actor, body, None, None).is_err(), "needs re");
    }
    for actor in [LEAD, "hub:h"] {
        assert!(parse(actor, reopened(), None, re).is_err(), "{actor}");
        assert!(parse(actor, accepted(1), None, None).is_err(), "{actor}");
    }
    assert!(parse(LEAD, looked(1, LookOutcome::Kept), None, None).is_err());
    assert!(parse(LEAD, looked(1, LookOutcome::Kept), Some(T), None).is_ok());
}

/// How large the state grows: `cargo test size_of_goals -- --nocapture`.
#[test]
fn size_of_goals() {
    let goal = |ended: bool| {
        let mut l = Log::with_goal();
        let text = "Every check of a pull request ends in ten minutes on the slowest host, \
                    and a red one says which test failed and why, without opening the log."
            .repeat(2);
        l.by(PERSON, changed(1, Some(&text), Some(&text)));
        l.by(LEAD, confirmed(2));
        if ended {
            l.by(PERSON, closed(GoalOutcome::Reached));
        } else {
            l.by(LEAD, said(&"y".repeat(MAX_GOAL_SAID)));
            l.by(LEAD, wait_added(OPERATOR));
        }
        serde_json::to_string(l.goal()).unwrap().len()
    };
    let (open, ended) = (goal(false), goal(true));
    println!(
        "300 open goals: {} bytes; 1000 ended: {} bytes",
        300 * open,
        1000 * ended
    );
    assert!(open < 2048 && ended < 1536, "{open} {ended}");
}

#[test]
fn a_successor_that_takes_the_leads_name_has_still_to_confirm() {
    use crate::state::succession::tests::{Fleet, NAME};
    let (mut f, _) = Fleet::lead();
    let role = Known::AgentRole(AgentRole {
        agent: "agent:h/s/boss".into(),
        level: Some(Level::RootCoordinator),
        lead: None,
        domain: None,
    });
    f.fold("agent:h/s/boss", role, None);
    f.fold("agent:h/s/boss", created(G, false), None);
    f.fold("agent:h/s/boss", given(NAME), None);
    f.fold(NAME, confirmed(1), None);
    f.due("w1");
    assert!(matches!(f.s.goals[G].answers(), Answers::Confirmed { .. }));
    let take = f.take("w1");
    f.s.apply(&take);
    assert_eq!(
        *f.s.goals[G].answers(),
        Answers::Unconfirmed { lead: NAME.into() }
    );
}

#[test]
fn a_goals_words_are_at_most_500_characters_each() {
    // Characters, not bytes: two bytes each here.
    let fits = "ц".repeat(MAX_GOAL_WORDS);
    let long = "ц".repeat(MAX_GOAL_WORDS + 1);
    let new = |text: &str, known: &str| {
        Known::GoalCreated(GoalCreated {
            goal: G.into(),
            project: "p".into(),
            text: text.into(),
            known: Some(known.into()),
            proposed: false,
        })
    };
    let mut l = Log::new();
    l.refused(PERSON, new(&long, "k"), None, None);
    l.refused(PERSON, new("t", &long), None, None);
    l.by(PERSON, new(&fits, &fits));
    l.refused(PERSON, changed(1, Some(&long), None), None, None);
    l.refused(PERSON, changed(1, None, Some(&long)), None, None);
    l.by(ROOT, given(LEAD));
    l.refused(LEAD, proposed_change(1, &long), None, None);
    for body in [
        new(&long, "k"),
        new("t", &long),
        changed(1, Some(&long), None),
        changed(1, None, Some(&long)),
        proposed_change(1, &long),
    ] {
        let e = l.event(ROOT, body, None, None);
        let got = parse_strict(&serde_json::to_value(e).unwrap());
        assert!(matches!(got, Err(Reject::BadRequest(_))), "{got:?}");
    }
}

#[test]
fn every_text_that_stays_has_a_limit() {
    let long = |n: usize| "ц".repeat(n);
    let why = |text: String| {
        Known::GoalChangeProposed(GoalChangeProposed {
            goal: G.into(),
            on: 1,
            text: Some("t".into()),
            known: None,
            again: None,
            why: text,
        })
    };
    let wait = |what: String, on: String| {
        Known::GoalWaitAdded(GoalWaitAdded {
            goal: G.into(),
            what,
            on,
            pr: None,
            since: None,
        })
    };
    let close = |reached: Vec<String>, left: Option<String>| {
        Known::GoalCloseProposed(GoalCloseProposed {
            goal: G.into(),
            version: 1,
            reached,
            left,
        })
    };
    let no = Known::GoalReturned(GoalReturned {
        goal: G.into(),
        words: Some(long(MAX_GOAL_WORDS + 1)),
    });
    for body in [
        why(long(MAX_GOAL_WORDS + 1)),
        wait(long(MAX_GOAL_WORDS + 1), "x".into()),
        wait("x".into(), long(MAX_GOAL_NAME + 1)),
        close(vec!["x".into(); MAX_REACHED + 1], None),
        close(vec![long(MAX_REACHED_LINE + 1)], None),
        close(vec![], Some(long(MAX_GOAL_WORDS + 1))),
        no,
    ] {
        assert!(over_goal_limit(&body).is_some(), "{body:?}");
        let mut l = Log::with_goal();
        l.by(LEAD, confirmed(1));
        l.refused(LEAD, body, None, None);
    }
    for body in [
        why(long(MAX_GOAL_WORDS)),
        wait(long(MAX_GOAL_WORDS), long(MAX_GOAL_NAME)),
        close(vec![long(MAX_REACHED_LINE); MAX_REACHED], None),
    ] {
        assert_eq!(over_goal_limit(&body), None, "{body:?}");
    }
    assert!(!is_goal_id(&format!(
        "goal:{}",
        "a".repeat(MAX_GOAL_NAME + 1)
    )));
}

#[test]
fn a_leads_own_new_words_confirm_it_and_leave_its_tasks_to_look_at() {
    let mut l = Log::new();
    l.by(LEAD, created(G, false));
    l.task(T, LEAD);
    l.set_goal(LEAD, T, Some(G));
    l.up(LEAD, "w2");
    l.by(LEAD, changed(1, Some("mine"), None));
    assert_eq!(
        *l.goal().answers(),
        Answers::Confirmed {
            lead: LEAD.into(),
            version: 2
        }
    );
    assert_eq!(l.s.goal_not_looked(G), [T]);
}

/// A wait's `pr` names a pull request, so `#pr<n>` is taken and ends with it too (#2141).
#[test]
fn a_wait_on_the_pr_form_ends_with_its_pull_request() {
    for pr in ["o/r#7", "O/R#pr7"] {
        let mut l = Log::with_goal();
        let mut wait = wait_added("a reviewer");
        if let Known::GoalWaitAdded(d) = &mut wait {
            d.pr = Some(pr.into());
        }
        let id = l.by(LEAD, wait);
        let merged = serde_json::from_value(serde_json::json!(
            {"repo": "o/r", "pr": 7, "state": "merged"}
        ))
        .unwrap();
        let ended = l.s.waits_ended_by(&merged, t0() + Duration::hours(1));
        assert_eq!(ended, [(id, l.goal().project.clone())], "{pr}");
    }
}

// The order of goals and of a goal's tasks (#2576).

fn ordered(goal: &str, before: Option<&str>) -> Known {
    Known::GoalOrdered(GoalOrdered {
        said: None,
        goal: goal.into(),
        before: before.map(str::to_string),
    })
}

fn task_ordered(before: Option<&str>) -> Known {
    Known::TaskOrdered(TaskOrdered {
        before: before.map(str::to_string),
    })
}

/// The order as ids, a `*` after what the person placed.
fn places(order: &[Place]) -> Vec<String> {
    let mark = |p: &Place| format!("{}{}", p.id, if p.person { "*" } else { "" });
    order.iter().map(mark).collect()
}

impl Log {
    /// Four open goals, `goal:a` the oldest.
    fn with_four_goals() -> Self {
        let mut l = Log::new();
        for g in ["goal:a", "goal:b", "goal:c", "goal:d"] {
            l.by(PERSON, created(g, false));
        }
        l
    }

    /// Tries a move: the hub refuses it and the fold leaves every order as it is.
    fn no_move(&mut self, actor: &str, body: Known, task: Option<&str>) {
        let e = self.event(actor, body, task, None);
        assert!(
            self.s.refuses_order(&e).is_some(),
            "{actor}: the hub took it"
        );
        let (goals, order) = (self.s.goals.clone(), self.s.goal_order.clone());
        self.apply(&e);
        assert_eq!(
            (&self.s.goals, &self.s.goal_order),
            (&goals, &order),
            "{actor}"
        );
    }
}

#[test]
fn a_goal_stands_before_the_one_the_move_names_or_last_of_the_placed() {
    let mut l = Log::with_four_goals();
    l.by(ROOT, ordered("goal:c", None));
    l.by(ROOT, ordered("goal:d", None));
    assert_eq!(places(&l.s.goal_order), ["goal:c", "goal:d"]);
    l.by(ROOT, ordered("goal:d", Some("goal:c")));
    assert_eq!(places(&l.s.goal_order), ["goal:d", "goal:c"]);
}

#[test]
fn a_move_before_an_unplaced_goal_places_those_ahead_of_it_where_they_stand() {
    let mut l = Log::with_four_goals();
    l.by(PERSON, ordered("goal:d", Some("goal:b")));
    assert_eq!(places(&l.s.goal_order), ["goal:a", "goal:d*", "goal:b"]);
}

#[test]
fn an_agent_carries_nothing_past_what_the_person_placed() {
    // The person put A before B: A* B, then C and D unplaced.
    let mut l = Log::with_four_goals();
    l.by(PERSON, ordered("goal:a", Some("goal:b")));
    l.by(ROOT, ordered("goal:b", None));
    assert_eq!(places(&l.s.goal_order), ["goal:a*", "goal:b"]);
    // A itself, B over A, an unplaced one over A, and one that would place neighbours.
    l.no_move(ROOT, ordered("goal:a", None), None);
    l.no_move(ROOT, ordered("goal:b", Some("goal:a")), None);
    l.no_move(ROOT, ordered("goal:d", Some("goal:a")), None);
    let e = l.event(ROOT, ordered("goal:d", Some("goal:a")), None, None);
    let why = l.s.refuses_order(&e).unwrap();
    assert!(
        why.starts_with("goal:a: the person placed it; ask them"),
        "{why}"
    );
    // Below A it is free, placing neighbours too.
    l.by(ROOT, ordered("goal:d", Some("goal:b")));
    assert_eq!(places(&l.s.goal_order), ["goal:a*", "goal:d", "goal:b"]);
    l.by(ROOT, ordered("goal:b", Some("goal:d")));
    assert_eq!(places(&l.s.goal_order), ["goal:a*", "goal:b", "goal:d"]);
}

#[test]
fn an_agent_orders_freely_on_one_side_of_the_persons_places_and_not_across() {
    let mut l = Log::with_four_goals();
    l.by(ROOT, ordered("goal:a", None));
    l.by(ROOT, ordered("goal:b", None));
    l.by(PERSON, ordered("goal:c", None));
    l.by(ROOT, ordered("goal:b", Some("goal:a")));
    assert_eq!(places(&l.s.goal_order), ["goal:b", "goal:a", "goal:c*"]);
    // Down past it: what the person put below another stays below.
    l.no_move(ROOT, ordered("goal:b", None), None);
    l.no_move(ROOT, ordered("goal:a", Some("goal:d")), None);
}

#[test]
fn the_person_makes_every_move_an_agent_may_not() {
    let mut l = Log::with_four_goals();
    l.by(PERSON, ordered("goal:a", Some("goal:b")));
    l.by(PERSON, ordered("goal:b", Some("goal:a")));
    assert_eq!(places(&l.s.goal_order), ["goal:b*", "goal:a*"]);
    l.by(PERSON, ordered("goal:d", Some("goal:a")));
    assert_eq!(places(&l.s.goal_order), ["goal:b*", "goal:d*", "goal:a*"]);
    l.by(PERSON, ordered("goal:a", Some("goal:b")));
    assert_eq!(places(&l.s.goal_order), ["goal:a*", "goal:b*", "goal:d*"]);
}

#[test]
fn a_move_the_order_cannot_take_changes_nothing() {
    let mut l = Log::with_four_goals();
    l.by(ROOT, created("goal:idea", true));
    l.by(PERSON, closed_goal("goal:d", GoalOutcome::Dropped));
    for actor in [LEAD, WORKER] {
        l.no_move(actor, ordered("goal:a", None), None);
    }
    for (goal, before) in [
        ("goal:a", Some("goal:d")),
        ("goal:a", Some("goal:idea")),
        ("goal:a", Some("goal:none")),
        ("goal:a", Some("goal:a")),
        ("goal:d", None),
        ("goal:idea", None),
        ("goal:none", None),
    ] {
        l.no_move(ROOT, ordered(goal, before), None);
    }
}

#[test]
fn an_ended_goal_leaves_the_order_and_comes_back_unplaced() {
    let mut l = Log::with_four_goals();
    l.by(ROOT, ordered("goal:a", None));
    l.by(ROOT, ordered("goal:b", None));
    let close = l.by(PERSON, closed_goal("goal:a", GoalOutcome::Reached));
    assert_eq!(places(&l.s.goal_order), ["goal:b"]);
    let reopen = Known::GoalReopened(GoalReopened {
        goal: "goal:a".into(),
    });
    l.re(PERSON, reopen, &close);
    assert_eq!(places(&l.s.goal_order), ["goal:b"]);
}

#[test]
fn a_goals_tasks_are_ordered_and_leave_with_the_goal_or_their_end() {
    let mut l = Log::with_four_goals();
    for t in ["task:p/1", "task:p/2", "task:p/3", "task:p/4", "task:p/5"] {
        l.task(t, ROOT);
    }
    for t in ["task:p/1", "task:p/2", "task:p/3", "task:p/4"] {
        l.set_goal(ROOT, t, Some("goal:a"));
    }
    let order = |l: &Log| places(&l.s.goals["goal:a"].order);
    // Nobody placed any: the newest first, so a move before the oldest places all of them.
    l.say(
        PERSON,
        task_ordered(Some("task:p/1")),
        Some("task:p/2"),
        None,
    );
    assert_eq!(order(&l), ["task:p/4", "task:p/3", "task:p/2*", "task:p/1"]);
    l.no_move(ROOT, task_ordered(None), Some("task:p/2"));
    l.no_move(ROOT, task_ordered(None), Some("task:p/5"));
    l.no_move(ROOT, task_ordered(Some("task:p/5")), Some("task:p/1"));
    l.no_move(LEAD, task_ordered(None), Some("task:p/1"));

    l.set_goal(ROOT, "task:p/4", Some("goal:b"));
    l.set_goal(ROOT, "task:p/3", None);
    assert_eq!(order(&l), ["task:p/2*", "task:p/1"]);
    let assignment = l.assign("task:p/2", WORKER);
    let done = Known::TaskState(TaskStateChanged {
        state: TaskState::Completed,
        reason: None,
    });
    l.say(WORKER, done, Some("task:p/2"), Some(&assignment));
    assert_eq!(order(&l), ["task:p/1"]);
    l.by(PERSON, closed_goal("goal:a", GoalOutcome::Dropped));
    assert!(order(&l).is_empty());
}

#[test]
fn a_state_with_no_order_reads_and_one_with_an_order_keeps_it() {
    let mut l = Log::with_four_goals();
    let bare = serde_json::to_value(&l.s).unwrap();
    assert!(bare.get("goal_order").is_none() && bare["goals"]["goal:a"].get("order").is_none());
    l.by(PERSON, ordered("goal:a", None));
    l.task(T, ROOT);
    l.set_goal(ROOT, T, Some("goal:a"));
    l.say(ROOT, task_ordered(None), Some(T), None);
    let back: State = serde_json::from_value(serde_json::to_value(&l.s).unwrap()).unwrap();
    assert_eq!(back.goal_order, l.s.goal_order);
    assert_eq!(back.goals["goal:a"].order, l.s.goals["goal:a"].order);
    assert_eq!(places(&back.goals["goal:a"].order), [T]);
}

fn closed_goal(goal: &str, outcome: GoalOutcome) -> Known {
    Known::GoalClosed(GoalClosed {
        goal: goal.into(),
        outcome,
        why: None,
    })
}

fn project_lead(lead: Option<&str>) -> Known {
    Known::ProjectLead(ProjectLead {
        project: "p".into(),
        lead: lead.map(str::to_string),
    })
}

/// #2823: a proposed goal is checked by the named project lead alone, the standing version of
/// its words, once; new words take the check away, and the person's yes does not.
#[test]
fn only_the_named_project_lead_checks_a_proposed_goal() {
    let mut l = Log::new();
    l.by(ROOT, created(G, true));
    let checked = |version| {
        Known::GoalChecked(GoalChecked {
            goal: G.into(),
            version,
            words: Some("fits the project".into()),
        })
    };
    l.refused(OTHER, checked(1), None, None);
    l.refused(OTHER, project_lead(Some(OTHER)), None, None);
    l.by(ROOT, project_lead(Some(OTHER)));
    l.refused(LEAD, checked(1), None, None);
    l.refused(OTHER, checked(2), None, None);
    let check = |g: &Goal| g.versions.last().unwrap().checked.clone();
    l.by(OTHER, checked(1));
    let first = check(l.goal()).unwrap();
    assert_eq!(first.by, OTHER);
    assert_eq!(first.words.as_deref(), Some("fits the project"));
    assert_eq!(l.goal().phase, GoalPhase::Proposed, "it opens nothing");
    l.refused(OTHER, checked(1), None, None);
    l.by(PERSON, changed(1, Some("Checks end in five minutes"), None));
    assert_eq!(check(l.goal()), None);
    l.refused(OTHER, checked(1), None, None);
    l.by(OTHER, checked(2));
    l.by(
        PERSON,
        Known::GoalAccepted(GoalAccepted {
            said: None,
            goal: G.into(),
            version: 2,
        }),
    );
    assert_eq!(l.goal().phase, GoalPhase::Open);
    assert!(check(l.goal()).is_some());
    let yes = l.goal().versions.last().unwrap().accepted_at;
    assert_eq!(yes, Some(l.at));
    let mut old = serde_json::to_value(&l.s).unwrap();
    old["goals"][G]["versions"][1]
        .as_object_mut()
        .unwrap()
        .remove("accepted_at");
    let old: State = serde_json::from_value(old).unwrap();
    assert_eq!(old.goals[G].versions[1].accepted_at, None);
    l.refused(OTHER, checked(2), None, None);
    l.by(PERSON, project_lead(None));
    assert!(l.s.project_leads.is_empty());
}

/// #2823: links of a goal and of a task, and the order of projects; all of it survives the
/// snapshot, and a snapshot without any of it loads.
#[test]
fn links_and_the_order_of_projects_are_read() {
    let mut l = Log::with_goal();
    let link = |url: &str, title: Option<&str>, removed| {
        Known::GoalLinked(GoalLinked {
            goal: G.into(),
            url: url.into(),
            title: title.map(str::to_string),
            role: LinkRole::Related,
            removed,
        })
    };
    const U1: &str = "https://example.org/1";
    const U2: &str = "http://example.org/2";
    l.by(LEAD, link(U1, Some("one"), false));
    l.by(LEAD, link(U2, None, false));
    l.by(LEAD, link(U1, None, false));
    l.by(LEAD, link(U2, None, true));
    for not_web in ["javascript:alert(1)", "", "https://", "data:text/html,x"] {
        l.refused(LEAD, link(not_web, None, false), None, None);
    }
    let one = vec![Link {
        url: U1.into(),
        title: Some("one".into()),
        role: LinkRole::Related,
    }];
    assert_eq!(l.goal().links, one);
    // The same address with another role takes it, and without one is related again.
    let sourced = |role| {
        Known::GoalLinked(GoalLinked {
            goal: G.into(),
            url: U1.into(),
            title: None,
            role,
            removed: false,
        })
    };
    l.by(LEAD, sourced(LinkRole::Source));
    assert_eq!(l.goal().links[0].role, LinkRole::Source);
    let wire = serde_json::to_value(l.goal()).unwrap();
    assert_eq!(wire["links"][0]["role"], "source");
    l.by(LEAD, sourced(LinkRole::Related));
    let wire = serde_json::to_value(l.goal()).unwrap();
    assert_eq!(wire["links"][0].get("role"), None);
    l.task(T, ROOT);
    let body = Known::TaskLinked(TaskLinked {
        url: U1.into(),
        title: Some("one".into()),
        role: LinkRole::Related,
        removed: false,
    });
    l.say(WORKER, body, Some(T), None);
    assert_eq!(l.s.tasks[T].links, one);

    let order = |project: &str, before: Option<&str>| {
        Known::ProjectOrdered(ProjectOrdered {
            said: None,
            project: project.into(),
            before: before.map(str::to_string),
        })
    };
    l.by(ROOT, order("p", None));
    l.by(PERSON, order("q", Some("p")));
    l.refused(LEAD, order("p", Some("q")), None, None);
    let placed =
        |s: &State| -> Vec<String> { s.project_order.iter().map(|p| p.id.clone()).collect() };
    assert_eq!(placed(&l.s), ["q", "p"]);
    l.by(ROOT, order("p", Some("q")));
    assert_eq!(placed(&l.s), ["q", "p"], "the person placed q");

    l.by(ROOT, project_lead(Some(LEAD)));
    let mut v = serde_json::to_value(&l.s).unwrap();
    let back: State = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(back.tasks, l.s.tasks);
    assert_eq!(back.goals, l.s.goals);
    assert_eq!(back.project_leads, l.s.project_leads);
    assert_eq!(back.project_order, l.s.project_order);
    for key in ["project_leads", "project_order"] {
        v.as_object_mut().unwrap().remove(key);
    }
    v["goals"][G].as_object_mut().unwrap().remove("links");
    v["tasks"][T].as_object_mut().unwrap().remove("links");
    let old: State = serde_json::from_value(v).unwrap();
    assert!(old.project_leads.is_empty() && old.project_order.is_empty());
    assert!(old.goals[G].links.is_empty() && old.tasks[T].links.is_empty());
}

/// #2823: a project lead handed over without the name checks under its new id, and nobody
/// checks a goal the successor answers for itself.
#[test]
fn a_successor_of_the_project_lead_checks_in_its_place() {
    const NEXT: &str = "agent:h/s/next";
    let mut l = Log::new();
    l.by(ROOT, created(G, true));
    l.by(ROOT, project_lead(Some(OTHER)));
    l.s.renamed.clear();
    l.s.successors.insert(OTHER.into(), NEXT.into());
    assert_eq!(l.s.goal_checker(l.goal()).as_deref(), Some(NEXT));
    l.by(
        NEXT,
        Known::GoalChecked(GoalChecked {
            goal: G.into(),
            version: 1,
            words: None,
        }),
    );
    let checked = l.goal().versions[0].checked.as_ref();
    assert_eq!(checked.map(|c| c.by.as_str()), Some(NEXT));
    l.by(ROOT, given(OTHER));
    assert_eq!(l.s.goal_checker(l.goal()), None);
}

/// A goal's stages (#3035).
mod course;
