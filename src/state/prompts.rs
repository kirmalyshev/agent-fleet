//! The clock of an agent at its program's prompts (#2891): since its first question, over the
//! gaps in which nothing it did got anywhere. An agent whose program asks before `agent-fleet
//! read` meets one question per ring, and each denial would else start the time anew. The log
//! holds no tool call, so "got nowhere" is what it does hold: a message that was unread at the
//! first question still is, no commit, no new task, no tell or read of its own, no person's
//! prompt, and each turn in between shorter than [`PROMPT_GAP_WORK`]. In doubt the clock starts
//! anew, and the agent stays.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::event::AgentState;
use crate::program::Program;
use crate::state::State;

/// The longest turn between two prompts that counts as none of its work: a ring, the read it
/// asks for and the denial take seconds, and a turn that wrote something takes longer.
pub(crate) const PROMPT_GAP_WORK: Duration = Duration::minutes(2);

/// How far before a turn a person's prompt or key may stand and still have begun it: the hook,
/// the multiplexer's `working` and the terminal's time do not land in one instant.
pub(crate) const TURN_SLACK: Duration = Duration::seconds(30);

/// How soon after it came up the first prompt of a spawned agent is its brief.
const BRIEF_WITHIN: Duration = Duration::minutes(5);

/// What an up agent was given to do since it last rested, as far as the log says.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PromptSaid {
    /// When its turn began: where work followed a rest, not where it followed a prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub began: Option<DateTime<Utc>>,
    /// The last prompt a person gave it. A doorbell takes it away never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<DateTime<Utc>>,
    /// It said it was given a prompt: the next one is not its spawn's brief.
    #[serde(default)]
    pub heard: bool,
    /// Its turn or prompt, and since when, that a re-up of the same life wrote over with a
    /// rest (#2924): the next report is judged against it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_up: Option<(AgentState, DateTime<Utc>)>,
}

/// How often a ring for one message may end at a prompt before it is not rung again.
pub(crate) const PROMPT_RINGS: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "at", rename_all = "snake_case")]
pub enum PromptPhase {
    Blocked,
    /// A turn since the last prompt, or since the rest after it (`prompted` false).
    Working {
        /// Its wire name is one nothing in [`Prompted`] has: flattened there, the two were one
        /// key, and no state with this phase read back (#2923). Absent in what that build
        /// wrote: the clock then starts anew, as it does in doubt.
        #[serde(rename = "working_since", default)]
        since: DateTime<Utc>,
        prompted: bool,
    },
    Rest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Prompted {
    /// The first question.
    pub since: DateTime<Utc>,
    pub life: String,
    /// When the turn that ended at the first question began. `None`: not known, which the
    /// cleanup by itself reads as a person's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub begun: Option<DateTime<Utc>>,
    /// A prompt a person gave began that turn.
    #[serde(default)]
    pub person: bool,
    #[serde(flatten)]
    pub phase: PromptPhase,
    /// The messages unread at the first question.
    pub first: Vec<String>,
    /// How many prompts met each unread message, by its id.
    pub met: BTreeMap<String, u32>,
}

/// The permission prompts of one agent life (#2894): what `asking` counts.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PermissionAsks {
    pub life: String,
    /// When each prompt began, the newest [`KEPT`].
    #[serde(default)]
    pub at: Vec<DateTime<Utc>>,
    /// When its program said that a question, not a permission, waits.
    #[serde(default)]
    pub questions: Vec<DateTime<Utc>>,
    /// A tell of this life went out.
    #[serde(default)]
    pub told: bool,
    /// It asked for a sandbox it did not get, so it asks at each command (#2890).
    #[serde(default)]
    pub unsandboxed: bool,
    /// It asks nothing and has no guard: its host said so (#2894).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unguarded: bool,
}

/// The last start on a host that asked for a sandbox it did not get (#2890).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NoSandbox {
    pub agent: String,
    /// The program's own words.
    pub why: String,
    pub at: DateTime<Utc>,
}

/// What a tell of them starts its reference with.
pub(crate) const ASKS_REF: &str = "asks:";

/// How many times are kept: more than the rule counts to.
const KEPT: usize = 8;

fn keep(list: &mut Vec<DateTime<Utc>>, at: DateTime<Utc>) {
    list.push(at);
    let over = list.len().saturating_sub(KEPT);
    list.drain(..over);
}

/// The one transition table: the clock of `was` once its agent is seen in `state` at `ts` with
/// `unread` messages. `progress`: it has a new task or told something since the first question.
fn next(
    was: Option<Prompted>,
    state: AgentState,
    ts: DateTime<Utc>,
    life: &str,
    unread: &[String],
    progress: bool,
    (begun, said): (DateTime<Utc>, Option<PromptSaid>),
) -> Option<Prompted> {
    use PromptPhase::{Blocked, Rest, Working};
    let was = was.filter(|p| p.life == life);
    let holds = |p: &Prompted| !progress && p.first.iter().any(|id| unread.contains(id));
    let short = |since: DateTime<Utc>| ts - since < PROMPT_GAP_WORK;
    let to = |mut p: Prompted, phase| {
        p.phase = phase;
        Some(p)
    };
    let fresh = || Prompted {
        since: ts,
        life: life.to_string(),
        begun: Some(begun),
        person: said
            .and_then(|s| s.person)
            .is_some_and(|at| at >= begun - TURN_SLACK),
        phase: Blocked,
        first: unread.to_vec(),
        met: unread.iter().map(|id| (id.clone(), 1)).collect(),
    };
    match state {
        AgentState::Blocked => {
            let Some(mut p) = was else {
                return Some(fresh());
            };
            let goes_on = match p.phase {
                Blocked => return Some(p),
                Working { since, .. } => short(since) && holds(&p),
                Rest => holds(&p),
            };
            if !goes_on {
                return Some(fresh());
            }
            for id in unread {
                *p.met.entry(id.clone()).or_default() += 1;
            }
            to(p, Blocked)
        }
        AgentState::Working => {
            let p = was?;
            match p.phase {
                Working { .. } => Some(p),
                Blocked | Rest if holds(&p) => {
                    let prompted = p.phase == Blocked;
                    to(
                        p,
                        Working {
                            since: ts,
                            prompted,
                        },
                    )
                }
                Blocked | Rest => None,
            }
        }
        AgentState::Idle | AgentState::Done => {
            let p = was?;
            let goes_on = match p.phase {
                Rest => return Some(p),
                Blocked => holds(&p),
                // A turn that met no prompt got past it.
                Working { since, prompted } => prompted && short(since) && holds(&p),
            };
            if goes_on { to(p, Rest) } else { None }
        }
        AgentState::Unknown => None,
    }
}

impl State {
    fn asks_of(&mut self, agent: &str) -> Option<&mut PermissionAsks> {
        let life = self.agents.get(agent)?.life.clone();
        let asks = self.permission_asks.entry(agent.to_string()).or_default();
        if asks.life != life {
            *asks = PermissionAsks {
                life,
                ..Default::default()
            };
        }
        Some(asks)
    }

    /// A permission prompt of `agent` began.
    pub(super) fn note_prompt(&mut self, agent: &str, ts: DateTime<Utc>) {
        if let Some(asks) = self.asks_of(agent) {
            keep(&mut asks.at, ts);
        }
    }

    /// `program` of `agent` asks to use `tool`; a question tool makes the prompt a question.
    pub(super) fn note_asked(&mut self, agent: &str, program: &str, tool: &str, ts: DateTime<Utc>) {
        let question = Program::of(program).is_some_and(|p| p.asking.questions.contains(&tool));
        if question && let Some(asks) = self.asks_of(agent) {
            keep(&mut asks.questions, ts);
        }
    }

    /// The host read the start of `agent`'s log: `why` it has no sandbox, or `None` that it
    /// has one, which clears what an earlier start of its host said.
    pub(super) fn note_sandbox(&mut self, agent: &str, why: Option<&str>, at: DateTime<Utc>) {
        let Some(a) = self.agents.get(agent) else {
            return;
        };
        let (host, born) = (a.host.clone(), State::ulid_ts(&a.life));
        match why {
            Some(why) => {
                let record = NoSandbox {
                    agent: agent.to_string(),
                    why: why.to_string(),
                    at,
                };
                self.no_sandbox.insert(host, record);
                if let Some(asks) = self.asks_of(agent) {
                    asks.unsandboxed = true;
                }
            }
            // One that started before the record says nothing of the host since.
            None => {
                if self.no_sandbox.get(&host).is_some_and(|n| born > n.at) {
                    self.no_sandbox.remove(&host);
                }
            }
        }
    }

    /// Its host said that `agent` runs with no question and no guard.
    pub(super) fn note_unguarded(&mut self, agent: &str) {
        if let Some(asks) = self.asks_of(agent) {
            asks.unguarded = true;
        }
    }

    /// The tell with `reference` went out.
    pub(super) fn note_asks_told(&mut self, reference: &str) {
        if let Some(id) = reference.strip_prefix(ASKS_REF)
            && let Some(asks) = self.asks_of(id)
        {
            asks.told = true;
        }
    }

    /// Whether `id` took a task or told something since `since`.
    fn progressed(&self, id: &str, since: DateTime<Utc>) -> bool {
        self.reports.get(id).is_some_and(|r| r.since > since)
            || self
                .tasks
                .values()
                .any(|t| t.owner() == Some(id) && t.assigned_at().is_some_and(|at| at > since))
    }

    fn unread_ids(&self, id: &str, at: DateTime<Utc>) -> Vec<String> {
        let unread = self.unread_for(id, at);
        unread.into_iter().map(|(id, _)| id.clone()).collect()
    }

    /// An event told `agent`'s state at `ts`; `was` is its state before it and since when,
    /// `None` for a new life. Moves its turn, its count of prompts and its clock.
    pub(super) fn prompt_state(
        &mut self,
        agent: &str,
        was: Option<(AgentState, DateTime<Utc>)>,
        ts: DateTime<Utc>,
    ) {
        let kept = self.prompt_said.get_mut(agent);
        let was = kept.and_then(|s| s.before_up.take()).or(was);
        let begun = self.turn_begun(agent, was, ts);
        self.prompt_move(agent, ts, was.map(|w| w.0), begun);
    }

    /// An `agent.up` of the life `agent` is in, after `was`. A restarted host writes it before
    /// it reads the screen (#2924), so a rest it says is no word of the turn or the prompt.
    /// `working` or `blocked` is one: the host repeats no state its `agent.up` said.
    pub(super) fn prompt_re_up(
        &mut self,
        agent: &str,
        was: (AgentState, DateTime<Utc>),
        ts: DateTime<Utc>,
    ) {
        use AgentState::{Blocked, Done, Idle, Unknown, Working};
        match self.agents.get(agent).map(|a| a.state) {
            Some(Working | Blocked) => self.prompt_state(agent, Some(was), ts),
            Some(Idle | Done | Unknown) if matches!(was.0, Working | Blocked) => {
                let said = self.prompt_said.entry(agent.to_string()).or_default();
                said.before_up.get_or_insert(was);
            }
            Some(Idle | Done | Unknown) | None => {}
        }
    }

    /// Moves `agent`'s clock, after `was`.
    fn prompt_move(
        &mut self,
        agent: &str,
        ts: DateTime<Utc>,
        was_at: Option<AgentState>,
        begun: DateTime<Utc>,
    ) {
        let Some(a) = self.agents.get(agent) else {
            return;
        };
        let was = self.prompts.get(agent);
        if was.is_none() && a.state != AgentState::Blocked {
            return;
        }
        // A program that signals its prompts is counted by those. Another is counted by each
        // new block after its first turn.
        let signalled = a.kind.as_deref().and_then(Program::of);
        if a.state == AgentState::Blocked
            && was_at != Some(AgentState::Blocked)
            && a.since == ts
            && a.worked.is_some()
            && !signalled.is_some_and(|p| p.asking.signalled)
        {
            self.note_prompt(agent, ts);
        }
        let Some(a) = self.agents.get(agent) else {
            return;
        };
        let was = self.prompts.get(agent);
        let progress = was.is_some_and(|p| self.progressed(agent, p.since));
        let (state, life) = (a.state, a.life.clone());
        let unread = self.unread_ids(agent, ts);
        let was = self.prompts.remove(agent);
        let turn = (begun, self.prompt_said.get(agent).copied());
        if let Some(now) = next(was, state, ts, &life, &unread, progress, turn) {
            self.prompts.insert(agent.to_string(), now);
        }
    }

    /// Notes a `prompt` signal of `agent`. One with no doorbell is a person's, and ends the
    /// clock, but for the brief of its spawn, which is the fleet's word.
    pub(super) fn prompt_signal(&mut self, agent: &str, doorbell: bool, at: DateTime<Utc>) {
        let Some(a) = self.agents.get(agent) else {
            return;
        };
        let brief = !self.prompt_said.get(agent).is_some_and(|s| s.heard)
            && at - State::ulid_ts(&a.life) < BRIEF_WITHIN
            && self
                .spawn_of(agent)
                .is_some_and(|s| !s.request.brief.trim().is_empty());
        let person = !doorbell && !brief;
        if person {
            self.prompts.remove(agent);
        }
        let said = self.prompt_said.entry(agent.to_string()).or_default();
        said.heard = true;
        if person {
            said.person = Some(at);
        }
    }

    /// Where the turn of `agent` began, seen after `was` (its state and since when) at `ts`.
    fn turn_begun(
        &mut self,
        agent: &str,
        was: Option<(AgentState, DateTime<Utc>)>,
        ts: DateTime<Utc>,
    ) -> DateTime<Utc> {
        use AgentState::{Blocked, Done, Idle, Unknown, Working};
        let now = self.agents.get(agent).map(|a| a.state);
        match was {
            Some((Idle | Done, _)) if now == Some(Working) => {
                self.prompt_said.entry(agent.to_string()).or_default().began = Some(ts);
                ts
            }
            Some((Working | Blocked | Unknown, since)) => {
                let began = self.prompt_said.get(agent).and_then(|s| s.began);
                began.unwrap_or(since)
            }
            _ => ts,
        }
    }

    /// Whether, for all the log knows, a person began the turn that ended at the first question
    /// of `id`. No record of it is not knowing.
    pub(crate) fn person_began(&self, id: &str) -> bool {
        self.prompts
            .get(id)
            .is_none_or(|p| p.person || p.begun.is_none())
    }

    /// Ends the clock of each agent of `host` that works in the tree at `path`: by the cwd its
    /// program reports, else the one first seen, else the one it was spawned into.
    pub(super) fn prompt_tree_moved(&mut self, host: &str, path: &str) {
        let in_it = |dir: &str| dir == path || dir.starts_with(&format!("{path}/"));
        let ids: Vec<String> = self
            .prompts
            .keys()
            .filter(|id| {
                let a = self.agents.get(id).filter(|a| a.host == host);
                let cwd = a.and_then(|a| a.usage.as_ref()?.cwd.as_deref());
                let spawned = self
                    .spawn_of(id)
                    .and_then(|s| s.result()?.worktree.as_deref());
                let first = self.first_cwd.get(id.as_str()).map(String::as_str);
                a.is_some() && cwd.or(first).or(spawned).is_some_and(in_it)
            })
            .cloned()
            .collect();
        for id in ids {
            self.prompts.remove(&id);
        }
    }

    /// Since when `id`, in the state it is in, has stood at its prompts: at a prompt the first
    /// question of this run of them, else the start of the prompt itself; at rest after one,
    /// only while the clock holds. `None`: it is at neither.
    pub(crate) fn at_prompts_since(&self, id: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let a = self.agents.get(id)?;
        let p = self
            .prompts
            .get(id)
            .filter(|p| p.life == a.life && !self.progressed(id, p.since));
        match a.state {
            AgentState::Blocked => Some(p.map_or(a.since, |p| p.since.min(a.since))),
            AgentState::Idle | AgentState::Done => {
                let p = p?;
                let unread = self.unread_ids(id, now);
                p.first
                    .iter()
                    .any(|m| unread.contains(m))
                    .then_some(p.since)
            }
            AgentState::Working | AgentState::Unknown => None,
        }
    }

    /// Whether the message `id` met enough prompts of `agent` that no ring brings it again.
    pub(crate) fn rung_out(&self, agent: &str, id: &str) -> bool {
        self.prompts
            .get(agent)
            .and_then(|p| p.met.get(id))
            .is_some_and(|n| *n >= PROMPT_RINGS)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::event::{
        Actor, ActorKind, AgentState, AgentStateChanged, AgentUp, Envelope, Event, Known, MsgRead,
        MsgSent,
    };

    pub(crate) const A: &str = "agent:h/s/a";
    pub(crate) const LEAD: &str = "agent:h/s/lead";

    pub(crate) fn t0() -> DateTime<Utc> {
        "2026-12-29T23:00:00Z".parse().unwrap()
    }

    pub(crate) fn at(secs: i64, who: &str, body: Known) -> Event {
        let kind = match who.starts_with("host:") {
            true => ActorKind::Host,
            false => ActorKind::Agent,
        };
        let id = who.to_string();
        let mut e = Envelope::new(Actor { kind, id }, "p", body).into_event();
        e.ts = t0() + Duration::seconds(secs);
        e
    }

    pub(crate) fn role(agent: &str, level: crate::event::Level, lead: Option<&str>) -> Event {
        crate::state::tests::role_led(agent, level, lead)
    }

    pub(crate) fn state(secs: i64, state: AgentState) -> Event {
        at(
            secs,
            "host:h",
            Known::AgentState(AgentStateChanged {
                agent: A.into(),
                state,
                session: None,
                bg_job: None,
            }),
        )
    }

    pub(crate) fn told(secs: i64, from: &str, kind: &str) -> Event {
        at(
            secs,
            from,
            Known::MsgSent(MsgSent {
                to: A.into(),
                kind: kind.into(),
                reference: "x".into(),
                text: "do it".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        )
    }

    /// The issue's agent: started as a domain lead by `LEAD`, told something, at its first
    /// prompt 60 s after it came up.
    pub(crate) fn case() -> (State, String) {
        let mut s = State::default();
        for id in [LEAD, A] {
            s.apply(&at(
                0,
                "host:h",
                Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: Some(format!("w:{id}")),
                }),
            ));
        }
        for (id, level, lead) in [
            (LEAD, crate::event::Level::DomainLead, None),
            (A, crate::event::Level::DomainLead, Some(LEAD)),
        ] {
            s.apply(&crate::state::tests::role_led(id, level, lead));
        }
        let tell = told(10, LEAD, "TASK");
        let id = tell.id.clone();
        s.apply(&tell);
        s.apply(&state(30, AgentState::Working));
        s.apply(&state(60, AgentState::Blocked));
        (s, id)
    }

    /// Ring, prompt, denial, ring, prompt, denial, rest.
    fn denied_twice(s: &mut State, between: impl FnOnce(&mut State)) {
        use AgentState::{Blocked, Done, Working};
        s.apply(&state(80, Working));
        s.apply(&state(90, Done));
        between(s);
        s.apply(&state(380, Working));
        s.apply(&state(400, Blocked));
        s.apply(&state(420, Working));
        s.apply(&state(430, Done));
    }

    fn since(s: &State) -> Option<i64> {
        let at = t0() + Duration::seconds(780);
        s.at_prompts_since(A, at).map(|t| (t - t0()).num_seconds())
    }

    #[test]
    fn the_clock_runs_from_the_first_question_over_denied_rings() {
        let (mut s, tell) = case();
        denied_twice(&mut s, |_| {});
        assert_eq!(since(&s), Some(60));
        // Two rings ended at a prompt: this message is not rung again, a new one is.
        assert!(s.rung_out(A, &tell));
        let new = told(500, LEAD, "TASK");
        s.apply(&new);
        assert!(!s.rung_out(A, &new.id));
        // It rings, and ends at a prompt: once. Twice, and it is silent too.
        for (n, from) in [(1, 800), (2, 1100)] {
            assert!(!s.rung_out(A, &new.id), "before ring {n}");
            s.apply(&state(from, AgentState::Working));
            s.apply(&state(from + 20, AgentState::Blocked));
            s.apply(&state(from + 40, AgentState::Working));
            s.apply(&state(from + 50, AgentState::Done));
        }
        assert!(s.rung_out(A, &new.id));
    }

    /// The host's `agent.up` of the same pane, as a restart writes it.
    fn up(secs: i64, kind: &str, pane: &str, state: AgentState) -> Event {
        let body = AgentUp {
            agent: A.into(),
            host: "h".into(),
            kind: Some(kind.into()),
            state,
            pane: Some(pane.into()),
        };
        at(secs, "host:h", Known::AgentUp(body))
    }

    /// `case` with its tell read before the first question: nothing unread holds the clock.
    fn case_read(kind: &str) -> State {
        let mut s = State::default();
        s.apply(&up(0, kind, "w:a", AgentState::Idle));
        s.apply(&state(30, AgentState::Working));
        s.apply(&state(60, AgentState::Blocked));
        s
    }

    fn secs(at: DateTime<Utc>) -> i64 {
        (at - t0()).num_seconds()
    }

    /// #2924: the restarted host says `idle` before it has read the screen.
    #[test]
    fn a_restart_keeps_the_time_of_the_first_question() {
        let mut s = case_read("claude");
        s.apply(&up(360, "claude", "w:a", AgentState::Idle));
        s.apply(&state(365, AgentState::Blocked));
        assert_eq!(since(&s), Some(60));
        assert_eq!(secs(s.prompts[A].begun.unwrap()), 30, "no new turn");
    }

    /// #2924: what the host reads next ends the clock as without a restart.
    #[test]
    fn work_after_a_restart_ends_the_clock_as_without_one() {
        let mut plain = case_read("claude");
        let mut restarted = case_read("claude");
        restarted.apply(&up(360, "claude", "w:a", AgentState::Idle));
        for s in [&mut plain, &mut restarted] {
            s.apply(&state(365, AgentState::Working));
        }
        assert_eq!(restarted.prompts, plain.prompts);
        assert!(!restarted.prompts.contains_key(A));
        assert_eq!(restarted.prompt_said.get(A), plain.prompt_said.get(A));
    }

    #[test]
    fn a_new_life_starts_the_clock_anew() {
        let mut s = case_read("claude");
        s.apply(&up(360, "claude", "w:other", AgentState::Idle));
        assert!(!s.prompts.contains_key(A));
        s.apply(&state(365, AgentState::Blocked));
        assert_eq!(since(&s), Some(365));
    }

    /// #2924, #2894: a program that signals no prompt is counted by its blocks.
    #[test]
    fn restarts_at_one_standing_prompt_are_one_prompt() {
        let mut s = case_read("codex");
        for from in [360, 420, 480] {
            s.apply(&up(from, "codex", "w:a", AgentState::Idle));
            s.apply(&state(from + 5, AgentState::Blocked));
        }
        // And a host that says `blocked` at once.
        s.apply(&up(540, "codex", "w:a", AgentState::Blocked));
        assert_eq!(s.permission_asks[A].at, [t0() + Duration::seconds(60)]);
        assert_eq!(since(&s), Some(60));
    }

    /// #2924: no `agent.state` follows an `agent.up` that already said it, so it counts.
    #[test]
    fn a_prompt_or_turn_only_the_re_up_reports_counts() {
        let mut s = case_read("codex");
        s.apply(&state(80, AgentState::Done));
        s.apply(&up(400, "codex", "w:a", AgentState::Blocked));
        assert_eq!(since(&s), Some(400));
        assert_eq!(s.permission_asks[A].at.len(), 2);
        s.apply(&state(410, AgentState::Done));
        s.apply(&up(500, "codex", "w:a", AgentState::Working));
        s.apply(&state(900, AgentState::Blocked));
        assert_eq!(secs(s.prompts[A].begun.unwrap()), 500);
    }

    /// #2923: every phase, inside its clock, inside the state, reads back as it was.
    #[test]
    fn a_state_with_a_clock_in_any_phase_reads_back() {
        use PromptPhase::{Blocked, Rest, Working};
        let working = |prompted| Working {
            since: t0() + Duration::seconds(90),
            prompted,
        };
        for phase in [Blocked, working(true), working(false), Rest] {
            match phase {
                // A new phase goes into the list above.
                Blocked | Working { .. } | Rest => {}
            }
            let (mut s, _) = case();
            s.prompts.get_mut(A).unwrap().phase = phase;
            let text = serde_json::to_string(&s).unwrap();
            let back: State = serde_json::from_str(&text).unwrap();
            assert_eq!(back.prompts, s.prompts, "{phase:?}");
            let back: State = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
            assert_eq!(back.prompts, s.prompts, "{phase:?}");
        }
    }

    /// What the build of #2903 wrote through a map (#2923): one `since`, the phase's time. It is
    /// read, and the clock starts anew at the next prompt.
    #[test]
    fn the_shape_with_one_since_is_read() {
        let (s, _) = case();
        let mut v = serde_json::to_value(&s).unwrap();
        let p = &mut v["prompts"][A];
        p["at"] = "working".into();
        p["prompted"] = true.into();
        let mut back: State = serde_json::from_value(v).unwrap();
        let since = DateTime::<Utc>::default();
        let prompted = true;
        assert_eq!(
            back.prompts[A].phase,
            PromptPhase::Working { since, prompted }
        );
        back.apply(&state(100, AgentState::Blocked));
        assert_eq!(back.prompts[A].since, t0() + Duration::seconds(100));
    }

    /// #2891: what got somewhere starts the time anew, and rings again.
    #[test]
    fn work_that_got_somewhere_ends_the_clock() {
        type Between = fn(&mut State, &str);
        let cases: [(&str, Between); 4] = [
            ("a read", |s, tell| {
                let mut read = at(200, A, Known::MsgRead(MsgRead {}));
                read.re = Some(tell.into());
                s.apply(&read);
            }),
            ("a commit", |s, _| {
                let tree = |secs, head: &str| {
                    let d = serde_json::json!({ "host": "h", "repo": "o/r", "path": "/w/a",
                        "branch": "a", "head": head, "dirty": 0, "unpushed": 0, "files": [], "last_commit": "2026-12-29T22:00:00Z" });
                    let d = serde_json::from_value(d).unwrap();
                    at(secs, "host:h", Known::WorktreeState(d))
                };
                s.apply(&tree(20, "111"));
                s.first_cwd.insert(A.into(), "/w/a".into());
                s.apply(&tree(200, "222"));
            }),
            ("three minutes of work", |s, _| {
                s.apply(&state(100, AgentState::Working));
                s.apply(&state(100 + 180, AgentState::Done));
            }),
            ("a turn with no prompt", |s, _| {
                s.apply(&state(100, AgentState::Working));
                s.apply(&state(110, AgentState::Done));
            }),
        ];
        for (what, between) in cases {
            let (mut s, tell) = case();
            denied_twice(&mut s, |s| between(s, &tell));
            assert_ne!(since(&s), Some(60), "{what}");
            assert!(!s.rung_out(A, &tell), "{what}");
        }
    }
}
