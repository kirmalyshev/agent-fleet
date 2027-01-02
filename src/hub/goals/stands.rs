//! A goal's row in the lists (#2576): how far it is, and one line with why it moves or does not.
//! Both come from [`crate::goal_stands`]; here they are only counted and put in words.

use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;

use crate::agent_id::short;
use crate::goal_stands::{
    Bar, Line, Preparing, Stands, What, Why, beside_operator, goal_stands, task_stands,
};
use crate::idle_work::Why as Rest;
use crate::state::{OPERATOR, State, TaskRow};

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
    /// The mark beside the goal, which says the same as the line.
    #[serde(skip)]
    pub(super) mark: &'static str,
    line: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<DateTime<Utc>>,
    /// When what holds it ends, or is looked at again. Apart, so that the page says it in the
    /// reader's own zone.
    #[serde(skip_serializing_if = "Option::is_none")]
    until: Option<DateTime<Utc>>,
    /// What the line says after `since`.
    #[serde(skip_serializing_if = "Option::is_none")]
    rest: Option<String>,
}

/// The line over the lists: each goal that stands somewhere is in exactly one of the three, or
/// paused.
#[derive(Serialize, Default, Debug, PartialEq)]
pub(super) struct Sums {
    goals: usize,
    moving: usize,
    waiting: usize,
    stuck: usize,
    #[serde(skip_serializing_if = "none")]
    paused: usize,
}

fn none(n: &usize) -> bool {
    *n == 0
}

impl Sums {
    pub(super) fn count<'a>(holds: impl Iterator<Item = &'a Holds>) -> Sums {
        let mut sums = Sums::default();
        for h in holds {
            sums.goals += 1;
            match h.line {
                "moves" => sums.moving += 1,
                "operator" => sums.waiting += 1,
                "paused" => sums.paused += 1,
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
    said(state, goal, goal_stands(state, goal, now)?, now)
}

/// Where a goal stands beside what waits for the person; `None` where nothing waits, or nothing
/// else is there to say.
pub(super) fn beside(state: &State, goal: &str, now: DateTime<Utc>) -> Option<Holds> {
    let waits = goal_stands(state, goal, now)?.why.line() == Line::Operator;
    let stands = beside_operator(state, goal, now).filter(|_| waits)?;
    // "No task is open" would be untrue: what is open waits for the person.
    if stands.why == Why::NoTask {
        return None;
    }
    // A round or a summary that waits for the person is prepared already (#3035).
    let asked = (state.goals.get(goal)?.waits.values())
        .any(|w| w.on == OPERATOR && crate::state::is_stage_wait(&w.what));
    if let Why::Preparing { lead } = &stands.why
        && asked
    {
        let gone = matches!(lead, Preparing::Gone);
        let mut holds = said(state, goal, stands, now).filter(|_| gone)?;
        holds.text = "Its lead is gone".into();
        return Some(holds);
    }
    said(state, goal, stands, now)
}

fn said(state: &State, goal: &str, stands: Stands, now: DateTime<Utc>) -> Option<Holds> {
    let g = state.goals.get(goal)?;
    let line = match stands.why.line() {
        Line::Moves => "moves",
        Line::Operator => "operator",
        Line::Stuck => "stuck",
        Line::Paused => "paused",
    };
    let mut since = stands.since;
    let mut rest = None;
    let mut until = None;
    // The agent's hold in words, without "held" and without its time.
    let mut held = |agent: &str, text: &str| {
        let hold = crate::doctor::holds_of(state, agent, now).find(|h| h.text() == text);
        until = hold.as_ref().and_then(|h| h.ends());
        hold.map_or_else(|| text.to_string(), |h| h.words())
    };
    let text = match &stands.why {
        Why::Operator { what, id, n } => {
            let (head, said) = match what {
                What::Question => (
                    "Waits for your answer",
                    (state.asks.get(id))
                        .and_then(|a| state.operators_open(a))
                        .map_or("a question", |a| a.question.as_str()),
                ),
                What::Close => ("Waits for you", "Close it?"),
                What::Change => ("Waits for you", "Change it?"),
                What::Wait => (
                    "Waits for you",
                    g.waits.get(id).map_or("something", |w| w.what.as_str()),
                ),
                What::Step => (
                    "Waits for you",
                    (state.blockers.get(id)).map_or("something", |b| b.what.as_str()),
                ),
            };
            rest = Some(match n - 1 {
                0 => said.to_string(),
                more => format!("{said} (and {more} more)"),
            });
            head.into()
        }
        Why::Paused { by, why } => {
            rest = Some(why.clone());
            let by = match by.as_str() {
                by if by.starts_with("human:") => "you",
                crate::event::COORDINATOR => "the coordinator",
                by => short(by),
            };
            format!("Paused by {by}")
        }
        Why::Preparing { lead } => match lead {
            Preparing::Works => {
                since = None;
                "Its lead prepares the questions".into()
            }
            Preparing::Between => {
                let ago = since.take().map_or(0, |at| (now - at).num_minutes());
                format!(
                    "Its lead prepares the questions, at work {} min ago",
                    ago.max(1)
                )
            }
            Preparing::Rests { agent, rest: why } => {
                let why = match why {
                    Rest::Held(what) => format!("is held: {}", held(agent, what)),
                    why => rests(why).into(),
                };
                format!("No questions yet: {} {why}", short(agent))
            }
            Preparing::Silent { agent } => {
                format!(
                    "No questions yet: {} rests and gives no reason",
                    short(agent)
                )
            }
            Preparing::Gone => "No questions yet: its lead is gone".into(),
            Preparing::Nobody => "Nobody leads it, so nobody asks you its questions".into(),
        },
        Why::Moves { agents } => {
            since = None;
            match (finished_lately(state, goal, now), agents) {
                (0, 1) => "1 agent at work".into(),
                (0, agents) => format!("{agents} agents at work"),
                (done, _) => format!("{done} finished since yesterday"),
            }
        }
        // Never that it works: nobody does. "Its lead" only where it leads this goal.
        Why::Between { agent, told, .. } => {
            let ago = since.take().map_or(0, |at| (now - at).num_minutes());
            let own = super::lead_of(state, g, now).is_some_and(|l| l.agent == *agent);
            let who = if own { "Its lead" } else { short(agent) };
            let what = if *told { "told something" } else { "at work" };
            format!("{who} was {what} {} min ago", ago.max(1))
        }
        Why::Outside { wait, .. } => format!("Held: {wait}"),
        Why::Agent {
            agent, rest: why, ..
        } => {
            let marks = state.goal_marks(goal, now);
            match why {
                Rest::Held(what) => format!("Held: {}", held(agent, what)),
                why if marks.does_not_move => {
                    since = None;
                    let days = (now - g.moved).num_days();
                    format!("Has not moved for {days} days: its agent {}", rests(why))
                }
                why => format!("{} {}", short(agent), rests(why)),
            }
        }
        Why::Blocked { task } => {
            let why = (state.tasks.get(task)).and_then(|t| state.why_blocked(task, t));
            until = (state.holding(task).next()).and_then(|(_, b)| b.ends());
            format!("Held: {}", why.unwrap_or_else(|| "blocked".into()))
        }
        Why::HandedIn { .. } => "Handed in, waits for the merge".into(),
        Why::Shared { agent, tasks, .. } => {
            since = None;
            let agent = short(agent);
            format!("{agent} is at work, on this or another of its {tasks} tasks")
        }
        Why::Nobody { .. } if super::lead_of(state, g, now).is_none() => {
            "Nobody leads it, and nobody works on it".into()
        }
        Why::Nobody { .. } => "Nobody works on it".into(),
        Why::NoTask => "No task is open".into(),
    };
    Some(Holds {
        mark: mark(&stands.why),
        line,
        text: cut(text),
        since,
        until,
        rest: rest.map(cut),
    })
}

/// Far more than the page's two lines: a wait or a blocker may be a page long.
const LONGEST: usize = 300;

fn cut(text: String) -> String {
    match text.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

/// The spinner only where the goal moves, the triangle at every "Held: …", the circle at every
/// other goal that stands.
fn mark(why: &Why) -> &'static str {
    match why.line() {
        Line::Moves => "working",
        Line::Operator => "asking",
        Line::Paused => "idle",
        Line::Stuck => match why {
            Why::Outside { .. }
            | Why::Blocked { .. }
            | Why::Agent {
                rest: Rest::Held(_),
                ..
            }
            | Why::Preparing {
                lead:
                    Preparing::Rests {
                        rest: Rest::Held(_),
                        ..
                    },
            } => "stuck",
            _ => "idle",
        },
    }
}

/// The goal's tasks done in the last day.
fn finished_lately(state: &State, goal: &str, now: DateTime<Utc>) -> usize {
    (state.tasks.iter())
        .filter(|(id, t)| {
            state.goal_of(t) == Some(goal)
                && state.task_row(id, t) == Some(TaskRow::Done)
                && now - t.since < TimeDelta::days(1)
        })
        .count()
}

/// Why its agent rests, to follow the agent's name.
fn rests(why: &Rest) -> &'static str {
    match why {
        Rest::Limit => "is out of quota",
        Rest::Asked => "waits for an answer",
        Rest::ReviewToAnswer => "has a review to answer",
        Rest::InReview => "waits for a review",
        Rest::Told => "was told something and has not answered",
        Rest::Held(_) | Rest::OwesTask | Rest::OwnJob | Rest::Ended | Rest::Full | Rest::Free => {
            "rests and gives no reason"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal_stands::What;

    fn agent(rest: Rest) -> Why {
        let (agent, task) = ("a".into(), "t".into());
        Why::Agent { agent, task, rest }
    }

    fn shared(moved: bool) -> Why {
        let agent = "a".into();
        Why::Shared {
            agent,
            tasks: 2,
            moved,
        }
    }

    #[test]
    fn words_that_hold_as_long_as_their_rest_does_and_no_longer_than_a_row_needs() {
        assert_eq!(
            rests(&Rest::Told),
            "was told something and has not answered"
        );
        assert_eq!(cut("é".repeat(LONGEST)), "é".repeat(LONGEST));
        assert_eq!(cut("é".repeat(5000)), format!("{}…", "é".repeat(LONGEST)));
    }

    #[test]
    fn the_mark_says_what_the_line_says() {
        let (what, id) = (What::Question, "q".into());
        assert_eq!(mark(&Why::Operator { what, id, n: 1 }), "asking");
        assert_eq!(mark(&Why::Moves { agents: 1 }), "working");
        for (moves, says) in [(true, "working"), (false, "idle")] {
            for told in [true, false] {
                let agent = "a".into();
                assert_eq!(mark(&Why::Between { agent, told, moves }), says);
            }
        }
        assert_eq!(mark(&shared(true)), "working");
        assert_eq!(mark(&shared(false)), "idle");
        let wait = "the bank".into();
        assert_eq!(mark(&Why::Outside { wait, n: 1 }), "stuck");
        assert_eq!(mark(&Why::Blocked { task: "t".into() }), "stuck");
        assert_eq!(mark(&agent(Rest::Held("a wait".into()))), "stuck");
        assert_eq!(mark(&agent(Rest::InReview)), "idle");
        assert_eq!(mark(&agent(Rest::Limit)), "idle");
        let (task, pr) = ("t".into(), "o/r#1".into());
        assert_eq!(mark(&Why::HandedIn { task, pr }), "idle");
        let task = "t".into();
        assert_eq!(mark(&Why::Nobody { task, last: None }), "idle");
        assert_eq!(mark(&Why::NoTask), "idle");
    }
}
