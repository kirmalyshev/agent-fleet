//! Episodes: an agent's stopped episode and its signals, the coordinator rotation, the stall
//! and never-started ladders, and hot and hung process reports, each with its transition table.

use super::*;
use crate::program::account::{floors, shares_rate_limit};
use crate::program::screen::{RL_DEFAULT, retry_in};
use chrono::Duration;

/// Why a stopped agent is stopped — an `agent.stuck` cause or a program signal's stop kind,
/// the reset only on the two causes that name one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "cause", rename_all = "snake_case")]
pub enum EpisodeCause {
    /// The program's account is out of quota: `until` its reset when one is known.
    Quota {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<DateTime<Utc>>,
    },
    /// A short rate-limit wait: `until` when to retry.
    RateLimit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<DateTime<Utc>>,
    },
    /// A prompt sits in the input box, never sent.
    Unsent,
    /// The program's context is nearly full.
    ContextFull,
    /// The program is compacting its context (a `compacting` signal; reads as `ContextFull`).
    Compacting,
    /// An error on screen waits on a nudge or a human.
    Error,
    /// A permission or trust prompt waits.
    Permission,
    /// The program is asking the operator something.
    Question,
    /// The program reports an account problem (billing, hold, auth).
    Account,
    /// Its worktree holds or waits on a resource.
    Resource,
    /// Its task is deliberately held.
    Held,
    /// Idle after working, nothing blocking.
    Waiting,
    /// None of the above matched.
    Unknown,
}

impl EpisodeCause {
    /// The cause's `agent.stuck` name.
    pub fn kind(self) -> StuckCause {
        match self {
            Self::Quota { .. } => StuckCause::Quota,
            Self::RateLimit { .. } => StuckCause::RateLimit,
            Self::Unsent => StuckCause::Unsent,
            Self::ContextFull | Self::Compacting => StuckCause::ContextFull,
            Self::Error => StuckCause::Error,
            Self::Permission => StuckCause::Permission,
            Self::Question => StuckCause::Question,
            Self::Account => StuckCause::Account,
            Self::Resource => StuckCause::Resource,
            Self::Held => StuckCause::Held,
            Self::Waiting => StuckCause::Waiting,
            Self::Unknown => StuckCause::Unknown,
        }
    }

    /// When the condition lifts; only the two limit causes ever name one.
    pub fn until(self) -> Option<DateTime<Utc>> {
        match self {
            Self::Quota { until } | Self::RateLimit { until } => until,
            _ => None,
        }
    }

    /// The cause an `agent.stuck` record names; `until` belongs to the limit causes only.
    pub fn of(kind: StuckCause, until: Option<DateTime<Utc>>) -> Self {
        match kind {
            StuckCause::Quota => Self::Quota { until },
            StuckCause::RateLimit => Self::RateLimit { until },
            StuckCause::Unsent => Self::Unsent,
            StuckCause::ContextFull => Self::ContextFull,
            StuckCause::Error => Self::Error,
            StuckCause::Permission => Self::Permission,
            StuckCause::Question => Self::Question,
            StuckCause::Account => Self::Account,
            StuckCause::Resource => Self::Resource,
            StuckCause::Held => Self::Held,
            StuckCause::Waiting => Self::Waiting,
            StuckCause::Unknown => Self::Unknown,
        }
    }
}

/// The `Stop` a `signal` of `program` with `detail` writes at `at`; `None` for a signal that
/// opens a new episode or names no stop. Fixture builder: the fold derives it the same way.
#[cfg(test)]
pub(crate) fn signalled(
    signal: &str,
    detail: Option<&str>,
    program: &str,
    at: DateTime<Utc>,
) -> Option<Stop> {
    SignalKind::parse(signal)
        .stop_cause(detail, at)
        .map(|cause| Stop {
            cause,
            detail: detail.unwrap_or_default().to_string(),
            program: Some(Program {
                name: program.to_string(),
                cause,
                detail: detail.unwrap_or_default().to_string(),
                since: at,
            }),
            recorded: false,
            since: at,
            session: String::new(),
        })
}

/// The `Stop` a screen-read `agent.stuck` of `cause` with `detail`/`until` writes at `at`.
/// Fixture builder: the fold derives it the same way.
#[cfg(test)]
pub(crate) fn recorded(
    cause: StuckCause,
    detail: &str,
    until: Option<DateTime<Utc>>,
    at: DateTime<Utc>,
) -> Stop {
    Stop {
        cause: EpisodeCause::of(cause, until),
        detail: detail.to_string(),
        program: None,
        recorded: true,
        since: at,
        session: String::new(),
    }
}

/// An `agent.signal`'s `signal` field, typed. Anything the schema does not name is `Other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalKind {
    RateLimit,
    Quota,
    Error,
    Account,
    Permission,
    Question,
    ContextFull,
    Compacting,
    /// A compaction finished: ends a `Compacting` stop and no other one (#651).
    Compacted,
    Idle,
    Resumed,
    Prompt,
    TurnEnd,
    Other,
}

impl SignalKind {
    pub fn parse(signal: &str) -> Self {
        match signal {
            "rate_limit" => Self::RateLimit,
            "quota" => Self::Quota,
            "error" => Self::Error,
            "account" => Self::Account,
            "permission" => Self::Permission,
            "question" => Self::Question,
            "context_full" => Self::ContextFull,
            "compacting" => Self::Compacting,
            "compacted" => Self::Compacted,
            "idle" => Self::Idle,
            "resumed" => Self::Resumed,
            "prompt" => Self::Prompt,
            "turn_end" => Self::TurnEnd,
            _ => Self::Other,
        }
    }

    /// The stop kind this signal is, with the reset its `detail` names read against `at`:
    /// a `rate_limit` with no readable wait retries in 5 min, a `quota` names one or none.
    fn stop_cause(&self, detail: Option<&str>, at: DateTime<Utc>) -> Option<EpisodeCause> {
        let wait = || detail.and_then(retry_in);
        Some(match self {
            Self::RateLimit => EpisodeCause::RateLimit {
                until: Some(at + wait().unwrap_or(RL_DEFAULT)),
            },
            Self::Quota => EpisodeCause::Quota {
                until: wait().map(|w| at + w),
            },
            Self::Error => EpisodeCause::Error,
            Self::Account => EpisodeCause::Account,
            Self::Permission => EpisodeCause::Permission,
            Self::Question => EpisodeCause::Question,
            Self::ContextFull => EpisodeCause::ContextFull,
            Self::Compacting => EpisodeCause::Compacting,
            _ => return None,
        })
    }
}

/// A program's own stop signal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Program {
    pub name: String,
    #[serde(flatten)]
    pub cause: EpisodeCause,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    pub since: DateTime<Utc>,
}

/// The served `stuck` row of an older binary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Stuck {
    pub cause: StuckCause,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    pub since: DateTime<Utc>,
}

/// The served `signals` row of an older binary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Signal {
    pub signal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub program: String,
    pub since: DateTime<Utc>,
}

/// An agent's stopped episode — the one record `agent.stuck` and `agent.signal` write.
/// `until` lives on the cause; `session` is the `agent.up` the stop belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Stop {
    #[serde(flatten)]
    pub cause: EpisodeCause,
    /// What the screen showed, or what the program said.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// What the program's own signal said, kept apart from the host's classification so that
    /// a hold or a dialog recorded over it does not lose it; absent on a pure screen read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<Program>,
    /// The host's classified `agent.stuck` of this stop has folded.
    #[serde(default)]
    pub recorded: bool,
    /// When this record was written.
    pub since: DateTime<Utc>,
    /// The `agent.up` id of the session the stop belongs to.
    #[serde(default)]
    pub session: String,
}

/// The episode a `Stop` is one state of: an agent is `Running` until a record or a
/// stop-kind signal stops it. `episodes` holds only the stopped ones.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StopState {
    Running,
    Stopped(Stop),
}

/// One event's bearing on the episode. Session-vs-agent and episode-epoch guards that bind
/// the event to the agent happen at the fold site; the table owns the rest.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum EpisodeInput {
    /// `agent.stuck` classified a cause; `session` is the agent's live `agent.up` id.
    Stuck {
        cause: EpisodeCause,
        detail: String,
        session: String,
        at: DateTime<Utc>,
    },
    /// `agent.stuck` cleared the stop.
    Unstuck { at: DateTime<Utc> },
    /// `agent.signal`. Signals name no session: `run` is when the agent last started working —
    /// an earlier signal is a replay of a stretch already left (one written just before the
    /// agent turned idle may fold after that state, and counts) — and `session` the live
    /// `agent.up` id. A previous incarnation's hook is refused at the fold: the event's own
    /// id predates the incarnation's `agent.up` id, whatever `ts` claims.
    Signal {
        kind: SignalKind,
        detail: Option<String>,
        program: String,
        run: DateTime<Utc>,
        session: String,
        at: DateTime<Utc>,
    },
    /// The agent worked again (`agent.state`, `agent.seen` or `agent.up` `working`).
    Working,
    /// A re-`agent.up` of the same incarnation: the stop stands, `session` follows.
    ReUp { session: String },
    /// A new incarnation (`agent.up` of another pane or program) or an `agent.down`.
    Gone,
}

/// The stopped-episode transition table: `None` refuses the move — a record or signal older
/// than the standing one, a previous incarnation's hook, an `idle` that must not replace an
/// `account` stop (#460).
pub(crate) fn next_episode(from: &StopState, input: &EpisodeInput) -> Option<StopState> {
    use EpisodeInput as I;
    use StopState as E;
    match (from, input) {
        (_, I::Gone) => Some(E::Running),
        (E::Stopped(s), I::ReUp { session }) => Some(E::Stopped(Stop {
            session: session.clone(),
            ..s.clone()
        })),
        (E::Running, I::ReUp { .. }) => None,
        (E::Stopped(_), I::Working) => Some(E::Running),
        (E::Running, I::Working) => None,
        // The host's classification goes; what the program said stands. With no record
        // folded there is nothing of the host's to clear.
        (E::Stopped(s), I::Unstuck { at }) if s.recorded && at >= &s.since => {
            Some(match &s.program {
                Some(p) => E::Stopped(Stop {
                    cause: p.cause,
                    detail: p.detail.clone(),
                    recorded: false,
                    since: p.since,
                    ..s.clone()
                }),
                None => E::Running,
            })
        }
        (_, I::Unstuck { .. }) => None,
        (E::Stopped(s), I::Stuck { at, .. }) if at < &s.since => None,
        (
            _,
            I::Stuck {
                cause,
                detail,
                session,
                at,
            },
        ) => Some(E::Stopped(Stop {
            cause: *cause,
            detail: detail.clone(),
            // A record landing on a program's stop keeps its provenance — the signal still
            // names the cause on the next pass.
            program: match from {
                E::Stopped(s) => s.program.clone(),
                E::Running => None,
            },
            recorded: true,
            since: *at,
            session: session.clone(),
        })),
        (_, I::Signal { at, run, .. }) if at < run => None,
        // A program's idle note never moves the stop — an account stop least of all (#460).
        (
            _,
            I::Signal {
                kind: SignalKind::Idle,
                ..
            },
        ) => None,
        (E::Stopped(s), I::Signal { at, .. })
            if s.program.as_ref().is_some_and(|p| at < &p.since) =>
        {
            None
        }
        (
            E::Stopped(Stop {
                program:
                    Some(Program {
                        cause: EpisodeCause::Compacting,
                        ..
                    }),
                ..
            }),
            I::Signal {
                kind: SignalKind::Compacted,
                ..
            },
        ) => Some(E::Running),
        (
            E::Stopped(_),
            I::Signal {
                kind:
                    SignalKind::Prompt | SignalKind::TurnEnd | SignalKind::Resumed | SignalKind::Other,
                ..
            },
        ) => Some(E::Running),
        (
            E::Running,
            I::Signal {
                kind:
                    SignalKind::Prompt | SignalKind::TurnEnd | SignalKind::Resumed | SignalKind::Other,
                ..
            },
        ) => None,
        (
            _,
            I::Signal {
                kind,
                detail,
                program,
                session,
                at,
                ..
            },
        ) => kind.stop_cause(detail.as_deref(), *at).map(|cause| {
            E::Stopped(Stop {
                cause,
                detail: detail.clone().unwrap_or_default(),
                program: Some(Program {
                    name: program.clone(),
                    cause,
                    detail: detail.clone().unwrap_or_default(),
                    since: *at,
                }),
                recorded: false,
                since: *at,
                session: session.clone(),
            })
        }),
    }
}

/// A hot process group's record, one value with named states: `Hot` while the group's last
/// report qualifies, `Stopped` once the host's stop path has stopped every proved-orphan
/// member — terminal for that start, kept for display. A cleared group leaves no record.
/// `hog_next` is the transition table; the wire shape is `HogWire`'s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "HogWire", into = "HogWire")]
#[schemars(with = "HogWire")]
pub struct Hog {
    /// The group's identity and last report payload, whatever the phase.
    pub group: HogGroup,
    pub(crate) phase: HogPhase,
    /// When the last event for it folded.
    pub ts: DateTime<Utc>,
}

/// The group identity and display payload a `proc.hog` report carries, shared by both
/// phases of a `Hog` record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HogGroup {
    pub host: String,
    /// The process-group id.
    pub pgid: u32,
    /// The first members, at most `hog::MAX_PIDS`; shorter than `procs` when truncated.
    pub pids: Vec<u32>,
    /// Live members when the sample was taken.
    pub procs: u32,
    /// Summed CPU in percent of one core at the last report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<u32>,
    /// Root-first parent chain of the hottest member, `name(pid)` entries.
    pub chain: Vec<String>,
    /// The oldest member start: the group's identity against pgid reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
    /// When the first hot sample in this run was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    /// The report said every member is another uid's or the OS's (#263).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub foreign: bool,
}

/// The `Hog` phases: only `Stopped` has data of its own — what the stop path reported.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum HogPhase {
    /// Still hot: the group's last report qualified.
    Hot,
    /// Every member proved an orphan and the host stopped them. Terminal for this
    /// `started`: a later hot report naming it is refused — the stop is the record's
    /// answer — while a reused pgid's new start writes a fresh `Hot` over it.
    Stopped {
        /// How the stop ended, as the stop path reports it.
        how: String,
        /// When the stop ran.
        at: DateTime<Utc>,
    },
}

impl Hog {
    /// `Some((how, at))` once the host stopped the group.
    pub fn stopped(&self) -> Option<(&str, DateTime<Utc>)> {
        match &self.phase {
            HogPhase::Stopped { how, at } => Some((how.as_str(), *at)),
            HogPhase::Hot => None,
        }
    }
}

/// `Hog`'s wire shape: the record as one `proc.hog` body plus its refresh time, as written
/// before the phase enum — `stopped`/`stopped_at` present marks `Stopped`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HogWire {
    pub hog: ProcessHog,
    pub ts: DateTime<Utc>,
}

impl From<HogWire> for Hog {
    fn from(w: HogWire) -> Hog {
        let HogWire { hog: d, ts } = w;
        let phase = match (d.stopped.clone(), d.stopped_at) {
            (Some(how), at) => HogPhase::Stopped {
                how,
                at: at.unwrap_or(ts),
            },
            (None, _) => HogPhase::Hot,
        };
        Hog {
            group: HogGroup {
                host: d.host,
                pgid: d.pgid,
                pids: d.pids,
                procs: d.procs,
                cpu_pct: d.cpu_pct,
                chain: d.chain,
                started: d.started,
                since: d.since,
                foreign: d.foreign,
            },
            phase,
            ts,
        }
    }
}

impl From<Hog> for HogWire {
    fn from(h: Hog) -> HogWire {
        let Hog {
            group: g,
            phase,
            ts,
        } = h;
        let (stopped, stopped_at) = match phase {
            HogPhase::Hot => (None, None),
            HogPhase::Stopped { how, at } => (Some(how), Some(at)),
        };
        HogWire {
            hog: ProcessHog {
                host: g.host,
                pgid: g.pgid,
                procs: g.procs,
                pids: g.pids,
                cpu_pct: g.cpu_pct,
                chain: g.chain,
                started: g.started,
                since: g.since,
                stopped,
                stopped_at,
                foreign: g.foreign,
            },
            ts,
        }
    }
}

/// What `hog_next` allows a `proc.hog` event to do to the record it names.
pub(super) enum HogMove {
    /// Write this record.
    Store(Box<Hog>),
    /// Remove it.
    Clear,
}

/// The `proc.hog` table (`Hog` records are only ever written by the host they name — the
/// caller gates that): `(none) -> Hot`; `Hot -> Hot` keeps `since` while the oldest member
/// start matches; `Hot -> Stopped` for the same start; `Stopped` is terminal for its start.
/// A stop or a clear names the group's `started` — one naming another start is a dead
/// group's event and refused. Any event older than the record is refused.
pub(super) fn hog_next(prev: Option<&Hog>, d: &ProcessHog, ts: DateTime<Utc>) -> Option<HogMove> {
    if prev.is_some_and(|h| ts < h.ts) {
        return None;
    }
    // A side that cannot name the start (a record or event a binary wrote before
    // `started` existed) cannot disprove it is this attempt, so it matches.
    let same = prev.is_some_and(|h| {
        h.group.started.is_none() || d.started.is_none() || h.group.started == d.started
    });
    // The report data a store keeps: the event's, with `since` kept from the record while
    // the start matches.
    let group = |d: &ProcessHog| HogGroup {
        host: d.host.clone(),
        pgid: d.pgid,
        pids: d.pids.clone(),
        procs: d.procs,
        cpu_pct: d.cpu_pct,
        chain: d.chain.clone(),
        started: d
            .started
            .or(prev.filter(|_| same).and_then(|h| h.group.started)),
        since: prev
            .filter(|_| same)
            .and_then(|h| h.group.since)
            .or(d.since)
            .or(Some(ts)),
        foreign: d.foreign,
    };
    if d.cpu_pct.is_none() && d.stopped.is_none() {
        // A clear names the start it clears; an older binary's names nothing and still
        // clears, as it always has.
        return match prev {
            Some(_) if d.started.is_none() || same => Some(HogMove::Clear),
            _ => None,
        };
    }
    if let Some(how) = &d.stopped {
        return match prev {
            // `Hot -> Stopped` for the same start only: a stop for a group never reported
            // or for another start is refused; `Stopped` is terminal.
            Some(h) if same && h.stopped().is_none() => Some(HogMove::Store(Box::new(Hog {
                group: group(d),
                phase: HogPhase::Stopped {
                    how: how.clone(),
                    at: d.stopped_at.unwrap_or(ts),
                },
                ts,
            }))),
            _ => None,
        };
    }
    match prev {
        // `Stopped -> Hot` for the same start is refused; a different start is a new
        // group on the reused pgid and writes a fresh `Hot`.
        Some(h) if h.stopped().is_some() && same => None,
        _ => Some(HogMove::Store(Box::new(Hog {
            group: group(d),
            phase: HogPhase::Hot,
            ts,
        }))),
    }
}

/// How long a hog report stays in the state, measured against later events' `ts`.
pub const HOG_KEPT: chrono::Duration = chrono::Duration::hours(24);

/// The reducer's projection of one agent's coordinator rotation. The authoritative machine is
/// the rotating machine's `coordinator-rotation.json`; this projection folds the same attempt
/// and session facts so a late event of an old incarnation cannot mark a fresh one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Rotation {
    Fresh {
        session: String,
        last_attempt: u32,
    },
    Nudged {
        session: String,
        last_attempt: u32,
        at: DateTime<Utc>,
    },
    Rotating {
        session: String,
        attempt: u32,
        started: DateTime<Utc>,
    },
    Failed {
        session: String,
        attempt: u32,
        reason: String,
        at: DateTime<Utc>,
        at_shell: bool,
    },
}

impl Rotation {
    pub fn session(&self) -> &str {
        match self {
            Self::Fresh { session, .. }
            | Self::Nudged { session, .. }
            | Self::Rotating { session, .. }
            | Self::Failed { session, .. } => session,
        }
    }

    pub fn last_attempt(&self) -> u32 {
        match self {
            Self::Fresh { last_attempt, .. } | Self::Nudged { last_attempt, .. } => *last_attempt,
            Self::Rotating { attempt, .. } | Self::Failed { attempt, .. } => *attempt,
        }
    }
}

/// One rotation fact as the fold sees it. Session and attempt guards live in the table, not at
/// the writers' call sites.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RotationInput {
    Nudge {
        session: String,
        at: DateTime<Utc>,
    },
    Start {
        session: String,
        attempt: u32,
        at: DateTime<Utc>,
    },
    Fail {
        session: String,
        attempt: u32,
        reason: String,
        at: DateTime<Utc>,
        at_shell: bool,
    },
    NewIncarnation {
        session: String,
    },
}

/// The one reducer-side rotation transition table. `None` refuses the move and the fold changes
/// nothing, exactly as for every other late event it reads.
pub(crate) fn next_rotation(from: &Rotation, input: &RotationInput) -> Option<Rotation> {
    use RotationInput as I;
    match (from, input) {
        (_, I::NewIncarnation { session }) if session != from.session() => Some(Rotation::Fresh {
            session: session.clone(),
            last_attempt: from.last_attempt(),
        }),
        (
            Rotation::Fresh { .. } | Rotation::Nudged { .. } | Rotation::Failed { .. },
            I::Nudge { session, at },
        ) if session == from.session() => Some(Rotation::Nudged {
            session: session.clone(),
            last_attempt: from.last_attempt(),
            at: *at,
        }),
        // Any newer attempt, not only the next: a best-effort `rotate.started` or
        // `rotate.failed` that never landed must not blind the fold for good.
        (
            _,
            I::Start {
                session,
                attempt,
                at,
            },
        ) if session == from.session() && *attempt > from.last_attempt() => {
            Some(Rotation::Rotating {
                session: session.clone(),
                attempt: *attempt,
                started: *at,
            })
        }
        (
            _,
            I::Fail {
                session,
                attempt,
                reason,
                at,
                at_shell,
            },
        ) if session == from.session() && *attempt > from.last_attempt() => {
            Some(Rotation::Failed {
                session: session.clone(),
                attempt: *attempt,
                reason: reason.clone(),
                at: *at,
                at_shell: *at_shell,
            })
        }
        (
            Rotation::Rotating {
                attempt: current, ..
            },
            I::Fail {
                session,
                attempt,
                reason,
                at,
                at_shell,
            },
        ) if session == from.session() && attempt == current => Some(Rotation::Failed {
            session: session.clone(),
            attempt: *attempt,
            reason: reason.clone(),
            at: *at,
            at_shell: *at_shell,
        }),
        _ => None,
    }
}

/// What a `proc.hung` record does to the stored report of its pid.
#[derive(Debug, PartialEq)]
pub(super) enum HangMove {
    Store(ProcessHung),
    Clear,
}

fn hang_rank(n: Option<HangNotice>) -> u8 {
    match n {
        None | Some(HangNotice::Untold) => 0,
        Some(HangNotice::OwnerTold { .. }) => 1,
        Some(HangNotice::Escalated { .. }) => 2,
    }
}

/// The transition table of one hung-process report, keyed by pid and process start. A report
/// that names no `started`, or lands on a stored one that names none, is of the stored process
/// (a tick that could not read the start time must not reset the episode). Two different
/// `started` values are two processes: a report of a newer one starts a new episode, and a
/// report or clear naming an older one is a late event of the reused pid's earlier process —
/// refused. Within one process the report dates from its first sighting and its notice only
/// moves forward: `None` and `Untold` both mean untold, a higher step replaces the stored one
/// (skipping `OwnerTold` is legal: a lead told while the owner's tell was lost), anything else
/// keeps it, and a report without a notice (an older writer) keeps it. A clear that names no
/// `started` (an older writer) clears whatever stands. `None`: refused.
pub(super) fn hang_next(
    stored: Option<&ProcessHung>,
    d: &ProcessHung,
    ts: DateTime<Utc>,
) -> Option<HangMove> {
    let older = stored
        .and_then(|h| h.started.zip(d.started))
        .is_some_and(|(have, got)| got < have);
    if older {
        return None;
    }
    if d.evidence.is_none() {
        return Some(HangMove::Clear);
    }
    let same =
        stored.filter(|h| h.started.is_none() || d.started.is_none() || h.started == d.started);
    let notice = match same {
        Some(h) if h.notice.is_some() && hang_rank(d.notice) <= hang_rank(h.notice) => h.notice,
        _ => d.notice,
    };
    Some(HangMove::Store(ProcessHung {
        since: same.and_then(|h| h.since).or(d.since).or(Some(ts)),
        started: d.started.or(same.and_then(|h| h.started)),
        notice,
        ..d.clone()
    }))
}

impl State {
    /// Move one agent's rotation projection if the table lists the move; otherwise change
    /// nothing. Every rotation event writer in this fold goes through here.
    pub(super) fn rotation_move(&mut self, agent: &str, input: RotationInput) {
        if let Some(to) = self
            .rotations
            .get(agent)
            .and_then(|from| next_rotation(from, &input))
        {
            self.rotations.insert(agent.to_string(), to);
        }
    }

    /// Move one agent's stopped episode if the table lists the move; otherwise change
    /// nothing — the fold's way of refusing an event. A `Running` result drops the row:
    /// `episodes` holds only the stopped.
    pub(super) fn episode_move(&mut self, agent: &str, input: EpisodeInput) {
        let from = self
            .episodes
            .get(agent)
            .map_or(StopState::Running, |s| StopState::Stopped(s.clone()));
        match next_episode(&from, &input) {
            Some(StopState::Stopped(to)) => {
                self.episodes.insert(agent.to_string(), to);
            }
            Some(StopState::Running) => {
                self.episodes.remove(agent);
            }
            None => {}
        }
        self.serve_old_shape(agent);
    }

    /// Move one agent's stall push/escalation ladder through `stall::next_ladder`; a refused
    /// move changes nothing. `Ladder::None` with no floor (`Gone`) drops the row; one with a
    /// floor stays in `stalls` for the incarnation so a late `agent.stuck` is refused.
    pub(super) fn stall_move(&mut self, agent: &str, input: crate::stall::LadderInput) {
        let from = self
            .stalls
            .get(agent)
            .cloned()
            .unwrap_or_else(crate::stall::Ladder::empty);
        match crate::stall::next_ladder(&from, &input) {
            Some(crate::stall::Ladder::None { floor: None, .. }) => {
                self.stalls.remove(agent);
            }
            Some(to) => {
                self.stalls.insert(agent.to_string(), to);
            }
            None => {}
        }
    }

    /// The breaker `agent`'s spawn counts for, and when it was asked for. An agent the fleet
    /// did not spawn, or adopted, has no profile to hold anything against.
    fn breaker_of(&self, agent: &str) -> Option<(String, DateTime<Utc>)> {
        let sp = self.spawn_of(agent).filter(|sp| !sp.adopted)?;
        let key = format!("{}:{}", sp.request.host, sp.request.profile);
        Some((key, sp.since))
    }

    /// `agent` reached work for the first time: its profile starts agents there.
    pub(super) fn profile_worked(&mut self, agent: &str, at: DateTime<Utc>) {
        if let Some((key, _)) = self.breaker_of(agent) {
            self.breaker_step(key, &crate::stall::BreakerInput::Worked { at });
        }
    }

    pub(super) fn breaker_step(&mut self, key: String, input: &crate::stall::BreakerInput) {
        if let Some(to) = crate::stall::next_breaker(self.breakers.get(&key), input) {
            self.breakers.insert(key, to);
        }
    }

    /// Why no agent of `profile` may be spawned on `host` now: its last ones never started.
    pub(crate) fn profile_held(
        &self,
        host: &str,
        profile: &str,
        now: DateTime<Utc>,
    ) -> Option<String> {
        let until = self
            .breakers
            .get(&format!("{host}:{profile}"))?
            .held_until()?;
        (now < until).then(|| {
            format!(
                "the last agents of profile {profile} never started work; one spawn is tried \
                 again after {}",
                until.format("%H:%M UTC")
            )
        })
    }

    /// Move one agent's never-started lifecycle through `stall::next_never_started`; a refused
    /// move changes nothing. When an up agent has no row yet (a pre-upgrade `/state` or
    /// synthetic test), seed from `Agent` (or `was_started`, captured before `Agent` mutated on
    /// `Working`) before checking the table.
    pub(super) fn never_started_move(
        &mut self,
        agent: &str,
        was_started: Option<bool>,
        input: crate::stall::NeverStartedInput,
    ) -> bool {
        use crate::stall::{NeverStarted, NeverStartedInput};
        let seeded = !self.never_started.contains_key(agent);
        let from = self.never_started.get(agent).cloned().or_else(|| {
            if matches!(
                input,
                NeverStartedInput::Up { .. } | NeverStartedInput::Gone
            ) {
                return None;
            }
            let a = self.agents.get(agent)?;
            let started =
                was_started.unwrap_or_else(|| a.worked.is_some() || a.state == AgentState::Working);
            Some(if started {
                NeverStarted::Started {
                    session: a.session.clone(),
                }
            } else {
                NeverStarted::Waiting {
                    session: a.session.clone(),
                }
            })
        });
        match crate::stall::next_never_started(from.as_ref(), &input) {
            Some(Some(to)) => {
                let started = to.has_started() && from.as_ref().is_none_or(|f| !f.has_started());
                self.never_started.insert(agent.to_string(), to);
                return started;
            }
            Some(None) => {
                self.never_started.remove(agent);
            }
            None => {
                // Persist a seeded terminal `Started` row when a pre-upgrade `/state` receives
                // another `Working` event for an agent that already worked.
                if seeded
                    && matches!(input, NeverStartedInput::Worked { .. })
                    && let Some(s @ NeverStarted::Started { .. }) = from
                {
                    self.never_started.insert(agent.to_string(), s);
                }
            }
        }
        false
    }

    /// Whether `agent` is a non-queuing pane with an unread tell rung at least twice: a ring's
    /// brief `working`→`done` flip (#348) must not restart its stall ladder episode.
    pub(super) fn deaf_flip(&self, agent: &str) -> bool {
        let Some(a) = self.agents.get(agent) else {
            return false;
        };
        if queues_input(a.kind.as_deref()) {
            return false;
        }
        self.unread().into_values().any(|u| {
            u.rings >= 2
                && self.recipient(&u.msg.to) == Some(agent)
                && u.msg.from != agent
                && ![DEADLETTER, UNREAD].contains(&u.msg.kind.as_str())
                && !quiet_kind(&u.msg.kind)
        })
    }

    /// Resolve the up agent on `actor_id`'s host that a host stall/never-started notice names.
    /// New writers carry the full agent id in `reference`; legacy events without `re` carry the
    /// short name and match only when unique among up agents on the writer's own host.
    fn host_notice_agent(
        &self,
        actor_id: &str,
        reference: &str,
        re: Option<&str>,
    ) -> Option<String> {
        if reference.starts_with("agent:") {
            return self
                .agents
                .get(reference)
                .filter(|a| actor_id == format!("host:{}", a.host))
                .map(|_| reference.to_string());
        }
        if re.is_some() {
            return None;
        }
        let host = actor_id.strip_prefix("host:")?;
        let mut matches = self
            .agents
            .iter()
            .filter(|(id, a)| a.host == host && crate::agent_id::short(id) == reference)
            .map(|(id, _)| id.clone());
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    /// Fold a host's `HUNG`/`STALLED`/`ESCALATED`/`QUOTA`/`SPAWN-FAILED`/`NEVER_STARTED` tell
    /// into the stall ladder or never-started state machine.
    pub(super) fn host_stall_notice(
        &mut self,
        actor_id: &str,
        msg_id: &str,
        d: &MsgSent,
        re: Option<&str>,
        ts: DateTime<Utc>,
    ) {
        if d.kind == "SPAWN-FAILED"
            && !d.reference.starts_with("agent:")
            && !(re.is_none() && d.text.contains("never reached working"))
        {
            return;
        }
        let Some(agent) = self.host_notice_agent(actor_id, &d.reference, re) else {
            return;
        };
        let to = self.recipient(&d.to).unwrap_or(&d.to).to_string();
        let session = re.map(str::to_string);
        let told = |s: &Self| {
            s.never_started
                .get(&agent)
                .is_some_and(|n| n.requester_told() || n.lead_told())
        };
        let was_told = told(self);
        match d.kind.as_str() {
            "HUNG" | "STALLED" => self.stall_move(
                &agent,
                crate::stall::LadderInput::Push {
                    session,
                    to,
                    at: ts,
                    msg_id: msg_id.to_string(),
                },
            ),
            "ESCALATED" => self.stall_move(
                &agent,
                crate::stall::LadderInput::Escalate {
                    session,
                    to,
                    at: ts,
                    msg_id: msg_id.to_string(),
                },
            ),
            "QUOTA" => {
                self.never_started_move(
                    &agent,
                    None,
                    crate::stall::NeverStartedInput::QuotaTold {
                        session,
                        notice: crate::stall::Notice {
                            to,
                            at: ts,
                            msg_id: msg_id.to_string(),
                        },
                    },
                );
            }
            "SPAWN-FAILED" => {
                self.never_started_move(
                    &agent,
                    None,
                    crate::stall::NeverStartedInput::RequesterTold {
                        session,
                        notice: crate::stall::Notice {
                            to,
                            at: ts,
                            msg_id: msg_id.to_string(),
                        },
                    },
                );
            }
            "NEVER_STARTED" => {
                self.never_started_move(
                    &agent,
                    None,
                    crate::stall::NeverStartedInput::LeadTold {
                        session,
                        notice: crate::stall::Notice {
                            to,
                            at: ts,
                            msg_id: msg_id.to_string(),
                        },
                    },
                );
            }
            _ => {}
        }
        // The first notice of a never-start counts against its profile, unless quota explains it.
        if !was_told
            && told(self)
            && d.text.contains(crate::stall::NEVER_WORKED)
            && let Some((key, asked)) = self.breaker_of(&agent)
        {
            let input = crate::stall::BreakerInput::NeverStarted {
                agent: &agent,
                asked,
                at: ts,
            };
            self.breaker_step(key, &input);
        }
    }

    /// Record the recipient host's first `msg.delivered` against the standing stall push or
    /// escalation that matches `msg_id`.
    pub(super) fn stall_delivered(&mut self, msg_id: &str, to: &str, at: DateTime<Utc>) {
        let Some(agent) = self
            .stalls
            .iter()
            .find_map(|(id, l)| (l.current_msg_id() == Some(msg_id)).then(|| id.clone()))
        else {
            return;
        };
        self.stall_move(
            &agent,
            crate::stall::LadderInput::Delivered {
                msg_id: msg_id.to_string(),
                to: to.to_string(),
                at,
            },
        );
    }

    fn serve_old_shape(&mut self, agent: &str) {
        let stop = self.episodes.get(agent);
        match stop.filter(|s| s.recorded) {
            Some(s) => {
                let row = Stuck {
                    cause: s.cause.kind(),
                    detail: s.detail.clone(),
                    until: s.cause.until(),
                    since: s.since,
                };
                self.stuck.insert(agent.to_string(), row);
            }
            None => {
                self.stuck.remove(agent);
            }
        }
        match stop.and_then(|s| s.program.as_ref()) {
            Some(p) => {
                // The cause's tag is the signal's name.
                let tag = serde_json::to_value(p.cause).ok();
                let row = Signal {
                    signal: tag
                        .as_ref()
                        .and_then(|v| v["cause"].as_str())
                        .unwrap_or_default()
                        .to_string(),
                    detail: Some(p.detail.clone()).filter(|d| !d.is_empty()),
                    program: p.name.clone(),
                    since: p.since,
                };
                self.signals.insert(agent.to_string(), row);
            }
            None => {
                self.signals.remove(agent);
            }
        }
    }
}

impl State {
    /// The fold of the events only the episodes read: a stuck record, hot and hung process
    /// reports, and the coordinator rotation's facts.
    /// Moved verbatim from `fold_one`, in the order it held them; `fold_one` calls it for these
    /// variants only.
    pub(super) fn fold_episodes(&mut self, e: &Event, k: &Known) {
        let ts = e.ts;
        match k {
            // A stuck record of an agent that is not up names no live episode (#455), nor does
            // one of a stretch the agent has since left.
            Known::AgentStuck(d)
                if !self.agents.contains_key(&d.agent)
                    || !self.same_session(&d.agent, d.session.as_deref())
                    // Written before the agent last started working: a spooled record of a
                    // stop it has left.
                    || (d.cause.is_some()
                        && self
                            .agents
                            .get(&d.agent)
                            .and_then(|a| a.worked)
                            .is_some_and(|w| ts < w)) => {}
            Known::AgentStuck(d) => {
                let session = self
                    .agents
                    .get(&d.agent)
                    .map(|a| a.session.clone())
                    .unwrap_or_default();
                match &d.cause {
                    Some(cause) => {
                        self.episode_move(
                            &d.agent,
                            EpisodeInput::Stuck {
                                cause: EpisodeCause::of(*cause, d.until),
                                detail: d.detail.clone(),
                                session: session.clone(),
                                at: ts,
                            },
                        );
                        self.stall_move(
                            &d.agent,
                            crate::stall::LadderInput::Classify {
                                session,
                                cause: *cause,
                                at: ts,
                            },
                        );
                    }
                    None => {
                        self.episode_move(&d.agent, EpisodeInput::Unstuck { at: ts });
                        self.stall_move(
                            &d.agent,
                            crate::stall::LadderInput::Clear {
                                session: d.session.clone(),
                                at: ts,
                            },
                        );
                    }
                }
            }
            // A hot group's kill proof comes from the orphan reports; only its own host may
            // report or clear it.
            Known::ProcessHog(d)
                if e.actor.kind != crate::event::ActorKind::Host
                    || e.actor.id != format!("host:{}", d.host) => {}
            Known::ProcessHog(d) => {
                let key = format!("{}:{}", d.host, d.pgid);
                match hog_next(self.hogs.get(&key), d, ts) {
                    Some(HogMove::Store(h)) => {
                        self.hogs.insert(key, *h);
                    }
                    Some(HogMove::Clear) => {
                        self.hogs.remove(&key);
                    }
                    None => {}
                }
            }
            // Kill proof: only the host it names may report or clear it.
            Known::ProcessHung(d)
                if e.actor.kind != crate::event::ActorKind::Host
                    || e.actor.id != format!("host:{}", d.host) => {}
            Known::ProcessHung(d) => {
                let key = format!("{}:{}", d.host, d.pid);
                match hang_next(self.hung.get(&key), d, ts) {
                    Some(HangMove::Store(r)) => {
                        self.hung.insert(key, r);
                    }
                    Some(HangMove::Clear) => {
                        self.hung.remove(&key);
                    }
                    None => {}
                }
            }
            Known::RotateNudged(d) => {
                if agent_host(&d.agent).is_some_and(|h| e.actor.id == format!("host:{h}"))
                    && self.root_coordinator_holder() == Some(d.agent.as_str())
                {
                    self.rotation_move(
                        &d.agent,
                        RotationInput::Nudge {
                            session: d.session.clone(),
                            at: ts,
                        },
                    );
                }
            }
            // Only the rotating root coordinator's own start counts.
            Known::RotateStarted(d) => {
                if e.actor.id == d.agent && self.root_coordinator_holder() == Some(d.agent.as_str())
                {
                    self.rotation_move(
                        &d.agent,
                        RotationInput::Start {
                            session: d.session.clone(),
                            attempt: d.attempt,
                            at: ts,
                        },
                    );
                }
            }
            Known::RotateFailed(d) => {
                let host_report =
                    agent_host(&d.agent).is_some_and(|h| e.actor.id == format!("host:{h}"));
                if (e.actor.id == d.agent || host_report)
                    && let (Some(session), Some(attempt)) = (&d.session, d.attempt)
                {
                    // A start already accepted while the agent held the role remains the proof
                    // of this attempt when the role moved before the failure report landed.
                    let rotating_proof = matches!(
                        self.rotations.get(&d.agent),
                        Some(Rotation::Rotating {
                            session: current_session,
                            attempt: current_attempt,
                            ..
                        }) if current_session == session && *current_attempt == attempt
                    );
                    if self.root_coordinator_holder() == Some(d.agent.as_str()) || rotating_proof {
                        self.rotation_move(
                            &d.agent,
                            RotationInput::Fail {
                                session: session.clone(),
                                attempt,
                                reason: d.reason.clone(),
                                at: ts,
                                at_shell: d.at_shell.unwrap_or(false),
                            },
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

/// An out-of-quota agent whose reset is at most this far out is just reported; further out
/// its work moves to the profile's `on_quota`.
pub const QUOTA_WAIT: Duration = Duration::minutes(30);

/// When a limit `cause` stopped at `since` lifts, as `recorded_reset`.
pub(crate) fn reset_of(cause: crate::state::EpisodeCause, since: DateTime<Utc>) -> DateTime<Utc> {
    cause.until().unwrap_or_else(|| {
        since
            + if matches!(cause, crate::state::EpisodeCause::RateLimit { .. }) {
                RL_DEFAULT
            } else {
                QUOTA_WAIT
            }
    })
}

/// The longest a limit's reset mutes an agent's rings, whatever reset it names.
pub const LIMIT_CAP: Duration = Duration::hours(24);

/// Whether a rate limit or an exhausted quota that has not reset yet holds `id` (#808): what
/// the idle, slow and stall rings skip, since nothing is to be done until it lifts. Its own
/// stop (the record or the program's signal) until its reset, a reset it does not name being
/// `RL_DEFAULT` or `QUOTA_WAIT` after it and none past `LIMIT_CAP`, so no stop holds for good;
/// and, while it is not working, for devin its host's shared rate limit (the devin path of
/// `quota_block_reason`), else its account's quota out on its host since before it idled
/// (`stopped_by_outage`). Not the rest of the spawn gate, which also refuses agy for a stale
/// report or a low bucket.
pub(crate) fn limited(s: &State, id: &str, now: DateTime<Utc>) -> bool {
    use crate::state::EpisodeCause as C;
    // A reset misread days ahead (a weekly one) mutes for at most `LIMIT_CAP`.
    let holds = |c: C, since: DateTime<Utc>| {
        matches!(c, C::RateLimit { .. } | C::Quota { .. })
            && reset_of(c, since).min(since + LIMIT_CAP) > now
    };
    let own = s.episodes.get(id).is_some_and(|e| {
        holds(e.cause, e.since) || e.program.as_ref().is_some_and(|p| holds(p.cause, p.since))
    });
    // The host's account only for an agent not working, idle since the outage began: one still
    // at work is not held by it, and its HUNG or STALLED must still page.
    own || s.agents.get(id).is_some_and(|a| {
        a.state != crate::event::AgentState::Working
            && match a.kind.as_deref() {
                Some(k) if shares_rate_limit(k) => {
                    crate::state::quota_block_reason(s, &a.host, k, now).is_some()
                }
                Some(k) => s
                    .quotas
                    .get(&format!("{}:{k}", a.host))
                    .is_some_and(|q| q.stopped_by_outage(a.since, now)),
                None => false,
            }
    })
}

/// When a limit the recorded `stop` names lifts: the reset its cause carries; with none,
/// 5 min for a rate limit and `QUOTA_WAIT` for a quota (a notice with no time is re-checked,
/// never held for good).
pub(crate) fn recorded_reset(stop: &crate::state::Program) -> DateTime<Utc> {
    reset_of(stop.cause, stop.since)
}

/// Why `kind` cannot start on `host` for lack of quota or login. Most kinds are blocked only by
/// their generic exhausted state. One with `Floors` (agy) is stricter because its account is
/// shared per host and its CLI tells us each bucket: no fresh login/quota row, a logged-out
/// probe, a report with no bucket of the floors' group or with one of a window no floor knows,
/// and a bucket under its floor all refuse the spawn.
pub(crate) fn quota_block_reason(
    state: &State,
    host: &str,
    kind: &str,
    now: DateTime<Utc>,
) -> Option<String> {
    // Devin's free-model rate limit, read off one agent's screen, is the host's login: every
    // devin there waits for its reset (#297). Another program's `rate_limit` is its turn's.
    let shares = shares_rate_limit(kind);
    let limited = state
        .agents
        .iter()
        .filter(|(_, a)| shares && a.host == host && a.kind.as_deref() == Some(kind))
        .filter_map(|(id, _)| state.episodes.get(id)?.program.as_ref())
        .filter(|p| matches!(p.cause, crate::state::EpisodeCause::RateLimit { .. }))
        .map(crate::state::recorded_reset)
        .filter(|r| *r > now)
        .max();
    if let Some(until) = limited {
        return Some(format!(
            "{kind} rate limited until {} UTC",
            until.format("%H:%M")
        ));
    }
    let q = state.quotas.get(&format!("{host}:{kind}"));
    let Some(floors) = floors(kind) else {
        let q = q?;
        return if q.exhausted_at(now) {
            Some(format!("{kind} quota exhausted"))
        } else if q.state_at(now) == crate::state::QuotaState::Unknown {
            // Held until a reading taken after the reset arrives (#1077).
            Some(format!("{kind} quota reading predates its reset"))
        } else {
            None
        };
    };
    let Some(q) = q else {
        return Some(format!("no {kind} quota/login report on this host"));
    };
    if now - q.read_at > floors.stale {
        return Some(format!("{kind} quota report is stale"));
    }
    if q.windows.is_empty() && q.exhausted {
        return Some(format!("{kind} is not logged in"));
    }
    let known = |name: &str| floors.windows.iter().any(|f| f.window == name);
    let mut group = q
        .windows
        .iter()
        .filter(|w| w.name.starts_with(floors.group))
        .peekable();
    if group.peek().is_none() {
        let name = floors.group.trim_end();
        return Some(format!("{kind} quota report has no {name} bucket"));
    }
    if let Some(w) = group.find(|w| !known(&w.name)) {
        return Some(format!(
            "{kind} quota report has an unknown bucket: {}",
            w.name
        ));
    }
    floors.windows.iter().find_map(|floor| {
        let w = q.windows.iter().find(|w| w.name == floor.window)?;
        let left = 100.0 - w.used_pct;
        let near = |within| w.resets_at.is_some_and(|reset| reset - now <= within);
        if left >= floor.min_left || floor.near_reset.is_some_and(near) {
            return None;
        }
        let far = match floor.near_reset {
            Some(_) => " and resets too far out",
            None => "",
        };
        Some(format!(
            "{kind} {} quota has {left:.0}% left{far}",
            floor.label
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::tests::{agent_ev, ev};

    /// `rotate.started` and `rotate.failed` are best effort. A lost one must not blind the
    /// fold: any newer attempt of the same incarnation is taken, and it ends an unreported
    /// `Rotating`. Older and duplicate attempts are still refused.
    #[test]
    fn a_newer_attempt_folds_after_a_lost_rotation_fact() {
        let fresh = Rotation::Fresh {
            session: "life".into(),
            last_attempt: 1,
        };
        let start = |attempt| RotationInput::Start {
            session: "life".into(),
            attempt,
            at: Utc::now(),
        };
        let fail = |attempt| RotationInput::Fail {
            session: "life".into(),
            attempt,
            reason: "x".into(),
            at: Utc::now(),
            at_shell: false,
        };
        let skipped = next_rotation(&fresh, &start(3)).expect("attempt 2's start was lost");
        assert!(matches!(skipped, Rotation::Rotating { attempt: 3, .. }));
        let unreported = next_rotation(&skipped, &start(4)).expect("attempt 3's failure was lost");
        assert!(matches!(unreported, Rotation::Rotating { attempt: 4, .. }));
        assert!(matches!(
            next_rotation(&fresh, &fail(3)),
            Some(Rotation::Failed { attempt: 3, .. })
        ));
        assert!(
            next_rotation(&unreported, &start(3)).is_none(),
            "older start"
        );
        assert!(
            next_rotation(&unreported, &fail(3)).is_none(),
            "older failure"
        );
        assert!(
            next_rotation(&fresh, &start(1)).is_none(),
            "repeated attempt"
        );
    }

    /// A stop signal is written as the agent goes idle: it may fold after that state. And
    /// the host's "back at work" clears its own record, never a signal it has not recorded.
    #[test]
    fn a_stop_signal_survives_a_later_state_and_an_unrecorded_clear() {
        let now = Utc::now();
        let p = Stop {
            program: signalled("account", None, "claude", now).unwrap().program,
            recorded: false,
            ..recorded(StuckCause::Account, "", None, now)
        };
        let from = StopState::Stopped(p);
        assert!(next_episode(&from, &EpisodeInput::Unstuck { at: now }).is_none());
        let late = EpisodeInput::Signal {
            kind: SignalKind::Account,
            detail: None,
            program: "claude".into(),
            // Never worked since: the state change after the signal is no replay mark.
            run: DateTime::<Utc>::default(),
            session: "up1".into(),
            at: now,
        };
        assert!(next_episode(&StopState::Running, &late).is_some());
    }

    /// The stopped-episode table: every (state, input) pair it does not list is refused.
    #[test]
    fn an_episode_allows_only_the_listed_moves() {
        let now = Utc::now();
        let stop = |cause| Stop {
            cause,
            detail: "d".into(),
            program: None,
            recorded: true,
            since: now,
            session: "up1".into(),
        };
        let stopped = |cause| StopState::Stopped(stop(cause));
        let states = [
            StopState::Running,             // 0
            stopped(EpisodeCause::Account), // 1
            stopped(EpisodeCause::RateLimit {
                until: Some(now + chrono::Duration::minutes(5)),
            }), // 2
        ];
        let sig = |kind: SignalKind, at: DateTime<Utc>| EpisodeInput::Signal {
            kind,
            detail: None,
            program: "claude".into(),
            run: now - chrono::Duration::hours(2),
            session: "up1".into(),
            at,
        };
        let inputs = [
            EpisodeInput::Stuck {
                cause: EpisodeCause::Waiting,
                detail: "idle".into(),
                session: "up1".into(),
                at: now,
            }, // 0
            EpisodeInput::Stuck {
                cause: EpisodeCause::Waiting,
                detail: "old".into(),
                session: "up1".into(),
                at: now - chrono::Duration::minutes(1),
            }, // 1: older than the standing record
            EpisodeInput::Unstuck { at: now }, // 2
            EpisodeInput::Unstuck {
                at: now - chrono::Duration::minutes(1),
            }, // 3: older than the standing record
            sig(SignalKind::RateLimit, now),   // 4
            sig(SignalKind::Idle, now),        // 5
            sig(SignalKind::Resumed, now),     // 6
            sig(SignalKind::Other, now),       // 7
            sig(SignalKind::RateLimit, now - chrono::Duration::minutes(1)), // 8: older than the record
            EpisodeInput::Signal {
                kind: SignalKind::Account,
                detail: None,
                program: "claude".into(),
                run: now,
                session: "up1".into(),
                at: now - chrono::Duration::minutes(1),
            }, // 9: a replay of a stretch already left
            EpisodeInput::Working,                                          // 10
            EpisodeInput::ReUp {
                session: "up2".into(),
            }, // 11
            EpisodeInput::Gone,                                             // 12
        ];
        let reup = |s: &StopState| match s {
            StopState::Stopped(s) => StopState::Stopped(Stop {
                session: "up2".into(),
                ..s.clone()
            }),
            _ => unreachable!(),
        };
        let older_limit = StopState::Stopped(Stop {
            since: now - chrono::Duration::minutes(1),
            ..stop(EpisodeCause::RateLimit {
                until: Some(now + chrono::Duration::minutes(4)),
            })
        });
        let legal: &[(usize, usize, StopState)] = &[
            (0, 0, stopped(EpisodeCause::Waiting)),
            // A record writes the stop it names; with none standing its own ts is the start.
            (
                0,
                1,
                StopState::Stopped(Stop {
                    since: now - chrono::Duration::minutes(1),
                    ..stop(EpisodeCause::Waiting)
                }),
            ),
            (1, 0, stopped(EpisodeCause::Waiting)),
            (2, 0, stopped(EpisodeCause::Waiting)),
            (1, 2, StopState::Running),
            (2, 2, StopState::Running),
            (
                0,
                4,
                stopped(EpisodeCause::RateLimit {
                    until: Some(now + chrono::Duration::minutes(5)),
                }),
            ),
            (
                1,
                4,
                stopped(EpisodeCause::RateLimit {
                    until: Some(now + chrono::Duration::minutes(5)),
                }),
            ),
            (
                2,
                4,
                stopped(EpisodeCause::RateLimit {
                    until: Some(now + chrono::Duration::minutes(5)),
                }),
            ),
            (
                0,
                8,
                StopState::Stopped(Stop {
                    since: now - chrono::Duration::minutes(1),
                    ..stop(EpisodeCause::RateLimit {
                        until: Some(now + chrono::Duration::minutes(4)),
                    })
                }),
            ),
            // A program's first word on a stop the host read, spooled behind that record.
            (1, 8, older_limit.clone()),
            (2, 8, older_limit.clone()),
            (1, 6, StopState::Running),
            (1, 7, StopState::Running),
            (2, 6, StopState::Running),
            (2, 7, StopState::Running),
            (1, 10, StopState::Running),
            (2, 10, StopState::Running),
            (1, 11, reup(&states[1])),
            (2, 11, reup(&states[2])),
            (0, 12, StopState::Running),
            (1, 12, StopState::Running),
            (2, 12, StopState::Running),
        ];
        for (i, state) in states.iter().enumerate() {
            for (j, input) in inputs.iter().enumerate() {
                let want = legal
                    .iter()
                    .find(|(s, e, _)| *s == i && *e == j)
                    .map(|(_, _, to)| to.clone());
                assert_eq!(
                    next_episode(state, input).map(|e| {
                        match e {
                            // The compared value drops detail/program/recorded: the stop's
                            // provenance fields, checked by the fold tests.
                            StopState::Stopped(mut s) => {
                                s.detail = "d".into();
                                s.program = None;
                                s.recorded = true;
                                StopState::Stopped(s)
                            }
                            e => e,
                        }
                    }),
                    want,
                    "{state:?} + {input:?}"
                );
            }
        }
    }

    /// Host and CLI reader may both report one failure, and a failure of attempt 1 may land
    /// after attempt 2 started in the same session: neither moves the projection.
    #[test]
    fn a_late_or_duplicate_rotate_failure_of_an_older_attempt_is_refused() {
        let c = "agent:h/s/coordinator";
        let by_agent = |body: Known| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: c.into(),
                },
                "p",
                body,
            )
            .into_event()
        };
        let mut s = State::default();
        let up = ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: c.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        )
        .into_event();
        let session = up.id.clone();
        s.apply(&up);
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentRole(AgentRole {
                    agent: c.into(),
                    level: Some(Level::RootCoordinator),
                    lead: None,
                    domain: None,
                }),
            )
            .into_event(),
        );
        let started = |attempt| {
            by_agent(Known::RotateStarted(RotateStarted {
                agent: c.into(),
                session: session.clone(),
                attempt,
            }))
        };
        let failed = |attempt, reason: &str| {
            by_agent(Known::RotateFailed(RotateFailed {
                agent: c.into(),
                reason: reason.into(),
                session: Some(session.clone()),
                attempt: Some(attempt),
                at_shell: Some(false),
            }))
        };
        s.apply(&started(1));
        s.apply(&failed(1, "stall"));
        let first = s.rotations[c].clone();
        s.apply(&failed(1, "the same failure, from the other reader"));
        assert_eq!(s.rotations[c], first, "a duplicate failure changes nothing");
        s.apply(&started(2));
        s.apply(&failed(1, "late"));
        assert!(
            matches!(s.rotations[c], Rotation::Rotating { attempt: 2, .. }),
            "a late failure of attempt 1 leaves attempt 2: {:?}",
            s.rotations[c]
        );
    }

    #[test]
    fn a_late_rotate_failure_of_the_old_session_is_refused() {
        let c = "agent:h/s/coordinator";
        let by_agent = |body: Known| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: c.into(),
                },
                "p",
                body,
            )
            .into_event()
        };
        let up = || {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: c.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: Some("w:1".into()),
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        let first = up();
        let old_session = first.id.clone();
        s.apply(&first);
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentRole(AgentRole {
                    agent: c.into(),
                    level: Some(Level::RootCoordinator),
                    lead: None,
                    domain: None,
                }),
            )
            .into_event(),
        );
        s.apply(&by_agent(Known::RotateStarted(RotateStarted {
            agent: c.into(),
            session: old_session.clone(),
            attempt: 1,
        })));
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: c.into(),
                    reason: Some("agent left the pane".into()),
                    session: Some(old_session.clone()),
                }),
            )
            .into_event(),
        );
        let second = up();
        let new_session = second.id.clone();
        s.apply(&second);
        s.apply(&by_agent(Known::RotateStarted(RotateStarted {
            agent: c.into(),
            session: old_session.clone(),
            attempt: 1,
        })));
        s.apply(&by_agent(Known::RotateFailed(RotateFailed {
            agent: c.into(),
            reason: "the start failed".into(),
            session: Some(old_session.clone()),
            attempt: Some(1),
            at_shell: Some(true),
        })));
        assert_eq!(
            s.rotations[c],
            Rotation::Fresh {
                session: new_session.clone(),
                last_attempt: 1,
            },
            "the late start and failure did not mark the fresh session"
        );
        s.apply(&by_agent(Known::RotateStarted(RotateStarted {
            agent: c.into(),
            session: new_session.clone(),
            attempt: 2,
        })));
        s.apply(&by_agent(Known::RotateFailed(RotateFailed {
            agent: c.into(),
            reason: "the start failed".into(),
            session: Some(new_session),
            attempt: Some(2),
            at_shell: Some(true),
        })));
        assert!(matches!(
            s.rotations[c],
            Rotation::Failed { attempt: 2, .. }
        ));
    }

    /// A rotation may start without a nudge, and `rotate.started` is best-effort: its loss must
    /// not swallow the session-and-attempt failure that does arrive. The same holds for a retry
    /// after an earlier failure.
    #[test]
    fn a_rotate_failure_without_the_lost_start_still_folds() {
        let c = "agent:h/s/coordinator";
        let up = ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: c.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        )
        .into_event();
        let session = up.id.clone();
        let mut s = State::default();
        s.apply(&up);
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentRole(AgentRole {
                    agent: c.into(),
                    level: Some(Level::RootCoordinator),
                    lead: None,
                    domain: None,
                }),
            )
            .into_event(),
        );
        let fail = |attempt| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: c.into(),
                },
                "p",
                Known::RotateFailed(RotateFailed {
                    agent: c.into(),
                    reason: "the old session stayed".into(),
                    session: Some(session.clone()),
                    attempt: Some(attempt),
                    at_shell: Some(false),
                }),
            )
            .into_event()
        };
        s.apply(&fail(1));
        assert!(
            matches!(s.rotations[c], Rotation::Failed { attempt: 1, .. }),
            "the first rotation may legally start without a nudge"
        );
        s.apply(&fail(2));
        assert!(
            matches!(s.rotations[c], Rotation::Failed { attempt: 2, .. }),
            "a retried rotation whose start was lost is still on the record"
        );
    }

    /// Rotation facts are the root coordinator's: the command checks the role, so the fold must
    /// too, or any agent can mint a `doctor` rotation finding for itself.
    #[test]
    fn rotation_facts_of_an_agent_without_the_coordinator_role_are_refused() {
        let c = "agent:h/s/coordinator";
        let up = ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: c.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        )
        .into_event();
        let session = up.id.clone();
        let mut s = State::default();
        s.apply(&up);
        let by_agent = |body: Known| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: c.into(),
                },
                "p",
                body,
            )
            .into_event()
        };
        s.apply(&by_agent(Known::RotateStarted(RotateStarted {
            agent: c.into(),
            session: session.clone(),
            attempt: 1,
        })));
        s.apply(&by_agent(Known::RotateFailed(RotateFailed {
            agent: c.into(),
            reason: "self-declared".into(),
            session: Some(session),
            attempt: Some(1),
            at_shell: Some(false),
        })));
        assert!(
            matches!(s.rotations[c], Rotation::Fresh { .. }),
            "no coordinator role, no rotation state: {:?}",
            s.rotations[c]
        );
    }

    /// The host's rotation nudge is a rotation event of the current session, not only the text
    /// of a tell. Another host's or another session's is refused.
    #[test]
    fn a_rotation_nudge_is_session_scoped_and_host_scoped() {
        let c = "agent:h/s/coordinator";
        let up = ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: c.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        )
        .into_event();
        let session = up.id.clone();
        let mut s = State::default();
        s.apply(&up);
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentRole(AgentRole {
                    agent: c.into(),
                    level: Some(Level::RootCoordinator),
                    lead: None,
                    domain: None,
                }),
            )
            .into_event(),
        );
        let nudge = |host: &str, session: &str| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: host.into(),
                },
                "p",
                Known::RotateNudged(RotateNudged {
                    agent: c.into(),
                    session: session.into(),
                    why: "context".into(),
                }),
            )
            .into_event()
        };
        s.apply(&nudge("host:other", &session));
        assert!(matches!(s.rotations[c], Rotation::Fresh { .. }));
        s.apply(&nudge("host:h", "older-session"));
        assert!(matches!(s.rotations[c], Rotation::Fresh { .. }));
        s.apply(&nudge("host:h", &session));
        assert!(matches!(s.rotations[c], Rotation::Nudged { .. }));
    }

    #[test]
    fn a_signal_folds_latest_and_episode_marks_clear_it() {
        let sig = |signal: &str, detail: Option<&str>| {
            agent_ev(Known::AgentSignal(AgentSignal {
                agent: "agent:h/s/a".into(),
                program: "claude".into(),
                signal: signal.into(),
                detail: detail.map(str::to_string),
            }))
            .into_event()
        };
        let born = ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: None,
            }),
        )
        .into_event();
        let mut s = State::fold([&born]);
        s.apply(&sig("permission", None));
        assert_eq!(s.episodes["agent:h/s/a"].cause, EpisodeCause::Permission);
        // a newer signal replaces; an older one arriving late does not rewind
        s.apply(&sig("question", Some("which?")));
        assert_eq!(s.episodes["agent:h/s/a"].cause, EpisodeCause::Question);
        assert_eq!(s.episodes["agent:h/s/a"].detail, "which?");
        let mut old = sig("error", Some("late"));
        old.ts = s.episodes["agent:h/s/a"].since - chrono::Duration::minutes(1);
        s.apply(&old);
        assert_eq!(s.episodes["agent:h/s/a"].cause, EpisodeCause::Question);
        // Claude's idle_prompt a minute after a failed login keeps the account stop (#460)
        s.apply(&sig("account", Some("authentication_failed")));
        s.apply(&sig("idle", None));
        assert_eq!(s.episodes["agent:h/s/a"].cause, EpisodeCause::Account);
        assert!(s.stopped_on_account("agent:h/s/a"));
        // prompt and turn_end open a new episode: the stored signal clears
        s.apply(&sig("turn_end", None));
        assert!(s.episodes.is_empty());
        s.apply(&sig("rate_limit", None));
        s.apply(&sig("prompt", None));
        assert!(s.episodes.is_empty());
        // and turning working or going down clears it too
        let up = |state| {
            ev(
                ActorKind::Host,
                Known::AgentState(AgentStateChanged {
                    bg_job: None,
                    agent: "agent:h/s/a".into(),
                    state,
                    session: None,
                }),
            )
            .into_event()
        };
        s.apply(&sig("error", Some("e")));
        s.apply(&up(AgentState::Working));
        assert!(s.episodes.is_empty());
        s.apply(&sig("error", Some("e")));
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: "agent:h/s/a".into(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        );
        assert!(s.episodes.is_empty());
    }

    #[test]
    fn a_hung_report_folds_keeps_its_first_since_and_clears() {
        let mut s = State::default();
        let hung = |evidence: Option<&str>| {
            ev(
                ActorKind::Host,
                Known::ProcessHung(ProcessHung {
                    host: "h".into(),
                    pid: 30,
                    pids: vec![30, 31],
                    agent: Some("agent:h/s/o-1".into()),
                    command: Some("bash scripts/e2e.sh".into()),
                    started: None,
                    evidence: evidence.map(str::to_string),
                    since: None,
                    checked: None,
                    notice: None,
                }),
            )
            .into_event()
        };
        let first = hung(Some("0% CPU"));
        s.apply(&first);
        s.apply(&hung(Some("0% CPU, 6m")));
        let h = &s.hung["h:30"];
        assert_eq!(h.since, Some(first.ts), "the first report dates it");
        assert_eq!(h.evidence.as_deref(), Some("0% CPU, 6m"));
        assert_eq!(h.pids, vec![30, 31]);
        s.apply(&hung(None));
        assert!(s.hung.is_empty());
    }

    fn hang(
        evidence: Option<&str>,
        started: Option<DateTime<Utc>>,
        notice: Option<HangNotice>,
    ) -> Event {
        ev(
            ActorKind::Host,
            Known::ProcessHung(ProcessHung {
                host: "h".into(),
                pid: 30,
                pids: vec![30],
                agent: None,
                command: None,
                started,
                evidence: evidence.map(str::to_string),
                since: None,
                checked: None,
                notice,
            }),
        )
        .into_event()
    }

    #[test]
    fn a_hung_notice_only_moves_forward_and_an_older_writer_keeps_it() {
        let t = Utc::now();
        let told = HangNotice::OwnerTold { at: t };
        let esc = HangNotice::Escalated { at: t };
        let mut s = State::default();
        s.apply(&hang(Some("e"), None, Some(HangNotice::Untold)));
        s.apply(&hang(Some("e"), None, Some(told)));
        assert_eq!(s.hung["h:30"].notice, Some(told));
        s.apply(&hang(Some("e"), None, None));
        assert_eq!(
            s.hung["h:30"].notice,
            Some(told),
            "an old-shape report keeps it"
        );
        s.apply(&hang(Some("e"), None, Some(esc)));
        s.apply(&hang(Some("e"), None, Some(told)));
        s.apply(&hang(Some("e"), None, Some(HangNotice::Untold)));
        assert_eq!(s.hung["h:30"].notice, Some(esc), "no move back");
    }

    #[test]
    fn a_late_clear_of_an_older_process_on_a_reused_pid_changes_nothing() {
        let old = Utc::now() - chrono::Duration::hours(1);
        let new = Utc::now();
        let mut s = State::default();
        s.apply(&hang(
            Some("e"),
            Some(new),
            Some(HangNotice::OwnerTold { at: new }),
        ));
        s.apply(&hang(None, Some(old), None));
        assert!(
            s.hung.contains_key("h:30"),
            "a late clear of the old process"
        );
        s.apply(&hang(None, Some(new), None));
        assert!(s.hung.is_empty(), "the clear naming the stored process");
    }

    #[test]
    fn a_newer_process_on_the_pid_starts_an_untold_episode_and_an_unnamed_clear_still_clears() {
        let old = Utc::now() - chrono::Duration::hours(1);
        let new = Utc::now();
        let mut s = State::default();
        s.apply(&hang(
            Some("e"),
            Some(old),
            Some(HangNotice::Escalated { at: old }),
        ));
        s.apply(&hang(Some("e"), Some(new), None));
        assert_eq!(s.hung["h:30"].notice, None);
        s.apply(&hang(None, None, None));
        assert!(s.hung.is_empty(), "an old-shape clear names no start");
    }

    #[test]
    fn a_hung_record_from_an_older_binary_reads_and_writes_without_a_notice() {
        let line = r#"{"host":"h","pid":30,"evidence":"0% CPU"}"#;
        let h: ProcessHung = serde_json::from_str(line).unwrap();
        assert_eq!(h.notice, None);
        assert!(!serde_json::to_string(&h).unwrap().contains("notice"));
        let n = r#"{"host":"h","pid":30,"evidence":"e","notice":{"state":"untold"}}"#;
        assert_eq!(
            serde_json::from_str::<ProcessHung>(n).unwrap().notice,
            Some(HangNotice::Untold)
        );
    }

    #[test]
    fn every_stored_notice_meets_every_reported_one_against_the_written_moves() {
        let t = Utc::now();
        let t2 = t + chrono::Duration::minutes(5);
        let (u, o, o2, e) = (
            HangNotice::Untold,
            HangNotice::OwnerTold { at: t },
            HangNotice::OwnerTold { at: t2 },
            HangNotice::Escalated { at: t },
        );
        // (stored, reported, result): forward moves and fills land, everything else keeps stored.
        let moves = [
            (None, None, None),
            (None, Some(u), Some(u)),
            (None, Some(o), Some(o)),
            (None, Some(e), Some(e)),
            (Some(u), None, Some(u)),
            (Some(u), Some(u), Some(u)),
            (Some(u), Some(o), Some(o)),
            (Some(u), Some(e), Some(e)),
            (Some(o), None, Some(o)),
            (Some(o), Some(u), Some(o)),
            (Some(o), Some(o2), Some(o)),
            (Some(o), Some(e), Some(e)),
            (Some(e), None, Some(e)),
            (Some(e), Some(u), Some(e)),
            (Some(e), Some(o), Some(e)),
            (Some(e), Some(e), Some(e)),
        ];
        let rec = |notice| ProcessHung {
            host: "h".into(),
            pid: 30,
            pids: vec![30],
            agent: None,
            command: None,
            started: Some(t),
            evidence: Some("e".into()),
            since: None,
            checked: None,
            notice,
        };
        for (stored, reported, want) in moves {
            let got = hang_next(Some(&rec(stored)), &rec(reported), t2);
            assert_eq!(
                got,
                Some(HangMove::Store(ProcessHung {
                    since: Some(t2),
                    ..rec(want)
                })),
                "stored {stored:?}, reported {reported:?}"
            );
        }
    }

    #[test]
    fn a_late_report_of_an_older_process_on_a_reused_pid_changes_nothing() {
        let old = Utc::now() - chrono::Duration::hours(1);
        let new = Utc::now();
        let mut s = State::default();
        s.apply(&hang(
            Some("e"),
            Some(new),
            Some(HangNotice::Escalated { at: new }),
        ));
        let before = s.hung["h:30"].clone();
        s.apply(&hang(Some("e"), Some(old), None));
        assert_eq!(s.hung["h:30"], before, "a late report of the old process");
        s.apply(&hang(Some("e"), Some(new), Some(HangNotice::Untold)));
        let h = &s.hung["h:30"];
        assert_eq!(
            (h.started, h.notice),
            (Some(new), Some(HangNotice::Escalated { at: new })),
            "the same process still folds"
        );
    }

    #[test]
    fn a_report_naming_a_start_on_a_record_that_names_none_keeps_the_episode() {
        let t = Utc::now();
        let mut s = State::default();
        s.apply(&hang(
            Some("e"),
            None,
            Some(HangNotice::OwnerTold { at: t }),
        ));
        let before = s.hung["h:30"].clone();
        s.apply(&hang(Some("e"), Some(t), None));
        let h = &s.hung["h:30"];
        assert_eq!(
            (h.started, h.since, h.notice),
            (Some(t), before.since, before.notice),
            "the reported start backfills the stored process's"
        );
    }

    #[test]
    fn a_report_of_a_newer_start_is_a_new_episode_and_one_naming_no_start_keeps_the_episode() {
        let old = Utc::now() - chrono::Duration::hours(1);
        let new = Utc::now();
        let mut s = State::default();
        s.apply(&hang(
            Some("e"),
            Some(old),
            Some(HangNotice::Escalated { at: old }),
        ));
        let before = s.hung["h:30"].clone();
        s.apply(&hang(Some("e"), None, None));
        assert_eq!(s.hung["h:30"], before, "no start: the stored process");
        s.apply(&hang(Some("e"), Some(new), None));
        let h = &s.hung["h:30"];
        assert_eq!(
            (h.started, h.notice),
            (Some(new), None),
            "a newer start: new episode"
        );
    }

    #[test]
    fn an_old_binarys_event_line_folds_and_a_notice_round_trips() {
        let line = serde_json::to_string(&hang(Some("0% CPU"), Some(Utc::now()), None)).unwrap();
        assert!(!line.contains("notice"), "{line}");
        let e: Event = serde_json::from_str(&line).expect("the old shape parses");
        let mut s = State::default();
        s.apply(&e);
        assert_eq!(s.hung["h:30"].notice, None);
        for n in [
            HangNotice::Untold,
            HangNotice::OwnerTold { at: Utc::now() },
            HangNotice::Escalated { at: Utc::now() },
        ] {
            let j = serde_json::to_string(&n).unwrap();
            assert_eq!(serde_json::from_str::<HangNotice>(&j).unwrap(), n);
        }
        assert_eq!(
            serde_json::to_string(&HangNotice::Untold).unwrap(),
            r#"{"state":"untold"}"#
        );
    }

    #[test]
    fn a_hog_report_folds_keeps_its_first_since_stops_and_clears() {
        let mut s = State::default();
        let hog = |cpu_pct, stopped: Option<&str>| {
            ev(
                ActorKind::Host,
                Known::ProcessHog(ProcessHog {
                    host: "h".into(),
                    pgid: 100,
                    procs: 2,
                    pids: vec![100, 101],
                    cpu_pct,
                    chain: vec!["launchd(1)".into(), "python(101)".into()],
                    started: None,
                    since: None,
                    stopped: stopped.map(str::to_string),
                    stopped_at: stopped.map(|_| Utc::now()),
                    foreign: false,
                }),
            )
            .into_event()
        };
        let first = hog(Some(80), None);
        s.apply(&first);
        s.apply(&hog(Some(83), None));
        let h = &s.hogs["h:100"];
        assert_eq!(
            h.group.since,
            Some(first.ts),
            "the first hot report dates it"
        );
        assert_eq!(h.group.cpu_pct, Some(83));
        assert!(h.stopped().is_none());
        s.apply(&hog(None, Some("TERM 100, 101")));
        let h = &s.hogs["h:100"];
        assert_eq!(h.stopped().map(|(how, _)| how), Some("TERM 100, 101"));
        s.apply(&hog(None, None));
        assert!(s.hogs.is_empty(), "an empty report clears it");
    }

    #[test]
    fn the_hog_table() {
        let t0 = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let t1 = t0 + chrono::Duration::minutes(10);
        let rep = |cpu_pct: Option<u32>, stopped: Option<&str>, started| {
            ev(
                ActorKind::Host,
                Known::ProcessHog(ProcessHog {
                    host: "h".into(),
                    pgid: 100,
                    procs: 2,
                    pids: vec![100, 101],
                    cpu_pct,
                    chain: Vec::new(),
                    started,
                    since: None,
                    stopped: stopped.map(str::to_string),
                    stopped_at: stopped.map(|_| Utc::now()),
                    foreign: false,
                }),
            )
            .into_event()
        };
        let hot = rep(Some(80), None, Some(t0));
        let stop = rep(Some(80), Some("TERM"), Some(t0));
        let clear = rep(None, None, Some(t0));
        let mut s = State::default();
        // A clear or a stop for a group never reported is refused.
        s.apply(&clear);
        s.apply(&stop);
        assert!(s.hogs.is_empty());
        // (none) -> Hot -> Hot keeps `since` while the start matches.
        s.apply(&hot);
        let since = s.hogs["h:100"].group.since;
        s.apply(&rep(Some(83), None, Some(t0)));
        assert_eq!(s.hogs["h:100"].group.since, since);
        // A different start is a different group on the reused pgid: `since` resets.
        let next = rep(Some(84), None, Some(t1));
        let next_ts = next.ts;
        s.apply(&next);
        let h = &s.hogs["h:100"];
        assert_eq!(
            h.group.since,
            Some(next_ts),
            "a different start is a new group: since resets"
        );
        assert_eq!(h.group.started, Some(t1));
        // A stop or clear naming another start is a dead group's: refused.
        s.apply(&rep(Some(80), Some("KILL"), Some(t0)));
        s.apply(&rep(None, None, Some(t0)));
        let h = &s.hogs["h:100"];
        assert!(h.stopped().is_none(), "another start's stop is refused");
        // Hot -> Stopped for the same start.
        s.apply(&rep(Some(80), Some("TERM"), Some(t1)));
        assert!(s.hogs["h:100"].stopped().is_some());
        // Stopped is terminal: a second stop and a hot report for the same start refuse.
        let mut later = rep(Some(99), Some("KILL"), Some(t1));
        later.ts += chrono::Duration::seconds(1);
        s.apply(&later);
        assert_eq!(
            s.hogs["h:100"].stopped().map(|(how, _)| how),
            Some("TERM"),
            "a second stop report changes nothing"
        );
        let mut hot_again = rep(Some(90), None, Some(t1));
        hot_again.ts += chrono::Duration::seconds(2);
        s.apply(&hot_again);
        assert!(
            s.hogs["h:100"].stopped().is_some(),
            "a hot report for a stopped start is refused"
        );
        // A reused pgid's new start writes a fresh Hot.
        let mut new_group = rep(Some(70), None, Some(t1 + chrono::Duration::hours(1)));
        new_group.ts += chrono::Duration::seconds(3);
        s.apply(&new_group);
        assert!(s.hogs["h:100"].stopped().is_none());
        // An event older than the record is refused.
        let mut stale = rep(None, None, s.hogs["h:100"].group.started);
        stale.ts = s.hogs["h:100"].ts - chrono::Duration::minutes(1);
        s.apply(&stale);
        assert!(
            s.hogs.contains_key("h:100"),
            "a stale replay changes nothing"
        );
        // A clear naming the record's start removes it.
        let mut end = rep(None, None, s.hogs["h:100"].group.started);
        end.ts = s.hogs["h:100"].ts + chrono::Duration::seconds(1);
        s.apply(&end);
        assert!(s.hogs.is_empty());
    }

    #[test]
    fn a_hog_report_counts_only_from_the_host_it_names() {
        let body = |host: &str| {
            Known::ProcessHog(ProcessHog {
                host: host.into(),
                pgid: 100,
                procs: 1,
                pids: vec![100],
                cpu_pct: Some(80),
                chain: Vec::new(),
                started: None,
                since: None,
                stopped: None,
                stopped_at: None,
                foreign: false,
            })
        };
        let mut s = State::default();
        s.apply(&ev(ActorKind::Agent, body("h")).into_event());
        assert!(s.hogs.is_empty(), "an agent cannot report a process hog");
        s.apply(&ev(ActorKind::Host, body("other")).into_event());
        assert!(s.hogs.is_empty(), "host:h cannot report for another host");
        s.apply(&ev(ActorKind::Host, body("h")).into_event());
        assert_eq!(s.hogs.len(), 1);
    }

    #[test]
    fn a_hung_report_counts_only_from_the_host_it_names() {
        let body = |host: &str| {
            Known::ProcessHung(ProcessHung {
                host: host.into(),
                pid: 30,
                pids: vec![30],
                agent: None,
                command: None,
                started: None,
                evidence: Some("0% CPU".into()),
                since: None,
                checked: None,
                notice: None,
            })
        };
        let mut s = State::default();
        s.apply(&ev(ActorKind::Agent, body("h")).into_event());
        assert!(s.hung.is_empty(), "an agent cannot report a process hung");
        s.apply(&ev(ActorKind::Host, body("other")).into_event());
        assert!(s.hung.is_empty(), "host:h cannot report for another host");
        assert!(crate::doctor::hung_pids(&s, "h", Utc::now()).is_empty());
        s.apply(&ev(ActorKind::Host, body("h")).into_event());
        assert_eq!(s.hung.len(), 1);
        let mut clear = ev(ActorKind::Agent, body("h"));
        if let Known::ProcessHung(d) = &mut clear.body {
            d.evidence = None;
        }
        s.apply(&clear.into_event());
        assert_eq!(s.hung.len(), 1, "nor clear one");
    }

    /// A record written before the agent last started working names a stop it has left. The
    /// event carries no field for it, so an older binary reads the same log.
    #[test]
    fn a_stuck_record_older_than_the_last_working_stretch_is_refused() {
        let a = "agent:h/s/a".to_string();
        let host = |k| ev(ActorKind::Host, k).into_event();
        let up = host(Known::AgentUp(AgentUp {
            agent: a.clone(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Working,
            pane: None,
        }));
        let idle = host(Known::AgentState(AgentStateChanged {
            bg_job: None,
            agent: a.clone(),
            state: AgentState::Idle,
            session: None,
        }));
        let record = host(Known::AgentStuck(AgentStuck {
            agent: a.clone(),
            cause: Some(StuckCause::Waiting),
            detail: "q".into(),
            until: None,
            session: None,
        }));
        let mut s = State::fold([&up, &idle]);
        let mut old = record.clone();
        old.ts = s.agents[&a].worked.unwrap() - chrono::Duration::minutes(1);
        s.apply(&old);
        assert!(s.episodes.is_empty());
        s.apply(&record);
        assert!(s.episodes.contains_key(&a));
    }

    /// The wire rule: events an older host writes parse and fold, and the served state still
    /// carries `stuck` and `signals` in the shape an older `ps`, `tui` or board reads.
    #[test]
    fn old_shape_events_fold_and_the_state_keeps_the_old_maps() {
        let a = "agent:h/s/a";
        let up = ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: None,
            }),
        )
        .into_event();
        let old = |ty: &str, data: serde_json::Value| {
            let mut v = serde_json::to_value(&up).unwrap();
            v["id"] = ulid::Ulid::new().to_string().into();
            v["type"] = ty.into();
            v["data"] = data;
            v["ts"] = serde_json::to_value(Utc::now()).unwrap();
            serde_json::from_value::<Event>(v).unwrap()
        };
        let signal = old(
            "agent.signal",
            serde_json::json!({"agent": a, "program": "claude", "signal": "error", "detail": "boom"}),
        );
        let stuck = old(
            "agent.stuck",
            serde_json::json!({"agent": a, "cause": "error", "detail": "error: boom"}),
        );
        let mut s = State::fold([&up, &signal, &stuck]);
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["signals"][a]["signal"], "error");
        assert_eq!(v["signals"][a]["program"], "claude");
        assert_eq!(v["signals"][a]["detail"], "boom");
        assert_eq!(v["stuck"][a]["cause"], "error");
        assert_eq!(v["stuck"][a]["detail"], "error: boom");
        s.apply(&old(
            "agent.signal",
            serde_json::json!({"agent": a, "program": "claude", "signal": "prompt"}),
        ));
        assert!(s.stuck.is_empty() && s.signals.is_empty());
    }

    #[test]
    fn stall_ladder_folds_classified_pushed_delivered_escalated_and_resets() {
        use crate::stall::Ladder;

        let t0: DateTime<Utc> = "2026-12-01T10:00:00Z".parse().unwrap();
        let at = |m: i64| t0 + chrono::Duration::minutes(m);
        let host_ev = |host: &str, m: i64, re: Option<&str>, body: Known| {
            let mut env = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: format!("host:{host}"),
                },
                "p",
                body,
            );
            if let Some(r) = re {
                env = env.re(r);
            }
            let mut e = env.into_event();
            e.ts = at(m);
            e
        };
        let a = "agent:h/s/a";
        let l1 = "agent:h/s/l1";
        let l2 = "agent:h/s/l2";
        let root = "agent:h/s/root";

        let mut s = State::default();
        let up1 = host_ev(
            "h",
            0,
            None,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                pane: Some("w:1".into()),
                state: AgentState::Idle,
            }),
        );
        let s1 = up1.id.clone();
        s.apply(&up1);
        for id in [l1, l2, root] {
            s.apply(&host_ev(
                "h",
                0,
                None,
                Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    pane: Some(format!("w:{id}")),
                    state: AgentState::Idle,
                }),
            ));
        }
        assert!(s.stalls.is_empty());

        // Classify -> Classified
        s.apply(&host_ev(
            "h",
            10,
            None,
            Known::AgentStuck(AgentStuck {
                agent: a.into(),
                cause: Some(StuckCause::Waiting),
                detail: "idle".into(),
                until: None,
                session: Some(s1.clone()),
            }),
        ));
        assert!(matches!(
            s.stalls.get(a),
            Some(Ladder::Classified {
                session,
                cause: StuckCause::Waiting,
                ..
            }) if session == &s1
        ));

        // Push -> Pushed
        let push1 = host_ev(
            "h",
            20,
            Some(&s1),
            Known::MsgSent(MsgSent {
                to: l1.into(),
                kind: "STALLED".into(),
                reference: a.into(),
                text: "idle for 20m".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        s.apply(&push1);
        assert!(matches!(
            s.stalls.get(a),
            Some(Ladder::Pushed {
                to,
                msg_id,
                delivered: None,
                ..
            }) if to == l1 && msg_id == &push1.id
        ));

        // Duplicate push is refused.
        let push_dup = host_ev(
            "h",
            21,
            Some(&s1),
            Known::MsgSent(MsgSent {
                to: l1.into(),
                kind: "STALLED".into(),
                reference: a.into(),
                text: "dup".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        s.apply(&push_dup);
        assert_eq!(
            s.stalls[a].current_msg_id(),
            Some(push1.id.as_str()),
            "second push in one episode is refused"
        );

        // Delivery records first delivered timestamp; second delivery (re-ring) keeps the first.
        s.apply(&host_ev(
            "h",
            22,
            Some(&push1.id),
            Known::MsgDelivered(MsgDelivered {
                to: l1.into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: false,
            }),
        ));
        assert_eq!(s.stalls[a].current_delivery(), Some((l1, at(22))));
        s.apply(&host_ev(
            "h",
            25,
            Some(&push1.id),
            Known::MsgDelivered(MsgDelivered {
                to: l1.into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(2),
                ack: true,
                session: None,
                taken: false,
            }),
        ));
        assert_eq!(s.stalls[a].current_delivery(), Some((l1, at(22))));

        // Escalating back to l1 (already told) is refused.
        s.apply(&host_ev(
            "h",
            37,
            Some(&s1),
            Known::MsgSent(MsgSent {
                to: l1.into(),
                kind: "ESCALATED".into(),
                reference: a.into(),
                text: "esc".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(matches!(s.stalls.get(a), Some(Ladder::Pushed { .. })));

        // Escalate to l2 -> Escalated
        let esc1 = host_ev(
            "h",
            38,
            Some(&s1),
            Known::MsgSent(MsgSent {
                to: l2.into(),
                kind: "ESCALATED".into(),
                reference: a.into(),
                text: "esc to l2".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        s.apply(&esc1);
        assert!(matches!(
            s.stalls.get(a),
            Some(Ladder::Escalated {
                to,
                msg_id,
                delivered: None,
                ..
            }) if to == l2 && msg_id == &esc1.id
        ));
        assert!(s.stalls[a].already_told(l1));
        assert!(s.stalls[a].already_told(l2));

        // Late delivery for push1 does NOT mark esc1 delivered.
        s.apply(&host_ev(
            "h",
            39,
            Some(&push1.id),
            Known::MsgDelivered(MsgDelivered {
                to: l1.into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(3),
                ack: true,
                session: None,
                taken: false,
            }),
        ));
        assert_eq!(s.stalls[a].current_delivery(), None);

        // Delivery for esc1 succeeds.
        s.apply(&host_ev(
            "h",
            40,
            Some(&esc1.id),
            Known::MsgDelivered(MsgDelivered {
                to: l2.into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: false,
            }),
        ));
        assert_eq!(s.stalls[a].current_delivery(), Some((l2, at(40))));

        // Escalate to root -> Escalated; escalating back to l1 or l2 is refused.
        let esc2 = host_ev(
            "h",
            56,
            Some(&s1),
            Known::MsgSent(MsgSent {
                to: root.into(),
                kind: "ESCALATED".into(),
                reference: a.into(),
                text: "esc to root".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        s.apply(&esc2);
        assert_eq!(s.stalls[a].current_msg_id(), Some(esc2.id.as_str()));
        for prev in [l1, l2, root] {
            s.apply(&host_ev(
                "h",
                57,
                Some(&s1),
                Known::MsgSent(MsgSent {
                    to: prev.into(),
                    kind: "ESCALATED".into(),
                    reference: a.into(),
                    text: "dup".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            ));
        }
        assert_eq!(s.stalls[a].current_msg_id(), Some(esc2.id.as_str()));

        // Re-up (host restart, same pane/program/state): keeps Escalated and updates session.
        let reup = host_ev(
            "h",
            58,
            None,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                pane: Some("w:1".into()),
                state: AgentState::Idle,
            }),
        );
        let s2 = reup.id.clone();
        s.apply(&reup);
        assert!(matches!(
            s.stalls.get(a),
            Some(Ladder::Escalated { session, to, .. }) if session == &s2 && to == root
        ));

        // Agent works -> resets ladder to floored None (not active).
        s.apply(&host_ev(
            "h",
            60,
            None,
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state: AgentState::Working,
                session: Some(s2.clone()),
            }),
        ));
        assert!(matches!(
            s.stalls.get(a),
            Some(Ladder::None { floor: Some(_), .. })
        ));
        assert!(!s.stalls[a].is_active());

        // New episode in s2: a late push from s1 is refused, and a stale-ts push in s2 is refused.
        s.apply(&host_ev(
            "h",
            65,
            None,
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state: AgentState::Idle,
                session: Some(s2.clone()),
            }),
        ));
        s.apply(&host_ev(
            "h",
            70,
            None,
            Known::AgentStuck(AgentStuck {
                agent: a.into(),
                cause: Some(StuckCause::Waiting),
                detail: "idle".into(),
                until: None,
                session: Some(s2.clone()),
            }),
        ));
        s.apply(&host_ev(
            "h",
            75,
            Some(&s1),
            Known::MsgSent(MsgSent {
                to: l1.into(),
                kind: "STALLED".into(),
                reference: a.into(),
                text: "late".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(matches!(s.stalls.get(a), Some(Ladder::Classified { .. })));
        s.apply(&host_ev(
            "h",
            68,
            Some(&s2),
            Known::MsgSent(MsgSent {
                to: l1.into(),
                kind: "STALLED".into(),
                reference: a.into(),
                text: "stale same-session push".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(matches!(s.stalls.get(a), Some(Ladder::Classified { .. })));

        // agent.stuck clear -> None (floored at 80); a late AgentStuck at 78 cannot resurrect it.
        s.apply(&host_ev(
            "h",
            80,
            None,
            Known::AgentStuck(AgentStuck {
                agent: a.into(),
                cause: None,
                detail: "back".into(),
                until: None,
                session: Some(s2.clone()),
            }),
        ));
        assert!(!s.stalls.get(a).is_some_and(Ladder::is_active));
        s.apply(&host_ev(
            "h",
            78,
            None,
            Known::AgentStuck(AgentStuck {
                agent: a.into(),
                cause: Some(StuckCause::Waiting),
                detail: "late".into(),
                until: None,
                session: Some(s2.clone()),
            }),
        ));
        assert!(
            !s.stalls.get(a).is_some_and(Ladder::is_active),
            "late AgentStuck cannot resurrect a cleared episode"
        );
        // TELL-DIGEST delivery marks a batched STALLED push delivered too.
        s.apply(&host_ev(
            "h",
            85,
            None,
            Known::AgentStuck(AgentStuck {
                agent: a.into(),
                cause: Some(StuckCause::Waiting),
                detail: "idle again".into(),
                until: None,
                session: Some(s2.clone()),
            }),
        ));
        let push_dig = host_ev(
            "h",
            90,
            Some(&s2),
            Known::MsgSent(MsgSent {
                to: root.into(),
                kind: "STALLED".into(),
                reference: a.into(),
                text: "idle".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        s.apply(&push_dig);
        let digest = host_ev(
            "h",
            91,
            None,
            Known::MsgSent(MsgSent {
                to: root.into(),
                kind: TELL_DIGEST.into(),
                reference: "digest".into(),
                text: "batched".into(),
                closes: vec![push_dig.id.clone()],
                group: None,
                answer_by: None,
            }),
        );
        s.apply(&digest);
        s.apply(&host_ev(
            "h",
            92,
            Some(&digest.id),
            Known::MsgDelivered(MsgDelivered {
                to: root.into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: false,
            }),
        ));
        assert_eq!(s.stalls[a].current_delivery(), Some((root, at(92))));
        // Down drops the ladder row completely.
        s.apply(&host_ev(
            "h",
            95,
            None,
            Known::AgentDown(AgentDown {
                agent: a.into(),
                reason: Some("closed".into()),
                session: Some(s2),
            }),
        ));
        assert!(!s.stalls.contains_key(a));
    }

    #[test]
    fn stall_ladder_does_not_collide_across_hosts_with_same_short_name() {
        use crate::stall::Ladder;

        let t0: DateTime<Utc> = "2026-12-01T10:00:00Z".parse().unwrap();
        let at = |m: i64| t0 + chrono::Duration::minutes(m);
        let host_ev = |host: &str, m: i64, re: Option<&str>, body: Known| {
            let mut env = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: format!("host:{host}"),
                },
                "p",
                body,
            );
            if let Some(r) = re {
                env = env.re(r);
            }
            let mut e = env.into_event();
            e.ts = at(m);
            e
        };
        let a1 = "agent:h1/s/a";
        let a2 = "agent:h2/s/a";
        let lead = "agent:h1/s/lead";

        let mut s = State::default();
        let up1 = host_ev(
            "h1",
            0,
            None,
            Known::AgentUp(AgentUp {
                agent: a1.into(),
                host: "h1".into(),
                kind: Some("claude".into()),
                pane: Some("w:1".into()),
                state: AgentState::Idle,
            }),
        );
        let up2 = host_ev(
            "h2",
            0,
            None,
            Known::AgentUp(AgentUp {
                agent: a2.into(),
                host: "h2".into(),
                kind: Some("claude".into()),
                pane: Some("w:1".into()),
                state: AgentState::Idle,
            }),
        );
        s.apply(&up1);
        s.apply(&up2);
        for (h, a, ses) in [("h1", a1, &up1.id), ("h2", a2, &up2.id)] {
            s.apply(&host_ev(
                h,
                10,
                None,
                Known::AgentStuck(AgentStuck {
                    agent: a.into(),
                    cause: Some(StuckCause::Waiting),
                    detail: "idle".into(),
                    until: None,
                    session: Some(ses.clone()),
                }),
            ));
        }

        // h1 pushes STALLED for its `a` -> only h1's agent moves to Pushed; h2's stays Classified.
        s.apply(&host_ev(
            "h1",
            20,
            Some(&up1.id),
            Known::MsgSent(MsgSent {
                to: lead.into(),
                kind: "STALLED".into(),
                reference: a1.into(),
                text: "idle".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(matches!(s.stalls.get(a1), Some(Ladder::Pushed { .. })));
        assert!(matches!(s.stalls.get(a2), Some(Ladder::Classified { .. })));

        // Even a legacy short-name push from h1 never touches h2's agent.
        s.apply(&host_ev(
            "h1",
            21,
            None,
            Known::MsgSent(MsgSent {
                to: lead.into(),
                kind: "STALLED".into(),
                reference: "a".into(),
                text: "legacy".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(matches!(s.stalls.get(a2), Some(Ladder::Classified { .. })));
    }

    #[test]
    fn stall_ladder_survives_hung_heartbeat_and_deaf_flip() {
        use crate::stall::Ladder;

        let t0: DateTime<Utc> = "2026-12-01T10:00:00Z".parse().unwrap();
        let at = |m: i64| t0 + chrono::Duration::minutes(m);
        let host_ev = |m: i64, re: Option<&str>, body: Known| {
            let mut env = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                body,
            );
            if let Some(r) = re {
                env = env.re(r);
            }
            let mut e = env.into_event();
            e.ts = at(m);
            e
        };
        let a = "agent:h/s/a";
        let lead = "agent:h/s/lead";

        let mut s = State::default();
        let up = host_ev(
            0,
            None,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: Some("codex".into()),
                pane: Some("w:1".into()),
                state: AgentState::Working,
            }),
        );
        let ses = up.id.clone();
        s.apply(&up);

        // HUNG while Working: agent.seen Working heartbeat must NOT reset Pushed.
        s.apply(&host_ev(
            30,
            None,
            Known::AgentStuck(AgentStuck {
                agent: a.into(),
                cause: Some(StuckCause::Unknown),
                detail: "hung".into(),
                until: None,
                session: Some(ses.clone()),
            }),
        ));
        s.apply(&host_ev(
            31,
            Some(&ses),
            Known::MsgSent(MsgSent {
                to: lead.into(),
                kind: "HUNG".into(),
                reference: a.into(),
                text: "hung".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        s.apply(&host_ev(
            32,
            None,
            Known::AgentSeen(AgentSeen {
                agent: a.into(),
                session: ses.clone(),
                state: AgentState::Working,
            }),
        ));
        assert!(
            matches!(s.stalls.get(a), Some(Ladder::Pushed { .. })),
            "Working heartbeat keeps HUNG ladder intact"
        );

        // Leaving Working (turning Done) resets the HUNG ladder to inactive None.
        s.apply(&host_ev(
            35,
            None,
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state: AgentState::Done,
                session: Some(ses.clone()),
            }),
        ));
        assert!(!s.stalls.get(a).is_some_and(Ladder::is_active));

        // Deaf codex flip (#348): unread tell rung >= 2 times survives Done -> Working -> Done.
        let mut ask = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: lead.into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: a.into(),
                kind: "ASK".into(),
                reference: "1".into(),
                text: "status?".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        )
        .into_event();
        ask.ts = at(40);
        s.apply(&ask);
        for (m, n) in [(41, 1), (45, 2)] {
            s.apply(&host_ev(
                m,
                Some(&ask.id),
                Known::MsgDelivered(MsgDelivered {
                    to: a.into(),
                    observed: AgentState::Working,
                    rung: None,
                    attempts: Some(n),
                    ack: true,
                    session: Some(ses.clone()),
                    taken: false,
                }),
            ));
        }
        s.apply(&host_ev(
            55,
            None,
            Known::AgentStuck(AgentStuck {
                agent: a.into(),
                cause: Some(StuckCause::Waiting),
                detail: "deaf".into(),
                until: None,
                session: Some(ses.clone()),
            }),
        ));
        s.apply(&host_ev(
            56,
            Some(&ses),
            Known::MsgSent(MsgSent {
                to: lead.into(),
                kind: "STALLED".into(),
                reference: a.into(),
                text: "deaf".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        // Ring flips codex Done -> Working -> Done.
        s.apply(&host_ev(
            57,
            None,
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state: AgentState::Working,
                session: Some(ses.clone()),
            }),
        ));
        assert!(
            matches!(s.stalls.get(a), Some(Ladder::Pushed { .. })),
            "deaf Working blip preserves Pushed"
        );
        s.apply(&host_ev(
            58,
            None,
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state: AgentState::Done,
                session: Some(ses.clone()),
            }),
        ));
        assert!(
            matches!(s.stalls.get(a), Some(Ladder::Pushed { .. })),
            "deaf Working->Done preserves Pushed"
        );

        // Agent finally reads the tell and works -> ladder resets.
        let mut read = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: a.into(),
            },
            "p",
            Known::MsgRead(MsgRead {}),
        )
        .re(&ask.id)
        .into_event();
        read.ts = at(59);
        s.apply(&read);
        s.apply(&host_ev(
            60,
            None,
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state: AgentState::Working,
                session: Some(ses),
            }),
        ));
        assert!(!s.stalls.get(a).is_some_and(Ladder::is_active));
    }

    #[test]
    fn never_started_folds_notices_and_started_and_refuses_late_events() {
        use crate::stall::NeverStarted;

        let t0: DateTime<Utc> = "2026-12-01T10:00:00Z".parse().unwrap();
        let at = |m: i64| t0 + chrono::Duration::minutes(m);
        let host_ev = |m: i64, re: Option<&str>, body: Known| {
            let mut env = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                body,
            );
            if let Some(r) = re {
                env = env.re(r);
            }
            let mut e = env.into_event();
            e.ts = at(m);
            e
        };
        let a = "agent:h/s/a";
        let req = "agent:h/s/req";
        let lead = "agent:h/s/lead";

        let mut s = State::default();
        let up1 = host_ev(
            0,
            None,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: Some("w:1".into()),
                state: AgentState::Idle,
            }),
        );
        let s1 = up1.id.clone();
        s.apply(&up1);
        assert!(matches!(
            s.never_started.get(a),
            Some(NeverStarted::Waiting { session }) if session == &s1
        ));

        // A spawn-reject SPAWN-FAILED (short name, error text) must NOT mark an up agent told.
        s.apply(&host_ev(
            1,
            None,
            Known::MsgSent(MsgSent {
                to: req.into(),
                kind: "SPAWN-FAILED".into(),
                reference: "a".into(),
                text: "agent already up".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(matches!(
            s.never_started.get(a),
            Some(NeverStarted::Waiting { .. })
        ));

        // QUOTA -> QuotaTold; duplicate refused (first msg_id stands).
        let q1 = host_ev(
            5,
            Some(&s1),
            Known::MsgSent(MsgSent {
                to: lead.into(),
                kind: "QUOTA".into(),
                reference: a.into(),
                text: "a is out of quota".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        s.apply(&q1);
        let q2 = host_ev(
            6,
            Some(&s1),
            Known::MsgSent(MsgSent {
                to: lead.into(),
                kind: "QUOTA".into(),
                reference: a.into(),
                text: "dup".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        s.apply(&q2);
        assert!(matches!(
            s.never_started.get(a),
            Some(NeverStarted::QuotaTold { notice, .. }) if notice.msg_id == q1.id
        ));

        // SPAWN-FAILED (full id) -> RequesterTold; NEVER_STARTED -> Reported.
        s.apply(&host_ev(
            10,
            Some(&s1),
            Known::MsgSent(MsgSent {
                to: req.into(),
                kind: "SPAWN-FAILED".into(),
                reference: a.into(),
                text: "a never reached working".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(matches!(
            s.never_started.get(a),
            Some(NeverStarted::RequesterTold { .. })
        ));
        s.apply(&host_ev(
            11,
            Some(&s1),
            Known::MsgSent(MsgSent {
                to: lead.into(),
                kind: "NEVER_STARTED".into(),
                reference: a.into(),
                text: "a never reached working".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(matches!(
            s.never_started.get(a),
            Some(NeverStarted::Reported { .. })
        ));

        // Re-up (host restart, same pane/program, Idle): preserves Reported with new session.
        let reup = host_ev(
            12,
            None,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: Some("w:1".into()),
                state: AgentState::Idle,
            }),
        );
        let s2 = reup.id.clone();
        s.apply(&reup);
        assert!(matches!(
            s.never_started.get(a),
            Some(NeverStarted::Reported { session, .. }) if session == &s2
        ));

        // Reaching Working moves to terminal Started; notices after Started are refused.
        s.apply(&host_ev(
            15,
            None,
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state: AgentState::Working,
                session: Some(s2.clone()),
            }),
        ));
        assert!(matches!(
            s.never_started.get(a),
            Some(NeverStarted::Started { session }) if session == &s2
        ));
        s.apply(&host_ev(
            16,
            Some(&s2),
            Known::MsgSent(MsgSent {
                to: lead.into(),
                kind: "NEVER_STARTED".into(),
                reference: a.into(),
                text: "late".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(matches!(
            s.never_started.get(a),
            Some(NeverStarted::Started { .. })
        ));

        // Down drops the row; new incarnation starts Waiting and refuses notices of old session s1.
        s.apply(&host_ev(
            20,
            None,
            Known::AgentDown(AgentDown {
                agent: a.into(),
                reason: Some("closed".into()),
                session: Some(s2),
            }),
        ));
        assert!(!s.never_started.contains_key(a));
        let up3 = host_ev(
            25,
            None,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: Some("w:2".into()),
                state: AgentState::Idle,
            }),
        );
        let s3 = up3.id.clone();
        s.apply(&up3);
        s.apply(&host_ev(
            26,
            Some(&s1),
            Known::MsgSent(MsgSent {
                to: req.into(),
                kind: "SPAWN-FAILED".into(),
                reference: a.into(),
                text: "late".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(matches!(
            s.never_started.get(a),
            Some(NeverStarted::Waiting { session }) if session == &s3
        ));
        // Replacing pane without an intervening agent.down still starts fresh Waiting.
        let up4 = host_ev(
            30,
            None,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: Some("w:3".into()),
                state: AgentState::Idle,
            }),
        );
        let s4 = up4.id.clone();
        s.apply(&up4);
        assert!(matches!(
            s.never_started.get(a),
            Some(NeverStarted::Waiting { session }) if session == &s4
        ));
        // Pre-upgrade `/state` snapshot (agent up, `never_started` empty) receiving `Working`
        // persists `NeverStarted::Started`.
        s.never_started.clear();
        s.apply(&host_ev(
            35,
            None,
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state: AgentState::Working,
                session: Some(s4.clone()),
            }),
        ));
        assert!(matches!(
            s.never_started.get(a),
            Some(NeverStarted::Started { session }) if session == &s4
        ));
    }

    #[test]
    fn agy_spawn_quota_requires_login_and_gemini_headroom() {
        let now = Utc::now();
        let far = now + chrono::Duration::hours(2);
        let near = now + chrono::Duration::minutes(10);
        let q = |five_left: f64, five_reset, week_left: f64, read_at| crate::state::Quota {
            windows: vec![
                QuotaWindow {
                    name: "gemini 5h".into(),
                    used_pct: 100.0 - five_left,
                    resets_at: Some(five_reset),
                },
                QuotaWindow {
                    name: "gemini week".into(),
                    used_pct: 100.0 - week_left,
                    resets_at: Some(far),
                },
            ],
            plan: None,
            exhausted: false,
            read_at,
            ts: now,
            exhausted_since: None,
        };
        let mut s = State::default();
        assert_eq!(
            quota_block_reason(&s, "h", "agy", now).as_deref(),
            Some("no agy quota/login report on this host")
        );
        s.quotas.insert(
            "h:agy".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: now,
                ts: now,
                exhausted_since: Some(now),
            },
        );
        assert_eq!(
            quota_block_reason(&s, "h", "agy", now).as_deref(),
            Some("agy is not logged in")
        );
        s.quotas.insert("h:agy".into(), q(60.0, far, 30.0, now));
        assert_eq!(quota_block_reason(&s, "h", "agy", now), None);
        s.quotas.insert(
            "h:agy".into(),
            q(60.0, far, 30.0, now - chrono::Duration::minutes(11)),
        );
        assert_eq!(
            quota_block_reason(&s, "h", "agy", now).as_deref(),
            Some("agy quota report is stale")
        );
        s.quotas.insert("h:agy".into(), q(49.0, far, 30.0, now));
        assert!(
            quota_block_reason(&s, "h", "agy", now)
                .unwrap()
                .contains("5-hour quota has 49% left")
        );
        // Near the reset the same headroom is enough: waiting beats moving the work.
        s.quotas.insert("h:agy".into(), q(49.0, near, 30.0, now));
        assert_eq!(quota_block_reason(&s, "h", "agy", now), None);
        s.quotas.insert("h:agy".into(), q(80.0, far, 14.0, now));
        assert!(
            quota_block_reason(&s, "h", "agy", now)
                .unwrap()
                .contains("weekly quota has 14% left")
        );
        // A Claude/GPT bucket at zero does not gate a Gemini agy spawn.
        let mut mixed = q(80.0, far, 30.0, now);
        mixed.windows.push(QuotaWindow {
            name: "claude/gpt 5h".into(),
            used_pct: 100.0,
            resets_at: Some(far),
        });
        mixed.exhausted = true;
        s.quotas.insert("h:agy".into(), mixed);
        assert_eq!(quota_block_reason(&s, "h", "agy", now), None);
    }

    /// #2876: every Gemini window an agy report has gets the floor of its length, and one it
    /// lacks is not asked for. All rows run before any fails the test.
    #[test]
    fn agy_goes_by_the_windows_its_report_has() {
        let now = Utc::now();
        let far = now + chrono::Duration::hours(2);
        let near = now + chrono::Duration::minutes(10);
        let w = |name: &str, left: f64, reset| QuotaWindow {
            name: name.into(),
            used_pct: 100.0 - left,
            resets_at: Some(reset),
        };
        let five = |left| w("gemini 5h", left, far);
        let week = |left| w("gemini week", left, far);
        let other = |left| w("claude/gpt 5h", left, far);
        let new = || w("gemini 3h", 100.0, far);
        let gate = |windows: Vec<QuotaWindow>, age: i64, exhausted: bool| {
            let read_at = now - chrono::Duration::minutes(age);
            let mut s = State::default();
            s.quotas.insert(
                "h:agy".into(),
                crate::state::Quota {
                    windows,
                    plan: None,
                    exhausted,
                    read_at,
                    ts: read_at,
                    exhausted_since: None,
                },
            );
            quota_block_reason(&s, "h", "agy", now)
        };
        let of = |windows| gate(windows, 0, false);
        let five_low = "agy Gemini 5-hour quota has 49% left and resets too far out";
        let week_low = "agy Gemini weekly quota has 14% left";
        let none = "agy quota report has no gemini bucket";
        let unknown = "agy quota report has an unknown bucket: gemini 3h";
        let rows = [
            ("both", of(vec![five(50.0), week(15.0)]), None),
            (
                "both, 5h under",
                of(vec![five(49.0), week(15.0)]),
                Some(five_low),
            ),
            (
                "both, week under",
                of(vec![five(50.0), week(14.0)]),
                Some(week_low),
            ),
            ("5h only, over", of(vec![five(50.0)]), None),
            ("5h only, under", of(vec![five(49.0)]), Some(five_low)),
            (
                "5h only, under, reset near",
                of(vec![w("gemini 5h", 49.0, near)]),
                None,
            ),
            ("week only, over", of(vec![week(15.0)]), None),
            ("week only, under", of(vec![week(14.0)]), Some(week_low)),
            ("no window", of(vec![]), Some(none)),
            ("claude/gpt only", of(vec![other(100.0)]), Some(none)),
            (
                "claude/gpt spent beside gemini",
                of(vec![week(15.0), other(0.0)]),
                None,
            ),
            ("unknown alone", of(vec![new()]), Some(unknown)),
            (
                "unknown beside 5h",
                of(vec![five(100.0), new()]),
                Some(unknown),
            ),
            (
                "unknown beside week",
                of(vec![week(100.0), new()]),
                Some(unknown),
            ),
            (
                "unknown beside both",
                of(vec![five(100.0), week(100.0), new()]),
                Some(unknown),
            ),
            (
                "stale",
                gate(vec![five(100.0), week(100.0)], 11, false),
                Some("agy quota report is stale"),
            ),
            (
                "signed out",
                gate(vec![], 0, true),
                Some("agy is not logged in"),
            ),
        ];
        let wrong: Vec<String> = rows
            .iter()
            .filter(|(_, got, want)| got.as_deref() != *want)
            .map(|(row, got, want)| format!("{row}: got {got:?}, want {want:?}"))
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn a_devin_rate_limit_blocks_devin_on_its_host_until_its_reset() {
        let now = Utc::now();
        let mut s = State::default();
        let agent = |host: &str| crate::state::Agent {
            bg_job: false,
            life: String::new(),
            host: host.into(),
            kind: Some("devin".into()),
            pane: None,
            state: AgentState::Blocked,
            since: now,
            worked: None,
            finished: None,
            session: String::new(),
            usage: None,
        };
        s.agents.insert("agent:h/s/dv-1".into(), agent("h"));
        s.agents.insert("agent:g/s/dv-2".into(), agent("g"));
        s.episodes.insert(
            "agent:h/s/dv-1".into(),
            crate::state::signalled(
                "rate_limit",
                Some("rate limit resets in 30 minutes (at 15:01 UTC)"),
                "devin",
                now,
            )
            .unwrap(),
        );
        // The free-model limit is the host's login: every devin there waits for its reset.
        let reason = quota_block_reason(&s, "h", "devin", now).unwrap();
        assert!(reason.contains("devin rate limited"), "{reason}");
        assert_eq!(quota_block_reason(&s, "g", "devin", now), None);
        assert_eq!(quota_block_reason(&s, "h", "codex", now), None);
        let after = now + chrono::Duration::minutes(31);
        assert_eq!(quota_block_reason(&s, "h", "devin", after), None);
        // Claude's 429 at a turn's end is that turn's, not the login's: claude spawns go on.
        let mut claude = agent("h");
        claude.kind = Some("claude".into());
        s.agents.insert("agent:h/s/c-1".into(), claude);
        let mut sig = s.episodes["agent:h/s/dv-1"].clone();
        let p = sig.program.as_mut().unwrap();
        p.name = "claude".into();
        p.detail = String::new();
        s.episodes.insert("agent:h/s/c-1".into(), sig);
        assert_eq!(quota_block_reason(&s, "h", "claude", now), None);
    }

    /// #1881: the breaker is folded from the notices the log already has.
    #[test]
    fn three_never_starts_in_a_row_hold_a_profile_and_one_start_of_work_frees_it() {
        use crate::event::{Actor, ActorKind, AgentUp, Envelope, Known, MsgSent, SpawnRequested};
        use crate::stall::Breaker;
        let t0: DateTime<Utc> = "2026-11-22T10:00:00Z".parse().unwrap();
        let at = |min: i64| t0 + chrono::Duration::minutes(min);
        let ev = |min: i64, body: Known| {
            let actor = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let mut e = Envelope::new(actor, "p", body).into_event();
            e.ts = at(min);
            e
        };
        let agent = |n: u8| format!("agent:h/s/a{n}");
        let spawn = |s: &mut State, n: u8, min: i64| {
            let request = SpawnRequested {
                name: format!("a{n}"),
                agent: agent(n),
                ..crate::spawn::tests::req(None)
            };
            s.apply(&ev(min, Known::SpawnRequested(Box::new(request))));
        };
        let up = |s: &mut State, n: u8, min: i64, state: AgentState| {
            let body = Known::AgentUp(AgentUp {
                agent: agent(n),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: Some(format!("w:{n}")),
                state,
            });
            s.apply(&ev(min, body));
        };
        let told = |s: &mut State, n: u8, min: i64, kind: &str, text: &str| {
            let body = Known::MsgSent(MsgSent {
                to: "agent:h/s/me".into(),
                kind: kind.into(),
                reference: agent(n),
                text: text.into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            s.apply(&ev(min, body));
        };
        // One agent asked for, up, and reported to both as never started.
        let dead = |s: &mut State, n: u8, min: i64, text: &str| {
            spawn(s, n, min);
            up(s, n, min + 1, AgentState::Idle);
            told(s, n, min + 6, "SPAWN-FAILED", text);
            told(s, n, min + 6, "NEVER_STARTED", text);
        };
        let never = "a never reached working within 5m";
        let key = "h:devin";
        let held = |s: &State, min: i64| s.profile_held("h", "devin", at(min)).is_some();

        let mut s = State::default();
        dead(&mut s, 1, 0, never);
        dead(&mut s, 2, 10, never);
        // Both notices of one agent count once.
        assert!(matches!(
            s.breakers.get(key),
            Some(Breaker::Closed { fails: 2, .. })
        ));
        dead(&mut s, 3, 20, "a3 is out of quota until 12:00");
        assert!(matches!(
            s.breakers.get(key),
            Some(Breaker::Closed { fails: 2, .. })
        ));

        // A start of work between them begins the count again.
        spawn(&mut s, 4, 30);
        up(&mut s, 4, 31, AgentState::Working);
        dead(&mut s, 5, 40, never);
        dead(&mut s, 6, 50, never);
        assert!(!held(&s, 57));
        dead(&mut s, 7, 60, never);
        assert!(held(&s, 67));
        assert!(!held(&s, 96), "30 min later one may try");

        // The probe never starts: held again, the same outage.
        dead(&mut s, 8, 100, never);
        assert!(held(&s, 110));
        assert_eq!(s.breakers[key].opened(), Some(at(66)));
        // A late notice about an agent of before changes nothing.
        let before = s.breakers[key].clone();
        told(&mut s, 3, 111, "NEVER_STARTED", never);
        assert_eq!(s.breakers[key], before);

        // Any of them reaching work frees the profile.
        up(&mut s, 1, 120, AgentState::Working);
        assert!(!held(&s, 121));
    }
}
