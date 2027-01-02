//! Spawns: a spawn request's phase and its transition table, the queue, handoff targets and
//! replacements, and the worktree a spawn assigns.

use super::*;
use crate::agent_id::short;
use crate::event::TellKind;
use crate::event::{AgentAdopted, is_agent_id};

/// What the fleet assigned an agent on a host: its worktree when one was recorded, and whether
/// an `--in-place` spawn made that checkout the agent's own home.
#[derive(Debug, Clone, PartialEq)]
pub struct AssignedWorktree {
    pub agent: String,
    pub worktree: Option<String>,
    pub in_place: bool,
    /// The spawn is a reviewer working in its author's tree (#582): that tree is the author's,
    /// not this agent's home.
    pub borrowed: bool,
}

pub(super) fn respawned(
    spawns: &BTreeMap<String, Spawn>,
    agent: &str,
    since: DateTime<Utc>,
) -> bool {
    spawns
        .values()
        .any(|s| s.request.agent == agent && s.since > since && s.result().is_none_or(|r| r.ok))
}

/// The most the git fetches of one start may take together. One past it ends the start as failed.
pub(crate) const START_FETCH: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// The most one `worktree.create` may take: a loaded host checks a tree out for minutes (#1387).
pub(crate) const START_TREE: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// The most a repository's ready script may take.
pub(crate) const START_READY: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// How long after its `spawn.started` an unanswered start keeps room (#3033): its steps up to the
/// end of the ready script, the create twice as after a reclaim. From then on its tree and build
/// are in the disk figure of the next report. A slower start loses its room and nothing else.
pub(crate) const START_KEEPS_ROOM: chrono::Duration = chrono::Duration::seconds(
    (START_FETCH.as_secs() + 2 * START_TREE.as_secs() + START_READY.as_secs()) as i64,
);

/// How long a health report may not show what a started agent takes.
const UNSEEN: chrono::Duration = chrono::Duration::minutes(5);

/// A `spawn.requested` and the explicit phase it is in (#503, #573). `by` and `project` come
/// from the request's envelope. The answer's result and time live together on the terminal
/// phase, and the host run lives on `Running`: no combination the machine cannot reach is
/// representable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "SpawnWire", into = "SpawnWire")]
#[schemars(with = "SpawnWire")]
pub struct Spawn {
    pub request: SpawnRequested,
    /// Who asked (the request's actor id).
    pub by: String,
    pub project: String,
    /// The request's `ts`.
    pub since: DateTime<Utc>,
    pub(super) phase: SpawnPhase,
    /// The replacement of this spawn's agent incarnation (#640), keyed on this record so a
    /// later incarnation of the same agent id starts at `None`.
    #[serde(default)]
    pub handoff: crate::handoff::Handoff,
    /// The agent was started by hand and adopted (`agent.adopted`, #1382). The fleet never closes
    /// it on its own, and its worktree is not the fleet's.
    #[serde(default)]
    pub adopted: bool,
    /// The coordinator was told that the folder this spawn was refused for is trusted now
    /// (#3346). On the record, as the tell itself can leave the state first.
    #[serde(default)]
    pub trust_told: bool,
}

impl Spawn {
    pub fn requested(
        request: SpawnRequested,
        by: String,
        project: String,
        since: DateTime<Utc>,
    ) -> Self {
        Self {
            request,
            by,
            project,
            since,
            phase: SpawnPhase::Requested,
            handoff: crate::handoff::Handoff::None,
            adopted: false,
            trust_told: false,
        }
    }

    /// Whether this spawn may have left a tree on `branch` that no record names: its
    /// `worktree.create` got no reply, and the mux can finish it after that (#1387). A refused
    /// create made nothing, so it leaves no tree.
    pub fn lost_tree(&self, branch: &str) -> bool {
        !self.request.in_place
            && self.request.worktree.is_none()
            && self.request.branch == branch
            && self.result().is_some_and(|r| {
                !r.ok
                    && r.error.as_deref().is_some_and(|e| {
                        e.starts_with("worktree.create")
                            && e.contains("did not reply to worktree.create")
                    })
            })
    }

    /// The trees this spawn names: the one it was asked into, then the one its answer names. A
    /// failed answer's tree counts: it is one the undo could not remove (#196).
    pub fn trees(&self) -> impl Iterator<Item = &str> {
        let answered = self.result().and_then(|r| r.worktree.as_deref());
        [self.request.worktree.as_deref(), answered]
            .into_iter()
            .flatten()
    }

    /// The tree it landed in: an ok answer's.
    pub fn landed(&self) -> Option<&str> {
        self.result().filter(|r| r.ok)?.worktree.as_deref()
    }

    /// The tree the fleet made for it: the answer's, of a spawn given no path. A spawn into an
    /// existing directory, or in place, names a tree somebody else made.
    pub fn fleet_made(&self) -> Option<&str> {
        if self.request.worktree.is_some() || self.request.in_place {
            return None;
        }
        self.result()?.worktree.as_deref()
    }

    /// Whether it may hold a tree: not answered yet, or answered ok. A failed spawn holds none.
    pub fn stands(&self) -> bool {
        self.result().is_none_or(|r| r.ok)
    }

    /// The answer's result, once a terminal phase carries one.
    pub fn result(&self) -> Option<&SpawnResult> {
        match &self.phase {
            SpawnPhase::Up { answer }
            | SpawnPhase::Failed { answer }
            | SpawnPhase::Expired { answer } => Some(&answer.result),
            SpawnPhase::Requested | SpawnPhase::Running { .. } => None,
        }
    }

    /// The answering event's `ts`; finished spawns are pruned 24 h after it.
    pub fn answered(&self) -> Option<DateTime<Utc>> {
        match &self.phase {
            SpawnPhase::Up { answer }
            | SpawnPhase::Failed { answer }
            | SpawnPhase::Expired { answer } => Some(answer.at),
            SpawnPhase::Requested | SpawnPhase::Running { .. } => None,
        }
    }

    /// The host process and time on `Running`.
    pub fn start(&self) -> Option<&SpawnStart> {
        match &self.phase {
            SpawnPhase::Running { start } => Some(start),
            _ => None,
        }
    }

    /// The branch this spawn's agent works on: the one its answer names, else the one asked.
    pub fn branch(&self) -> &str {
        self.result()
            .and_then(|r| r.branch.as_deref())
            .unwrap_or(&self.request.branch)
    }

    /// Fixtures only: put the record on `Running`.
    #[cfg(test)]
    pub(crate) fn set_start_for_test(&mut self, run: &str, at: DateTime<Utc>) {
        self.phase = SpawnPhase::Running {
            start: SpawnStart {
                run: run.into(),
                at,
            },
        };
    }

    /// Fixtures only: give the record the terminal phase its answer describes.
    #[cfg(test)]
    pub(crate) fn with_answer_for_test(
        mut self,
        result: Option<SpawnResult>,
        answered: Option<DateTime<Utc>>,
    ) -> Self {
        self.set_answer_for_test(result, answered);
        self
    }

    /// Fixtures only: mutate the answer without pretending the machine took a move.
    #[cfg(test)]
    pub(crate) fn set_answer_for_test(
        &mut self,
        result: Option<SpawnResult>,
        answered: Option<DateTime<Utc>>,
    ) {
        self.phase = match result {
            Some(result) => terminal_answer(result, answered.unwrap_or(self.since)),
            None => SpawnPhase::Requested,
        };
    }

    /// Fixtures only: edit the terminal answer's result in place.
    #[cfg(test)]
    pub(crate) fn result_mut_for_test(&mut self) -> Option<&mut SpawnResult> {
        match &mut self.phase {
            SpawnPhase::Up { answer }
            | SpawnPhase::Failed { answer }
            | SpawnPhase::Expired { answer } => Some(&mut answer.result),
            SpawnPhase::Requested | SpawnPhase::Running { .. } => None,
        }
    }

    /// Fixtures only: replace just the answer's result, keeping its time when there is one.
    #[cfg(test)]
    pub(crate) fn set_result_for_test(&mut self, result: Option<SpawnResult>) {
        let at = self.answered().unwrap_or(self.since);
        self.set_answer_for_test(result, Some(at));
    }

    /// Fixtures only: move the answer's time when the record carries one.
    #[cfg(test)]
    pub(crate) fn set_answered_for_test(&mut self, at: Option<DateTime<Utc>>) {
        if let (Some(result), Some(at)) = (self.result().cloned(), at) {
            self.set_answer_for_test(Some(result), Some(at));
        }
    }
}

/// The answer a terminal spawn phase carries: one value, never a result and its time in two
/// independent fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SpawnAnswer {
    pub result: SpawnResult,
    /// The answering event's `ts`.
    pub at: DateTime<Utc>,
}

/// What `/state` shows: the shape older peers read and write; the start of a running spawn is
/// `State::spawn_started`. Inside the reducer it is one phase.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "Spawn")]
pub struct SpawnWire {
    pub request: SpawnRequested,
    /// Who asked (the request's actor id).
    pub by: String,
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<SpawnResult>,
    /// The request's `ts`.
    pub since: DateTime<Utc>,
    /// The answering event's `ts`; finished spawns are pruned 24 h after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered: Option<DateTime<Utc>>,
    /// The replacement of this spawn's agent incarnation (#640), keyed on this record so a
    /// later incarnation of the same agent id starts at `None`.
    #[serde(default, skip_serializing_if = "crate::handoff::Handoff::is_none")]
    pub handoff: crate::handoff::Handoff,
    /// The agent was started by hand and adopted (`agent.adopted`, #1382). The fleet never closes
    /// it on its own, and its worktree is not the fleet's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub adopted: bool,
    /// The coordinator was told that the folder this spawn was refused for is trusted now
    /// (#3346). On the record, as the tell itself can leave the state first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trust_told: bool,
}

fn terminal_answer(result: SpawnResult, at: DateTime<Utc>) -> SpawnPhase {
    let up = result.ok;
    let expired = result.error.as_deref() == Some(SPAWN_EXPIRED);
    let answer = SpawnAnswer { result, at };
    if up {
        SpawnPhase::Up { answer }
    } else if expired {
        SpawnPhase::Expired { answer }
    } else {
        SpawnPhase::Failed { answer }
    }
}

impl From<SpawnWire> for Spawn {
    fn from(w: SpawnWire) -> Self {
        let phase = match w.result {
            Some(result) => terminal_answer(result, w.answered.unwrap_or(w.since)),
            None => SpawnPhase::Requested,
        };
        Self {
            request: w.request,
            by: w.by,
            project: w.project,
            since: w.since,
            phase,
            handoff: w.handoff,
            adopted: w.adopted,
            trust_told: w.trust_told,
        }
    }
}

impl From<Spawn> for SpawnWire {
    fn from(s: Spawn) -> Self {
        let (result, answered) = match s.phase {
            SpawnPhase::Up { answer }
            | SpawnPhase::Failed { answer }
            | SpawnPhase::Expired { answer } => (Some(answer.result), Some(answer.at)),
            SpawnPhase::Running { .. } | SpawnPhase::Requested => (None, None),
        };
        Self {
            request: s.request,
            by: s.by,
            project: s.project,
            result,
            since: s.since,
            answered,
            handoff: s.handoff,
            adopted: s.adopted,
            trust_told: s.trust_told,
        }
    }
}

/// A `spawn.result` that folded before the request it answers. Whether its writer may answer is
/// decidable only once the request is known, so every early answer carries writer and time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EarlySpawnResult {
    pub result: SpawnResult,
    /// The answering event's actor id.
    pub by: String,
    /// The answering event's `ts`.
    pub at: DateTime<Utc>,
}

/// The `answered` error of a spawn that ran out of time before its host began it.
pub const SPAWN_EXPIRED: &str = "expired";

/// Where a spawn request stands (#503). This is the stored machine value: the data of a state
/// exists only on that state. `SpawnPhaseKind` is its data-free projection for the transition
/// table and readers that compare states.
#[derive(Debug, Clone, PartialEq)]
pub enum SpawnPhase {
    Requested,
    Running { start: SpawnStart },
    Up { answer: SpawnAnswer },
    Failed { answer: SpawnAnswer },
    Expired { answer: SpawnAnswer },
}

impl SpawnPhase {
    pub fn kind(&self) -> SpawnPhaseKind {
        match self {
            Self::Requested => SpawnPhaseKind::Requested,
            Self::Running { .. } => SpawnPhaseKind::Running,
            Self::Up { .. } => SpawnPhaseKind::Up,
            Self::Failed { .. } => SpawnPhaseKind::Failed,
            Self::Expired { .. } => SpawnPhaseKind::Expired,
        }
    }
}

/// The data-free spawn state the transition table matches on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnPhaseKind {
    Requested,
    Running,
    Up,
    Failed,
    Expired,
}

/// What a writer tries to do to a spawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnStep {
    Start,
    Ok,
    Fail,
    Expire,
}

/// The spawn transition table. A pair it does not list is refused; no side effects.
pub fn spawn_next(from: SpawnPhaseKind, step: SpawnStep) -> Option<SpawnPhaseKind> {
    use SpawnPhaseKind as P;
    use SpawnStep as T;
    match (from, step) {
        (P::Requested, T::Start) => Some(P::Running),
        (P::Requested | P::Running, T::Ok) => Some(P::Up),
        (P::Requested | P::Running, T::Fail) => Some(P::Failed),
        (P::Requested | P::Running, T::Expire) => Some(P::Expired),
        // The pane came up after all: a correction, not a second answer.
        (P::Failed | P::Expired, T::Ok) => Some(P::Up),
        _ => None,
    }
}

/// When a host began a spawn: the `spawn.started` that named it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SpawnStart {
    /// The host process that began it.
    pub run: String,
    pub at: DateTime<Utc>,
}

/// A `re`-linked event held for a `spawn.queued` that has not folded yet; `actor` and `at`
/// are its envelope's, so the writer check and the replay order match the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EarlyQueueEvent {
    pub at: DateTime<Utc>,
    pub actor: String,
    pub kind: EarlyQueueKind,
}

/// What an `EarlyQueueEvent` carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EarlyQueueKind {
    /// `spawn.retry`: the host's claim of attempt `attempt`.
    Retry { attempt: u32 },
    /// `spawn.unqueued`: an outcome for the entry.
    Unqueued {
        outcome: Unqueued,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        detail: String,
    },
    /// The retry's `spawn.requested`: inserted as a spawn only while the entry is open.
    Requested {
        id: String,
        request: Box<SpawnRequested>,
        project: String,
    },
}

/// How long an answered spawn stays in the state, measured against later events' `ts` (the
/// reducer has no clock).
pub const SPAWN_KEPT: chrono::Duration = chrono::Duration::hours(24);

/// Past `SPAWN_KEPT`, how much older a marker must be before the state's silence about its agent
/// means anything.
pub(crate) const MARK_MARGIN: chrono::Duration = chrono::Duration::hours(1);

/// How long an open PR's last `pr.state` stands unrefreshed (#855).
pub const PR_OPEN_KEPT: chrono::Duration = chrono::Duration::days(30);

/// Where an agent that is not up stands, by its newest spawn (`State::coming`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Coming {
    /// On its way, and not for longer than a start takes.
    Starting,
    /// Asked for or begun, and not up in the time a start takes.
    Overdue,
    Failed,
    /// Not answered, or not seen up, and its host stopped reporting.
    HostDown,
    /// No spawn on record, or one that came up long ago.
    Gone,
}

impl State {
    /// Until when a start of `agent` is waited for, where one is under way (`coming`).
    pub(super) fn start_ends(&self, agent: &str) -> Option<DateTime<Utc>> {
        let sp = self.spawn_of(agent)?;
        match &sp.phase {
            SpawnPhase::Requested => Some(sp.since + REQUEST_MAX_AGE),
            SpawnPhase::Running { start } => Some(start.at + START_KEEPS_ROOM),
            // Answered ok before the host's `agent.up` is in the log.
            SpawnPhase::Up { answer } => Some(answer.at + UNSEEN),
            SpawnPhase::Expired { .. } | SpawnPhase::Failed { .. } => None,
        }
    }

    /// Whether `agent`, which is not up, is still coming (#2830). A host may be slow and answer
    /// after these times: the caller stops waiting for the agent and touches nothing of it.
    pub(crate) fn coming(&self, agent: &str, now: DateTime<Utc>) -> Coming {
        let Some(sp) = self.spawn_of(agent) else {
            return Coming::Gone;
        };
        let within = |past| match self.start_ends(agent).is_some_and(|end| now <= end) {
            true => Coming::Starting,
            false => past,
        };
        let down = (self.hosts.get(&sp.request.host)).is_some_and(|h| now - h.ts > HOST_DOWN_AFTER);
        let is = match &sp.phase {
            SpawnPhase::Requested => within(Coming::Overdue),
            SpawnPhase::Running { .. } => within(Coming::Overdue),
            SpawnPhase::Up { .. } => within(Coming::Gone),
            SpawnPhase::Expired { .. } => Coming::Overdue,
            SpawnPhase::Failed { .. } => Coming::Failed,
        };
        match is {
            Coming::Starting if down => Coming::HostDown,
            is => is,
        }
    }

    /// Whether `by` is the host of a spawn of `agent` that replaces `old` (#474): it may move
    /// `old`'s tasks to `agent`.
    pub fn takes_over(&self, agent: &str, old: &str, by: &str) -> bool {
        self.replaced_by(agent, by).any(|r| r == old)
    }

    /// The agents a successful handoff to `agent` currently replaces, when the host of that
    /// replacement spawn is `by` (#474). The current incarnation's own handoff state is the
    /// authority: a replacement request that failed or expired is no proof (#553), and once
    /// the replaced agent id is spawned again the old handoff's authority ends with that
    /// incarnation (#640).
    pub fn replaced_by<'a>(&'a self, agent: &'a str, by: &'a str) -> impl Iterator<Item = &'a str> {
        self.spawns.values().filter_map(move |s| {
            if s.request.agent != agent || by != format!("host:{}", s.request.host) {
                return None;
            }
            let (_, target) = self.current_handoff_target(s)?;
            Some(target.request.agent.as_str())
        })
    }

    /// The replacement `by` on `agent`'s latest spawn, when the handoff that record opened was
    /// answered ok (#640, #652): the work moved on, so the tree the spawn handed over belongs
    /// to the replacement's own retire — never again to this incarnation's. A still-up
    /// incarnation is a leftover the retire closes, not a writer to protect.
    pub(crate) fn superseded(&self, agent: &str) -> Option<&str> {
        match &self.spawn_of(agent)?.handoff {
            crate::handoff::Handoff::Replaced { by, .. } => Some(by.as_str()),
            _ => None,
        }
    }

    /// A replacement up in the fleet continues the PR its replaced current incarnation first
    /// delivered. The copy waits for the handoff proof; it never comes from a bare `replaces`
    /// claim, and an answer that lands after `agent.up` completes the same inheritance then.
    pub(super) fn inherit_delivered(&mut self, agent: &str) {
        if !self.agents.contains_key(agent) || self.delivered.contains_key(agent) {
            return;
        }
        let inherited = self
            .spawns
            .values()
            .filter(|s| s.request.agent == agent)
            .filter_map(|s| self.current_handoff_target(s).map(|target| (s, target)))
            .max_by_key(|(s, _)| s.since)
            .and_then(|(_, (_, target))| {
                self.delivered.get(target.request.agent.as_str()).cloned()
            });
        if let Some(was) = inherited {
            self.delivered.insert(agent.into(), was);
        }
    }

    /// The newest agent whose successful spawn replaced `agent`. Who requested it does not
    /// matter (a manual handoff is requested by the caller, #709): the host's ok answer and
    /// the replaced incarnation's own handoff state is the proof: an ok answer to a request
    /// that never opened that handoff moves no implementer.
    pub(super) fn successful_replacement_spawn_of(&self, agent: &str) -> Option<&Spawn> {
        self.spawns
            .values()
            .filter(|sp| {
                self.current_handoff_target(sp)
                    .is_some_and(|(_, target)| target.request.agent == agent)
            })
            .max_by_key(|sp| sp.since)
    }

    /// Each replaced agent and the agent of its `successful_replacement_spawn_of`, in one scan of
    /// the spawns.
    pub(super) fn successful_replacements(&self) -> BTreeMap<String, String> {
        let mut newest: BTreeMap<&str, &Spawn> = BTreeMap::new();
        for sp in self.spawns.values() {
            if let Some((_, target)) = self.current_handoff_target(sp) {
                let slot = newest.entry(&target.request.agent).or_insert(sp);
                // The later of two equally new ones, as `max_by_key` picks.
                if sp.since >= slot.since {
                    *slot = sp;
                }
            }
        }
        newest
            .into_iter()
            .map(|(old, sp)| (old.to_string(), sp.request.agent.clone()))
            .collect()
    }

    /// The latest `spawn.requested` for `agent`, with its request id, if the fleet spawned it.
    pub fn spawn_entry_of(&self, agent: &str) -> Option<(&String, &Spawn)> {
        self.spawns
            .iter()
            .filter(|(_, s)| s.request.agent == agent)
            .max_by_key(|(_, s)| s.since)
    }

    /// The latest `spawn.requested` for `agent`, if the fleet spawned it.
    pub fn spawn_of(&self, agent: &str) -> Option<&Spawn> {
        self.spawn_entry_of(agent).map(|(_, s)| s)
    }

    /// The tree an agent works in: where its spawn started it, else the directory a hand-started
    /// agent first reported.
    pub(crate) fn tree_path<'a>(&'a self, agent: &str) -> Option<&'a str> {
        self.spawn_of(agent)
            .and_then(|sp| sp.result()?.worktree.as_deref())
            .filter(|w| !w.is_empty())
            .or_else(|| self.first_cwd.get(agent).map(String::as_str))
    }

    /// Whether `sp` still waits for its answer: its host runs it, however long that takes, or
    /// has not begun it and still may. A host answers every start it began, at the latest after
    /// a restart; one that never returns holds it until the record is pruned (`SPAWN_KEPT`).
    pub fn spawn_pending(&self, sp: &Spawn, now: DateTime<Utc>) -> bool {
        match sp.phase {
            SpawnPhase::Running { .. } => true,
            SpawnPhase::Requested => now - sp.since <= crate::state::REQUEST_MAX_AGE,
            SpawnPhase::Up { .. } | SpawnPhase::Failed { .. } | SpawnPhase::Expired { .. } => false,
        }
    }

    /// The spawns on `host` that its last health report, of `report`, may not show yet: waiting
    /// for their answer, for `START_KEEPS_ROOM` from the start at most, or answered since the
    /// report or in the last `UNSEEN` (#2830). A tree reported while its spawn still runs frees
    /// nothing: the ready script may be building in it. What keeps
    /// memory and disk for them asks this.
    pub(crate) fn unseen_spawns<'a>(
        &'a self,
        host: &'a str,
        report: chrono::DateTime<chrono::Utc>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> impl Iterator<Item = &'a Spawn> {
        let cutoff = report.min(now - UNSEEN);
        let stuck = move |sp: &Spawn| sp.start().is_some_and(|s| now - s.at > START_KEEPS_ROOM);
        self.spawns.values().filter(move |sp| {
            sp.request.host == host
                && ((self.spawn_pending(sp, now) && !stuck(sp))
                    || (sp.result().is_none_or(|r| r.ok)
                        && sp.answered().unwrap_or(sp.since) > cutoff))
        })
    }

    /// The spawns that hold a seat, one per agent, fleet-wide: those of up agents on any host,
    /// and the pending ones. What a profile's `cap` counts.
    pub fn seat_holders(&self, now: DateTime<Utc>) -> Vec<&Spawn> {
        let mut out: Vec<&Spawn> = self
            .agents
            .keys()
            .filter_map(|id| self.spawn_of(id))
            .collect();
        for sp in self.spawns.values() {
            if self.spawn_pending(sp, now)
                && !out.iter().any(|o| o.request.agent == sp.request.agent)
            {
                out.push(sp);
            }
        }
        out
    }

    /// The spawn a handoff's `replaces` names. Since #640 that is the replaced incarnation's
    /// spawn request id; events written before it name the agent id, and resolve to its latest
    /// spawn.
    pub fn replacement_target(&self, replaces: &str) -> Option<(&String, &Spawn)> {
        if let Some((id, sp)) = self.spawns.get_key_value(replaces) {
            return Some((id, sp));
        }
        self.spawn_entry_of(replaces)
    }

    /// The agent id a handoff's `replaces` refers to: through its spawn id on #640 events,
    /// or the legacy value itself, which already was the agent id.
    pub fn replaced_agent<'a>(&'a self, replaces: &'a str) -> &'a str {
        self.replacement_target(replaces)
            .map(|(_, sp)| sp.request.agent.as_str())
            .unwrap_or(replaces)
    }

    fn replacement_target_before(
        &self,
        replaces: &str,
        before: DateTime<Utc>,
    ) -> Option<(&String, &Spawn)> {
        if let Some((id, sp)) = self.spawns.get_key_value(replaces)
            && sp.since <= before
        {
            return Some((id, sp));
        }
        self.spawns
            .iter()
            .filter(|(_, s)| s.request.agent == replaces && s.since <= before)
            .max_by_key(|(_, s)| s.since)
    }

    /// The replaced incarnation `replacement` verifiably took over, historical or current:
    /// its own spawn succeeded, and the target's handoff state names this replacement as the
    /// one that replaced it. A bare `replaces` claim is never enough.
    ///
    /// New-style requests name the target spawn id. Legacy requests name the agent id; since
    /// `Handoff::Replaced` keeps the replacement agent rather than the request id, choose the
    /// newest matching replaced incarnation deterministically.
    pub(crate) fn handoff_target<'a>(
        &'a self,
        replacement: &Spawn,
    ) -> Option<(&'a String, &'a Spawn)> {
        if !replacement.result().is_some_and(|r| r.ok) {
            return None;
        }
        let replaces = replacement.request.replaces.as_deref()?;
        let target = if let Some(target) = self.spawns.get_key_value(replaces) {
            Some(target)
        } else {
            self.spawns
                .iter()
                .filter(|(_, target)| {
                    target.request.agent == replaces
                        && matches!(
                            &target.handoff,
                            crate::handoff::Handoff::Replaced { by, .. }
                                if by == &replacement.request.agent
                        )
                })
                .max_by_key(|(_, target)| target.since)
        }?;
        match &target.1.handoff {
            crate::handoff::Handoff::Replaced { by, .. } if by == &replacement.request.agent => {
                Some(target)
            }
            _ => None,
        }
    }

    /// The same proof, valid only while the replaced spawn is still its agent id's current
    /// incarnation. Once the id is spawned again, the old replacement must not gather work
    /// the new incarnation owns.
    pub(crate) fn current_handoff_target<'a>(
        &'a self,
        replacement: &Spawn,
    ) -> Option<(&'a String, &'a Spawn)> {
        let (id, target) = self.handoff_target(replacement)?;
        let (current, _) = self.spawn_entry_of(&target.request.agent)?;
        (current == id).then_some((id, target))
    }

    /// The current handoff proof for the newest spawn record shaped like request `r`.
    pub(crate) fn current_handoff_target_of_request<'a>(
        &'a self,
        r: &SpawnRequested,
    ) -> Option<(&'a String, &'a Spawn)> {
        let replacement = self
            .spawns
            .values()
            .filter(|s| s.request.agent == r.agent && s.request.replaces == r.replaces)
            .max_by_key(|s| s.since)?;
        self.current_handoff_target(replacement)
    }

    /// #574: why the hub refuses a lifecycle, role or replacement fact the writer was not
    /// entitled to assert. `own` is the host a scoped token speaks for; the shared (operator)
    /// token (`None`) asserts anything. A scoped writer may make a root coordinator (by role or
    /// by spawn level) only as the root, or as a host for its own agent or the root's own host;
    /// may set or clear another agent's role only as that agent, its lead chain, the root or
    /// its own host; may only end agents on its own host; and may replace only the agent itself,
    /// its lead chain, the root, or a host replacing its own agent.
    pub fn refuses_provenance(&self, e: &Event, own: Option<&str>) -> Option<String> {
        let own = own?;
        let who = e.actor.id.as_str();
        use crate::agent_id::agent_host as host_of;
        let own_host = who.strip_prefix("host:") == Some(own);
        let root = self.is_root(who);
        let crate::event::Body::Known(k) = &e.body else {
            return None;
        };
        match k {
            Known::AgentRole(d) => {
                let on_own_host = own_host && host_of(&d.agent) == Some(own);
                let is_root = d.level == Some(Level::RootCoordinator);
                if is_root {
                    // A host declares a root only for its own agent whose spawn asked for it.
                    let spawned_root = on_own_host
                        && self
                            .spawn_of(&d.agent)
                            .is_some_and(|s| s.request.level == Some(Level::RootCoordinator));
                    return (!(root || spawned_root)).then(|| {
                        format!(
                            "{who} may not declare {} a root coordinator: only the root, a host for its own agent spawned at that level, or the shared token",
                            d.agent
                        )
                    });
                }
                // A handoff's host repoints the old lead's reports to its replacement, on any host.
                let repoint = own_host
                    && d.lead.as_deref().is_some_and(|l| {
                        host_of(l) == Some(own)
                            && self
                                .roles
                                .get(&d.agent)
                                .and_then(|r| r.lead.as_deref())
                                .is_some_and(|old| self.takes_over(l, old, who))
                    });
                (!(on_own_host || repoint || root || who == d.agent || self.chain(&d.agent).contains(&who)))
                    .then(|| {
                        format!(
                            "{who} may not set the role of {}: only that agent, its lead chain, the root, its host, a host handing its lead off, or the shared token",
                            d.agent
                        )
                    })
            }
            Known::AgentDown(d) => {
                if host_of(&d.agent).is_some_and(|h| h != own) {
                    return Some(format!(
                        "this token may not end {}: it is not on {own}",
                        d.agent
                    ));
                }
                // Every writer names the session it ends since the host change; a down without
                // one would end whichever incarnation is up.
                d.session.is_none().then(|| {
                    format!(
                        "agent.down for {} names no session: it must name the one it ends",
                        d.agent
                    )
                })
            }
            Known::SpawnRequested(d) => {
                let victim = d
                    .replaces
                    .as_deref()
                    .and_then(|r| self.replacement_target(r))
                    .map(|(_, v)| v.request.agent.as_str());
                if d.level == Some(Level::RootCoordinator) {
                    // The root's own host spawns a root only as a handoff of the current root.
                    let handoff = own_host
                        && victim.is_some_and(|v| {
                            self.root_coordinator_holder() == Some(v) && host_of(v) == Some(own)
                        });
                    if !(root || handoff) {
                        return Some(format!(
                            "{who} may not spawn a root coordinator: only the root, or the root's own host handing it off, or the shared token"
                        ));
                    }
                }
                let victim = victim?;
                let allowed = if who.starts_with("host:") {
                    own_host && host_of(victim) == Some(own)
                } else {
                    root || who == victim || self.chain(victim).contains(&who)
                };
                (!allowed).then(|| {
                    format!(
                        "{who} may not replace {victim}: only that agent, its lead chain, the root, its own host, or the shared token"
                    )
                })
            }
            _ => None,
        }
    }

    /// Whether the hub must refuse this `spawn.requested` under the handoff table (#640).
    /// Like the ownership writes, the check runs under the hub lock, making the check and the
    /// append one step.
    pub fn refuses_handoff_request(&self, e: &Event) -> Option<String> {
        let crate::event::Body::Known(Known::SpawnRequested(d)) = &e.body else {
            return None;
        };
        let replaces = d.replaces.as_deref()?;
        // As the fold resolves it: by the request's time, not the latest incarnation.
        let Some((_, target)) = self.replacement_target_before(replaces, e.ts) else {
            return Some(format!("handoff target {replaces} has no spawn record"));
        };
        let input = crate::handoff::Input::Request {
            spawn: e.id.clone(),
            to: d.profile.clone(),
            why: d.handoff.unwrap_or(crate::handoff::Why::Manual),
            at: e.ts,
        };
        if crate::handoff::next(&target.handoff, &input).is_some() {
            None
        } else {
            Some(format!(
                "{} already has a replacement {:?}",
                target.request.agent, target.handoff
            ))
        }
    }

    /// Whether a replacement asked for `agent` may still come up.
    pub(crate) fn handoff_under_way(&self, agent: &str, now: DateTime<Utc>) -> bool {
        self.spawn_of(agent).is_some_and(|sp| match &sp.handoff {
            crate::handoff::Handoff::Requested { spawn, .. } => !self.replacement_dead(spawn, now),
            _ => false,
        })
    }

    /// Whether nobody will answer the replacement request `spawn`.
    fn replacement_dead(&self, spawn: &str, now: DateTime<Utc>) -> bool {
        self.spawns.get(spawn).is_none_or(|r| {
            r.result().is_none()
                && !self.spawn_pending(r, now)
                && !self.agents.contains_key(&r.request.agent)
        })
    }

    /// #503: a replacement request nobody will answer stops holding its agent's handoff open.
    /// It lapses once its record is pruned, or while it was never started past the window a
    /// host still begins a request in, its agent not up. A late answer still lands through the
    /// table (`Failed -> Replaced` for the same spawn).
    pub(super) fn lapse_handoffs(&mut self, now: DateTime<Utc>) {
        let lapsed: Vec<(String, String)> = self
            .spawns
            .iter()
            .filter_map(|(id, sp)| match &sp.handoff {
                crate::handoff::Handoff::Requested { spawn, .. } => self
                    .replacement_dead(spawn, now)
                    .then(|| (id.clone(), spawn.clone())),
                _ => None,
            })
            .collect();
        for (id, spawn) in lapsed {
            let input = crate::handoff::Input::Lapsed { spawn, at: now };
            if let Some(sp) = self.spawns.get_mut(&id)
                && let Some(next) = crate::handoff::next(&sp.handoff, &input)
            {
                sp.handoff = next;
            }
        }
    }

    /// Where the spawn `id` stands, read from its answer and its start (#503).
    /// Folds `by`'s answer `d` at `at` into spawn `id`: only the host it names may answer, for
    /// the agent it asked for, only where the spawn table lists the move (#503), and never a
    /// success for a tree a retire owns (#505).
    /// A failed answer from another host for a request whose own host was silent since before
    /// the request and for `HOST_DOWN_AFTER` up to this answer: the host cannot answer, so a
    /// live one may (#109). A later ok from the host itself still corrects it. Judged on event
    /// times only, so the fold stays pure.
    fn answered_for_silent_host(
        &self,
        s: &Spawn,
        by: &str,
        d: &SpawnResult,
        at: DateTime<Utc>,
    ) -> bool {
        !d.ok
            && by.starts_with("host:")
            && self
                .hosts
                .get(&s.request.host)
                .is_some_and(|h| h.ts < s.since && at - h.ts > crate::state::HOST_DOWN_AFTER)
    }

    pub(super) fn answer_spawn(
        &mut self,
        id: &str,
        by: &str,
        d: &SpawnResult,
        at: DateTime<Utc>,
    ) -> bool {
        let step = if d.ok {
            SpawnStep::Ok
        } else if d.error.as_deref() == Some(SPAWN_EXPIRED) {
            SpawnStep::Expire
        } else {
            SpawnStep::Fail
        };
        if self
            .spawns
            .get(id)
            .is_some_and(|s| {
                // A host can only truthfully name its own agents (#883).
                (d.agent == s.request.agent
                    || (crate::agent_id::same_slot(&d.agent, &s.request.agent)
                        && crate::agent_id::agent_host(&d.agent) == Some(s.request.host.as_str())))
                    && (by == format!("host:{}", s.request.host)
                        || self.answered_for_silent_host(s, by, d, at))
            })
            && spawn_next(self.spawn_phase(id), step).is_some()
            && let Some(s) = self.spawns.get_mut(id)
            // A retire owns the tree this spawn claims: a success for it is refused (#505).
            && !(d.ok && retire_owns_landed(&self.retiring, &s.request, d.worktree.as_deref()))
        {
            if d.ok {
                // The name is taken now, not at the request: a refused spawn ends no wait.
                self.agents
                    .apply(&s.request.agent, crate::presence::Move::Settle);
                self.spawned.insert(s.request.agent.clone());
                // A borrowed tree's canonical spelling too: the request may carry a
                // symlink path written away from its host, and the answer's worktree
                // is the host's own canonical name for it (#903).
                if s.request.worktree.is_some()
                    && let Some(w) = d.worktree.clone()
                {
                    self.given.insert((s.request.host.clone(), w));
                }
            }
            s.phase = terminal_answer(d.clone(), at);
            return true;
        }
        false
    }

    /// The down of the pane a replaced incarnation's own spawn result named closes that
    /// incarnation. A down of another session is refused before this is called, and a pane the
    /// handoff did not name never closes it (#640).
    pub(super) fn close_handed_off(&mut self, agent: &str, pane: &str) {
        // `pane` is the agent's recorded pane, which may have moved since its spawn result: for
        // the agent's current incarnation that pane is the one `finish_up` closed.
        let current = self.spawn_entry_of(agent).map(|(id, _)| id.clone());
        for (id, sp) in self.spawns.iter_mut() {
            if sp.request.agent != agent
                || (sp.result().and_then(|r| r.pane.as_deref()) != Some(pane)
                    && current.as_ref() != Some(id))
            {
                continue;
            }
            if let Some(next) = crate::handoff::next(&sp.handoff, &crate::handoff::Input::OldClosed)
            {
                sp.handoff = next;
            }
        }
    }

    /// Fold a replacement spawn's accepted result into the handoff state of the spawn it
    /// replaces. The input names the replacement request's id, so a result of any other
    /// attempt is refused by the table.
    pub(super) fn apply_handoff_result(
        &mut self,
        replacement: &str,
        d: &SpawnResult,
        at: DateTime<Utc>,
    ) {
        let Some(replacing) = self.spawns.get(replacement) else {
            return;
        };
        if replacing.request.replaces.is_none() {
            return;
        }
        // The handoff itself names the replacement request, so a legacy `replaces` (an agent
        // id) still resolves to the incarnation the request opened even when a newer
        // incarnation of that agent has appeared since (#640).
        let target = self.spawns.iter().find_map(|(id, sp)| match &sp.handoff {
            crate::handoff::Handoff::Requested { spawn, .. }
            | crate::handoff::Handoff::Failed { spawn, .. }
                if spawn == replacement =>
            {
                Some(id.clone())
            }
            _ => None,
        });
        let Some(target) = target else {
            return;
        };
        let input = crate::handoff::Input::Result {
            spawn: replacement.to_string(),
            agent: d.agent.clone(),
            ok: d.ok,
            error: d.error.clone(),
            takes_name: self
                .spawns
                .get(replacement)
                .is_some_and(|s| s.request.takes_name == Some(true)),
            at,
        };
        let mut replaced = false;
        if let Some(sp) = self.spawns.get_mut(&target)
            && let Some(next) = crate::handoff::next(&sp.handoff, &input)
        {
            replaced = matches!(next, crate::handoff::Handoff::Replaced { .. });
            sp.handoff = next;
        }
        if replaced {
            self.inherit_delivered(&d.agent);
            self.succeed(&target, &d.agent);
        }
    }

    /// Records that `new` runs the work of the agent the spawn `target` started (#1252), unless
    /// that id was spawned again since. Whoever handed over to it before is `new`'s too.
    fn succeed(&mut self, target: &str, new: &str) {
        let Some(old) = self.spawns.get(target).map(|s| s.request.agent.clone()) else {
            return;
        };
        if old == new || self.spawn_entry_of(&old).is_none_or(|(id, _)| id != target) {
            return;
        }
        for now in self.successors.values_mut().filter(|now| **now == old) {
            *now = new.into();
        }
        self.successors.remove(new);
        self.successors.insert(old, new.into());
    }

    /// A `spawn.requested` naming the queue entry `re` closes it `started`, and so may exist;
    /// an entry already `Left` refuses it — a drop or a start that folded first wins, and no
    /// host ever runs a request that folded refused.
    pub(super) fn queue_request(
        &mut self,
        re: &str,
        id: &str,
        actor: &str,
        at: DateTime<Utc>,
    ) -> bool {
        let Some(q) = self.queued.get_mut(re) else {
            return false;
        };
        // The retry is written as the requester: no one else's counts. Its host may differ
        // from the entry's: the retry's `decide` can reroute.
        if actor != q.by {
            return false;
        }
        match crate::queued::next(
            &q.phase,
            &crate::queued::Move::Started {
                spawn: Some(id),
                at,
            },
        ) {
            Some(p) => {
                q.phase = p;
                true
            }
            None => false,
        }
    }

    /// Whether `agent` is one somebody started by hand and the fleet adopted (#1382).
    pub fn adopted(&self, agent: &str) -> bool {
        self.spawn_of(agent).is_some_and(|sp| sp.adopted)
    }

    /// Why the hub refuses an `agent.adopted` (#1382): the agent is not up, has a spawn record
    /// already, or has another lead; a field is malformed; another agent has the worktree; or
    /// the writer has no say over it.
    pub fn refuses_adoption(&self, e: &Event) -> Option<String> {
        let crate::event::Body::Known(Known::AgentAdopted(d)) = &e.body else {
            return None;
        };
        let name = short(&d.agent);
        let Some(a) = self.agents.get(&d.agent) else {
            return Some(format!("{} is not up", d.agent));
        };
        // A spawn that failed describes nobody up.
        if let Some(sp) = self.spawn_of(&d.agent)
            && (self.spawn_pending(sp, e.ts) || sp.result().is_some_and(|r| r.ok))
        {
            return Some(format!(
                "{name} has a spawn record already, for {}",
                sp.request.repo
            ));
        }
        let repo_ok = d.repo.split_once('/').is_some_and(|(owner, repo)| {
            !owner.is_empty() && !repo.is_empty() && !repo.contains('/')
        });
        if !repo_ok || d.repo.contains(char::is_whitespace) {
            return Some(format!("{:?} is not <owner>/<repo>", d.repo));
        }
        if d.profile.is_empty() {
            return Some("an adoption names the agent's profile".into());
        }
        if let Some(w) = &d.worktree {
            if !w.starts_with('/') {
                return Some(format!("{w}: the worktree must be an absolute path"));
            }
            let main = |s: &crate::event::WorktreeState| s.host == a.host && s.repo == *w;
            if self.worktrees.values().any(|t| main(&t.state)) {
                return Some(format!("{w} is a main checkout, not a linked worktree"));
            }
            let holder = self.spawns.values().find(|sp| {
                sp.request.host == a.host
                    && sp.request.agent != d.agent
                    && self.agents.contains_key(&sp.request.agent)
                    && sp.result().is_some_and(|r| r.worktree.as_ref() == Some(w))
            });
            if let Some(sp) = holder {
                return Some(format!("{w} is {}'s worktree", short(&sp.request.agent)));
            }
        }
        let known = self.roles.get(&d.agent).and_then(|r| r.lead.as_deref());
        if let (Some(lead), Some(known)) = (d.lead.as_deref(), known)
            && lead != known
        {
            return Some(format!("{name} reports to {} already", short(known)));
        }
        match d.lead.as_deref().or(known) {
            None => return Some(format!("name the lead of {name}")),
            Some(lead) if !self.lead_or_root(lead) => {
                return Some(format!("{} is no lead", short(lead)));
            }
            Some(_) => {}
        }
        let by = e.actor.id.as_str();
        // As for a restart; and a lead takes an agent nobody leads.
        let may = self.may_restart(e.actor.kind, by, &d.agent) || d.lead.as_deref() == Some(by);
        (!may).then(|| {
            format!(
                "{by} may not adopt {name}: only itself, its lead, the root coordinator or a host (a shell outside any agent writes as one)"
            )
        })
    }

    /// An adoption is a spawn that has its answer: the agent runs, in the pane it is up in.
    fn adopt(&mut self, e: &Event, d: &AgentAdopted) {
        if self.refuses_adoption(e).is_some() {
            return;
        }
        let Some(a) = self.agents.get(&d.agent) else {
            return;
        };
        let (host, pane) = (a.host.clone(), a.pane.clone());
        let session = d.agent.split('/').nth(1).unwrap_or_default().to_string();
        let role = self.roles.get(&d.agent);
        let level = role.map_or(Level::Implementer, |r| r.level);
        let domain = role.and_then(|r| r.domain.clone());
        let lead = d.lead.clone().or_else(|| role.and_then(|r| r.lead.clone()));
        if let Some(w) = &d.worktree {
            self.given.insert((host.clone(), w.clone()));
        }
        let request = SpawnRequested {
            class: None,
            estimate: None,
            role: None,
            name: short(&d.agent).into(),
            agent: d.agent.clone(),
            host,
            session,
            repo: d.repo.clone(),
            issue: None,
            branch: d.branch.clone().unwrap_or_default(),
            profile: d.profile.clone(),
            brief: String::new(),
            level: Some(level),
            lead: lead.clone(),
            worktree: d.worktree.clone(),
            replaces: None,
            handoff: None,
            takes_name: None,
            // With no tree of its own it works in a checkout the fleet neither lends nor removes.
            in_place: d.worktree.is_none(),
            expect: None,
            mcp: Vec::new(),
            needs: None,
            why: "adopted: started by hand".into(),
        };
        let mut sp = Spawn::requested(request, e.actor.id.clone(), e.project.clone(), e.ts);
        if spawn_next(sp.phase.kind(), SpawnStep::Ok) != Some(SpawnPhaseKind::Up) {
            return;
        }
        let result = SpawnResult {
            branch: d.branch.clone(),
            agent: d.agent.clone(),
            ok: true,
            pane,
            worktree: d.worktree.clone(),
            error: None,
            model: None,
        };
        sp.phase = SpawnPhase::Up {
            answer: SpawnAnswer { result, at: e.ts },
        };
        sp.adopted = true;
        self.spawns.insert(e.id.clone(), sp);
        // A role that names its lead stays as it was declared: its date proves older evidence.
        if self.roles.get(&d.agent).is_none_or(|r| r.lead != lead) {
            self.roles.insert(
                d.agent.clone(),
                Role {
                    level,
                    lead,
                    domain,
                    by: e.actor.id.clone(),
                    since: e.ts,
                },
            );
        }
    }

    /// The `spawn.requested` half of the fold arm, shared by the live path and the replay of
    /// one that folded before its `spawn.queued` did.
    pub(super) fn insert_spawn(
        &mut self,
        id: &str,
        d: SpawnRequested,
        by: String,
        project: String,
        at: DateTime<Utc>,
    ) {
        // Resolve the target before inserting this request: `replaces` names the replaced
        // incarnation's spawn id or its agent id, never this replacement's own.
        let target = d
            .replaces
            .as_deref()
            .and_then(|r| self.replacement_target_before(r, at))
            .map(|(id, _)| id.clone());
        let input = crate::handoff::Input::Request {
            spawn: id.to_string(),
            to: d.profile.clone(),
            why: d.handoff.unwrap_or(crate::handoff::Why::Manual),
            at,
        };
        // A given tree is borrowed forever: the set outlives this record's day (#903).
        if let Some(w) = d.worktree.clone() {
            self.given.insert((d.host.clone(), w));
        }
        self.successors.remove(&d.agent);
        self.breaker_step(
            format!("{}:{}", d.host, d.profile),
            &crate::stall::BreakerInput::Spawned {
                agent: &d.agent,
                at,
            },
        );
        let spawn = Spawn::requested(d, by, project, at);
        self.spawns.insert(id.to_string(), spawn);
        if let Some(sp) = target.and_then(|t| self.spawns.get_mut(&t))
            && let Some(next) = crate::handoff::next(&sp.handoff, &input)
        {
            sp.handoff = next;
        }
        let mut early = self.early_spawn_results.remove(id).unwrap_or_default();
        early.sort_by_key(|answer| answer.at);
        for answer in early {
            if self.answer_spawn(id, &answer.by, &answer.result, answer.at) {
                self.apply_handoff_result(id, &answer.result, answer.at);
            }
        }
    }

    /// `ev` names the `spawn.queued` `re`: apply it when the entry exists, else hold it —
    /// replica order is not causal, so it replays when the entry itself folds.
    pub(super) fn queue_event(&mut self, re: &str, ev: EarlyQueueEvent) {
        if self.queued.contains_key(re) {
            self.apply_queue_event(re, ev);
        } else {
            self.early_queue_events
                .entry(re.to_string())
                .or_default()
                .push(ev);
        }
    }

    /// One `re`-linked queue event against the entry's transition table (`queued::next`);
    /// the writer check lives here too, so a replayed early event cannot skip it.
    pub(super) fn apply_queue_event(&mut self, re: &str, ev: EarlyQueueEvent) {
        let host = self
            .queued
            .get(re)
            .map(|q| format!("host:{}", q.request.host));
        match ev.kind {
            EarlyQueueKind::Retry { attempt } => {
                if let Some(q) = self.queued.get_mut(re)
                    && Some(&ev.actor) == host.as_ref()
                    && let Some(p) = crate::queued::next(
                        &q.phase,
                        &crate::queued::Move::Try { attempt, at: ev.at },
                    )
                {
                    q.phase = p;
                }
            }
            EarlyQueueKind::Unqueued { outcome, detail } => {
                let Some(q) = self.queued.get_mut(re) else {
                    return;
                };
                // The requester drops its own; every other outcome is the retrying host's.
                let legit = match outcome {
                    Unqueued::Dropped => ev.actor == q.by,
                    _ => Some(&ev.actor) == host.as_ref(),
                };
                if !legit {
                    return;
                }
                let mv = match outcome {
                    Unqueued::Started => crate::queued::Move::Started {
                        spawn: None,
                        at: ev.at,
                    },
                    Unqueued::Dropped => crate::queued::Move::Dropped {
                        detail: &detail,
                        at: ev.at,
                    },
                    Unqueued::Expired => crate::queued::Move::Expired {
                        detail: &detail,
                        at: ev.at,
                    },
                    Unqueued::Failed => crate::queued::Move::Failed {
                        detail: &detail,
                        at: ev.at,
                    },
                };
                if let Some(p) = crate::queued::next(&q.phase, &mv) {
                    q.phase = p;
                    if q.tell_sent
                        && let Some(told) =
                            crate::queued::next(&q.phase, &crate::queued::Move::Told)
                    {
                        q.phase = told;
                    }
                }
            }
            EarlyQueueKind::Requested {
                id,
                request,
                project,
            } => {
                if self.queue_request(re, &id, &ev.actor, ev.at) {
                    self.insert_spawn(&id, *request, ev.actor, project, ev.at);
                }
            }
        }
    }

    /// Puts each unanswered spawn a received `/state` says was started back on `Running`.
    pub fn read_starts(&mut self) {
        for (id, start) in &self.spawn_started {
            if let Some(s) = self.spawns.get_mut(id)
                && s.phase == SpawnPhase::Requested
            {
                s.phase = SpawnPhase::Running {
                    start: start.clone(),
                };
            }
        }
    }

    pub fn spawn_phase(&self, id: &str) -> SpawnPhaseKind {
        self.spawns
            .get(id)
            .map_or(SpawnPhaseKind::Requested, |s| s.phase.kind())
    }

    /// The worktree the fleet assigned each agent at spawn on `host`, by agent id: the host's
    /// `spawn.result`, never where the agent's pane stands now (`usage.cwd` follows a `cd`).
    /// Exact rule: among the spawns of an agent that is up (in `agents`) on `host`, drop any the
    /// agent requested for itself, and any not answered `ok` with a worktree; the one requested
    /// LAST (`since`) gives the root. An agent re-spawned into a new worktree so moves with it.
    /// An up agent no one else spawned here (started by hand) has its `first_cwd`; one whose spawn
    /// failed or is unanswered, or with neither, has `None`.
    ///
    /// Threat model: `kill` guards against honest-but-mistaken agents, not deliberate
    /// impersonation. The hub's one shared bearer token already lets any holder post as any
    /// actor id, a fleet-wide limit out of scope here.
    pub fn assigned_worktrees(&self, host: &str) -> Vec<(String, Option<String>)> {
        self.assigned_worktree_details(host)
            .into_iter()
            .filter(|a| !a.borrowed)
            .map(|a| (a.agent, a.worktree))
            .collect()
    }

    /// Whether `agent` is a root coordinator whose first folder is above this host's trees
    /// (#1828): it holds them and is in none. It works in no tree, so it claims none, or every
    /// tree below would read as the coordinator's.
    fn above_the_trees(&self, agent: &str, host: &str, cwd: &str) -> bool {
        use std::path::Path;
        let root = self
            .roles
            .get(agent)
            .is_some_and(|r| r.level == crate::event::Level::RootCoordinator);
        let trees = || {
            self.worktrees
                .values()
                .map(|w| &w.state)
                .filter(|w| w.host == host)
                .map(|w| Path::new(&w.path))
        };
        root && !trees().any(|t| Path::new(cwd).starts_with(t))
            && trees().any(|t| t.starts_with(cwd))
    }

    /// `assigned_worktrees`, with whether the assigning spawn was `--in-place` or inherited that
    /// home through a handoff chain: that checkout is the agent's home, where a spawn into an
    /// existing checkout is not.
    pub fn assigned_worktree_details(&self, host: &str) -> Vec<AssignedWorktree> {
        // Home semantics follow the work through handoffs, even one written before the request
        // itself carried the bit. Only successful, externally requested spawns prove the chain;
        // a failed handoff does not erase its parent, matching the assignment rule below.
        let mut ordered: Vec<_> = self.spawns.iter().collect();
        ordered.sort_by(|(ai, a), (bi, b)| a.since.cmp(&b.since).then_with(|| ai.cmp(bi)));
        let mut lineage: BTreeMap<&str, (String, bool)> = BTreeMap::new();
        let mut home_by_event: BTreeMap<&str, bool> = BTreeMap::new();
        for (event, s) in ordered {
            let agent = s.request.agent.as_str();
            if s.request.host != host || s.by == agent {
                continue;
            }
            let Some(tree) = s.result().filter(|r| r.ok).and_then(|r| r.worktree.clone()) else {
                continue;
            };
            let inherited = self
                .handoff_target(s)
                .and_then(|(_, target)| lineage.get(target.request.agent.as_str()))
                .is_some_and(|(old_tree, home)| *home && *old_tree == tree);
            let home = s.request.in_place || inherited;
            home_by_event.insert(event.as_str(), home);
            lineage.insert(agent, (tree, home));
        }
        // (since, worktree, in_place, borrowed)
        type Slot = (DateTime<Utc>, Option<String>, bool, bool);
        let mut out: BTreeMap<&str, Slot> = BTreeMap::new();
        for (event, s) in self.spawns.iter() {
            let agent = s.request.agent.as_str();
            if s.request.host != host || s.by == agent || !self.agents.contains_key(agent) {
                continue;
            }
            let Some(tree) = s.result().filter(|r| r.ok).and_then(|r| r.worktree.clone()) else {
                // An adoption that names no worktree says nothing of one: `first_cwd` stands.
                if !s.adopted {
                    out.entry(agent).or_insert((s.since, None, false, false));
                }
                continue;
            };
            let slot = out.entry(agent).or_insert((s.since, None, false, false));
            if slot.1.is_none() || s.since >= slot.0 {
                let home = home_by_event.get(event.as_str()).copied().unwrap_or(false);
                *slot = (s.since, Some(tree), home, crate::state::borrowed(self, s));
            }
        }
        for (id, a) in &self.agents {
            if let (true, Some(cwd)) = (a.host == host, self.first_cwd.get(id))
                && !self.above_the_trees(id, host, cwd)
            {
                out.entry(id)
                    .or_insert((a.since, Some(cwd.clone()), false, false));
            }
        }
        out.into_iter()
            .map(|(a, (_, worktree, in_place, borrowed))| AssignedWorktree {
                agent: a.to_string(),
                worktree,
                in_place,
                borrowed,
            })
            .collect()
    }

    /// Whether a spawn of `agent` asked after `since` is pending or succeeded. A failed one
    /// starts no new life.
    pub fn respawned_since(&self, agent: &str, since: DateTime<Utc>) -> bool {
        respawned(&self.spawns, agent, since)
    }
}

impl State {
    /// Marks the spawn a host's `UNBLOCKED` names; a tell of another kind of news names no spawn.
    pub(super) fn note_trust_told(&mut self, d: &MsgSent) {
        if d.kind == TellKind::Unblocked.wire()
            && let Some(spawn) = self.spawns.get_mut(&d.reference)
        {
            spawn.trust_told = true;
        }
    }

    /// The fold of the events only spawns read: a spawn's request, queue moves, start and result.
    /// Moved verbatim from `fold_one`, in the order it held them; `fold_one` calls it for these
    /// variants only.
    pub(super) fn fold_spawns(&mut self, e: &Event, k: &Known) {
        let ts = e.ts;
        match k {
            Known::SpawnRequested(d) => {
                match &e.re {
                    // The retry's request names its `spawn.queued`: while that entry has not
                    // folded the request waits — a merge is not causal, and it exists only
                    // through the entry.
                    Some(re) if !self.queued.contains_key(re) => {
                        self.early_queue_events.entry(re.clone()).or_default().push(
                            EarlyQueueEvent {
                                at: ts,
                                actor: e.actor.id.clone(),
                                kind: EarlyQueueKind::Requested {
                                    id: e.id.clone(),
                                    request: d.clone(),
                                    project: e.project.clone(),
                                },
                            },
                        );
                    }
                    Some(re) => {
                        if self.queue_request(re, &e.id, &e.actor.id, ts) {
                            self.insert_spawn(
                                &e.id,
                                (**d).clone(),
                                e.actor.id.clone(),
                                e.project.clone(),
                                ts,
                            );
                        }
                    }
                    None => {
                        self.insert_spawn(
                            &e.id,
                            (**d).clone(),
                            e.actor.id.clone(),
                            e.project.clone(),
                            ts,
                        );
                    }
                }
            }
            Known::SpawnQueued(d) => {
                self.queued.insert(
                    e.id.clone(),
                    crate::queued::Queued {
                        request: d.clone(),
                        by: e.actor.id.clone(),
                        project: e.project.clone(),
                        since: ts,
                        phase: crate::queued::Phase::default(),
                        tell_sent: false,
                    },
                );
                // What named it in `re` before it folded replays now, in time order.
                let mut early = self.early_queue_events.remove(&e.id).unwrap_or_default();
                early.sort_by_key(|ev| ev.at);
                for ev in early {
                    self.apply_queue_event(&e.id, ev);
                }
            }
            // The requester drops its own; every other outcome is the retrying host's.
            Known::SpawnUnqueued(d) => {
                if let Some(re) = &e.re {
                    self.queue_event(
                        re,
                        EarlyQueueEvent {
                            at: ts,
                            actor: e.actor.id.clone(),
                            kind: EarlyQueueKind::Unqueued {
                                outcome: d.outcome,
                                detail: d.detail.clone(),
                            },
                        },
                    );
                }
            }
            // The retry claim of the entry's host: a `spawn.retry` names the attempt it runs.
            Known::SpawnRetry(d) => {
                if let Some(re) = &e.re {
                    self.queue_event(
                        re,
                        EarlyQueueEvent {
                            at: ts,
                            actor: e.actor.id.clone(),
                            kind: EarlyQueueKind::Retry { attempt: d.attempt },
                        },
                    );
                }
            }
            // Only the host it names may start its spawn, for the agent it asked for, before
            // an answer (#503).
            Known::SpawnStarted(d) => {
                let legal = e.re.as_ref().is_some_and(|re| {
                    self.spawns.get(re).is_some_and(|s| {
                        e.actor.id == format!("host:{}", s.request.host)
                            && d.agent == s.request.agent
                    }) && spawn_next(self.spawn_phase(re), SpawnStep::Start).is_some()
                });
                if legal && let Some(re) = &e.re {
                    let start = SpawnStart {
                        run: d.run.clone(),
                        at: ts,
                    };
                    if let Some(s) = self.spawns.get_mut(re) {
                        self.spawn_started.insert(re.clone(), start.clone());
                        s.phase = SpawnPhase::Running { start };
                    }
                }
            }
            Known::AgentAdopted(d) => self.adopt(e, d),
            // Only the host it names may answer, for the agent it asked for, and only where the
            // spawn table lists the move (#503). When the answer folds first, keep it: the
            // request's own fold applies the valid ones in order.
            Known::SpawnResult(d) => {
                if let Some(re) = &e.re {
                    if self.spawns.contains_key(re) {
                        if self.answer_spawn(re, &e.actor.id, d, ts) {
                            self.apply_handoff_result(re, d, ts);
                        }
                    } else {
                        self.early_spawn_results
                            .entry(re.clone())
                            .or_default()
                            .push(EarlySpawnResult {
                                result: d.clone(),
                                by: e.actor.id.clone(),
                                at: ts,
                            });
                    }
                }
            }
            _ => {}
        }
    }
}

/// A request this old when the host first sees it is answered "expired", not executed.
pub const REQUEST_MAX_AGE: chrono::Duration = chrono::Duration::minutes(15);

/// A host's `host.health` comes every minute: none for this long and it is down. A host the
/// hub never heard of proves nothing (a fresh hub), so it is not named down.
pub(crate) const HOST_DOWN_AFTER: chrono::Duration = chrono::Duration::minutes(3);

/// Who hears about an agent's retire: its spawn's `lead`, else the agent that spawned it, else
/// the root coordinator.
pub fn lead_of(sp: &Spawn) -> String {
    sp.request
        .lead
        .clone()
        .filter(|l| is_agent_id(l))
        .or_else(|| is_agent_id(&sp.by).then(|| sp.by.clone()))
        .unwrap_or_else(|| COORDINATOR.into())
}

/// What the pane of a spawn is called: its name, with the issue it is for.
pub(crate) fn label_of(r: &SpawnRequested) -> String {
    match r.issue {
        Some(i) => format!("{} #{i}", r.name),
        None => r.name.clone(),
    }
}

/// The lead `sp`'s agent reports to now: its role's, which a handoff of its lead repoints
/// (#743), else the spawn's (`lead_of`).
pub fn lead_now(state: &State, sp: &Spawn) -> String {
    state
        .roles
        .get(&sp.request.agent)
        .and_then(|r| r.lead.clone())
        .filter(|l| is_agent_id(l))
        .unwrap_or_else(|| lead_of(sp))
}

/// The lead of `agent` as long as anything says it: its spawn's (`lead_now`), else its role's,
/// which is kept after the spawn record is dropped, a day past the spawn once the agent is down.
pub fn lead_of_agent(state: &State, agent: &str) -> Option<String> {
    if let Some(sp) = find_spawn(state, agent) {
        return Some(lead_now(state, sp));
    }
    let role = state.roles.get(agent)?;
    role.lead.clone().filter(|l| is_agent_id(l))
}

/// The latest fleet spawn of an agent, with its request id: by full id or by its name in the
/// session.
pub fn find_spawn_entry<'a>(state: &'a State, agent: &str) -> Option<(&'a String, &'a Spawn)> {
    state
        .spawns
        .iter()
        .filter(|(_, s)| s.request.agent == agent || short(&s.request.agent) == agent)
        .max_by_key(|(_, s)| s.since)
}

/// The latest fleet spawn of an agent: by full id or by its name in the session.
pub fn find_spawn<'a>(state: &'a State, agent: &str) -> Option<&'a Spawn> {
    find_spawn_entry(state, agent).map(|(_, s)| s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::tests::{
        by, ev, from, handoff_req_ev, ready_by, spawn_answer, spawn_req_ev, spawn_result_ev,
    };

    const LEAD: &str = "agent:h/s/lead";
    const HAND: &str = "agent:h/s/dv-7";

    /// A lead and `dv-7`, both up with no spawn record; `dv-7` has no role.
    fn started_by_hand() -> State {
        let mut s = State::default();
        s.apply(&crate::state::tests::up_ev(LEAD));
        s.apply(&crate::state::tests::up_ev(HAND));
        s.apply(
            &from(
                LEAD,
                Known::AgentRole(AgentRole {
                    agent: LEAD.into(),
                    level: Some(Level::DomainLead),
                    lead: None,
                    domain: None,
                }),
            )
            .into_event(),
        );
        s
    }

    /// #2567: a tell about an agent retired long after its spawn still reaches its lead.
    #[test]
    fn a_lead_is_known_by_the_role_where_no_spawn_record_is_left() {
        let mut s = started_by_hand();
        assert_eq!(lead_of_agent(&s, HAND), None);
        let role = AgentRole {
            agent: HAND.into(),
            level: Some(Level::Implementer),
            lead: Some(LEAD.into()),
            domain: None,
        };
        s.apply(&from(LEAD, Known::AgentRole(role)).into_event());
        assert!(find_spawn(&s, HAND).is_none());
        assert_eq!(lead_of_agent(&s, HAND).as_deref(), Some(LEAD));
    }

    fn adoption(by: &str, edit: impl FnOnce(&mut AgentAdopted)) -> Event {
        let mut d = AgentAdopted {
            agent: HAND.into(),
            repo: "o/r".into(),
            profile: "devin".into(),
            worktree: Some("/w/dv-7".into()),
            branch: Some("fix".into()),
            lead: Some(LEAD.into()),
        };
        edit(&mut d);
        from(by, Known::AgentAdopted(d)).into_event()
    }

    /// #1382: an adoption gives an agent started by hand the record a spawn would have left,
    /// once, and its worktree is one the fleet was given.
    #[test]
    fn an_adopted_agent_has_a_spawn_record_a_lead_and_a_tree_that_is_not_the_fleet_s() {
        let mut s = started_by_hand();
        let e = adoption(HAND, |_| {});
        assert_eq!(s.refuses_adoption(&e), None);
        s.apply(&e);
        let sp = s.spawn_of(HAND).unwrap();
        assert!(sp.adopted && s.adopted(HAND) && !s.adopted(LEAD));
        assert_eq!(sp.request.repo, "o/r");
        assert_eq!(sp.branch(), "fix");
        let answer = sp.result().unwrap();
        assert!(answer.ok);
        assert_eq!(answer.worktree.as_deref(), Some("/w/dv-7"));
        assert_eq!(s.roles[HAND].lead.as_deref(), Some(LEAD));
        assert_eq!(s.roles[HAND].level, Level::Implementer);
        assert!(s.given.contains(&("h".to_string(), "/w/dv-7".to_string())));
        assert_eq!(s.retire_target(HAND, "h"), None, "never removed");
        let why = s.refuses_adoption(&adoption(HAND, |_| {})).unwrap();
        assert!(why.contains("spawn record already"), "{why}");
        // The board gets the mark, and a state file keeps it.
        assert!(s.board_projection(Utc::now(), false).adopted(HAND));
        let kept: State = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert!(kept.adopted(HAND));
    }

    /// #1430: adopted without a worktree, it keeps the root its first cwd gave it.
    #[test]
    fn a_root_coordinator_above_the_trees_claims_none_of_them() {
        const ROOT: &str = "agent:h/s/coordinator";
        let mut s = State::default();
        for (path, repo) in [("/w/repos/a", "/w/repos/a"), ("/w/trees/x", "/w/repos/a")] {
            let w = serde_json::from_value(serde_json::json!(
                {"state": {"host": "h", "path": path, "repo": repo, "head": "h", "unpushed": 0,
                  "dirty": 0, "files": [], "last_commit": Utc::now()},
                 "since": Utc::now()}
            ))
            .unwrap();
            s.worktrees.insert(path.into(), w);
        }
        for agent in [ROOT, "agent:h/s/hand"] {
            s.agents.insert(
                agent.into(),
                serde_json::from_value(
                    serde_json::json!({"host": "h", "state": "idle", "since": Utc::now()}),
                )
                .unwrap(),
            );
            s.first_cwd.insert(agent.into(), "/w/repos".into());
        }
        let claim = |s: &State, who: &str| {
            s.assigned_worktrees("h")
                .into_iter()
                .find(|(a, _)| a == who)
                .and_then(|(_, t)| t)
        };
        assert_eq!(claim(&s, ROOT).as_deref(), Some("/w/repos"), "no role yet");
        s.roles.insert(
            ROOT.into(),
            serde_json::from_value(serde_json::json!(
                {"level": "root-coordinator", "by": "x", "since": Utc::now()}
            ))
            .unwrap(),
        );
        assert_eq!(claim(&s, ROOT), None);
        assert_eq!(claim(&s, "agent:h/s/hand").as_deref(), Some("/w/repos"));
        // In a checkout, or in a folder with no tree below, it stays the record.
        for at in ["/w/repos/a", "/w/repos/a/sub", "/elsewhere"] {
            s.first_cwd.insert(ROOT.into(), at.into());
            assert_eq!(claim(&s, ROOT).as_deref(), Some(at));
        }
    }

    #[test]
    fn an_adoption_without_a_worktree_keeps_the_agents_first_cwd() {
        let mut s = started_by_hand();
        s.first_cwd.insert(HAND.into(), "/w/dv-7".into());
        let want = vec![(HAND.to_string(), Some("/w/dv-7".to_string()))];
        assert_eq!(s.assigned_worktrees("h"), want);
        s.apply(&adoption(LEAD, |d| d.worktree = None));
        assert!(s.adopted(HAND));
        assert_eq!(s.assigned_worktrees("h"), want);
    }

    #[test]
    fn an_adoption_that_does_not_hold_is_refused_and_folds_as_nothing() {
        let mut s = started_by_hand();
        let other = "agent:h/s/other";
        s.apply(&crate::state::tests::up_ev(other));
        let refused = [
            (adoption(other, |_| {}), "may not adopt"),
            (
                adoption(HAND, |d| d.agent = "agent:h/s/gone".into()),
                "not up",
            ),
            (adoption(HAND, |d| d.repo = "r".into()), "<owner>/<repo>"),
            (adoption(HAND, |d| d.profile.clear()), "profile"),
            (
                adoption(HAND, |d| d.worktree = Some("w".into())),
                "absolute",
            ),
            (adoption(HAND, |d| d.lead = None), "name the lead"),
            (
                adoption(HAND, |d| d.lead = Some(other.into())),
                "is no lead",
            ),
        ];
        for (e, want) in refused {
            let why = s.refuses_adoption(&e).unwrap();
            assert!(why.contains(want), "{why}");
            s.apply(&e);
            assert!(s.spawns.is_empty(), "{want}");
        }
        // Its worktree is the main checkout.
        let mut main = s.clone();
        let tree = ev(
            ActorKind::Host,
            Known::WorktreeState(WorktreeState {
                host: "h".into(),
                path: "/w/dv-7".into(),
                repo: "/w/dv-7".into(),
                branch: None,
                head: "abc".into(),
                unpushed: 0,
                dirty: 0,
                dirty_submodules: 0,
                files: vec![],
                last_commit: Utc::now(),
                in_main: false,
                herdr: false,
            }),
        );
        main.apply(&tree.into_event());
        let why = main.refuses_adoption(&adoption(HAND, |_| {})).unwrap();
        assert!(why.contains("main checkout"), "{why}");
        // Its role names another lead, itself a lead.
        let mut led = s.clone();
        for (agent, level, lead) in [
            (other, Level::DomainLead, None),
            (HAND, Level::Implementer, Some(other.to_string())),
        ] {
            let role = AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead,
                domain: None,
            };
            led.apply(&from(other, Known::AgentRole(role)).into_event());
        }
        let why = led.refuses_adoption(&adoption(HAND, |_| {})).unwrap();
        assert!(why.contains("reports to other already"), "{why}");
        for by in [LEAD, "host:h"] {
            assert_eq!(s.refuses_adoption(&adoption(by, |_| {})), None, "{by}");
        }
        s.apply(&adoption(HAND, |_| {}));
        let taken = adoption(LEAD, |d| d.agent = other.into());
        let why = s.refuses_adoption(&taken).unwrap();
        assert!(why.contains("dv-7's worktree"), "{why}");
    }

    #[test]
    fn the_spawn_table_moves_only_along_its_listed_edges() {
        use SpawnPhaseKind as P;
        use SpawnStep as T;
        let phases = [P::Requested, P::Running, P::Up, P::Failed, P::Expired];
        let steps = [T::Start, T::Ok, T::Fail, T::Expire];
        let legal = [
            (P::Requested, T::Start, P::Running),
            (P::Requested, T::Ok, P::Up),
            (P::Requested, T::Fail, P::Failed),
            (P::Requested, T::Expire, P::Expired),
            (P::Running, T::Ok, P::Up),
            (P::Running, T::Fail, P::Failed),
            (P::Running, T::Expire, P::Expired),
            // A pane that came up after its request failed or expired is a correction.
            (P::Failed, T::Ok, P::Up),
            (P::Expired, T::Ok, P::Up),
        ];
        for from in phases {
            for step in steps {
                let want = legal
                    .iter()
                    .find(|(f, s, _)| *f == from && *s == step)
                    .map(|(_, _, to)| *to);
                assert_eq!(spawn_next(from, step), want, "{from:?} + {step:?}");
            }
        }
    }

    /// The `spawn.requested` for `dv-1` on host `h`, asked by an agent, and its id.
    fn spawn_asked() -> (Event, String) {
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-1", "agent": "agent:h/s/dv-1", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let req = ev(ActorKind::Agent, Known::SpawnRequested(Box::new(request))).into_event();
        (req.clone(), req.id)
    }

    fn spawn_started(host: &str, re: &str, run: &str) -> Event {
        let mut e = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: format!("host:{host}"),
            },
            "p",
            Known::SpawnStarted(SpawnStarted {
                agent: "agent:h/s/dv-1".into(),
                run: run.into(),
            }),
        );
        e.re = Some(re.into());
        e.into_event()
    }

    fn spawn_ok(pane: &str) -> SpawnResult {
        SpawnResult {
            branch: None,
            agent: "agent:h/s/dv-1".into(),
            ok: true,
            pane: Some(pane.into()),
            worktree: Some("/w".into()),
            error: None,
            model: None,
        }
    }

    #[test]
    fn a_live_host_answers_failed_for_a_host_silent_since_before_the_request() {
        let (req, re) = spawn_asked();
        let fail = |by: &str| {
            let mut r = spawn_ok("p");
            r.ok = false;
            r.pane = None;
            r.error = Some("host h is down".into());
            spawn_answer(by, &re, r)
        };
        let phase = |host_ts: Option<chrono::Duration>, e: &Event| {
            let mut s = State::fold(std::slice::from_ref(&req));
            if let Some(age) = host_ts {
                let mut h = crate::spawn::tests::machine_host(0.0);
                h.ts = Utc::now() - age;
                s.hosts.insert("h".into(), h);
            }
            s.apply(e);
            s.spawns[&re].result().is_some()
        };
        let silent = Some(chrono::Duration::minutes(10));
        assert!(
            phase(silent, &fail("other")),
            "silent host: another host may answer"
        );
        assert!(
            !phase(None, &fail("other")),
            "a host never heard of proves nothing"
        );
        assert!(
            !phase(Some(chrono::Duration::seconds(0)), &fail("other")),
            "a host heard from lately answers for itself"
        );
        let mut ok = spawn_ok("p");
        ok.agent = "agent:h/s/dv-1".into();
        assert!(
            !phase(silent, &spawn_answer("other", &re, ok)),
            "never an ok"
        );
    }

    /// #3033: a start with no answer gives its room back, and holds its seat all the same.
    #[test]
    fn a_start_past_its_steps_keeps_no_room_and_still_its_seat() {
        let (req, re) = spawn_asked();
        let start = spawn_started("h", &re, "run1");
        let s = State::fold(&[req, start.clone()]);
        let at = |after: chrono::Duration| {
            let now = start.ts + after;
            let room = s.unseen_spawns("h", now, now).count();
            (room, s.seat_holders(now).len())
        };
        let second = chrono::Duration::seconds(1);
        assert_eq!(at(START_KEEPS_ROOM), (1, 1));
        assert_eq!(at(START_KEEPS_ROOM + second), (0, 1));
    }

    /// #2830: each phase with the last moment at which the agent still counts as coming.
    #[test]
    fn an_agent_that_is_not_up_is_coming_only_as_long_as_a_start_takes() {
        let (req, re) = spawn_asked();
        let start = spawn_started("h", &re, "run1");
        let ok = spawn_answer("h", &re, spawn_ok("p"));
        let failed = |why: &str| {
            let mut r = spawn_ok("p");
            r.ok = false;
            r.error = Some(why.into());
            spawn_answer("h", &re, r)
        };
        let agent = "agent:h/s/dv-1";
        assert_eq!(State::default().coming(agent, req.ts), Coming::Gone);
        for (events, limit, past) in [
            (vec![&req], REQUEST_MAX_AGE, Coming::Overdue),
            (vec![&req, &start], START_KEEPS_ROOM, Coming::Overdue),
            (vec![&req, &start, &ok], UNSEEN, Coming::Gone),
        ] {
            let last = events.last().unwrap().ts;
            let s = State::fold(&events.into_iter().cloned().collect::<Vec<_>>());
            assert_eq!(s.coming(agent, last + limit), Coming::Starting);
            let second = chrono::Duration::seconds(1);
            assert_eq!(s.coming(agent, last + limit + second), past);
            // Its host says nothing any more: no waiting. One never heard of proves nothing.
            let mut s = s;
            let mut h = crate::spawn::tests::machine_host(0.0);
            h.ts = last - HOST_DOWN_AFTER;
            s.hosts.insert("h".into(), h);
            assert_eq!(s.coming(agent, last), Coming::Starting);
            assert_eq!(s.coming(agent, last + second), Coming::HostDown);
        }
        for (why, is) in [("boom", Coming::Failed), (SPAWN_EXPIRED, Coming::Overdue)] {
            let e = failed(why);
            let s = State::fold(&[req.clone(), start.clone(), e.clone()]);
            assert_eq!(s.coming(agent, e.ts), is);
        }
    }

    #[test]
    fn the_spawn_record_carries_its_running_start_then_its_answer() {
        let (req, re) = spawn_asked();
        let start = spawn_started("h", &re, "run1");
        let answer = spawn_answer("h", &re, spawn_ok("p1"));
        let answered_at = answer.ts;
        let running = State::fold(&[req.clone(), start.clone()]);
        let sp = &running.spawns[&re];
        assert!(
            matches!(&sp.phase, SpawnPhase::Running { start } if start.run == "run1"),
            "the start is data on Running, not a separate fact: {:?}",
            sp.phase
        );
        assert!(sp.result().is_none() && sp.answered().is_none());
        // The wire keeps the old shape, and a reader of it gets the same record back.
        let wire = serde_json::to_value(&running).unwrap();
        assert!(wire["spawns"][&re].get("started").is_none());
        assert_eq!(wire["spawn_started"][&re]["run"], "run1");
        let mut read: State = serde_json::from_value(wire).unwrap();
        read.read_starts();
        assert_eq!(read.spawns[&re], *sp);

        let up = State::fold(&[req, start, answer]);
        let sp = &up.spawns[&re];
        assert!(
            matches!(&sp.phase, SpawnPhase::Up { answer } if answer.at == answered_at),
            "the result and its time are the one answer on Up: {:?}",
            sp.phase
        );
        assert_eq!(sp.result().unwrap().pane.as_deref(), Some("p1"));
        assert_eq!(sp.answered(), Some(answered_at));
    }

    #[test]
    fn an_older_wire_spawn_still_folds_into_the_phase_it_describes() {
        let (req, re) = spawn_asked();
        let folded = State::fold(&[req]);
        let base = folded.spawns[&re].clone();
        let mut wire = serde_json::to_value(base).unwrap();
        let at = Utc::now();
        wire["result"] = serde_json::to_value(spawn_ok("p1")).unwrap();
        wire["answered"] = serde_json::to_value(at).unwrap();
        let sp: Spawn = serde_json::from_value(wire).unwrap();
        assert!(
            matches!(&sp.phase, SpawnPhase::Up { answer } if answer.at == at),
            "legacy result+answered wire data becomes one terminal answer"
        );
        assert_eq!(sp.result().unwrap().pane.as_deref(), Some("p1"));
    }

    #[test]
    fn a_started_spawn_answered_ok_by_its_host_is_up() {
        let (req, re) = spawn_asked();
        let events = [
            req,
            spawn_started("h", &re, "run1"),
            spawn_answer("h", &re, spawn_ok("p1")),
        ];
        let s = State::fold(&events);
        assert_eq!(s.spawn_phase(&re), SpawnPhaseKind::Up);
        assert!(
            s.spawns[&re].start().is_none(),
            "the run is data of Running; Up carries only its answer"
        );
        assert!(s.spawned.contains("agent:h/s/dv-1"));
    }

    #[test]
    fn a_start_from_another_host_or_after_the_answer_is_refused() {
        let (req, re) = spawn_asked();
        let other = State::fold(&[req.clone(), spawn_started("other", &re, "r")]);
        assert!(
            other.spawns[&re].start().is_none(),
            "only the named host starts it"
        );
        let late = State::fold(&[
            req,
            spawn_answer("h", &re, spawn_ok("p1")),
            spawn_started("h", &re, "r"),
        ]);
        assert!(
            late.spawns[&re].start().is_none(),
            "a late start of an answered spawn"
        );
    }

    #[test]
    fn a_result_from_another_host_or_a_second_ok_on_up_is_refused() {
        let (req, re) = spawn_asked();
        let other = State::fold(&[req.clone(), spawn_answer("other", &re, spawn_ok("p0"))]);
        assert_eq!(other.spawn_phase(&re), SpawnPhaseKind::Requested);
        let twice = State::fold(&[
            req,
            spawn_answer("h", &re, spawn_ok("p1")),
            spawn_answer("h", &re, spawn_ok("p2")),
        ]);
        assert_eq!(
            twice.spawns[&re].result().unwrap().pane.as_deref(),
            Some("p1")
        );
    }

    #[test]
    fn an_ok_after_the_spawn_expired_corrects_it_to_up() {
        let (req, re) = spawn_asked();
        let expired = SpawnResult {
            branch: None,
            agent: "agent:h/s/dv-1".into(),
            ok: false,
            pane: None,
            worktree: None,
            error: Some(SPAWN_EXPIRED.into()),
            model: None,
        };
        let s = State::fold(&[
            req,
            spawn_answer("h", &re, expired),
            spawn_answer("h", &re, spawn_ok("p1")),
        ]);
        assert_eq!(s.spawn_phase(&re), SpawnPhaseKind::Up);
        assert!(
            s.spawned.contains("agent:h/s/dv-1"),
            "the correction counts as spawned"
        );
    }

    #[test]
    fn held_early_answers_apply_in_time_order_so_a_later_ok_corrects_an_earlier_failure() {
        let (req, re) = spawn_asked();
        let failed = SpawnResult {
            branch: None,
            agent: "agent:h/s/dv-1".into(),
            ok: false,
            pane: None,
            worktree: None,
            error: Some("no pane".into()),
            model: None,
        };
        let t1 = Utc::now();
        let t2 = t1 + chrono::Duration::seconds(5);
        let at = |mut e: Event, ts| {
            e.ts = ts;
            e
        };
        let fail = at(spawn_answer("h", &re, failed), t1);
        let ok = at(spawn_answer("h", &re, spawn_ok("p1")), t2);
        for answers in [[fail.clone(), ok.clone()], [ok, fail]] {
            let mut log = answers.to_vec();
            log.push(req.clone());
            let s = State::fold(&log);
            assert_eq!(s.spawn_phase(&re), SpawnPhaseKind::Up, "{log:?}");
            assert_eq!(s.spawns[&re].answered(), Some(t2));
            assert!(s.spawned.contains("agent:h/s/dv-1"));
            assert!(
                s.early_spawn_results.is_empty(),
                "held answers are consumed"
            );
        }
    }

    #[test]
    fn a_spawn_that_was_never_started_still_takes_its_answer() {
        // Logs written before the started event have no `spawn.started`.
        let (req, re) = spawn_asked();
        let s = State::fold(&[req, spawn_answer("h", &re, spawn_ok("p1"))]);
        assert_eq!(s.spawn_phase(&re), SpawnPhaseKind::Up);
    }

    #[test]
    fn a_successful_spawns_cache_proof_outlives_the_spawn_records_prune() {
        let now = Utc::now();
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-1", "agent": "agent:h/s/dv-1", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let mut req = ev(ActorKind::Agent, Known::SpawnRequested(Box::new(request)));
        req.ts = now - chrono::Duration::hours(48);
        let id = req.id.clone();
        let mut res = ev(
            ActorKind::Host,
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-1".into(),
                ok: true,
                pane: None,
                worktree: Some("/w".into()),
                error: None,
                model: None,
            }),
        )
        .re(&id);
        res.ts = now - chrono::Duration::hours(47);
        let mut later = ev(
            ActorKind::Host,
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: "agent:h/s/other".into(),
                state: AgentState::Idle,
                session: None,
            }),
        );
        later.ts = now;
        let events: Vec<Event> = [req.into_event(), res.into_event(), later.into_event()].into();
        let s = State::fold(&events);
        assert!(
            s.spawns.is_empty(),
            "the 24 h spawn record itself is pruned"
        );
        assert!(
            s.spawned.contains("agent:h/s/dv-1"),
            "its compact proof stays"
        );
    }

    #[test]
    fn an_agents_assigned_worktree_is_its_spawn_result_and_never_where_its_pane_stands() {
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let res = |ok, wt: Option<&str>| SpawnResult {
            branch: None,
            agent: "agent:h/s/a".into(),
            ok,
            pane: None,
            worktree: wt.map(str::to_string),
            error: None,
            model: None,
        };
        let mut s = State::default();
        let now = Utc::now();
        s.agents.insert(
            "agent:h/s/a".into(),
            Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: now,
                worked: None,
                finished: None,
                session: String::new(),
                usage: Some(Usage {
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some("/w/other".into()),
                    ts: now,
                    behind: None,
                }),
            },
        );
        s.spawns.insert(
            "e1".into(),
            crate::state::Spawn::requested(req, "x".into(), "p".into(), now)
                .with_answer_for_test(Some(res(true, Some("/w/mine"))), Some(now)),
        );
        let want = vec![("agent:h/s/a".to_string(), Some("/w/mine".to_string()))];
        assert_eq!(
            s.assigned_worktrees("h"),
            want,
            "pane cwd /w/other is ignored"
        );
        assert!(s.assigned_worktrees("elsewhere").is_empty());
        // a failed or unanswered spawn assigns nothing
        s.spawns
            .get_mut("e1")
            .unwrap()
            .set_result_for_test(Some(res(false, Some("/w/mine"))));
        assert_eq!(s.assigned_worktrees("h")[0].1, None);
        s.spawns.get_mut("e1").unwrap().set_result_for_test(None);
        assert_eq!(s.assigned_worktrees("h")[0].1, None);
        // a spawn the agent wrote for itself assigns nothing: no record, so fail closed
        s.spawns.get_mut("e1").unwrap().by = "agent:h/s/a".into();
        s.spawns
            .get_mut("e1")
            .unwrap()
            .set_result_for_test(Some(res(true, Some("/w/foreign"))));
        assert!(s.assigned_worktrees("h").is_empty(), "self-spawn ignored");
        // a coordinator spawn stands; the agent's later self-spawn does not displace it
        let mut w1 = s.spawns["e1"].clone();
        w1.by = "agent:h/s/coord".into();
        w1.since = now - chrono::Duration::minutes(10);
        w1.set_result_for_test(Some(res(true, Some("/w/mine"))));
        s.spawns.insert("e0".into(), w1.clone());
        assert_eq!(s.assigned_worktrees("h"), want);
        // re-spawned into a new worktree: the most recent successful spawn wins
        let mut w2 = w1.clone();
        w2.since = now - chrono::Duration::minutes(5);
        w2.set_result_for_test(Some(res(true, Some("/w/second"))));
        s.spawns.insert("e00".into(), w2.clone());
        let second = vec![("agent:h/s/a".to_string(), Some("/w/second".to_string()))];
        assert_eq!(
            s.assigned_worktrees("h"),
            second,
            "W1 then W2 gives W2, whatever the key order"
        );
        // a later failed spawn does not displace it
        let mut w3 = w2;
        w3.since = now - chrono::Duration::minutes(1);
        w3.set_result_for_test(Some(res(false, None)));
        s.spawns.insert("e000".into(), w3);
        assert_eq!(s.assigned_worktrees("h"), second);
        // an agent that is down has no root
        let gone = s.agents.remove("agent:h/s/a").unwrap();
        assert!(s.assigned_worktrees("h").is_empty());
        s.agents.insert("agent:h/s/a".into(), gone);
        // an agent nobody spawned is absent: its root fails closed
        s.spawns.clear();
        assert!(s.assigned_worktrees("h").is_empty());
    }

    #[test]
    fn assigned_worktree_details_marks_only_an_in_place_spawn() {
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/a".into(),
            Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: now,
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let spawn = |request: SpawnRequested, since| {
            crate::state::Spawn::requested(request, "agent:h/s/coord".into(), "p".into(), since)
                .with_answer_for_test(
                    Some(SpawnResult {
                        branch: None,
                        agent: "agent:h/s/a".into(),
                        ok: true,
                        pane: None,
                        worktree: Some("/checkout/main".into()),
                        error: None,
                        model: None,
                    }),
                    None,
                )
        };
        s.spawns.insert("e1".into(), spawn(req.clone(), now));
        assert_eq!(
            s.assigned_worktree_details("h")[0],
            AssignedWorktree {
                agent: "agent:h/s/a".into(),
                worktree: Some("/checkout/main".into()),
                in_place: false,
                borrowed: false,
            }
        );
        let mut in_place = req;
        in_place.in_place = true;
        s.spawns.insert(
            "e2".into(),
            spawn(in_place, now + chrono::Duration::minutes(1)),
        );
        assert!(
            s.assigned_worktree_details("h")[0].in_place,
            "the latest successful spawn carries the home rule"
        );
    }

    #[test]
    fn a_borrowing_reviewer_is_marked_and_dropped_from_assigned_worktrees() {
        let up = |s: &mut State, id: &str| {
            s.agents.insert(
                id.into(),
                Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Idle,
                    since: Utc::now(),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
        };
        let mut s = State::default();
        up(&mut s, "agent:h/s/rev");
        up(&mut s, "agent:h/s/dev");
        let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "rev", "agent": "agent:h/s/rev", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        req.worktree = Some("/wt/dev".into());
        req.why = format!(
            "dev READY r#1 at {}; {}",
            "a".repeat(40),
            crate::state::MADE
        );
        let result = |agent: &str| SpawnResult {
            branch: None,
            agent: agent.into(),
            ok: true,
            pane: None,
            worktree: Some("/wt/dev".into()),
            error: None,
            model: None,
        };
        s.spawns.insert(
            "e1".into(),
            crate::state::Spawn::requested(req, "host:h".into(), "p".into(), Utc::now())
                .with_answer_for_test(Some(result("agent:h/s/rev")), None),
        );
        let d = s.assigned_worktree_details("h");
        assert!(d.iter().any(|a| a.agent == "agent:h/s/rev" && a.borrowed));
        assert!(
            s.assigned_worktrees("h")
                .iter()
                .all(|(a, _)| a != "agent:h/s/rev"),
            "the author's tree is not the reviewer's"
        );
    }

    #[test]
    fn a_handoff_chain_inherits_an_in_place_home() {
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "x", "agent": "agent:h/s/x", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let now = Utc::now();
        let spawn = |request: SpawnRequested, since, tree: &str| {
            let agent = request.agent.clone();
            crate::state::Spawn::requested(request, "agent:h/s/coord".into(), "p".into(), since)
                .with_answer_for_test(
                    Some(SpawnResult {
                        branch: None,
                        agent,
                        ok: true,
                        pane: None,
                        worktree: Some(tree.into()),
                        error: None,
                        model: None,
                    }),
                    None,
                )
        };
        let live = || Agent {
            bg_job: false,
            life: String::new(),
            host: "h".into(),
            kind: None,
            pane: None,
            state: AgentState::Idle,
            since: now,
            worked: None,
            finished: None,
            session: String::new(),
            usage: None,
        };
        let mut a = req.clone();
        a.name = "a".into();
        a.agent = "agent:h/s/a".into();
        a.in_place = true;
        let mut b = req.clone();
        b.name = "b".into();
        b.agent = "agent:h/s/b".into();
        b.worktree = Some("/main".into());
        b.replaces = Some(a.agent.clone());
        let mut c = req.clone();
        c.name = "c".into();
        c.agent = "agent:h/s/c".into();
        c.worktree = Some("/main".into());
        c.replaces = Some(b.agent.clone());
        let mut moved = req.clone();
        moved.name = "moved".into();
        moved.agent = "agent:h/s/moved".into();
        moved.worktree = Some("/other".into());
        moved.replaces = Some(c.agent.clone());
        let mut s = State::default();
        s.agents.insert(c.agent.clone(), live());
        s.agents.insert(moved.agent.clone(), live());
        let mut first = spawn(a, now, "/main");
        first.handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/b".into(),
            old_closed: true,
            name: Default::default(),
        };
        let mut second = spawn(b, now + chrono::Duration::minutes(1), "/main");
        second.handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/c".into(),
            old_closed: true,
            name: Default::default(),
        };
        let mut third = spawn(c, now + chrono::Duration::minutes(2), "/main");
        third.handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/moved".into(),
            old_closed: true,
            name: Default::default(),
        };
        s.spawns.insert("e1".into(), first);
        s.spawns.insert("e2".into(), second);
        s.spawns.insert("e3".into(), third);
        s.spawns.insert(
            "e4".into(),
            spawn(moved, now + chrono::Duration::minutes(3), "/other"),
        );
        let got = s.assigned_worktree_details("h");
        assert!(
            got.iter()
                .find(|a| a.agent == "agent:h/s/c")
                .unwrap()
                .in_place,
            "a legacy handoff chain still proves the checkout home"
        );
        assert!(
            !got.iter()
                .find(|a| a.agent == "agent:h/s/moved")
                .unwrap()
                .in_place,
            "a different checkout does not inherit it"
        );
    }

    #[test]
    fn a_hand_started_agents_root_is_where_its_host_first_saw_it() {
        let a = "agent:h/s/a".to_string();
        let use_at = |kind, cwd: &str| {
            ev(
                kind,
                Known::AgentUsage(AgentUsage {
                    agent: a.clone(),
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some(cwd.into()),
                    session: None,
                    context_tokens: None,
                    context_session: None,
                    behind: None,
                }),
            )
        };
        let mut s = State::default();
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.clone(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: None,
                }),
            )
            .into_event(),
        );
        assert!(s.assigned_worktrees("h").is_empty(), "no record yet");
        s.apply(&use_at(ActorKind::Agent, "/w/foreign").into_event());
        let mut other_host = use_at(ActorKind::Host, "/w/x");
        other_host.actor.id = "host:x".into();
        s.apply(&other_host.into_event());
        assert!(s.first_cwd.is_empty(), "only the agent's own host sets it");
        s.apply(&use_at(ActorKind::Host, "/w/mine/web").into_event());
        s.apply(&use_at(ActorKind::Host, "/w/other").into_event());
        let mine = vec![(a.clone(), Some("/w/mine/web".to_string()))];
        assert_eq!(
            s.assigned_worktrees("h"),
            mine,
            "a later cd does not move it"
        );
        assert!(s.assigned_worktrees("x").is_empty());
        // a spawned agent keeps its spawn result, and a failed spawn still fails closed
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": a, "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let spawn = |ok| {
            crate::state::Spawn::requested(
                req.clone(),
                "agent:h/s/coord".into(),
                "p".into(),
                Utc::now(),
            )
            .with_answer_for_test(
                Some(SpawnResult {
                    branch: None,
                    agent: a.clone(),
                    ok,
                    pane: None,
                    worktree: Some("/w/spawned".into()),
                    error: None,
                    model: None,
                }),
                None,
            )
        };
        s.spawns.insert("e1".into(), spawn(true));
        assert_eq!(
            s.assigned_worktrees("h")[0].1.as_deref(),
            Some("/w/spawned")
        );
        s.spawns.insert("e1".into(), spawn(false));
        assert_eq!(s.assigned_worktrees("h")[0].1, None);
        // the agent's own spawn request does not count: it falls back to where it was seen
        s.spawns.get_mut("e1").unwrap().by = a.clone();
        assert_eq!(s.assigned_worktrees("h"), mine);
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: a.clone(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        );
        assert!(s.first_cwd.is_empty(), "a new lifetime starts afresh");
    }

    #[test]
    fn a_spawn_result_folded_before_its_request_is_kept_for_that_request() {
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-1", "agent": "agent:h/s/dv-1", "host": "h", "session": "s",
            "repo": "o/r", "branch": "dv-1", "profile": "devin", "brief": "", "why": "work"
        }))
        .unwrap();
        let spawn = ev(ActorKind::Host, Known::SpawnRequested(Box::new(request))).into_event();
        let result = from(
            "host:h",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-1".into(),
                ok: true,
                pane: Some("w:dv-1".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        let wrong_host = from(
            "host:h2",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-1".into(),
                ok: false,
                pane: None,
                worktree: None,
                error: Some("not this host's answer".into()),
                model: None,
            }),
        )
        .re(&spawn.id)
        .into_event();
        let mut s = State::default();
        s.apply(&wrong_host);
        s.apply(&result);
        s.apply(&spawn);
        assert_eq!(
            s.spawns[&spawn.id].result().map(|r| r.ok),
            Some(true),
            "a replica order that answers before the request must not drop the answer"
        );
    }

    /// #201 review: a long-lived agent restarting in its pane must not lose its spawn record to
    /// the 24 h prune while it is down for a moment.
    #[test]
    fn an_agent_that_left_its_pane_keeps_its_spawn_record_for_its_return() {
        let t0 = Utc::now();
        let at = |hours: i64, body| {
            let mut e = ev(ActorKind::Host, body).into_event();
            e.ts = t0 + chrono::Duration::hours(hours);
            e
        };
        let a = "agent:h/s/a";
        let up = || {
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            })
        };
        let down = |reason: &str| {
            Known::AgentDown(AgentDown {
                agent: a.into(),
                reason: Some(reason.into()),
                session: None,
            })
        };
        let spawn = |s: &mut State| {
            let req: SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": "a", "agent": a, "host": "h", "session": "s", "repo": "o/r",
                "branch": "b", "profile": "p", "brief": "", "why": "t"
            }))
            .unwrap();
            s.spawns.insert(
                "sp".into(),
                crate::state::Spawn::requested(req, "x".into(), "p".into(), t0)
                    .with_answer_for_test(None, Some(t0)),
            );
        };
        let mut s = State::default();
        spawn(&mut s);
        s.apply(&at(0, up()));
        s.apply(&at(25, down("agent left the pane")));
        assert!(s.spawns.contains_key("sp"), "left, not closed");
        s.apply(&at(26, up()));
        assert!(s.spawns.contains_key("sp") && !s.agents.returning("agent:h/s/a"));
        // a real close still lets it go
        s.apply(&at(27, down("pane closed")));
        s.apply(&at(60, up()));
        s.apply(&at(61, down("pane closed")));
        assert!(!s.spawns.contains_key("sp"));
    }

    /// #732: the pane `finish_up` closes is the agent's recorded one, which may differ from the
    /// pane its spawn result named; its down still proves the replaced incarnation closed.
    #[test]
    fn a_replaced_agents_down_in_a_moved_pane_still_closes_its_handoff() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let mut target = spawn_req_ev(a, None);
        target.ts -= chrono::Duration::minutes(1);
        let mut answer = spawn_result_ev(&target, a, true, None);
        if let Body::Known(Known::SpawnResult(r)) = &mut answer.body {
            r.pane = Some("w:1".into());
        }
        let replacement = handoff_req_ev(b, a);
        let ok = spawn_result_ev(&replacement, b, true, None);
        let up = ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: Some("w:2".into()),
            }),
        )
        .into_event();
        let down = ev(
            ActorKind::Host,
            Known::AgentDown(AgentDown {
                agent: a.into(),
                reason: Some("pane closed".into()),
                session: None,
            }),
        )
        .into_event();
        let s = State::fold([&target, &answer, &replacement, &ok, &up, &down]);
        assert!(matches!(
            s.spawns[&target.id].handoff,
            crate::handoff::Handoff::Replaced {
                old_closed: true,
                ..
            }
        ));
    }

    /// #732: the sequencer resolves a legacy agent-id `replaces` as the fold does, by the
    /// request's time, so a later-stamped respawn sequenced first does not decide it.
    #[test]
    fn a_handoff_request_is_judged_against_the_incarnation_the_fold_picks() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let mut first = spawn_req_ev(a, None);
        first.ts -= chrono::Duration::minutes(2);
        let request = handoff_req_ev(b, a);
        let mut respawn = spawn_req_ev(a, None);
        respawn.ts = request.ts + chrono::Duration::minutes(1);
        let mut s = State::fold([&first, &respawn]);
        s.spawns.get_mut(&respawn.id).unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/c".into(),
            old_closed: false,
            name: Default::default(),
        };
        assert_eq!(s.refuses_handoff_request(&request), None);
    }

    #[test]
    fn a_manual_handoff_requested_by_the_caller_moves_the_implementer() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let target = spawn_req_ev(a, None);
        let mut replacement = handoff_req_ev(b, a);
        replacement.actor = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/lead".into(),
        };
        let ok = spawn_result_ev(&replacement, b, true, None);
        let s = State::fold([&target, &replacement, &ok]);
        let by_scan = s.successful_replacement_spawn_of(a);
        assert_eq!(by_scan.map(|sp| sp.request.agent.as_str()), Some(b));
        let all = s.successful_replacements();
        assert_eq!(all, BTreeMap::from([(a.to_string(), b.to_string())]));
        // Two equally new records of the handoff: both readings still name the same agent.
        let mut tied = s.clone();
        let twin = tied.spawns[&replacement.id].clone();
        tied.spawns.insert("twin".into(), twin);
        let by_scan = tied.successful_replacement_spawn_of(a).unwrap();
        assert_eq!(by_scan.request.agent, tied.successful_replacements()[a]);
    }

    #[test]
    fn a_spawn_that_never_opened_the_handoff_does_not_move_the_implementer() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let replacement = handoff_req_ev(b, a);
        let ok = spawn_result_ev(&replacement, b, true, None);
        // No spawn of `a` ever folded, so the request could not open any incarnation's
        // handoff. Its ok answer alone is not replacement evidence for the PR lifecycle.
        let s = State::fold([&replacement, &ok]);
        assert!(s.successful_replacement_spawn_of(a).is_none());
        assert!(s.successful_replacements().is_empty());
    }

    #[test]
    fn a_successful_handoffs_authority_ends_when_the_replaced_agent_reincarnates() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let target = spawn_req_ev(a, None);
        let replacement = handoff_req_ev(b, a);
        let ok = spawn_result_ev(&replacement, b, true, None);
        let reincarnation = spawn_req_ev(a, None);
        let before = State::fold([&target, &replacement, &ok]);
        assert!(
            before.takes_over(b, a, "host:h"),
            "the current replaced incarnation proves the takeover"
        );
        let after = State::fold([&target, &replacement, &ok, &reincarnation]);
        assert!(
            !after.takes_over(b, a, "host:h"),
            "once the id is a new incarnation, the old handoff is no authority over its work"
        );
    }

    #[test]
    fn a_spawn_id_handoff_is_incarnation_scoped_too() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let target = spawn_req_ev(a, None);
        let replacement = handoff_req_ev(b, &target.id);
        let ok = spawn_result_ev(&replacement, b, true, None);
        let before = State::fold([&target, &replacement, &ok]);
        assert!(before.takes_over(b, a, "host:h"));
        let reincarnation = spawn_req_ev(a, None);
        let after = State::fold([&target, &replacement, &ok, &reincarnation]);
        assert!(
            !after.takes_over(b, a, "host:h"),
            "even when `replaces` names the old spawn id, authority does not reach the new incarnation"
        );
    }

    #[test]
    fn only_the_replacement_the_handoff_names_has_authority() {
        let (a, b, c) = ("agent:h/s/a", "agent:h/s/b", "agent:h/s/c");
        let target = spawn_req_ev(a, None);
        let named = handoff_req_ev(c, a);
        let named_ok = spawn_result_ev(&named, c, true, None);
        let other = handoff_req_ev(b, a);
        let other_ok = spawn_result_ev(&other, b, true, None);
        let s = State::fold([&target, &named, &named_ok, &other, &other_ok]);
        assert!(s.takes_over(c, a, "host:h"));
        assert!(
            !s.takes_over(b, a, "host:h"),
            "an ok spawn of another agent does not borrow the handoff's proof"
        );
    }

    #[test]
    fn a_failed_replacement_corrected_to_up_has_takeover_authority() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let target = spawn_req_ev(a, None);
        let replacement = handoff_req_ev(b, a);
        let failed = spawn_result_ev(&replacement, b, false, Some("brief did not start"));
        let corrected = spawn_result_ev(&replacement, b, true, None);
        let s = State::fold([&target, &replacement, &failed, &corrected]);
        assert!(
            s.takes_over(b, a, "host:h"),
            "the same attempt's later up correction is the successful replacement"
        );
    }

    #[test]
    fn a_replaced_earlier_incarnation_does_not_move_the_current_implementer() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let (a, b) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2");
        let up = |agent: &str| {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: agent.into(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    state: AgentState::Working,
                    pane: Some(format!("w:{agent}")),
                }),
            )
            .into_event()
        };
        let target = spawn_req_ev(a, None);
        let replacement = handoff_req_ev(b, a);
        let reincarnation = spawn_req_ev(a, None);
        let ok = spawn_result_ev(&replacement, b, true, None);
        let s = State::fold([
            &target,
            &up(a),
            &ready_by(a, "o/r", 7, sha),
            &replacement,
            &reincarnation,
            &ok,
            &up(b),
        ]);
        assert_eq!(
            s.implementer_of("o/r", 7),
            Some(a),
            "the replacement's proof is of an earlier incarnation, not of the current implementer id"
        );
    }

    #[test]
    fn a_failed_handoff_does_not_copy_what_the_replaced_agent_delivered() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let (a, b) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2");
        let up = |agent: &str| {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: agent.into(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    state: AgentState::Working,
                    pane: Some(format!("w:{agent}")),
                }),
            )
            .into_event()
        };
        let target = spawn_req_ev(a, None);
        let replacement = handoff_req_ev(b, a);
        let failed = spawn_result_ev(&replacement, b, false, Some("brief did not start"));
        let s = State::fold([
            &target,
            &up(a),
            &ready_by(a, "o/r", 7, sha),
            &replacement,
            &failed,
            &up(b),
        ]);
        assert!(
            !s.delivered.contains_key(b),
            "a failed replacement is not the implementer who delivered"
        );
    }

    #[test]
    fn a_handoff_proven_after_the_replacement_is_up_still_copies_what_it_delivered() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let (a, b) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2");
        let up = |agent: &str| {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: agent.into(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    state: AgentState::Working,
                    pane: Some(format!("w:{agent}")),
                }),
            )
            .into_event()
        };
        let target = spawn_req_ev(a, None);
        let replacement = handoff_req_ev(b, a);
        let ok = spawn_result_ev(&replacement, b, true, None);
        let s = State::fold([
            &target,
            &up(a),
            &ready_by(a, "o/r", 7, sha),
            &replacement,
            &up(b),
            &ok,
        ]);
        assert_eq!(
            s.delivered.get(b).map(|d| d.what.as_str()),
            Some("READY o/r#7"),
            "the proof can fold after agent.up: the replacement still continues the delivery"
        );
    }

    #[test]
    fn a_handoff_home_is_inherited_only_through_the_proven_handoff() {
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "x", "agent": "agent:h/s/x", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let now = Utc::now();
        let spawn = |request: SpawnRequested, since, tree: &str| {
            let agent = request.agent.clone();
            crate::state::Spawn::requested(request, "agent:h/s/coord".into(), "p".into(), since)
                .with_answer_for_test(
                    Some(SpawnResult {
                        branch: None,
                        agent,
                        ok: true,
                        pane: None,
                        worktree: Some(tree.into()),
                        error: None,
                        model: None,
                    }),
                    None,
                )
        };
        let mut a = req.clone();
        a.name = "a".into();
        a.agent = "agent:h/s/a".into();
        a.in_place = true;
        let mut b = req.clone();
        b.name = "b".into();
        b.agent = "agent:h/s/b".into();
        b.worktree = Some("/main".into());
        b.replaces = Some(a.agent.clone());
        let mut s = State::default();
        s.agents.insert(
            b.agent.clone(),
            Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: now,
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.spawns.insert("e1".into(), spawn(a, now, "/main"));
        s.spawns.insert(
            "e2".into(),
            spawn(b, now + chrono::Duration::minutes(1), "/main"),
        );
        assert!(
            !s.assigned_worktree_details("h")
                .iter()
                .find(|a| a.agent == "agent:h/s/b")
                .unwrap()
                .in_place,
            "a bare successful spawn that claims `replaces` never opened the handoff"
        );
    }

    fn queue_ev(host: &str, target: &str) -> Known {
        Known::SpawnQueued(SpawnQueued {
            target: target.into(),
            args: vec![target.into()],
            host: host.into(),
            dir: "/w".into(),
            reason: "host box is over its spawn limits: load".into(),
        })
    }

    fn unqueue_ev(outcome: Unqueued) -> Known {
        Known::SpawnUnqueued(SpawnUnqueued {
            outcome,
            detail: String::new(),
        })
    }

    fn queue_phase(s: &State, id: &str) -> crate::queued::Phase {
        s.queued[id].phase.clone()
    }

    /// A minimal `spawn.requested` body — what the queue retry re-issues.
    fn spawn_req() -> Known {
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-1", "agent": "agent:box/s/dv-1", "host": "box", "session": "s",
            "repo": "r", "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        Known::SpawnRequested(Box::new(request))
    }

    #[test]
    fn a_queued_spawn_waits_until_its_host_starts_it_or_its_requester_drops_it() {
        let mut s = State::default();
        let (a, b) = (
            by("agent:box/s/lead", queue_ev("box", "o/r#7")),
            by("agent:box/s/lead", queue_ev("box", "o/r#7")),
        );
        let (ia, ib) = (a.id.clone(), b.id.clone());
        s.apply(&a.into_event());
        s.apply(&b.into_event());
        assert_eq!(s.queued[&ia].by, "agent:box/s/lead");
        assert_eq!(s.queued.len(), 2);
        assert_eq!(
            queue_phase(&s, &ia),
            crate::queued::Phase::Waiting { tries: 0 }
        );
        // Only its host ends it; only its requester drops it.
        s.apply(
            &by("host:other", unqueue_ev(Unqueued::Started))
                .re(&ia)
                .into_event(),
        );
        s.apply(
            &by("agent:box/s/x", unqueue_ev(Unqueued::Dropped))
                .re(&ia)
                .into_event(),
        );
        s.apply(
            &by("host:box", unqueue_ev(Unqueued::Dropped))
                .re(&ib)
                .into_event(),
        );
        assert_eq!(s.queued.len(), 2, "{:?}", s.queued.keys());
        s.apply(
            &by("host:box", unqueue_ev(Unqueued::Started))
                .re(&ia)
                .into_event(),
        );
        s.apply(
            &by("agent:box/s/lead", unqueue_ev(Unqueued::Dropped))
                .re(&ib)
                .into_event(),
        );
        assert!(
            matches!(
                queue_phase(&s, &ia),
                crate::queued::Phase::Left {
                    outcome: Unqueued::Started,
                    ..
                }
            ),
            "{:?}",
            s.queued[&ia].phase
        );
        assert!(
            matches!(
                queue_phase(&s, &ib),
                crate::queued::Phase::Left {
                    outcome: Unqueued::Dropped,
                    ..
                }
            ),
            "{:?}",
            s.queued[&ib].phase
        );
    }

    /// A `spawn.requested` naming the entry in `re` is the start: it closes the entry itself,
    /// so a host that stops after writing it never retries the entry a second time.
    #[test]
    fn a_queue_request_closes_the_entry_it_names_and_a_second_is_refused() {
        let mut s = State::default();
        let q = by("agent:box/s/lead", queue_ev("box", "o/r#7"));
        let iq = q.id.clone();
        s.apply(&q.into_event());
        let retry = by(
            "host:box",
            Known::SpawnRetry(crate::event::SpawnRetry { attempt: 1 }),
        );
        let retry_at = retry.ts;
        s.apply(&retry.re(&iq).into_event());
        assert_eq!(
            queue_phase(&s, &iq),
            crate::queued::Phase::Trying {
                attempt: 1,
                at: retry_at
            }
        );
        let req = by("agent:box/s/lead", spawn_req()).re(&iq);
        let ir = req.id.clone();
        s.apply(&req.into_event());
        assert!(s.spawns.contains_key(&ir));
        assert!(
            matches!(
                queue_phase(&s, &iq),
                crate::queued::Phase::Left {
                    outcome: Unqueued::Started,
                    spawn: Some(spawn),
                    ..
                } if spawn == ir
            ),
            "{:?}",
            s.queued[&iq].phase
        );
        // A second request for the entry never existed: no spawn record, the outcome stands.
        let req2 = by("agent:box/s/lead", spawn_req()).re(&iq);
        let ir2 = req2.id.clone();
        s.apply(&req2.into_event());
        assert!(!s.spawns.contains_key(&ir2));
        // And a drop after the start is refused too.
        s.apply(
            &by("agent:box/s/lead", unqueue_ev(Unqueued::Dropped))
                .re(&iq)
                .into_event(),
        );
        assert!(matches!(
            queue_phase(&s, &iq),
            crate::queued::Phase::Left {
                outcome: Unqueued::Started,
                ..
            }
        ));
    }

    /// The drop-vs-start race: whichever folds first wins. A drop that beats the request makes
    /// the request not exist — a dropped spawn cannot start.
    #[test]
    fn a_drop_that_folded_first_refuses_the_retry_request() {
        let mut s = State::default();
        let q = by("agent:box/s/lead", queue_ev("box", "o/r#7"));
        let iq = q.id.clone();
        s.apply(&q.into_event());
        s.apply(
            &by(
                "host:box",
                Known::SpawnRetry(crate::event::SpawnRetry { attempt: 1 }),
            )
            .re(&iq)
            .into_event(),
        );
        s.apply(
            &by("agent:box/s/lead", unqueue_ev(Unqueued::Dropped))
                .re(&iq)
                .into_event(),
        );
        assert!(matches!(
            queue_phase(&s, &iq),
            crate::queued::Phase::Left {
                outcome: Unqueued::Dropped,
                ..
            }
        ));
        let req = by("agent:box/s/lead", spawn_req()).re(&iq);
        let ir = req.id.clone();
        s.apply(&req.into_event());
        assert!(!s.spawns.contains_key(&ir), "a dropped spawn never starts");
    }

    /// Only the entry's requester starts it; only its host claims it.
    #[test]
    fn a_strangers_request_or_claim_moves_no_queue_entry() {
        let mut s = State::default();
        let q = by("agent:box/s/lead", queue_ev("box", "o/r#7"));
        let iq = q.id.clone();
        s.apply(&q.into_event());
        for who in ["host:other", "agent:box/s/lead"] {
            s.apply(
                &by(
                    who,
                    Known::SpawnRetry(crate::event::SpawnRetry { attempt: 1 }),
                )
                .re(&iq)
                .into_event(),
            );
        }
        let req = by("agent:box/s/other", spawn_req()).re(&iq);
        let ir = req.id.clone();
        s.apply(&req.into_event());
        assert_eq!(
            queue_phase(&s, &iq),
            crate::queued::Phase::Waiting { tries: 0 }
        );
        assert!(!s.spawns.contains_key(&ir));
    }

    /// The retry's `decide` may reroute: the request starts whichever host it names, and the
    /// retrying host's `started` (kept for older hubs) never stands in for the request.
    #[test]
    fn a_rerouted_retry_starts_and_only_its_request_says_started() {
        let mut s = State::default();
        let q = by("agent:box/s/lead", queue_ev("box", "o/r#7"));
        let iq = q.id.clone();
        s.apply(&q.into_event());
        s.apply(
            &by(
                "host:box",
                Known::SpawnRetry(crate::event::SpawnRetry { attempt: 1 }),
            )
            .re(&iq)
            .into_event(),
        );
        // The fallback folds first (the request is still spooled): it must not close it.
        s.apply(
            &by("host:box", unqueue_ev(Unqueued::Started))
                .re(&iq)
                .into_event(),
        );
        assert!(queue_phase(&s, &iq).open(), "{:?}", queue_phase(&s, &iq));
        let mut rerouted = spawn_req();
        if let Known::SpawnRequested(r) = &mut rerouted {
            r.host = "other".into();
        }
        let req = by("agent:box/s/lead", rerouted).re(&iq);
        let ir = req.id.clone();
        s.apply(&req.into_event());
        assert_eq!(s.spawns[&ir].request.host, "other");
        assert!(matches!(
            queue_phase(&s, &iq),
            crate::queued::Phase::Left {
                outcome: Unqueued::Started,
                spawn: Some(_),
                ..
            }
        ));
    }

    /// The retry's request may fold before its entry: it starts the entry on replay, unless
    /// an older drop replays first.
    #[test]
    fn a_request_before_its_entry_replays_in_time_order() {
        for dropped in [false, true] {
            let q = by("agent:box/s/lead", queue_ev("box", "o/r#7"));
            let iq = q.id.clone();
            let drop_ = by("agent:box/s/lead", unqueue_ev(Unqueued::Dropped))
                .re(&iq)
                .into_event();
            let mut req = by("agent:box/s/lead", spawn_req()).re(&iq).into_event();
            req.ts = drop_.ts + chrono::Duration::seconds(1);
            let mut s = State::default();
            // Folded newest first: only the replay's sort puts the drop ahead.
            s.apply(&req);
            if dropped {
                s.apply(&drop_);
            }
            assert!(s.spawns.is_empty(), "it waits for its entry");
            s.apply(&q.into_event());
            assert_eq!(s.spawns.contains_key(&req.id), !dropped);
        }
    }

    /// A log from before tells named their entry: the close after one is already told.
    #[test]
    fn a_tell_without_re_covers_the_close_that_follows_it() {
        let mut s = State::default();
        let q = by("agent:box/s/lead", queue_ev("box", "o/r#7"));
        let iq = q.id.clone();
        s.apply(&q.into_event());
        s.apply(
            &by(
                "host:box",
                Known::MsgSent(MsgSent {
                    to: "agent:box/s/lead".into(),
                    kind: "SPAWN-FAILED".into(),
                    reference: "o/r#7".into(),
                    text: "nope".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
            .into_event(),
        );
        s.apply(
            &by("host:box", unqueue_ev(Unqueued::Expired))
                .re(&iq)
                .into_event(),
        );
        assert!(matches!(
            queue_phase(&s, &iq),
            crate::queued::Phase::Left { told: true, .. }
        ));
    }

    /// A retry claim or an outcome that folds before its `spawn.queued` (a merge is not
    /// causal) waits and replays when the entry arrives, writer check included.
    #[test]
    fn a_queue_event_before_the_entry_waits_for_it() {
        let mut s = State::default();
        let q = by("agent:box/s/lead", queue_ev("box", "o/r#7"));
        let iq = q.id.clone();
        // A retry claim, a foreign host's outcome and the host's own all arrive early.
        let retry = by(
            "host:box",
            Known::SpawnRetry(crate::event::SpawnRetry { attempt: 1 }),
        )
        .re(&iq);
        // Older than the host's own: it would win if the replay skipped the writer check.
        let wrong = by("host:other", unqueue_ev(Unqueued::Expired)).re(&iq);
        let fail = by("host:box", unqueue_ev(Unqueued::Failed)).re(&iq);
        s.apply(&retry.into_event());
        s.apply(&fail.into_event());
        s.apply(&wrong.into_event());
        s.apply(&q.into_event());
        assert!(!s.early_queue_events.contains_key(&iq));
        assert!(
            matches!(
                queue_phase(&s, &iq),
                crate::queued::Phase::Left {
                    outcome: Unqueued::Failed,
                    ..
                }
            ),
            "{:?}",
            s.queued[&iq].phase
        );
    }

    /// A `Failed`/`Expired` close is owed its tell: `told` flips only when the host's
    /// `SPAWN-FAILED` naming the entry folds, not before.
    #[test]
    fn a_failed_close_is_owed_its_tell_until_the_tell_folds() {
        let mut s = State::default();
        let q = by("agent:box/s/lead", queue_ev("box", "o/r#7"));
        let iq = q.id.clone();
        s.apply(&q.into_event());
        s.apply(
            &by("host:box", unqueue_ev(Unqueued::Failed))
                .re(&iq)
                .into_event(),
        );
        let untold = |s: &State| {
            matches!(
                queue_phase(s, &iq),
                crate::queued::Phase::Left {
                    outcome: Unqueued::Failed,
                    told: false,
                    ..
                }
            )
        };
        assert!(untold(&s));
        // Another host's or an agent's SPAWN-FAILED does not mark it.
        let tell = |actor: &str| {
            by(
                actor,
                Known::MsgSent(MsgSent {
                    to: "agent:box/s/lead".into(),
                    kind: "SPAWN-FAILED".into(),
                    reference: "o/r#7".into(),
                    text: "nope".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
            .re(&iq)
            .into_event()
        };
        s.apply(&tell("host:other"));
        s.apply(&tell("agent:box/s/lead"));
        assert!(untold(&s));
        s.apply(&tell("host:box"));
        assert!(matches!(
            queue_phase(&s, &iq),
            crate::queued::Phase::Left {
                outcome: Unqueued::Failed,
                told: true,
                ..
            }
        ));
    }

    /// `Left` entries are the proof of the outcome for SPAWN_KEPT, then they prune; an open
    /// entry never does.
    #[test]
    fn a_left_queue_entry_prunes_a_day_after_it_closed() {
        let t0 = "2026-12-14T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let mut s = State::default();
        let (q, w) = (
            by("agent:box/s/lead", queue_ev("box", "o/r#7")),
            by("agent:box/s/lead", queue_ev("box", "o/r#8")),
        );
        let (iq, iw) = (q.id.clone(), w.id.clone());
        for ev in [q, w] {
            let mut ev = ev.into_event();
            ev.ts = t0;
            s.apply(&ev);
        }
        let mut drop_ = by("agent:box/s/lead", unqueue_ev(Unqueued::Dropped))
            .re(&iq)
            .into_event();
        drop_.ts = t0 + chrono::Duration::hours(2);
        s.apply(&drop_);
        // A Waiting entry past MAX_WAIT is `due`'s to expire, not the pruner's.
        let mut tick = by(
            "host:box",
            Known::SpawnRetry(crate::event::SpawnRetry { attempt: 1 }),
        )
        .re(&iw)
        .into_event();
        tick.ts = t0 + chrono::Duration::hours(27);
        s.apply(&tick);
        assert!(
            !s.queued.contains_key(&iq),
            "Left pruned a day after closing"
        );
        assert!(
            matches!(
                queue_phase(&s, &iw),
                crate::queued::Phase::Trying { attempt: 1, .. }
            ),
            "an open entry is never pruned"
        );
    }

    /// #1218: a spawn its host runs stays pending past the request's age, and a starting agent
    /// that is already up holds one seat.
    #[test]
    fn a_long_running_spawn_is_pending_and_a_starting_agent_holds_one_seat() {
        let a = "agent:h/s/a";
        let mut s = State::default();
        s.apply(&crate::state::tests::spawn_req_ev(a, None));
        let later = Utc::now() + crate::state::REQUEST_MAX_AGE * 2;
        assert!(s.seat_holders(later).is_empty(), "never started: expired");
        let sp = s.spawns.values_mut().next().unwrap();
        sp.set_start_for_test("run", Utc::now());
        assert_eq!(s.seat_holders(later).len(), 1, "running");
        s.apply(&crate::state::tests::up_ev(a));
        assert_eq!(s.seat_holders(Utc::now()).len(), 1, "up and still starting");
    }

    /// #1219: readers take the branch a `spawn.result` names; one in the old shape names none,
    /// and the request's stands.
    #[test]
    fn a_spawns_branch_is_the_one_its_answer_names_else_the_asked_one() {
        let mut s = State::default();
        s.apply(&crate::state::tests::spawn_req_ev("agent:h/s/a", None));
        let sp = s.spawns.values_mut().next().unwrap();
        let old: SpawnResult =
            serde_json::from_value(serde_json::json!({"agent": "agent:h/s/a", "ok": true}))
                .unwrap();
        sp.set_result_for_test(Some(old.clone()));
        assert_eq!(sp.branch(), "b");
        sp.set_result_for_test(Some(SpawnResult {
            branch: Some("b-2".into()),
            ..old
        }));
        assert_eq!(sp.branch(), "b-2");
    }

    #[test]
    fn a_spawn_names_its_trees_and_whether_the_fleet_made_one() {
        let read = |asked: Option<&str>, in_place: bool, answer: Option<(bool, &str)>| {
            let mut req: SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "o/r",
                "branch": "a", "profile": "p", "brief": "x", "why": "t"
            }))
            .unwrap();
            req.worktree = asked.map(Into::into);
            req.in_place = in_place;
            let result = answer.map(|(ok, tree)| SpawnResult {
                branch: None,
                agent: "agent:h/s/a".into(),
                ok,
                pane: None,
                worktree: Some(tree.into()),
                error: None,
                model: None,
            });
            let at = result.is_some().then(Utc::now);
            let sp = Spawn::requested(req, "x".into(), "p".into(), Utc::now())
                .with_answer_for_test(result, at);
            let own = |t: Option<&str>| t.map(str::to_string);
            let trees: Vec<String> = sp.trees().map(Into::into).collect();
            (
                trees.join(" "),
                own(sp.landed()),
                own(sp.fleet_made()),
                sp.stands(),
            )
        };
        let w = |t: &str| Some(t.to_string());
        for (what, got, want) in [
            (
                "unanswered",
                read(None, false, None),
                ("", None, None, true),
            ),
            (
                "given a tree",
                read(Some("/a"), false, None),
                ("/a", None, None, true),
            ),
            (
                "new tree",
                read(None, false, Some((true, "/b"))),
                ("/b", w("/b"), w("/b"), true),
            ),
            (
                "its undo left it",
                read(None, false, Some((false, "/b"))),
                ("/b", None, w("/b"), false),
            ),
            (
                "landed in one",
                read(Some("/a"), false, Some((true, "/b"))),
                ("/a /b", w("/b"), None, true),
            ),
            (
                "in place",
                read(None, true, Some((true, "/b"))),
                ("/b", w("/b"), None, true),
            ),
        ] {
            let (trees, landed, made, stands) = want;
            assert_eq!(got, (trees.to_string(), landed, made, stands), "{what}");
        }
    }
}
