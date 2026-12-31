//! A goal's row in the lists (#2576): how far it is, and one line with why it moves or does not.
//! Both come from [`crate::goal_stands`]; here they are only counted and put in words.

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::agent_id::short;
use crate::goal_stands::{Bar, Line, What, Why, goal_stands, task_stands};
use crate::idle_work::Why as Rest;
use crate::state::State;

/// A goal's tasks by the part of the bar each is in.
#[derive(Serialize, Default, Clone, Copy, Debug, PartialEq)]
pub(super) struct Way {
    done: usize,
    working: usize,
    yours: usize,
    held: usize,
    todo: usize,
}

#[derive(Serialize, Debug)]
pub(super) struct Holds {
    line: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<DateTime<Utc>>,
}

/// The line over the lists: each goal that stands somewhere is in exactly one of the three.
#[derive(Serialize, Default, Debug, PartialEq)]
pub(super) struct Sums {
    goals: usize,
    moving: usize,
    waiting: usize,
    stuck: usize,
}

impl Sums {
    pub(super) fn count<'a>(holds: impl Iterator<Item = &'a Holds>) -> Sums {
        let mut sums = Sums::default();
        for h in holds {
            sums.goals += 1;
            match h.line {
                "moves" => sums.moving += 1,
                "operator" => sums.waiting += 1,
                _ => sums.stuck += 1,
            }
        }
        sums
    }
}

pub(super) fn way<'a>(
    state: &State,
    tasks: impl Iterator<Item = &'a str>,
    now: DateTime<Utc>,
) -> Way {
    let mut way = Way::default();
    for why in tasks.filter_map(|id| task_stands(state, id, now)) {
        *match why.bar() {
            Bar::Done => &mut way.done,
            Bar::Agent => &mut way.working,
            Bar::Operator => &mut way.yours,
            Bar::Held => &mut way.held,
            Bar::NotBegun => &mut way.todo,
        } += 1;
    }
    way
}

/// `None`: the goal has ended or is only proposed.
pub(super) fn holds(state: &State, goal: &str, now: DateTime<Utc>) -> Option<Holds> {
    let stands = goal_stands(state, goal, now)?;
    let line = match stands.why.line() {
        Line::Moves => "moves",
        Line::Operator => "operator",
        Line::Stuck => "stuck",
    };
    Some(Holds {
        line,
        text: words(state, goal, &stands.why),
        since: stands.since,
    })
}

fn words(state: &State, goal: &str, why: &Why) -> String {
    let title = |task: &str| {
        let t = state.tasks.get(task);
        t.map_or(task, |t| t.title.as_str()).to_string()
    };
    match why {
        Why::Operator { what, id, n } => {
            let said = match what {
                What::Question => (state.asks.get(id))
                    .and_then(|a| state.operators_open(a))
                    .map_or("a question", |a| a.question.as_str()),
                What::Close => "Close it?",
                What::Change => "Change it?",
                What::Wait => (state.goals.get(goal))
                    .and_then(|g| g.waits.get(id))
                    .map_or("something", |w| w.what.as_str()),
            };
            match n - 1 {
                0 => format!("Waits for you: {said}"),
                more => format!("Waits for you: {said} (and {more} more)"),
            }
        }
        Why::Moves { agents: 1 } => "1 agent at work".into(),
        Why::Moves { agents } => format!("{agents} agents at work"),
        Why::Outside { wait, .. } => format!("Held: {wait}"),
        Why::Agent { agent, rest, .. } => {
            let who = short(agent);
            match rest {
                Rest::Held(what) => format!("Held: {what}"),
                Rest::Limit => format!("Held: {who} is out of quota"),
                Rest::Asked => format!("{who} waits for an answer"),
                Rest::ReviewToAnswer => format!("{who} has a review to answer"),
                Rest::InReview => format!("{who} waits for a review"),
                Rest::Told => format!("{who} was told something a moment ago"),
                Rest::OwesTask | Rest::OwnJob | Rest::Ended | Rest::Full | Rest::Free => {
                    format!("{who} rests and gives no reason")
                }
            }
        }
        Why::Blocked { task } => {
            let why = (state.tasks.get(task)).and_then(|t| state.why_blocked(task, t));
            format!("Held: {}", why.unwrap_or_else(|| "blocked".into()))
        }
        Why::HandedIn { .. } => "Handed in, waits for the merge".into(),
        Why::Shared { agent, tasks, .. } => format!(
            "{} is at work, on this or another of its {tasks} tasks",
            short(agent)
        ),
        Why::Nobody {
            task,
            last: Some(last),
        } => {
            format!("Nobody does “{}”: {} left it", title(task), short(last))
        }
        Why::Nobody { task, last: None } => format!("No agent has “{}” yet", title(task)),
        Why::NoTask => "No task is open".into(),
    }
}
