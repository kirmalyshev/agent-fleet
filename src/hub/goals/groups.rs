//! The open tasks of "In order" in groups (#3299): in work, and waiting for our own work, per goal;
//! what the fleet waits for outside itself, over all goals and work with none. Lines with one
//! reason come as one. The page sorts nothing and works out no reason.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::agent_id::short as agent_name;
use crate::event::{TaskState, clean_title};
use crate::goal_stands::{TaskWhy, task_stands};
use crate::short_title;
use crate::state::{Blocker, State, Task, TaskRow, TaskWaitKind};

/// Far more than a line of the page: what an agent wrote may be a page long.
const LONGEST: usize = 160;

/// A task that an agent has.
#[derive(Serialize, Debug, PartialEq)]
pub(super) struct Work {
    id: String,
    title: String,
    /// `works`: on this one. `shared`: on this or another of its `of`. `asks`: a question of it
    /// waits for the person. `handed`: in, and waits for the merge. `rests`. `nobody`: who had it
    /// is gone.
    does: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    of: Option<usize>,
}

/// A task that waits.
#[derive(Serialize, Debug, PartialEq)]
pub(super) struct Wait {
    id: String,
    title: String,
    /// Only over all goals, and absent for work with none.
    #[serde(skip_serializing_if = "Option::is_none")]
    goal: Option<String>,
    /// The title of the task before it. What else a wait says stands on the task's own page.
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<DateTime<Utc>>,
    /// When it ends, or is looked at again.
    #[serde(skip_serializing_if = "Option::is_none")]
    until: Option<DateTime<Utc>>,
    /// That time is over, and it still waits.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    past: bool,
    /// Its end in words.
    #[serde(skip_serializing_if = "Option::is_none")]
    ends: Option<String>,
    /// Who looks again: the agent that has the task, else who raised the wait.
    #[serde(skip_serializing_if = "Option::is_none")]
    looks: Option<String>,
}

/// Tasks that wait for the same, the one that waits longest first.
#[derive(Serialize, Debug, PartialEq)]
pub(super) struct Waits {
    /// `task`: another task. `who`: one of the fleet, `who` by name. `not-said`: for whom is not
    /// said. `failed`. `outside`: `who` as it was typed. `time`: for a time alone.
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    who: Option<String>,
    tasks: Vec<Wait>,
}

pub(super) fn title_of(id: &str, task: &Task) -> String {
    short_title::short(&clean_title(&task.title), id)
}

fn cut(words: &str) -> String {
    match words.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", &words[..end]),
        None => words.to_string(),
    }
}

/// Of a task in work. `None`: it waits or has ended.
pub(super) fn work(state: &State, id: &str, task: &Task, now: DateTime<Utc>) -> Option<Work> {
    let (does, agent, of) = match task_stands(state, id, now)? {
        TaskWhy::Done | TaskWhy::OperatorStep { .. } | TaskWhy::Blocked => return None,
        TaskWhy::Operator { .. } => ("asks", task.owner().map(str::to_string), None),
        TaskWhy::Works { agent, .. } => ("works", Some(agent), None),
        TaskWhy::Shared { agent, tasks, .. } => ("shared", Some(agent), Some(tasks)),
        TaskWhy::Between { agent, .. } | TaskWhy::Agent { agent, .. } => {
            ("rests", Some(agent), None)
        }
        TaskWhy::HandedIn { .. } => ("handed", task.owner().map(str::to_string), None),
        TaskWhy::Nobody { last, .. } => ("nobody", last, None),
    };
    Some(Work {
        id: id.into(),
        title: title_of(id, task),
        does,
        agent,
        of,
    })
}

/// By whom it waits for, then as it is sent.
type By = BTreeMap<(&'static str, String), Waits>;

fn wait_on(task: &Task, id: &str, b: &Blocker, now: DateTime<Utc>) -> Wait {
    let until = b.ends();
    Wait {
        id: id.into(),
        title: title_of(id, task),
        goal: None,
        after: None,
        since: Some(b.since),
        until,
        past: until.is_some_and(|at| at < now),
        ends: b.until_words().map(cut),
        looks: until.map(|_| agent_name(task.owner().unwrap_or(&b.by)).to_string()),
    }
}

/// Puts the blocked task `id` where it belongs: `outside` with its goal, or `own`. One that waits
/// for the operator is in neither: the goal's own line says it.
fn put(state: &State, id: &str, task: &Task, now: DateTime<Utc>, own: &mut By, outside: &mut By) {
    let plain = |after: Option<String>| Wait {
        id: id.into(),
        title: title_of(id, task),
        goal: None,
        after,
        since: None,
        until: None,
        past: false,
        ends: None,
        looks: None,
    };
    let add = |to: &mut By, kind, who: Option<String>, wait| {
        // "The Mac's fleet" and "the Mac's fleet" are one.
        let key = who.as_deref().unwrap_or_default().trim().to_lowercase();
        let waits = to.entry((kind, key)).or_insert_with(|| Waits {
            kind,
            who,
            tasks: Vec::new(),
        });
        waits.tasks.push(wait);
    };
    if task.state() == TaskState::Failed {
        return add(own, "failed", None, plain(None));
    }
    if let Some((_, b, kind, who)) = state.blocker_of(id) {
        let wait = wait_on(task, id, b, now);
        let on = b.owner.as_deref().map(str::trim);
        let before = on.and_then(|on| {
            let on = state.renamed_to(on).map_or(on, String::as_str);
            Some((on, state.tasks.get(on)?))
        });
        let with_goal = |wait: Wait| Wait {
            goal: state.goal_of(task).map(str::to_string),
            ..wait
        };
        match (kind, before) {
            (TaskWaitKind::Operator, _) => {}
            (TaskWaitKind::Outside, _) => add(outside, "outside", who, with_goal(wait)),
            // Nobody has to act, and it has a time: that is what it waits for.
            (TaskWaitKind::NotSaid, _) if wait.until.is_some() => {
                add(outside, "time", None, with_goal(wait));
            }
            (TaskWaitKind::NotSaid, _) => add(own, "not-said", None, wait),
            (TaskWaitKind::Inside, Some((on, t))) => {
                let after = Some(title_of(on, t));
                add(own, "task", None, Wait { after, ..wait });
            }
            (TaskWaitKind::Inside, None) => add(own, "who", who, wait),
        }
        return;
    }
    let before = task.blocked_by.iter().find(|on| {
        let t = state.tasks.get(*on);
        t.is_none_or(|t| !t.state().is_terminal())
    });
    if let Some(on) = before {
        let named = state.tasks.get(on).map(|t| title_of(on, t));
        let after = named.unwrap_or_else(|| short_title::short("", on));
        add(own, "task", None, plain(Some(after)));
    }
}

/// The longest wait first, in a line and among them; what has no time comes last.
fn sorted(by: By) -> Vec<Waits> {
    let since = |w: &Wait| (w.since.is_none(), w.since);
    let mut all: Vec<Waits> = by.into_values().collect();
    for waits in &mut all {
        waits.tasks.sort_by_key(since);
    }
    all.sort_by_key(|w| w.tasks.first().map(since));
    all
}

/// What the tasks `ids` of one goal wait for that is ours.
pub(super) fn own<'a>(
    state: &State,
    ids: impl Iterator<Item = &'a str>,
    now: DateTime<Utc>,
) -> Vec<Waits> {
    let (mut own, mut outside) = (By::new(), By::new());
    for id in ids {
        if let Some(t) = state.tasks.get(id)
            && state.task_row(id, t) == Some(TaskRow::Blocked)
        {
            put(state, id, t, now, &mut own, &mut outside);
        }
    }
    sorted(own)
}

/// What the operator has to do for the tasks `ids`, in the words of who raised it, where no open
/// question says it: nothing on top of the page shows these.
pub(super) fn steps<'a>(
    state: &State,
    ids: impl Iterator<Item = &'a str>,
    now: DateTime<Utc>,
) -> Vec<String> {
    ids.filter_map(|id| match task_stands(state, id, now)? {
        TaskWhy::OperatorStep { blocker } => state.blockers.get(&blocker).map(|b| cut(&b.what)),
        _ => None,
    })
    .collect()
}

/// What every open task waits for outside the fleet, over all goals and work with none.
pub(super) fn outside(state: &State, now: DateTime<Utc>) -> Vec<Waits> {
    let (mut own, mut outside) = (By::new(), By::new());
    for (id, t) in &state.tasks {
        if state.task_row(id, t) == Some(TaskRow::Blocked) {
            put(state, id, t, now, &mut own, &mut outside);
        }
    }
    sorted(outside)
}

/// The goal's short name: its id in words, as `goal:sell-bread-online` reads "Sell bread online".
/// An id that says nothing (one word, a number) leaves it to the goal's own words.
pub(super) fn name(id: &str, words: &str) -> String {
    let slug = id.strip_prefix("goal:").unwrap_or(id);
    let parts: Vec<&str> = slug.split('-').filter(|p| !p.is_empty()).collect();
    let says = |p: &&&str| p.chars().filter(|c| c.is_alphabetic()).count() > 1;
    if parts.iter().filter(says).count() < 2 {
        return short_title::short(words, id);
    }
    let said = parts.join(" ");
    let mut letters = said.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    short_title::short(&first.chain(letters).collect::<String>(), id)
}
