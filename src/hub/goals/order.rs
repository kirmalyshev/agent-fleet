//! "In order" (#2576): the goals as the queues take them, each with what nobody has begun in the
//! order it will be taken, and what the arrows may do. The page sorts nothing.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::groups::{self, Waits, Work};
use super::stands::{Holds, beside as stands_beside};
use super::{Lead, PageTask, lead_of, page_task};
use crate::event::TaskState;
use crate::priority::{goals_in_queue, project_at};
use crate::state::{State, TaskRow};

#[derive(Serialize)]
pub(super) struct InOrder {
    goals: Vec<Goal>,
    /// What the fleet waits for outside itself, over all goals and work with none. Each task names
    /// its goal: a goal's own are those.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    outside: Vec<Waits>,
}

#[derive(Serialize)]
struct Goal {
    id: String,
    project: String,
    text: String,
    /// Short, for the head of its row.
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    lead: Option<Lead>,
    /// The person placed it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    person: bool,
    /// Whether an arrow can take it past its neighbour: none leaves its project's place.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    up: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    down: bool,
    /// Where it stands beside what waits for the person: work may go on.
    #[serde(skip_serializing_if = "Option::is_none")]
    beside: Option<Holds>,
    /// What waits for the person with no card of its own, a task each (#3299): only here. Its tasks
    /// are `held` in the row's `way`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    steps: Vec<String>,
    /// Under way and blocked, in the order: for a page opened before `work` and `own` (#3299).
    begun: Vec<PageTask>,
    /// What an agent has, in the order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    work: Vec<Work>,
    /// What waits for our own work.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    own: Vec<Waits>,
    /// What nobody has begun, in its order.
    free: Vec<Free>,
    /// The lead whose next task is the first of `free`, on that lead's first goal with one.
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<String>,
}

#[derive(Serialize)]
struct Free {
    #[serde(flatten)]
    task: PageTask,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    person: bool,
}

pub(super) fn in_order(state: &State, now: DateTime<Utc>) -> InOrder {
    let queue = goals_in_queue(state);
    let place = |goal: &str| {
        let project = state.goals.get(goal).map_or("", |g| g.project.as_str());
        project_at(state, project)
    };
    let mut named = BTreeSet::new();
    let mut goals = Vec::new();
    for (at, (id, tasks)) in queue.iter().enumerate() {
        let Some(g) = state.goals.get(*id) else {
            continue;
        };
        let mut begun = Vec::new();
        let mut free = Vec::new();
        let mut work = Vec::new();
        // A failed task is not open, so the order has none; its goal still waits on it.
        let failed = (state.tasks.iter())
            .filter(|(task, t)| {
                t.state() == TaskState::Failed
                    && state.goal_of(t) == Some(*id)
                    && !tasks.contains(&task.as_str())
            })
            .map(|(task, _)| task.as_str());
        let all: Vec<&str> = tasks.iter().copied().chain(failed).collect();
        for task in all.iter().copied() {
            let Some(t) = state.tasks.get(task) else {
                continue;
            };
            let Some(row) = state.task_row(task, t) else {
                continue;
            };
            if row == TaskRow::InWork {
                work.extend(groups::work(state, task, t, now));
            }
            match row {
                TaskRow::Done => {}
                TaskRow::NotStarted => free.push(Free {
                    person: g.order.iter().any(|p| p.id == task && p.person),
                    task: PageTask {
                        title: groups::title_of(task, t),
                        ..page_task(state, task, t, row, false)
                    },
                }),
                TaskRow::InWork | TaskRow::Blocked => {
                    begun.push(page_task(state, task, t, row, false));
                }
            }
        }
        let lead = lead_of(state, g, now);
        let next = (lead.as_ref())
            // Nothing new starts at a goal that is paused, or before the person's yes (#3035).
            .filter(|l| !l.gone && !free.is_empty() && !state.course_of(g).locks())
            .map(|l| l.agent.clone())
            .filter(|agent| named.insert(agent.clone()));
        let beside = |other: Option<&(&str, Vec<&str>)>| {
            other.is_some_and(|(other, _)| place(other) == place(id))
        };
        let steps = groups::steps(state, all.iter().copied());
        goals.push(Goal {
            id: id.to_string(),
            project: g.project.clone(),
            text: g.words.text.clone(),
            name: groups::name(id, &g.words.text),
            lead,
            person: state.goal_order.iter().any(|p| p.id == *id && p.person),
            up: beside(at.checked_sub(1).and_then(|i| queue.get(i))),
            down: beside(queue.get(at + 1)),
            beside: stands_beside(state, id, !steps.is_empty(), now),
            steps,
            begun,
            work,
            own: groups::own(state, all.iter().copied(), now),
            free,
            next,
        });
    }
    let outside = groups::outside(state, now);
    InOrder { goals, outside }
}
