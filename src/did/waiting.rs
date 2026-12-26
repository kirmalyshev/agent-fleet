//! Time lost waiting (#2008): the seat-hours in which an agent was up, had a task and stood still,
//! and whom it waited for. A second counts once: for the operator, else CI, else its lead or a
//! reviewer, else nobody the log names. Nothing counts for one whose work has ended.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Days, NaiveDate, NaiveTime, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{AgentState, PrChecks, PrPhase};
use crate::state::{SETTLE_KINDS, WAIT_KINDS};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum On {
    Operator,
    Ci,
    /// Its lead or a reviewer.
    Lead,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Wait {
    pub day: NaiveDate,
    pub on: On,
    /// The agent that waited leads others: with no other reason it waits for their work.
    pub lead: bool,
    pub seconds: u64,
}

#[derive(Debug, Default, Clone)]
struct Seat {
    /// Up and not working since then; `None` while it works, or is down or unknown.
    still: Option<DateTime<Utc>>,
    /// Stood `idle` or `done`, not `blocked`.
    free: bool,
    /// Its last tell was a `DONE`.
    said_done: bool,
    tasks: BTreeSet<String>,
}

#[derive(Debug, Default, Clone)]
struct Pr {
    /// The first agent, no lead, whose tell named it.
    by: Option<String>,
    pending: bool,
    /// Merged or closed.
    over: bool,
}

#[derive(Debug, Default, Clone)]
pub(super) struct Waiting {
    seats: BTreeMap<String, Seat>,
    prs: BTreeMap<(String, u64), Pr>,
    /// Open questions by the id of their event: who asked, and whether the operator.
    cards: BTreeMap<String, (String, bool)>,
    /// What one waits on its lead for, told and not settled: (who, lead).
    told: BTreeSet<(String, String)>,
    leads: BTreeSet<String>,
    lost: BTreeMap<(NaiveDate, On, bool), u64>,
}

/// The seconds of `from..to`, by the UTC day they fall in.
fn by_day(mut from: DateTime<Utc>, to: DateTime<Utc>, mut add: impl FnMut(NaiveDate, u64)) {
    while from < to {
        let day = from.date_naive();
        let next = day
            .checked_add_days(Days::new(1))
            .map_or(to, |d| d.and_time(NaiveTime::MIN).and_utc());
        let end = next.min(to);
        add(day, (end - from).num_seconds() as u64);
        from = end;
    }
}

impl Waiting {
    fn on(&self, agent: &str) -> On {
        let mine = || self.prs.values().filter(|p| p.by.as_deref() == Some(agent));
        let card = |operator: bool| {
            self.cards
                .values()
                .any(|(by, o)| by == agent && *o == operator)
        };
        if card(true) {
            On::Operator
        } else if mine().any(|p| p.pending) {
            On::Ci
        } else if card(false) || self.told.iter().any(|(by, _)| by == agent) {
            On::Lead
        } else {
            On::Unknown
        }
    }

    /// It stands `idle` or `done` after its `DONE`, or with its PRs all merged or closed: the
    /// task was only never closed, and it waits for nobody.
    fn work_ended(&self, agent: &str, seat: &Seat) -> bool {
        let mut mine = self
            .prs
            .values()
            .filter(|p| p.by.as_deref() == Some(agent))
            .peekable();
        seat.free && (seat.said_done || (mine.peek().is_some() && mine.all(|p| p.over)))
    }

    /// Counts what `agent` lost up to `at`, under what it waited for until now. Called before
    /// anything that changes that.
    fn settle(&mut self, agent: &str, at: DateTime<Utc>) {
        let Some(since) = self.seats.get(agent).and_then(|s| {
            let since = s.still?;
            (!s.tasks.is_empty() && since < at).then_some(since)
        }) else {
            return;
        };
        if !self.work_ended(agent, &self.seats[agent]) {
            let on = self.on(agent);
            let lead = self.leads.contains(agent);
            by_day(since, at, |day, s| {
                *self.lost.entry((day, on, lead)).or_default() += s;
            });
        }
        if let Some(seat) = self.seats.get_mut(agent) {
            seat.still = Some(at);
        }
    }

    /// `agent` leads others from `at` on.
    pub(super) fn leads(&mut self, agent: &str, at: DateTime<Utc>) {
        if !self.leads.contains(agent) {
            self.settle(agent, at);
            self.leads.insert(agent.to_string());
        }
    }

    /// The agent's state from `at` on; `None`: it went down.
    pub(super) fn state(&mut self, agent: &str, state: Option<AgentState>, at: DateTime<Utc>) {
        self.settle(agent, at);
        let still = matches!(
            state,
            Some(AgentState::Idle | AgentState::Done | AgentState::Blocked)
        );
        let seat = self.seats.entry(agent.to_string()).or_default();
        seat.still = still.then_some(at);
        seat.free = matches!(state, Some(AgentState::Idle | AgentState::Done));
    }

    /// `task` is `agent`'s from now on, or nobody's.
    pub(super) fn task(&mut self, task: &str, agent: Option<&str>, at: DateTime<Utc>) {
        let had: Vec<String> = self
            .seats
            .iter()
            .filter(|(_, s)| s.tasks.contains(task))
            .map(|(a, _)| a.clone())
            .collect();
        for a in had {
            self.settle(&a, at);
            if let Some(seat) = self.seats.get_mut(&a) {
                seat.tasks.remove(task);
            }
        }
        if let Some(agent) = agent {
            // What it stood until now is counted by what held until now.
            self.settle(agent, at);
            // A seat with no task has nothing to count; its time starts with the task.
            let seat = self.seats.entry(agent.to_string()).or_default();
            if seat.tasks.is_empty() {
                seat.still = seat.still.map(|s| s.max(at));
            }
            seat.tasks.insert(task.to_string());
            // New work: what was over before it says nothing of this.
            seat.said_done = false;
            self.prs
                .retain(|_, p| !(p.over && p.by.as_deref() == Some(agent)));
        }
    }

    pub(super) fn renamed_task(&mut self, from: &str, to: &str) {
        for seat in self.seats.values_mut() {
            if seat.tasks.remove(from) {
                seat.tasks.insert(to.to_string());
            }
        }
    }

    /// An agent's tell names a PR; `lead`: the sender is one.
    pub(super) fn named(
        &mut self,
        repo: &str,
        pr: u64,
        agent: &str,
        lead: bool,
        at: DateTime<Utc>,
    ) {
        if lead {
            return;
        }
        let key = (repo.to_ascii_lowercase(), pr);
        if self.prs.get(&key).is_none_or(|p| p.by.is_none()) {
            self.settle(agent, at);
            self.prs.entry(key).or_default().by = Some(agent.to_string());
        }
    }

    /// What an agent said last: a `DONE` ends its work until it says something else.
    pub(super) fn said(&mut self, agent: &str, kind: &str, at: DateTime<Utc>) {
        self.settle(agent, at);
        if let Some(seat) = self.seats.get_mut(agent) {
            seat.said_done = kind.eq_ignore_ascii_case("DONE");
        }
    }

    pub(super) fn pr_state(
        &mut self,
        repo: &str,
        pr: u64,
        phase: PrPhase,
        checks: Option<PrChecks>,
        at: DateTime<Utc>,
    ) {
        let key = (repo.to_ascii_lowercase(), pr);
        if let Some(by) = self.prs.get(&key).and_then(|p| p.by.clone()) {
            self.settle(&by, at);
        }
        let p = self.prs.entry(key).or_default();
        let open = matches!(phase, PrPhase::Open | PrPhase::Draft);
        p.pending = open && checks == Some(PrChecks::Pending);
        p.over = !open;
        // A merge or a close is the lead's answer to what waited on the PR.
        if let Some(by) = p.by.clone().filter(|_| !open) {
            self.told.retain(|(who, _)| *who != by);
        }
    }

    pub(super) fn merged(&mut self, repo: &str, pr: u64, at: DateTime<Utc>) {
        self.pr_state(repo, pr, PrPhase::Merged, None, at);
    }

    /// A verdict of `lead` on the PR settles what its implementer waits on that lead for, as
    /// `leads` counts it.
    pub(super) fn verdict(&mut self, repo: &str, pr: u64, lead: &str, at: DateTime<Utc>) {
        let key = (repo.to_ascii_lowercase(), pr);
        let Some(by) = self.prs.get(&key).and_then(|p| p.by.clone()) else {
            return;
        };
        self.settle(&by, at);
        self.told.remove(&(by, lead.to_string()));
    }

    pub(super) fn asked(&mut self, id: &str, by: &str, operator: bool, at: DateTime<Utc>) {
        self.settle(by, at);
        self.cards
            .insert(id.to_string(), (by.to_string(), operator));
    }

    /// The question of event `id` was answered or withdrawn.
    pub(super) fn closed(&mut self, id: &str, at: DateTime<Utc>) {
        if let Some((by, _)) = self.cards.get(id).cloned() {
            self.settle(&by, at);
            self.cards.remove(id);
        }
    }

    /// A tell of `from` to `to`; `waits_on`: `to` is a lead and `from` none. A kind that
    /// opens a wait opens one, a kind that settles ends what `to` waits for, from its lead or
    /// from a person.
    pub(super) fn told(
        &mut self,
        from: &str,
        to: &str,
        kind: &str,
        agent: bool,
        waits_on: bool,
        at: DateTime<Utc>,
    ) {
        if SETTLE_KINDS.contains(&kind) {
            let ends = |(who, lead): &(String, String)| who == to && (!agent || lead == from);
            if self.told.iter().any(ends) {
                self.settle(to, at);
                self.told.retain(|w| !ends(w));
            }
        } else if agent && waits_on && WAIT_KINDS.contains(&kind) {
            self.settle(from, at);
            self.told.insert((from.to_string(), to.to_string()));
        }
    }

    /// What `from` had goes on under `to`: a rename, or a successor taking a name.
    pub(super) fn rename(&mut self, from: &str, to: &str, at: DateTime<Utc>) {
        self.settle(from, at);
        if self.leads.remove(from) {
            self.leads.insert(to.to_string());
        }
        if let Some(seat) = self.seats.remove(from) {
            self.seats.insert(to.to_string(), seat);
        }
        let now = |a: &mut String| {
            if a == from {
                *a = to.to_string();
            }
        };
        for p in self.prs.values_mut() {
            p.by.iter_mut().for_each(now);
        }
        self.cards.values_mut().for_each(|(by, _)| now(by));
        self.told = std::mem::take(&mut self.told)
            .into_iter()
            .map(|(mut by, mut lead)| {
                now(&mut by);
                now(&mut lead);
                (by, lead)
            })
            .collect();
    }

    /// What was lost up to `now`, the waits still going included.
    pub(super) fn report(&self, now: DateTime<Utc>) -> Vec<Wait> {
        let mut lost = self.lost.clone();
        for (agent, seat) in &self.seats {
            let Some(since) = seat
                .still
                .filter(|_| !seat.tasks.is_empty() && !self.work_ended(agent, seat))
            else {
                continue;
            };
            let (on, lead) = (self.on(agent), self.leads.contains(agent));
            by_day(since, now, |day, s| {
                *lost.entry((day, on, lead)).or_default() += s;
            });
        }
        lost.into_iter()
            .map(|((day, on, lead), seconds)| Wait {
                day,
                on,
                lead,
                seconds,
            })
            .collect()
    }
}
