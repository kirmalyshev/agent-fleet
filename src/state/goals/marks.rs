//! What is worked out about goals and never stored: the counts, what waits for the person, and the
//! marks. The list, one goal, the terminal and `doctor` all ask here, so they cannot differ.

// Read by the commands and the board, which come in the steps after the readers (#2130).
#![allow(dead_code)]

use super::*;

/// A goal that has not moved for this long does not move.
pub const STILL_AFTER: chrono::Duration = chrono::Duration::hours(72);

/// `on` of a wait that is for the person.
pub const OPERATOR: &str = "operator";

/// Where a task stands in its goal's numbers: the first rule that fits, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskRow {
    Done,
    Blocked,
    InWork,
    NotStarted,
}

/// `done`, `blocked`, `in_work` and `not_started` add up to all of a goal's tasks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub done: usize,
    pub blocked: usize,
    pub in_work: usize,
    pub not_started: usize,
}

/// Why a goal's lead does not answer for it now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoLead {
    /// It was never given to one.
    Nobody,
    /// Retired, or down `GONE_AFTER` with nobody in its place.
    Gone,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Marks {
    pub no_lead: Option<NoLead>,
    pub does_not_move: bool,
}

impl Goal {
    /// Whether an open task under this goal waits for the lead to look at it since the words
    /// changed. A task put under the goal counts as looked at for the version of that day.
    pub fn not_looked(&self, task: &Task) -> bool {
        let (current, lead) = (self.words.version, self.answers.lead());
        !task.state().is_terminal()
            && task.goal.as_ref().is_some_and(|on| {
                let looked = on.looked.as_ref();
                on.since < current
                    && !looked.is_some_and(|l| l.version == current && Some(l.by.as_str()) == lead)
            })
    }
}

impl State {
    /// The goal the work of `task` is under; `None`: no goal. A goal that ended leaves its open
    /// tasks as work with no goal, and a reopening brings them back.
    pub fn goal_of<'a>(&self, task: &'a Task) -> Option<&'a str> {
        let id = task.goal.as_ref()?.goal.as_str();
        let goal = self.goals.get(id)?;
        (!goal.phase.ended() || task.state().is_terminal()).then_some(id)
    }

    /// `None`: a cancelled task is not counted.
    pub fn task_row(&self, id: &str, task: &Task) -> Option<TaskRow> {
        match task.state() {
            TaskState::Canceled => return None,
            TaskState::Completed => return Some(TaskRow::Done),
            TaskState::Failed => return Some(TaskRow::Blocked),
            _ => {}
        }
        let waits = |on: &String| self.tasks.get(on).is_none_or(|t| !t.state().is_terminal());
        let blocked = task.blocked_by.iter().any(waits) || self.holding(id).next().is_some();
        Some(if blocked {
            TaskRow::Blocked
        } else if task.owner().is_some() {
            TaskRow::InWork
        } else {
            TaskRow::NotStarted
        })
    }

    fn tasks_of<'a>(&'a self, goal: &'a str) -> impl Iterator<Item = (&'a String, &'a Task)> {
        (self.tasks.iter()).filter(move |(_, t)| self.goal_of(t) == Some(goal))
    }

    pub fn goal_counts(&self, goal: &str) -> Counts {
        let mut c = Counts::default();
        for (id, task) in self.tasks_of(goal) {
            match self.task_row(id, task) {
                Some(TaskRow::Done) => c.done += 1,
                Some(TaskRow::Blocked) => c.blocked += 1,
                Some(TaskRow::InWork) => c.in_work += 1,
                Some(TaskRow::NotStarted) => c.not_started += 1,
                None => {}
            }
        }
        c
    }

    /// The goals of the operator's open questions, one item a question; `None`: with no goal.
    pub fn operator_questions(&self) -> impl Iterator<Item = Option<&str>> {
        (self.asks.values())
            .filter_map(|a| self.operators_open(a))
            .map(|a| {
                let task = a.task.as_ref().and_then(|t| self.tasks.get(t));
                task.and_then(|t| self.goal_of(t))
            })
    }

    /// What waits for the person on one goal, beside its task numbers: open questions of its
    /// tasks, and `goal_asks_operator`.
    pub fn goal_waits_for_operator(&self, goal: &str) -> usize {
        let questions = self.operator_questions().filter(|g| *g == Some(goal));
        questions.count() + self.goals.get(goal).map_or(0, Self::goal_asks_operator)
    }

    /// What a goal itself asks of the person: a proposal to close, a change asked for, and its
    /// waits on the operator.
    pub fn goal_asks_operator(g: &Goal) -> usize {
        usize::from(matches!(g.phase, GoalPhase::Closing(_)))
            + usize::from(!g.asked.is_none())
            + g.waits.values().filter(|w| w.on == OPERATOR).count()
    }

    /// The Inbox number: what waits on every goal, and the questions with no goal.
    pub fn waits_for_operator(&self) -> usize {
        let goals = self.goals.keys();
        let no_goal = self.operator_questions().filter(Option::is_none).count();
        goals
            .map(|g| self.goal_waits_for_operator(g))
            .sum::<usize>()
            + no_goal
    }

    /// The version the lead works to, when a newer one is current.
    pub fn goal_works_to(&self, goal: &str) -> Option<u32> {
        let g = self.goals.get(goal)?;
        match g.answers {
            Answers::Confirmed { version, .. } if version < g.words.version => Some(version),
            _ => None,
        }
    }

    /// The open tasks of a goal that its lead has not looked at since the words changed. A task
    /// put under the goal counts as looked at for the version of that day.
    pub fn goal_not_looked<'a>(&'a self, goal: &'a str) -> Vec<&'a str> {
        let Some(g) = self.goals.get(goal) else {
            return Vec::new();
        };
        (self.tasks_of(goal))
            .filter(|(_, t)| g.not_looked(t))
            .map(|(id, _)| id.as_str())
            .collect()
    }

    /// Whether `agent` is gone: retired, or down `GONE_AFTER` with nobody in its place. Judged
    /// on who runs its work now, so one handed over is not gone, nor one whose replacement is
    /// still to come up. The one meaning for a lead and for who else had work on a goal.
    /// `None`: it is not. Gone holds
    /// the time it went, or nothing where the log has none.
    pub fn agent_gone(&self, agent: &str, now: DateTime<Utc>) -> Option<Option<DateTime<Utc>>> {
        use crate::presence::Life;
        let agent = &*self.running_now(agent);
        if self.handoff_under_way(agent, now) {
            return None;
        }
        match self.life(agent, now) {
            Life::Up | Life::Retiring | Life::Requested { .. } => None,
            Life::Retired => {
                let retires = self.retires.values();
                let retired = retires.filter(|r| r.request.agent == agent && r.removed());
                Some(retired.map(|r| r.since).max())
            }
            Life::Down { since } | Life::Gone { since } => {
                (now - since >= GONE_AFTER).then_some(Some(since))
            }
            // Booting, or nothing remembers it.
            Life::Unknown => self.spawn_of(agent).is_none().then_some(None),
        }
    }

    /// The marks of a goal that is being worked for: an ended or proposed one has none.
    pub fn goal_marks(&self, goal: &str, now: DateTime<Utc>) -> Marks {
        let worked = self
            .goals
            .get(goal)
            .filter(|g| matches!(g.phase, GoalPhase::Open | GoalPhase::Closing(_)));
        let Some(g) = worked else {
            return Marks::default();
        };
        let no_lead = match g.answers.lead() {
            None => Some(NoLead::Nobody),
            Some(lead) => self.agent_gone(lead, now).map(|_| NoLead::Gone),
        };
        Marks {
            no_lead,
            // A pause is somebody's choice (#3035): it stands still on purpose.
            does_not_move: !matches!(self.course_of(g), Course::Paused { .. })
                && now - g.moved >= STILL_AFTER,
        }
    }

    /// Where an open goal stands in a list: what waits for the person first, then a new goal, then
    /// one that needs a look. `waits` is its `goal_waits_for_operator`.
    pub fn goal_rank(waits: usize, g: &Goal, marks: Marks) -> u8 {
        if waits > 0 {
            0
        } else if g.phase == GoalPhase::Proposed {
            1
        } else if marks.does_not_move || marks.no_lead.is_some() {
            2
        } else {
            3
        }
    }

    /// The projects of the goals page and of the Rules: those of `open`, the projects of the open
    /// goals in the order these stand in, then by name those with work under no goal, a goal that
    /// ended or a proposal. One whose only news is an open question has nothing to show there.
    pub fn projects_shown<'a>(&'a self, open: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
        let mut out: Vec<&str> = Vec::new();
        for project in open {
            if !out.contains(&project) {
                out.push(project);
            }
        }
        let ended = (self.goals.values()).filter(|g| g.phase.ended());
        let made = (self.proposals.values()).filter(|p| p.state == WorkProposalState::Made);
        let no_goal =
            (self.tasks.values()).filter(|t| !t.state().is_terminal() && self.goal_of(t).is_none());
        let rest: BTreeSet<&str> = (ended.map(|g| &*g.project))
            .chain(made.map(|p| &*p.project))
            .chain(no_goal.map(|t| &*t.project))
            .collect();
        let rest = rest.into_iter().filter(|p| !out.contains(p));
        let rest: Vec<&str> = rest.collect();
        out.extend(rest);
        out
    }

    /// Who a goal can be given to: the leads that are up.
    pub fn leads_up(&self, now: DateTime<Utc>) -> Vec<String> {
        let up = |agent: &str| self.life(agent, now) == crate::presence::Life::Up;
        let leads = self.roles.iter().filter(|(_, r)| is_lead_level(r.level));
        leads
            .filter(|(agent, _)| up(agent))
            .map(|(agent, _)| agent.clone())
            .collect()
    }

    /// Whether `agent` is a lead that started `GONE_AFTER` ago or more and answers for no goal.
    pub fn lead_without_goal(&self, agent: &str, now: DateTime<Utc>) -> bool {
        let lead = (self.roles.get(agent)).is_some_and(|r| is_lead_level(r.level));
        lead && (self.agents.get(agent)).is_some_and(|a| now - Self::ulid_ts(&a.life) >= GONE_AFTER)
            && !(self.goals.values()).any(|g| {
                !g.phase.ended() && (g.answers.lead()).is_some_and(|l| self.running_now(l) == agent)
            })
    }
}
