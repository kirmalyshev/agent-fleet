//! What came of a task given on the board (#1535): the agents started for it and their tasks.
//!
//! The link is the `ref` a tell already has. A `GO` whose `ref` is the board `TASK`'s event id,
//! or the `press:` ref that `TASK` carries (#1971),
//! from the root coordinator or an agent already linked, links its recipient. What a linked agent
//! that was itself started after the `TASK` spawns is linked without a tell. One that was already
//! running passes the work on by tell only, or its other work would show here.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Event, State};
use crate::event::{BOARD_ACTOR, Known, TaskState};

/// The kind of the tell the board's prompt sends.
pub const BOARD_TASK: &str = "TASK";
/// The kind of the tell that links its recipient.
pub(crate) const PASSES: &str = "GO";
/// The reports that come all day and touch no task and no board work, nine events in ten:
/// `finished_at` is not worked out after them. A type not named here is worked out.
const PASSED_OVER: [&str; 12] = [
    "agent.seen",
    "agent.state",
    "agent.tools",
    "agent.usage",
    "agent.signal",
    "agent.quota",
    "host.health",
    "worktree.state",
    "worktree.procs",
    "tokens.used",
    "msg.delivered",
    "msg.read",
];
/// The kind of the tell that reports on a given task, with words (#1902, #2884).
pub const ANSWERS: &str = "DONE";
/// The kinds an agent says with that its work is done (#2951).
const RESULTS: [&str; 2] = ["DONE", "READY"];
/// How long such a report may be, in characters: what was done, the links, what was not checked.
pub const MAX_REPORT: usize = 2000;
/// How long a board task that lists nowhere any more is kept for its report (#2884). A chat's
/// has no such end.
pub const REPORT_KEPT: Duration = Duration::days(7);
/// How long the board shows a report.
pub const ANSWER_SHOWN: Duration = Duration::days(1);
/// How the `ref` of a `TASK` from a chat starts (#2192).
pub const CHAT_REF: &str = "chat:";
/// How many board tasks are followed at most, and as many from chats beside them.
pub const MAX_GIVEN_WORK: usize = 64;

/// Where a task from the board stands, but for what its agents' tasks say (#1902).
///
/// | from \ move | link an agent | answer |
/// |---|---|---|
/// | `Open` | `Open` | `Answered` |
/// | `Answered` | refused | refused |
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum GivenPhase {
    /// What came of it is what its agents' tasks say.
    #[default]
    Open,
    /// The coordinator reported on it, once: the first report stands.
    Answered {
        words: String,
        at: DateTime<Utc>,
        /// Who reported, kept for `setup`'s test alone: its card is that coordinator's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
}

enum Move {
    Link,
    Answer {
        words: String,
        at: DateTime<Utc>,
        by: Option<String>,
    },
}

impl GivenPhase {
    fn is_open(&self) -> bool {
        *self == Self::Open
    }

    fn next(&self, m: Move) -> Option<Self> {
        match (self, m) {
            (Self::Open, Move::Link) => Some(Self::Open),
            (Self::Open, Move::Answer { words, at, by }) => Some(Self::Answered { words, at, by }),
            (Self::Answered { .. }, _) => None,
        }
    }
}

/// What the chat id of `setup`'s own test starts with (#2151): by it the test is told from work
/// of a person.
pub(crate) const SETUP_TEST_CHAT: &str = "setuptest";

impl GivenWork {
    /// Whether this is `setup`'s test of the fleet.
    pub(crate) fn is_setup_test(&self) -> bool {
        let id = self.chat.as_deref().and_then(|c| c.rsplit('/').next());
        id.is_some_and(|id| id.starts_with(SETUP_TEST_CHAT))
    }
}

/// One task given on the board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GivenWork {
    pub text: String,
    pub since: DateTime<Utc>,
    #[serde(default)]
    pub agents: BTreeMap<String, Linked>,
    /// The `ref` of the `TASK` itself: a `GO` may name the work by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub press: Option<String>,
    /// Since when the work reads `Done` (#1971); none again once it goes on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "GivenPhase::is_open")]
    pub phase: GivenPhase,
    /// The chat that handed it in (#2192); none for a task from the board. Its `answer` is the
    /// report, taken once from the root coordinator, also after agents took it on. It approves
    /// nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    /// Since when a board task with agents is kept for its report alone: its tell is gone and
    /// its work at rest (#2884). It takes no more agents or tasks and no list shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits_since: Option<DateTime<Utc>>,
}

impl GivenWork {
    /// Whether only its report is still to come.
    pub fn waits_for_report(&self) -> bool {
        self.waits_since.is_some() && self.phase.is_open()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Linked {
    /// Who linked it: the sender of the tell, or the agent that spawned it.
    pub by: String,
    /// Started after the board task, so everything it does is for it.
    pub is_new: bool,
    /// Its id went to another agent after its work was finished: nothing more counts here.
    #[serde(default)]
    pub ended: bool,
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
    Answered,
}

impl State {
    /// The card `setup`'s test `task` ends in: the ask its report names, raised after the task
    /// by the coordinator who reported; a report folded by an older hub names no reporter, so
    /// then by the coordinator.
    pub(crate) fn test_card<'a>(&self, task: &str, work: &'a GivenWork) -> Option<&'a str> {
        let GivenPhase::Answered { words, by, .. } = &work.phase else {
            return None;
        };
        let card = words.trim();
        let ask = self.asks.get(card)?.ask();
        // Ids are ULIDs, so a card raised later sorts after the task.
        let by = by.as_deref().or_else(|| self.coordinator());
        let is_it = work.is_setup_test() && card > task && by == Some(&ask.by);
        is_it.then_some(card)
    }

    /// Follows the three events that tie agents and tasks to a board task.
    pub(super) fn follow_given(&mut self, e: &Event, k: &Known) {
        match k {
            Known::MsgSent(m)
                if m.kind == BOARD_TASK
                    && (e.actor.id == BOARD_ACTOR || chat_of(e, &m.reference).is_some()) =>
            {
                self.given_work.insert(
                    e.id.clone(),
                    GivenWork {
                        text: m.text.clone(),
                        since: e.ts,
                        agents: BTreeMap::new(),
                        press: Some(m.reference.clone()).filter(|r| r.starts_with("press:")),
                        finished_at: None,
                        phase: GivenPhase::Open,
                        chat: chat_of(e, &m.reference),
                        waits_since: None,
                    },
                );
            }
            Known::MsgSent(m) if m.to == BOARD_ACTOR => {
                if self.refuses_board_answer(e).is_some() {
                    return;
                }
                let (words, at) = (m.text.trim().to_string(), e.ts);
                let Some(id) = self.given_named(&m.reference).map(|(id, _)| id.clone()) else {
                    return;
                };
                if let Some(work) = self.given_work.get_mut(&id)
                    && let by = work.is_setup_test().then(|| e.actor.id.clone())
                    && let Some(next) = work.phase.next(Move::Answer { words, at, by })
                {
                    work.phase = next;
                }
            }
            Known::MsgSent(m) if m.kind == PASSES && m.to.starts_with("agent:") => {
                let from = e.actor.id.as_str();
                let Some((id, work)) = self.given_named(&m.reference) else {
                    return;
                };
                let may_pass = self.is_root(from) || work.agents.contains_key(from);
                if !may_pass || self.is_root(&m.to) || m.to == from {
                    return;
                }
                let (id, since) = (id.clone(), work.since);
                // A replacement started since is its predecessor going on, not a new agent.
                let is_new = self.spawns.values().any(|s| {
                    s.request.agent == m.to && s.since >= since && s.request.replaces.is_none()
                });
                self.link(&id, &m.to.clone(), from, is_new);
            }
            Known::SpawnRequested(d) => match d.replaces.as_deref() {
                // A handoff's replacement goes on as the one it replaces did.
                Some(replaces) => {
                    let replaced = self.replaced_agent(replaces).to_string();
                    let found: Vec<(String, bool)> = self
                        .given_work
                        .iter()
                        .filter_map(|(id, work)| {
                            let old = work.agents.get(&replaced).filter(|l| !l.ended)?;
                            Some((id.clone(), old.is_new))
                        })
                        .collect();
                    for (id, is_new) in found {
                        self.link(&id, &d.agent, &replaced, is_new);
                    }
                }
                None => {
                    // `re`: the retry of a queued spawn, so its agent was not up before.
                    self.spawned_again(&d.agent, e.re.is_some());
                    let by = e.actor.id.as_str();
                    let found: Vec<String> = self
                        .given_work
                        .iter()
                        .filter(|(_, w)| w.agents.get(by).is_some_and(|l| l.is_new && !l.ended))
                        .map(|(id, _)| id.clone())
                        .collect();
                    for id in found {
                        self.link(&id, &d.agent, by, true);
                    }
                }
            },
            Known::TaskAssigned(a) => {
                let Some(task) = &e.task else { return };
                // Refused by the task's fold: the agent does not hold it.
                if self.tasks.get(task).and_then(|t| t.owner()) != Some(a.agent.as_str()) {
                    return;
                }
                for work in self.given_work.values_mut() {
                    // The report closes the set of tasks, a board task's and a chat's alike;
                    // those in it are followed on.
                    if work.waits_for_report() || !work.phase.is_open() {
                        continue;
                    }
                    if let Some(linked) = work.agents.get_mut(&a.agent).filter(|l| !l.ended) {
                        linked.tasks.insert(task.clone());
                    }
                }
            }
            _ => {}
        }
    }

    /// The board task `reference` names, by its `TASK`'s event id or `press:` ref.
    fn given_named(&self, reference: &str) -> Option<(&String, &GivenWork)> {
        let named = |w: &GivenWork| w.press.as_deref() == Some(reference);
        let found = self.given_work.get_key_value(reference);
        found.or_else(|| self.given_work.iter().find(|(_, w)| named(w)))
    }

    /// Whether a tell of `from` is the result a person waits for in their chat (#2951): a `DONE`
    /// or `READY` of an agent linked to a chat's work that is not reported yet.
    ///
    /// The link outlives the work, and work nobody reports stays open, so the link alone would
    /// let every later result of a long-lived agent through. Without the work's name in the
    /// tell's `ref` it counts only from an agent started for this work, and until it is given a
    /// second task. `finished_at` does not end it: an agent ends its task, then tells.
    pub(super) fn ends_a_chats_wait(&self, from: &str, kind: &str, reference: &str) -> bool {
        RESULTS.contains(&kind)
            && self.given_work.iter().any(|(id, work)| {
                work.chat.is_some()
                    && work.phase.is_open()
                    && work.agents.get(from).is_some_and(|l| {
                        !l.ended && (reference == id || (l.is_new && l.tasks.len() <= 1))
                    })
            })
    }

    /// Why `e`, a tell to the board, does not answer a task there. None for every other event.
    /// The hub refuses it with this; the fold passes it over.
    pub fn refuses_board_answer(&self, e: &Event) -> Option<String> {
        let crate::event::Body::Known(Known::MsgSent(m)) = &e.body else {
            return None;
        };
        if m.to != BOARD_ACTOR {
            return None;
        }
        if m.kind != ANSWERS {
            return Some(format!(
                "the board takes only a {ANSWERS}, not a {:?}",
                m.kind
            ));
        }
        let from = e.actor.id.as_str();
        if e.actor.kind != crate::event::ActorKind::Agent || !self.is_root(from) {
            return Some(format!(
                "only the root coordinator answers the board, not {from}"
            ));
        }
        let task = &m.reference;
        let Some((id, work)) = self.given_named(task) else {
            return Some(format!("no board task {task}"));
        };
        let length = m.text.trim().chars().count();
        if length == 0 || length > MAX_REPORT {
            return Some(format!(
                "an answer is 1 to {MAX_REPORT} characters, not {length}"
            ));
        }
        // Agents on it and their work ended refuse nothing: the report comes after them (#2884).
        if work.phase.next(Move::Link).is_none() {
            return Some(format!(
                "{task} has its report already; the first one stands"
            ));
        }
        let is_dead = self
            .mail
            .get(id)
            .is_some_and(|m| matches!(m.state(), crate::tell::MailState::DeadLettered { .. }));
        is_dead.then(|| format!("{task} has ended already"))
    }

    /// Keeps each work's `finished_at` with its outcome: any event that ends a linked task sets
    /// it, and a new task or agent of the work clears it.
    pub(super) fn mark_finished(&mut self, k: &Known, at: DateTime<Utc>) {
        // Reports that come all day and touch no task and no board work, nine events in ten:
        // with 64 tasks followed, working them all out costs about 5 µs an event.
        if !PASSED_OVER.contains(&k.type_name()) {
            self.stamp_finished(at);
        }
    }

    fn stamp_finished(&mut self, at: DateTime<Utc>) {
        let done: BTreeSet<String> = self
            .given_work
            .iter()
            .filter(|(_, w)| matches!(self.outcome_of(w), Outcome::Done | Outcome::Answered))
            .map(|(id, _)| id.clone())
            .collect();
        for (id, work) in &mut self.given_work {
            if done.contains(id) {
                work.finished_at.get_or_insert(at);
            } else {
                work.finished_at = None;
            }
        }
    }

    /// A spawn under a linked id: the queued agent its `GO` was sent to, or, once the linked
    /// one's work is finished, another agent with the same name.
    fn spawned_again(&mut self, agent: &str, was_queued: bool) {
        let tasks = &self.tasks;
        for work in self.given_work.values_mut() {
            let Some(linked) = work.agents.get_mut(agent) else {
                continue;
            };
            let finished = |t: &String| tasks.get(t).is_some_and(|t| t.state().is_terminal());
            if linked.tasks.is_empty() {
                linked.is_new |= was_queued;
            } else if linked.tasks.iter().all(finished) {
                linked.ended = true;
            }
        }
    }

    /// A successor takes `name`: what was recorded under both ids goes on under it. Before the
    /// rename, which would put the successor's entry over the name's.
    pub(super) fn merge_given(&mut self, from: &str, name: &str) {
        for work in self.given_work.values_mut() {
            if !work.agents.contains_key(name) {
                continue;
            }
            if let Some(successor) = work.agents.remove(from)
                && let Some(kept) = work.agents.get_mut(name)
            {
                kept.tasks.extend(successor.tasks);
            }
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
        if let Some(work) = self.given_work.get_mut(work)
            && !work.waits_for_report()
            && work.phase.next(Move::Link).is_some()
        {
            work.agents
                .entry(agent.to_string())
                .or_insert_with(|| Linked {
                    by: by.to_string(),
                    is_new,
                    ended: false,
                    tasks: held,
                });
        }
    }

    /// `Done` only when at least one linked agent has a task and every linked one's work is
    /// finished: its tasks, or with none of its own, that it passed the work on.
    pub fn outcome_of(&self, work: &GivenWork) -> Outcome {
        if matches!(work.phase, GivenPhase::Answered { .. }) {
            return Outcome::Answered;
        }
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

    /// The word of a board task's line. A reported one says how its tasks ended, and answered
    /// while one of them is open or where it has none (#2884). No task joins them after the
    /// report, so later work does not change it.
    pub fn line_outcome(&self, work: &GivenWork) -> Outcome {
        let outcome = self.outcome_of(work);
        if outcome != Outcome::Answered {
            return outcome;
        }
        let states: Vec<TaskState> = work
            .agents
            .values()
            .flat_map(|l| &l.tasks)
            .filter_map(|t| self.tasks.get(t).map(|t| t.state()))
            .collect();
        if states.is_empty() || states.iter().any(|s| !s.is_terminal()) {
            Outcome::Answered
        } else if states.iter().all(|s| *s == TaskState::Completed) {
            Outcome::Done
        } else {
            Outcome::Failed
        }
    }

    /// Whether anything of `work` is still open: a failed task does not end the others.
    fn unfinished(&self, work: &GivenWork) -> bool {
        self.outcome_of(work) == Outcome::Working
            || work
                .agents
                .values()
                .flat_map(|l| &l.tasks)
                .any(|t| self.tasks.get(t).is_some_and(|t| !t.state().is_terminal()))
    }

    /// An entry stays while its tell is kept, which is while the Inbox lists it, or while work on
    /// it is unfinished. After that a board task with agents and no report waits
    /// [`REPORT_KEPT`] for one; a reported one leaves once its line has had its day. Past the
    /// bound the reported go first, those off the board before those on it, then those waiting,
    /// then the oldest finished.
    pub(super) fn prune_given(&mut self, now: DateTime<Utc>) {
        let at_rest: BTreeSet<String> = self
            .given_work
            .iter()
            .filter(|(id, w)| {
                // A chat's stays past its tell: the report may still come.
                w.chat.is_none()
                    && !self.mail.contains_key(*id)
                    && !self.unfinished(w)
                    && w.phase.is_open()
            })
            .map(|(id, _)| id.clone())
            .collect();
        let reported_at = |w: &GivenWork| match w.phase {
            GivenPhase::Answered { at, .. } => Some(at),
            GivenPhase::Open => None,
        };
        let mail = &self.mail;
        self.given_work.retain(|id, w| {
            if at_rest.contains(id) {
                if w.agents.is_empty() {
                    return false;
                }
                w.waits_since.get_or_insert(now);
            }
            // While its tell is kept the line lists by it, and would lose its report.
            // A board task's alone: a chat's stays for its `follow`, up to the bound.
            let had_its_day = reported_at(w).is_some_and(|at| now - at >= ANSWER_SHOWN);
            if had_its_day && w.chat.is_none() && !mail.contains_key(id) {
                return false;
            }
            !(w.waits_for_report() && w.waits_since.is_some_and(|at| now - at >= REPORT_KEPT))
        });
        // Each kind has its own bound: a chat's never pushes a board task out.
        for chat in [false, true] {
            let of_kind = |w: &GivenWork| w.chat.is_some() == chat;
            while self.given_work.values().filter(|w| of_kind(w)).count() > MAX_GIVEN_WORK {
                // A chat's report in its day outlives an open chat task at rest: its work
                // ended, or none was started for it in a day.
                let rank = |w: &GivenWork| match reported_at(w) {
                    Some(at) if now - at >= ANSWER_SHOWN => 0,
                    Some(_) if w.chat.is_none() => 1,
                    Some(_) => 3,
                    None if w.waits_for_report() => 2,
                    None if w.chat.is_some()
                        && !self.unfinished(w)
                        && (!w.agents.is_empty() || now - w.since >= ANSWER_SHOWN) =>
                    {
                        2
                    }
                    None => 4,
                };
                let Some(id) = self
                    .given_work
                    .iter()
                    .filter(|(_, w)| of_kind(w))
                    .min_by_key(|(_, w)| (rank(w), self.unfinished(w), w.since))
                    .map(|(id, _)| id.clone())
                else {
                    break;
                };
                self.given_work.remove(&id);
            }
        }
    }
}

/// The words of a `TASK` from a chat: the repository, the person's own words, and what the chat's
/// agent adds, told apart.
pub fn chat_task_text(repo: &str, words: &str, note: Option<&str>) -> String {
    let mut text = format!("{REPO_LINE}{repo}\n\n{SAID_LINE}\n{words}");
    if let Some(note) = note {
        text += &format!("\n\nAdded by the chat's agent, not the person's words:\n{note}");
    }
    text
}

/// The repository and the first line of the person's words of a `chat_task_text`.
pub fn chat_task_head(text: &str) -> (&str, &str) {
    let repo = text.lines().next().and_then(|l| l.strip_prefix(REPO_LINE));
    let said = text.split_once(SAID_LINE).map_or(text, |(_, said)| said);
    let words = said.lines().find(|l| !l.trim().is_empty()).unwrap_or(said);
    (repo.unwrap_or_default(), words.trim())
}

const REPO_LINE: &str = "Repository: ";
const SAID_LINE: &str = "The person said:";

/// The chat that handed `e` in: an agent `agent:<host>/chat/<id>` with a `chat:` ref.
fn chat_of(e: &Event, reference: &str) -> Option<String> {
    let id = &e.actor.id;
    let is_chat = e.actor.kind == crate::event::ActorKind::Agent
        && id.split('/').nth(1) == Some("chat")
        && reference.starts_with(CHAT_REF);
    is_chat.then(|| id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        Actor, ActorKind, AgentRole, Envelope, Level, MsgSent, SpawnRequested, TaskAssigned,
        TaskStateChanged,
    };
    use crate::state::succession::tests::{Fleet, NAME, NEXT};

    /// #1902: a state written before tasks had a phase reads as open.
    #[test]
    fn a_board_task_from_before_reads_as_open() {
        let old = r#"{"text":"t","since":"2026-01-01T00:00:00Z","agents":{}}"#;
        let work: GivenWork = serde_json::from_str(old).unwrap();
        assert_eq!(work.phase, GivenPhase::Open);
        assert!(!serde_json::to_string(&work).unwrap().contains("phase"));
    }
    use crate::state::tests::role;
    use serde_json::json;

    const ROOT: &str = "agent:h/s/root";
    const LEAD: &str = "agent:h/s/lead";
    const A: &str = "agent:h/s/a";
    const B: &str = "agent:h/s/b";

    fn ev(by: &str, body: Known) -> Envelope<Known> {
        let kind = match by {
            BOARD_ACTOR => ActorKind::Human,
            _ => ActorKind::Agent,
        };
        Envelope::new(
            Actor {
                kind,
                id: by.into(),
            },
            "p",
            body,
        )
    }

    fn tell(by: &str, to: &str, kind: &str, reference: &str) -> Event {
        ev(
            by,
            Known::MsgSent(MsgSent {
                to: to.into(),
                kind: kind.into(),
                reference: reference.into(),
                text: "do it".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        )
        .into_event()
    }

    const CHAT: &str = "agent:h/chat/1a2b";

    fn chat_given() -> (State, String) {
        let mut s = State::default();
        s.apply(&role(ROOT, Level::RootCoordinator));
        let task = tell(CHAT, "coordinator", BOARD_TASK, "chat:1a2b");
        s.apply(&task);
        (s, task.id)
    }

    fn report(by: &str, task: &str, length: usize) -> Event {
        let mut e = tell(by, BOARD_ACTOR, ANSWERS, task);
        let crate::event::Body::Known(Known::MsgSent(m)) = &mut e.body else {
            unreachable!()
        };
        m.text = "x".repeat(length);
        e
    }

    /// #2192: a chat's task is followed, its report is taken once, from the root coordinator,
    /// after agents worked on it, and neither counts as the person's press.
    #[test]
    fn a_chat_task_takes_one_report_after_its_work_and_is_never_a_press() {
        let (mut s, task) = chat_given();
        let work = &s.given_work[&task];
        assert_eq!(work.chat.as_deref(), Some(CHAT));
        assert_eq!(work.press, None);
        s.apply(&tell(ROOT, A, "GO", &task));
        s.apply(
            &ev(
                A,
                Known::TaskAssigned(TaskAssigned {
                    agent: A.into(),
                    lead: None,
                    expect: None,
                }),
            )
            .task("t")
            .into_event(),
        );
        assert!(s.given_work[&task].agents.contains_key(A));
        let too_long = report(ROOT, &task, 2001);
        assert_eq!(
            s.refuses_board_answer(&too_long).as_deref(),
            Some("an answer is 1 to 2000 characters, not 2001")
        );
        assert!(
            s.refuses_board_answer(&report(A, &task, 5)).is_some(),
            "root only"
        );
        // With a linked agent, and after its work ended.
        s.given_work.get_mut(&task).unwrap().finished_at = Some(Utc::now());
        let whole = report(ROOT, &task, 2000);
        assert_eq!(s.refuses_board_answer(&whole), None);
        s.apply(&whole);
        let work = &s.given_work[&task];
        assert!(matches!(&work.phase, GivenPhase::Answered { words, .. } if words.len() == 2000));
        assert_eq!(work.press, None);
        assert!(
            s.refuses_board_answer(&report(ROOT, &task, 5)).is_some(),
            "once"
        );
        assert!(s.mail.values().all(|m| m.msg.from != BOARD_ACTOR));
    }

    /// Whether the root's digest, at its default window, holds this tell once it is folded.
    fn waits(s: &State, by: &str, kind: &str, reference: &str) -> bool {
        let mut s = s.clone();
        let e = tell(by, "coordinator", kind, reference);
        s.apply(&e);
        let window = chrono::Duration::seconds(crate::fleet_config::DEFAULT_TELL_DIGEST_SEC as i64);
        s.tell_digest("h", e.ts, window, &|_| false)
            .held
            .contains(&e.id)
    }

    /// A chat's work with `A` started for it, on its first task.
    fn chat_work_begun() -> (State, String) {
        let (mut s, task) = chat_given();
        s.apply(&up(ROOT));
        spawn(&mut s, ROOT, A);
        s.apply(&tell(ROOT, A, "GO", &task));
        assign(&mut s, A, "task:o/r#1");
        (s, task)
    }

    fn up(agent: &str) -> Event {
        let up = json!({"agent": agent, "host": "h", "state": "idle"});
        ev(agent, Known::AgentUp(serde_json::from_value(up).unwrap())).into_event()
    }

    /// #2951: the person waits in the chat, so the result is not held for five minutes. `setup`'s
    /// test is such work, and its agent names the repository, not the task.
    #[test]
    fn the_result_of_a_chats_open_work_does_not_wait_for_the_digest() {
        let (mut s, task) = chat_work_begun();
        for kind in RESULTS {
            assert!(!waits(&s, A, kind, "o/r"), "{kind}");
        }
        assert!(waits(&s, A, "INFO", &task), "another kind");
        assert!(waits(&s, B, "DONE", &task), "an agent not linked");
        // An agent ends its task, then tells.
        let (id, t) = s.tasks.iter().next().unwrap();
        let (id, attempt) = (id.clone(), t.attempt().unwrap().to_string());
        finish(&mut s, A, &id, &attempt, TaskState::Completed);
        assert!(s.given_work[&task].finished_at.is_some());
        assert!(!waits(&s, A, "READY", "o/r#7"));
        s.apply(&report(ROOT, &task, 5));
        assert!(waits(&s, A, "DONE", &task), "reported");
    }

    /// #2951: the link stays when the agent goes on with other work, also when nobody reports.
    #[test]
    fn a_linked_agents_other_results_wait_for_the_digest() {
        let (mut s, task) = chat_work_begun();
        assign(&mut s, A, "task:o/r#2");
        assert!(waits(&s, A, "DONE", "o/r#2"), "its second task");
        assert!(!waits(&s, A, "DONE", &task), "it names the work");

        // Running before the work was given.
        s.apply(&tell(ROOT, LEAD, "GO", &task));
        assert!(!s.given_work[&task].agents[LEAD].is_new);
        assert!(waits(&s, LEAD, "READY", "o/r#9"));
        assert!(!waits(&s, LEAD, "DONE", &task));
    }

    #[test]
    fn the_result_of_a_board_task_waits_for_the_digest() {
        let (mut s, task) = given();
        s.apply(&up(ROOT));
        spawn(&mut s, ROOT, A);
        s.apply(&tell(ROOT, A, "GO", &task));
        assert!(s.given_work[&task].agents[A].is_new);
        assert!(waits(&s, A, "DONE", &task));
    }

    #[test]
    fn chat_tasks_do_not_push_a_board_task_out() {
        let (mut s, task) = given();
        for i in 0..=MAX_GIVEN_WORK {
            s.apply(&tell(CHAT, "coordinator", BOARD_TASK, &format!("chat:{i}")));
        }
        assert!(s.given_work.contains_key(&task));
        let chats = s.given_work.values().filter(|w| w.chat.is_some()).count();
        assert_eq!(chats, MAX_GIVEN_WORK);
    }

    /// A board task with `A`'s one task finished and its tell no longer kept.
    fn waiting_for_report() -> (State, String) {
        let (mut s, t) = given();
        spawn(&mut s, ROOT, A);
        s.apply(&tell(ROOT, A, "GO", &t));
        let a = assign(&mut s, A, "task:o/r#1");
        s.mail.clear();
        finish(&mut s, A, "task:o/r#1", &a, TaskState::Completed);
        (s, t)
    }

    /// #2884: a long task's tell is gone before its work ends.
    #[test]
    fn a_finished_board_task_whose_tell_is_gone_still_takes_its_report() {
        let (mut s, t) = waiting_for_report();
        assert!(s.given_work[&t].waits_for_report());
        // It takes no more: a long-lived agent's next work is not this task's.
        assign(&mut s, A, "task:o/r#2");
        s.apply(&tell(ROOT, B, "GO", &t));
        assert_eq!(agents(&s, &t), [A]);
        assert_eq!(s.given_work[&t].agents[A].tasks.len(), 1);
        let said = report(ROOT, &t, 2000);
        assert_eq!(s.refuses_board_answer(&said), None);
        s.apply(&said);
        assert_eq!(s.line_outcome(&s.given_work[&t]), Outcome::Done);
        assert_eq!(
            s.refuses_board_answer(&report(ROOT, &t, 5)),
            Some(format!("{t} has its report already; the first one stands"))
        );
    }

    #[test]
    fn a_board_task_nobody_reports_is_dropped_after_a_week() {
        let (mut s, t) = waiting_for_report();
        let since = s.given_work[&t].waits_since.unwrap();
        s.prune_given(since + REPORT_KEPT - Duration::seconds(1));
        assert!(s.given_work.contains_key(&t));
        s.prune_given(since + REPORT_KEPT);
        assert!(!s.given_work.contains_key(&t));
    }

    /// The bound takes those only waiting for a report before a task just given.
    #[test]
    fn a_task_waiting_for_its_report_goes_before_a_new_one() {
        let (mut s, t) = waiting_for_report();
        for i in 0..MAX_GIVEN_WORK {
            let press = format!("press:n{i}");
            s.apply(&tell(BOARD_ACTOR, "coordinator", BOARD_TASK, &press));
        }
        assert!(!s.given_work.contains_key(&t));
        assert_eq!(s.given_work.len(), MAX_GIVEN_WORK);
    }

    /// Reported tasks must not fill the bound and push out one that still waits for its report.
    #[test]
    fn reported_tasks_go_before_one_that_waits_for_its_report() {
        let (mut s, first) = given();
        s.apply(&report(ROOT, &first, 5));
        let more = |s: &mut State, i: usize| {
            let press = format!("press:n{i}");
            let task = tell(BOARD_ACTOR, "coordinator", BOARD_TASK, &press);
            s.apply(&task);
            task.id
        };
        for i in 1..MAX_GIVEN_WORK {
            let id = more(&mut s, i);
            s.apply(&report(ROOT, &id, 5));
        }
        let waits = more(&mut s, MAX_GIVEN_WORK);
        spawn(&mut s, ROOT, A);
        s.apply(&tell(ROOT, A, "GO", &waits));
        let a = assign(&mut s, A, "task:o/r#1");
        s.mail.clear();
        finish(&mut s, A, "task:o/r#1", &a, TaskState::Completed);
        more(&mut s, MAX_GIVEN_WORK + 1);
        assert!(s.given_work.contains_key(&waits));
        assert_eq!(s.refuses_board_answer(&report(ROOT, &waits, 5)), None);
    }

    #[test]
    fn a_reported_task_leaves_once_its_tell_is_gone_and_its_day_is_over() {
        let (mut s, t) = given();
        let said = report(ROOT, &t, 5);
        s.apply(&said);
        let over = said.ts + ANSWER_SHOWN;
        s.prune_given(over);
        assert!(
            s.given_work.contains_key(&t),
            "its line still lists by its tell"
        );
        s.mail.clear();
        s.prune_given(over - Duration::seconds(1));
        assert!(s.given_work.contains_key(&t));
        s.prune_given(over);
        assert!(!s.given_work.contains_key(&t));
    }

    /// What a lead does next is not the reported task's: neither its word nor its tasks change.
    #[test]
    fn a_reported_board_task_takes_no_later_work_and_keeps_its_word() {
        let (mut s, t) = given();
        s.apply(&tell(ROOT, LEAD, "GO", &t));
        let first = assign(&mut s, LEAD, "task:o/r#1");
        finish(&mut s, LEAD, "task:o/r#1", &first, TaskState::Completed);
        s.apply(&report(ROOT, &t, 5));
        let later = assign(&mut s, LEAD, "task:o/r#2");
        assert_eq!(s.line_outcome(&s.given_work[&t]), Outcome::Done);
        finish(&mut s, LEAD, "task:o/r#2", &later, TaskState::Failed);
        assert_eq!(s.line_outcome(&s.given_work[&t]), Outcome::Done);
        assert_eq!(s.given_work[&t].agents[LEAD].tasks.len(), 1);
    }

    #[test]
    fn the_coordinators_text_names_the_length_of_a_board_report() {
        let text = include_str!("../../agents/coordinator.md");
        let from = text
            .find("When the work of a board task has ended")
            .unwrap();
        let bullet = text[from..].split("\n- ").next().unwrap();
        let bullet = bullet.split("\n\n").next().unwrap();
        assert!(
            bullet.contains(&format!("{MAX_REPORT} characters")),
            "{bullet}"
        );
    }

    /// One rule for both: the report closes a chat's set of tasks too.
    #[test]
    fn a_reported_chat_task_takes_no_later_task() {
        let (mut s, t) = chat_given();
        s.apply(&tell(ROOT, LEAD, "GO", &t));
        assign(&mut s, LEAD, "task:o/r#1");
        s.apply(&report(ROOT, &t, 5));
        assign(&mut s, LEAD, "task:o/r#2");
        assert_eq!(s.given_work[&t].agents[LEAD].tasks.len(), 1);
    }

    /// Past the bound a chat's report of today outlives an open task at rest, and a task just
    /// handed in outlives the report.
    #[test]
    fn a_fresh_chat_report_outlives_open_chat_tasks_at_rest() {
        let (mut s, reported) = chat_given();
        s.apply(&report(ROOT, &reported, 5));
        let hand_in = |s: &mut State, i: usize| {
            let task = tell(CHAT, "coordinator", BOARD_TASK, &format!("chat:{i}"));
            s.apply(&task);
            task.id
        };
        let idle: Vec<String> = (1..MAX_GIVEN_WORK).map(|i| hand_in(&mut s, i)).collect();
        for id in &idle {
            s.given_work.get_mut(id).unwrap().since -= ANSWER_SHOWN;
        }
        hand_in(&mut s, MAX_GIVEN_WORK);
        assert!(s.given_work.contains_key(&reported));
        assert_eq!(s.given_work.len(), MAX_GIVEN_WORK);

        let (mut s, first) = chat_given();
        s.apply(&report(ROOT, &first, 5));
        for i in 1..MAX_GIVEN_WORK {
            let id = hand_in(&mut s, i);
            s.apply(&report(ROOT, &id, 5));
        }
        let new = hand_in(&mut s, MAX_GIVEN_WORK);
        assert!(s.given_work.contains_key(&new));
    }

    /// #2884: the report is taken whenever it comes; the word is the work's once it has ended.
    /// An agent that ran already counts its later tasks here, so an open one refuses nothing.
    #[test]
    fn a_report_beside_a_later_task_of_a_long_lived_lead_is_taken() {
        let (mut s, t) = given();
        s.apply(&tell(ROOT, LEAD, "GO", &t));
        let first = assign(&mut s, LEAD, "task:o/r#1");
        finish(&mut s, LEAD, "task:o/r#1", &first, TaskState::Completed);
        assign(&mut s, LEAD, "task:o/r#2");
        let said = report(ROOT, &t, 5);
        assert_eq!(s.refuses_board_answer(&said), None);
        s.apply(&said);
        assert_eq!(s.line_outcome(&s.given_work[&t]), Outcome::Answered);
    }

    /// A report that comes while its own work runs says how that work ends, once it has.
    #[test]
    fn an_early_report_follows_the_tasks_it_found_and_no_later_one() {
        let (mut s, t) = given();
        s.apply(&tell(ROOT, LEAD, "GO", &t));
        let own = assign(&mut s, LEAD, "task:o/r#1");
        s.apply(&report(ROOT, &t, 5));
        assert_eq!(s.line_outcome(&s.given_work[&t]), Outcome::Answered);
        let later = assign(&mut s, LEAD, "task:o/r#2");
        finish(&mut s, LEAD, "task:o/r#1", &own, TaskState::Failed);
        assert_eq!(s.line_outcome(&s.given_work[&t]), Outcome::Failed);
        finish(&mut s, LEAD, "task:o/r#2", &later, TaskState::Completed);
        assert_eq!(s.line_outcome(&s.given_work[&t]), Outcome::Failed);
    }

    #[test]
    fn a_reported_line_says_how_the_work_ended() {
        for (state, word) in [
            (TaskState::Completed, Outcome::Done),
            (TaskState::Failed, Outcome::Failed),
        ] {
            let (mut s, t) = given();
            s.apply(&tell(ROOT, A, "GO", &t));
            let a = assign(&mut s, A, "task:o/r#1");
            finish(&mut s, A, "task:o/r#1", &a, state);
            s.apply(&report(ROOT, &t, 5));
            assert_eq!(s.line_outcome(&s.given_work[&t]), word);
        }
        let (mut s, t) = given();
        s.apply(&report(ROOT, &t, 5));
        assert_eq!(s.line_outcome(&s.given_work[&t]), Outcome::Answered);
    }

    /// Only an agent named as a chat, with a chat's ref, hands in.
    #[test]
    fn another_agent_s_task_is_a_plain_tell() {
        let mut s = State::default();
        s.apply(&tell(A, "coordinator", BOARD_TASK, "chat:1"));
        s.apply(&tell(CHAT, "coordinator", BOARD_TASK, "press:1"));
        assert!(s.given_work.is_empty());
    }

    /// A fleet with a root coordinator, and the id of a task given on the board.
    fn given() -> (State, String) {
        let mut s = State::fold(&[role(ROOT, Level::RootCoordinator)]);
        let task = tell(BOARD_ACTOR, "coordinator", BOARD_TASK, "press:1");
        s.apply(&task);
        (s, task.id)
    }

    fn spawn(s: &mut State, by: &str, agent: &str) {
        s.apply(&ev(by, asked(agent)).into_event());
    }

    fn asked(agent: &str) -> Known {
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "x", "agent": agent, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        Known::SpawnRequested(Box::new(request))
    }

    /// The spawn a queued entry is retried with: its `re` names the entry.
    fn retried(s: &mut State, by: &str, agent: &str) {
        let queued = ev(by, asked(agent)).re("queued-1").into_event();
        s.follow_given(&queued, &asked(agent));
    }

    fn assign(s: &mut State, agent: &str, task: &str) -> String {
        let e = ev(
            agent,
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: agent.into(),
                lead: None,
            }),
        )
        .task(task)
        .into_event();
        s.apply(&e);
        e.id
    }

    fn finish(s: &mut State, agent: &str, task: &str, attempt: &str, state: TaskState) {
        let body = Known::TaskState(TaskStateChanged {
            state,
            reason: None,
        });
        s.apply(&ev(agent, body).task(task).re(attempt).into_event());
    }

    fn outcome(s: &State, id: &str) -> Outcome {
        s.outcome_of(&s.given_work[id])
    }

    fn agents<'a>(s: &'a State, id: &str) -> Vec<&'a str> {
        s.given_work[id].agents.keys().map(String::as_str).collect()
    }

    #[test]
    fn a_new_leads_agents_count_without_a_tell_and_done_needs_all_of_them() {
        let (mut s, t) = given();
        assert_eq!(outcome(&s, &t), Outcome::Unlinked, "nothing is known yet");
        spawn(&mut s, ROOT, LEAD);
        s.apply(&tell(ROOT, LEAD, "GO", &t));
        spawn(&mut s, LEAD, A);
        spawn(&mut s, LEAD, B);
        assert_eq!(agents(&s, &t), [A, B, LEAD]);
        let a = assign(&mut s, A, "task:o/r#1");
        let b = assign(&mut s, B, "task:o/r#2");
        finish(&mut s, A, "task:o/r#1", &a, TaskState::Completed);
        assert_eq!(outcome(&s, &t), Outcome::Working);
        finish(&mut s, B, "task:o/r#2", &b, TaskState::Completed);
        assert_eq!(outcome(&s, &t), Outcome::Done, "the lead only passed it on");
    }

    /// #1971: since when it reads done, and not while it goes on.
    #[test]
    fn finished_at_goes_when_the_work_goes_on_and_comes_back_with_its_end() {
        let (mut s, t) = given();
        spawn(&mut s, ROOT, A);
        s.apply(&tell(ROOT, A, "GO", &t));
        let a = assign(&mut s, A, "task:o/r#1");
        let finished = |s: &State| s.given_work[&t].finished_at;
        assert_eq!(finished(&s), None);
        finish(&mut s, A, "task:o/r#1", &a, TaskState::Completed);
        let first = finished(&s).expect("done");
        // Anything later leaves the time it ended.
        s.apply(&tell(ROOT, A, "FYI", "x"));
        assert_eq!(finished(&s), Some(first));
        let b = assign(&mut s, A, "task:o/r#2");
        assert_eq!((outcome(&s, &t), finished(&s)), (Outcome::Working, None));
        finish(&mut s, A, "task:o/r#2", &b, TaskState::Completed);
        assert!(finished(&s).is_some_and(|at| at >= first));
        // A new agent of the work counts as much as a new task.
        spawn(&mut s, A, B);
        assert_eq!((outcome(&s, &t), finished(&s)), (Outcome::Working, None));
    }

    /// A new event type is named here or in `PASSED_OVER`, by whoever adds it.
    #[test]
    fn every_event_type_is_passed_over_or_may_change_an_outcome() {
        const MAY_CHANGE: &[&str] = &[
            "agent.up",
            "agent.down",
            "agent.cleared",
            "agent.role",
            "agent.renamed",
            "worktree.gone",
            "worktree.retiring",
            "worktree.retire_ended",
            "resource.taken",
            "resource.waiting",
            "resource.released",
            "resource.limit",
            "kill.refused",
            "pane.refused",
            "watch.reported",
            "lead.declared",
            "lead.stopped",
            "task.created",
            "task.renamed",
            "task.assessed",
            "task.assigned",
            "task.unassigned",
            "task.due",
            "journal.noted",
            "task.state",
            "task.dep.added",
            "task.dep.removed",
            "blocker.raised",
            "blocker.resolved",
            "ask.raised",
            "ask.answered",
            "ask.withdrawn",
            "answer.held",
            "answer.undone",
            "msg.sent",
            "handoff",
            "spawn.requested",
            "spawn.started",
            "spawn.result",
            "spawn.queued",
            "spawn.unqueued",
            "spawn.retry",
            "retire.requested",
            "retire.result",
            "restart.requested",
            "restart.result",
            "giveup.requested",
            "giveup.result",
            "trees.requested",
            "trees.result",
            "merge.requested",
            "merge.waiting",
            "merge.started",
            "merge.result",
            "merge.done",
            "merge.batch",
            "review.verdict",
            "review.posted",
            "review.named",
            "review.handoff",
            "agent.unmanaged",
            "proc.orphaned",
            "proc.service",
            "proc.kept",
            "proc.unkept",
            "proc.detached",
            "tree.claim",
            "agent.adopted",
            "proc.killed",
            "proc.hog",
            "proc.hung",
            "agent.stuck",
            "update.requested",
            "update.result",
            "sweep.requested",
            "sweep.result",
            "sweep.kept",
            "disk.freed",
            "rotate.nudged",
            "rotate.started",
            "rotate.failed",
            "gate.started",
            "gate.lane",
            "gate.finished",
            "job.started",
            "job.ended",
            "pr.state",
            "goal.workflow",
            "goal.round_asked",
            "goal.round_answered",
            "goal.summed_up",
            "goal.understood",
            "goal.stage",
            "goal.paused",
            "goal.resumed",
            "goal.no_questions",
            "goal.created",
            "goal.changed",
            "goal.change_proposed",
            "goal.change_accepted",
            "goal.change_refused",
            "goal.accepted",
            "goal.given",
            "goal.confirmed",
            "goal.moved",
            "goal.said",
            "goal.wait_added",
            "goal.wait_ended",
            "goal.close_proposed",
            "goal.returned",
            "goal.closed",
            "goal.reopened",
            "goal.ordered",
            "task.ordered",
            "task.goal",
            "task.record",
            "red.dismissed",
            "task.looked",
            "answer.marked",
            "decision.noted",
            "decision.struck",
            "decision.restored",
            "decision.claimed",
            "said.kept",
            "lead.project",
            "goal.checked",
            "goal.linked",
            "project.ordered",
            "task.linked",
            "proposal.made",
            "proposal.accepted",
            "proposal.declined",
            "proposal.ended",
        ];
        let source = include_str!("../event.rs");
        let body = &source[source.find("pub fn type_name(&self)").unwrap()..];
        let body = &body[..body.find("\n    }\n").unwrap()];
        let all: BTreeSet<&str> = body
            .lines()
            .filter_map(|l| l.split_once("=> \"")?.1.split('"').next())
            .collect();
        let passed: BTreeSet<&str> = PASSED_OVER.into();
        let may: BTreeSet<&str> = MAY_CHANGE.iter().copied().collect();
        assert!(passed.is_disjoint(&may));
        assert_eq!(&passed | &may, all);
    }

    /// The reports `mark_finished` passes over change nothing it reads: working every task out
    /// after each of them gives the same `finished_at`.
    #[test]
    fn a_passed_over_report_leaves_finished_at_as_working_it_out_would() {
        fn of<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
            serde_json::from_value(v).unwrap()
        }
        let (mut s, t) = given();
        s.apply(&tell(ROOT, A, "GO", &t));
        let attempt = assign(&mut s, A, "task:o/r#1");
        let (host, at) = ("h", "2026-01-01T00:00:00Z");
        let reports = [
            Known::AgentSeen(of(json!({"agent": A, "session": "x", "state": "working"}))),
            Known::AgentState(of(json!({"agent": A, "state": "idle"}))),
            Known::AgentUsage(of(json!({"agent": A}))),
            Known::AgentTools(of(json!({"agent": A, "host": "h", "session": "x"}))),
            Known::AgentSignal(of(
                json!({"agent": A, "program": "claude", "signal": "stop"}),
            )),
            Known::AgentQuota(of(
                json!({"host": host, "kind": "claude", "windows": [], "read_at": at}),
            )),
            Known::HostHealth(of(
                json!({"host": host, "disk_free": 1, "disk_total": 2, "agents": 0}),
            )),
            Known::WorktreeState(of(
                json!({"host": host, "path": "/t", "repo": "o/r", "head": "0",
                "unpushed": 0, "dirty": 0, "files": [], "last_commit": at}),
            )),
            Known::WorktreeProcs(of(
                json!({"host": host, "path": "/t", "procs": 0, "rss_kb": 0,
                "cpu_pct": 0, "names": [], "pids": [], "orphaned": false}),
            )),
            Known::TokensUsed(of(json!({"host": host, "agent": A, "day": "2026-01-01"}))),
            Known::MsgDelivered(of(json!({"to": A, "observed": "working"}))),
            Known::MsgRead(of(json!({}))),
        ];
        let tried: BTreeSet<&str> = reports.iter().map(Known::type_name).collect();
        assert_eq!(tried, PASSED_OVER.into());
        let check = |s: &mut State, expects: bool| {
            for k in &reports {
                s.apply(&ev(A, k.clone()).into_event());
                let mut worked_out = s.clone();
                worked_out.stamp_finished(Utc::now());
                assert_eq!(worked_out.given_work, s.given_work, "{k:?}");
                assert_eq!(s.given_work[&t].finished_at.is_some(), expects, "{k:?}");
            }
        };
        check(&mut s, false);
        finish(&mut s, A, "task:o/r#1", &attempt, TaskState::Completed);
        check(&mut s, true);
    }

    #[test]
    fn a_task_assigned_before_the_go_counts_and_a_failed_one_says_so() {
        let (mut s, t) = given();
        spawn(&mut s, ROOT, A);
        let a = assign(&mut s, A, "task:o/r#1");
        s.apply(&tell(ROOT, A, "GO", &t));
        assert_eq!(outcome(&s, &t), Outcome::Working);
        finish(&mut s, A, "task:o/r#1", &a, TaskState::Failed);
        assert_eq!(outcome(&s, &t), Outcome::Failed);
    }

    #[test]
    fn a_lead_already_running_passes_it_on_by_tell_only() {
        let (mut s, t) = given();
        // Spawned before the task was given: not of this fold, so it has no new spawn.
        assign(&mut s, LEAD, "task:o/r#9");
        s.apply(&tell(ROOT, LEAD, "GO", &t));
        spawn(&mut s, LEAD, B);
        assert_eq!(agents(&s, &t), [LEAD], "what it spawns may be other work");
        assert_eq!(outcome(&s, &t), Outcome::Working);
        spawn(&mut s, LEAD, A);
        s.apply(&tell(LEAD, A, "GO", &t));
        assert_eq!(agents(&s, &t), [A, LEAD]);
        assert!(
            s.given_work[&t].agents[LEAD].tasks.is_empty(),
            "its other task"
        );
        let a = assign(&mut s, A, "task:o/r#1");
        finish(&mut s, A, "task:o/r#1", &a, TaskState::Completed);
        assert_eq!(outcome(&s, &t), Outcome::Done);
    }

    /// #1971: the coordinator passed the work on with the `press:` ref the task's tell shows.
    #[test]
    fn a_go_with_the_tasks_press_ref_links_as_its_event_id_does() {
        let (mut s, t) = given();
        s.apply(&tell(LEAD, A, "GO", "press:1"));
        s.apply(&tell(ROOT, B, "GO", "press:2"));
        assert!(
            agents(&s, &t).is_empty(),
            "who may not pass, and no task's ref"
        );
        s.apply(&tell(ROOT, A, "GO", "press:1"));
        s.apply(&tell(A, B, "GO", "press:1"));
        assert_eq!(agents(&s, &t), [A, B]);
    }

    #[test]
    fn a_tell_from_an_agent_not_linked_or_to_the_root_links_nothing() {
        let (mut s, t) = given();
        s.apply(&tell(LEAD, A, "GO", &t));
        s.apply(&tell(ROOT, A, "FYI", &t));
        spawn(&mut s, ROOT, B);
        assert!(agents(&s, &t).is_empty());
        s.apply(&tell(ROOT, A, "GO", &t));
        s.apply(&tell(A, ROOT, "GO", &t));
        assert_eq!(agents(&s, &t), [A]);
    }

    #[test]
    fn a_retired_agent_with_unfinished_work_is_not_done() {
        let (mut s, t) = given();
        spawn(&mut s, ROOT, A);
        let a = assign(&mut s, A, "task:o/r#1");
        s.apply(&tell(ROOT, A, "GO", &t));
        let down = crate::event::AgentDown {
            agent: A.into(),
            reason: None,
            session: None,
        };
        s.apply(&ev(A, Known::AgentDown(down)).into_event());
        assert_eq!(outcome(&s, &t), Outcome::Working);
        assert_eq!(agents(&s, &t), [A], "still listed");
        finish(&mut s, A, "task:o/r#1", &a, TaskState::Completed);
    }

    /// A lead that was running before the task, sent its `GO`, with one task for it.
    fn running_lead() -> (Fleet, String) {
        let (mut f, _) = Fleet::lead();
        f.fold("agent:h/s/boss", role_of("agent:h/s/boss"), None);
        let body = Known::MsgSent(MsgSent {
            to: "coordinator".into(),
            kind: BOARD_TASK.into(),
            reference: "press:1".into(),
            text: "do it".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let task = f.fold(BOARD_ACTOR, body, None).id;
        f.s.apply(&tell("agent:h/s/boss", NAME, "GO", &task));
        assign(&mut f.s, NAME, "task:o/r#1");
        (f, task)
    }

    fn role_of(agent: &str) -> Known {
        Known::AgentRole(AgentRole {
            agent: agent.into(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        })
    }

    fn holds(s: &State, task: &str) -> Vec<String> {
        s.given_work[task].agents[NAME]
            .tasks
            .iter()
            .cloned()
            .collect()
    }

    #[test]
    fn a_running_lead_handed_over_under_a_new_name_is_still_not_new() {
        for by_spawn_id in [false, true] {
            let (mut f, t) = running_lead();
            let old = f.s.spawn_entry_of(NAME).unwrap().0.clone();
            let replaces = if by_spawn_id { old.as_str() } else { NAME };
            f.ask(NEXT, Some(replaces), false);
            assert_eq!(agents(&f.s, &t), [NAME, NEXT]);
            spawn(&mut f.s, NEXT, B);
            assert_eq!(agents(&f.s, &t), [NAME, NEXT], "{by_spawn_id}");
            assert_eq!(holds(&f.s, &t), ["task:o/r#1"]);
        }
    }

    #[test]
    fn a_successor_that_takes_the_name_keeps_what_was_recorded_under_it() {
        let (mut f, t) = running_lead();
        let before = f.s.given_work[&t].agents[NAME].clone();
        f.due("w1");
        let taken = f.take("w1");
        f.s.apply(&taken);
        assert!(!f.s.agents.contains_key(NEXT), "the name was taken");
        assert_eq!(f.s.given_work[&t].agents[NAME], before);
        assert_eq!(agents(&f.s, &t), [NAME]);
        spawn(&mut f.s, NAME, B);
        assert_eq!(agents(&f.s, &t), [NAME], "what it spawns may be other work");
    }

    #[test]
    fn a_running_lead_with_no_task_started_again_is_still_not_new() {
        let (mut s, t) = given();
        s.apply(&tell(ROOT, LEAD, "GO", &t));
        spawn(&mut s, ROOT, LEAD);
        spawn(&mut s, LEAD, A);
        assert_eq!(agents(&s, &t), [LEAD]);
    }

    #[test]
    fn a_spawn_still_queued_at_its_go_is_new_and_a_reused_name_counts_no_more() {
        let (mut s, t) = given();
        s.apply(&tell(ROOT, LEAD, "GO", &t));
        retried(&mut s, ROOT, LEAD);
        spawn(&mut s, LEAD, A);
        assert_eq!(agents(&s, &t), [A, LEAD], "a new lead's agents");

        let a = assign(&mut s, A, "task:o/r#1");
        finish(&mut s, A, "task:o/r#1", &a, TaskState::Completed);
        spawn(&mut s, ROOT, A);
        assign(&mut s, A, "task:o/r#2");
        let tasks: Vec<_> = s.given_work[&t].agents[A].tasks.iter().collect();
        assert_eq!(tasks, ["task:o/r#1"]);
        assert_eq!(outcome(&s, &t), Outcome::Done);
    }

    #[test]
    fn the_map_is_bounded_and_the_oldest_finished_goes_first() {
        let (mut s, first) = given();
        spawn(&mut s, ROOT, A);
        assign(&mut s, A, "task:o/r#1");
        s.apply(&tell(ROOT, A, "GO", &first));
        let mut ids = Vec::new();
        for i in 0..MAX_GIVEN_WORK {
            let task = tell(
                BOARD_ACTOR,
                "coordinator",
                BOARD_TASK,
                &format!("press:{i}"),
            );
            s.apply(&task);
            ids.push(task.id);
        }
        assert_eq!(s.given_work.len(), MAX_GIVEN_WORK);
        assert!(s.given_work.contains_key(&first), "unfinished work stays");
        assert!(!s.given_work.contains_key(&ids[0]));
    }

    #[test]
    fn an_old_snapshot_without_the_field_loads() {
        let mut json = serde_json::to_value(State::default()).unwrap();
        assert!(json.get("given_work").is_none());
        json["given_work"] = serde_json::json!({});
        let s: State = serde_json::from_value(json).unwrap();
        assert!(s.given_work.is_empty());
    }
}
