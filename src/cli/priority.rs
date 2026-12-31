//! `agent-fleet priority` (#2823 part 9): what the queues go by, and the spawns that wait.

use serde::Serialize;

use crate::priority;
use crate::state::State;

/// `agent-fleet priority`: the order itself, and the spawns that wait in it.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Listed {
    pub tasks: Vec<ListedTask>,
    pub queued: Vec<ListedSpawn>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ListedTask {
    pub goal_no: usize,
    pub task: String,
    pub title: String,
    pub owner: Option<String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ListedSpawn {
    pub host: String,
    pub id: String,
    pub target: String,
}

pub fn listed(s: &State, now: chrono::DateTime<chrono::Utc>) -> Listed {
    let mut tasks: Vec<(usize, ListedTask)> = priority::places(s)
        .into_iter()
        .filter_map(|(id, (at, goal_no))| {
            let t = s.tasks.get(id)?;
            let task = ListedTask {
                goal_no,
                task: id.to_string(),
                title: crate::event::clean_title(&t.title),
                owner: t.owner().map(str::to_string),
            };
            Some((at, task))
        })
        .collect();
    tasks.sort_by_key(|(at, _)| *at);
    let hosts: std::collections::BTreeSet<&str> =
        s.queued.values().map(|q| q.request.host.as_str()).collect();
    let queued = hosts
        .into_iter()
        .flat_map(|host| {
            let waiting = crate::queued::ordered(s, host, now);
            waiting.into_iter().filter(|(_, q)| q.phase.open())
        })
        .map(|(id, q)| ListedSpawn {
            host: q.request.host.clone(),
            id: id.clone(),
            target: q.request.target.clone(),
        })
        .collect();
    Listed {
        tasks: tasks.into_iter().map(|(_, t)| t).collect(),
        queued,
    }
}

pub fn render(l: &Listed) -> String {
    let mut out = String::from(
        "The queues go by: a merge gate, what has waited 30 minutes, reviewers, this order, age.\n",
    );
    if l.tasks.is_empty() {
        out += "No goal has an open task: everything goes by age.\n";
    }
    for (n, t) in l.tasks.iter().enumerate() {
        let owner = t.owner.as_deref().map_or("nobody", crate::agent_id::short);
        out += &format!(
            "{:>3}  goal {:<3} {}  {}  ({owner})\n",
            n + 1,
            t.goal_no,
            t.task,
            t.title
        );
    }
    if !l.queued.is_empty() {
        out += "\nQueued spawns, the next first:\n";
    }
    for q in &l.queued {
        out += &format!("  {}  {}  {}\n", q.host, q.target, q.id);
    }
    out
}
