//! Where a goal stands, in one word and its reason: the first that fits of who has to act now
//! (#2576). Worked out from the state, never stored. The goals page asks here and `idle_work`
//! says why an agent rests, so the page and the agent list cannot say two things of one agent.

// The goals page asks it once its words are decided (#2918).
#![allow(dead_code)]

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

use crate::idle_work::{Rest, Why as RestWhy, rest};
use crate::state::{Asked, GoalPhase, OPERATOR, State, Task, TaskRow};

/// What of a goal waits for the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Question,
    Close,
    Change,
    Wait,
}

/// The first that fits, in this order.
#[derive(Debug, Clone, PartialEq)]
pub enum Why {
    /// Something waits for the operator, also when other work goes on. `n` in all, the same count
    /// as `goal_waits_for_operator`; `what` and `id` are of the oldest.
    Operator { what: What, id: String, n: usize },
    /// Agents work that hold an open task of it which nothing blocks.
    Moves { agents: usize },
    /// It waits on somebody outside, in the words of its oldest `goal.wait_added`.
    Outside { wait: String, n: usize },
    /// Who holds a task of it rests with a reason; of several, who has rested longest.
    Agent {
        agent: String,
        task: String,
        rest: RestWhy,
    },
    /// A task of it is blocked, or failed.
    Blocked { task: String },
    /// Open work that no agent does. `last`: who holds it and has ended or could take more.
    Nobody { task: String, last: Option<String> },
    /// It has no open task.
    NoTask,
}

/// A goal in the line over the list: every open goal is in exactly one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    Moves,
    Operator,
    Stuck,
}

impl Why {
    pub fn line(&self) -> Line {
        match self {
            Why::Moves { .. } => Line::Moves,
            Why::Operator { .. } => Line::Operator,
            _ => Line::Stuck,
        }
    }
}

/// Where one task stands: the first that fits, in this order. `goal_stands` is worked out from
/// these, so a goal's bar and its line cannot say two things.
#[derive(Debug, Clone, PartialEq)]
pub enum TaskWhy {
    Done,
    /// A question about it waits for the operator: the oldest.
    Operator {
        ask: String,
    },
    /// Blocked or failed, also when its holder works on something else.
    Blocked,
    /// Its holder works, since then.
    Works {
        agent: String,
        since: DateTime<Utc>,
    },
    /// Its holder rests with a reason. `RestWhy::OwesTask`: the state knows none.
    Agent {
        agent: String,
        rest: Rest,
    },
    /// No agent does it. `last`: who holds it and has ended or could take more.
    Nobody {
        last: Option<String>,
        since: DateTime<Utc>,
    },
}

/// The part of a goal's bar a task is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bar {
    Done,
    /// An agent has it, also one that waits for a review.
    Agent,
    Operator,
    Held,
    NotBegun,
}

impl TaskWhy {
    pub fn bar(&self) -> Bar {
        match self {
            TaskWhy::Done => Bar::Done,
            TaskWhy::Operator { .. } => Bar::Operator,
            TaskWhy::Blocked => Bar::Held,
            TaskWhy::Agent { rest, .. } if matches!(rest.why, RestWhy::Held(_)) => Bar::Held,
            TaskWhy::Works { .. } | TaskWhy::Agent { .. } => Bar::Agent,
            TaskWhy::Nobody { .. } => Bar::NotBegun,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stands {
    pub why: Why,
    /// `None`: nothing says since when.
    pub since: Option<DateTime<Utc>>,
}

/// `None`: the goal has ended, is only proposed, or is not known.
pub fn goal_stands(s: &State, goal: &str, now: DateTime<Utc>) -> Option<Stands> {
    let g = s.goals.get(goal)?;
    if !matches!(g.phase(), GoalPhase::Open | GoalPhase::Closing(_)) {
        return None;
    }
    let say = |why, since| Some(Stands { why, since });

    let asks = for_operator(s, goal);
    let n = asks.len();
    if let Some((since, what, id)) = asks.into_iter().min_by_key(|(since, ..)| *since) {
        return say(Why::Operator { what, id, n }, Some(since));
    }

    let tasks: Vec<(&str, &Task, TaskWhy)> = (s.tasks.iter())
        .filter(|(_, t)| s.goal_of(t) == Some(goal))
        .filter_map(|(id, t)| Some((id.as_str(), t, task_stands(s, id, now)?)))
        .collect();
    let works: BTreeMap<_, _> = (tasks.iter())
        .filter_map(|(.., w)| match w {
            TaskWhy::Works { agent, since } => Some((agent, *since)),
            _ => None,
        })
        .collect();
    if let Some(since) = works.values().min() {
        let agents = works.len();
        return say(Why::Moves { agents }, Some(*since));
    }

    let outside = g.waits.values().filter(|w| w.on != OPERATOR);
    let n = outside.clone().count();
    if let Some(w) = outside.min_by_key(|w| w.since) {
        let wait = w.what.clone();
        return say(Why::Outside { wait, n }, Some(w.since));
    }

    let kept = tasks.iter().filter_map(|(id, _, w)| match w {
        TaskWhy::Agent { agent, rest } => Some((*id, agent, rest)),
        _ => None,
    });
    // One with no time comes after those that have one.
    if let Some((task, agent, r)) = kept.min_by_key(|(.., r)| (r.since.is_none(), r.since)) {
        let why = Why::Agent {
            agent: agent.clone(),
            task: task.to_string(),
            rest: r.why.clone(),
        };
        return say(why, r.since);
    }

    let blocked = tasks.iter().filter(|(.., w)| *w == TaskWhy::Blocked);
    if let Some((id, ..)) = blocked.min_by_key(|(_, t, _)| t.since) {
        let since = s.holding(id).map(|(_, b)| b.since).min();
        let task = id.to_string();
        return say(Why::Blocked { task }, since);
    }
    // A task that had an agent before one that never had.
    let nobody = tasks.iter().filter_map(|(id, t, w)| match w {
        TaskWhy::Nobody { last, since } => Some((last.is_none(), t.since, *id, last, *since)),
        _ => None,
    });
    if let Some((_, _, id, last, since)) = nobody.min_by_key(|(never, at, ..)| (*never, *at)) {
        let (task, last) = (id.to_string(), last.clone());
        return say(Why::Nobody { task, last }, Some(since));
    }
    say(Why::NoTask, None)
}

/// Where the task `id` stands: the first that fits, in the order of `TaskWhy`. `None`: it is
/// cancelled, so no bar counts it, or not known.
pub fn task_stands(s: &State, id: &str, now: DateTime<Utc>) -> Option<TaskWhy> {
    let t = s.tasks.get(id)?;
    let row = s.task_row(id, t)?;
    if row == TaskRow::Done {
        return Some(TaskWhy::Done);
    }
    let asks = (s.asks.iter()).filter_map(|(ask, a)| Some((ask, s.operators_open(a)?)));
    let mine = asks.filter(|(_, a)| a.task.as_deref() == Some(id));
    if let Some((ask, _)) = mine.min_by_key(|(_, a)| a.since) {
        return Some(TaskWhy::Operator { ask: ask.clone() });
    }
    let owner = t.owner().map(|o| s.running_now(o));
    let rests = owner.as_ref().and_then(|o| rest(s, o, now));
    if row == TaskRow::Blocked {
        // Its holder's own words for what holds it, where there are some.
        return Some(match (owner, rests) {
            (Some(agent), Some(rest)) if matches!(rest.why, RestWhy::Held(_)) => {
                TaskWhy::Agent { agent, rest }
            }
            _ => TaskWhy::Blocked,
        });
    }
    let since = rests.as_ref().and_then(|r| r.since).unwrap_or(t.since);
    Some(match (owner, rests) {
        // Who has ended or could take more does nothing for it.
        (Some(agent), Some(rest)) if !rest.why.unexplained() && rest.why != RestWhy::Ended => {
            TaskWhy::Agent { agent, rest }
        }
        (Some(agent), None) if s.agents.contains_key(&agent) => {
            let since = s.agents[&agent].since;
            TaskWhy::Works { agent, since }
        }
        (last, _) => TaskWhy::Nobody { last, since },
    })
}

/// What of `goal` waits for the operator: since when, what, and its id.
fn for_operator(s: &State, goal: &str) -> Vec<(DateTime<Utc>, What, String)> {
    let mut out = Vec::new();
    for (id, a) in &s.asks {
        let Some(ask) = s.operators_open(a) else {
            continue;
        };
        let task = ask.task.as_ref().and_then(|t| s.tasks.get(t));
        if task.and_then(|t| s.goal_of(t)) == Some(goal) {
            out.push((ask.since, What::Question, id.clone()));
        }
    }
    let Some(g) = s.goals.get(goal) else {
        return out;
    };
    if let GoalPhase::Closing(c) = g.phase() {
        out.push((c.at, What::Close, c.id.clone()));
    }
    if let Asked::Waiting(p) = g.asked() {
        out.push((State::ulid_ts(&p.id), What::Change, p.id.clone()));
    }
    let waits = g.waits.iter().filter(|(_, w)| w.on == OPERATOR);
    out.extend(waits.map(|(id, w)| (w.since, What::Wait, id.clone())));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};
    use serde_json::{Value, json};

    const G: &str = "goal:ship";
    const LEAD: &str = "agent:h/s/lead";
    const A: &str = "agent:h/s/a";
    const B: &str = "agent:h/s/b";

    fn at(min: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap() + Duration::minutes(min)
    }

    fn put(s: &mut State, min: i64, by: &str, kind: &str, task: Option<&str>, data: Value) {
        let actor = by.split(':').next().unwrap();
        let mut e = json!({"id": crate::event::new_id(), "v": 1, "ts": at(min),
            "actor": {"kind": actor, "id": by}, "project": "r", "type": kind, "data": data});
        if let Some(task) = task {
            e["task"] = json!(task);
        }
        s.apply(&serde_json::from_value(e).unwrap());
    }

    fn up(s: &mut State, agent: &str, state: &str, min: i64) {
        let up = json!({"agent": agent, "host": "h", "kind": "claude", "state": "working"});
        put(s, 0, "host:h", "agent.up", None, up);
        let data = json!({"agent": agent, "state": state});
        put(s, min, "host:h", "agent.state", None, data);
    }

    /// An open goal, with `more` of its fields.
    fn goal(s: &mut State, more: Value) {
        let mut g = json!({"project": "r", "made": at(0), "moved": at(0),
            "phase": {"state": "open"}, "answers": {"state": "unconfirmed", "lead": LEAD},
            "words": {"version": 1, "text": "ship it", "by": LEAD, "at": at(0)}});
        for (k, v) in more.as_object().unwrap() {
            g[k] = v.clone();
        }
        s.goals.insert(G.into(), serde_json::from_value(g).unwrap());
    }

    /// `task:r/<n>` of the goal, made at minute `n`, held by `owner`.
    fn task(s: &mut State, n: i64, owner: Option<&str>) -> String {
        let id = format!("task:r/{n}");
        put(s, n, LEAD, "task.created", Some(&id), json!({"title": "t"}));
        if let Some(owner) = owner {
            let to = json!({"agent": owner});
            put(s, n, LEAD, "task.assigned", Some(&id), to);
        }
        let on = json!({"goal": G, "since": 1});
        s.tasks.get_mut(&id).unwrap().goal = Some(serde_json::from_value(on).unwrap());
        id
    }

    fn fleet() -> State {
        let mut s = State::default();
        up(&mut s, LEAD, "idle", 1);
        goal(&mut s, json!({}));
        s
    }

    fn why(s: &State) -> Why {
        goal_stands(s, G, at(200)).unwrap().why
    }

    fn since(s: &State) -> Option<DateTime<Utc>> {
        goal_stands(s, G, at(200)).unwrap().since
    }

    #[test]
    fn a_goal_with_no_open_task_says_so_and_one_not_worked_for_says_nothing() {
        let mut s = fleet();
        assert_eq!(why(&s), Why::NoTask);
        let t = task(&mut s, 2, Some(LEAD));
        let done = json!({"state": "completed"});
        put(&mut s, 3, LEAD, "task.state", Some(&t), done);
        assert_eq!(why(&s), Why::NoTask);
        assert_eq!(goal_stands(&s, "goal:other", at(9)), None);
        goal(&mut s, json!({"phase": {"state": "proposed"}}));
        assert_eq!(goal_stands(&s, G, at(9)), None);
    }

    /// One task is worked on, one waits for the operator: the goal says the question.
    #[test]
    fn what_waits_for_the_operator_comes_first_and_the_oldest_is_named() {
        let mut s = fleet();
        up(&mut s, A, "working", 0);
        task(&mut s, 2, Some(A));
        assert_eq!(why(&s), Why::Moves { agents: 1 });
        assert_eq!(since(&s), Some(at(0)));
        let wait = |on: &str, min: i64| json!({"what": "w", "on": on, "since": at(min)});
        let closing = json!({"state": "closing", "id": "c1", "version": 1, "by": LEAD,
            "at": at(40), "reached": []});
        let waits = json!({"w1": wait(OPERATOR, 30), "w2": wait("the bank", 5)});
        goal(&mut s, json!({"waits": waits, "phase": closing}));
        let (what, id) = (What::Wait, "w1".to_string());
        assert_eq!(why(&s), Why::Operator { what, id, n: 2 });
        assert_eq!(since(&s), Some(at(30)));
        assert_eq!(s.goal_waits_for_operator(G), 2, "the same count");
    }

    /// An owner that rests is no work: the goal says what it waits for.
    #[test]
    fn a_wait_outside_comes_before_an_agent_that_rests_and_after_one_that_works() {
        let mut s = fleet();
        up(&mut s, A, "idle", 60);
        up(&mut s, B, "idle", 50);
        let (t, _) = (task(&mut s, 2, Some(A)), task(&mut s, 3, Some(B)));
        let rest = RestWhy::OwesTask;
        let of = |agent: &str, task: &str| Why::Agent {
            agent: agent.into(),
            task: task.into(),
            rest: rest.clone(),
        };
        assert_eq!(why(&s), of(B, "task:r/3"), "the longest at rest");
        assert_eq!(since(&s), Some(at(50)));
        let wait = json!({"w": {"what": "it has not approved", "on": "the bank", "since": at(5)}});
        goal(&mut s, json!({"waits": wait}));
        let wait = "it has not approved".to_string();
        assert_eq!(why(&s), Why::Outside { wait, n: 1 });
        up(&mut s, A, "working", 70);
        assert_eq!(why(&s), Why::Moves { agents: 1 });
        assert!(s.tasks.contains_key(&t));
    }

    #[test]
    fn a_blocked_or_failed_task_and_then_one_nobody_does() {
        let mut s = fleet();
        let open = task(&mut s, 2, None);
        let nobody = Why::Nobody {
            task: open.clone(),
            last: None,
        };
        assert_eq!(why(&s), nobody);
        assert_eq!(since(&s), Some(at(2)));
        let failed = task(&mut s, 3, Some(LEAD));
        let data = json!({"state": "failed"});
        put(&mut s, 4, LEAD, "task.state", Some(&failed), data);
        assert_eq!(why(&s), Why::Blocked { task: failed });
    }

    fn bar(s: &State, task: &str) -> Bar {
        task_stands(s, task, at(200)).unwrap().bar()
    }

    /// One task at a time, from nobody to done: its part of the bar and the goal's line agree.
    #[test]
    fn the_bar_of_a_task_and_the_line_of_its_goal_come_from_one_answer() {
        let mut s = fleet();
        up(&mut s, A, "working", 60);
        let t = task(&mut s, 2, None);
        let both = |s: &State| (bar(s, &t), why(s).line());
        assert_eq!(both(&s), (Bar::NotBegun, Line::Stuck));
        let to = json!({"agent": A});
        put(&mut s, 3, LEAD, "task.assigned", Some(&t), to);
        assert_eq!(both(&s), (Bar::Agent, Line::Moves));
        up(&mut s, A, "idle", 70);
        assert_eq!(both(&s), (Bar::Agent, Line::Stuck), "it has an agent still");

        let block = json!({"what": "the bank has not approved it"});
        put(&mut s, 71, A, "blocker.raised", Some(&t), block);
        assert_eq!(both(&s), (Bar::Held, Line::Stuck));
        let Why::Agent { rest, .. } = why(&s) else {
            panic!("{:?}", why(&s));
        };
        assert!(matches!(&rest, RestWhy::Held(w) if w.contains("the bank has not approved it")));
        up(&mut s, A, "working", 72);
        assert_eq!(
            both(&s),
            (Bar::Held, Line::Stuck),
            "it works on other things"
        );
        assert_eq!(why(&s), Why::Blocked { task: t.clone() });

        let q = json!({"question": "which bank?"});
        put(&mut s, 73, LEAD, "ask.raised", Some(&t), q);
        assert_eq!(both(&s), (Bar::Operator, Line::Operator));
        let (ask, _) = s.asks.iter().next().unwrap();
        assert!(matches!(why(&s), Why::Operator { what: What::Question, id, n: 1 } if id == *ask));

        let gone = task(&mut s, 74, None);
        let cancelled = json!({"state": "canceled"});
        put(&mut s, 75, LEAD, "task.state", Some(&gone), cancelled);
        assert_eq!(task_stands(&s, &gone, at(200)), None);
    }

    /// A holder that has handed its work in and could take more does nothing for the goal.
    #[test]
    fn a_task_whose_holder_is_free_reads_as_nobodys() {
        let mut s = fleet();
        up(&mut s, A, "idle", 60);
        let t = task(&mut s, 2, Some(A));
        let sha = "a".repeat(40);
        let ready = json!({"sha": sha, "worker": A, "at": at(3)});
        let pr = crate::pr_lifecycle::OpenPr {
            implementer: Some(A.into()),
            ready: Some(serde_json::from_value(ready).unwrap()),
            verdict: crate::pr_lifecycle::VerdictState::Ready {
                sha,
                by: LEAD.into(),
                at: at(4),
                at_head: None,
            },
            ..Default::default()
        };
        let open = crate::pr_lifecycle::PrLifecycle::Open(Box::new(pr));
        s.prs.insert("o/r#1".into(), open);
        let last = Some(A.to_string());
        assert_eq!(why(&s), Why::Nobody { task: t, last });
        assert_eq!(since(&s), Some(at(60)));
    }
}
