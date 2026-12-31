//! Work nobody holds, for a lead that has been free for `FREE_FOR` (#2576): which task each such
//! lead could be given, and why that one. Pure; it gives nothing and orders nothing.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use chrono::{DateTime, Duration, Utc};

use super::{FITS, Lead, Status, for_work, leads, load, name};
use crate::event::{Level, TaskState};
use crate::fleet_config::LeadLimits;
use crate::presence::Life;
use crate::priority;
use crate::state::{ANSWERS_KEPT, GoalPhase, State, Task};

/// How long a lead is free before work is offered to it.
const FREE_FOR: Duration = Duration::minutes(30);
/// A task created or released this short ago is still being given away.
const GIVING: Duration = Duration::minutes(2);
/// A task nobody moved this long is not offered: it is counted, to give or close.
pub const OLD: Duration = Duration::days(14);

#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    pub lead: String,
    pub free_for: Duration,
    pub task: String,
    /// The title the offer may quote (`Task::own_title`).
    pub said: Option<String>,
    /// Why this task, in words: its goal, what of the lead's it matches.
    pub why: String,
    /// The number of its goal in the order of goals (#2576), when it is next there.
    pub goal_no: Option<usize>,
}

impl Offer {
    pub fn text(&self) -> String {
        let free = format!(
            "{} has been free for {}",
            name(&self.lead),
            super::span(self.free_for)
        );
        let (task, why) = (&self.task, &self.why);
        let title = (self.said.as_ref()).map_or(String::new(), |t| format!(" \"{t}\""));
        let what = match self.goal_no {
            Some(n) => format!(". Next in the order: {task}{title}, goal {n} ({why})"),
            None => format!(", and nobody holds {task}{title} ({why})"),
        };
        format!(
            "{free}{what}. Will you give it? `agent-fleet task add {task} --to {}`",
            self.lead
        )
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Offers {
    /// One lead and one task each, the longest free lead first.
    pub offers: Vec<Offer>,
    /// Tasks nobody holds that nobody moved for `OLD`.
    pub old: usize,
    /// No host has room for another agent: what is offered cannot start now.
    pub no_room: bool,
}

/// When an ownerless task last moved.
fn moved(t: &Task) -> DateTime<Utc> {
    t.released_at().map_or(t.since, |at| at.max(t.since))
}

/// Whether `owner` is not coming back by itself: down an hour or retired. One lost with its
/// multiplexer is brought back for as long as the log says.
fn gone(s: &State, owner: &str, now: DateTime<Utc>) -> bool {
    if s.agents.lost_until(owner, now).is_some() {
        return false;
    }
    match s.life(owner, now) {
        Life::Gone { .. } | Life::Retired => true,
        Life::Unknown => !s.agents.may_be_remembered(owner, now),
        Life::Up | Life::Retiring | Life::Requested { .. } | Life::Down { .. } => false,
    }
}

/// The open tasks nobody holds and nothing says to leave: no blocker, unfinished dependency,
/// open question, wait for input, spawn under way or goal that is not being worked on.
fn unheld(s: &State, now: DateTime<Utc>) -> Vec<(&str, &Task)> {
    let spawning: BTreeSet<String> = s
        .spawns
        .values()
        .filter(|sp| matches!(s.life(&sp.request.agent, now), Life::Requested { .. }))
        .filter_map(|sp| Some(crate::state::task_id(&sp.request.repo, sp.request.issue?)))
        .collect();
    s.tasks
        .iter()
        .map(|(id, t)| (id.as_str(), t))
        .filter(|(id, t)| {
            let free = match t.state() {
                TaskState::Submitted => true,
                TaskState::Working => {
                    t.owner().is_none() && t.owner_or_last_owner().is_none_or(|o| gone(s, o, now))
                }
                _ => false,
            };
            free && now - moved(t) >= GIVING
                && !spawning.contains(*id)
                && s.holding(id).next().is_none()
                && !t
                    .blocked_by
                    .iter()
                    .any(|d| s.tasks.get(d).is_none_or(|d| !d.state().is_terminal()))
                && !s
                    .asks
                    .values()
                    .filter_map(|a| a.open())
                    .any(|a| a.task.as_deref() == Some(*id))
                && !t.goal.as_ref().is_some_and(|g| {
                    s.goals.get(&g.goal).is_some_and(|g| {
                        !matches!(g.phase(), GoalPhase::Open | GoalPhase::Proposed)
                    })
                })
        })
        .collect()
}

/// Since when nothing has waited on `lead`, as far back as the log keeps waits.
fn free_since(s: &State, lead: &str, now: DateTime<Utc>) -> DateTime<Utc> {
    let ended = s.lead_load.waits.iter().filter(|w| w.lead == lead);
    ended
        .filter_map(|w| w.ended)
        .chain(s.roles.get(lead).map(|r| r.since))
        .max()
        .unwrap_or(now)
        .max(now - ANSWERS_KEPT)
}

/// Whether work may be offered to `l`: a lead below the root that can read, `free` by the rule
/// of `leads` for all of `FREE_FOR`.
fn takes(s: &State, l: &Lead, now: DateTime<Utc>) -> bool {
    let level = s.roles.get(&l.id).map(|r| r.level);
    matches!(level, Some(Level::DomainLead | Level::ImplementationLead))
        && !s.is_root(&l.id)
        && !s.stopped_on_account(&l.id)
        && !crate::state::limited(s, &l.id, now)
        && l.status == Status::Free
        && now - free_since(s, &l.id, now) >= FREE_FOR
        && (0..=FREE_FOR.num_minutes() / 5).all(|i| {
            load(s, &l.id, now - Duration::minutes(5 * i))
                .waiting
                .is_empty()
        })
}

/// The tasks nobody holds that are not too old to give.
pub(crate) fn unheld_now(s: &State, now: DateTime<Utc>) -> Vec<(&str, &Task)> {
    let mut tasks = unheld(s, now);
    tasks.retain(|(_, t)| now - moved(t) < OLD);
    tasks
}

/// One task a lead could be given.
pub(crate) struct Ranked {
    pub task: String,
    pub title: String,
    /// The title a message may quote.
    pub said: Option<String>,
    /// `None`: only its date speaks for it.
    pub why: Option<String>,
    /// The part of `why` that has nothing of the title: its goal.
    goal_no: Option<usize>,
}

/// The work of `l`'s repositories among `tasks`, the one to give first ahead: on an open goal, its own
/// goals before others', each in the order of goals and tasks (#2576); then work on no goal, what
/// matches the lead's domain or areas first, then the newest.
pub(crate) fn ranked(s: &State, l: &Lead, tasks: &[(&str, &Task)]) -> Vec<Ranked> {
    let places = priority::places(s);
    let in_repos = |id: &str, t: &Task| {
        let linked = t.url.as_deref().unwrap_or_default().to_lowercase();
        l.repos.iter().any(|r| {
            t.project
                .eq_ignore_ascii_case(crate::state::task_project(r))
                || id.starts_with(&format!("task:{}/", crate::state::task_project(r)))
                || linked.starts_with(&format!("https://github.com/{}/", r.to_lowercase()))
        })
    };
    let mut all: Vec<_> = tasks
        .iter()
        .filter(|(id, t)| in_repos(id, t))
        .map(|(id, t)| {
            let goal = t
                .goal
                .as_ref()
                .and_then(|g| s.goals.get(&g.goal))
                .filter(|g| *g.phase() == GoalPhase::Open);
            let fit = for_work(s, std::slice::from_ref(l), None, &t.title)
                .pop()
                .map(|m| (m.domain, m.score, m.why.join("; ")));
            let place = goal.and(places.get(id));
            let own = goal
                .and_then(|g| g.answers().lead())
                .is_some_and(|lead| s.current(lead) == l.id);
            let key = (
                goal.is_some(),
                own,
                place.map(|p| Reverse(p.0)),
                fit.as_ref().map(|f| (f.0, f.1)),
                moved(t),
            );
            let on_goal = goal.map(|g| format!("on goal \"{}\"", g.words.text));
            let said = t.own_title(id).map(str::to_string);
            // What matched a stranger's title is that title's words, so it is not told.
            let why = match (&said, fit) {
                (Some(_), fit) => {
                    let mut why: Vec<String> = on_goal.into_iter().collect();
                    why.extend(fit.map(|f| f.2));
                    (!why.is_empty()).then(|| why.join("; "))
                }
                (None, fit) => on_goal.or_else(|| fit.map(|_| FITS.to_string())),
            };
            let one = Ranked {
                task: id.to_string(),
                title: t.title.clone(),
                said,
                why,
                goal_no: place.map(|p| p.1),
            };
            (key, one)
        })
        .collect();
    all.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.task.cmp(&b.1.task)));
    all.into_iter().map(|(_, one)| one).collect()
}

/// What to offer now. A lead in `told` was offered something in this free stretch, and a task in
/// `taken` to somebody: neither is offered again.
pub fn offers(
    s: &State,
    limits: &dyn Fn(Option<&str>) -> LeadLimits,
    told: &BTreeSet<String>,
    taken: &BTreeSet<String>,
    now: DateTime<Utc>,
) -> Offers {
    let (old, mut tasks): (Vec<_>, Vec<_>) = unheld(s, now)
        .into_iter()
        .partition(|(_, t)| now - moved(t) >= OLD);
    tasks.retain(|(id, _)| !taken.contains(*id));
    let mut free: Vec<Lead> = leads(s, None, limits, now)
        .into_iter()
        .filter(|l| !told.contains(&l.id) && takes(s, l, now))
        .collect();
    free.sort_by_key(|l| free_since(s, &l.id, now));
    let mut offers = Vec::new();
    for l in free {
        let Some(first) = ranked(s, &l, &tasks).into_iter().next() else {
            continue;
        };
        let (task, said, goal_no) = (first.task, first.said, first.goal_no);
        let why = (first.why).unwrap_or_else(|| "the newest in its repositories".into());
        tasks.retain(|(id, _)| *id != task);
        offers.push(Offer {
            free_for: now - free_since(s, &l.id, now),
            lead: l.id,
            task,
            said,
            why,
            goal_no,
        });
    }
    Offers {
        offers,
        old: old.len(),
        no_room: false,
    }
}
