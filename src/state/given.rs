//! What came of a task given on the board (#1535): the agents started for it and their tasks.
//!
//! The link is the `ref` a tell already has. A `GO` whose `ref` is the board `TASK`'s event id,
//! from the root coordinator or an agent already linked, links its recipient. What a linked agent
//! that was itself started after the `TASK` spawns is linked without a tell. One that was already
//! running passes the work on by tell only, or its other work would show here.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{Event, State};
use crate::event::{BOARD_ACTOR, Known, TaskState};

/// The kind of the tell the board's prompt sends.
pub const BOARD_TASK: &str = "TASK";
/// The kind of the tell that links its recipient.
const PASSES: &str = "GO";
/// How many board tasks are followed at most.
pub const MAX_GIVEN_WORK: usize = 64;

/// One task given on the board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GivenWork {
    pub text: String,
    pub since: DateTime<Utc>,
    #[serde(default)]
    pub agents: BTreeMap<String, Linked>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Linked {
    /// Who linked it: the sender of the tell, or the agent that spawned it.
    pub by: String,
    /// Started after the board task, so everything it does is for it.
    pub is_new: bool,
    /// The tasks it was given for this one.
    #[serde(default)]
    pub tasks: BTreeSet<String>,
}

/// What can be said of the work. `Unlinked` is not `Done`: nothing is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Unlinked,
    Working,
    Done,
    Failed,
}

impl State {
    /// Follows the three events that tie agents and tasks to a board task.
    pub(super) fn follow_given(&mut self, e: &Event, k: &Known) {
        match k {
            Known::MsgSent(m) if e.actor.id == BOARD_ACTOR && m.kind == BOARD_TASK => {
                self.given_work.insert(
                    e.id.clone(),
                    GivenWork {
                        text: m.text.clone(),
                        since: e.ts,
                        agents: BTreeMap::new(),
                    },
                );
            }
            Known::MsgSent(m) if m.kind == PASSES && m.to.starts_with("agent:") => {
                let from = e.actor.id.as_str();
                let Some(work) = self.given_work.get(&m.reference) else {
                    return;
                };
                let may_pass = self.is_root(from) || work.agents.contains_key(from);
                if !may_pass || self.is_root(&m.to) || m.to == from {
                    return;
                }
                let since = work.since;
                let is_new = self
                    .spawns
                    .values()
                    .any(|s| s.request.agent == m.to && s.since >= since);
                self.link(&m.reference.clone(), &m.to.clone(), from, is_new);
            }
            Known::SpawnRequested(d) => {
                // A handoff's replacement goes on with its predecessor's work.
                let from = [Some(e.actor.id.as_str()), d.replaces.as_deref()];
                let found: Vec<(String, String)> = self
                    .given_work
                    .iter()
                    .filter_map(|(id, work)| {
                        let parent = from.iter().flatten().find(|a| {
                            work.agents
                                .get(**a)
                                .is_some_and(|l| l.is_new || d.replaces.as_deref() == Some(**a))
                        })?;
                        Some((id.clone(), parent.to_string()))
                    })
                    .collect();
                for (id, parent) in found {
                    self.link(&id, &d.agent, &parent, true);
                }
            }
            Known::TaskAssigned(a) => {
                let Some(task) = &e.task else { return };
                // Refused by the task's fold: the agent does not hold it.
                if self.tasks.get(task).and_then(|t| t.owner()) != Some(a.agent.as_str()) {
                    return;
                }
                for work in self.given_work.values_mut() {
                    if let Some(linked) = work.agents.get_mut(&a.agent) {
                        linked.tasks.insert(task.clone());
                    }
                }
            }
            _ => {}
        }
    }

    fn link(&mut self, work: &str, agent: &str, by: &str, is_new: bool) {
        // A new agent's task may be assigned before its `GO`.
        let held: BTreeSet<String> = if is_new {
            self.tasks
                .iter()
                .filter(|(_, t)| t.owner_or_finisher() == Some(agent))
                .map(|(id, _)| id.clone())
                .collect()
        } else {
            BTreeSet::new()
        };
        if let Some(work) = self.given_work.get_mut(work) {
            work.agents
                .entry(agent.to_string())
                .or_insert_with(|| Linked {
                    by: by.to_string(),
                    is_new,
                    tasks: held,
                });
        }
    }

    /// `Done` only when at least one linked agent has a task and every linked one's work is
    /// finished: its tasks, or with none of its own, that it passed the work on.
    pub fn outcome_of(&self, work: &GivenWork) -> Outcome {
        if work.agents.is_empty() {
            return Outcome::Unlinked;
        }
        let states = |l: &Linked| {
            l.tasks
                .iter()
                .filter_map(|t| self.tasks.get(t).map(|t| t.state()))
                .collect::<Vec<_>>()
        };
        let all: Vec<TaskState> = work.agents.values().flat_map(states).collect();
        if all
            .iter()
            .any(|s| matches!(s, TaskState::Failed | TaskState::Canceled))
        {
            return Outcome::Failed;
        }
        let waits = work.agents.iter().any(|(id, l)| {
            l.tasks.is_empty() && !work.agents.values().any(|other| &other.by == id)
        });
        if waits || all.is_empty() || !all.iter().all(|s| *s == TaskState::Completed) {
            Outcome::Working
        } else {
            Outcome::Done
        }
    }

    /// An entry stays while its tell is kept, which is while the Inbox lists it, or while work on
    /// it is unfinished. Past the bound the oldest finished goes first.
    pub(super) fn prune_given(&mut self) {
        let gone: Vec<String> = self
            .given_work
            .iter()
            .filter(|(id, w)| !self.mail.contains_key(*id) && self.outcome_of(w) != Outcome::Working)
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            self.given_work.remove(&id);
        }
        while self.given_work.len() > MAX_GIVEN_WORK {
            let Some(id) = self
                .given_work
                .iter()
                .min_by_key(|(_, w)| (self.outcome_of(w) == Outcome::Working, w.since))
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            self.given_work.remove(&id);
        }
    }
}
