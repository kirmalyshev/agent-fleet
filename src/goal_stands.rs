//! Where a goal stands, in one word and its reason: the first that fits of who has to act now
//! (#2576). Worked out from the state, never stored. The goals page asks here and `idle_work`
//! says why an agent rests, so the page and the agent list cannot say two things of one agent.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};

use crate::doctor::AgentHold;
use crate::idle_work::{LONG, Rest, Why as RestWhy, rest};
use crate::pr_lifecycle::{PrLifecycle, VerdictState};
use crate::state::{Asked, Course, Goal, GoalPhase, OPERATOR, State, Task, TaskRow, TaskWaitKind};

/// An agent between two turns says nothing of its goal for this long: one that rests with no known
/// reason, or was told something. A lead has `LONG` (#3254).
const BETWEEN: Duration = Duration::minutes(10);

/// What of a goal waits for the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Question,
    Close,
    Change,
    Wait,
    /// A blocker of a task whose owner is the operator (#3299), with no question open on it. No
    /// card stands for it, so the Inbox's number has none.
    Step,
}

/// The first that fits, in this order.
#[derive(Debug, Clone, PartialEq)]
pub enum Why {
    /// Something waits for the operator, also when other work goes on. `n` in all: the count of
    /// `goal_waits_for_operator` and each `What::Step`; `what` and `id` are of the oldest.
    Operator { what: What, id: String, n: usize },
    /// Somebody paused it (#3035): nothing new starts. Its choice, so it is neither moving nor
    /// stuck. It comes before all that its tasks and agents say.
    Paused { by: String, why: String },
    /// The person has not said yes to what it means, and nothing of it waits for them: its lead
    /// is to ask its questions.
    Preparing { lead: Preparing },
    /// Agents work on it: all that each of them could work on is of this goal.
    Moves { agents: usize },
    /// Nobody works, and one is between two turns: at rest since `Stands::since`, a lead for less
    /// than an hour, another agent for less than ten minutes. `told`: that time is of what it was
    /// told since. `moves`: all that it could work on is of this goal, or something of the goal
    /// moved in the last hour. Without it, it comes where `Shared` does.
    Between {
        agent: String,
        told: bool,
        moves: bool,
    },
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
    /// Its work is handed in and has its verdict: it waits for the merge of `pr`.
    HandedIn { task: String, pr: String },
    /// An agent works that has tasks outside this goal too, `tasks` in all, and the state does not
    /// know on which. It proves nothing, so all that is known comes before it. `moved`: something of
    /// the goal moved in the last hour, so it counts as moving.
    Shared {
        agent: String,
        tasks: usize,
        moved: bool,
    },
    /// Open work that no agent does. `last`: who had it last.
    Nobody { task: String, last: Option<String> },
    /// It has no open task.
    NoTask,
}

/// What the lead does that is to ask a goal's questions.
#[derive(Debug, Clone, PartialEq)]
pub enum Preparing {
    Works,
    /// Between two turns, for less than an hour, as `Why::Between`.
    Between,
    /// It rests for a reason it gives.
    Rests {
        agent: String,
        rest: RestWhy,
    },
    /// It rests and gives none.
    Silent {
        agent: String,
    },
    Gone,
    Nobody,
}

/// A goal in the line over the list: every open goal is in one of the first three, or paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    Moves,
    Operator,
    Stuck,
    Paused,
}

impl Why {
    pub fn line(&self) -> Line {
        match self {
            Why::Moves { .. }
            | Why::Between { moves: true, .. }
            | Why::Shared { moved: true, .. }
            | Why::Preparing {
                lead: Preparing::Works | Preparing::Between,
            } => Line::Moves,
            Why::Paused { .. } => Line::Paused,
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
    /// Blocked by what the operator has to do, and no question says so: `What::Step`.
    OperatorStep {
        blocker: String,
    },
    /// Blocked or failed, also when its holder works on something else.
    Blocked,
    /// Its holder works, and this is the only open task it could work on. `since`: when it got it.
    Works {
        agent: String,
        since: DateTime<Utc>,
    },
    /// Its holder works, on this or on another of its `tasks` open ones. `one_goal`: all of them are
    /// of one goal.
    Shared {
        agent: String,
        since: DateTime<Utc>,
        tasks: usize,
        one_goal: bool,
    },
    /// Its holder is between two turns, at rest or `told` something since `since`. `one_goal` as in
    /// `Shared`.
    Between {
        agent: String,
        since: DateTime<Utc>,
        told: bool,
        one_goal: bool,
    },
    /// Its holder rests with a reason. `RestWhy::OwesTask`: the state knows none.
    Agent {
        agent: String,
        rest: Rest,
    },
    /// Handed in, with a verdict that lets it merge, since then.
    HandedIn {
        pr: String,
        since: DateTime<Utc>,
    },
    /// No agent does it. `last`: who had it last; `None`: nobody ever had it.
    Nobody {
        last: Option<String>,
        since: DateTime<Utc>,
    },
}

/// The part of a goal's bar a task is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bar {
    Done,
    /// An agent has it, or has handed it in.
    Agent,
    Operator,
    /// It stands: blocked, with no reason known, or left by who had it.
    Held,
    NotBegun,
}

impl TaskWhy {
    pub fn bar(&self) -> Bar {
        match self {
            TaskWhy::Done => Bar::Done,
            TaskWhy::Operator { .. } | TaskWhy::OperatorStep { .. } => Bar::Operator,
            TaskWhy::Agent { rest, .. } => match rest.why {
                RestWhy::Held(_) | RestWhy::OwesTask => Bar::Held,
                _ => Bar::Agent,
            },
            TaskWhy::Blocked | TaskWhy::Nobody { last: Some(_), .. } => Bar::Held,
            TaskWhy::Works { .. }
            | TaskWhy::Shared { .. }
            | TaskWhy::Between { .. }
            | TaskWhy::HandedIn { .. } => Bar::Agent,
            TaskWhy::Nobody { last: None, .. } => Bar::NotBegun,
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
    let asks = for_operator(s, goal);
    let n = asks.len();
    if let Some((since, what, id)) = asks.into_iter().min_by_key(|(since, ..)| *since) {
        let why = Why::Operator { what, id, n };
        return Some(Stands {
            why,
            since: Some(since),
        });
    }
    beside_operator(s, goal, now)
}

/// The same with what waits for the operator left out: work may go on beside it (#3299).
pub fn beside_operator(s: &State, goal: &str, now: DateTime<Utc>) -> Option<Stands> {
    let g = s.goals.get(goal)?;
    if !matches!(g.phase(), GoalPhase::Open | GoalPhase::Closing(_)) {
        return None;
    }
    let say = |why, since| Some(Stands { why, since });
    // The stages before the tasks and agents: what they say of a goal that may start nothing
    // would read as a fault.
    if let Course::Paused { by, why, since, .. } = s.course_of(g) {
        let (by, why) = (by.clone(), why.clone());
        return say(Why::Paused { by, why }, *since);
    }
    if s.course_of(g).before_yes() {
        let (lead, since) = preparing(s, g, now);
        return say(Why::Preparing { lead }, since);
    }

    let tasks: Vec<(&str, &Task, TaskWhy)> = (s.tasks.iter())
        .filter(|(_, t)| s.goal_of(t) == Some(goal))
        .filter_map(|(id, t)| Some((id.as_str(), t, task_stands(s, id, now)?)))
        .collect();
    let works: BTreeMap<_, _> = (tasks.iter())
        .filter_map(|(.., w)| match w {
            TaskWhy::Works { agent, since } => Some((agent, *since)),
            TaskWhy::Shared {
                agent,
                since,
                one_goal: true,
                ..
            } => Some((agent, *since)),
            _ => None,
        })
        .collect();
    if let Some(since) = works.values().min() {
        let agents = works.len();
        return say(Why::Moves { agents }, Some(*since));
    }

    let moved = now - g.moved < LONG;
    // The one that was at it last, of those whose tasks are all of this goal or not.
    let between = |all: bool| {
        let of = tasks.iter().filter_map(move |(.., w)| match w {
            TaskWhy::Between {
                agent,
                since,
                told,
                one_goal,
            } if *one_goal == all => Some((*since, agent, *told)),
            _ => None,
        });
        let (since, agent, told) = of.max()?;
        let (agent, moves) = (agent.clone(), all || moved);
        say(Why::Between { agent, told, moves }, Some(since))
    };
    if let Some(stands) = between(true) {
        return Some(stands);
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
    let handed = tasks.iter().filter_map(|(id, _, w)| match w {
        TaskWhy::HandedIn { pr, since } => Some((*since, *id, pr)),
        _ => None,
    });
    if let Some((since, id, pr)) = handed.min() {
        let (task, pr) = (id.to_string(), pr.clone());
        return say(Why::HandedIn { task, pr }, Some(since));
    }
    let shared = tasks.iter().filter_map(|(.., w)| match w {
        TaskWhy::Shared {
            agent,
            since,
            tasks,
            ..
        } => Some((*since, agent, *tasks)),
        _ => None,
    });
    if let Some((since, agent, tasks)) = shared.min() {
        let agent = agent.clone();
        let why = Why::Shared {
            agent,
            tasks,
            moved,
        };
        return say(why, Some(since));
    }
    if let Some(stands) = between(false) {
        return Some(stands);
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
    if let Some(blocker) = step(s, id, t) {
        return Some(TaskWhy::OperatorStep { blocker });
    }
    if row == TaskRow::Blocked {
        return Some(TaskWhy::Blocked);
    }
    let rests = owner.as_ref().and_then(|o| rests(s, o, now));
    let last = || t.owner_or_last_owner().map(|o| s.running_now(o));
    let since = t.assigned_at().unwrap_or(t.since);
    let nobody = |since| {
        let last = last();
        Some(TaskWhy::Nobody { last, since })
    };
    let Some(agent) = owner else {
        return nobody(t.since);
    };
    // What it could work on: which of several is not known.
    let could: Vec<&Task> = (s.tasks.iter())
        .filter(|(_, o)| o.owner().is_some_and(|o| s.running_now(o) == agent))
        .filter(|(id, o)| s.task_row(id, o) == Some(TaskRow::InWork))
        .map(|(_, o)| o)
        .collect();
    let tasks = could.len();
    let one_goal = could.iter().all(|o| s.goal_of(o) == s.goal_of(t));
    let explained = |r: &Rest| {
        let unexplained = r.why.unexplained() || r.why == RestWhy::Ended;
        !unexplained && r.why != RestWhy::OwesTask
    };
    let stopped = match &rests {
        Some(r) => !explained(r),
        None => !s.agents.contains_key(&agent),
    };
    // A pull request names its agent and no task: it is this one's when there is no other, or when
    // the task is the pull request itself.
    if stopped && let Some((pr, since)) = handed_in(s, &agent, &|pr| tasks == 1 || is_of(id, pr)) {
        return Some(TaskWhy::HandedIn { pr, since });
    }
    if let Some((since, told)) = (rests.as_ref()).and_then(|r| between(s, &agent, r, stopped, now))
    {
        return Some(TaskWhy::Between {
            agent,
            since,
            told,
            one_goal,
        });
    }
    match rests {
        Some(r) if r.why.unexplained() || r.why == RestWhy::Ended => {
            return nobody(r.since.unwrap_or(since));
        }
        Some(rest) => return Some(TaskWhy::Agent { agent, rest }),
        None if !s.agents.contains_key(&agent) => return nobody(since),
        None => {}
    }
    Some(match tasks {
        1 => TaskWhy::Works { agent, since },
        _ => TaskWhy::Shared {
            agent,
            since,
            tasks,
            one_goal,
        },
    })
}

/// Since when `agent` is between two turns, and whether that is since it was told something: it
/// rests, `stopped` with no known reason or told of something, and not for long. A lead gets its
/// messages all the time, so only the end of its work counts, for an hour. For any other the later
/// of the two counts: a message makes nobody look worse than silence.
fn between(
    s: &State,
    agent: &str,
    rest: &Rest,
    stopped: bool,
    now: DateTime<Utc>,
) -> Option<(DateTime<Utc>, bool)> {
    let told = rest.why == RestWhy::Told;
    if !stopped && !told {
        return None;
    }
    let worked = match told {
        true => s.agents.get(agent).map(|a| a.since),
        false => rest.since,
    };
    let (since, told, limit) = match rest.since {
        _ if leads(s, agent) => (worked?, false, LONG),
        Some(at) if told && worked.is_none_or(|w| w < at) => (at, true, BETWEEN),
        _ => (worked?, false, BETWEEN),
    };
    (now - since < limit).then_some((since, told))
}

/// What the goal's lead does before the person's yes, and since when.
fn preparing(s: &State, g: &Goal, now: DateTime<Utc>) -> (Preparing, Option<DateTime<Utc>>) {
    let Some(agent) = g.answers().lead().map(|l| s.running_now(l)) else {
        return (Preparing::Nobody, None);
    };
    if let Some(since) = s.agent_gone(&agent, now) {
        return (Preparing::Gone, since);
    }
    let Some(r) = rests(s, &agent, now) else {
        return (Preparing::Works, s.agents.get(&agent).map(|a| a.since));
    };
    // Owing a task, holding none, able to take more or just told says nothing of why no question
    // is there: a new goal's lead has just been told of it.
    let silent =
        r.why.unexplained() || matches!(r.why, RestWhy::Ended | RestWhy::OwesTask | RestWhy::Told);
    let since = match r.why {
        RestWhy::Told => s.agents.get(&agent).map(|a| a.since),
        _ => r.since,
    };
    let lead = match r.why {
        _ if silent && since.is_some_and(|at| now - at < LONG) => Preparing::Between,
        _ if silent => Preparing::Silent { agent },
        rest => Preparing::Rests { agent, rest },
    };
    (lead, since)
}

/// The coordinator, an agent in a lead's role, or the lead of a goal that has not ended.
fn leads(s: &State, agent: &str) -> bool {
    let of = |g: &crate::state::Goal| g.answers().lead().map(|l| s.running_now(l));
    s.coordinator() == Some(agent)
        || s.is_lead_role(agent)
        || (s.goals.values())
            .filter(|g| !g.phase().ended())
            .any(|g| of(g).as_deref() == Some(agent))
}

/// Why `agent` rests, as far as it holds for each of its tasks: what blocks one of them says
/// nothing of the others, and a job of its own that runs is work.
fn rests(s: &State, agent: &str, now: DateTime<Utc>) -> Option<Rest> {
    let r = rest(s, agent, now)?;
    match r.why {
        RestWhy::OwnJob => None,
        RestWhy::Held(_) => {
            let held = crate::doctor::holds_of(s, agent, now)
                .find(|h| matches!(h, AgentHold::Wait(_) | AgentHold::Kept { .. }));
            Some(match held {
                Some(h) => Rest {
                    why: RestWhy::Held(h.text()),
                    since: h.since(),
                },
                None => Rest {
                    why: RestWhy::OwesTask,
                    since: s.agents.get(agent).map(|a| a.since),
                },
            })
        }
        _ => Some(r),
    }
}

/// Whether `task` is the one of `pr`, `owner/repo#n`.
fn is_of(task: &str, pr: &str) -> bool {
    let n = pr
        .rsplit_once('#')
        .and_then(|(r, n)| Some((r, n.parse().ok()?)));
    n.is_some_and(|(repo, n)| crate::state::task_id(repo, n) == task)
}

/// The pull request of `agent`, one of `these`, that has its READY verdict and is still open: the
/// oldest.
fn handed_in(
    s: &State,
    agent: &str,
    these: &dyn Fn(&str) -> bool,
) -> Option<(String, DateTime<Utc>)> {
    let open = s.prs.iter().filter_map(|(name, p)| match p {
        PrLifecycle::Open(o) if o.implementer.as_deref() == Some(agent) => Some((name, o)),
        _ => None,
    });
    let open = open.filter(|(name, _)| these(name));
    open.filter_map(|(name, o)| match &o.verdict {
        VerdictState::Ready { at, .. } => Some((name.clone(), *at)),
        _ => None,
    })
    .min_by_key(|(_, at)| *at)
}

/// The blocker of the open task `id` that the operator has to end.
fn step(s: &State, id: &str, t: &Task) -> Option<String> {
    // Asked first: most tasks of a goal have ended, and `blocker_of` goes over all blockers.
    if t.state().is_terminal() {
        return None;
    }
    let (blocker, _, kind, _) = s.blocker_of(id)?;
    (kind == TaskWaitKind::Operator).then(|| blocker.to_string())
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
    for (id, t) in s.tasks.iter().filter(|(_, t)| s.goal_of(t) == Some(goal)) {
        let asks = |a| (s.operators_open(a)).is_some_and(|a| a.task.as_deref() == Some(id));
        if let Some(blocker) = step(s, id, t).filter(|_| !s.asks.values().any(asks)) {
            let since = s.blockers.get(&blocker).map(|b| b.since);
            out.extend(since.map(|since| (since, What::Step, blocker)));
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
    use crate::pr_lifecycle::OpenPr;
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
        assert_eq!(since(&s), Some(at(2)), "since it has the task");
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
        up(&mut s, A, "idle", 20);
        assert_eq!(both(&s), (Bar::Held, Line::Stuck), "3 h, no reason known");
        up(&mut s, A, "working", 72);

        let block = json!({"what": "the bank has not approved it"});
        put(&mut s, 71, A, "blocker.raised", Some(&t), block);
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

    /// A turn that ended is no stop, and no work: only after 10 minutes does an agent with no reason
    /// stand.
    #[test]
    fn a_pause_between_two_turns_does_not_stop_the_goal_and_a_question_does_at_once() {
        let mut s = fleet();
        let t = task(&mut s, 2, Some(A));
        for ago in [1, 9] {
            up(&mut s, A, "idle", 200 - ago);
            let between = (of(A, false), Line::Moves, Bar::Agent, Some(at(200 - ago)));
            assert_eq!((why(&s), why(&s).line(), bar(&s, &t), since(&s)), between);
        }
        up(&mut s, A, "idle", 190);
        assert_eq!((why(&s).line(), bar(&s, &t)), (Line::Stuck, Bar::Held));
        up(&mut s, A, "idle", 199);
        let q = json!({"question": "which one?", "addressee": LEAD});
        put(&mut s, 199, A, "ask.raised", None, q);
        let asked = |w: Why| matches!(w, Why::Agent { rest, .. } if rest == RestWhy::Asked);
        assert!(asked(why(&s)), "{:?}", why(&s));
    }

    /// `agent` between two turns, with nothing to do outside the goal.
    fn of(agent: &str, told: bool) -> Why {
        let agent = agent.into();
        let moves = true;
        Why::Between { agent, told, moves }
    }

    fn tell(s: &mut State, agent: &str, min: i64) {
        s.told.insert(agent.into(), at(min));
    }

    /// What an agent was told is on its way for 10 minutes; then it has not answered.
    #[test]
    fn a_tell_that_is_not_taken_up_holds_the_goal_only_after_ten_minutes() {
        let mut s = fleet();
        up(&mut s, A, "idle", 180);
        let t = task(&mut s, 2, Some(A));
        tell(&mut s, A, 191);
        assert_eq!((why(&s), since(&s)), (of(A, true), Some(at(191))));
        assert_eq!((why(&s).line(), bar(&s, &t)), (Line::Moves, Bar::Agent));
        tell(&mut s, A, 190);
        let not_answered = Why::Agent {
            agent: A.into(),
            task: t.clone(),
            rest: RestWhy::Told,
        };
        assert_eq!((why(&s), since(&s)), (not_answered, Some(at(190))));
        assert_eq!(why(&s).line(), Line::Stuck);

        // Told before its last turn, of which it did not report: it was at work after that.
        let report = json!({"kind": "INFO", "text": "x", "since": at(100)});
        (s.reports).insert(A.into(), serde_json::from_value(report).unwrap());
        up(&mut s, A, "idle", 195);
        assert_eq!(rest(&s, A, at(200)).unwrap().why, RestWhy::Told);
        assert_eq!((why(&s), since(&s)), (of(A, false), Some(at(195))));
    }

    /// A message makes a lead look no worse than silence, and never starts its hour anew.
    #[test]
    fn a_lead_that_was_told_something_has_the_hour_from_its_last_work() {
        let mut s = fleet();
        let t = task(&mut s, 2, Some(LEAD));
        up(&mut s, LEAD, "idle", 175);
        for told in [180, 199] {
            tell(&mut s, LEAD, told);
            assert_eq!(rest(&s, LEAD, at(200)).unwrap().why, RestWhy::Told);
            assert_eq!((why(&s), since(&s)), (of(LEAD, false), Some(at(175))));
        }
        for (worked, line, part) in [
            (141, Line::Moves, Bar::Agent),
            (140, Line::Stuck, Bar::Held),
        ] {
            up(&mut s, LEAD, "idle", worked);
            tell(&mut s, LEAD, 199);
            assert_eq!((why(&s).line(), bar(&s, &t)), (line, part), "{worked}");
        }
    }

    /// Who led a goal that has ended is no lead by that.
    #[test]
    fn the_lead_of_a_goal_that_has_ended_has_no_hour() {
        let mut s = fleet();
        up(&mut s, B, "idle", 170);
        let t = task(&mut s, 2, Some(B));
        let mut other = |phase: Value| {
            let own = s.goals[G].clone();
            let answers = json!({"state": "unconfirmed", "lead": B});
            goal(&mut s, json!({"answers": answers, "phase": phase}));
            let other = s.goals.insert(G.into(), own).unwrap();
            s.goals.insert("goal:other".into(), other);
            bar(&s, &t)
        };
        assert_eq!(other(json!({"state": "open"})), Bar::Agent);
        let ended = json!({"state": "reached", "closed": "c", "at": at(100)});
        assert_eq!(other(ended), Bar::Held);
    }

    /// The pull request of `A`, with its READY and the verdict of minute 4.
    fn handed(s: &mut State) {
        let sha = "a".repeat(40);
        let ready = json!({"sha": sha, "worker": A, "at": at(3)});
        let pr = OpenPr {
            implementer: Some(A.into()),
            ready: Some(serde_json::from_value(ready).unwrap()),
            verdict: VerdictState::Ready {
                sha,
                by: LEAD.into(),
                at: at(4),
                at_head: None,
            },
            ..Default::default()
        };
        s.prs
            .insert("o/r#1".into(), PrLifecycle::Open(Box::new(pr)));
    }

    /// Work that is handed in waits for its merge, also when its agent is gone; what somebody left
    /// is no work that never began.
    #[test]
    fn work_that_is_handed_in_or_left_is_not_one_that_nobody_began() {
        let mut s = fleet();
        up(&mut s, A, "idle", 60);
        let t = task(&mut s, 2, Some(A));
        handed(&mut s);
        let (pr, task) = ("o/r#1".to_string(), t.clone());
        let handed_in = Why::HandedIn { task, pr };
        assert_eq!((why(&s), since(&s)), (handed_in.clone(), Some(at(4))));
        assert_eq!(bar(&s, &t), Bar::Agent);
        s.agents.remove(A);
        assert_eq!(why(&s), handed_in);

        s.prs.clear();
        let last = Some(A.to_string());
        let task = t.clone();
        assert_eq!(why(&s), Why::Nobody { task, last });
        assert_eq!(bar(&s, &t), Bar::Held);
    }

    /// Of an agent with several tasks the state does not know which it works on.
    #[test]
    fn a_holder_of_several_tasks_moves_a_goal_only_when_all_are_of_it() {
        let mut s = fleet();
        up(&mut s, A, "working", 60);
        let (t, second) = (task(&mut s, 2, Some(A)), task(&mut s, 3, Some(A)));
        assert_eq!(why(&s), Why::Moves { agents: 1 });
        s.tasks.get_mut(&second).unwrap().goal = None;
        for (ago, moved, line) in [(10, true, Line::Moves), (90, false, Line::Stuck)] {
            s.goals.get_mut(G).unwrap().moved = at(200 - ago);
            let (agent, tasks) = (A.to_string(), 2);
            let shared = Why::Shared {
                agent,
                tasks,
                moved,
            };
            assert_eq!((why(&s), why(&s).line()), (shared, line), "{ago} min ago");
            assert_eq!(bar(&s, &t), Bar::Agent);
        }
        // What is known comes before it.
        let mut waits = s.clone();
        let wait = json!({"w": {"what": "it has not approved", "on": "the bank", "since": at(5)}});
        goal(&mut waits, json!({"waits": wait}));
        assert!(
            matches!(why(&waits), Why::Outside { .. }),
            "{:?}",
            why(&waits)
        );
        // What blocks one of its tasks says nothing of the other.
        let block = json!({"what": "the bank has not approved it"});
        put(&mut s, 71, A, "blocker.raised", Some(&second), block);
        assert_eq!(why(&s), Why::Moves { agents: 1 }, "the other is blocked");
        up(&mut s, A, "idle", 80);
        let none_known = |w: Why| matches!(w, Why::Agent { rest, .. } if rest == RestWhy::OwesTask);
        assert!(none_known(why(&s)), "{:?}", why(&s));
    }

    fn block(s: &mut State, task: &str, min: i64) {
        let block = json!({"what": "the bank has not approved it"});
        put(s, min, LEAD, "blocker.raised", Some(task), block);
    }

    /// A lead rests between two messages: for an hour that is no stop, and no work either.
    #[test]
    fn a_lead_between_two_turns_holds_nothing_for_an_hour_and_is_not_said_to_work() {
        let between = |moves| Why::Between {
            agent: LEAD.into(),
            told: false,
            moves,
        };
        let mut s = fleet();
        let t = task(&mut s, 2, Some(LEAD));
        for ago in [1, 6, 59] {
            up(&mut s, LEAD, "idle", 200 - ago);
            assert_eq!((why(&s), bar(&s, &t)), (between(true), Bar::Agent), "{ago}");
            assert_eq!(why(&s).line(), Line::Moves);
            assert_eq!(since(&s), Some(at(200 - ago)), "its last work");
        }
        up(&mut s, LEAD, "idle", 139);
        assert_eq!((why(&s).line(), bar(&s, &t)), (Line::Stuck, Bar::Held));

        // One that works is said first, and one that is no lead has 10 minutes.
        up(&mut s, LEAD, "idle", 190);
        up(&mut s, A, "working", 100);
        let of_a = task(&mut s, 3, Some(A));
        assert_eq!(why(&s), Why::Moves { agents: 1 });
        up(&mut s, A, "idle", 189);
        assert_eq!((why(&s), bar(&s, &of_a)), (between(true), Bar::Held));

        // What waits for the operator comes before both.
        let wait = json!({"w": {"what": "w", "on": OPERATOR, "since": at(30)}});
        goal(&mut s, json!({"waits": wait}));
        assert_eq!(why(&s).line(), Line::Operator);

        // The lead is gone.
        goal(&mut s, json!({}));
        s.agents.remove(LEAD);
        assert_eq!((why(&s).line(), bar(&s, &t)), (Line::Stuck, Bar::Held));
    }

    #[test]
    fn a_role_makes_a_lead_too_and_so_does_being_the_coordinator() {
        let mut s = fleet();
        up(&mut s, B, "idle", 190);
        let t = task(&mut s, 2, Some(B));
        assert_eq!(bar(&s, &t), Bar::Held);
        let role = json!({"agent": B, "level": "domain-lead", "domain": "d"});
        put(&mut s, 3, "human:cli", "agent.role", None, role);
        assert_eq!(bar(&s, &t), Bar::Agent);
        let role = |level: &str| json!({"agent": B, "level": level});
        put(
            &mut s,
            4,
            "human:cli",
            "agent.role",
            None,
            role("implementer"),
        );
        assert_eq!(bar(&s, &t), Bar::Held);
        put(
            &mut s,
            5,
            "human:cli",
            "agent.role",
            None,
            role("root-coordinator"),
        );
        assert_eq!(s.coordinator(), Some(B));
        assert_eq!(bar(&s, &t), Bar::Agent);
    }

    /// Ten blocked tasks and four free ones of a lead that was at work ten minutes ago.
    #[test]
    fn a_lead_that_rests_keeps_its_free_tasks_and_its_blocked_ones_stay_held() {
        let mut s = fleet();
        up(&mut s, LEAD, "idle", 190);
        let all: Vec<String> = (2..16).map(|n| task(&mut s, n, Some(LEAD))).collect();
        for t in &all[..10] {
            block(&mut s, t, 20);
        }
        let count = |s: &State, b: Bar| all.iter().filter(|t| bar(s, t) == b).count();
        assert_eq!((count(&s, Bar::Held), count(&s, Bar::Agent)), (10, 4));
        assert_eq!(why(&s).line(), Line::Moves);
        // All blocked: that its lead was up says nothing.
        for t in &all[10..] {
            block(&mut s, t, 21);
        }
        assert_eq!(count(&s, Bar::Held), 14);
        assert!(matches!(why(&s), Why::Blocked { .. }), "{:?}", why(&s));
    }

    #[test]
    fn a_resting_lead_with_a_wait_or_with_tasks_of_other_goals_proves_nothing() {
        let mut s = fleet();
        up(&mut s, LEAD, "idle", 190);
        let (t, other) = (task(&mut s, 2, Some(LEAD)), task(&mut s, 3, Some(LEAD)));
        s.tasks.get_mut(&other).unwrap().goal = None;
        for (ago, moves, line) in [(10, true, Line::Moves), (90, false, Line::Stuck)] {
            s.goals.get_mut(G).unwrap().moved = at(200 - ago);
            let (agent, told) = (LEAD.to_string(), false);
            let between = Why::Between { agent, told, moves };
            assert_eq!(why(&s), between, "{ago} min ago");
            assert_eq!((why(&s).line(), bar(&s, &t)), (line, Bar::Agent));
        }
        // What is known comes before it.
        let wait = json!({"w": {"what": "it has not approved", "on": "the bank", "since": at(5)}});
        let mut outside = s.clone();
        goal(&mut outside, json!({"waits": wait}));
        assert!(matches!(why(&outside), Why::Outside { .. }));

        // A wait it declared itself is a reason of its own.
        let wait = json!({"what": "the bank answers"});
        put(&mut s, 191, LEAD, "blocker.raised", None, wait);
        let held = |w: Why| {
            matches!(
                w,
                Why::Agent {
                    rest: RestWhy::Held(_),
                    ..
                }
            )
        };
        assert!(held(why(&s)), "{:?}", why(&s));
        assert_eq!(bar(&s, &t), Bar::Held);
    }

    fn stage(name: &str) -> Value {
        json!({"state": "active", "at": {"stage": name}})
    }

    fn paused(by: &str) -> Value {
        json!({"state": "paused", "at": {"stage": "work", "since": at(0)}, "by": by,
            "why": "the bank", "ends": "its answer", "since": at(30)})
    }

    #[test]
    fn a_paused_goal_says_who_why_and_since_and_is_in_no_count_of_the_three() {
        let mut s = fleet();
        up(&mut s, A, "working", 0);
        task(&mut s, 2, Some(A));
        goal(&mut s, json!({"course": paused("human:board")}));
        let (by, why_) = ("human:board".to_string(), "the bank".to_string());
        assert_eq!(why(&s), Why::Paused { by, why: why_ });
        assert_eq!(why(&s).line(), Line::Paused);
        assert_eq!(since(&s), Some(at(30)));
        let marks = s.goal_marks(G, at(30 * 24 * 60));
        assert!(!marks.does_not_move, "it stands still on purpose");

        // A pause that no time was kept of loads, and shows none.
        let mut old = paused("human:board");
        old.as_object_mut().unwrap().remove("since");
        goal(&mut s, json!({"course": old}));
        assert!(matches!(why(&s), Why::Paused { .. }));
        assert_eq!(since(&s), None);
    }

    /// The hub takes an answer to a question, a close and a change while a goal is paused.
    #[test]
    fn a_question_a_close_or_a_change_of_a_paused_goal_still_waits_for_the_operator() {
        let closing = json!({"state": "closing", "id": "c1", "version": 1, "by": LEAD,
            "at": at(40), "reached": []});
        let change = json!({"state": "waiting", "id": crate::event::new_id(), "by": LEAD,
            "why": "w", "on": 1, "text": "ship more"});
        for (more, what) in [
            (json!({"phase": closing}), What::Close),
            (json!({"asked": change}), What::Change),
        ] {
            let mut s = fleet();
            let mut more = more;
            more["course"] = paused("human:board");
            goal(&mut s, more);
            assert!(
                matches!(why(&s), Why::Operator { what: w, .. } if w == what),
                "{:?}",
                why(&s)
            );
        }
        let mut s = fleet();
        let t = task(&mut s, 2, Some(LEAD));
        goal(&mut s, json!({"course": paused("human:board")}));
        let ask = json!({"question": "Which?"});
        put(&mut s, 3, LEAD, "ask.raised", Some(&t), ask);
        let answer = |w: Why| {
            matches!(
                w,
                Why::Operator {
                    what: What::Question,
                    ..
                }
            )
        };
        assert!(answer(why(&s)), "{:?}", why(&s));
    }

    /// The hub ends the wait of a round and of a summary at a pause: it would refuse the answer.
    #[test]
    fn an_open_round_or_summary_of_a_paused_goal_says_paused() {
        let question = json!({"q": 1, "title": "t", "text": "x", "recommended": ["y"]});
        let summary = json!({"goal": G, "means": "m", "reached_when": "r", "form": "f",
            "not_wanted": "n", "risks": "k"});
        for (kind, data) in [
            (
                "goal.round_asked",
                json!({"goal": G, "round": 1, "questions": [question]}),
            ),
            ("goal.summed_up", summary),
        ] {
            let mut s = fleet();
            goal(&mut s, json!({"course": stage("placed")}));
            let send = |s: &mut State, min: i64, by: &str, kind: &str, data: &Value| {
                let actor = by.split(':').next().unwrap();
                let e = json!({"id": crate::event::new_id(), "v": 1, "ts": at(min),
                    "actor": {"kind": actor, "id": by}, "project": "r", "type": kind,
                    "data": data});
                let e: crate::event::Event = serde_json::from_value(e).unwrap();
                let follows = s.stage_follows(&e);
                s.apply(&e);
                follows.iter().for_each(|f| s.apply(f));
            };
            send(&mut s, 2, LEAD, kind, &data);
            assert!(
                matches!(
                    why(&s),
                    Why::Operator {
                        what: What::Wait,
                        ..
                    }
                ),
                "{kind}: {:?}",
                why(&s)
            );
            let pause = json!({"goal": G, "why": "the bank", "ends": "its answer"});
            send(&mut s, 3, "human:board", "goal.paused", &pause);
            assert!(
                matches!(why(&s), Why::Paused { .. }),
                "{kind}: {:?}",
                why(&s)
            );
            assert_eq!(since(&s), Some(at(3)));
        }
    }

    #[test]
    fn before_the_yes_the_goal_moves_while_its_lead_is_at_work_and_else_is_stuck() {
        let before = |state: &str, min: i64| {
            let mut s = State::default();
            up(&mut s, LEAD, state, min);
            goal(&mut s, json!({"course": stage("placed")}));
            s
        };
        let lead = |s: &State| match why(s) {
            Why::Preparing { lead } => (lead, why(s).line()),
            other => panic!("{other:?}"),
        };
        assert_eq!(lead(&before("working", 1)), (Preparing::Works, Line::Moves));
        // It holds no task, and was up a moment ago.
        assert_eq!(
            lead(&before("idle", 190)),
            (Preparing::Between, Line::Moves)
        );
        let agent = || LEAD.to_string();
        assert_eq!(
            lead(&before("idle", 1)),
            (Preparing::Silent { agent: agent() }, Line::Stuck)
        );

        // Only just told of the goal: between turns, and stuck by the same hour as any rest.
        for (since, line) in [(190, Line::Moves), (139, Line::Stuck)] {
            let mut told = before("idle", since);
            told.told.insert(LEAD.into(), at(195));
            assert_eq!(why(&told).line(), line, "at rest since minute {since}");
        }

        let mut held = before("idle", 190);
        let wait = json!({"what": "the bank answers"});
        put(&mut held, 191, LEAD, "blocker.raised", None, wait);
        assert!(matches!(
            lead(&held),
            (Preparing::Rests { .. }, Line::Stuck)
        ));

        let mut gone = before("idle", 1);
        put(
            &mut gone,
            2,
            "host:h",
            "agent.down",
            None,
            json!({"agent": LEAD}),
        );
        assert_eq!(lead(&gone), (Preparing::Gone, Line::Stuck));

        let mut nobody = before("working", 1);
        goal(
            &mut nobody,
            json!({"course": stage("placed"), "answers": {"state": "nobody"}}),
        );
        assert_eq!(lead(&nobody), (Preparing::Nobody, Line::Stuck));

        // A goal whose yes is given, and one with no stages, stand as ever.
        for course in [
            json!({"state": "none"}),
            json!({"state": "active",
            "at": {"stage": "understood", "yes": "y"}}),
        ] {
            let mut s = before("working", 1);
            goal(&mut s, json!({"course": course}));
            assert_eq!(why(&s), Why::NoTask);
        }
    }
}
