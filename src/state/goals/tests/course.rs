use std::collections::BTreeSet;

use super::*;
use crate::state::goals::course::{Course, CourseEvent, Move, Round, Step};

fn at(at: Step) -> Course {
    Course::Active { at }
}

fn workflow(mode: WorkflowMode, words: Option<&str>) -> Known {
    Known::GoalWorkflow(GoalWorkflow {
        goal: G.into(),
        mode,
        words: words.map(str::to_string),
    })
}

fn question(q: u32, several: bool) -> Question {
    Question {
        q,
        title: format!("Question {q}"),
        text: "Which one?".into(),
        options: vec!["this".into(), "that".into()],
        recommended: vec!["this".into()],
        several,
        facts: None,
    }
}

fn round() -> GoalRoundAsked {
    GoalRoundAsked {
        goal: G.into(),
        round: 1,
        questions: vec![question(1, false), question(2, true)],
    }
}

fn asked() -> Known {
    Known::GoalRoundAsked(round())
}

fn picked(q: u32, options: &[&str]) -> RoundAnswer {
    RoundAnswer {
        q,
        picked: options.iter().map(|o| o.to_string()).collect(),
        words: None,
        as_recommended: false,
    }
}

fn answers(answers: Vec<RoundAnswer>, rest: bool, not_yet: Option<&str>, via: &str) -> Known {
    Known::GoalRoundAnswered(GoalRoundAnswered {
        goal: G.into(),
        answers,
        rest_as_recommended: rest,
        not_yet: not_yet.map(str::to_string),
        via: via.into(),
    })
}

fn all_recommended() -> Known {
    answers(vec![], true, None, "board")
}

fn summary() -> GoalSummedUp {
    GoalSummedUp {
        goal: G.into(),
        means: "m".into(),
        reached_when: "r".into(),
        form: "f".into(),
        not_wanted: "n".into(),
        risks: "k".into(),
    }
}

fn summed_up() -> Known {
    Known::GoalSummedUp(summary())
}

fn understood() -> Known {
    Known::GoalUnderstood(GoalUnderstood { goal: G.into() })
}

fn stage(stage: Stage, why: Option<&str>) -> Known {
    Known::GoalStage(GoalStage {
        goal: G.into(),
        stage,
        why: why.map(str::to_string),
    })
}

fn paused() -> Known {
    Known::GoalPaused(GoalPaused {
        goal: G.into(),
        why: "the bank".into(),
        ends: "its answer".into(),
        until: None,
    })
}

fn resumed() -> Known {
    Known::GoalResumed(GoalResumed {
        said: None,
        goal: G.into(),
    })
}

/// The person's goal, given to `LEAD`, in its interview.
fn placed() -> Log {
    let mut l = Log::with_goal();
    l.by(PERSON, workflow(WorkflowMode::Interview, None));
    assert_eq!(l.course(), &at(Step::Placed));
    l
}

/// Past the person's yes.
fn understood_goal() -> Log {
    let mut l = placed();
    let s = l.by(LEAD, summed_up());
    l.re(PERSON, understood(), &s);
    assert!(matches!(
        l.course(),
        Course::Active {
            at: Step::Understood { .. }
        }
    ));
    l
}

impl Log {
    fn course(&self) -> &Course {
        self.goal().course()
    }

    fn round(&self) -> &Round {
        match self.course() {
            Course::Active {
                at: Step::Interview { round: Some(r) },
            } => r,
            other => panic!("no open round: {other:?}"),
        }
    }
}

fn states() -> Vec<(&'static str, Course)> {
    let since = t0();
    let paused = |who: &str| Course::Paused {
        at: Step::Design { since },
        by: who.into(),
        by_lead: who != PERSON && who != ROOT,
        why: "w".into(),
        ends: "e".into(),
        until: None,
        since: None,
    };
    let open = Round {
        id: "r1".into(),
        number: 1,
        questions: round().questions,
        answers: Default::default(),
    };
    let summed = Step::Summary {
        id: "s1".into(),
        means: "m".into(),
        reached_when: "r".into(),
        form: "f".into(),
        not_wanted: "n".into(),
        risks: "k".into(),
    };
    vec![
        ("none", Course::None),
        ("placed", at(Step::Placed)),
        ("asking", at(Step::Interview { round: None })),
        (
            "round",
            at(Step::Interview {
                round: Some(Box::new(open)),
            }),
        ),
        ("summary", at(summed)),
        ("understood", at(Step::Understood { yes: "y".into() })),
        ("design", at(Step::Design { since })),
        ("architecture", at(Step::Architecture { since })),
        ("breakdown", at(Step::Breakdown { since })),
        ("work", at(Step::Work { since })),
        ("paused by the person", paused(PERSON)),
        ("paused by the lead", paused(LEAD)),
        ("paused by an earlier lead", paused("agent:h/s/earlier")),
        ("paused by the coordinator", paused(ROOT)),
    ]
}

/// Every state, event and writer: what is listed here is taken, everything else refused.
#[test]
fn the_course_table_lists_every_legal_move_and_no_other() {
    let (asked, summed) = (round(), summary());
    let answer = |re: &str| match answers(vec![], true, None, "board") {
        Known::GoalRoundAnswered(d) => (re.to_string(), d),
        _ => unreachable!(),
    };
    let (to_round, to_old) = (answer("r1"), answer("r0"));
    let not_yet = match answers(vec![], false, Some("not that"), "board") {
        Known::GoalRoundAnswered(d) => d,
        _ => unreachable!(),
    };
    let workflow = |mode, quoted, hub| CourseEvent::Workflow { mode, quoted, hub };
    let to = |to| CourseEvent::Stage { to, why: None };
    let why = |to| CourseEvent::Stage { to, why: Some("w") };
    let answered =
        |a: &'static (String, GoalRoundAnswered)| CourseEvent::Answer { re: &a.0, d: &a.1 };
    let (to_round, to_old): (&'static _, &'static _) =
        (Box::leak(Box::new(to_round)), Box::leak(Box::new(to_old)));
    let events = [
        ("interview", workflow(WorkflowMode::Interview, false, false)),
        (
            "interview by the hub",
            workflow(WorkflowMode::Interview, false, true),
        ),
        ("skip", workflow(WorkflowMode::None, false, false)),
        ("skip quoted", workflow(WorkflowMode::None, true, false)),
        ("ask", CourseEvent::Ask(&asked)),
        ("answer", answered(to_round)),
        ("old answer", answered(to_old)),
        (
            "not yet",
            CourseEvent::Answer {
                re: "s1",
                d: &not_yet,
            },
        ),
        ("sum up", CourseEvent::SumUp(&summed)),
        ("yes", CourseEvent::Yes { re: "s1" }),
        ("old yes", CourseEvent::Yes { re: "s0" }),
        ("design", to(Stage::Design)),
        ("design with why", why(Stage::Design)),
        ("work", to(Stage::Work)),
        (
            "pause",
            CourseEvent::Pause {
                why: "w",
                ends: "e",
                until: None,
            },
        ),
        ("resume", CourseEvent::Resume),
    ];
    let writers = [
        ("person", PERSON, (true, false, false)),
        ("root", ROOT, (false, true, false)),
        ("lead", LEAD, (false, false, true)),
        ("other", OTHER, (false, false, false)),
    ];
    let mut taken = BTreeSet::new();
    for (state, course) in states() {
        for (event, e) in events {
            for (writer, actor, (person, root, lead)) in writers {
                let by = By {
                    person,
                    root,
                    lead,
                    any_lead: lead,
                };
                // The hub is nobody of these: it writes with no role at all.
                let by = if event == "interview by the hub" {
                    By::default()
                } else {
                    by
                };
                let m = Move {
                    by,
                    actor,
                    id: "e",
                    at: t0(),
                };
                if course.next(e, m).is_ok() {
                    taken.insert(format!("{state} | {event} | {writer}"));
                }
            }
        }
    }
    let mut legal = BTreeSet::new();
    let mut add = |states: &str, events: &str, writers: &str| {
        for s in states.split(", ") {
            for e in events.split(", ") {
                for w in writers.split(", ") {
                    legal.insert(format!("{s} | {e} | {w}"));
                }
            }
        }
    };
    const PAUSABLE: &str =
        "placed, asking, round, summary, understood, design, architecture, breakdown, work";
    add("none", "interview", "person");
    add("none", "interview by the hub", "person, root, lead, other");
    add(
        "understood, design, architecture, breakdown, work",
        "interview",
        "person",
    );
    add(
        "placed, asking, round, summary",
        "skip quoted",
        "person, root",
    );
    add("placed, asking, round, summary", "skip", "person");
    add("placed, asking", "ask, sum up", "lead");
    add("round", "answer", "person");
    add("summary", "not yet, yes", "person");
    add("understood", "design, design with why, work", "lead");
    add("design", "work", "lead");
    // Back says why.
    add("architecture, breakdown, work", "design with why", "lead");
    add("architecture, breakdown", "work", "lead");
    add(PAUSABLE, "pause", "person, root, lead");
    add("paused by the person", "resume", "person");
    add("paused by the lead", "resume", "person, lead");
    add("paused by an earlier lead", "resume", "person, lead");
    add("paused by the coordinator", "resume", "person, root");
    assert_eq!(
        taken.difference(&legal).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "taken and not listed"
    );
    assert_eq!(
        legal.difference(&taken).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "listed and refused"
    );
}

#[test]
fn a_round_closes_when_every_question_has_an_answer() {
    let mut l = placed();
    let r = l.by(LEAD, asked());
    l.re(
        PERSON,
        answers(vec![picked(1, &["that"])], false, None, "phone"),
        &r,
    );
    assert_eq!(l.round().answers[0].answer.picked, ["that"]);
    // A later one replaces it until the round is closed.
    l.re(
        PERSON,
        answers(vec![picked(1, &["this"])], false, None, "board"),
        &r,
    );
    assert_eq!(l.round().answers[0].answer.picked, ["this"]);
    // The lead writes only what was said in its pane.
    let own = RoundAnswer {
        q: 1,
        picked: vec![],
        words: Some("neither".into()),
        as_recommended: false,
    };
    l.refused(
        LEAD,
        answers(vec![own.clone()], false, None, "board"),
        None,
        Some(&r),
    );
    l.re(LEAD, answers(vec![own], false, None, "pane"), &r);
    assert_eq!(l.round().answers[0].via, "pane");
    for bad in [
        vec![picked(3, &["this"])],
        vec![picked(1, &["this", "that"])],
        vec![picked(2, &["other"])],
        vec![picked(2, &[])],
        vec![],
    ] {
        l.refused(PERSON, answers(bad, false, None, "board"), None, Some(&r));
    }
    // "All as recommended" leaves what has an answer.
    l.re(PERSON, all_recommended(), &r);
    assert_eq!(l.course(), &at(Step::Interview { round: None }));
    // The next round is another: a late answer to the first changes nothing.
    l.by(LEAD, asked());
    l.refused(PERSON, all_recommended(), None, Some(&r));
}

#[test]
fn what_is_no_round_is_not_asked() {
    let mut l = placed();
    let with = |change: &dyn Fn(&mut GoalRoundAsked)| {
        let mut r = round();
        change(&mut r);
        Known::GoalRoundAsked(r)
    };
    for bad in [
        with(&|r| r.questions.clear()),
        with(&|r| r.questions[1].q = 3),
        with(&|r| r.questions[0].recommended.clear()),
        with(&|r| r.questions[0].recommended = vec!["this".into(), "that".into()]),
        with(&|r| r.questions[0].recommended = vec!["a third".into()]),
        with(&|r| r.questions[0].title = " ".into()),
        with(&|r| r.questions[0].text = "x".repeat(1001)),
        with(&|r| r.questions = (1..=13).map(|q| question(q, false)).collect()),
    ] {
        l.refused(LEAD, bad, None, None);
    }
}

#[test]
fn a_no_to_the_summary_goes_back_to_the_questions() {
    let mut l = placed();
    let s = l.by(LEAD, summed_up());
    l.refused(
        PERSON,
        answers(vec![], false, Some(" "), "board"),
        None,
        Some(&s),
    );
    l.re(
        PERSON,
        answers(vec![], false, Some("not that"), "board"),
        &s,
    );
    assert_eq!(l.course(), &at(Step::Interview { round: None }));
    l.refused(PERSON, understood(), None, Some(&s));
}

#[test]
fn a_move_needs_an_open_goal_and_an_end_keeps_the_stage() {
    let mut l = Log::new();
    l.by(ROOT, created(G, true));
    l.refused(PERSON, workflow(WorkflowMode::Interview, None), None, None);

    let mut l = placed();
    l.by(LEAD, asked());
    l.by(LEAD, paused());
    assert!(l.s.goal_locked(G).is_some());
    let end = l.by(PERSON, closed(GoalOutcome::Dropped));
    assert_eq!(l.course(), &at(Step::Interview { round: None }));
    assert_eq!(l.s.goal_locked(G), None);
    l.refused(LEAD, summed_up(), None, None);
    l.re(PERSON, reopened(), &end);
    assert!(l.s.goal_locked(G).is_some());
}

#[test]
fn a_start_without_questions_is_kept_by_its_text_and_only_from_the_person() {
    let mut l = Log::new();
    let press = |start: &str| {
        Known::GoalNoQuestions(GoalNoQuestions {
            start: start.into(),
        })
    };
    l.by(ROOT, press("a"));
    assert!(l.s.no_questions.is_empty());
    for n in 0..201 {
        l.by(PERSON, press(&format!("t{n:03}")));
    }
    assert_eq!(l.s.no_questions.len(), 200);
    assert!(!l.s.no_questions.contains("t000"));
}

/// A log with none of the new events: no goal has a stage, the state says nothing of stages, and
/// nothing is refused. A snapshot written before them reads the same.
#[test]
fn a_log_without_the_new_events_folds_as_before() {
    let mut l = Log::with_goal();
    l.task(T, LEAD);
    l.assign(T, WORKER);
    l.set_goal(LEAD, T, Some(G));
    assert_eq!(l.course(), &Course::None);
    assert_eq!(l.s.goal_locked(G), None);
    let written = serde_json::to_string(&l.s).unwrap();
    for key in ["course", "no_questions"] {
        assert!(!written.contains(&format!("\"{key}\"")), "{key}");
    }
    let read: State = serde_json::from_str(&written).unwrap();
    assert_eq!(read.goals, l.s.goals);
    let start = Known::SpawnRequested(Box::new(spawn(None)));
    for (actor, body, task) in [
        (LEAD, start, None),
        (ROOT, set(Some(G)), Some(T)),
        (ROOT, to(OTHER), Some(T)),
    ] {
        let e = l.event(actor, body, task, None);
        assert_eq!(l.s.refuses_locked(&e), None, "{e:?}");
    }
    assert!(!l.s.leads_staged_goal(LEAD));
}

fn spawn(replaces: Option<&str>) -> SpawnRequested {
    serde_json::from_value(serde_json::json!({
        "name": "w-2", "agent": "agent:h/s/w-2", "host": "h", "session": "s", "repo": "o/r",
        "branch": "b", "profile": "claude", "brief": "do it", "replaces": replaces, "why": "w",
    }))
    .unwrap()
}

fn set(goal: Option<&str>) -> Known {
    Known::TaskGoalSet(TaskGoalSet {
        goal: goal.map(str::to_string),
    })
}

fn to(agent: &str) -> Known {
    Known::TaskAssigned(TaskAssigned {
        agent: agent.into(),
        lead: None,
        expect: None,
    })
}

/// Each door, shut before the yes and while paused, and open after.
#[test]
fn a_goal_that_waits_for_the_persons_yes_takes_no_new_work() {
    let mut l = placed();
    // The lead's own one task goes on the goal; it is assigned first, as `task add` does.
    let own = "task:p/own";
    l.task(own, ROOT);
    l.assign(own, LEAD);
    let e = l.event(ROOT, set(Some(G)), Some(own), None);
    assert_eq!(l.s.refuses_locked(&e), None);
    l.apply(&e);

    let other = "task:p/other";
    l.task(other, ROOT);
    l.assign(other, WORKER);
    let second = "task:p/second";
    l.task(second, ROOT);
    l.assign(second, LEAD);
    let queued = "task:p/queued";
    l.task(queued, ROOT);
    let refused = |l: &mut Log, actor: &str, body: Known, task: Option<&str>| {
        let e = l.event(actor, body, task, None);
        l.s.refuses_locked(&e)
    };
    for task in [other, second, queued] {
        for actor in [LEAD, ROOT, PERSON] {
            assert!(
                refused(&mut l, actor, set(Some(G)), Some(task)).is_some(),
                "{actor} {task}"
            );
        }
        // Taking a task off a goal and moving it elsewhere are not new work.
        assert_eq!(refused(&mut l, ROOT, set(None), Some(task)), None);
    }
    let why = refused(&mut l, ROOT, to(WORKER), Some(own)).unwrap();
    assert!(why.contains("stage: waits for its lead"), "{why}");
    assert_eq!(refused(&mut l, ROOT, to(LEAD), Some(own)), None);

    let start = |replaces| Known::SpawnRequested(Box::new(spawn(replaces)));
    // The lead has another task, not on the goal: it may start somebody for that.
    assert_eq!(refused(&mut l, LEAD, start(None), None), None);
    let done = Known::TaskState(TaskStateChanged {
        state: TaskState::Completed,
        reason: None,
    });
    let re = l.s.tasks[second].attempt().map(str::to_string);
    l.say(ROOT, done, Some(second), re.as_deref());
    assert!(refused(&mut l, LEAD, start(None), None).is_some());
    assert_eq!(refused(&mut l, LEAD, start(Some(LEAD)), None), None);
    for actor in [ROOT, "host:h", "hub:h"] {
        assert_eq!(refused(&mut l, actor, start(None), None), None, "{actor}");
    }
    assert_eq!(refused(&mut l, "host:h", to(WORKER), Some(own)), None);
    assert!(l.s.leads_staged_goal(LEAD) && !l.s.leads_staged_goal(OTHER));

    let s = l.by(LEAD, summed_up());
    assert!(refused(&mut l, ROOT, to(WORKER), Some(own)).is_some());
    l.re(PERSON, understood(), &s);
    assert_eq!(l.s.goal_locked(G), None);
    assert_eq!(refused(&mut l, ROOT, to(WORKER), Some(own)), None);
    assert_eq!(refused(&mut l, LEAD, start(None), None), None);
    l.by(PERSON, paused());
    let why = refused(&mut l, ROOT, set(Some(G)), Some(other)).unwrap();
    assert!(why.contains("is paused by human:board: the bank"), "{why}");
}

/// Before a lead is named, the agent about to be it takes the goal's one task.
#[test]
fn the_agent_about_to_lead_takes_the_goals_one_task() {
    let mut l = Log::new();
    l.by(PERSON, created(G, false));
    l.by(PERSON, workflow(WorkflowMode::Interview, None));
    l.task(T, ROOT);
    l.assign(T, OTHER);
    let e = l.event(ROOT, set(Some(G)), Some(T), None);
    assert_eq!(l.s.refuses_locked(&e), None);
    l.apply(&e);
    for (agent, may) in [(OTHER, true), (LEAD, true), (WORKER, false)] {
        let e = l.event(ROOT, to(agent), Some(T), None);
        assert_eq!(l.s.refuses_locked(&e).is_none(), may, "{agent}");
    }
}

#[test]
fn a_stage_moves_and_the_goal_moves_with_it() {
    let mut l = understood_goal();
    let before = l.goal().moved;
    l.by(LEAD, stage(Stage::Architecture, None));
    assert!(matches!(
        l.course(),
        Course::Active {
            at: Step::Architecture { .. }
        }
    ));
    assert!(l.goal().moved > before);
    l.refused(LEAD, stage(Stage::Design, None), None, None);
    l.by(LEAD, stage(Stage::Design, Some("the form changed")));
    assert!(matches!(
        l.course(),
        Course::Active {
            at: Step::Design { .. }
        }
    ));
    l.by(PERSON, resumed());
    assert!(matches!(
        l.course(),
        Course::Active {
            at: Step::Design { .. }
        }
    ));
}

/// Every stage, and a round with answers, is written and read back inside a whole state.
#[test]
fn every_stage_reads_back() {
    let mut l = placed();
    let r = l.by(LEAD, asked());
    l.re(
        PERSON,
        answers(vec![picked(2, &["this", "that"])], false, None, "board"),
        &r,
    );
    let mut all = states();
    all.push(("one answer", l.course().clone()));
    let mut two = l.round().clone();
    two.answers.push(two.answers[0].clone());
    two.answers[0].answer.q = 1;
    all.push((
        "two answers",
        at(Step::Interview {
            round: Some(Box::new(two)),
        }),
    ));
    for (name, course) in all {
        let mut s = l.s.clone();
        s.goals.get_mut(G).unwrap().course = course;
        let text = serde_json::to_string(&s).unwrap();
        let read: State = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(read.goals, s.goals, "{name}");
        let value = serde_json::to_value(&s).unwrap();
        let read: State = serde_json::from_value(value).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(read.goals, s.goals, "{name}");
    }
}

#[test]
fn a_paused_goal_says_so_and_a_long_start_is_not_kept() {
    let mut l = placed();
    let s = l.by(LEAD, summed_up());
    l.by(PERSON, paused());
    let e = l.event(PERSON, understood(), None, Some(&s));
    let why = l.s.refuses_course(&e).unwrap().unwrap_err();
    assert!(why.contains("is paused; resume it first"), "{why}");
    l.by(
        PERSON,
        Known::GoalNoQuestions(GoalNoQuestions {
            start: "x".repeat(MAX_GOAL_NAME + 1),
        }),
    );
    assert!(l.s.no_questions.is_empty());
}

/// Both ways of renaming take a stage along: the swap of the whole state, which reads it back,
/// and the hand moves of an adoption.
#[test]
fn a_rename_keeps_the_answers_and_who_paused() {
    let mut l = placed();
    let health = serde_json::json!({
        "host": "h", "disk_free": 0, "disk_total": 0, "agents": 0, "renames": true,
    });
    let health = Known::HostHealth(serde_json::from_value(health).unwrap());
    l.by("host:h", health);
    let r = l.by(LEAD, asked());
    l.re(
        LEAD,
        answers(vec![picked(1, &["this"])], false, None, "pane"),
        &r,
    );
    l.by(LEAD, paused());
    let mut old = LEAD.to_string();
    for (new, rule) in [
        ("agent:h/s/renamed", "rename"),
        ("agent:h/s/adopted", "adopt"),
    ] {
        let body = Known::AgentRenamed(AgentRenamed {
            agent: new.into(),
            pane: "w1".into(),
            from: Some(old.clone()),
            rule: rule.into(),
            prev: None,
        });
        l.by(if rule == "rename" { LEAD } else { "host:h" }, body);
        let Course::Paused { at, by, .. } = l.course() else {
            panic!("{rule}: {:?}", l.course());
        };
        assert_eq!(by, new, "{rule}");
        let Step::Interview { round: Some(round) } = at else {
            panic!("{rule}: {at:?}");
        };
        assert_eq!(round.answers[0].by, new, "{rule}");
        old = new.to_string();
    }
    l.by(&old, resumed());
    assert!(matches!(l.course(), Course::Active { .. }));
}

#[test]
fn a_new_lead_resumes_what_the_old_one_paused() {
    let mut l = placed();
    l.by(LEAD, paused());
    l.by(PERSON, given(OTHER));
    l.refused(WORKER, resumed(), None, None);
    l.by(OTHER, resumed());
    assert!(matches!(l.course(), Course::Active { .. }));
}

/// A queued spawn's 2 hours do not run while its goal is paused, and count anew from the resume.
#[test]
fn a_queued_spawn_waits_through_a_pause() {
    let mut l = understood_goal();
    let since = l.at;
    let named: Vec<String> = vec!["o/r".into(), "--goal".into(), "fast-checks".into()];
    let own: Vec<String> = vec!["o/r".into()];
    for args in [&named, &own] {
        assert_eq!(l.s.queue_clock(LEAD, args, since), Some(since));
    }
    l.by(PERSON, paused());
    for args in [&named, &own] {
        assert_eq!(l.s.queue_clock(LEAD, args, since), None);
    }
    // Another's spawn, of no goal, is not held.
    assert_eq!(l.s.queue_clock(OTHER, &own, since), Some(since));
    l.by(PERSON, resumed());
    let from = l.at;
    for args in [&named, &own] {
        assert_eq!(l.s.queue_clock(LEAD, args, since), Some(from));
    }
}

/// What the hub writes of its own: a new open goal begins with its interview, unless its Start
/// new text was pressed "Start without questions"; a round is a wait on the person while open.
#[test]
fn the_hub_follows_a_new_goal_and_a_round() {
    let mut l = Log::new();
    let follows = |l: &mut Log, actor: &str, body: Known, re: Option<&str>| {
        let e = l.event(actor, body, None, re);
        let follows = l.s.stage_follows(&e);
        l.apply(&e);
        follows
            .into_iter()
            .map(|f| {
                l.apply(&f);
                serde_json::to_value(&f).unwrap()["type"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect::<Vec<_>>()
    };
    l.by(
        PERSON,
        Known::GoalNoQuestions(GoalNoQuestions { start: "x".into() }),
    );
    let none: Vec<String> = Vec::new();
    assert_eq!(
        follows(&mut l, PERSON, created("goal:b", false), Some("x")),
        none
    );
    assert_eq!(follows(&mut l, ROOT, created("goal:c", true), None), none);
    assert_eq!(
        follows(&mut l, PERSON, created(G, false), None),
        ["goal.workflow"]
    );
    l.by(PERSON, given(LEAD));
    assert_eq!(follows(&mut l, LEAD, asked(), None), ["goal.wait_added"]);
    let r = l.round().id.clone();
    let one = answers(vec![picked(1, &["this"])], false, None, "board");
    assert_eq!(follows(&mut l, PERSON, one, Some(&r)), none);
    assert_eq!(
        follows(&mut l, PERSON, all_recommended(), Some(&r)),
        ["goal.wait_ended"]
    );
    assert!(l.goal().waits.is_empty());
}

/// A pause of another goal of a lead with other work holds no queued spawn of it: it may run
/// out.
#[test]
fn a_pause_of_another_goal_does_not_stop_a_queued_spawns_clock() {
    let mut l = understood_goal();
    let since = l.at;
    let own: Vec<String> = vec!["o/r".into()];
    l.by(ROOT, created("goal:b", false));
    let task = "task:p/b";
    l.task(task, ROOT);
    l.assign(task, LEAD);
    l.set_goal(ROOT, task, Some("goal:b"));
    l.by(PERSON, paused());
    assert_eq!(l.s.refuses_start_by(LEAD), None);
    assert_eq!(l.s.queue_clock(LEAD, &own, since), Some(since));
}

/// A goal asked to be closed shows nothing to answer, so no wait calls for an answer; "Not yet"
/// brings it back.
#[test]
fn the_wait_of_a_round_stands_only_while_the_goal_is_open() {
    let mut l = placed();
    let follow = |l: &mut Log, actor: &str, body: Known, re: Option<&str>| {
        let e = l.event(actor, body, None, re);
        let follows = l.s.stage_follows(&e);
        l.apply(&e);
        follows.iter().for_each(|f| l.apply(f));
        e.id
    };
    let waits = |l: &Log| {
        let waits = l.goal().waits.values();
        waits.map(|w| w.what.clone()).collect::<Vec<_>>()
    };
    follow(&mut l, LEAD, asked(), None);
    assert_eq!(waits(&l), ["Questions on the board: round 1"]);
    let version = l.goal().words.version;
    follow(&mut l, LEAD, confirmed(version), None);
    let closing = follow(&mut l, LEAD, close_proposed(version), None);
    assert!(matches!(l.goal().phase, GoalPhase::Closing(_)));
    assert!(waits(&l).is_empty(), "{:?}", waits(&l));
    follow(&mut l, PERSON, returned(), Some(&closing));
    assert_eq!(waits(&l), ["Questions on the board: round 1"]);
}

/// One log, written with the switch on: a paused goal whose lead waits for the yes.
fn written_with_the_switch_on(off: bool) -> Log {
    let mut l = Log::with_goal();
    l.s.stages_off = off;
    l.by(PERSON, workflow(WorkflowMode::Interview, None));
    l.by(LEAD, summed_up());
    let wait = Known::GoalWaitAdded(crate::event::GoalWaitAdded {
        goal: G.into(),
        what: "The summary on the board waits for your yes".into(),
        on: "operator".into(),
        pr: None,
        since: None,
    });
    l.by(LEAD, wait);
    l.by(PERSON, paused());
    l
}

/// The build one goes back to reads such a log and holds nobody; going forward again, the stages
/// stand as they were.
#[test]
fn with_the_switch_off_a_goals_stages_hold_nobody() {
    let task = "task:p/1";
    for off in [true, false] {
        let mut l = written_with_the_switch_on(off);
        let since = l.at;
        l.task(task, ROOT);
        let e = l.event(ROOT, set(Some(G)), Some(task), None);
        assert_eq!(l.s.refuses_locked(&e).is_none(), off);
        assert_eq!(l.s.goal_locked(G).is_none(), off);
        assert_eq!(l.s.refuses_start_by(LEAD).is_none(), off);
        assert_eq!(l.s.leads_staged_goal(LEAD), !off);
        let named: Vec<String> = vec!["o/r".into(), "--goal".into(), "fast-checks".into()];
        assert_eq!(l.s.queue_clock(LEAD, &named, since).is_some(), off);
        assert_eq!(l.goal().waits.is_empty(), off);
        // A pause ends the stage's wait; the rows read what is left.
        let ids: Vec<String> = l.goal().waits.keys().cloned().collect();
        for id in ids {
            let ended = Known::GoalWaitEnded(crate::event::GoalWaitEnded {});
            l.re(LEAD, ended, &id);
        }
        let stands = crate::goal_stands::goal_stands(&l.s, G, since).map(|s| format!("{s:?}"));
        assert_eq!(stands.is_some_and(|s| s.contains("Paused")), !off);
        // What the goal holds is kept either way.
        assert!(matches!(l.course(), Course::Paused { .. }));
    }
}

/// With the switch off a resume and the person's yes are taken as ever; nothing else of a stage.
#[test]
fn with_the_switch_off_only_what_ends_a_hold_is_written() {
    let mut l = written_with_the_switch_on(true);
    let summary = match l.course() {
        Course::Paused {
            at: Step::Summary { id, .. },
            ..
        } => id.clone(),
        other => panic!("{other:?}"),
    };
    let e = l.event(PERSON, resumed(), None, None);
    assert_eq!(l.s.refuses_stages(&e), None);
    l.apply(&e);
    let e = l.event(PERSON, understood(), None, Some(&summary));
    assert_eq!(l.s.refuses_stages(&e), None);
    l.apply(&e);
    // With the switch on again the same log has no wait left for that summary.
    let mut on = written_with_the_switch_on(false);
    let id = match on.course() {
        Course::Paused {
            at: Step::Summary { id, .. },
            ..
        } => id.clone(),
        other => panic!("{other:?}"),
    };
    on.by(PERSON, resumed());
    assert_eq!(on.goal().waits.len(), 1);
    on.re(PERSON, understood(), &id);
    assert!(on.goal().waits.is_empty());
    for body in [paused(), workflow(WorkflowMode::Interview, None), asked()] {
        let e = l.event(PERSON, body, None, None);
        let why = l.s.refuses_stages(&e).unwrap();
        assert!(why.contains("does not write"), "{why}");
    }
}

/// A goal paused at its summary and resumed with the switch off comes forward with no wait, as the
/// hub writes none while off; one pause and resume with the switch on brings it back.
#[test]
fn a_pause_and_resume_with_the_switch_on_brings_a_stages_wait_back() {
    let mut l = placed();
    let followed = |l: &mut Log, actor: &str, body: Known| {
        let e = l.event(actor, body, None, None);
        let follows = l.s.stage_follows(&e);
        l.apply(&e);
        follows.iter().for_each(|f| l.apply(f));
    };
    followed(&mut l, LEAD, summed_up());
    assert_eq!(l.goal().waits.len(), 1);
    followed(&mut l, PERSON, paused());
    assert!(l.goal().waits.is_empty());
    // With the switch off the resume is written with nothing beside it.
    l.by(PERSON, resumed());
    assert!(l.goal().waits.is_empty());
    followed(&mut l, PERSON, paused());
    followed(&mut l, PERSON, resumed());
    assert_eq!(l.goal().waits.len(), 1);
}
