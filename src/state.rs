//! `state = fold(events)`. Pure: no I/O, no clock.

pub(crate) use crate::agent_id::agent_host;
use crate::idle_state::{Episode, RingEvent, WakeEvent};
use crate::short_cmd::ShortCmd;
use crate::tell::{Mail, MailEvent, MailState};
use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::program::Compaction;
use crate::proof::{self, ProofWrite};
pub use crate::proof::{Kept, Orphan, ProcProof, Service};

use crate::event::{
    ActorKind, AgentQuota, AgentState, Body, COORDINATOR, Event, HangNotice, Known, Level,
    MergeRequested, MergeResult, MergeWait, MsgSent, ProcessHog, ProcessHung, QuotaWindow,
    ResourceHold, ResourceLimit, SpawnRequested, SpawnResult, StuckCause, SweepResult,
    TYPE_VERSION, TaskState, TreesRequested, TreesResult, Unqueued, UpdateResult, WorktreeProcs,
    WorktreeState,
};
use crate::presence::{Agents, Move, Went};
pub use crate::retire_state::Retire;
pub use gates::{GateRun, Green, RedAgain};
pub(crate) use gates::{red_task, red_title};
#[cfg(test)]
pub use given::MAX_REPORT;
pub(crate) use given::{ANSWER_SHOWN, PASSES, SETUP_TEST_CHAT};
pub use given::{ANSWERS, BOARD_TASK, CHAT_REF, GivenPhase, GivenWork, Outcome};
pub use given::{chat_task_head, chat_task_text};
pub use giveups::{CardYes, Giveup};
pub(crate) use goals::*;
pub use jobs::Job;
#[cfg(test)]
pub(crate) use leads::CLAIM_LAPSE;
pub use leads::{DAY_CAP, LeadPhase, LeadSlot, START_CAP, START_GRACE};
pub use load::area;
// For the time lost waiting (#2045).
#[cfg(test)]
pub use load::TreeAreas;
pub use load::{ANSWERS_KEPT, CARD, LeadLoad, Wait};
#[allow(unused_imports)]
pub(crate) use load::{SETTLE_KINDS, WAIT_KINDS};
pub use restarts::Restart;
pub(crate) use retire_hand::{YES, retire_question};

mod asks;
mod batches;
mod cards;
mod chase;
mod ci;
mod closing;
pub(crate) mod decisions;
pub use ci::CI_TELL;
mod agreed;
mod episodes;
mod first_steps;
mod gates;
mod given;
mod giveups;
mod goals;
mod jobs;
mod leads;
mod load;
mod mail;
mod merge_card;
mod org;
mod owed;
mod peers;
pub(crate) mod pr;
mod prompts;
mod proofs;
mod proposals;
#[cfg(test)]
mod reads_back_tests;
pub(crate) mod repeats;
mod restarts;
mod retire;
mod retire_hand;
mod spawns;
mod succession;
mod sweeps;
pub(crate) use sweeps::HadTrees;
pub use sweeps::KeptItem;
pub use untaken::{Asked as AskedHost, MERGE_WAIT, Untaken};
mod tasks;
mod tokens;
pub(crate) mod tools;
mod untaken;
mod windows;
pub(crate) use asks::*;
pub(crate) use chase::*;
pub(crate) use episodes::*;
pub(crate) use mail::*;
pub(crate) use merge_card::*;
pub(crate) use org::*;
pub(crate) use owed::*;
pub(crate) use peers::*;
pub(crate) use pr::*;
#[cfg(test)]
pub(crate) use prompts::tests as prompts_tests;
pub(crate) use prompts::*;
pub(crate) use proofs::*;
pub(crate) use proposals::*;
pub(crate) use retire::*;
pub(crate) use spawns::*;
#[cfg(test)]
pub(crate) use succession::tests as succession_tests;
pub(crate) use succession::*;
pub(crate) use tasks::*;
#[cfg(test)]
pub use tokens::TokenEntry;
#[cfg(test)]
pub use tokens::{Above, Billing, OffList};
pub use tokens::{TOKEN_DAYS, TokenCount};
#[cfg(test)]
pub(crate) use windows::Changed;
pub use windows::Windows;

/// The hub runs another program than the host of its own machine (#2507).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HubRuns {
    /// The host that has the hub's node name.
    pub host: String,
    pub commit: String,
    pub host_commit: String,
    /// The hub's clone shows `host_commit` built on `commit`; else only that they differ.
    pub older: bool,
    pub since: DateTime<Utc>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct State {
    /// Id of the last event folded in.
    pub last: Option<String>,
    /// Put beside the state by the hub that answers it; no event carries it, no fold reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<HubRuns>,
    /// The merges asked of a host that says nothing of them (#1388), by request id. Put beside
    /// the state by the hub that answers it, as `hub` is.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub untaken: BTreeMap<String, Untaken>,
    /// The switch over a goal's stages ([`crate::writers::STAGES_ON`]) is off in the build that
    /// folded this state, the hub's where the hub answers it: a goal's stages hold nobody and are
    /// read as none ([`State::course_of`]). The fold reads it too: with it on, a stage's
    /// `goal.wait_added` opens no wait. No event carries it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stages_off: bool,
    pub hosts: BTreeMap<String, Host>,
    /// The repositories, in lower case, whose issues and pull requests are numbered apart
    /// ([`State::numbers_apart`]).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub numbers_apart: BTreeSet<String>,
    #[serde(flatten)]
    #[schemars(with = "crate::presence::Wire")]
    pub agents: Agents,
    /// The cwd an agent's own host first reported for its pane (`agent.usage`), by agent id; fixed
    /// until `agent.down`, so a later `cd` does not move it. The root of an agent nobody spawned.
    #[serde(default)]
    pub first_cwd: BTreeMap<String, String>,
    /// Declared roles by agent id; kept apart from `agents`, so a role survives `agent.down`.
    #[serde(default)]
    pub roles: BTreeMap<String, Role>,
    /// Usage quotas of the agent program accounts by `<host>:<kind>`.
    #[serde(default)]
    pub quotas: BTreeMap<String, Quota>,
    /// Which windows the reports of each `quotas` key have had (#2876).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub windows: BTreeMap<String, Windows>,
    pub tasks: BTreeMap<String, Task>,
    /// Open blockers by the id of their `blocker.raised`.
    pub blockers: BTreeMap<String, Blocker>,
    /// Asks by the id of their `ask.raised`: open, answered (kept for 24 h after the ack) or
    /// withdrawn (24 h), as one `AskState`.
    #[serde(flatten, with = "ask_wire")]
    #[schemars(with = "AskWire")]
    pub asks: BTreeMap<String, AskState>,
    /// Undelivered doorbells by the id of their `msg.sent`.
    /// Required: an older hub's `/state` must fail to parse, not read as an empty inbox.
    pub mail: BTreeMap<String, Mail>,
    /// Tells to and from agents of another hub, by the id of their `msg.sent` (#2570).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub peer_tells: BTreeMap<String, PeerTell>,
    /// The questions between agents here, by the id of their `msg.sent` (#2967).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub owed: BTreeMap<String, Owed>,
    /// Which session of the coordinator (`Agent::life`) each card was shown to, by ask id
    /// (#2173): folded from `CARD` tells, which outlive neither their reading nor a rotation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cards: BTreeMap<String, String>,
    /// Spares the reducer a scan of `mail` after every event; no part of the state.
    #[serde(skip)]
    pub(crate) mail_due: MailDue,
    /// Each agent's open `BLOCKED` to its lead, until answered (see `Waiting`).
    #[serde(default)]
    pub waiting: BTreeMap<String, Waiting>,
    /// Each up agent's last `msg.sent`, what `IDLE` quotes and `auto_retire` reads (`MERGED`).
    #[serde(default)]
    pub reports: BTreeMap<String, Report>,
    /// When anyone but a host last told each agent anything: new work after a `MERGED`, so
    /// `auto_retire` waits for a fresh report. Gone when its life ends.
    #[serde(default)]
    pub told: BTreeMap<String, DateTime<Utc>>,
    /// The part of `told` from the agent's own lead chain, or the coordinator where it has no
    /// lead: what answers a question it put to its lead (#2714).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lead_told: BTreeMap<String, DateTime<Utc>>,
    /// The part of `told` that asks for an answer (`TellKind::asks`): what still waits for one
    /// once its lead asks to retire it (#2891).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub asked: BTreeMap<String, DateTime<Utc>>,
    /// When a lead above each up agent, or the coordinator, last gave it work by a tell: a `GO`,
    /// `FIX`, `ASK` or `REVIEW`, read or not (#2797). Gone when its life ends.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lead_work: BTreeMap<String, DateTime<Utc>>,
    /// What each up agent was started with, as its host said it last (#3377). Gone when its life
    /// ends.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, tools::Tools>,
    /// The closing words each up agent's lead told it last (#3004). Gone when its life ends.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub closing: BTreeMap<String, closing::ClosingWords>,
    /// The issues the operator said yes to on a card with `builds`, by `owner/repo#n` (#3172).
    /// Kept while the work goes on, so it outlives the card.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agreed: BTreeMap<String, agreed::Agreed>,
    /// The tasks each up agent held and does not any more, by agent and task: `task.unassigned`
    /// (#2797). One goes when the agent is given the task again, all when its life ends.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub given_back: BTreeMap<String, BTreeMap<String, GivenBack>>,
    /// The first `READY` each up agent sent in this incarnation: what it delivered. One
    /// implementer, one PR: the hub assigns an implementer that delivered no other task (#457).
    /// Gone when its life ends.
    #[serde(default)]
    pub delivered: BTreeMap<String, Delivered>,
    /// What each up agent's idle episode has said to its lead (see `idle_state`).
    #[serde(flatten, with = "crate::idle_state::wire")]
    #[schemars(with = "crate::idle_state::Wire")]
    pub idle: BTreeMap<String, Episode>,
    /// The clock of each agent that met a prompt of its program (#2891).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prompts: BTreeMap<String, Prompted>,
    /// The permission prompts of each agent's life (#2894).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub permission_asks: BTreeMap<String, PermissionAsks>,
    /// Per host, the last start that asked for a sandbox it did not get (#2890).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub no_sandbox: BTreeMap<String, NoSandbox>,
    /// The last prompt each up agent's program said it was given (#2891).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prompt_said: BTreeMap<String, PromptSaid>,
    /// Tells handed back to their sender as `UNREAD` (`escalations`), kept while they are queued.
    #[serde(default)]
    pub escalated: BTreeSet<String>,
    /// The tasks the coordinator was last woken for (`coordinator_work`, #1779).
    #[serde(default)]
    pub woken_for: BTreeSet<String>,
    /// The tasks the last `root-idle` card was raised for (#1779).
    #[serde(default)]
    pub carded_for: BTreeSet<String>,
    /// Whether the coordinator answered its last such `WAKE` (#1852).
    #[serde(default, skip_serializing_if = "crate::idle_state::Wake::is_quiet")]
    pub coordinator_wake: crate::idle_state::Wake,
    /// Agents' tells of the last `broadcast::LOOP_WINDOW`, for the same-text loop guard.
    #[serde(default)]
    pub recent_tells: Vec<RecentTell>,
    /// Reviews refused for an untrusted Claude Code folder, by `<host> <pr slug>#<pr>` (#585).
    #[serde(default)]
    pub review_trust: BTreeMap<String, ReviewTrust>,
    /// Git worktrees by `<host>:<path>`.
    pub worktrees: BTreeMap<String, Worktree>,
    /// Processes running in worktrees (or orphaned beside them) by `<host>:<path>`.
    pub worktree_procs: BTreeMap<String, Procs>,
    /// Trees a retire owns now (`worktree.retiring`, until `worktree.retire_ended`), by
    /// `<host>:<path>` (#505).
    #[serde(default)]
    pub retiring: BTreeMap<String, RetiringTree>,
    /// When each tree was last reported gone (`worktree.gone`), by `<host>:<path>`: a
    /// `worktree.state` observed before it does not bring the tree back (the table's `Gone`
    /// refuses a revival).
    #[serde(default)]
    pub gone_trees: BTreeMap<String, DateTime<Utc>>,
    /// Held or queued-for resources by `<host>:<resource>`.
    #[serde(default)]
    pub resources: BTreeMap<String, Resource>,
    /// Capacity rules by `<host>:<name>`.
    #[serde(default)]
    pub limits: BTreeMap<String, ResourceLimit>,
    /// The latest kills `agent-fleet kill` refused, oldest first; at most `MAX_REFUSED`.
    #[serde(default)]
    pub refused_kills: Vec<RefusedKill>,
    /// The latest herdr writes into another agent's pane `hook bash` refused, oldest first; at
    /// most `MAX_REFUSED`.
    #[serde(default)]
    pub refused_panes: Vec<RefusedPane>,
    /// Each host's latest `watch.reported` per watched thing, by `<host>:<repo>:<name>`.
    #[serde(default)]
    pub watches: BTreeMap<String, Watch>,
    /// The standing leads hosts declare (`lead.declared`, #1265), by repository in lower case:
    /// each one's holder, its last starts and its phase (`leads::LeadPhase`).
    #[serde(default)]
    pub standing_leads: BTreeMap<String, LeadSlot>,
    /// Who was named to lead each project (`lead.project`, #2823), by project.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_leads: BTreeMap<String, String>,
    /// The projects somebody placed (`project.ordered`, #2823), the first first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_order: Vec<Place>,
    /// What was proposed and what came of it (#2823), by the proposal's name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub proposals: BTreeMap<String, WorkProposal>,
    /// What waits on each lead, and where its reports' trees change files (#2009).
    #[serde(default)]
    pub lead_load: LeadLoad,
    /// Spawn requests by their `spawn.requested` id; answered ones are kept for 24 h.
    #[serde(default)]
    pub spawns: BTreeMap<String, Spawn>,
    /// Every `(host, worktree)` a `spawn.requested` was GIVEN: a borrowed tree is never the
    /// fleet's to remove (#903). Spawn records prune after a day; this set does not, so a
    /// borrowed tree never becomes fleet-made once its record is gone. Entries carry the
    /// request's spelling plus, once an `ok` answer lands, the answer's canonical one —
    /// a request written away from its host may name a symlink path.
    #[serde(default)]
    pub given: BTreeSet<(String, String)>,
    /// Answers whose request has not folded yet, by that request's id: replica order is not
    /// causal, so an early answer waits here and the request's fold applies the first valid one.
    #[serde(default)]
    pub early_spawn_results: BTreeMap<String, Vec<EarlySpawnResult>>,
    /// The `spawn.started` of each spawn its host began, by the request id; pruned with it (#503).
    /// The wire copy of `Running` (#573): older peers read it, `read_starts` reads it back.
    #[serde(default)]
    pub spawn_started: BTreeMap<String, SpawnStart>,
    /// Spawns refused for machine pressure and waiting to start, by their `spawn.queued` id;
    /// one that `Left` is kept `SPAWN_KEPT` like an answered spawn.
    #[serde(default)]
    pub queued: BTreeMap<String, crate::queued::Queued>,
    /// Events naming a `spawn.queued` in `re` that folded before it did (replica order is not
    /// causal): they replay, oldest first, when the entry itself folds.
    #[serde(default)]
    pub early_queue_events: BTreeMap<String, Vec<EarlyQueueEvent>>,
    /// Every agent a spawn answered `ok`, kept after the request itself prunes: the compact,
    /// indefinite proof cache attribution uses without retaining briefs and worktree details.
    #[serde(default)]
    pub spawned: BTreeSet<String>,
    /// Retire requests by their `retire.requested` id, kept for 24 h.
    #[serde(default)]
    pub retires: BTreeMap<String, Retire>,
    /// Merge requests by their `merge.requested` id, kept for 24 h.
    #[serde(default)]
    pub merges: BTreeMap<String, Merge>,
    /// Batch merges by the id of their `started`: the open ones and each repository's last
    /// ended ones.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub batches: BTreeMap<String, crate::batch::Batch>,
    /// The canonical lifecycle of each `<owner/repo>#<pr>`, from READY evidence through
    /// independent review, verdict and merge. Terminal `Ended` refuses late events of the
    /// merged or closed attempt.
    #[serde(default)]
    pub prs: BTreeMap<String, crate::pr_lifecycle::PrLifecycle>,
    /// Tree sweeps a retire asked of other hosts, by their `trees.requested` id, kept for 24 h.
    #[serde(default)]
    pub sweeps: BTreeMap<String, Sweep>,
    /// Self-update requests by their `update.requested` id, kept for 24 h.
    #[serde(default)]
    pub updates: BTreeMap<String, Update>,
    /// Disk sweeps `agent-fleet sweep` asked for, by their `sweep.requested` id, kept for 24 h.
    #[serde(default)]
    pub disk_sweeps: BTreeMap<String, DiskSweep>,
    /// The newest items disk sweeps kept (`sweep.kept`), oldest first, capped at `SWEEP_KEPT_CAP`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sweep_kept: Vec<sweeps::KeptItem>,
    /// Tokens spent per day, agent, task and host (`tokens.used`): the newest `TOKEN_DAYS` days.
    #[serde(default, skip_serializing_if = "tokens::Tokens::is_empty")]
    pub tokens: tokens::Tokens,
    /// Agent programs outside the fleet on each host, keyed `<host>:<pid>`.
    #[serde(default)]
    pub unmanaged: BTreeMap<String, Unmanaged>,
    /// Orphan proof and kill permission for process attempts, keyed `<host>:<pid>`. The
    /// record is one explicit state machine: scan proof (killable or report-only), keep or
    /// service claim, or an `Unproved` tombstone that refuses a late event of its attempt.
    #[serde(default)]
    proofs: BTreeMap<String, ProcProof>,
    /// Detached groups `run --detach` started, keyed `<host>:<leader pid>` — the group id.
    #[serde(default)]
    pub detached: BTreeMap<String, Detached>,
    /// Trees an agent claimed with `tree.claim` (#884), keyed `<host>:<path>`. A name for
    /// retire's answer, never a proof a tree may go.
    #[serde(default)]
    pub tree_claims: BTreeMap<String, TreeClaimed>,
    /// The sessions `run --detach` jobs started in, keyed `<host>:<sid>` (#470): kept when the
    /// group's record clears, so a job that left its group and hides its environment is still
    /// its agent's; dropped on that agent's `agent.down`.
    #[serde(default)]
    pub job_sessions: BTreeMap<String, JobSession>,
    /// Processes an agent's `kill` signalled, with their descendants (`proc.killed`, #143), keyed
    /// `<host>:<pid>`: their leftovers are that agent's own. Dropped on its `agent.down`; at most
    /// `MAX_KILLED`, oldest first out.
    #[serde(default)]
    pub killed: BTreeMap<String, KilledProc>,
    /// What came of each task given on the board (#1535), keyed by the `TASK`'s event id; at
    /// most `MAX_GIVEN_WORK`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub given_work: BTreeMap<String, GivenWork>,
    /// Hot process groups no agent or lock owns, keyed `<host>:<pgid>`.
    #[serde(default)]
    pub hogs: BTreeMap<String, Hog>,
    /// Hung processes by `<host>:<pid>` of the topmost one, `since` always set.
    #[serde(default)]
    pub hung: BTreeMap<String, ProcessHung>,
    /// Each stopped agent's episode — the one record `agent.stuck` and `agent.signal` write,
    /// keyed by agent id; `next_episode` is its only transition table. A running agent has
    /// no row. `prompt`/`turn_end`/`resumed` signals and a `working` state end the stop; an
    /// `agent.down` or another incarnation ends the episode.
    #[serde(default)]
    pub episodes: BTreeMap<String, Stop>,
    /// Release gate runs (`gate.started`/`gate.lane`/`gate.finished`, #1167), keyed by the
    /// `gate.started` event id; `GateRun::next` is the only transition table. At most
    /// `MAX_GATES`, oldest first out.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gates: BTreeMap<String, GateRun>,
    /// Work a host detached from itself (#1412), keyed by the `job.started` event id;
    /// `JobPhase::next` is the only transition table. Over `jobs::MAX_JOBS` the oldest finished
    /// one goes; a running one is never dropped.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub jobs: BTreeMap<String, Job>,
    /// `restart.requested` and its answer, keyed by the request's event id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub restarts: BTreeMap<String, Restart>,
    /// The red notices dismissed by hand (`red.dismissed`), by [`ci::dismissed_key`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dismissed: BTreeMap<String, ci::Dismissed>,
    /// `giveup.requested` and its answer, keyed by the request's event id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub giveups: BTreeMap<String, Giveup>,
    /// Each up agent's stall push/escalation ladder (`Classified -> Pushed -> Escalated`),
    /// keyed by full agent id and guarded by its `agent.up` session; absent is `Ladder::None`.
    /// `crate::stall::next_ladder` is its only transition table (#659).
    #[serde(default)]
    pub stalls: BTreeMap<String, crate::stall::Ladder>,
    /// Each up agent's never-started lifecycle (`Waiting -> QuotaTold | RequesterTold | LeadTold
    /// -> Reported`, or terminal `Started`), keyed by full agent id and guarded by its `agent.up`
    /// session. `crate::stall::next_never_started` is its only transition table (#659).
    #[serde(default)]
    pub never_started: BTreeMap<String, crate::stall::NeverStarted>,
    /// Whether each profile's agents start work, keyed `host:profile` (#1881). Absent is closed
    /// with no failure. `crate::stall::next_breaker` is its only transition table.
    #[serde(default)]
    pub breakers: BTreeMap<String, crate::stall::Breaker>,
    /// `episodes` in the shape served before it, so an older `ps`, `tui` or board still reads
    /// this hub. Written by `episode_move` only; nothing here reads them.
    #[serde(default)]
    pub stuck: BTreeMap<String, Stuck>,
    #[serde(default)]
    pub signals: BTreeMap<String, Signal>,
    /// When an agent of each program on each host last ended a turn (`agent.signal` `turn_end`),
    /// by `<host>:<program>`: one host's program runs on one login, so a turn ending after an
    /// agent stopped on its account proves that login works again (#460).
    #[serde(default)]
    pub turns: BTreeMap<String, DateTime<Utc>>,
    /// #457: each up agent's automatic context compactions this incarnation (`agent.signal`
    /// `compacting`): how many, and when the latest began. Gone when its life ends.
    #[serde(default)]
    pub compactions: BTreeMap<String, Compactions>,
    /// #2506: the highest context size each agent's sessions held when one was compacted. Kept
    /// when its life ends: it tells a rotation threshold that is never met.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub compacted_peak: BTreeMap<String, u64>,
    /// #811: when each up agent's context was last reset without a new program (`/clear`,
    /// a manual `/compact`, a new session): what was typed before it is gone. Gone with its down.
    #[serde(default)]
    pub resets: BTreeMap<String, DateTime<Utc>>,
    /// Each agent's coordinator-rotation projection this incarnation. Events of an older
    /// session or attempt are refused by `next_rotation`; a new `agent.up` resets to `Fresh`.
    #[serde(default)]
    pub rotations: BTreeMap<String, Rotation>,
    /// #458: each up agent's latest context size, from `agent.usage` (`context_tokens`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context: BTreeMap<String, ContextSize>,
    /// #458: each agent's size dropped in the last hour (a new incarnation, a `/clear`, a down),
    /// `at` the drop. A usage carrying its program session again is the host re-sending the
    /// predecessor's snapshot (keyed by agent id) and is not taken.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context_dropped: BTreeMap<String, ContextSize>,
    /// #456: each PR's latest `pr.state` observation, keyed `<repo>#<pr>`; an older one is
    /// refused.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pr_states: BTreeMap<String, PrObserved>,
    /// #2012: how long each repository's checks took, keyed `owner/repo`, and whether they are
    /// slow (`ci`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ci: BTreeMap<String, ci::CiHistory>,
    /// Ids a rename replaced (`agent.renamed` rule `rename`, `task.renamed`), old id -> the id
    /// it has now (#711). The hub writes a later event that names an old id that nothing holds
    /// now under the current one, so a queued tell or a late task write still lands.
    #[serde(default)]
    pub renamed: BTreeMap<String, String>,
    /// Agents a handoff replaced, old id -> the agent that runs its work now (#1252). The spawn
    /// records that prove the handoff prune with the old agent; this stays while the successor
    /// is known. An id that is spawned again leaves it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub successors: BTreeMap<String, String>,
    /// The one pane each agent id was ever up in; `null` once it was up in two, or in none herdr
    /// named. Kept for good: it proves whose the records under a name are (#1533).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub up_in: BTreeMap<String, Option<String>>,
    /// Goals by `goal:<slug>` (#2130), ended ones too: a name is used once in the fleet.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub goals: BTreeMap<String, Goal>,
    /// The Start new texts whose goal takes no interview (#3035), the newest 200.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub no_questions: BTreeSet<String>,
    /// The placed goals, the first first: one order for the whole hub (#2576).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goal_order: Vec<Place>,
    /// Events this binary cannot fold (an unknown type, or a known type at a newer `v`): kept in
    /// the log, skipped here.
    pub unknown: u64,
    /// The *First steps* of an empty board (#1899).
    #[serde(default)]
    pub first_steps: first_steps::FirstSteps,
}

/// The earliest end among the ended tells in `State::mail` and how many tells the map held when
/// that was read: until that end is `READ_KEPT` old, none is due to go. `None`: not read yet.
/// `State::move_mail`, the one writer of a tell's state, moves it back.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct MailDue(pub(crate) Option<(DateTime<Utc>, usize)>);

/// Two states with the same tells are equal, whenever each of them last looked.
impl PartialEq for MailDue {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

fn cloned_entries<K, V>(
    map: &BTreeMap<K, V>,
    mut keep: impl FnMut(&K, &V) -> bool,
) -> BTreeMap<K, V>
where
    K: Clone + Ord,
    V: Clone,
{
    map.iter()
        .filter(|(k, v)| keep(k, v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Host {
    pub disk_free: u64,
    pub disk_total: u64,
    pub agents: u32,
    /// Machine load and memory from its last `host.health`; absent before host-load heartbeats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<crate::event::MachineStats>,
    /// When the disk numbers were sampled, and the cached breakdown of what uses them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<crate::event::DiskReport>,
    /// Repositories the host says it serves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// Why no agent can start there: its last report lists the multiplexer as not reached
    /// (#1644). Only where a spawn goes reads it; the host is otherwise up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mux_down: Option<String>,
    /// The coordinator there sits in a chat whose app is not open, as its last report said it
    /// (#2227): a sentence for the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away: Option<String>,
    /// What stands in that host's update, as it says it: nothing proved to take (#2696), or it
    /// builds where it would download (#2374).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_check: Option<String>,
    /// Of those, the ones Claude Code would ask to trust there (#487); absent from an older host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_untrusted: Option<Vec<String>>,
    /// The commit its binary was built from, as its last `host.health` said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The agent programs it knows, as the last `host.health` that listed them said; empty for a
    /// host that does not say.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub programs: Vec<KnownProgram>,
    /// Since when that commit has been behind `origin/main`, as its last `host.health` said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind_since: Option<DateTime<Utc>>,
    /// The release it holds, as its last `host.health` said (#2003).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<crate::event::HeldRelease>,
    /// Its last `host.health` said it follows `agent-fleet rename` (#711).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub renames: bool,
    /// Its last `host.health` said it follows the rule `succeed` (#1356).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub succeeds: bool,
    /// Its last `host.health` said it does what a spawn's `needs` and a restart's `more` ask
    /// (#3377).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gives: bool,
    /// When its last worktree scan began, as its last `host.health` said (#801).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scanned_at: Option<DateTime<Utc>>,
    /// Running heavy jobs, as its last `host.health` said (#1646); a report without it clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_running: Option<u32>,
    /// The heavy queue as its last `host.health` said it (#2598); a report without it clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy: Option<crate::event::HeavyQueue>,
    /// Its last `host.health` said its binary was installed with Homebrew (#1834).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub homebrew: bool,
    /// The repositories that have cleanup scripts of their own, as last looked (#1902).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub with_cleanup: Vec<String>,
    /// The leads there that are due to hand over and are not asked, as its last `host.health`
    /// said (#2791); a report without it clears it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rotate_refused: Vec<RefusedLead>,
    /// The herdr session the host runs agents in: the project of its report. It runs no other
    /// session's requests (#1902).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session: String,
    pub ts: DateTime<Utc>,
    /// When the host process started: that report's time less its `uptime_s`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
}

/// A lead that is not asked to hand over, and why. The state's own type, as `KnownProgram` is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RefusedLead {
    pub agent: String,
    pub why: String,
}

/// One program of a host. The state's own type, not the event's: an older binary loads a newer
/// snapshot, so this one takes fields it does not know.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct KnownProgram {
    pub kind: String,
    /// `built-in`, `shipped` or `local`.
    pub source: String,
}

/// The subject of the `herdr` entry a host lists while it does not reach its multiplexer.
pub const MUX_SUBJECT: &str = "presence";
/// The kind of the `HostStats.recent` entry saying what stands in that host's update.
pub const NO_CHECK: &str = "download";
/// How a host's sentence about that begins.
pub const NO_START: &str = "no agent can start here: ";

/// The kind of the `HostStats.recent` entry that says the coordinator is away, and its words.
pub const AWAY_KIND: &str = "away";
pub const AWAY: &str = "T3 Code is not open: nobody hands out work; open T3 Code";
/// The words where a question in the chat stays open.
pub const AWAY_QUESTION: &str =
    "the coordinator waits for your answer or your yes in its chat in T3 Code";
/// The words while the chat a move started asks before it has taken the role.
pub const AWAY_NEW_CHAT: &str = "the new coordinator waits for your yes in T3 Code: open the \
    chat `coordinator` and approve what it asks";
/// The words where the chat a move started began, and rests with nothing open and no claim: its
/// first request was refused, or its turn or command failed. The move waits for a person until
/// [`crate::seat_move::CLAIM_LIMIT`].
pub const AWAY_NEW_REFUSED: &str = "the coordinator has no place yet: the new chat stopped \
    before it took it. Its first request was refused, or something failed: the chat shows which. \
    To go on in T3 Code, write in that chat: go on. To have it in herdr: \
    `agent-fleet coordinator move --to herdr`";
/// The words where a message stays queued in the chat, or its queue cannot be read.
pub const AWAY_QUEUED: &str = "tells cannot reach the coordinator: a message waits unsent in its \
    chat in T3 Code (send or delete it there), or T3 Code does not show the chat's queue (update \
    T3 Code)";
/// The words where nothing can be sent to the chat.
pub const AWAY_NO_T3: &str = "tells cannot reach the coordinator: the `t3` program is not found \
    on this machine; install T3 Code's command line";
/// The words where its server answers and refuses, or the fleet has no token to ask with. The
/// command is what issues one; no path goes into a report.
pub const AWAY_REFUSED: &str = "T3 Code does not let the fleet read the coordinator's chat: \
     nobody hands out work; on that machine, write a new token from `t3 auth session issue \
     --subject mcp-client --token-only` to the token file coordinator-seat.json names (the host's \
     log says what was refused)";

/// `Host.away` of one report: its entry of that kind.
fn away(d: &crate::event::HostHealth) -> Option<String> {
    let recent = &d.stats.as_ref()?.recent;
    let e = recent.iter().find(|e| e.kind == AWAY_KIND)?;
    Some(e.text.clone())
}

/// `Host.no_check` of one report: its entry of that kind that has not recovered.
fn no_check(d: &crate::event::HostHealth) -> Option<String> {
    let recent = &d.stats.as_ref()?.recent;
    let e = recent
        .iter()
        .find(|e| e.kind == NO_CHECK && e.recovered_at.is_none())?;
    Some(e.text.clone())
}

/// `Host.mux_down` of one report: an entry of that kind and subject that has not recovered. Its
/// words are only shown; a host of another version words them otherwise, and gets a sentence
/// naming `session` instead. No entry, or no stats, says nothing.
fn mux_down(d: &crate::event::HostHealth, session: &str) -> Option<String> {
    // The newest of them: the list keeps one for each text, the latest last.
    let e = d
        .stats
        .as_ref()?
        .recent
        .iter()
        .rev()
        .find(|e| e.kind == "herdr" && e.subject == MUX_SUBJECT && e.recovered_at.is_none())?;
    Some(if e.text.starts_with(NO_START) {
        e.text.clone()
    } else {
        format!(
            "{NO_START}its multiplexer (session `{session}`) cannot be reached. Open it on that machine."
        )
    })
}

impl Host {
    /// Whether the host has said which repositories it serves. One that could not read them, or
    /// has only just started, lists none and leaves `claude_untrusted` out (#489, #1332).
    pub fn repos_known(&self) -> bool {
        !self.repos.is_empty() || self.claude_untrusted.is_some()
    }

    /// The 5-minute load average divided by online cores; absent when the host cannot read it.
    pub fn load5_per_core(&self) -> Option<f64> {
        let m = self.machine.as_ref()?;
        (m.cores > 0).then_some(m.load5 / m.cores as f64)
    }

    /// Why this host is under too much pressure for a new spawn. Empty means the measurements
    /// present in its last heartbeat are under every limit; missing measurements do not
    /// condemn it.
    pub fn pressure(&self, limits: &Limits) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(m) = &self.machine
            && m.cores > 0
            && m.load5 > limits.max_load_per_core * m.cores as f64
        {
            out.push(format!(
                "5-minute load {:.1} on {} cores ({:.1}/core, limit {:.1}/core)",
                m.load5,
                m.cores,
                m.load5 / m.cores as f64,
                limits.max_load_per_core
            ));
        }
        if self.disk_total > 0 && self.disk_free < limits.min_disk_free {
            out.push(format!(
                "disk free {:.1} GB below {:.1} GB",
                self.disk_free as f64 / 1e9,
                limits.min_disk_free as f64 / 1e9
            ));
        }
        if let Some(m) = &self.machine {
            if m.memory_total > 0
                && m.memory_total.saturating_sub(m.memory_used) < limits.min_memory_free
            {
                out.push(format!(
                    "memory available {:.1} GB below {:.1} GB",
                    m.memory_total.saturating_sub(m.memory_used) as f64 / 1e9,
                    limits.min_memory_free as f64 / 1e9
                ));
            }
            if m.swap_used > limits.max_swap_used {
                out.push(format!(
                    "swap used {:.1} GB over {:.1} GB",
                    m.swap_used as f64 / 1e9,
                    limits.max_swap_used as f64 / 1e9
                ));
            }
        }
        out
    }

    /// The largest cached disk-use entries, as `path 1.2 GB`.
    pub fn disk_breakdown(&self, n: usize) -> Vec<String> {
        let Some(d) = &self.disk else {
            return Vec::new();
        };
        let mut entries = d.breakdown.clone();
        entries.sort_by_key(|e| std::cmp::Reverse(e.bytes));
        entries
            .into_iter()
            .take(n)
            .map(|e| format!("{} {:.1} GB", e.path, e.bytes as f64 / 1e9))
            .collect()
    }
}

/// The machine-pressure limits a spawn holds a host to: fleet.toml's copy via
/// `FleetConfig::limits`, the defaults everywhere a board or `doctor` only reports.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// Max 5-minute load average per online core.
    pub max_load_per_core: f64,
    /// Min bytes free on the worktree volume.
    pub min_disk_free: u64,
    /// Min bytes the machine must have available.
    pub min_memory_free: u64,
    /// Max bytes of swap in use: past it the host is swapping, not serving.
    pub max_swap_used: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_load_per_core: crate::fleet_config::DEFAULT_MAX_LOAD_PER_CORE,
            min_disk_free: crate::fleet_config::disk_floor_bytes(
                crate::fleet_config::DEFAULT_MIN_DISK_FREE_GB,
            ),
            min_memory_free: crate::fleet_config::disk_floor_bytes(
                crate::fleet_config::DEFAULT_MIN_MEMORY_FREE_GB,
            ),
            max_swap_used: u64::MAX,
        }
    }
}

/// What one host's answer to an update request means in the fold. `Asked` is the input state:
/// an all-host request cannot enumerate its future hosts, so a missing map entry means `Asked`;
/// it is never written down as an answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum HostUpdate {
    Asked,
    /// The binary already runs `commit`, no restart needed; a skipped pull counts: it stays on
    /// the commit it ran.
    Current {
        commit: Option<String>,
    },
    /// Built and installed; the host restarts onto `commit`.
    Updated {
        commit: Option<String>,
    },
    Failed {
        commit: Option<String>,
        error: Option<String>,
    },
}

impl HostUpdate {
    /// The one transition table: `Asked` accepts the first result; every terminal state refuses
    /// a second or late one. The caller owns the actor and target-host checks.
    fn next(&self, r: &UpdateResult) -> Option<Self> {
        match self {
            Self::Asked => Some(match &r.outcome {
                crate::event::UpdateOutcome::Current { commit } => Self::Current {
                    commit: Some(commit.clone()),
                },
                crate::event::UpdateOutcome::Skipped { running, .. } => Self::Current {
                    commit: Some(running.clone()),
                },
                crate::event::UpdateOutcome::Replaced { commit } => Self::Updated {
                    commit: Some(commit.clone()).filter(|c| !c.is_empty()),
                },
                crate::event::UpdateOutcome::Failed { running, error } => Self::Failed {
                    commit: running.clone(),
                    error: Some(error.clone()).filter(|e| !e.is_empty()),
                },
            }),
            _ => None,
        }
    }

    pub fn commit(&self) -> Option<&str> {
        match self {
            Self::Current { commit } | Self::Updated { commit } => commit.as_deref(),
            Self::Asked | Self::Failed { .. } => None,
        }
    }

    pub fn failed_on(&self) -> Option<&str> {
        match self {
            Self::Failed { commit, .. } => commit.as_deref(),
            _ => None,
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Failed { error, .. } => error.as_deref(),
            _ => None,
        }
    }

    pub fn ok(&self) -> bool {
        matches!(self, Self::Current { .. } | Self::Updated { .. })
    }
}

/// `Update.results` in `/state`, kept in the shape old binaries read (they refuse an unknown key),
/// so a hub and hosts on different builds still read each other's state.
mod results_wire {
    use std::collections::BTreeMap;

    use schemars::JsonSchema;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::HostUpdate;

    #[derive(Serialize, Deserialize, JsonSchema)]
    pub(super) struct Answer {
        host: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    }

    pub(super) fn serialize<S: Serializer>(
        results: &BTreeMap<String, HostUpdate>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_map(results.iter().map(|(host, r)| {
            let answer = Answer {
                host: host.clone(),
                ok: r.ok(),
                commit: r.commit().or(r.failed_on()).map(String::from),
                error: r.error().map(String::from),
            };
            (host, answer)
        }))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<String, HostUpdate>, D::Error> {
        Ok(BTreeMap::<String, Answer>::deserialize(d)?
            .into_iter()
            .map(|(host, a)| {
                let r = if a.ok {
                    HostUpdate::Updated { commit: a.commit }
                } else {
                    HostUpdate::Failed {
                        commit: a.commit,
                        error: a.error,
                    }
                };
                (host, r)
            })
            .collect())
    }
}

/// An `update.requested` and each host's `update.result`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Update {
    /// Who asked (the request's actor id).
    pub by: String,
    /// The request's `ts`; the update is pruned `UPDATE_KEPT` after it, unless a host still runs
    /// the commit its failed answer reports.
    pub since: DateTime<Utc>,
    /// The one host it asks, or every host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The `origin/main` commit the request named, when it named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Each host's answer, by host name. A missing entry is `HostUpdate::Asked`.
    #[serde(with = "results_wire")]
    #[schemars(with = "BTreeMap<String, results_wire::Answer>")]
    pub results: BTreeMap<String, HostUpdate>,
}

/// A `sweep.requested`, with each host's answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DiskSweep {
    /// Who asked (the request's actor id).
    pub by: String,
    /// The request's `ts`; pruned `UPDATE_KEPT` after it.
    pub since: DateTime<Utc>,
    /// The one host it asks, or every host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Each host's answer, by host name.
    pub results: BTreeMap<String, SweepResult>,
}

pub const UPDATE_KEPT: chrono::Duration = chrono::Duration::hours(24);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Agent {
    pub host: String,
    pub kind: Option<String>,
    pub pane: Option<String>,
    pub state: AgentState,
    pub since: DateTime<Utc>,
    /// When it was last seen `working`; a stall is an idle stretch after this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worked: Option<DateTime<Utc>>,
    /// When its state last became `done`; cleared on the next `working`. An agent that
    /// finished its turn and sits idle is parked awaiting work, not stalled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<DateTime<Utc>>,
    #[serde(default)]
    pub usage: Option<Usage>,
    /// The id of the `agent.up` that opened this session: an `agent.seen` of any other is refused.
    #[serde(default)]
    pub session: String,
    /// The id of the `agent.up` that began this incarnation. A re-up of the same pane and
    /// program (a host restart) keeps it, unlike `session`.
    #[serde(default)]
    pub life: String,
    /// Its last accepted state move said its own background shell runs (#853); `ps` shows it
    /// beside `done`. Every move restates it.
    #[serde(default)]
    pub bg_job: bool,
}

impl Agent {
    /// Which idle stretch this is: it moves when the agent works again. A host's ring or retire
    /// ask names it (`re`), so one decided in an older stretch is dropped.
    pub fn stretch(&self) -> DateTime<Utc> {
        self.worked.unwrap_or(self.since)
    }

    /// An older host names none.
    fn is_stretch(&self, re: Option<&str>) -> bool {
        re.and_then(|r| r.parse::<DateTime<Utc>>().ok())
            .is_none_or(|t| t == self.stretch())
    }
}

/// An agent's declared level and the lead it reports to; `by` and `since` record the
/// `agent.role` event that set it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Role {
    pub level: Level,
    pub lead: Option<String>,
    pub domain: Option<String>,
    /// The actor that declared it.
    pub by: String,
    pub since: DateTime<Utc>,
}

/// A program's usage quota on one host, as its last `agent.quota` reported it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Quota {
    pub windows: Vec<QuotaWindow>,
    pub plan: Option<String>,
    pub exhausted: bool,
    /// When the numbers were read at the source: how stale they are.
    pub read_at: DateTime<Utc>,
    /// When the report was folded in.
    pub ts: DateTime<Utc>,
    /// When the reports first showed the account out. Kept while the previous row was still out
    /// when the next report was read (`Quota::next`), absent while the account is not out. Read
    /// it through `Quota::state_at`: it can outlive the outage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exhausted_since: Option<DateTime<Utc>>,
}

/// An `exhausted` read stays believed this long — claude/codex only refresh while used.
pub const QUOTA_STALE: chrono::Duration = chrono::Duration::minutes(30);

/// Whether a quota row's account is out at a given time. Derived, never stored: the clock alone
/// moves an outage to `Ok` or `Stale`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaState {
    Ok,
    /// A 100% window whose reset is still ahead. `since`: when this outage was first reported,
    /// unknown in a row stored without it.
    OutByWindow {
        since: Option<DateTime<Utc>>,
    },
    /// A fresh `exhausted` read with no window running out.
    OutByFlag {
        since: Option<DateTime<Utc>>,
    },
    /// An `exhausted` read too old to believe: claude/codex refresh only while used, so it
    /// must not block spawning forever.
    Stale,
    /// A full window whose reset has passed, read before that reset: the reading says nothing
    /// about the new window (#1077). Not out, but not proven free either.
    Unknown,
}

impl Quota {
    pub fn state_at(&self, now: DateTime<Utc>) -> QuotaState {
        let since = self.exhausted_since;
        if self
            .windows
            .iter()
            .any(|w| w.used_pct >= 100.0 && w.resets_at.is_some_and(|r| r > now))
        {
            QuotaState::OutByWindow { since }
        } else if self.windows.iter().any(|w| {
            w.used_pct >= 100.0 && w.resets_at.is_some_and(|r| r <= now && self.read_at < r)
        }) {
            QuotaState::Unknown
        } else if !self.exhausted {
            QuotaState::Ok
        } else if now - self.read_at <= QUOTA_STALE {
            QuotaState::OutByFlag { since }
        } else {
            QuotaState::Stale
        }
    }

    pub fn exhausted_at(&self, now: DateTime<Utc>) -> bool {
        matches!(
            self.state_at(now),
            QuotaState::OutByWindow { .. } | QuotaState::OutByFlag { .. }
        )
    }

    /// Whether an agent idle since `idle_since` stopped inside the outage running at `now`.
    pub fn stopped_by_outage(&self, idle_since: DateTime<Utc>, now: DateTime<Utc>) -> bool {
        match self.state_at(now) {
            QuotaState::OutByWindow { since } | QuotaState::OutByFlag { since } => {
                since.is_none_or(|t| idle_since >= t)
            }
            QuotaState::Ok | QuotaState::Stale | QuotaState::Unknown => false,
        }
    }

    /// The one transition: the row after report `d`, or `None` to refuse a read older than the
    /// kept one (quota events cross network and spool boundaries). `since` carries over only
    /// while the previous outage had not lapsed when `d` was read.
    fn next(prev: Option<&Quota>, d: &AgentQuota, ts: DateTime<Utc>) -> Option<Quota> {
        if prev.is_some_and(|q| q.read_at > d.read_at) {
            return None;
        }
        let out = d.exhausted || d.windows.iter().any(|w| w.used_pct >= 100.0);
        Some(Quota {
            windows: d.windows.clone(),
            plan: d.plan.clone(),
            exhausted: d.exhausted,
            read_at: d.read_at,
            ts,
            exhausted_since: out.then(|| {
                prev.filter(|q| q.exhausted_at(d.read_at))
                    .and_then(|q| q.exhausted_since)
                    .unwrap_or(ts)
            }),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Usage {
    pub rss_kb: Option<u64>,
    pub cpu_pct: Option<u32>,
    pub procs: Option<u32>,
    pub cwd: Option<String>,
    pub ts: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<crate::event::Behind>,
}

/// Whether a retire owns the tree this spawn claims: by its worktree path — inside the
/// retiring tree counts, since removing the outer tree removes it too — or by the agent the
/// retire marked the tree with. A success for it is refused (#505); a failure launches nothing
/// and is taken, so the claim can be resolved while the retire runs.
pub fn retire_owns(retiring: &BTreeMap<String, RetiringTree>, r: &SpawnRequested) -> bool {
    match r.worktree.as_deref() {
        // A spawn that names its tree is owned by a retire of that tree or one containing it,
        // never by an agent-marked retire of another path. Containment is component-wise.
        Some(w) => retire_owns_path(retiring, &r.host, w),
        None => retiring.iter().any(|(k, t)| {
            k.starts_with(&format!("{}:", r.host)) && t.agent.as_deref() == Some(&r.agent)
        }),
    }
}

/// Whether a retire on `host` owns `claimed`: exactly, or by owning a tree that contains it.
fn retire_owns_path(retiring: &BTreeMap<String, RetiringTree>, host: &str, claimed: &str) -> bool {
    let claimed = std::path::Path::new(claimed);
    let prefix = format!("{host}:");
    retiring.keys().any(|k| {
        k.strip_prefix(&prefix)
            .is_some_and(|path| claimed.starts_with(std::path::Path::new(path)))
    })
}

/// Whether a retire owns the tree an ok answer is for: by the answer's spelling, or by the
/// request's claim. A handoff request may spell its tree through a symlink; the host answers
/// with the canonical spelling a retire's claim keys by.
pub(crate) fn retire_owns_landed(
    retiring: &BTreeMap<String, RetiringTree>,
    r: &SpawnRequested,
    landed: Option<&str>,
) -> bool {
    landed.is_some_and(|w| retire_owns_path(retiring, &r.host, w)) || retire_owns(retiring, r)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RetiringTree {
    pub by: String,
    pub at: DateTime<Utc>,
    pub agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Worktree {
    pub state: WorktreeState,
    /// When it last changed.
    pub since: DateTime<Utc>,
    /// When its last worker went down (#455): the agentless-since clock of an orphan. Kept
    /// across its data changes; a tree no worker was seen in has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orphaned: Option<DateTime<Utc>>,
}

impl Worktree {
    /// Since when no agent has worked in it, as far as the log knows: its last worker's
    /// `agent.down`, else when it was last seen changed.
    pub fn agentless_since(&self) -> DateTime<Utc> {
        self.orphaned.unwrap_or(self.since)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Procs {
    pub procs: WorktreeProcs,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Resource {
    pub host: String,
    pub resource: String,
    pub holder: Option<Hold>,
    /// Oldest first.
    pub waiting: Vec<Hold>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Hold {
    pub pid: u32,
    /// The process's start: the seat's key with `pid` — a later process under the same
    /// pid is a different seat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
    pub cwd: Option<String>,
    pub scope: Option<String>,
    pub since: DateTime<Utc>,
    /// Whose it is, when its host said so (#3066); `State::charges` reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Hold {
    /// Whether an event naming `pid`/`started` speaks of this seat's process attempt.
    /// A side that cannot name the start (an event or a record a binary wrote before
    /// `started` existed) cannot disprove it is this attempt, so it matches — a
    /// pid-only key, as the fold always ran.
    fn same_attempt(&self, pid: u32, started: Option<DateTime<Utc>>) -> bool {
        self.pid == pid && (started.is_none() || self.started.is_none() || self.started == started)
    }

    /// Whether this standing seat is a newer seat of the attempt the event names — the
    /// event then belongs to an earlier seat and folds nothing.
    fn newer_seat_of(
        &self,
        pid: u32,
        started: Option<DateTime<Utc>>,
        since: DateTime<Utc>,
    ) -> bool {
        self.same_attempt(pid, started) && self.since > since
    }
}

impl From<&ResourceHold> for Hold {
    fn from(d: &ResourceHold) -> Self {
        Self {
            pid: d.pid,
            started: d.started,
            cwd: d.cwd.clone(),
            scope: d.scope.clone(),
            since: d.since,
            agent: d.agent.clone(),
        }
    }
}

pub const MAX_REFUSED: usize = 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RefusedKill {
    pub by: String,
    pub host: String,
    pub pid: u32,
    pub name: String,
    pub reason: String,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RefusedPane {
    pub by: String,
    pub host: String,
    pub pane: String,
    pub agent: String,
    pub command: String,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Watch {
    pub host: String,
    /// The repository whose `[chores.watch]` names it: the report's `project`.
    #[serde(default)]
    pub repo: String,
    pub name: String,
    pub ok: bool,
    pub line: String,
    pub ts: DateTime<Utc>,
}

/// State keys compare the exact path spelling an event carries. Current writers canonicalize a
/// spawn's worktree before logging it when they run on that filesystem, but pre-canonical logs —
/// and a handoff written away from its host — may carry a symlink spelling in the request and the
/// canonical one in its answer. Tree identity across such a chain is therefore judged against the
/// chain's known spellings rather than by rewriting history.
pub fn worktree_key(host: &str, path: &str) -> String {
    format!("{host}:{path}")
}

/// A `proc.detached` fold: a `run --detach` group — its leader's pid is the group id —
/// and the agent whose retire stops it. `started` pins the leader against pid reuse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Detached {
    pub host: String,
    /// The leader's pid — also its process-group id.
    pub pid: u32,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<String>,
    pub started: DateTime<Utc>,
    /// First recorded.
    pub since: DateTime<Utc>,
    /// The host's scan checked the leader (#483). Set only by the host's `confirmed` event.
    #[serde(default)]
    pub confirmed: bool,
    /// The session the record claims (#470): it joins `job_sessions` when the host confirms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<u32>,
}

impl Detached {
    /// A record counts for ownership of its group and session only once the host checked it (#483).
    pub fn owns(&self) -> bool {
        self.confirmed
    }
}

/// A process an agent's kill took down, pinned by its start (#143).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct KilledProc {
    pub agent: String,
    pub started: DateTime<Utc>,
    pub since: DateTime<Utc>,
}

/// How many killed processes the state remembers.
pub const MAX_KILLED: usize = 512;

/// A `tree.claim` fold: the agent that said a tree is its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TreeClaimed {
    pub agent: String,
    pub since: DateTime<Utc>,
}

/// The session a detached job started in (#470).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct JobSession {
    pub agent: String,
    /// The earliest job's start in it: nothing older is that job's.
    pub started: DateTime<Utc>,
}

/// How long a `run --detach` record stays: a long job runs days; a record whose host is
/// down cannot be cleared, so it ages out instead of pinning a pgid forever.
/// How long a `tree.claim` stays named in a retire answer.
pub(super) const TREE_CLAIM_KEPT: chrono::Duration = chrono::Duration::days(30);
pub const DETACHED_KEPT: chrono::Duration = chrono::Duration::days(7);

/// An agent program the host's scan saw outside every pane tree of the fleet's multiplexer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Unmanaged {
    pub host: String,
    pub pid: u32,
    pub program: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// First seen unmanaged.
    pub since: DateTime<Utc>,
    /// The process's start: the record's identity against pid reuse — a clear must name it.
    /// Absent in records written before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
    /// The last report's event time: a set older than it — a spool's late replay — folds
    /// nothing. Absent in records written before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<DateTime<Utc>>,
}

impl Unmanaged {
    /// Since when it has run: its process's start, else when a scan first saw it (`since`
    /// restarts when the process changes its folder).
    pub fn running_since(&self) -> DateTime<Utc> {
        self.started.unwrap_or(self.since)
    }
}

/// How long a dropped size's program session is refused: the host's 10 min snapshot freshness
/// (`rotate::SNAPSHOT_FRESH`) and a minute, past which no re-send of the predecessor's snapshot
/// exists. A session Claude keeps across `--resume` is refused no longer than that (#855).
const CONTEXT_DROPPED_KEPT: chrono::Duration =
    chrono::Duration::minutes(crate::state::SNAPSHOT_FRESH.num_minutes() + 1);

/// An agent's context size: tokens, the program session they are of, and when it was read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContextSize {
    pub tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub at: DateTime<Utc>,
}

/// A `trees.requested` and what it stands at. `Expired` is a `Requested` older than the
/// window a host still picks it up in — derived, since nothing writes it; `Running`, a host
/// having taken it up, lives only in that host's `serve_sweeps`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "SweepWire", into = "SweepWire")]
#[schemars(with = "SweepWire")]
pub struct Sweep {
    pub request: TreesRequested,
    /// Who asked (the request's actor id).
    pub by: String,
    /// The `retire.requested` that asked (`re` on the request event), when one did.
    pub retire: Option<String>,
    /// The request's `ts`.
    pub since: DateTime<Utc>,
    phase: SweepPhase,
}

/// What a sweep request stands at inside the reducer: asked, or answered and how (`Failed` is
/// `ok: false` — no clone of the repository there, or the host could not look).
#[derive(Debug, Clone, PartialEq)]
enum SweepPhase {
    Requested,
    Done { answer: TreesResult },
    Failed { answer: TreesResult },
}

/// What `/state` shows: the shape older peers read and write.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "Sweep")]
pub struct SweepWire {
    pub request: TreesRequested,
    /// Who asked (the request's actor id).
    pub by: String,
    /// The `retire.requested` that asked (`re` on the request event), when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retire: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<TreesResult>,
    /// The request's `ts`.
    pub since: DateTime<Utc>,
}

impl From<SweepWire> for Sweep {
    fn from(w: SweepWire) -> Self {
        let phase = match w.result {
            Some(answer) if answer.ok => SweepPhase::Done { answer },
            Some(answer) => SweepPhase::Failed { answer },
            None => SweepPhase::Requested,
        };
        Self {
            request: w.request,
            by: w.by,
            retire: w.retire,
            since: w.since,
            phase,
        }
    }
}

impl From<Sweep> for SweepWire {
    fn from(s: Sweep) -> Self {
        let result = match s.phase {
            SweepPhase::Done { answer } | SweepPhase::Failed { answer } => Some(answer),
            SweepPhase::Requested => None,
        };
        Self {
            request: s.request,
            by: s.by,
            retire: s.retire,
            result,
            since: s.since,
        }
    }
}

impl Sweep {
    pub fn requested(
        request: TreesRequested,
        by: String,
        retire: Option<String>,
        since: DateTime<Utc>,
    ) -> Self {
        Self {
            request,
            by,
            retire,
            since,
            phase: SweepPhase::Requested,
        }
    }

    /// The answer, once the host it names gave one.
    pub fn result(&self) -> Option<&TreesResult> {
        match &self.phase {
            SweepPhase::Done { answer } | SweepPhase::Failed { answer } => Some(answer),
            SweepPhase::Requested => None,
        }
    }

    /// Still unanswered past the window a host picks a request up in.
    pub fn expired(&self, now: DateTime<Utc>) -> bool {
        matches!(self.phase, SweepPhase::Requested)
            && now - self.since > crate::state::REQUEST_MAX_AGE
    }

    /// The transition table; `None`: refused — a second answer, or one from a host the
    /// request does not name.
    fn next(&self, actor: &str, answer: &TreesResult) -> Option<SweepPhase> {
        match (&self.phase, actor == format!("host:{}", self.request.host)) {
            (SweepPhase::Requested, true) => Some(if answer.ok {
                SweepPhase::Done {
                    answer: answer.clone(),
                }
            } else {
                SweepPhase::Failed {
                    answer: answer.clone(),
                }
            }),
            _ => None,
        }
    }
}

/// A `merge.requested` and the `merge.result` that answered it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Merge {
    pub request: MergeRequested,
    /// Who asked (the request's actor id).
    pub by: String,
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<MergeResult>,
    /// Where an unanswered request stands; the default once `result` is there.
    #[serde(default)]
    pub run: MergeRun,
    /// The request's `ts`.
    pub since: DateTime<Utc>,
}

/// A request's states: asked, its gate running, and answered (`Merge::result`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MergeRun {
    /// `why`: what the host said holds it back.
    Requested {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<MergeWait>,
    },
    Running,
}

impl Default for MergeRun {
    fn default() -> Self {
        Self::Requested { why: None }
    }
}

/// What moves an unanswered request.
enum MergeMove<'a> {
    Waits(&'a MergeWait),
    Starts,
    Answered(&'a MergeResult),
}

impl Merge {
    /// What holds this merge back, while it has neither started nor ended.
    pub fn waiting(&self) -> Option<&MergeWait> {
        match &self.run {
            MergeRun::Requested { why } if self.result.is_none() => why.as_ref(),
            _ => None,
        }
    }

    /// The one table. Only the host the request names moves it, and nothing does once it is
    /// answered; a wait said after the gate started is late.
    fn apply(&mut self, actor: &str, m: MergeMove) {
        if self.result.is_some() || actor != format!("host:{}", self.request.host) {
            return;
        }
        match (&self.run, m) {
            (MergeRun::Requested { .. }, MergeMove::Waits(why)) => {
                self.run = MergeRun::Requested {
                    why: Some(why.clone()),
                };
            }
            (MergeRun::Requested { .. }, MergeMove::Starts) => self.run = MergeRun::Running,
            (_, MergeMove::Answered(result)) => {
                self.run = MergeRun::default();
                self.result = Some(result.clone());
            }
            (MergeRun::Running, MergeMove::Waits(_) | MergeMove::Starts) => {}
        }
    }
}

/// How an agent lost a task it held (#2797).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GivenBack {
    /// A lead above it or the coordinator took it. Not so for the agent itself, a host, the hub
    /// or a person: their word says nothing of what the agent is to do next.
    pub by_lead: bool,
    pub at: DateTime<Utc>,
}

/// What an implementer delivered (#457).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Delivered {
    /// `READY <ref>`: the PR it delivered.
    pub what: String,
    pub since: DateTime<Utc>,
}

/// An agent's automatic context compactions (#457).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Compactions {
    pub count: u32,
    pub last: DateTime<Utc>,
}

/// An agent that works owes nobody an answer or an idle ring.
fn clear_asks(
    waiting: &mut BTreeMap<String, Waiting>,
    idle: &mut BTreeMap<String, Episode>,
    agent: &str,
) {
    waiting.remove(agent);
    reset_ring(idle, agent);
}

fn reset_ring(idle: &mut BTreeMap<String, Episode>, agent: &str) {
    if let Some(e) = idle.get_mut(agent) {
        e.apply(RingEvent::Reset, false);
    }
}

/// Which finished tasks a board carries, beside every task that is not finished.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ended {
    /// Finished in the last 24 hours, failed in the last 7 days, and the ones the board names
    /// (#2405); the others of the 7 days are fetched when a person opens what shows them.
    Day,
    /// Finished in the last 7 days.
    Week,
    All,
}

impl State {
    /// The state's board view: everything the browser renders, none of the log's proof and
    /// lifecycle history it never reads. `all_tasks` is the tasks tab's Show-all fold.
    #[cfg(test)]
    pub fn board_projection(&self, now: DateTime<Utc>, all_tasks: bool) -> State {
        let ended = if all_tasks { Ended::All } else { Ended::Week };
        self.board_window(now, ended, &BTreeSet::new())
    }

    /// `board_projection` with the window of finished tasks; `named` are shown whatever their age
    /// in the 7 days.
    pub fn board_window(&self, now: DateTime<Utc>, ended: Ended, named: &BTreeSet<&str>) -> State {
        let mut agents = self.agents.clone();
        agents.retain_up();
        let up: BTreeSet<String> = agents.keys().cloned().collect();

        let week = chrono::Duration::days(7);
        let tasks = if ended == Ended::All {
            self.tasks.clone()
        } else {
            cloned_entries(&self.tasks, |id, t| {
                let (state, age) = (t.state(), now - t.since);
                !state.is_terminal()
                    || age < week
                        && (ended == Ended::Week
                            || age < chrono::Duration::hours(24)
                            || state == TaskState::Failed
                            || named.contains(id.as_str()))
            })
        };
        let mut visible_roles = up.clone();
        // The board names an open ask's lead, so the asker's role stays visible.
        for a in self.asks.values().filter_map(|a| a.open()) {
            visible_roles.insert(a.by.clone());
        }
        for t in tasks.values() {
            if let Some(owner) = t.owner_or_last_owner() {
                visible_roles.insert(owner.into());
            }
            if let Some(lead) = &t.lead {
                visible_roles.insert(lead.clone());
            }
        }

        State {
            last: self.last.clone(),
            hosts: self.hosts.clone(),
            agents,
            roles: cloned_entries(&self.roles, |id, _| visible_roles.contains(id)),
            // Only to mark an adopted agent (#1382).
            spawns: cloned_entries(&self.spawns, |_, sp| {
                sp.adopted && up.contains(&sp.request.agent)
            }),
            quotas: self.quotas.clone(),
            windows: self.windows.clone(),
            tasks,
            // The page calls a task blocked by what it gets here (#2714).
            blockers: cloned_entries(&self.blockers, |_, b| !self.blocker_answered(&b.by, b)),
            asks: cloned_entries(&self.asks, |_, a| a.open().is_some()),
            mail: cloned_entries(&self.mail, |_, m| m.queued()),
            // Already bounded (`prune_peer_tells`).
            peer_tells: self.peer_tells.clone(),
            worktrees: self.worktrees.clone(),
            worktree_procs: self.worktree_procs.clone(),
            unmanaged: self.unmanaged.clone(),
            resources: self.resources.clone(),
            limits: self.limits.clone(),
            queued: cloned_entries(&self.queued, |_, q| q.phase.open()),
            episodes: cloned_entries(&self.episodes, |id, _| up.contains(id)),
            stuck: cloned_entries(&self.stuck, |id, _| up.contains(id)),
            signals: cloned_entries(&self.signals, |id, _| up.contains(id)),
            unknown: self.unknown,
            first_steps: self.first_steps,
            ..State::default()
        }
    }

    pub fn fold<'a>(events: impl IntoIterator<Item = &'a Event>) -> Self {
        let mut s = Self::default();
        for e in events {
            s.apply(e);
        }
        s
    }

    fn resource_mut(&mut self, host: &str, resource: &str) -> &mut Resource {
        self.resources
            .entry(worktree_key(host, resource))
            .or_insert_with(|| Resource {
                host: host.to_string(),
                resource: resource.to_string(),
                holder: None,
                waiting: Vec::new(),
            })
    }

    /// When the `agent.up` `life` (a ULID) was written — an event-id timestamp, no log read.
    /// The epoch for an id that does not parse, so a missing one guards nothing.
    pub(crate) fn ulid_ts(id: &str) -> DateTime<Utc> {
        ulid::Ulid::from_string(id)
            .ok()
            .and_then(|u| DateTime::from_timestamp_millis(u.timestamp_ms() as i64))
            .unwrap_or_default()
    }

    /// The session (`agent.up` id) `agent` is up in, if it is up.
    pub fn session_of(&self, agent: &str) -> Option<String> {
        self.agents
            .get(agent)
            .filter(|a| !a.session.is_empty())
            .map(|a| a.session.clone())
    }

    /// Whether an event naming `session` (an `agent.up` id) is about `agent`'s current session:
    /// one that names none (an older writer) is (#455).
    fn same_session(&self, agent: &str, session: Option<&str>) -> bool {
        session.is_none_or(|s| self.agents.get(agent).is_none_or(|a| a.session == s))
    }

    /// #460: `id`'s last turn failed on its account (login expired, billing, org): its
    /// `account` stop stands and it has not worked since. It waits on a human, not on work.
    pub fn stopped_on_account(&self, id: &str) -> bool {
        self.episodes
            .get(id)
            .and_then(|e| e.program.as_ref())
            .filter(|p| p.cause == EpisodeCause::Account)
            .is_some_and(|e| {
                self.agents
                    .get(id)
                    .is_some_and(|a| a.worked.is_none_or(|w| e.since >= w))
            })
    }

    /// The profile the latest `spawn.requested` for `agent` named, for cap counting.
    pub fn profile_of(&self, agent: &str) -> Option<&str> {
        self.spawn_of(agent).map(|s| s.request.profile.as_str())
    }

    /// Drops what `agent`'s life that just ended left behind: what it was asked, told and
    /// seen doing. Its tasks, PRs and spawn record are the id's, and stay.
    fn end_life(&mut self, agent: &str) {
        self.wake_move(WakeEvent::Turn { agent });
        self.waiting.remove(agent);
        self.idle.remove(agent);
        self.prompts.remove(agent);
        self.permission_asks.remove(agent);
        self.prompt_said.remove(agent);
        self.reports.remove(agent);
        self.told.remove(agent);
        self.lead_told.remove(agent);
        self.asked.remove(agent);
        self.lead_work.remove(agent);
        self.closing.remove(agent);
        self.tools.remove(agent);
        self.given_back.remove(agent);
        self.delivered.remove(agent);
        self.compactions.remove(agent);
        self.resets.remove(agent);
        self.first_cwd.remove(agent);
        self.job_sessions.retain(|_, j| j.agent != agent);
        self.killed.retain(|_, k| k.agent != agent);
    }

    /// #458: forget `agent`'s size, remembering its program session against a late re-send.
    fn drop_context(&mut self, agent: &str, at: DateTime<Utc>) {
        if let Some(c) = self.context.remove(agent)
            && c.session.is_some()
        {
            self.context_dropped
                .insert(agent.to_string(), ContextSize { at, ..c });
        }
    }

    fn wake_move(&mut self, e: WakeEvent) {
        if let Some(next) = self.coordinator_wake.next(e) {
            self.coordinator_wake = next;
        }
    }

    /// A host's `IDLE`/`HELD`/`UNMANAGED`. Refused for an agent that is not up, and an idle
    /// ring also for one that works or has worked since the host decided (`re`: the stretch).
    fn host_ring(&mut self, d: &MsgSent, id: &str, re: Option<&str>, ts: DateTime<Utc>) {
        // Before the guards below: the `WAKE` was sent, whatever the agent does by now.
        if d.kind == "WAKE" && !d.text.starts_with(IDLE_WITH) {
            self.woke(&d.reference, ts);
        }
        let Some(a) = self.agents.get(&d.reference) else {
            return;
        };
        let event = match d.kind.as_str() {
            "UNMANAGED" => None,
            _ if a.state == AgentState::Working || !a.is_stretch(re) => return,
            // A `WAKE` to the agent is the ring's own record: it is not sent twice, and the
            // lead's `HELD` waits its base gap after it, so it is rung only if still idle (#183).
            "HELD" | "WAKE" => Some(RingEvent::HostHeld {
                at: ts,
                text: &d.text,
            }),
            _ => Some(RingEvent::HostIdle { at: ts }),
        };
        if d.kind == "WAKE" && d.text.starts_with(IDLE_WITH) {
            self.woken_for = self.coordinator_work_ids(ts);
            self.wake_move(WakeEvent::Sent {
                agent: &d.reference,
                id,
            });
        }
        let lead = self
            .roles
            .get(&d.reference)
            .is_some_and(|r| matches!(r.level, Level::DomainLead | Level::RootCoordinator));
        let episode = self.idle.entry(d.reference.clone()).or_default();
        match event {
            Some(ev) => {
                episode.apply(ev, lead);
            }
            None => {
                episode.unmanaged.get_or_insert(ts);
            }
        }
    }

    /// #742: whether the hub must refuse a host's `IDLE`/`HELD`/`UNMANAGED` ring or rule-made
    /// retire ask: the fold's own guards (`host_ring`, `retire.requested`), run before the
    /// append. The host decides on a snapshot; a down it has not folded yet (or another
    /// process wrote) must not still queue a tell to the lead. Runs under the hub lock.
    pub fn refuses_stale_ring(&self, e: &Event) -> Option<String> {
        use crate::event::Body;
        if e.actor.kind != ActorKind::Host {
            return None;
        }
        let Body::Known(k) = &e.body else {
            return None;
        };
        let (agent, ends_on_work) = match k {
            Known::MsgSent(d) if ["IDLE", "HELD", "WAKE"].contains(&d.kind.as_str()) => {
                (&d.reference, true)
            }
            Known::MsgSent(d) if d.kind == "UNMANAGED" => (&d.reference, false),
            Known::RetireRequested(d)
                if matches!(
                    d.rule.as_deref(),
                    Some(AUTO_RETIRE_RULE | TASK_ENDED_RULE | crate::state::RECORDED_RETIRE_RULE)
                ) =>
            {
                (&d.agent, true)
            }
            _ => return None,
        };
        let stale = self.agents.get(agent).is_none_or(|a| {
            ends_on_work && (a.state == AgentState::Working || !a.is_stretch(e.re.as_deref()))
        });
        stale.then(|| format!("{agent} is not up in the stretch this ring was decided for"))
    }

    /// An up agent's new state (`agent.state`, `agent.seen`). Only `agent.up` brings an agent
    /// in: a late state change never revives a downed one.
    fn agent_state(
        &mut self,
        agent: &str,
        session: Option<&str>,
        state: AgentState,
        bg_job: Option<bool>,
        ts: DateTime<Utc>,
    ) {
        let was = self.agents.get(agent).map(|a| a.state);
        let was_started = self
            .agents
            .get(agent)
            .is_some_and(|a| a.worked.is_some() || a.state == AgentState::Working);
        let before = self.agents.get(agent).map(|a| (a.state, a.since));
        let run = Move::Run {
            session,
            state,
            bg_job: bg_job == Some(true),
            at: ts,
        };
        if !self.agents.apply(agent, run) {
            return;
        }
        self.prompt_state(agent, before, ts);
        if state == AgentState::Working {
            clear_asks(&mut self.waiting, &mut self.idle, agent);
            self.wake_move(WakeEvent::Turn { agent });
            self.episode_move(agent, EpisodeInput::Working);
            let cur_session = self.agents.get(agent).map(|a| a.session.clone());
            if self.never_started_move(
                agent,
                Some(was_started),
                crate::stall::NeverStartedInput::Worked {
                    session: cur_session,
                },
            ) {
                self.profile_worked(agent, ts);
            }
        }
        if was.is_none_or(|was| crate::presence::new_stretch(was, state)) {
            reset_ring(&mut self.idle, agent);
            if !self.deaf_flip(agent) {
                self.stall_move(agent, crate::stall::LadderInput::Reset { at: ts });
            }
        }
    }

    /// `agent`'s context was reset at `at`: a ring typed before it no longer holds.
    fn note_reset(&mut self, agent: &str, at: DateTime<Utc>) {
        let t = self.resets.entry(agent.to_string()).or_insert(at);
        *t = (*t).max(at);
        self.move_rung(agent, MailEvent::Untake);
    }

    /// Whether a ring to `to` typed at `rung` can still be in its context: no compaction or
    /// reset since, and its program was up before it (a late `msg.delivered` proves nothing
    /// about what came after).
    fn ring_holds(&self, to: &str, rung: DateTime<Utc>) -> bool {
        self.compactions.get(to).is_none_or(|c| c.last < rung)
            && self.resets.get(to).is_none_or(|t| *t < rung)
            && self
                .agents
                .get(to)
                .is_none_or(|a| Self::ulid_ts(&a.life) <= rung)
    }

    /// What was rung to `agent` reached a conversation that is over.
    fn forget_rings(&mut self, agent: &str) {
        self.move_rung(agent, MailEvent::Left);
    }

    /// Moves every tell rung to `agent` by `event`.
    fn move_rung(&mut self, agent: &str, event: MailEvent) {
        let rung: Vec<String> = self
            .mail
            .iter()
            .filter(|(_, m)| {
                matches!(m.state(), MailState::Delivered { to: Some(to), .. } if to == agent)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in rung {
            self.move_mail(&id, event);
        }
    }

    /// A confirmed record's session joins `job_sessions` (#470).
    fn join_session(
        &mut self,
        host: &str,
        agent: &str,
        pid: u32,
        sid: Option<u32>,
        started: DateTime<Utc>,
    ) {
        if let Some(sid) = sid {
            let j = self
                .job_sessions
                .entry(format!("{}:{sid}", host))
                .or_insert_with(|| JobSession {
                    agent: agent.to_string(),
                    started,
                });
            // Another agent's session is never this one's: its `started` is its own
            // claim. A reuse by another agent goes through the host's end (#477).
            if j.agent == agent {
                j.started = if pid == sid && started > j.started {
                    // Its own later leader: the old session ended, the number
                    // was reused.
                    started
                } else {
                    j.started.min(started)
                };
            }
            // Otherwise another agent's session is never this one's.
        }
    }

    pub fn apply(&mut self, e: &Event) {
        self.fold_renamed(e);
        // The events that can hold a task back (#1779).
        if matches!(
            e.body,
            Body::Known(Known::BlockerRaised(_) | Known::AskRaised(_) | Known::DepAdded(_))
        ) {
            self.forget_held(e.ts);
        }
        self.note_first_steps(e);
    }

    fn fold_renamed(&mut self, e: &Event) {
        // A replica holds the copy its own host wrote, not the hub's rewrite of it: the fold
        // rewrites an id a rename replaced too, so both fold the same (#711).
        if !self.renamed.is_empty()
            && let Body::Known(k) = &e.body
        {
            let mut c = crate::event::Envelope {
                id: e.id.clone(),
                v: e.v,
                ts: e.ts,
                actor: e.actor.clone(),
                project: e.project.clone(),
                task: e.task.clone(),
                re: e.re.clone(),
                body: k.clone(),
            };
            self.canonical(&mut c);
            let c = c.into_event();
            if c != *e {
                return self.fold_counted(&c);
            }
        }
        self.fold_counted(e)
    }

    /// Moves the merge request `e` answers.
    fn move_merge(&mut self, e: &Event, m: MergeMove) {
        if let Some(merge) = e.re.as_ref().and_then(|re| self.merges.get_mut(re)) {
            merge.apply(&e.actor.id, m);
        }
    }

    fn fold_one(&mut self, e: &Event) {
        self.last = Some(e.id.clone());
        // A newer version of a known type may mean something else: skip it like an unknown type.
        let (Body::Known(k), TYPE_VERSION) = (&e.body, e.v) else {
            self.unknown += 1;
            return;
        };
        // The lifecycle consumes the same agent.down the canonical reducer counts, never a
        // late down of an older session that reducer refuses. Judge it before the match below
        // mutates the agent table; the lifecycle fold runs after that match.
        let agent_down_counted = matches!(
            k,
            Known::AgentDown(d)
                if self.agents.contains_key(&d.agent)
                    && self.same_session(&d.agent, d.session.as_deref())
        );
        // Likewise the outcome of the retire a result answers, for the leads' fold.
        let retire_was = match (k, &e.re) {
            (Known::RetireResult(_), Some(re)) => self
                .retires
                .get(re)
                .and_then(|r| r.closed())
                .map(|(outcome, _)| outcome),
            _ => None,
        };
        let ts = e.ts;
        // A new holder of an id a rename replaced ends its alias (#711).
        let holder = match k {
            Known::AgentUp(d) => Some(d.agent.as_str()),
            Known::SpawnRequested(d) => Some(d.agent.as_str()),
            Known::TaskCreated(_) => e.task.as_deref(),
            _ => None,
        };
        if let Some(id) = holder {
            self.renamed.remove(id);
        }
        match k {
            Known::AgentUp(d) => 'up: {
                // A program that comes up under this id holds none of what was typed before.
                self.move_rung(&d.agent, MailEvent::Untake);
                let old = self.agents.get(&d.agent).cloned();
                let up = Move::Up {
                    host: &d.host,
                    kind: d.kind.as_deref(),
                    pane: d.pane.as_deref(),
                    state: d.state,
                    session: &e.id,
                    at: ts,
                };
                if !self.agents.apply(&d.agent, up) {
                    break 'up;
                }
                self.up_in
                    .entry(d.agent.clone())
                    .and_modify(|p| {
                        if *p != d.pane {
                            *p = None;
                        }
                    })
                    .or_insert_with(|| d.pane.clone());
                // A new incarnation is the rotation (or a start by hand) that worked. Even a
                // re-up without a down is a new `agent.up` session for late-event purposes: a
                // lost down must never wedge the rotation on the old session.
                if self.rotations.contains_key(&d.agent) || old.is_none() {
                    self.rotation_move(
                        &d.agent,
                        RotationInput::NewIncarnation {
                            session: e.id.clone(),
                        },
                    );
                    if !self.rotations.contains_key(&d.agent) {
                        self.rotations.insert(
                            d.agent.clone(),
                            Rotation::Fresh {
                                session: e.id.clone(),
                                last_attempt: 0,
                            },
                        );
                    }
                }
                // A new incarnation owes nothing to a previous one's ask.
                if old.is_none() {
                    self.waiting.remove(&d.agent);
                }
                let life = self.agents.get(&d.agent).map(|a| &a.life);
                let new_incarnation = old.as_ref().is_none_or(|a| Some(&a.life) != life);
                // A new life with no `agent.down` (its host was offline) ends the old one here.
                if old.is_some() && new_incarnation {
                    self.end_life(&d.agent);
                    self.forget_rings(&d.agent);
                }
                // A new life has no turn behind it.
                match old.as_ref().filter(|_| !new_incarnation) {
                    Some(a) => self.prompt_re_up(&d.agent, (a.state, a.since), ts),
                    None => self.prompt_state(&d.agent, None, ts),
                }
                // A handoff's replacement continues its predecessor's PR only once the
                // current incarnation's handoff proof names it (#477, #553).
                if new_incarnation {
                    self.inherit_delivered(&d.agent);
                }
                if new_incarnation {
                    // A size is one incarnation's: a rotated lead's old size must not hand off
                    // its fresh session. A same-life re-up (a host restart) keeps it.
                    self.drop_context(&d.agent, ts);
                    self.goals_hear(Heard::NewSession(&d.agent));
                    self.idle.remove(&d.agent);
                    self.stall_move(&d.agent, crate::stall::LadderInput::Gone);
                    if self.never_started_move(
                        &d.agent,
                        None,
                        crate::stall::NeverStartedInput::Up {
                            session: e.id.clone(),
                            working: d.state == AgentState::Working,
                        },
                    ) {
                        self.profile_worked(&d.agent, ts);
                    }
                } else {
                    let again = old
                        .as_ref()
                        .is_some_and(|a| crate::presence::new_stretch(a.state, d.state));
                    if again {
                        reset_ring(&mut self.idle, &d.agent);
                    }
                    self.stall_move(
                        &d.agent,
                        crate::stall::LadderInput::ReUp {
                            session: e.id.clone(),
                        },
                    );
                    if again && !self.deaf_flip(&d.agent) {
                        self.stall_move(&d.agent, crate::stall::LadderInput::Reset { at: ts });
                    }
                    if self.never_started_move(
                        &d.agent,
                        None,
                        crate::stall::NeverStartedInput::ReUp {
                            session: e.id.clone(),
                            working: d.state == AgentState::Working,
                        },
                    ) {
                        self.profile_worked(&d.agent, ts);
                    }
                }
                // Another pane or program: the previous one's stopped episode ends with it
                // (#455). A host restart re-ups the same program in the same pane, whose
                // account stop or quota wait still stands under the new `agent.up` id; a
                // down already cleared it.
                if old.is_some() {
                    if old
                        .as_ref()
                        .is_some_and(|a| a.pane != d.pane || (d.kind.is_some() && a.kind != d.kind))
                    {
                        self.episode_move(&d.agent, EpisodeInput::Gone);
                    } else {
                        self.episode_move(
                            &d.agent,
                            EpisodeInput::ReUp {
                                session: e.id.clone(),
                            },
                        );
                    }
                }
                if d.state == AgentState::Working {
                    self.episode_move(&d.agent, EpisodeInput::Working);
                    clear_asks(&mut self.waiting, &mut self.idle, &d.agent);
                    self.wake_move(WakeEvent::Turn { agent: &d.agent });
                }
                if let Some(life) = self.agents.get(&d.agent).map(|a| a.life.clone()) {
                    for r in self.retires.values_mut() {
                        if r.request.agent == d.agent {
                            r.began(&life);
                        }
                    }
                }
            }
            Known::AgentUsage(d) => {
                let usage = Move::Usage {
                    session: d.session.as_deref(),
                    usage: Usage {
                        rss_kb: d.rss_kb,
                        cpu_pct: d.cpu_pct,
                        procs: d.procs,
                        cwd: d.cwd.clone(),
                        ts,
                        behind: d.behind.clone(),
                    },
                };
                let took = self.agents.apply(&d.agent, usage);
                let dropped = self.context_dropped.get(&d.agent).map(|c| &c.session);
                if took
                    && let Some(tokens) = d.context_tokens
                    && (d.context_session.is_none() || dropped != Some(&d.context_session))
                {
                    self.context.insert(
                        d.agent.clone(),
                        ContextSize {
                            tokens,
                            session: d.context_session.clone(),
                            at: ts,
                        },
                    );
                }
                if took && let Some(a) = self.agents.get(&d.agent) {
                    // Only the agent's own host fixes where it was first seen.
                    if let Some(cwd) = d.cwd.clone().filter(|_| {
                        e.actor.kind == crate::event::ActorKind::Host
                            && e.actor.id == format!("host:{}", a.host)
                    }) {
                        self.first_cwd.entry(d.agent.clone()).or_insert(cwd);
                    }
                    // A worker seen in the tree restarts its agentless clock: a worker that leaves
                    // without a down leaves it counting from here (#477).
                    let a = a.clone();
                    if let Some((key, _)) = crate::state::worktree_of(self, &a) {
                        let key = key.clone();
                        if let Some(w) = self.worktrees.get_mut(&key) {
                            w.orphaned = Some(ts);
                        }
                    }
                }
            }
            // An observation not newer than the tree's `worktree.gone` is a late one: refused.
            Known::WorktreeState(d)
                if !self
                    .gone_trees
                    .get(&worktree_key(&d.host, &d.path))
                    .is_some_and(|g| ts <= *g) =>
            {
                let key = worktree_key(&d.host, &d.path);
                self.gone_trees.remove(&key);
                let orphaned = self.worktrees.get(&key).and_then(|w| w.orphaned);
                // A commit got somewhere (#2891).
                if let Some(old) = self.worktrees.get(&key)
                    && old.state.head != d.head
                {
                    self.prompt_tree_moved(&d.host, &d.path);
                }
                self.worktrees.insert(
                    key,
                    Worktree {
                        state: d.clone(),
                        since: ts,
                        orphaned,
                    },
                );
            }
            Known::WorktreeState(_) => {}
            Known::WorktreeProcs(d) => {
                let key = worktree_key(&d.host, &d.path);
                if self.worktree_procs.get(&key).is_some_and(|p| ts < p.ts) {
                    // An event older than the record — a spool's late replay — changes
                    // nothing: it must not clear or rewind a newer report.
                } else if d.procs == 0 {
                    self.worktree_procs.remove(&key);
                } else {
                    self.worktree_procs.insert(
                        key,
                        Procs {
                            procs: d.clone(),
                            ts,
                        },
                    );
                }
            }
            Known::ResourceTaken(d) => {
                let key = worktree_key(&d.host, &d.resource);
                // An event naming a seat a newer event of the same attempt superseded —
                // a late event of an earlier seat — folds nothing.
                if self.resources.get(&key).is_some_and(|r| {
                    r.holder
                        .as_ref()
                        .is_some_and(|h| h.newer_seat_of(d.pid, d.started, d.since))
                        || r.waiting
                            .iter()
                            .any(|w| w.newer_seat_of(d.pid, d.started, d.since))
                }) {
                    return;
                }
                let r = self.resource_mut(&d.host, &d.resource);
                // The seat, not the pid: an earlier process's queue entry under a reused
                // pid is not this seat's.
                r.waiting.retain(|w| !w.same_attempt(d.pid, d.started));
                r.holder = Some(d.into());
            }
            Known::ResourceWaiting(d) => {
                let key = worktree_key(&d.host, &d.resource);
                // The same late-event rule as a take: the standing seat it would
                // rewind is refused.
                if self.resources.get(&key).is_some_and(|r| {
                    r.holder
                        .as_ref()
                        .is_some_and(|h| h.newer_seat_of(d.pid, d.started, d.since))
                        || r.waiting
                            .iter()
                            .any(|w| w.newer_seat_of(d.pid, d.started, d.since))
                }) {
                    return;
                }
                let r = self.resource_mut(&d.host, &d.resource);
                r.waiting.retain(|w| !w.same_attempt(d.pid, d.started));
                r.waiting.push(d.into());
                r.waiting.sort_by_key(|w| w.since);
            }
            Known::ResourceReleased(d) => {
                let key = worktree_key(&d.host, &d.resource);
                if let (Some(r), Some(pid)) = (self.resources.get_mut(&key), d.pid) {
                    // `started` names the attempt, `since` the seat: a release of an
                    // earlier one misses a seat a reused pid or a re-take took since.
                    // `None` releases by pid alone.
                    let gone = |h: &Hold| {
                        h.same_attempt(pid, d.started) && d.since.is_none_or(|s| h.since == s)
                    };
                    r.waiting.retain(|w| !gone(w));
                    if r.holder.as_ref().is_some_and(gone) {
                        r.holder = None;
                    }
                    if r.holder.is_some() || !r.waiting.is_empty() {
                        return;
                    }
                }
                self.resources.remove(&key);
            }
            Known::ResourceLimit(d) => {
                let key = worktree_key(&d.host, &d.name);
                if d.resources.is_empty() {
                    self.limits.remove(&key);
                } else {
                    self.limits.insert(key, d.clone());
                }
            }
            Known::KillRefused(d) => {
                self.refused_kills.push(RefusedKill {
                    by: e.actor.id.clone(),
                    host: d.host.clone(),
                    pid: d.pid,
                    name: d.name.clone(),
                    reason: d.reason.clone(),
                    ts,
                });
                let over = self.refused_kills.len().saturating_sub(MAX_REFUSED);
                self.refused_kills.drain(..over);
            }
            Known::PaneRefused(d) => {
                self.refused_panes.push(RefusedPane {
                    by: e.actor.id.clone(),
                    host: d.host.clone(),
                    pane: d.pane.clone(),
                    agent: d.agent.clone(),
                    command: d.command.to_string(),
                    ts,
                });
                let over = self.refused_panes.len().saturating_sub(MAX_REFUSED);
                self.refused_panes.drain(..over);
            }
            // Only the named host's own report counts: another host cannot clear or forge it.
            Known::WatchReported(d) if e.actor.id == format!("host:{}", d.host) => {
                self.watches.insert(
                    format!("{}:{}:{}", d.host, e.project, d.name),
                    Watch {
                        host: d.host.clone(),
                        repo: e.project.clone(),
                        name: d.name.clone(),
                        ok: d.ok,
                        line: d.line.clone(),
                        ts,
                    },
                );
            }
            Known::WatchReported(_) => {}
            Known::LeadDeclared(_) | Known::LeadStopped(_) | Known::ProjectLead(_) => {
                self.fold_leads(e, k)
            }
            Known::WorktreeGone(d) => {
                let key = worktree_key(&d.host, &d.path);
                self.worktrees.remove(&key);
                let at = self.gone_trees.entry(key).or_insert(ts);
                *at = (*at).max(ts);
            }
            // A retire owns the tree until it ends; the first one to start keeps it (#505).
            // Only the host it names writes either: a scoped host cannot alter another's (#505).
            Known::WorktreeRetiring(d)
                if e.actor.id == format!("host:{}", d.host) && d.by == d.host =>
            {
                self.retiring
                    .entry(worktree_key(&d.host, &d.path))
                    .or_insert_with(|| RetiringTree {
                        by: d.by.clone(),
                        at: d.at,
                        agent: d.agent.clone(),
                    });
            }
            // Only the attempt that is current ends: an older end is late.
            Known::WorktreeRetireEnded(d) if e.actor.id == format!("host:{}", d.host) => {
                let key = worktree_key(&d.host, &d.path);
                if self.retiring.get(&key).is_some_and(|r| r.at == d.at) {
                    self.retiring.remove(&key);
                }
            }
            Known::WorktreeRetiring(_) | Known::WorktreeRetireEnded(_) => {}
            // Only the session it names, when it names one (#455).
            Known::AgentState(d) => {
                self.agent_state(&d.agent, d.session.as_deref(), d.state, d.bg_job, ts);
            }
            // A heartbeat of the current session only: an older session's is refused (#455).
            Known::AgentSeen(d) => {
                self.agent_state(&d.agent, Some(&d.session), d.state, None, ts);
            }
            Known::AgentRenamed(_) | Known::AgentRole(_) => self.fold_org(e, k),
            Known::AgentCleared(d) => {
                // A `/clear` keeps the life but starts a new program session.
                self.prompts.remove(&d.agent);
                self.drop_context(&d.agent, ts);
                self.forget_rings(&d.agent);
                self.note_reset(&d.agent, ts);
            }
            // A down of an older session, or of an agent that is not up, changes nothing: it
            // must not release what was given to the id since (#455, #502).
            Known::AgentDown(d) => 'down: {
                let down = Move::Down {
                    session: d.session.as_deref(),
                    went: match d.reason.as_deref() {
                        Some("agent left the pane") => Went::Left(ts),
                        Some("gone from herdr") => Went::Lost,
                        _ => Went::Closed,
                    },
                    at: ts,
                };
                // A refused down costs nothing: `workers` walks the fleet, under the hub lock.
                if !self.agents.allows(&d.agent, &down) {
                    break 'down;
                }
                let closed_pane = self.agents.get(&d.agent).and_then(|a| a.pane.clone());
                // The trees whose last worker this was start their agentless clock.
                let worked = crate::state::workers(self);
                self.agents.apply(&d.agent, down);
                if let Some(pane) = closed_pane {
                    self.close_handed_off(&d.agent, &pane);
                }
                self.end_life(&d.agent);
                // The program that was rung left: the next one has had no ring. A listing gap
                // (`gone from herdr`) is no such proof.
                if d.reason.as_deref() != Some("gone from herdr") {
                    self.forget_rings(&d.agent);
                } else {
                    // Not proof the program left, but the next one under this id holds none of it.
                    self.move_rung(&d.agent, MailEvent::Untake);
                }
                self.episode_move(&d.agent, EpisodeInput::Gone);
                self.stall_move(&d.agent, crate::stall::LadderInput::Gone);
                self.never_started_move(&d.agent, None, crate::stall::NeverStartedInput::Gone);
                self.release_tasks_of_gone(&d.agent, ts);
                let left = crate::state::workers(self);
                for (key, ids) in worked {
                    if ids.contains(&d.agent)
                        && !left.contains_key(&key)
                        && let Some(w) = self.worktrees.get_mut(&key)
                    {
                        w.orphaned = Some(ts);
                    }
                }
            }
            // Hooks of an agent that is not up (a pane-id name after a rename) are dropped (#455).
            Known::AgentSignal(d) if !self.agents.contains_key(&d.agent) => {}
            // An attempt to compact says nothing about the context of a program that fires it for
            // every retry (#651).
            Known::AgentSignal(d)
                if d.signal == "compacting" && Compaction::of(&d.program) == Compaction::After => {}
            Known::AgentSignal(d) if d.signal == "context_reset" => self.note_reset(&d.agent, ts),
            // Before the prompt it names: no word of a stop, so it ends none.
            Known::AgentSignal(d) if d.signal == "asked" => {
                let tool = d.detail.as_deref().unwrap_or_default();
                self.note_asked(&d.agent, &d.program, tool, ts);
            }
            // No word of a stop either (#2890).
            Known::AgentSignal(d) if d.signal == "sandbox" => {
                self.note_sandbox(&d.agent, d.detail.as_deref(), ts);
            }
            Known::AgentSignal(d) if d.signal == "unguarded" => self.note_unguarded(&d.agent),
            Known::AgentSignal(d) => {
                if d.signal == "permission" {
                    self.note_prompt(&d.agent, ts);
                }
                if d.signal == "prompt" {
                    self.prompt_signal(&d.agent, d.detail.is_some(), ts);
                }
                let proof = match Compaction::of(&d.program) {
                    Compaction::Before => "compacting",
                    Compaction::After => "compacted",
                };
                if d.signal == proof {
                    let c = self
                        .compactions
                        .entry(d.agent.clone())
                        .or_insert(Compactions { count: 0, last: ts });
                    c.count += 1;
                    c.last = c.last.max(ts);
                    if let Some(size) = self.context.get(&d.agent) {
                        let peak = self.compacted_peak.entry(d.agent.clone()).or_default();
                        *peak = (*peak).max(size.tokens);
                    }
                    // The typed prompt may be gone from the context (#811).
                    self.move_rung(&d.agent, MailEvent::Untake);
                }
                if d.signal == "turn_end"
                    && let Some(a) = self.agents.get(&d.agent)
                {
                    let t = self
                        .turns
                        .entry(format!("{}:{}", a.host, d.program))
                        .or_insert(ts);
                    *t = (*t).max(ts);
                }
                // A signal carries no session: an event created before this incarnation's
                // `agent.up` is a previous incarnation's hook — the event ids are ULIDs, so
                // no ts, skewed or not, can talk it into this episode.
                let (old_incarnation, run, session) = self
                    .agents
                    .get(&d.agent)
                    .map(|a| {
                        (
                            Self::ulid_ts(&e.id) < Self::ulid_ts(&a.life),
                            a.worked.unwrap_or_default(),
                            a.session.clone(),
                        )
                    })
                    .unwrap_or_default();
                if !old_incarnation {
                    self.episode_move(
                        &d.agent,
                        EpisodeInput::Signal {
                            kind: SignalKind::parse(&d.signal),
                            detail: d.detail.clone(),
                            program: d.program.clone(),
                            run,
                            session,
                            at: ts,
                        },
                    );
                }
            }
            Known::AgentStuck(_)
            | Known::ProcessHog(_)
            | Known::ProcessHung(_)
            | Known::RotateNudged(_)
            | Known::RotateStarted(_)
            | Known::RotateFailed(_) => self.fold_episodes(e, k),
            Known::GateStarted(_) | Known::GateLane(_) | Known::GateFinished(_) => {
                self.fold_gates(e, k)
            }
            Known::JobStarted(_) | Known::JobEnded(_) => {
                // The gate of the merge a job serves has started.
                if matches!(k, Known::JobStarted(_)) {
                    self.move_merge(e, MergeMove::Starts);
                }
                self.fold_jobs(e, k)
            }
            Known::RestartRequested(_) | Known::RestartResult(_) => self.fold_restarts(e, k),
            Known::AgentTools(_) => self.fold_tools(e, k),
            Known::GiveupRequested(_) | Known::GiveupResult(_) => self.fold_giveups(e, k),
            Known::AgentQuota(d) => {
                let key = worktree_key(&d.host, &d.kind);
                if let Some(q) = Quota::next(self.quotas.get(&key), d, ts) {
                    // A balance of an API key has no windows of a plan (#2876).
                    if !d.kind.starts_with("key@")
                        && let Some(w) = Windows::next(self.windows.get(&key), d)
                    {
                        self.windows.insert(key.clone(), w);
                    }
                    self.quotas.insert(key, q);
                }
            }
            // The record is the newest heartbeat only: one folded late rewinds nothing.
            Known::HostHealth(d) if self.hosts.get(&d.host).is_some_and(|h| h.ts >= ts) => {}
            Known::HostHealth(d) => {
                // A report that does not know the repositories keeps the ones reported before,
                // and the report a host sends as it starts keeps the agent count too (#1332).
                let before = self.hosts.get(&d.host);
                let known = !d.repos.is_empty() || d.claude_untrusted.is_some();
                let (repos, claude_untrusted) = match before {
                    Some(h) if !known => (h.repos.clone(), h.claude_untrusted.clone()),
                    _ => (d.repos.clone(), d.claude_untrusted.clone()),
                };
                let starting = !known && d.disk.is_none() && d.stats.is_none();
                let mux_down = mux_down(d, &e.project);
                let away = away(d);
                let no_check = no_check(d);
                let agents = match before {
                    Some(h) if starting => h.agents,
                    _ => d.agents,
                };
                // A breakdown left out is the one of that `breakdown_at` reported before (#1526).
                let mut disk = d.disk.clone();
                if let Some(new) = &mut disk
                    && new.breakdown.is_empty()
                    && new.breakdown_at.is_some()
                    && let Some(old) = before.and_then(|h| h.disk.as_ref())
                    && old.breakdown_at == new.breakdown_at
                {
                    new.breakdown = old.breakdown.clone();
                }
                // Only a host that says anything of it changes what is known of its repositories.
                if let Some(apart) = &d.numbers_apart {
                    for repo in &d.repos {
                        let key = repo.to_ascii_lowercase();
                        if apart.iter().any(|a| a.eq_ignore_ascii_case(repo)) {
                            self.numbers_apart.insert(key);
                        } else {
                            self.numbers_apart.remove(&key);
                        }
                    }
                }
                self.hosts.insert(
                    d.host.clone(),
                    Host {
                        disk_free: d.disk_free,
                        disk_total: d.disk_total,
                        agents,
                        machine: d.machine.clone(),
                        disk,
                        repos,
                        mux_down,
                        away,
                        no_check,
                        claude_untrusted,
                        commit: d.commit.clone(),
                        behind_since: d.behind_since,
                        held: d.held.clone(),
                        renames: d.renames == Some(true),
                        succeeds: d.succeeds == Some(true),
                        gives: d.gives == Some(true),
                        scanned_at: d.scanned_at,
                        heavy_running: d.heavy_running,
                        heavy: d.heavy.clone(),
                        homebrew: d.homebrew == Some(true),
                        session: e.project.clone(),
                        with_cleanup: d
                            .with_cleanup
                            .clone()
                            .or_else(|| before.map(|h| h.with_cleanup.clone()))
                            .unwrap_or_default(),
                        rotate_refused: (d.rotate_refused.iter().flatten())
                            .map(|r| RefusedLead {
                                agent: r.agent.clone(),
                                why: r.why.clone(),
                            })
                            .collect(),
                        programs: match &d.programs {
                            Some(listed) => listed
                                .iter()
                                .map(|p| KnownProgram {
                                    kind: p.kind.clone(),
                                    source: p.source.clone(),
                                })
                                .collect(),
                            None => before.map(|h| h.programs.clone()).unwrap_or_default(),
                        },
                        ts,
                        started: d
                            .stats
                            .as_ref()
                            .map(|s| ts - chrono::Duration::seconds(s.uptime_s as i64)),
                    },
                );
            }
            Known::TaskRenamed(d) => {
                if let Some(id) = &e.task
                    && self.refuses_task_rename(e).is_none()
                {
                    if let Some(title) = &d.title
                        && let Some(t) = self.tasks.get_mut(id)
                    {
                        t.title = title.clone();
                    }
                    if let Some(to) = d.to.as_deref().filter(|to| to != id) {
                        self.forget_record_by_id(id);
                        // Refused above when the state does not read back.
                        let _ = self.rename(id, to);
                    }
                }
            }
            Known::TaskCreated(_)
            | Known::TaskAssigned(_)
            | Known::TaskUnassigned(_)
            | Known::TaskState(_)
            | Known::DepAdded(_)
            | Known::DepRemoved(_)
            | Known::BlockerRaised(_)
            | Known::BlockerResolved(_)
            | Known::Handoff(_)
            | Known::TaskRecord(_)
            | Known::TaskDue(_)
            | Known::TaskLinked(_) => self.fold_tasks(e, k),
            Known::AskRaised(_)
            | Known::AskAnswered(_)
            | Known::AskWithdrawn(_)
            | Known::AnswerHeld(_)
            | Known::AnswerUndone(_)
            | Known::DecisionClaimed(_) => self.fold_asks(e, k),
            Known::MsgSent(d) => {
                if e.actor.kind == ActorKind::Hub
                    && d.kind == STILL_WAITING
                    && e.re.is_none()
                    && let Some(task) = &e.task
                {
                    self.note_due_ring(task, &d.to, ts);
                }
                if e.actor.kind == ActorKind::Host {
                    self.note_cards(d);
                    self.note_asks_told(&d.reference);
                    self.note_trust_told(d);
                }
                if e.actor.kind == ActorKind::Human
                    && d.kind == "DECIDE"
                    && let Some(re) = &e.re
                {
                    self.note_claim_told(re, &d.to);
                }
                if d.kind == "HANDOFF?"
                    && let Some((target, _)) = self.spawn_entry_of(&d.reference)
                {
                    let target = target.clone();
                    let input = crate::handoff::Input::Suggest { at: ts };
                    if let Some(sp) = self.spawns.get_mut(&target)
                        && let Some(next) = crate::handoff::next(&sp.handoff, &input)
                    {
                        sp.handoff = next;
                    }
                }
                if let Some(ask) = self.ask_carried(&e.actor.id, d) {
                    self.move_reminder(ask, &ReminderMove::Carried { tell: &e.id });
                }
                let to = self.recipient(&d.to).unwrap_or(&d.to).to_string();
                if e.actor.id != to {
                    self.note_changes_told(&to, &d.kind, ts);
                }
                if matches!(e.actor.kind, ActorKind::Agent | ActorKind::Human)
                    && e.actor.id != to
                    && self.agents.contains_key(&to)
                    // A group letter is new work only from its lead.
                    && (d.group.is_none() || self.is_lead_of(&e.actor.id, &to))
                {
                    if self.is_lead_of(&e.actor.id, &to)
                        || self.chain(&to).contains(&e.actor.id.as_str())
                    {
                        self.lead_told.insert(to.clone(), ts);
                    }
                    if self.above(&e.actor.id, &to)
                        && matches!(
                            crate::event::TellKind::parse(&d.kind),
                            crate::event::TellKind::Go
                                | crate::event::TellKind::Fix
                                | crate::event::TellKind::Ask
                                | crate::event::TellKind::Review
                        )
                    {
                        self.lead_work.insert(to.clone(), ts);
                    }
                    if crate::event::TellKind::parse(&d.kind).asks() {
                        self.asked.insert(to.clone(), ts);
                    }
                    self.note_closing(&e.id, &e.actor.id, &to, &d.kind, ts);
                    self.told.insert(to, ts);
                }
                // A queue's `SPAWN-FAILED` tell (`re` = the entry, from its host) is what marks
                // `Left` told.
                if d.kind == "SPAWN-FAILED"
                    && e.actor.kind == ActorKind::Host
                    && let Some(re) = &e.re
                    && let Some(q) = self.queued.get_mut(re)
                    && e.actor.id == format!("host:{}", q.request.host)
                    && let Some(p) = crate::queued::next(&q.phase, &crate::queued::Move::Told)
                {
                    q.phase = p;
                }
                // A tell from before tells named their entry: it covers the close that follows.
                if d.kind == "SPAWN-FAILED" && e.actor.kind == ActorKind::Host && e.re.is_none() {
                    for q in self.queued.values_mut() {
                        if q.phase.open()
                            && q.request.target == d.reference
                            && e.actor.id == format!("host:{}", q.request.host)
                        {
                            q.tell_sent = true;
                        }
                    }
                }
                match e.actor.kind {
                    ActorKind::Agent => {
                        let window = crate::state::LOOP_WINDOW;
                        self.recent_tells.retain(|t| ts - t.ts <= window);
                        if self.recent_tells.len() >= MAX_RECENT_TELLS {
                            self.recent_tells.remove(0);
                        }
                        self.recent_tells.push(RecentTell {
                            from: e.actor.id.clone(),
                            to: self.recipient(&d.to).unwrap_or(&d.to).to_string(),
                            kind: d.kind.clone(),
                            reference: d.reference.clone(),
                            text: d.text.clone(),
                            ts,
                        });
                        if d.kind == "READY" && self.agents.contains_key(&e.actor.id) {
                            self.delivered
                                .entry(e.actor.id.clone())
                                .or_insert(Delivered {
                                    what: format!("READY {}", d.reference),
                                    since: ts,
                                });
                        }
                        if self.agents.contains_key(&e.actor.id) {
                            self.reports.insert(
                                e.actor.id.clone(),
                                Report {
                                    kind: d.kind.clone(),
                                    reference: d.reference.clone(),
                                    text: d.text.clone(),
                                    since: ts,
                                },
                            );
                        }
                        // One asked of another hub waits in `peer_tells`, not on a lead here.
                        if d.kind == "BLOCKED"
                            && self.agents.contains_key(&e.actor.id)
                            && crate::agent_id::peer_of(&d.to).is_none()
                        {
                            self.waiting.insert(
                                e.actor.id.clone(),
                                Waiting {
                                    id: e.id.clone(),
                                    to: d.to.clone(),
                                    kind: d.kind.clone(),
                                    text: d.text.clone(),
                                    since: ts,
                                    rung: false,
                                },
                            );
                        }
                        // Any tell from the lead to the waiting agent is the answer, unless
                        // it was written before the question.
                        let from = e.actor.id.as_str();
                        if self.waiting.get(&d.to).is_some_and(|w| {
                            ts > w.since && (w.to == from || self.recipient(&w.to) == Some(from))
                        }) {
                            self.waiting.remove(&d.to);
                        }
                    }
                    ActorKind::Host
                        if d.kind == "BLOCKED" && d.reference.starts_with(TRUST_REF) =>
                    {
                        // `review-trust@<host> <repo> <pr slug>#<pr>`, told by that host only.
                        let mut f = d.reference.split_once('@').map_or("", |x| x.1).split(' ');
                        if let (Some(host), Some(repo), Some(pr)) = (f.next(), f.next(), f.next())
                            && e.actor.id == format!("host:{host}")
                        {
                            self.review_trust.insert(
                                format!("{host} {}", pr.to_ascii_lowercase()),
                                ReviewTrust {
                                    host: host.into(),
                                    repo: repo.into(),
                                    pr: pr.into(),
                                    since: ts,
                                },
                            );
                        }
                    }
                    ActorKind::Host if d.kind == STILL_WAITING => {
                        if let Some(re) = &e.re {
                            self.ask_rang(re, &d.to, &e.id, ts);
                        }
                        if let Some(w) = self
                            .waiting
                            .values_mut()
                            .find(|w| Some(&w.id) == e.re.as_ref())
                        {
                            w.rung = true;
                        }
                    }
                    // The hub's own word that a rest on purpose ended is a ring too (#2576).
                    ActorKind::Host | ActorKind::Hub
                        if ["IDLE", "HELD", "UNMANAGED", "WAKE"].contains(&d.kind.as_str()) =>
                    {
                        self.host_ring(d, &e.id, e.re.as_deref(), ts);
                    }
                    ActorKind::Host
                        if [
                            "HUNG",
                            "STALLED",
                            "ESCALATED",
                            "QUOTA",
                            "SPAWN-FAILED",
                            "NEVER_STARTED",
                        ]
                        .contains(&d.kind.as_str()) =>
                    {
                        self.host_stall_notice(&e.actor.id, &e.id, d, e.re.as_deref(), ts);
                    }
                    _ => {}
                }
                // A host's coordinator digest moves every tell it names into `digested`: the
                // recipient sees the digest alone, and reading it below acks them all. A digest
                // whose tells are all gone already (a host's view lagging) is dropped.
                if d.kind == TELL_DIGEST && e.actor.kind == ActorKind::Host {
                    let mut open = false;
                    for id in &d.closes {
                        // A digest never holds a digest: reading the outer one would leave
                        // the inner one's tells behind.
                        if self.mail.get(id).is_some_and(|m| m.msg.kind == TELL_DIGEST) {
                            continue;
                        }
                        open |= self.move_mail(id, MailEvent::Digest { digest: &e.id });
                    }
                    if !open {
                        return;
                    }
                }
                // A host's dead letter takes the tell it names (`re`) off the recipient's queue.
                // One for a tell already read or handed over (a host's view lagging) is dropped.
                // A digest hands over every tell in `closes`.
                if d.kind == DEADLETTER && e.actor.kind == ActorKind::Host {
                    let mut open = false;
                    for id in e.re.iter().chain(&d.closes) {
                        let letter = MailEvent::DeadLetter {
                            letter: &e.id,
                            at: ts,
                        };
                        // A digest handed over takes the tells it stands for with it.
                        if self.move_mail(id, letter) {
                            open = true;
                            for batched in self.batched(id) {
                                self.move_mail(&batched, letter);
                            }
                        }
                    }
                    if !open {
                        return;
                    }
                }
                // A host's `UNREAD` marks the tell it names as handed back, which stays queued. One
                // for a tell no longer queued (a host's view lagging) is dropped.
                if d.kind == UNREAD && e.actor.kind == ActorKind::Host {
                    let queued: Vec<String> =
                        e.re.iter()
                            .chain(&d.closes)
                            .filter(|id| {
                                !self.escalated.contains(*id)
                                    && self.mail.get(*id).is_some_and(Mail::queued)
                            })
                            .cloned()
                            .collect();
                    if queued.is_empty() {
                        return;
                    }
                    self.escalated.extend(queued);
                }
                self.peer_sent(e, d, ts);
                self.owed_sent(e, d, ts);
                // A tell to the board answers a task there (#1902), and one to another hub is
                // that hub's to ring (#2570); no host here rings either.
                if d.to != crate::event::BOARD_ACTOR && crate::agent_id::peer_of(&d.to).is_none() {
                    self.mail.entry(e.id.clone()).or_insert_with(|| {
                        Mail::sent(Msg {
                            from: e.actor.id.clone(),
                            to: d.to.clone(),
                            kind: d.kind.clone(),
                            reference: d.reference.clone(),
                            text: d.text.clone(),
                            since: ts,
                        })
                    });
                }
            }
            Known::MsgDelivered(d) => {
                if let Some(re) = &e.re {
                    self.peer_receipt(re, &e.actor, ts, d.attempts != Some(0), false);
                    // Only the recipient's host rings it: a `msg.delivered` from another host, or for
                    // an earlier holder of its role, is refused.
                    // One naming a session needs that agent up, in that session.
                    let current = d.session.as_ref().is_none_or(|s| {
                        self.agents
                            .get(&d.to)
                            .is_some_and(|a| a.session.is_empty() || a.session == *s)
                    });
                    // A vacant role has no recipient: nobody's ring counts.
                    let from_host = self.mail.get(re).is_none_or(|m| {
                        self.recipient(&m.msg.to).is_some_and(|to| {
                            current
                                && to == d.to
                                && agent_host(to).is_none_or(|h| {
                                    e.actor.kind == ActorKind::Host
                                        && e.actor.id == format!("host:{h}")
                                })
                        })
                    });
                    // Only a ring that asked for an ack leaves the tell unread: one older than the ack
                    // (an upgrade folding its log) never comes back. `attempts: 0` closes a stale
                    // report unrung: nothing was shown, nothing to read. For an `FYI` it is the
                    // recipient host's drop of informational mail to a gone agent, delivered or not.
                    // #456: the same word closes a quiet tell that is dead anyway — `moot`, its
                    // task ended, or expired — the recipient's host's word for either, and the
                    // coordinator host's for an expired one, the recipient's being possibly gone.
                    // An older binary folds it as a ring that showed nothing: no wire shape
                    // changes, and the tell simply relays there as it did before.
                    let from_coordinator = e.actor.kind == ActorKind::Host
                        && e.actor
                            .id
                            .strip_prefix("host:")
                            .is_some_and(|h| self.coordinator_on(h));
                    let drop_unrung = d.attempts == Some(0)
                        && self.mail.get(re).is_some_and(|m| {
                            m.msg.kind == "FYI" && from_host
                                || quiet_kind(&m.msg.kind)
                                    && (from_host && (m.msg.expired(ts) || self.moot(&m.msg))
                                        || from_coordinator && m.msg.expired(ts))
                                // a host's status line drops unrung when it expires (#1162)
                                || m.msg.silent() && m.msg.expired(ts) && (from_host || from_coordinator)
                                || m.msg.kind == crate::event::TellKind::Card.wire()
                                    && m.msg.expired(ts)
                                    && (from_host || from_coordinator)
                        });
                    if drop_unrung {
                        self.unmark_dead_card(re);
                        self.move_mail(re, MailEvent::Drop { at: ts });
                    } else {
                        let shown = d.ack && d.attempts != Some(0);
                        self.move_mail(
                            re,
                            MailEvent::Ring {
                                at: ts,
                                shown,
                                taken: d.taken && self.ring_holds(&d.to, d.rung.unwrap_or(ts)),
                                from_host,
                                to: &d.to,
                            },
                        );
                    }
                    if from_host {
                        self.answer_taken(re, ts);
                        if d.attempts != Some(0) {
                            // A `WAKE` to the coordinator may arrive in its digest.
                            let working = d.observed == AgentState::Working;
                            self.wake_move(WakeEvent::Delivered {
                                id: re,
                                at: ts,
                                working,
                            });
                            self.stall_delivered(re, &d.to, ts);
                            for batched in self.batched(re) {
                                self.wake_move(WakeEvent::Delivered {
                                    id: &batched,
                                    at: ts,
                                    working,
                                });
                                self.stall_delivered(&batched, &d.to, ts);
                            }
                        }
                    }
                }
            }
            // Only the recipient's own read counts: the agent `to` names, or holds as a role.
            Known::MsgRead(_) => {
                // A read got somewhere (#2891).
                self.prompts.remove(&e.actor.id);
                if let Some(re) = &e.re {
                    self.peer_receipt(re, &e.actor, ts, true, true);
                }
                if let Some(re) = &e.re
                    && let Some(m) = self.mail.get(re).map(|m| &m.msg)
                    && (m.to == e.actor.id || self.recipient(&m.to) == Some(e.actor.id.as_str()))
                {
                    let digest = m.kind == TELL_DIGEST;
                    let read = MailEvent::Read {
                        by: &e.actor.id,
                        at: ts,
                    };
                    if self.move_mail(re, read) {
                        // An answer read before any ring is picked up all the same (#1350).
                        self.answer_taken(re, ts);
                        if digest {
                            for id in self.batched(re) {
                                self.move_mail(&id, read);
                            }
                        }
                        if self
                            .agents
                            .get(&e.actor.id)
                            .is_some_and(|a| a.state == AgentState::Working)
                            && !self.deaf_flip(&e.actor.id)
                        {
                            self.stall_move(
                                &e.actor.id,
                                crate::stall::LadderInput::Reset { at: ts },
                            );
                        }
                    }
                }
            }
            Known::SpawnRequested(_)
            | Known::SpawnQueued(_)
            | Known::SpawnUnqueued(_)
            | Known::SpawnRetry(_)
            | Known::SpawnStarted(_)
            | Known::SpawnResult(_)
            | Known::AgentAdopted(_) => self.fold_spawns(e, k),
            // Only its own host may report or clear these: they are kill proof (#506).
            Known::AgentUnmanaged(crate::event::AgentUnmanaged { host, .. })
            | Known::ProcessOrphaned(crate::event::ProcessOrphaned { host, .. })
                if e.actor.kind != crate::event::ActorKind::Host
                    || e.actor.id != format!("host:{host}") => {}
            Known::AgentUnmanaged(d) => {
                let key = format!("{}:{}", d.host, d.pid);
                match &d.program {
                    Some(program) => {
                        // A report older than the record — a spool's late replay — is an
                        // older attempt's event changing the state: refused.
                        if !self
                            .unmanaged
                            .get(&key)
                            .is_some_and(|u| u.ts.is_some_and(|t| ts < t))
                        {
                            self.unmanaged.insert(
                                key,
                                Unmanaged {
                                    host: d.host.clone(),
                                    pid: d.pid,
                                    program: program.clone(),
                                    cwd: d.cwd.clone(),
                                    since: d.since.unwrap_or(ts),
                                    started: d.started,
                                    ts: Some(ts),
                                },
                            );
                        }
                    }
                    None => {
                        // A clear names the start of the process it reports gone — one
                        // naming another start is a dead process's, not this record's,
                        // and the reused pid's record stays. A record that cannot name
                        // its start cannot disprove it is that attempt, and an older
                        // binary's clear names nothing: both still clear, as always.
                        if d.started.is_none()
                            || self
                                .unmanaged
                                .get(&key)
                                .is_some_and(|u| u.started.is_none() || u.started == d.started)
                        {
                            self.unmanaged.remove(&key);
                        }
                    }
                }
            }
            Known::ProcessOrphaned(d) => {
                if d.why.is_some() {
                    self.end_expired_keep_for_proof(&d.host, d.pid, d.started, ts);
                }
                self.write_proof(
                    &d.host,
                    d.pid,
                    ProofWrite::Scan {
                        started: d.started,
                        cwd: d.cwd.clone(),
                        why: d.why.clone(),
                        since: d.since,
                        at: ts,
                    },
                );
            }
            Known::SweepKept(_) => self.fold_sweeps(e, k),
            Known::RedDismissed(_) => self.fold_ci(e, k),
            // The state keeps nothing of it: `freed::Tally` reads it off the log.
            Known::DiskFreed(_) => {}
            // Likewise: `assess::records` reads it off the log.
            Known::TaskAssessed(_) => {}
            Known::TokensUsed(_) => self.fold_tokens(e, k),
            Known::ProcessService(_) | Known::ProcessUnkept(_) | Known::ProcessKept(_) => {
                self.fold_proofs(e, k)
            }
            // A killed tree: the killing agent's own record, from its own host only; a later
            // record of a key replaces it (a reused pid).
            Known::ProcessKilled(d) => {
                if e.actor.kind == crate::event::ActorKind::Agent
                    && agent_host(&e.actor.id) == Some(d.host.as_str())
                {
                    for p in &d.pids {
                        self.killed.insert(
                            format!("{}:{}", d.host, p.pid),
                            KilledProc {
                                agent: e.actor.id.clone(),
                                started: p.started,
                                since: ts,
                            },
                        );
                    }
                    while self.killed.len() > MAX_KILLED {
                        let Some(old) = self
                            .killed
                            .iter()
                            .min_by_key(|(_, k)| k.since)
                            .map(|(key, _)| key.clone())
                        else {
                            break;
                        };
                        self.killed.remove(&old);
                    }
                }
            }
            Known::TreeClaim(_) => self.fold_retire(e, k),
            Known::GoalWorkflow(_)
            | Known::GoalRoundAsked(_)
            | Known::GoalRoundAnswered(_)
            | Known::GoalSummedUp(_)
            | Known::GoalUnderstood(_)
            | Known::GoalStage(_)
            | Known::GoalPaused(_)
            | Known::GoalResumed(_)
            | Known::GoalNoQuestions(_)
            | Known::GoalCreated(_)
            | Known::GoalChanged(_)
            | Known::GoalChangeProposed(_)
            | Known::GoalChangeAccepted(_)
            | Known::GoalChangeRefused(_)
            | Known::GoalAccepted(_)
            | Known::GoalGiven(_)
            | Known::GoalConfirmed(_)
            | Known::GoalMoved(_)
            | Known::GoalSaid(_)
            | Known::GoalWaitAdded(_)
            | Known::GoalWaitEnded(_)
            | Known::GoalCloseProposed(_)
            | Known::GoalReturned(_)
            | Known::GoalClosed(_)
            | Known::GoalReopened(_)
            | Known::TaskGoalSet(_)
            | Known::TaskLooked(_)
            | Known::GoalOrdered(_)
            | Known::TaskOrdered(_)
            | Known::GoalChecked(_)
            | Known::GoalLinked(_)
            | Known::ProjectOrdered(_) => self.fold_goals(e, k),
            Known::ProposalMade(_)
            | Known::ProposalAccepted(_)
            | Known::ProposalDeclined(_)
            | Known::ProposalEnded(_) => self.fold_proposals(e, k),
            // Decisions and what was said would grow the state for ever: they are read off the
            // log.
            Known::SaidKept(_)
            | Known::JournalNoted(_)
            | Known::AnswerMarked(_)
            | Known::DecisionNoted(_)
            | Known::DecisionStruck(_)
            | Known::DecisionRestored(_) => {}
            // A detached group: the agent it names records it, from its own host only —
            // an agent must not write another host's pids — and a key another agent
            // holds is never stolen. Only its host clears it (the leader is gone or its
            // pid was reused).
            Known::ProcessDetached(d) => {
                let key = format!("{}:{}", d.host, d.pid);
                match d.started {
                    // An event older than the record — a spool's late replay — is refused:
                    // a stale set must not rewind a reused pid's record.
                    Some(started)
                        if e.actor.kind == crate::event::ActorKind::Agent
                            && e.actor.id == d.agent
                            && agent_host(&d.agent) == Some(d.host.as_str())
                            && self
                                .detached
                                .get(&key)
                                .is_none_or(|x| x.agent == d.agent && ts >= x.since) =>
                    {
                        // A repeat of the same job keeps the host's check.
                        let confirmed = self
                            .detached
                            .get(&key)
                            .is_some_and(|x| x.confirmed && x.started == started);
                        self.detached.insert(
                            key,
                            Detached {
                                host: d.host.clone(),
                                pid: d.pid,
                                agent: d.agent.clone(),
                                cmd: d.cmd.as_ref().map(ShortCmd::to_string),
                                started,
                                since: ts,
                                confirmed,
                                sid: d.sid,
                            },
                        );
                        // A repeat of a confirmed job keeps its session; a new record owns none
                        // until the host confirms it (#483).
                        if confirmed {
                            self.join_session(&d.host, &d.agent, d.pid, d.sid, started);
                        }
                    }
                    // The host's check of a record (#483): only its host, only the record's own
                    // agent and start.
                    Some(started)
                        if d.confirmed
                            && e.actor.kind == crate::event::ActorKind::Host
                            && e.actor.id == format!("host:{}", d.host) =>
                    {
                        if let Some(x) = self
                            .detached
                            .get_mut(&key)
                            .filter(|x| x.agent == d.agent && x.started == started && ts >= x.since)
                        {
                            x.confirmed = true;
                            let sid = x.sid;
                            self.join_session(&d.host, &d.agent, d.pid, sid, started);
                        }
                    }
                    None if e.actor.kind == crate::event::ActorKind::Host
                        && e.actor.id == format!("host:{}", d.host) =>
                    {
                        // With `sid`: the session ended (#470), which names no group (#477).
                        match d.sid {
                            Some(sid) => {
                                let skey = format!("{}:{sid}", d.host);
                                let ended = self.job_sessions.remove(&skey);
                                // The host saw the session end or its number reused: a group
                                // record that leads it and started after it is the new session
                                // (#477), whoever's. One the host has not confirmed is its
                                // writer's word (#483): its confirmation joins it later.
                                if let Some(new) = self
                                    .detached
                                    .get(&skey)
                                    .filter(|g| g.owns())
                                    .filter(|g| ended.is_none_or(|j| g.started > j.started))
                                {
                                    self.job_sessions.insert(
                                        skey,
                                        JobSession {
                                            agent: new.agent.clone(),
                                            started: new.started,
                                        },
                                    );
                                }
                            }
                            None => {
                                // The clear is refused when the record is newer: a
                                // spool's late replay must not take a reused pid's.
                                if self.detached.get(&key).is_none_or(|x| ts >= x.since) {
                                    self.detached.remove(&key);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Known::RetireRequested(d) => 'ask: {
                // A rule asks from a snapshot: not of an agent that works or has worked since,
                // and not while an earlier ask of its still runs. The evidence that moved the
                // host to ask is not re-judged here: the review lifecycle may have moved on.
                let duplicate = self
                    .retires
                    .values()
                    .any(|r| r.open() && r.request.agent == d.agent && r.request.rule == d.rule);
                let stale_idle = self.agents.get(&d.agent).is_none_or(|a| {
                    a.state == AgentState::Working || !a.is_stretch(e.re.as_deref())
                });
                let refuse = match d.rule.as_deref() {
                    Some(
                        crate::state::AUTO_RETIRE_RULE
                        | crate::state::TASK_ENDED_RULE
                        | crate::state::RECORDED_RETIRE_RULE,
                    ) => stale_idle || duplicate,
                    _ => false,
                };
                if refuse {
                    break 'ask;
                }
                let life = self.agents.get(&d.agent).map(|a| a.life.clone());
                let mut asked =
                    Retire::requested(d.clone(), e.actor.id.clone(), e.project.clone(), ts, life);
                // `re` also carries other things; a card only when it is a retire's (#2674).
                asked.card = e.re.clone().filter(|re| self.is_retire_card(re, &d.agent));
                self.retires.insert(e.id.clone(), asked);
            }
            Known::RetireResult(d) => {
                let release =
                    e.re.as_ref()
                        .and_then(|re| self.retires.get_mut(re))
                        .is_some_and(|r| {
                            let respawned = respawned(&self.spawns, &r.request.agent, r.since);
                            r.answer(&e.actor.id, d, respawned) && r.removed()
                        });
                if release {
                    self.agents.apply(&d.agent, Move::Settle);
                    self.release_tasks_of(&d.agent, ts, true);
                    let keys: Vec<String> = self
                        .proofs
                        .iter()
                        .filter_map(|(key, p)| {
                            p.kept().filter(|k| k.agent == d.agent).map(|_| key.clone())
                        })
                        .collect();
                    for key in keys {
                        if let Some(p) = self.proofs.get(&key) {
                            let (host, pid) = (p.host.clone(), p.pid);
                            self.write_proof(
                                &host,
                                pid,
                                ProofWrite::EndKeep {
                                    started: None,
                                    at: ts,
                                },
                            );
                        }
                    }
                }
            }
            Known::TreesRequested(d) => {
                self.sweeps.insert(
                    e.id.clone(),
                    Sweep::requested(d.clone(), e.actor.id.clone(), e.re.clone(), ts),
                );
            }
            // Only the host it names may answer, and only once.
            Known::TreesResult(d) => {
                if let Some(re) = &e.re
                    && let Some(w) = self.sweeps.get_mut(re)
                    && let Some(phase) = w.next(&e.actor.id, d)
                {
                    w.phase = phase;
                }
            }
            Known::MergeRequested(d) => {
                self.merges.insert(
                    e.id.clone(),
                    Merge {
                        request: d.clone(),
                        by: e.actor.id.clone(),
                        project: e.project.clone(),
                        result: None,
                        run: MergeRun::default(),
                        since: ts,
                    },
                );
            }
            Known::MergeWaiting(d) => self.move_merge(e, MergeMove::Waits(&d.why)),
            Known::MergeStarted(_) => self.move_merge(e, MergeMove::Starts),
            // Only the host it names may answer, and only once.
            Known::MergeResult(d) => self.move_merge(e, MergeMove::Answered(d)),
            // `merge.done` ends the PR lifecycle in `apply_pr_lifecycle`; no flat slots remain
            // for a late verdict or READY to resurrect.
            Known::MergeDone(_) => {}
            Known::MergeBatch(_) => self.fold_batches(e, k),
            // The canonical lifecycle owns the verdict slot and its ordering. `refused` is
            // judged here because the writer rules read roles, implementer and reviewer spawns.
            Known::ReviewVerdict(_) => {}
            Known::UpdateRequested(d) => {
                self.updates.insert(
                    e.id.clone(),
                    Update {
                        by: e.actor.id.clone(),
                        since: ts,
                        host: d.host.clone(),
                        target: d.target.clone(),
                        results: BTreeMap::new(),
                    },
                );
            }
            // Only the host it names may answer for it, and only once.
            Known::UpdateResult(d) => {
                if e.actor.id == format!("host:{}", d.host)
                    && let Some(re) = &e.re
                    && let Some(u) = self.updates.get_mut(re)
                    && u.host.as_deref().is_none_or(|asked| asked == d.host)
                {
                    let from = u.results.get(&d.host).cloned().unwrap_or(HostUpdate::Asked);
                    if let Some(to) = from.next(d) {
                        u.results.insert(d.host.clone(), to);
                    }
                }
            }
            Known::SweepRequested(d) => {
                self.disk_sweeps.insert(
                    e.id.clone(),
                    DiskSweep {
                        by: e.actor.id.clone(),
                        since: ts,
                        host: d.host.clone(),
                        results: BTreeMap::new(),
                    },
                );
            }
            // Only the host it names may answer for it, and only once.
            Known::SweepResult(d) => {
                if e.actor.id == format!("host:{}", d.host)
                    && let Some(re) = &e.re
                    && let Some(u) = self.disk_sweeps.get_mut(re)
                    && u.host.as_deref().is_none_or(|asked| asked == d.host)
                {
                    u.results.entry(d.host.clone()).or_insert_with(|| d.clone());
                }
            }
            // The lifecycle fold carries review reports; no flat state keeps one.
            Known::ReviewPosted(_) | Known::ReviewHandoff(_) | Known::ReviewerNamed(_) => {}
            // Only the rotating coordinator's own session-and-attempt report, or its host's,
            // counts. A legacy report without either is ambiguous by design — it can be the late
            // report of an old incarnation — so the fold leaves it in the log but changes no
            // rotation state.
            Known::PrState(d) => {
                self.goals_hear(Heard::Pr(d, ts));
                self.ci_observed(d, ts);
                let key = Self::verdict_key(&d.repo, d.pr);
                // A late older observation, or a move GitHub never makes, is refused.
                if self.takes_pr_state(d, ts) {
                    self.pr_states.insert(
                        key,
                        PrObserved {
                            state: d.clone(),
                            by: e.actor.id.clone(),
                            at: ts,
                        },
                    );
                }
            }
        }
        self.goals_hear(Heard::Event(e, k));
        self.apply_pr_lifecycle(e, k, agent_down_counted);
        self.apply_leads(e, k, agent_down_counted, retire_was);
        self.follow_given(e, k);
        self.ci_told(e, k);
        self.mark_finished(k, e.ts);
        self.tidy_orders();
        // A held trust refusal goes when its host's health stops listing the repository, or
        // its PR is merged or closed (#585).
        let (hosts, prs) = (&self.hosts, &self.pr_states);
        self.review_trust.retain(|_, r| {
            let trusted = hosts.get(&r.host).is_some_and(|h| {
                h.ts > r.since
                    && h.claude_untrusted
                        .as_ref()
                        .is_some_and(|u| !u.contains(&r.repo))
            });
            let done = r.pr.rsplit_once('#').is_some_and(|(repo, n)| {
                n.parse().ok().is_some_and(|n| {
                    prs.get(&Self::verdict_key(repo, n)).is_some_and(|o| {
                        matches!(
                            o.state.state,
                            crate::event::PrPhase::Merged | crate::event::PrPhase::Closed
                        )
                    })
                })
            });
            !trusted && !done
        });
        // A failure is kept while its host still runs the commit it failed on: its host asks
        // again only a few times (`update::settled`), and `doctor` reports it until then. That is
        // the newest update the host answered, and only if that answer failed: a later success
        // (even "already current") clears it, as in `doctor`.
        let mut newest: BTreeMap<&str, (DateTime<Utc>, &str, &HostUpdate)> = BTreeMap::new();
        for (id, u) in &self.updates {
            for (h, r) in &u.results {
                if newest.get(h.as_str()).is_none_or(|(t, _, _)| u.since > *t) {
                    newest.insert(h, (u.since, id, r));
                }
            }
        }
        let keep: HashSet<String> = newest
            .iter()
            .filter(|(h, (_, _, r))| {
                r.failed_on().is_some()
                    && self
                        .hosts
                        .get(**h)
                        .is_some_and(|x| x.commit.as_deref() == r.failed_on())
            })
            .map(|(_, (_, id, _))| id.to_string())
            .collect();
        self.updates
            .retain(|id, u| e.ts - u.since <= UPDATE_KEPT || keep.contains(id));
        self.disk_sweeps
            .retain(|_, u| e.ts - u.since <= UPDATE_KEPT);
        let gone = self.asks_to_forget(e.ts);
        for id in &gone {
            self.asks.remove(id);
        }
        self.gone_trees.retain(|_, at| e.ts - *at <= UPDATE_KEPT);
        self.prune_mail(e.ts);
        self.prune_peer_tells(e.ts);
        self.prune_given(e.ts);
        let mail = &self.mail;
        self.escalated
            .retain(|id| mail.get(id).is_some_and(Mail::queued));
        self.agents.expire(e.ts);
        self.hogs.retain(|_, h| e.ts - h.ts <= HOG_KEPT);
        self.detached.retain(|_, d| e.ts - d.since <= DETACHED_KEPT);
        self.proofs.retain(|_, p| {
            !matches!(p.state, crate::proof::ProofState::Unproved { .. })
                || e.ts - p.at <= PROOF_TOMBSTONE_KEPT
        });
        let expired: Vec<(String, u32)> = self
            .kepts()
            .filter(|k| k.until.is_some_and(|u| u <= e.ts))
            .map(|k| (k.host.clone(), k.pid))
            .collect();
        for (host, pid) in expired {
            self.write_proof(
                &host,
                pid,
                ProofWrite::EndKeep {
                    started: None,
                    at: e.ts,
                },
            );
        }
        // The reducer has no clock: a spawn is pruned once a later event's `ts` is more than
        // SPAWN_KEPT past its answer (or its request, when it was never answered) — but never
        // while its agent is still up, so cap counting cannot lose sight of it.
        self.retires.retain(|_, r| e.ts - r.since <= SPAWN_KEPT);
        // An alias lives while its target is known: up, away (24 h), or a task (#711).
        let (agents, tasks) = (&self.agents, &self.tasks);
        self.renamed.retain(|_, now| {
            agents.contains_key(now) || agents.away_since(now).is_some() || tasks.contains_key(now)
        });
        // An answered-ok merge can be only issued to a queue. Its request is the terminal
        // watcher's evidence for as long as the PR lifecycle is open, however long the queue
        // or a host outage lasts; once `merge.done` ends the lifecycle the record prunes.
        let prs = &self.prs;
        self.merges.retain(|_, m| {
            e.ts - m.since <= SPAWN_KEPT
                || (m.result.as_ref().is_some_and(|r| r.ok)
                    && matches!(
                        prs.get(&Self::verdict_key(&m.request.repo, m.request.pr)),
                        Some(crate::pr_lifecycle::PrLifecycle::Open(_))
                    ))
        });
        self.sweeps.retain(|_, w| e.ts - w.since <= SPAWN_KEPT);
        let gone: Vec<String> = (self.context.keys())
            .filter(|id| !self.agents.contains_key(id))
            .cloned()
            .collect();
        for id in gone {
            self.drop_context(&id, e.ts);
        }
        self.context_dropped
            .retain(|_, c| e.ts - c.at <= CONTEXT_DROPPED_KEPT);
        // A merged or closed PR's last observation is kept a day; an open one a month: its tick
        // writes only a change, so a stable PR is re-observed (as new) once a month, while one of
        // a disconnected repository or whose lookup keeps failing ends (#855).
        self.pr_states.retain(|_, o| {
            let open = matches!(
                o.state.state,
                crate::event::PrPhase::Open | crate::event::PrPhase::Draft
            );
            e.ts - o.at <= if open { PR_OPEN_KEPT } else { SPAWN_KEPT }
        });
        self.early_spawn_results.retain(|_, answers| {
            answers.retain(|answer| e.ts - answer.at <= SPAWN_KEPT);
            !answers.is_empty()
        });
        let agents = &self.agents;
        // The age first: it spares most records the two lookups.
        let cut = e.ts - SPAWN_KEPT;
        self.spawns.retain(|_, s| {
            s.answered().unwrap_or(s.since) >= cut
                || agents.contains_key(&s.request.agent)
                || agents.returning(&s.request.agent)
                || agents.lost_kept(&s.request.agent, e.ts)
        });
        // A successor whose spawn is answered may not be up yet: its record counts too.
        // ponytail: runs on every event and scans the spawns for a successor that is not up.
        // Fine while the map holds a few standing leads; index the spawns by agent if it grows
        // (#1235).
        let spawns = &self.spawns;
        self.successors.retain(|_, now| {
            agents.contains_key(now)
                || agents.away_since(now).is_some()
                || spawns.values().any(|s| s.request.agent == *now)
        });
        self.spawn_started
            .retain(|id, _| self.spawns.contains_key(id));
        self.lapse_handoffs(e.ts);
        // `Left` is the queue's proof of the outcome — a refused request, a won drop — for
        // SPAWN_KEPT after it closed; open entries stay (their `MAX_WAIT` is `due`'s business).
        self.queued.retain(|_, q| match &q.phase {
            crate::queued::Phase::Left { at, .. } => e.ts - *at <= SPAWN_KEPT,
            _ => true,
        });
        self.early_queue_events.retain(|_, evs| {
            evs.retain(|ev| e.ts - ev.at <= SPAWN_KEPT);
            !evs.is_empty()
        });
    }

    /// Whether the log knows `agent` at all: up, away, down or gone, asked for or named the
    /// lead of a spawn, given a role or named a role's lead, or renamed from (#456). The hub
    /// refuses a tell to anything else unless its log still holds the id.
    pub fn knows_agent(&self, agent: &str, now: DateTime<Utc>) -> bool {
        !matches!(self.life(agent, now), crate::presence::Life::Unknown)
            || self.agents.contains_key(agent)
            || self.renamed.contains_key(agent)
            || self
                .roles
                .iter()
                .any(|(id, r)| id == agent || r.lead.as_deref() == Some(agent))
            || self
                .spawns
                .values()
                .any(|s| s.request.agent == agent || s.request.lead.as_deref() == Some(agent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;

    pub(super) fn ev(kind: ActorKind, body: Known) -> Envelope<Known> {
        let id = match kind {
            ActorKind::Host => "host:h",
            _ => "agent:h/s/a",
        };
        Envelope::new(
            Actor {
                kind,
                id: id.into(),
            },
            "p",
            body,
        )
    }

    pub(super) fn agent_ev(body: Known) -> Envelope<Known> {
        ev(ActorKind::Agent, body).task("task:p/1")
    }

    pub(super) fn spawn_answer(host: &str, re: &str, result: SpawnResult) -> Event {
        let mut e = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: format!("host:{host}"),
            },
            "p",
            Known::SpawnResult(result),
        );
        e.re = Some(re.into());
        e.into_event()
    }

    #[test]
    fn a_usage_sample_reads_with_and_without_what_it_is_behind() {
        let a = "agent:h/s/a";
        let mut s = State::default();
        let up = Known::AgentUp(AgentUp {
            agent: a.into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: None,
        });
        s.apply(&ev(ActorKind::Host, up).into_event());
        let mut sample = |v: serde_json::Value| {
            let u: AgentUsage = serde_json::from_value(v).unwrap();
            s.apply(&ev(ActorKind::Host, Known::AgentUsage(u)).into_event());
            let behind = s.agents[a].usage.as_ref().unwrap().behind.clone();
            let ps = crate::ui::ps(&s, Utc::now(), &Default::default());
            let said = crate::doctor::behind_findings(&s, &Default::default());
            (behind, ps.contains("BEHIND"), said.len())
        };
        let behind = serde_json::json!({ "running": "1.0.0", "installed": "2.0.0" });
        let (got, shown, said) = sample(serde_json::json!({ "agent": a, "behind": behind }));
        assert_eq!(got.unwrap().installed, "2.0.0");
        assert!(shown && said == 1);
        // An older writer's sample, and one of an agent that was restarted since.
        assert_eq!(
            sample(serde_json::json!({ "agent": a, "cwd": "/w" })),
            (None, false, 0)
        );
    }

    /// #458: `agent.usage` `context_tokens` folds into `State.context`, an old-shape usage still
    /// reads and folds nothing there; a same-life re-up keeps the size, a new incarnation, a
    /// `/clear` and a down drop it, and the dropped program session re-sent is not taken; `ps`
    /// and `doctor` show it.
    #[test]
    fn a_usage_context_size_folds_and_ps_and_doctor_show_it() {
        let a = "agent:h/s/lead";
        let mut s = State::default();
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: None,
                }),
            )
            .into_event(),
        );
        let old: AgentUsage =
            serde_json::from_value(serde_json::json!({"agent": a, "cwd": "/w"})).unwrap();
        s.apply(&ev(ActorKind::Host, Known::AgentUsage(old)).into_event());
        assert!(
            s.context.is_empty(),
            "an old writer's usage says nothing of context"
        );
        let new: AgentUsage = serde_json::from_value(serde_json::json!({
            "agent": a, "context_tokens": 160_000, "context_session": "cs1"
        }))
        .unwrap();
        s.apply(&ev(ActorKind::Host, Known::AgentUsage(new)).into_event());
        assert_eq!(s.context[a].tokens, 160_000);
        assert_eq!(s.context[a].session.as_deref(), Some("cs1"));
        let ps = crate::ui::ps(&s, Utc::now(), &Default::default());
        assert!(
            ps.contains("CONTEXT") && ps.contains("160000") && ps.contains("cs1"),
            "{ps}"
        );
        // Only the coordinator and leads are named.
        let role = Role {
            level: crate::event::Level::DomainLead,
            lead: None,
            domain: None,
            by: a.into(),
            since: Utc::now(),
        };
        s.roles.insert(a.into(), role);
        let f = crate::doctor::context_findings(&s, &|_| 150_000);
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(crate::doctor::context_findings(&s, &|_| 200_000).is_empty());
        let up = |s: &mut State, pane: Option<&str>| {
            s.apply(
                &ev(
                    ActorKind::Host,
                    Known::AgentUp(AgentUp {
                        agent: a.into(),
                        host: "h".into(),
                        kind: Some("claude".into()),
                        state: AgentState::Idle,
                        pane: pane.map(Into::into),
                    }),
                )
                .into_event(),
            )
        };
        let usage = |s: &mut State, tokens: u64, session: &str| {
            let u: AgentUsage = serde_json::from_value(serde_json::json!({
                "agent": a, "context_tokens": tokens, "context_session": session
            }))
            .unwrap();
            s.apply(&ev(ActorKind::Host, Known::AgentUsage(u)).into_event());
        };
        let size = |s: &State| s.context.get(a).map(|c| c.tokens);
        up(&mut s, None);
        assert_eq!(
            size(&s),
            Some(160_000),
            "a host restart's same-life re-up keeps it"
        );
        up(&mut s, Some("p2"));
        assert_eq!(
            size(&s),
            None,
            "a new incarnation starts without the old size"
        );
        usage(&mut s, 160_000, "cs1");
        assert_eq!(
            size(&s),
            None,
            "the predecessor's snapshot re-sent is not taken"
        );
        usage(&mut s, 20_000, "cs2");
        assert_eq!(size(&s), Some(20_000));
        let clear = Known::AgentCleared(crate::event::AgentCleared { agent: a.into() });
        s.apply(&ev(ActorKind::Host, clear).into_event());
        assert_eq!(size(&s), None, "a /clear starts a new program session");
        up(&mut s, Some("p2"));
        usage(&mut s, 20_000, "cs2");
        assert_eq!(size(&s), None, "the pre-/clear snapshot is not taken");
        usage(&mut s, 5_000, "cs3");
        assert_eq!(size(&s), Some(5_000));
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: a.into(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        );
        assert!(s.context.is_empty(), "the size goes with the agent");
        up(&mut s, Some("p2"));
        usage(&mut s, 5_000, "cs3");
        assert_eq!(size(&s), None, "nor after a down and up in the same pane");
        let other = |mins: i64| {
            let mut e = ev(
                ActorKind::Host,
                Known::AgentCleared(crate::event::AgentCleared {
                    agent: "agent:h/s/other".into(),
                }),
            );
            e.ts += chrono::Duration::minutes(mins);
            e.into_event()
        };
        s.apply(&other(5));
        assert!(
            !s.context_dropped.is_empty(),
            "refused inside the freshness window"
        );
        s.apply(&other(12));
        assert!(
            s.context_dropped.is_empty(),
            "a session resumed with its id is taken after it"
        );
        let mut later = ev(
            ActorKind::Host,
            Known::AgentCleared(crate::event::AgentCleared {
                agent: "agent:h/s/other".into(),
            }),
        );
        later.ts += chrono::Duration::hours(2);
        s.apply(&later.into_event());
        assert!(
            s.context_dropped.is_empty(),
            "a dropped session is refused its freshness window, no longer"
        );
    }

    #[test]
    fn a_new_outage_after_a_lapsed_one_starts_a_new_since() {
        use chrono::Duration as D;
        let t0 = Utc::now();
        let report = |exhausted: bool, resets: Option<i64>, at: i64| {
            let at = t0 + D::minutes(at);
            let mut e = ev(
                ActorKind::Host,
                Known::AgentQuota(AgentQuota {
                    host: "h".into(),
                    kind: "devin".into(),
                    windows: resets
                        .map(|r| QuotaWindow {
                            name: "day".into(),
                            used_pct: 100.0,
                            resets_at: Some(t0 + D::minutes(r)),
                        })
                        .into_iter()
                        .collect(),
                    plan: None,
                    exhausted,
                    read_at: at,
                }),
            )
            .into_event();
            e.ts = at;
            e
        };
        // A window still running keeps the outage's start.
        let mut s = State::default();
        s.apply(&report(false, Some(300), 0));
        s.apply(&report(false, Some(300), 120));
        assert_eq!(s.quotas["h:devin"].exhausted_since, Some(t0));
        // The lapse is judged when the report was read, not when it was folded.
        let mut s = State::default();
        s.apply(&report(true, None, 0));
        let mut late = report(true, None, 20);
        late.ts = t0 + D::minutes(40);
        s.apply(&late);
        assert_eq!(s.quotas["h:devin"].exhausted_since, Some(t0));
        // A window reset that no report saw: the next outage is a new one.
        let mut s = State::default();
        s.apply(&report(false, Some(60), 0));
        s.apply(&report(false, Some(300), 120));
        assert_eq!(
            s.quotas["h:devin"].exhausted_since,
            Some(t0 + D::minutes(120))
        );
        // A flag-only stop that went stale before the next report, likewise.
        let mut s = State::default();
        s.apply(&report(true, None, 0));
        s.apply(&report(true, None, 31));
        assert_eq!(
            s.quotas["h:devin"].exhausted_since,
            Some(t0 + D::minutes(31))
        );
        // Still out at the next report: the same outage.
        s.apply(&report(true, None, 61));
        assert_eq!(
            s.quotas["h:devin"].exhausted_since,
            Some(t0 + D::minutes(31))
        );
    }

    #[test]
    fn a_quota_is_in_one_state_at_a_time() {
        use chrono::Duration as D;
        let now = Utc::now();
        let since = Some(now - D::hours(1));
        let q = |exhausted: bool, pct: f64, resets: Option<i64>, age: i64| Quota {
            windows: vec![QuotaWindow {
                name: "day".into(),
                used_pct: pct,
                resets_at: resets.map(|m| now + D::minutes(m)),
            }],
            plan: None,
            exhausted,
            read_at: now - D::minutes(age),
            ts: now,
            exhausted_since: since,
        };
        use QuotaState::*;
        for (exhausted, pct, resets, age, want) in [
            (false, 50.0, None, 0, Ok),
            (false, 100.0, Some(5), 600, OutByWindow { since }),
            (true, 100.0, Some(5), 0, OutByWindow { since }),
            (false, 100.0, Some(-5), 0, Ok),
            (false, 100.0, None, 0, Ok),
            (true, 50.0, None, 30, OutByFlag { since }),
            (true, 50.0, None, 31, Stale),
            (true, 100.0, Some(-5), 31, Unknown),
            (false, 100.0, Some(-5), 5760, Unknown),
        ] {
            assert_eq!(
                q(exhausted, pct, resets, age).state_at(now),
                want,
                "{exhausted} {pct} {resets:?} {age}"
            );
        }
    }

    /// The stored shape is unchanged: a `State` from the previous release still reads and
    /// writes back the same.
    #[test]
    fn a_quota_keeps_its_stored_shape() {
        let old = serde_json::json!({
            "windows": [], "plan": null, "exhausted": true,
            "read_at": "2026-01-01T00:00:00Z", "ts": "2026-01-01T00:00:00Z",
        });
        let q: Quota = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(q.exhausted_since, None);
        // Out with no known start: any idle agent counts as stopped by it.
        assert!(q.stopped_by_outage(q.read_at, q.read_at));
        assert_eq!(serde_json::to_value(&q).unwrap(), old);
    }

    #[test]
    fn older_quota_read_never_overwrites_a_newer_one() {
        let quota = |pct: f64, ts: DateTime<Utc>| {
            let mut e = ev(
                ActorKind::Host,
                Known::AgentQuota(AgentQuota {
                    host: "h".into(),
                    kind: "agy".into(),
                    windows: vec![QuotaWindow {
                        name: "gemini 5h".into(),
                        used_pct: pct,
                        resets_at: None,
                    }],
                    plan: None,
                    exhausted: pct >= 100.0,
                    read_at: ts,
                }),
            )
            .into_event();
            e.ts = ts;
            e
        };
        let t0 = Utc::now();
        let mut s = State::default();
        s.apply(&quota(20.0, t0 + chrono::Duration::minutes(5)));
        s.apply(&quota(100.0, t0));
        assert_eq!(
            s.quotas["h:agy"].windows[0].used_pct, 20.0,
            "the late older measurement is folded as a no-op"
        );
        s.apply(&quota(100.0, t0 + chrono::Duration::minutes(6)));
        assert_eq!(s.quotas["h:agy"].windows[0].used_pct, 100.0);
    }

    #[test]
    fn exhausted_since_is_the_first_out_report_while_it_stays_out() {
        let quota = |exhausted: bool, pct: f64, ts: DateTime<Utc>| {
            let mut e = ev(
                ActorKind::Host,
                Known::AgentQuota(AgentQuota {
                    host: "h".into(),
                    kind: "devin".into(),
                    windows: vec![QuotaWindow {
                        name: "day".into(),
                        used_pct: pct,
                        resets_at: None,
                    }],
                    plan: None,
                    exhausted,
                    read_at: ts,
                }),
            )
            .into_event();
            e.ts = ts;
            e
        };
        let t0 = Utc::now();
        let mut s = State::default();
        s.apply(&quota(false, 50.0, t0));
        assert_eq!(s.quotas["h:devin"].exhausted_since, None);
        // The first report showing the account out stamps it; later out reports keep it.
        s.apply(&quota(true, 50.0, t0 + chrono::Duration::minutes(1)));
        let t_out = t0 + chrono::Duration::minutes(1);
        assert_eq!(
            s.quotas["h:devin"].exhausted_since,
            Some(t_out),
            "the event that set exhausted"
        );
        s.apply(&quota(true, 50.0, t0 + chrono::Duration::minutes(5)));
        assert_eq!(s.quotas["h:devin"].exhausted_since, Some(t_out));
        // A 100% window counts too; a non-out report clears it, a new outage re-stamps.
        s.apply(&quota(false, 100.0, t0 + chrono::Duration::minutes(6)));
        assert_eq!(s.quotas["h:devin"].exhausted_since, Some(t_out));
        s.apply(&quota(false, 50.0, t0 + chrono::Duration::minutes(7)));
        assert_eq!(s.quotas["h:devin"].exhausted_since, None);
        s.apply(&quota(true, 50.0, t0 + chrono::Duration::minutes(8)));
        assert_eq!(
            s.quotas["h:devin"].exhausted_since,
            Some(t0 + chrono::Duration::minutes(8))
        );
    }

    #[test]
    fn a_re_up_keeps_worked_and_an_unchanged_since() {
        let mut s = State::default();
        let up = |state, ts| {
            let mut e = ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: "agent:h/s/a".into(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    state,
                    pane: None,
                }),
            )
            .into_event();
            e.ts = ts;
            e
        };
        let t0 = Utc::now();
        s.apply(&up(AgentState::Working, t0));
        // a re-up while working: since stays (same state), worked moves to the newer sighting
        s.apply(&up(AgentState::Working, t0 + chrono::Duration::minutes(1)));
        let a = &s.agents["agent:h/s/a"];
        assert_eq!(a.since, t0);
        assert_eq!(a.worked, Some(t0 + chrono::Duration::minutes(1)));
        // a re-up now idle: worked survives, since moves (state changed)
        s.apply(&up(AgentState::Idle, t0 + chrono::Duration::minutes(30)));
        let a = &s.agents["agent:h/s/a"];
        assert_eq!(a.worked, Some(t0 + chrono::Duration::minutes(1)));
        assert_eq!(a.since, t0 + chrono::Duration::minutes(30));
    }

    /// The host's `agent.up` for `agent`: a down folds only for an agent that is up (#502).
    pub(super) fn up_ev(agent: &str) -> Event {
        ev(
            ActorKind::Host,
            Known::AgentUp(crate::event::AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            }),
        )
        .into_event()
    }

    pub(super) fn from(id: &str, body: Known) -> Envelope<Known> {
        let kind = match id.starts_with("host:") {
            true => ActorKind::Host,
            false => ActorKind::Agent,
        };
        Envelope::new(
            Actor {
                kind,
                id: id.into(),
            },
            "p",
            body,
        )
    }

    #[test]
    fn only_the_spawns_own_host_answers_it_for_its_own_agent() {
        // #503: any host's result closed any spawn, first one wins.
        let mut s = State::default();
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-1", "agent": "agent:g/s/dv-1", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let req = ev(ActorKind::Agent, Known::SpawnRequested(Box::new(request))).into_event();
        let id = req.id.clone();
        s.apply(&req);
        let result = |agent: &str| {
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: agent.into(),
                ok: true,
                pane: None,
                worktree: Some("/w".into()),
                error: None,
                model: None,
            })
        };
        s.apply(
            &from("host:g", result("agent:g/s/dv-1"))
                .re(&id)
                .into_event(),
        );
        assert!(s.spawns[&id].result().is_none(), "another host");
        s.apply(
            &from("host:h", result("agent:h/s/dv-2"))
                .re(&id)
                .into_event(),
        );
        assert!(s.spawns[&id].result().is_none(), "another agent");
        // #883: a third host's id is no answer; only the answering host's own spelling is.
        s.apply(
            &from("host:h", result("agent:x/s/dv-1"))
                .re(&id)
                .into_event(),
        );
        assert!(s.spawns[&id].result().is_none(), "a third host's id");
        // The host may spell its own agent's host part otherwise than the request did.
        s.apply(
            &from("host:h", result("agent:h/s/dv-1"))
                .re(&id)
                .into_event(),
        );
        assert!(s.spawns[&id].result().is_some_and(|r| r.ok));
        assert!(s.spawned.contains("agent:g/s/dv-1"));
    }

    #[test]
    fn a_kill_proof_or_unmanaged_report_comes_only_from_its_own_host() {
        // #506: these records are the kill proof; hog, hung and service already had the guard.
        let mut s = State::default();
        let orphan = |host: &str| {
            Known::ProcessOrphaned(ProcessOrphaned {
                host: host.into(),
                pid: 7,
                cwd: Some("/w".into()),
                why: Some("parent gone".into()),
                since: None,
                started: Some(Utc::now()),
            })
        };
        let unmanaged = |host: &str| {
            Known::AgentUnmanaged(AgentUnmanaged {
                host: host.into(),
                pid: 8,
                program: Some("claude".into()),
                cwd: None,
                since: None,
                started: None,
            })
        };
        s.apply(&from("host:h", orphan("g")).into_event());
        s.apply(&from("host:h", unmanaged("g")).into_event());
        s.apply(&from("agent:g/s/a", orphan("g")).into_event());
        assert!(s.orphans().next().is_none() && s.unmanaged.is_empty());
        s.apply(&from("host:g", orphan("g")).into_event());
        s.apply(&from("host:g", unmanaged("g")).into_event());
        assert!(s.orphan("g", 7).is_some() && s.unmanaged.contains_key("g:8"));
        let clear = |host: &str| {
            Known::ProcessOrphaned(ProcessOrphaned {
                host: host.into(),
                pid: 7,
                cwd: None,
                why: None,
                since: None,
                started: None,
            })
        };
        s.apply(&from("host:h", clear("g")).into_event());
        assert!(
            s.orphan("g", 7).is_some(),
            "another host's clear folds nothing"
        );
        s.apply(&from("host:g", clear("g")).into_event());
        assert!(s.orphan("g", 7).is_none(), "its own host clears it");
    }

    #[test]
    fn a_retire_answer_acts_only_for_the_agent_it_was_asked_about() {
        // #507: the side effects used the answer's agent, never compared with the request's.
        let mut s = State::default();
        s.apply(
            &agent_ev(Known::TaskAssigned(TaskAssigned {
                agent: "agent:h/s/b".into(),
                lead: None,
                expect: None,
            }))
            .into_event(),
        );
        let req = ev(
            ActorKind::Agent,
            Known::RetireRequested(RetireRequested {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        )
        .into_event();
        let re = req.id.clone();
        s.apply(&req);
        let answer = |agent: &str| {
            Known::RetireResult(RetireResult {
                agent: agent.into(),
                ok: true,
                outcome: None,
                text: "done".into(),
            })
        };
        s.apply(&from("host:h", answer("agent:h/s/b")).re(&re).into_event());
        assert_eq!(
            s.tasks["task:p/1"].owner(),
            Some("agent:h/s/b"),
            "b was not asked about"
        );
        assert!(s.retires[&re].open());
    }

    #[test]
    fn a_second_down_of_an_agent_that_is_not_up_changes_nothing() {
        // #502: same_session passed for an agent that is not up, so a late or repeated down ran
        // the whole down branch again, releasing tasks assigned to the id meanwhile.
        let mut s = State::default();
        s.apply(
            &agent_ev(Known::TaskAssigned(TaskAssigned {
                agent: "agent:h/s/n".into(),
                lead: None,
                expect: None,
            }))
            .into_event(),
        );
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: "agent:h/s/n".into(),
                    reason: Some("agent left the pane".into()),
                    session: None,
                }),
            )
            .into_event(),
        );
        assert_eq!(s.tasks["task:p/1"].owner(), Some("agent:h/s/n"));
        assert!(!s.agents.returning("agent:h/s/n"));
    }

    fn up_a(state: AgentState) -> Known {
        Known::AgentUp(AgentUp {
            agent: "agent:h/s/a".into(),
            host: "h".into(),
            kind: None,
            state,
            pane: None,
        })
    }

    #[test]
    fn a_done_agent_with_a_background_shell_shows_it_in_ps_and_an_old_snapshot_loads() {
        let host = |state, bg_job| {
            ev(
                ActorKind::Host,
                Known::AgentState(AgentStateChanged {
                    bg_job,
                    agent: "agent:h/s/a".into(),
                    state,
                    session: None,
                }),
            )
            .into_event()
        };
        let row = |s: &State| {
            crate::ui::ps(s, Utc::now(), &Default::default())
                .lines()
                .find(|l| l.starts_with("agent:h/s/a"))
                .unwrap()
                .to_string()
        };
        let mut s = State::default();
        s.apply(&ev(ActorKind::Host, up_a(AgentState::Working)).into_event());
        s.apply(&host(AgentState::Done, Some(true)));
        assert!(row(&s).contains("done (bg job)"));
        s.apply(&host(AgentState::Done, None));
        assert!(!row(&s).contains("bg job"));
        s.apply(&host(AgentState::Done, Some(true)));
        s.apply(&host(AgentState::Working, None));
        assert!(!s.agents["agent:h/s/a"].bg_job);
        // An `agent.seen` moves the state too, and restates it.
        s.apply(&host(AgentState::Done, Some(true)));
        let session = s.agents["agent:h/s/a"].session.clone();
        for state in [AgentState::Working, AgentState::Done] {
            s.apply(
                &ev(
                    ActorKind::Host,
                    Known::AgentSeen(AgentSeen {
                        agent: "agent:h/s/a".into(),
                        session: session.clone(),
                        state,
                    }),
                )
                .into_event(),
            );
        }
        assert!(!row(&s).contains("bg job"), "{}", row(&s));
        // An older snapshot, without the field, loads.
        let mut old = serde_json::to_value(&s).unwrap();
        for a in old["agents"].as_object_mut().unwrap().values_mut() {
            a.as_object_mut().unwrap().remove("bg_job");
        }
        serde_json::from_value::<State>(old).unwrap();
    }

    #[test]
    fn finished_is_set_by_done_and_cleared_by_new_work() {
        // `doctor::stalled` reads it.
        let at = |secs: i64, body: Known| {
            let mut e = ev(ActorKind::Host, body).into_event();
            e.ts = DateTime::from_timestamp(1_000_000 + secs, 0).unwrap();
            e
        };
        let now = |secs: i64, state: AgentState| {
            at(
                secs,
                Known::AgentState(AgentStateChanged {
                    bg_job: None,
                    agent: "agent:h/s/a".into(),
                    state,
                    session: None,
                }),
            )
        };
        let mut s = State::default();
        let finished = |s: &State| s.agents["agent:h/s/a"].finished;
        s.apply(&at(0, up_a(AgentState::Working)));
        let done = now(1, AgentState::Done);
        s.apply(&done);
        s.apply(&now(2, AgentState::Idle));
        assert_eq!(finished(&s), Some(done.ts));
        s.apply(&at(3, up_a(AgentState::Idle)));
        assert_eq!(finished(&s), Some(done.ts), "a re-up keeps it");
        s.apply(&at(4, up_a(AgentState::Working)));
        assert_eq!(finished(&s), None);
        s.apply(&now(5, AgentState::Done));
        s.apply(&now(6, AgentState::Working));
        assert_eq!(finished(&s), None, "new work by a state report too");
    }

    #[test]
    fn a_working_re_up_clears_the_signals_and_asks() {
        let mut s = State::default();
        s.apply(&ev(ActorKind::Host, up_a(AgentState::Idle)).into_event());
        s.apply(
            &ev(
                ActorKind::Agent,
                Known::AgentSignal(AgentSignal {
                    agent: "agent:h/s/a".into(),
                    program: "claude".into(),
                    signal: "permission".into(),
                    detail: None,
                }),
            )
            .into_event(),
        );
        s.apply(
            &ev(
                ActorKind::Agent,
                Known::MsgSent(MsgSent {
                    to: "agent:h/s/lead".into(),
                    kind: "BLOCKED".into(),
                    reference: "agent:h/s/a".into(),
                    text: "stuck".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
            .into_event(),
        );
        assert!(!s.episodes.is_empty() && !s.waiting.is_empty());
        s.apply(&ev(ActorKind::Host, up_a(AgentState::Working)).into_event());
        assert!(s.episodes.is_empty() && s.waiting.is_empty());
    }

    #[test]
    fn an_away_agent_ages_out_of_the_fold() {
        let mut s = State::default();
        s.apply(&ev(ActorKind::Host, up_a(AgentState::Idle)).into_event());
        let mut down = ev(
            ActorKind::Host,
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/a".into(),
                reason: Some("agent left the pane".into()),
                session: None,
            }),
        )
        .into_event();
        down.ts = Utc::now();
        s.apply(&down);
        assert!(s.agents.returning("agent:h/s/a"));
        // Any later event prunes.
        let mut later = ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/b".into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            }),
        )
        .into_event();
        later.ts = down.ts + chrono::Duration::hours(23);
        s.apply(&later);
        assert_eq!(s.agents.away_since("agent:h/s/a"), Some(down.ts));
        assert!(s.agents.returning("agent:h/s/a"), "kept for the day");
        later.ts = down.ts + chrono::Duration::hours(25);
        s.apply(&later);
        assert_eq!(s.agents.away_since("agent:h/s/a"), None);
        assert!(!s.agents.returning("agent:h/s/a"));
    }

    /// #2215: an agent whose multiplexer went keeps its spawn record for the day it may return.
    #[test]
    fn a_lost_agent_keeps_its_spawn_record_until_something_ends_the_wait() {
        use crate::event::{RetireOutcome, RetireRequested, RetireResult};
        const A: &str = "agent:h/s/w";
        let t0 = Utc::now();
        let at = |hours: i64, mut e: Event| {
            e.ts = t0 + chrono::Duration::hours(hours);
            e
        };
        let up = |agent: &str| {
            Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: Some(format!("p:{agent}")),
            })
        };
        let down = |reason: &str| {
            Known::AgentDown(AgentDown {
                agent: A.into(),
                reason: Some(reason.into()),
                session: None,
            })
        };
        let host = |body: Known| ev(ActorKind::Host, body).into_event();
        let asked = spawn_req_ev(A, None);
        let lost = [
            at(0, asked.clone()),
            at(
                0,
                spawn_answer(
                    "h",
                    &asked.id,
                    SpawnResult {
                        branch: None,
                        agent: A.into(),
                        ok: true,
                        pane: None,
                        worktree: Some("/w".into()),
                        error: None,
                        model: None,
                    },
                ),
            ),
            at(0, host(up(A))),
            at(30, host(down("gone from herdr"))),
        ];
        // Any later event prunes.
        let other = |hours| at(hours, host(up("agent:h/s/other")));
        let fold = |more: &[Event]| State::fold(lost.iter().chain(more));
        let record = |s: &State| {
            find_spawn(s, A).map(|sp| {
                (
                    sp.request.repo.clone(),
                    sp.result().and_then(|r| r.worktree.clone()),
                )
            })
        };
        let kept = Some(("o/r".to_string(), Some("/w".to_string())));
        let waits = |s: &State, hours| {
            s.agents
                .lost_until(A, t0 + chrono::Duration::hours(hours))
                .is_some()
        };

        let s = fold(&[other(31)]);
        assert_eq!(record(&s), kept);
        assert!(waits(&s, 31));
        let s = fold(&[other(53), at(53, host(up(A)))]);
        assert_eq!(record(&s), kept, "up again: repository and tree known");
        assert!(!waits(&s, 53));
        // Down at 30 h: waited for until 54 h, kept until 78 h.
        let s = fold(&[other(53)]);
        assert!(waits(&s, 53));
        let s = fold(&[other(55)]);
        assert_eq!(record(&s), kept, "for the sweeps");
        assert!(!waits(&s, 55));
        assert!(s.agents.away_since(A).is_some());
        assert!(
            !s.agents
                .may_be_remembered(A, t0 + chrono::Duration::hours(55))
        );
        assert_eq!(record(&fold(&[other(77)])), kept);
        let s = fold(&[other(79)]);
        assert_eq!(record(&s), None);
        assert_eq!(s.agents.away_since(A), None);
        let closed = [at(30, host(up(A))), at(31, host(down("pane closed")))];
        let s = State::fold(lost.iter().take(3).chain(&closed).chain([&other(56)]));
        assert_eq!(s.agents.away_since(A), None, "closed: a day, as before");

        let closed = fold(&[at(30, host(up(A))), at(31, host(down("pane closed")))]);
        assert!(!waits(&closed, 31), "came back and closed: not lost");
        let again = at(31, spawn_req_ev(A, None));
        let answer = |ok| {
            let result = SpawnResult {
                branch: None,
                agent: A.into(),
                ok,
                pane: None,
                worktree: None,
                error: (!ok).then(|| "no seat".into()),
                model: None,
            };
            fold(&[again.clone(), at(31, spawn_answer("h", &again.id, result))])
        };
        assert!(waits(&fold(std::slice::from_ref(&again)), 31), "only asked");
        assert!(waits(&answer(false), 31), "a refused spawn ends nothing");
        assert!(!waits(&answer(true), 31), "a new spawn took the name");

        let asked = at(
            31,
            host(Known::RetireRequested(RetireRequested {
                agent: A.into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            })),
        );
        let mut done = host(Known::RetireResult(RetireResult {
            agent: A.into(),
            ok: true,
            outcome: Some(RetireOutcome::Retired),
            text: String::new(),
        }));
        done.re = Some(asked.id.clone());
        let s = fold(&[asked, at(31, done)]);
        assert!(!waits(&s, 31), "a retire removed it");
        assert!(s.agents.away_since(A).is_some(), "still remembered as away");
    }

    #[test]
    fn a_refused_down_does_not_walk_the_fleet() {
        // The hub folds under its lock: a batch of late downs must stay cheap.
        let walks = || crate::state::WORKER_WALKS.with(|n| n.get());
        let down = |session: Option<&str>| {
            ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: "agent:h/s/a".into(),
                    reason: None,
                    session: session.map(str::to_string),
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        let before = walks();
        s.apply(&down(None)); // not up
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: "agent:h/s/a".into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            )
            .into_event(),
        );
        s.apply(&down(Some("another session")));
        assert_eq!(walks(), before);
        // A legal one does walk, so the counter counts.
        s.apply(&down(None));
        assert!(walks() > before);
    }

    /// The board's Agents tab lists the sessions outside the fleet.
    #[test]
    fn the_board_projection_keeps_the_unmanaged_records() {
        let now = Utc::now();
        let mut s = State::default();
        s.unmanaged.insert(
            "h:42".into(),
            Unmanaged {
                host: "h".into(),
                pid: 42,
                program: "claude".into(),
                cwd: None,
                since: now,
                started: None,
                ts: None,
            },
        );
        assert_eq!(s.board_projection(now, false).unmanaged, s.unmanaged);
    }

    #[test]
    fn an_unmanaged_report_folds_and_clears() {
        let mut s = State::default();
        let t0 = Utc::now();
        let seen = ev(
            ActorKind::Host,
            Known::AgentUnmanaged(AgentUnmanaged {
                host: "h".into(),
                pid: 42,
                program: Some("claude".into()),
                cwd: Some("/tmp".into()),
                since: None,
                started: Some(t0),
            }),
        )
        .into_event();
        s.apply(&seen);
        let u = &s.unmanaged["h:42"];
        assert_eq!(u.program, "claude");
        assert_eq!(u.since, seen.ts);
        assert_eq!(u.started, Some(t0));
        let clear = ev(
            ActorKind::Host,
            Known::AgentUnmanaged(AgentUnmanaged {
                host: "h".into(),
                pid: 42,
                program: None,
                cwd: None,
                since: None,
                started: Some(t0),
            }),
        )
        .into_event();
        s.apply(&clear);
        assert!(s.unmanaged.is_empty());
    }

    #[test]
    fn an_unmanaged_clear_names_its_processs_start() {
        let mut s = State::default();
        let t0 = Utc::now();
        let rep = |program: Option<&str>, started| {
            ev(
                ActorKind::Host,
                Known::AgentUnmanaged(AgentUnmanaged {
                    host: "h".into(),
                    pid: 42,
                    program: program.map(str::to_string),
                    cwd: None,
                    since: None,
                    started,
                }),
            )
            .into_event()
        };
        s.apply(&rep(Some("claude"), Some(t0)));
        // A clear naming another start is a dead process's, not this one's: the pid was
        // reused and the record must stay.
        s.apply(&rep(None, Some(t0 + chrono::Duration::minutes(1))));
        assert!(s.unmanaged.contains_key("h:42"));
        s.apply(&rep(None, Some(t0)));
        assert!(s.unmanaged.is_empty());
        // An older binary's clear names nothing and still clears, as it always has.
        s.apply(&rep(Some("claude"), Some(t0)));
        s.apply(&rep(None, None));
        assert!(s.unmanaged.is_empty());
        // A record that cannot name its start cannot disprove it is the attempt a
        // started clear names: it clears too.
        s.apply(&rep(Some("claude"), None));
        s.apply(&rep(None, Some(t0)));
        assert!(s.unmanaged.is_empty());
    }

    #[test]
    fn an_unmanaged_set_older_than_the_record_folds_nothing() {
        let mut s = State::default();
        let t0 = Utc::now();
        let rep = |program: &str, started| {
            ev(
                ActorKind::Host,
                Known::AgentUnmanaged(AgentUnmanaged {
                    host: "h".into(),
                    pid: 42,
                    program: Some(program.into()),
                    cwd: None,
                    since: None,
                    started,
                }),
            )
            .into_event()
        };
        s.apply(&rep("claude", Some(t0)));
        // A report older than the record — a spool's late replay — is refused.
        let mut stale = rep("zsh", Some(t0));
        stale.ts -= chrono::Duration::minutes(5);
        s.apply(&stale);
        assert_eq!(s.unmanaged["h:42"].program, "claude");
    }

    #[test]
    fn presence() {
        let a = "agent:h/s/a".to_string();
        let up = ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: a.clone(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: None,
            }),
        );
        let busy = ev(
            ActorKind::Host,
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.clone(),
                state: AgentState::Working,
                session: None,
            }),
        );
        let events = [up.into_event(), busy.into_event()];
        let s = State::fold(&events);
        assert_eq!(s.agents[&a].state, AgentState::Working);
        assert_eq!(s.agents[&a].since, events[1].ts);

        let down = ev(
            ActorKind::Host,
            Known::AgentDown(AgentDown {
                agent: a.clone(),
                reason: None,
                session: None,
            }),
        );
        let s = State::fold(events.iter().chain([&down.into_event()]));
        assert!(s.agents.is_empty());
    }

    #[test]
    fn an_older_agent_up_does_not_take_the_session_the_agent_is_in() {
        let a = "agent:h/s/a".to_string();
        let up = |id: &str, state, pane: &str| {
            let mut e = ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.clone(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state,
                    pane: Some(pane.into()),
                }),
            )
            .into_event();
            e.id = id.into();
            e
        };
        let older = ulid::Ulid::from_parts(2_000, 1).to_string();
        let newer = ulid::Ulid::from_parts(3_000, 1).to_string();
        let older_up = up(&older, AgentState::Idle, "w:1");
        let newer_up = up(&newer, AgentState::Working, "w:2");
        let s = State::fold([&newer_up, &older_up]);
        assert_eq!(s.agents[&a].session, newer);
        assert_eq!(s.agents[&a].state, AgentState::Working);
        assert_eq!(s.agents[&a].pane.as_deref(), Some("w:2"));
    }

    #[test]
    fn an_older_agent_up_does_not_revive_the_agents_last_session() {
        let a = "agent:h/s/a".to_string();
        let up = |id: &str| {
            let mut e = ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.clone(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: Some("w:1".into()),
                }),
            )
            .into_event();
            e.id = id.into();
            e
        };
        let older = ulid::Ulid::from_parts(2_000, 1).to_string();
        let newer = ulid::Ulid::from_parts(3_000, 1).to_string();
        let down = ev(
            ActorKind::Host,
            Known::AgentDown(AgentDown {
                agent: a.clone(),
                reason: None,
                session: Some(newer.clone()),
            }),
        )
        .into_event();
        let (newer_up, older_up) = (up(&newer), up(&older));
        let s = State::fold([&newer_up, &down, &older_up]);
        assert!(!s.agents.contains_key(&a));
    }

    #[test]
    fn a_usage_sample_of_an_older_session_changes_nothing() {
        let a = "agent:h/s/a".to_string();
        let older = ulid::Ulid::from_parts(2_000, 1).to_string();
        let newer = ulid::Ulid::from_parts(3_000, 1).to_string();
        let mut up = ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: a.clone(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        )
        .into_event();
        up.id = newer.clone();
        let usage = |session: Option<&str>, cwd: &str, random: u128| {
            let mut data = serde_json::json!({ "agent": a, "cwd": cwd });
            if let Some(session) = session {
                data["session"] = session.into();
            }
            serde_json::from_value(serde_json::json!({
                "id": ulid::Ulid::from_parts(4_000, random).to_string(),
                "v": 1,
                "ts": "2026-01-01T00:00:00Z",
                "actor": { "kind": "host", "id": "host:h" },
                "project": "p",
                "type": "agent.usage",
                "data": data,
            }))
            .unwrap()
        };
        let mut s = State::fold([&up]);
        s.apply(&usage(Some(&newer), "/w/new", 1));
        assert_eq!(
            s.agents[&a].usage.as_ref().and_then(|u| u.cwd.as_deref()),
            Some("/w/new")
        );
        s.apply(&usage(Some(&older), "/w/old", 2));
        assert_eq!(
            s.agents[&a].usage.as_ref().and_then(|u| u.cwd.as_deref()),
            Some("/w/new")
        );
        assert_eq!(s.first_cwd.get(&a).map(String::as_str), Some("/w/new"));
    }

    /// #455 part 3: `agent.down` and `agent.state` that name an older session change nothing;
    /// one naming none (an older writer) still applies. `agent.stuck` of an agent that is not up
    /// is dropped; an `agent.up` in another pane or of another program ends the previous one's
    /// stuck record and hook signal, a host restart's re-up keeps them.
    #[test]
    fn events_of_an_older_session_leave_the_current_one_alone() {
        let a = "agent:h/s/a".to_string();
        let up = || {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.clone(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: Some("w:1".into()),
                }),
            )
            .into_event()
        };
        let state = |session: Option<&str>| {
            ev(
                ActorKind::Host,
                Known::AgentState(AgentStateChanged {
                    bg_job: None,
                    agent: a.clone(),
                    state: AgentState::Working,
                    session: session.map(str::to_string),
                }),
            )
            .into_event()
        };
        let down = |session: Option<&str>| {
            ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: a.clone(),
                    reason: None,
                    session: session.map(str::to_string),
                }),
            )
            .into_event()
        };
        let stuck_of = |session: Option<&str>| {
            ev(
                ActorKind::Host,
                Known::AgentStuck(crate::event::AgentStuck {
                    agent: a.clone(),
                    cause: Some(crate::event::StuckCause::Quota),
                    detail: "q".into(),
                    until: None,
                    session: session.map(str::to_string),
                }),
            )
            .into_event()
        };
        let stuck = || stuck_of(None);
        let signal = || {
            ev(
                ActorKind::Agent,
                Known::AgentSignal(crate::event::AgentSignal {
                    agent: a.clone(),
                    program: "claude".into(),
                    signal: "quota".into(),
                    detail: None,
                }),
            )
            .into_event()
        };
        let (first, second) = (up(), up());
        let s = State::fold([&first, &second]);
        // An older session's state, down and stuck record are refused (#477).
        for e in [
            state(Some(&first.id)),
            down(Some(&first.id)),
            stuck_of(Some(&first.id)),
        ] {
            let mut refused = s.clone();
            refused.apply(&e);
            refused.last = s.last.clone();
            assert_eq!(refused, s, "{:?}", e.body);
        }
        // The current session's, or one naming none, apply.
        for st in [state(Some(&second.id)), state(None)] {
            let mut t = s.clone();
            t.apply(&st);
            assert_eq!(t.agents[&a].state, AgentState::Working);
        }
        for d in [down(Some(&second.id)), down(None)] {
            let mut t = s.clone();
            t.apply(&d);
            assert!(t.agents.is_empty());
        }
        // A stuck record of an agent that is not up is dropped.
        let mut gone = State::default();
        gone.apply(&stuck());
        assert!(gone.episodes.is_empty());
        // A host restart re-ups the same program in the same pane: its stopped episode (an
        // account stop, a quota wait) still stands. Another pane or program ends it.
        let mut t = s.clone();
        t.apply(&stuck_of(Some(&second.id)));
        assert!(t.episodes.contains_key(&a), "the current session's applies");
        t.apply(&stuck());
        t.apply(&signal());
        assert!(t.episodes.contains_key(&a));
        t.apply(&up());
        assert!(t.episodes.contains_key(&a), "a re-up keeps it");
        let mut moved = up();
        if let Body::Known(Known::AgentUp(u)) = &mut moved.body {
            u.pane = Some("w:2".into());
        }
        t.apply(&moved);
        assert!(t.episodes.is_empty(), "another pane");
        t.apply(&stuck());
        t.apply(&signal());
        let mut other = up();
        if let Body::Known(Known::AgentUp(u)) = &mut other.body {
            u.pane = Some("w:2".into());
            u.kind = Some("codex".into());
        }
        t.apply(&other);
        assert!(t.episodes.is_empty(), "another program");
    }

    /// #477: a handoff's replacement continues its predecessor's PR: the predecessor's `READY`
    /// binds it too (one implementer, one PR), from the moment it is up.
    #[test]
    fn a_replacement_inherits_its_predecessors_delivery() {
        let (a, a2) = ("agent:h/s/a", "agent:h/s/a-2");
        let up = |id: &str| {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Working,
                    pane: Some(format!("w:{id}")),
                }),
            )
            .into_event()
        };
        let mut ready = agent_ev(Known::MsgSent(MsgSent {
            to: "agent:h/s/lead".into(),
            kind: "READY".into(),
            reference: "o/r#5".into(),
            text: "ready".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        }))
        .into_event();
        ready.actor.id = a.into();
        let req = |replaces: Option<&str>, agent: &str| {
            let mut r: SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": "a-2", "agent": agent, "host": "h", "session": "s", "repo": "o/r",
                "branch": "b", "profile": "p", "brief": "x", "why": "t"
            }))
            .unwrap();
            r.replaces = replaces.map(str::to_string);
            ev(ActorKind::Host, Known::SpawnRequested(Box::new(r))).into_event()
        };
        let role = ev(
            ActorKind::Host,
            Known::AgentRole(crate::event::AgentRole {
                agent: a2.into(),
                level: Some(crate::event::Level::Implementer),
                lead: Some("agent:h/s/lead".into()),
                domain: None,
            }),
        )
        .into_event();
        let target_req = spawn_req_ev(a, None);
        let replacement_req = req(Some(a), a2);
        let replacement_answer = ev(
            ActorKind::Host,
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: a2.into(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&replacement_req.id)
        .into_event();
        let mut s = State::fold([
            &target_req,
            &up(a),
            &ready,
            &replacement_req,
            &replacement_answer,
            &up(a2),
            &role,
        ]);
        assert_eq!(s.delivered.get(a2), s.delivered.get(a));
        assert!(s.delivered.contains_key(a2));
        assert!(
            s.refuses_assignment(a2, "task:r/9", "agent:h/s/x")
                .is_some(),
            "no second task"
        );
        assert_eq!(
            s.refuses_assignment(a2, "task:r/5", "host:h"),
            None,
            "its handoff's host still moves the predecessor's work to it"
        );
        assert!(
            s.refuses_assignment(a2, "task:r/5", "host:h2").is_some(),
            "another host is no handoff's"
        );
        // Nothing delivered, or no handoff: nothing inherited.
        let fresh = State::fold([&up(a), &req(Some(a), a2), &up(a2)]);
        assert!(!fresh.delivered.contains_key(a2));
        let other = State::fold([&up(a), &ready, &req(None, a2), &up(a2)]);
        assert!(!other.delivered.contains_key(a2));
        // Its own down ends it.
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: a2.into(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        );
        assert!(!s.delivered.contains_key(a2));
    }

    /// #470: the session a `run --detach` job started in outlives its group's record, belongs to
    /// the first agent that recorded it, keeps its earliest job's start, and goes with that
    /// agent's `agent.down`.
    #[test]
    fn a_detached_jobs_session_outlives_its_record_until_its_agent_is_down() {
        use crate::event::ProcessDetached;
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let t0 = Utc::now() - chrono::Duration::hours(1);
        let job = |by: &str, pid: u32, started: Option<DateTime<Utc>>, sid| {
            let host = by == "host:h";
            ev(
                if host {
                    ActorKind::Host
                } else {
                    ActorKind::Agent
                },
                Known::ProcessDetached(ProcessDetached {
                    host: "h".into(),
                    pid,
                    agent: if host { a.into() } else { by.into() },
                    cmd: None,
                    started,
                    sid,
                    confirmed: false,
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        for e in [
            job(a, 10, Some(t0), Some(500)),
            job(a, 11, Some(t0 - chrono::Duration::minutes(5)), Some(500)),
            job(b, 12, Some(t0), Some(500)),
            job(b, 13, Some(t0), Some(600)),
        ] {
            let mut e = e;
            e.actor.id = match &e.body {
                Body::Known(Known::ProcessDetached(d)) => d.agent.clone(),
                _ => unreachable!(),
            };
            s.apply(&e);
            // The host's check is what gives the record its session (#483).
            let Body::Known(Known::ProcessDetached(d)) = &e.body else {
                unreachable!()
            };
            let mut c = job("host:h", d.pid, d.started, None);
            c.actor.id = "host:h".into();
            let Body::Known(Known::ProcessDetached(cd)) = &mut c.body else {
                unreachable!()
            };
            (cd.agent, cd.confirmed) = (d.agent.clone(), true);
            s.apply(&c);
        }
        let j = &s.job_sessions["h:500"];
        assert_eq!(j.agent, a, "b never takes a's session");
        assert_eq!(
            j.started,
            t0 - chrono::Duration::minutes(5),
            "the earliest job"
        );
        assert_eq!(s.job_sessions["h:600"].agent, b);
        // The host clears the group's record when its leader exits: the session stays.
        let mut clear = job("host:h", 10, None, None);
        clear.actor.id = "host:h".into();
        s.apply(&clear);
        assert!(!s.detached.contains_key("h:10"));
        assert!(s.job_sessions.contains_key("h:500"));
        s.apply(&up_ev(a));
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: a.into(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        );
        assert!(!s.job_sessions.contains_key("h:500"), "gone with its agent");
        assert!(s.job_sessions.contains_key("h:600"));
        // #477: another agent's later leader record moves nothing: its start is its own claim.
        let t1 = t0 + chrono::Duration::minutes(1);
        let mut later = job(a, 600, Some(t1), Some(600));
        later.actor.id = a.into();
        s.apply(&later);
        assert_eq!(s.job_sessions["h:600"].agent, b);
        // The same agent's later leader takes its own session over: its start is the new one's.
        let mut t = s.clone();
        let mut gone = job("host:h", 600, None, None);
        gone.actor.id = "host:h".into();
        t.apply(&gone);
        let mut again = job(b, 600, Some(t0 + chrono::Duration::minutes(2)), Some(600));
        again.actor.id = b.into();
        t.apply(&again);
        let mut ok = job("host:h", 600, Some(t0 + chrono::Duration::minutes(2)), None);
        ok.actor.id = "host:h".into();
        if let Body::Known(Known::ProcessDetached(d)) = &mut ok.body {
            (d.agent, d.confirmed) = (b.into(), true);
        }
        t.apply(&ok);
        assert_eq!(
            (
                t.job_sessions["h:600"].agent.as_str(),
                t.job_sessions["h:600"].started
            ),
            (b, t0 + chrono::Duration::minutes(2))
        );
        let mut end = job("host:h", 600, None, Some(600));
        end.actor.id = "host:h".into();
        let mut seen = job("host:h", 600, Some(t1), None);
        seen.actor.id = "host:h".into();
        if let Body::Known(Known::ProcessDetached(d)) = &mut seen.body {
            d.confirmed = true;
        }
        // #3083: a newer record the host has not confirmed gets no session at the end, and gets
        // it with its confirmation.
        let mut t = s.clone();
        t.apply(&end);
        assert!(!t.job_sessions.contains_key("h:600"), "a's word alone");
        assert!(t.detached.contains_key("h:600"));
        t.apply(&seen);
        let j = &t.job_sessions["h:600"];
        assert_eq!((j.agent.as_str(), j.started), (a, t1));
        // Confirmed before the end: the session is b's until the host's end (it saw pid 600
        // alive and newer) hands it to the newer group record that leads it; the clear leaves
        // the group records alone.
        s.apply(&seen);
        assert_eq!(s.job_sessions["h:600"].agent, b);
        s.apply(&end);
        assert_eq!(
            (
                s.job_sessions["h:600"].agent.as_str(),
                s.job_sessions["h:600"].started
            ),
            (a, t1)
        );
        assert!(
            s.detached.contains_key("h:600"),
            "the group record is not the session's"
        );
        // No newer group record: the session just ends.
        s.apply(&end);
        assert!(
            s.job_sessions.is_empty(),
            "a's record is no newer than itself"
        );
    }

    /// #143: a killed tree is the killing agent's own record, from its own host only, and ends with
    /// the agent; a state or event written before `proc.killed` still reads.
    #[test]
    fn a_killed_tree_is_recorded_for_the_killing_agent_on_its_host() {
        use crate::event::{KilledPid, ProcessKilled};
        let t0 = Utc::now() - chrono::Duration::minutes(5);
        let kill = |kind, host: &str| {
            ev(
                kind,
                Known::ProcessKilled(ProcessKilled {
                    host: host.into(),
                    pids: vec![KilledPid {
                        pid: 7,
                        started: t0,
                    }],
                }),
            )
        };
        let mut s = State::default();
        s.apply(&kill(ActorKind::Host, "h").into_event());
        s.apply(&kill(ActorKind::Agent, "other").into_event());
        assert!(s.killed.is_empty(), "only an agent of that host writes it");
        s.apply(&kill(ActorKind::Agent, "h").into_event());
        assert_eq!(s.killed["h:7"].agent, "agent:h/s/a");
        assert!(crate::kill::killed_by(
            &s.killed,
            "h",
            "agent:h/s/a",
            7,
            Some(t0)
        ));
        let b = "agent:h/s/b";
        assert!(!crate::kill::killed_by(&s.killed, "h", b, 7, Some(t0)));
        let later = Some(t0 + chrono::Duration::seconds(1));
        assert!(!crate::kill::killed_by(
            &s.killed,
            "h",
            "agent:h/s/a",
            7,
            later
        ));
        // A state saved before the field existed loads with it empty.
        let mut old = serde_json::to_value(&s).unwrap();
        old.as_object_mut().unwrap().remove("killed");
        let old: State = serde_json::from_value(old).unwrap();
        assert!(old.killed.is_empty());
        // The event type, as written, reads back.
        let wire = r#"{"host":"h","pids":[{"pid":7,"started":"2026-01-01T00:00:00Z"}]}"#;
        assert_eq!(
            serde_json::from_str::<ProcessKilled>(wire).unwrap().pids[0].pid,
            7
        );
        s.apply(&up_ev("agent:h/s/a"));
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
        assert!(s.killed.is_empty(), "gone with its agent");
    }

    /// #884: a tree an agent claims on another host is folded only from that agent, and retire
    /// names it from every host but its own.
    #[test]
    fn a_tree_claim_names_a_remote_tree_only_from_its_agent() {
        use crate::event::TreeClaim;
        let a = "agent:h/s/a";
        let claim = |kind, who: &str, host: &str| {
            ev(
                kind,
                Known::TreeClaim(TreeClaim {
                    agent: who.into(),
                    host: host.into(),
                    tree: "/w/t".into(),
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        s.apply(&claim(ActorKind::Host, a, "k"));
        assert!(s.tree_claims.is_empty(), "a host cannot claim for an agent");
        s.apply(&claim(ActorKind::Agent, a, "k"));
        assert_eq!(
            s.claimed_elsewhere(a, "h", Utc::now()),
            vec!["k:/w/t".to_string()]
        );
        assert!(
            s.claimed_elsewhere(a, "k", Utc::now()).is_empty(),
            "on its own host it is no news"
        );
        assert!(
            s.claimed_elsewhere("agent:h/s/b", "h", Utc::now())
                .is_empty()
        );
        let late = Utc::now() + TREE_CLAIM_KEPT + chrono::Duration::days(1);
        assert!(
            s.claimed_elsewhere(a, "h", late).is_empty(),
            "an old claim is no news"
        );
    }

    /// #483: only the record's own host confirms it, for its agent and start; a repeat of the
    /// same job keeps the check, a new start loses it.
    #[test]
    fn only_the_host_confirms_a_detached_record() {
        use crate::event::ProcessDetached;
        let a = "agent:h/s/a";
        let t0 = Utc::now() - chrono::Duration::hours(1);
        let rec = |kind, started, confirmed| {
            ev(
                kind,
                Known::ProcessDetached(ProcessDetached {
                    host: "h".into(),
                    pid: 10,
                    agent: a.into(),
                    cmd: None,
                    started: Some(started),
                    sid: None,
                    confirmed,
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        s.apply(&rec(ActorKind::Agent, t0, false));
        // The writer cannot confirm itself.
        s.apply(&rec(ActorKind::Agent, t0, true));
        assert!(!s.detached["h:10"].confirmed);
        // A host's confirm for another start is refused.
        s.apply(&rec(
            ActorKind::Host,
            t0 + chrono::Duration::seconds(5),
            true,
        ));
        assert!(!s.detached["h:10"].confirmed);
        s.apply(&rec(ActorKind::Host, t0, true));
        assert!(s.detached["h:10"].confirmed);
        s.apply(&rec(ActorKind::Agent, t0, false));
        assert!(s.detached["h:10"].confirmed);
        let t1 = t0 + chrono::Duration::minutes(5);
        s.apply(&rec(ActorKind::Agent, t1, false));
        assert!(!s.detached["h:10"].confirmed);
    }

    /// #483, the wire rule: the old shape (no `confirmed`) reads and writes back unchanged.
    #[test]
    fn a_detached_record_without_confirmed_round_trips_unchanged() {
        let event = serde_json::json!({"host":"h","pid":10,"agent":"agent:h/s/a",
            "started":"2026-12-19T00:00:00Z"});
        let e: crate::event::ProcessDetached = serde_json::from_value(event.clone()).unwrap();
        assert!(!e.confirmed);
        assert_eq!(serde_json::to_value(&e).unwrap(), event);
        let snap = serde_json::json!({"host":"h","pid":10,"agent":"agent:h/s/a",
            "started":"2026-12-19T00:00:00Z","since":"2026-12-19T00:00:01Z"});
        let d: Detached = serde_json::from_value(snap.clone()).unwrap();
        assert!(!d.confirmed);
        let mut back = serde_json::to_value(&d).unwrap();
        back.as_object_mut().unwrap().remove("confirmed");
        assert_eq!(back, snap);
    }

    /// #483: a confirm from another host's id, naming another agent, or older than the record
    /// is ignored.
    #[test]
    fn a_detached_confirm_from_the_wrong_source_is_ignored() {
        use crate::event::ProcessDetached;
        let a = "agent:h/s/a";
        let t0 = Utc::now() - chrono::Duration::hours(1);
        let confirm = |actor: &str, agent: &str, ts| {
            let mut e = ev(
                ActorKind::Host,
                Known::ProcessDetached(ProcessDetached {
                    host: "h".into(),
                    pid: 10,
                    agent: agent.into(),
                    cmd: None,
                    started: Some(t0),
                    sid: None,
                    confirmed: true,
                }),
            );
            e.actor.id = actor.into();
            let mut e = e.into_event();
            e.ts = ts;
            e
        };
        let mut s = State::default();
        let mut rec = ev(
            ActorKind::Agent,
            Known::ProcessDetached(ProcessDetached {
                host: "h".into(),
                pid: 10,
                agent: a.into(),
                cmd: None,
                started: Some(t0),
                sid: None,
                confirmed: false,
            }),
        )
        .into_event();
        rec.ts = t0 + chrono::Duration::minutes(10);
        s.apply(&rec);
        let since = rec.ts;
        s.apply(&confirm("host:other", a, since));
        s.apply(&confirm("host:h", "agent:h/s/b", since));
        s.apply(&confirm("host:h", a, since - chrono::Duration::minutes(1)));
        assert!(!s.detached["h:10"].confirmed);
        s.apply(&confirm("host:h", a, since));
        assert!(s.detached["h:10"].confirmed);
    }

    /// #483: a record the host has not confirmed gives its writer neither the group nor the
    /// session; the host's confirmation gives both.
    #[test]
    fn an_unconfirmed_detached_record_owns_no_group_and_no_session() {
        use crate::event::ProcessDetached;
        let a = "agent:h/s/a";
        let t0 = Utc::now() - chrono::Duration::hours(1);
        let rec = |kind, confirmed| {
            ev(
                kind,
                Known::ProcessDetached(ProcessDetached {
                    host: "h".into(),
                    pid: 10,
                    agent: a.into(),
                    cmd: None,
                    started: Some(t0),
                    sid: Some(10),
                    confirmed,
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        s.apply(&rec(ActorKind::Agent, false));
        assert!(!s.detached["h:10"].owns());
        assert!(s.job_sessions.is_empty());
        s.apply(&rec(ActorKind::Host, true));
        assert!(s.detached["h:10"].owns());
        assert_eq!(s.job_sessions["h:10"].agent, a);
    }

    /// A `proc.detached` event older than the record it would touch is refused: a spool's
    /// late replay must not clear a reused pid's record, nor an old set resurrect one.
    #[test]
    fn a_late_detached_event_is_refused() {
        use crate::event::ProcessDetached;
        let a = "agent:h/s/a";
        let t0 = Utc::now() - chrono::Duration::hours(1);
        let set = |started, ts| {
            let mut e = ev(
                ActorKind::Agent,
                Known::ProcessDetached(ProcessDetached {
                    host: "h".into(),
                    pid: 10,
                    agent: a.into(),
                    cmd: Some("sleep 60".into()),
                    started: Some(started),
                    sid: None,
                    confirmed: false,
                }),
            );
            e.actor.id = a.into();
            let mut e = e.into_event();
            e.ts = ts;
            e
        };
        let clear = |ts| {
            let mut e = ev(
                ActorKind::Host,
                Known::ProcessDetached(ProcessDetached {
                    host: "h".into(),
                    pid: 10,
                    agent: a.into(),
                    cmd: None,
                    started: None,
                    sid: None,
                    confirmed: false,
                }),
            )
            .into_event();
            e.ts = ts;
            e
        };
        let mut s = State::default();
        s.apply(&set(t0, t0));
        // The pid is reused: a new job's record lands.
        s.apply(&set(
            t0 + chrono::Duration::minutes(5),
            t0 + chrono::Duration::minutes(30),
        ));
        // The dead job's clear, written before the re-run and replayed late, is refused.
        s.apply(&clear(t0 + chrono::Duration::minutes(10)));
        assert!(
            s.detached.contains_key("h:10"),
            "a stale clear must not remove a newer record"
        );
        // So is a stale set replayed over it.
        s.apply(&set(t0, t0));
        assert_eq!(
            s.detached["h:10"].started,
            t0 + chrono::Duration::minutes(5),
            "a stale set must not rewind the record"
        );
        // A fresh clear removes it.
        s.apply(&clear(t0 + chrono::Duration::minutes(40)));
        assert!(s.detached.is_empty());
    }

    /// A `worktree.procs` event older than the record it would touch is refused: a spool's
    /// late replay must not clear a live report or rewind it to an older one.
    #[test]
    fn a_late_worktree_procs_event_is_refused() {
        let rep = |procs: u32, ts| {
            let mut e = ev(
                ActorKind::Host,
                Known::WorktreeProcs(WorktreeProcs {
                    host: "h".into(),
                    path: "/w".into(),
                    procs,
                    rss_kb: 1,
                    cpu_pct: 0,
                    names: Vec::new(),
                    pids: Vec::new(),
                    orphaned: false,
                    read_at: None,
                }),
            )
            .into_event();
            e.ts = ts;
            e
        };
        let t0 = Utc::now() - chrono::Duration::hours(1);
        let mut s = State::default();
        s.apply(&rep(2, t0));
        // A report written before the clear, replayed after it, does not clear it.
        s.apply(&rep(3, t0 + chrono::Duration::minutes(20)));
        s.apply(&rep(0, t0 + chrono::Duration::minutes(10)));
        assert_eq!(
            s.worktree_procs[&worktree_key("h", "/w")].procs.procs,
            3,
            "a stale clear must not remove a newer record"
        );
        s.apply(&rep(1, t0 + chrono::Duration::minutes(15)));
        assert_eq!(
            s.worktree_procs[&worktree_key("h", "/w")].procs.procs,
            3,
            "a stale report must not rewind a newer one"
        );
        // A fresh clear removes it.
        s.apply(&rep(0, t0 + chrono::Duration::minutes(30)));
        assert!(s.worktree_procs.is_empty());
    }

    /// #455: `agent.up` opens a session (its own event id); `agent.seen` is the heartbeat of one
    /// session, and a heartbeat of an older session changes nothing.
    #[test]
    fn an_agent_seen_of_an_older_session_does_not_change_the_state() {
        let a = "agent:h/s/a".to_string();
        let up = || {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.clone(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: Some("w:1".into()),
                }),
            )
            .into_event()
        };
        let seen = |session: &str, state| {
            ev(
                ActorKind::Host,
                Known::AgentSeen(AgentSeen {
                    agent: a.clone(),
                    session: session.into(),
                    state,
                }),
            )
            .into_event()
        };
        let (first, second) = (up(), up());
        let mut s = State::fold([&first, &second]);
        // Something a `working` report clears, so a refused one that clears it shows.
        s.apply(
            &ev(
                ActorKind::Agent,
                Known::AgentSignal(AgentSignal {
                    agent: a.clone(),
                    program: "claude".into(),
                    signal: "permission".into(),
                    detail: None,
                }),
            )
            .into_event(),
        );
        assert!(!s.episodes.is_empty());
        assert_eq!(
            s.agents[&a].session, second.id,
            "the latest agent.up opens the session"
        );
        for stale in [first.id.as_str(), "01UNKNOWN"] {
            let mut refused = s.clone();
            refused.apply(&seen(stale, AgentState::Working));
            refused.last = s.last.clone();
            assert_eq!(refused, s, "the heartbeat of session {stale} is refused");
        }
        s.apply(&seen(&second.id, AgentState::Working));
        assert_eq!(
            s.agents[&a].state,
            AgentState::Working,
            "the current one is folded"
        );
        assert!(s.agents[&a].worked.is_some());
        // The same state again keeps the stretch's start.
        let since = s.agents[&a].since;
        let mut again = seen(&second.id, AgentState::Working);
        again.ts = since + chrono::Duration::minutes(5);
        s.apply(&again);
        assert_eq!(s.agents[&a].since, since);
        // A heartbeat never brings an agent in.
        let mut gone = State::default();
        gone.apply(&seen(&second.id, AgentState::Working));
        assert!(gone.agents.is_empty());
    }

    /// #455: hooks of an agent that is not up (a pane-id name after a rename, an old pane) write
    /// nothing into the state.
    #[test]
    fn a_signal_of_an_agent_that_is_not_up_is_dropped() {
        let sig = agent_ev(Known::AgentSignal(AgentSignal {
            agent: "agent:h/s/w:1".into(),
            program: "claude".into(),
            signal: "permission".into(),
            detail: None,
        }))
        .into_event();
        let s = State::fold([&sig]);
        assert!(s.episodes.is_empty());
    }

    #[test]
    fn a_role_is_declared_overwritten_and_removed() {
        let a = "agent:h/s/a".to_string();
        let role = |level: Option<Level>, by| {
            ev(
                by,
                Known::AgentRole(AgentRole {
                    agent: a.clone(),
                    level,
                    lead: Some("agent:h/s/lead".into()),
                    domain: Some("payments".into()),
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        s.apply(&role(Some(Level::DomainLead), ActorKind::Host));
        let r = &s.roles[&a];
        assert_eq!(r.level, Level::DomainLead);
        assert_eq!(r.lead.as_deref(), Some("agent:h/s/lead"));
        assert_eq!(r.by, "host:h");

        s.apply(&role(Some(Level::Implementer), ActorKind::Agent));
        assert_eq!(s.roles[&a].level, Level::Implementer);
        assert_eq!(s.roles[&a].by, "agent:h/s/a");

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
        assert!(s.roles.contains_key(&a), "a role survives agent.down");

        s.apply(&role(None, ActorKind::Agent));
        assert!(s.roles.is_empty());
    }

    #[test]
    fn held_rings_count_while_the_text_repeats_and_reset_on_new_text_idle_or_a_state_change() {
        let t0 = Utc::now();
        let a = "agent:h/s/a";
        let mut s = State::default();
        let mut n = 0;
        let mut ev = |s: &mut State, kind: ActorKind, actor: &str, body| {
            n += 1;
            let mut e = Envelope::new(
                Actor {
                    kind,
                    id: actor.into(),
                },
                "p",
                body,
            )
            .into_event();
            e.ts = t0 + chrono::Duration::minutes(n);
            s.apply(&e);
        };
        let ring = |kind: &str, text: &str| {
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: kind.into(),
                reference: a.into(),
                text: text.into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            })
        };
        let state = |st| {
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state: st,
                session: None,
            })
        };
        ev(
            &mut s,
            ActorKind::Agent,
            a,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
            }),
        );
        for want in 1..=3 {
            ev(&mut s, ActorKind::Host, "host:h", ring("HELD", "x"));
            assert_eq!(held(&s, a), Some(("x".to_string(), want)));
        }
        ev(&mut s, ActorKind::Host, "host:h", ring("HELD", "y"));
        assert_eq!(held(&s, a), Some(("y".to_string(), 1)));
        // another ring kind for the same agent leaves the HELD streak alone, IDLE ends it
        ev(&mut s, ActorKind::Host, "host:h", ring("UNMANAGED", "u"));
        assert_eq!(held(&s, a).unwrap().1, 1);
        ev(&mut s, ActorKind::Host, "host:h", ring("IDLE", "i"));
        assert!(held(&s, a).is_none());
        // a same-state report keeps it; a real state change, working and down clear it
        ev(&mut s, ActorKind::Host, "host:h", ring("HELD", "y"));
        ev(&mut s, ActorKind::Agent, a, state(AgentState::Idle));
        assert!(held(&s, a).is_some());
        ev(&mut s, ActorKind::Agent, a, state(AgentState::Blocked));
        assert!(held(&s, a).is_none());
        ev(&mut s, ActorKind::Host, "host:h", ring("HELD", "y"));
        ev(&mut s, ActorKind::Agent, a, state(AgentState::Working));
        assert!(held(&s, a).is_none());
        ev(&mut s, ActorKind::Agent, a, state(AgentState::Idle));
        ev(&mut s, ActorKind::Host, "host:h", ring("HELD", "y"));
        let up = |st| {
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: st,
            })
        };
        ev(&mut s, ActorKind::Agent, a, up(AgentState::Idle));
        assert!(held(&s, a).is_some());
        ev(&mut s, ActorKind::Agent, a, up(AgentState::Blocked));
        assert!(held(&s, a).is_none());
        ev(&mut s, ActorKind::Host, "host:h", ring("HELD", "y"));
        ev(
            &mut s,
            ActorKind::Agent,
            a,
            Known::AgentDown(AgentDown {
                agent: a.into(),
                reason: None,
                session: None,
            }),
        );
        assert!(held(&s, a).is_none());
    }

    #[test]
    fn a_report_is_kept_and_an_idle_ring_marked_until_the_agent_works_or_goes_down() {
        let t0 = Utc::now();
        let at = |mins: i64, kind: ActorKind, actor: &str, body| {
            let mut e = Envelope::new(
                Actor {
                    kind,
                    id: actor.into(),
                },
                "p",
                body,
            )
            .into_event();
            e.ts = t0 + chrono::Duration::minutes(mins);
            e
        };
        let a = "agent:h/s/a";
        let msg = |kind: &str, reference: &str| {
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: kind.into(),
                reference: reference.into(),
                text: "t".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            })
        };
        let state = |st| {
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state: st,
                session: None,
            })
        };
        let mut s = State::default();
        s.apply(&at(
            0,
            ActorKind::Agent,
            a,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
            }),
        ));
        s.apply(&at(1, ActorKind::Agent, a, msg("DONE", "r")));
        assert_eq!(s.reports[a].kind, "DONE");
        s.apply(&at(2, ActorKind::Host, "host:h", msg("IDLE", a)));
        s.apply(&at(3, ActorKind::Host, "host:h", msg("UNMANAGED", a)));
        assert!(s.idle[a].ring().at().is_some());
        assert!(s.idle[a].unmanaged.is_some());
        // working clears the idle ring, not the unmanaged one
        s.apply(&at(4, ActorKind::Agent, a, state(AgentState::Working)));
        assert!(s.idle[a].ring().at().is_none());
        assert!(s.idle[a].unmanaged.is_some());
        // but "rung IDLE once" outlives a state change: only `agent.down` ends it
        assert!(s.idle[a].asked_once);
        s.apply(&at(
            5,
            ActorKind::Host,
            "host:h",
            Known::AgentDown(AgentDown {
                agent: a.into(),
                reason: None,
                session: None,
            }),
        ));
        assert!(s.reports.is_empty() && s.idle.is_empty());
    }

    fn held(s: &State, id: &str) -> Option<(String, u32)> {
        match s.idle.get(id)?.ring() {
            crate::idle_state::Ring::Held { text, n, .. } => Some((text.clone(), *n)),
            _ => None,
        }
    }

    #[test]
    fn the_hub_accepts_a_hosts_held_by_load_tell_to_the_coordinator() {
        let tell = Known::MsgSent(MsgSent {
            to: "agent:h/s/root".into(),
            kind: "INFO".into(),
            reference: "held:h:sim:3:1".into(),
            text: "t".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let e = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            tell,
        )
        .into_event();
        assert_eq!(State::default().refuses_stale_ring(&e), None);
    }

    #[test]
    fn a_host_ring_is_refused_for_an_agent_down_working_or_in_an_older_stretch() {
        let t0: DateTime<Utc> = "2026-11-22T10:00:00Z".parse().unwrap();
        let min = |m| t0 + chrono::Duration::minutes(m);
        let ev = |s: &mut State, m: i64, kind, re: Option<String>, body: Known| {
            let actor = Actor {
                kind,
                id: "host:h".into(),
            };
            let mut e = Envelope::new(actor, "p", body);
            e.re = re;
            let mut e = e.into_event();
            e.ts = min(m);
            s.apply(&e);
        };
        let a = "agent:h/s/a";
        let ring = |kind: &str| {
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: kind.into(),
                reference: a.into(),
                text: "t".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            })
        };
        let st = |state| {
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state,
                session: None,
            })
        };
        let mut s = State::default();
        let host = ActorKind::Host;
        // not up
        ev(&mut s, 0, host, None, ring("IDLE"));
        ev(&mut s, 0, host, None, ring("UNMANAGED"));
        assert!(s.idle.is_empty(), "{:?}", s.idle);
        let up = Known::AgentUp(AgentUp {
            agent: a.into(),
            host: "h".into(),
            kind: None,
            pane: None,
            state: AgentState::Idle,
        });
        ev(&mut s, 1, host, None, up);
        let old = s.agents[a].stretch().to_rfc3339();
        ev(&mut s, 2, host, None, st(AgentState::Working));
        // decided before it worked, folded while it works
        ev(&mut s, 3, host, Some(old.clone()), ring("IDLE"));
        assert!(!s.idle.contains_key(a) || s.idle[a].ring().at().is_none());
        ev(&mut s, 4, host, None, st(AgentState::Idle));
        ev(&mut s, 5, host, Some(old), ring("IDLE"));
        assert!(
            !s.idle.get(a).is_some_and(|e| e.asked_once),
            "older stretch"
        );
        let now = s.agents[a].stretch().to_rfc3339();
        ev(&mut s, 6, host, Some(now), ring("IDLE"));
        assert_eq!(s.idle[a].ring().at(), Some(min(6)));
    }

    #[test]
    fn an_auto_retire_of_an_older_stretch_is_dropped() {
        let t0: DateTime<Utc> = "2026-11-22T10:00:00Z".parse().unwrap();
        let ev = |s: &mut State, m: i64, re: Option<String>, body: Known| {
            let actor = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let mut e = Envelope::new(actor, "p", body);
            e.re = re;
            let mut e = e.into_event();
            e.ts = t0 + chrono::Duration::minutes(m);
            s.apply(&e);
        };
        let a = "agent:h/s/a";
        let ask = |rule: Option<&str>| {
            Known::RetireRequested(RetireRequested {
                agent: a.into(),
                host: "h".into(),
                decide: None,
                rule: rule.map(str::to_string),
                replace_lead: None,
            })
        };
        let st = |state| {
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state,
                session: None,
            })
        };
        let rule = Some(crate::state::AUTO_RETIRE_RULE);
        let mut s = State::default();
        let up = Known::AgentUp(AgentUp {
            agent: a.into(),
            host: "h".into(),
            kind: None,
            pane: None,
            state: AgentState::Idle,
        });
        ev(&mut s, 0, None, up);
        let old = s.agents[a].stretch().to_rfc3339();
        ev(&mut s, 1, None, st(AgentState::Working));
        ev(&mut s, 2, None, st(AgentState::Idle));
        ev(&mut s, 3, Some(old), ask(rule));
        assert!(s.retires.is_empty(), "older stretch");
        let now = s.agents[a].stretch().to_rfc3339();
        ev(&mut s, 4, Some(now.clone()), ask(rule));
        ev(&mut s, 5, Some(now), ask(rule));
        assert_eq!(s.retires.len(), 1, "one open ask");
        ev(&mut s, 6, None, ask(None));
        assert_eq!(s.retires.len(), 2, "a person's ask is not the rule's");
        // an older host names no stretch: its ask stands
        s.retires.clear();
        ev(&mut s, 7, None, ask(rule));
        assert_eq!(s.retires.len(), 1);
    }

    #[test]
    fn an_agent_down_is_gone_from_then_and_back_up_is_not() {
        let mut s = State::default();
        let up = Known::AgentUp(AgentUp {
            agent: "agent:h/s/a".into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: None,
        });
        let down = || {
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/a".into(),
                reason: None,
                session: None,
            })
        };
        s.apply(&ev(ActorKind::Host, down()).into_event());
        assert!(
            s.agents.away_ids().next().is_none(),
            "never up: no down time"
        );
        s.apply(&ev(ActorKind::Host, up.clone()).into_event());
        let e = ev(ActorKind::Host, down()).into_event();
        s.apply(&e);
        assert_eq!(s.agents.away_since("agent:h/s/a"), Some(e.ts));
        s.apply(&ev(ActorKind::Host, up).into_event());
        assert!(s.agents.away_ids().next().is_none());
    }

    /// #3066: a seat may name its agent; one written before that reads, and so does its state.
    #[test]
    fn a_seat_reads_with_its_agent_and_without() {
        use crate::event::HeavyJob;
        let old = r#"{"host":"h","resource":"heavy","pid":7,"since":"2026-12-30T10:00:00Z"}"#;
        let d: ResourceHold = serde_json::from_str(old).unwrap();
        assert_eq!(Hold::from(&d).agent, None);
        assert!(
            !serde_json::to_string(&d).unwrap().contains("agent"),
            "nothing new is written"
        );
        let new = old.replace("\"pid\"", "\"agent\":\"agent:h/s/a\",\"pid\"");
        let d: ResourceHold = serde_json::from_str(&new).unwrap();
        assert_eq!(Hold::from(&d).agent.as_deref(), Some("agent:h/s/a"));
        let kept = r#"{"pid":7,"cwd":null,"scope":null,"since":"2026-12-30T10:00:00Z"}"#;
        assert_eq!(serde_json::from_str::<Hold>(kept).unwrap().agent, None);
        let job = r#"{"pid":7,"since":"2026-12-30T10:00:00Z","agent":"agent:h/s/a"}"#;
        let job: HeavyJob = serde_json::from_str(job).unwrap();
        assert_eq!(job.agent.as_deref(), Some("agent:h/s/a"));
    }

    #[test]
    fn resources_follow_their_holder_and_queue() {
        let since = Utc::now();
        let hold = |pid| ResourceHold {
            agent: None,
            host: "h".into(),
            resource: "sim".into(),
            pid,
            started: None,
            cwd: None,
            scope: None,
            since,
        };
        let released = |pid| {
            Known::ResourceReleased(ResourceReleased {
                host: "h".into(),
                resource: "sim".into(),
                pid,
                started: None,
                since: None,
            })
        };
        let fold = |bodies: Vec<Known>| {
            let events: Vec<Event> = bodies
                .into_iter()
                .map(|b| ev(ActorKind::Host, b).into_event())
                .collect();
            State::fold(&events)
        };
        let queued = vec![
            Known::ResourceTaken(hold(1)),
            Known::ResourceWaiting(hold(2)),
            Known::ResourceWaiting(hold(3)),
            released(Some(1)),
            Known::ResourceTaken(hold(2)),
        ];
        let s = fold(queued.clone());
        let r = &s.resources["h:sim"];
        assert_eq!(r.holder.as_ref().map(|h| h.pid), Some(2));
        assert_eq!(r.waiting.iter().map(|w| w.pid).collect::<Vec<_>>(), [3]);
        let mut all_gone = queued.clone();
        all_gone.extend([released(Some(3)), released(Some(2))]);
        assert!(fold(all_gone).resources.is_empty());
        let mut reset = queued;
        reset.push(released(None));
        assert!(
            fold(reset).resources.is_empty(),
            "a release without pid clears it"
        );
    }

    #[test]
    fn a_release_names_the_earlier_seat_and_misses_a_reused_pid() {
        let since = Utc::now();
        let at = |s: i64| Some(DateTime::from_timestamp(s, 0).unwrap());
        let hold = |pid, started| {
            Known::ResourceTaken(ResourceHold {
                agent: None,
                host: "h".into(),
                resource: "sim".into(),
                pid,
                started,
                cwd: None,
                scope: None,
                since,
            })
        };
        let released = |started| {
            Known::ResourceReleased(ResourceReleased {
                host: "h".into(),
                resource: "sim".into(),
                pid: Some(5),
                started,
                since: None,
            })
        };
        let fold = |bodies: Vec<Known>| {
            let events: Vec<Event> = bodies
                .into_iter()
                .map(|b| ev(ActorKind::Host, b).into_event())
                .collect();
            State::fold(&events)
        };
        // The seat's pid was reused: the release of the earlier attempt is refused.
        let s = fold(vec![hold(5, at(10)), released(at(10)), hold(5, at(30))]);
        let r = &s.resources["h:sim"];
        assert_eq!(
            r.holder.as_ref().map(|h| h.started),
            Some(at(30)),
            "a different start under one pid is a different seat"
        );
        let s = fold(vec![hold(5, at(30)), released(at(10))]);
        assert_eq!(
            s.resources["h:sim"].holder.as_ref().map(|h| h.started),
            Some(at(30)),
            "the earlier attempt's release does not clear the later seat"
        );
        // A host that cannot name the start still releases by pid alone.
        let s = fold(vec![hold(5, at(30)), released(None)]);
        assert!(s.resources.is_empty());

        // The same process releasing and re-taking is two seats: the first seat's
        // release, folded late, does not clear the second.
        let seated = |at_seat: i64| {
            Known::ResourceTaken(ResourceHold {
                agent: None,
                host: "h".into(),
                resource: "sim".into(),
                pid: 5,
                started: at(30),
                cwd: None,
                scope: None,
                since: DateTime::from_timestamp(at_seat, 0).unwrap(),
            })
        };
        let released_at = |at_seat: i64| {
            Known::ResourceReleased(ResourceReleased {
                host: "h".into(),
                resource: "sim".into(),
                pid: Some(5),
                started: at(30),
                since: Some(DateTime::from_timestamp(at_seat, 0).unwrap()),
            })
        };
        let s = fold(vec![seated(40), seated(50), released_at(40)]);
        assert_eq!(
            s.resources["h:sim"].holder.as_ref().map(|h| h.since),
            Some(DateTime::from_timestamp(50, 0).unwrap()),
            "the earlier seat's release does not clear the re-take"
        );
        let s = fold(vec![seated(40), seated(50), released_at(50)]);
        assert!(s.resources.is_empty());
    }

    /// The scan→wire→fold path for a seat that vanished under a standing holder of the
    /// same pid: an old-shape release is followed by the surviving seat's re-announce,
    /// and the lock stays held.
    #[test]
    fn a_release_while_the_pid_still_holds_reannounces_the_seat() {
        let at = |s: i64| DateTime::from_timestamp(s, 0).unwrap();
        let seat = |waiting: bool, since: i64| {
            if waiting {
                crate::scan::Seat::Waiting {
                    pid: 5,
                    started: None,
                    cwd: Some("/w".into()),
                    scope: None,
                    since: at(since),
                }
            } else {
                crate::scan::Seat::Holding {
                    pid: 5,
                    started: None,
                    cwd: Some("/w".into()),
                    scope: None,
                    since: at(since),
                }
            }
        };
        let prev = crate::scan::Lock {
            holder: Some(seat(false, 20)),
            waiting: vec![seat(true, 10)],
        };
        let now = crate::scan::Lock {
            holder: Some(seat(false, 20)),
            waiting: vec![],
        };
        let bodies: Vec<Known> = crate::scan::lock_changes(None, &prev)
            .iter()
            .chain(crate::scan::lock_changes(Some(&prev), &now).iter())
            .map(|c| crate::host::lock_change_event("h", "sim", c))
            .collect();
        // A phase-1 peer's release named no seat. Model that wire shape explicitly:
        // the re-announce behind it is what keeps the standing seat.
        let bodies = bodies.into_iter().map(|b| match b {
            Known::ResourceReleased(mut d) if d.pid.is_some() => {
                d.started = None;
                d.since = None;
                Known::ResourceReleased(d)
            }
            b => b,
        });
        let events: Vec<Event> = bodies
            .into_iter()
            .map(|b| ev(ActorKind::Host, b).into_event())
            .collect();
        let s = State::fold(&events);
        let r = &s.resources["h:sim"];
        assert_eq!(
            r.holder.as_ref().map(|h| h.pid),
            Some(5),
            "the standing seat survives the release of its sibling"
        );
        assert!(r.waiting.is_empty());
    }

    /// A pid holding a lock re-queues (a new waiter file under the same pid): an
    /// old-shape release of the old queue entry clears every seat of the pid on the
    /// wire, so the surviving hold must be announced again ahead of the new waiter —
    /// folded after the waiter, the older take reads as a late event of an earlier seat
    /// and the lock shows free while held.
    #[test]
    fn a_requeued_waiter_of_the_holders_pid_keeps_the_hold() {
        let at = |s: i64| DateTime::from_timestamp(s, 0).unwrap();
        let seat = |waiting: bool, since: i64| {
            if waiting {
                crate::scan::Seat::Waiting {
                    pid: 5,
                    started: None,
                    cwd: None,
                    scope: None,
                    since: at(since),
                }
            } else {
                crate::scan::Seat::Holding {
                    pid: 5,
                    started: None,
                    cwd: None,
                    scope: None,
                    since: at(since),
                }
            }
        };
        let prev = crate::scan::Lock {
            holder: Some(seat(false, 20)),
            waiting: vec![seat(true, 30)],
        };
        let now = crate::scan::Lock {
            holder: Some(seat(false, 20)),
            waiting: vec![seat(true, 60)],
        };
        let bodies: Vec<Known> = crate::scan::lock_changes(None, &prev)
            .iter()
            .chain(crate::scan::lock_changes(Some(&prev), &now).iter())
            .map(|c| crate::host::lock_change_event("h", "sim", c))
            .collect();
        // A phase-1 peer's release named no seat. Model that wire shape explicitly:
        // the re-announce behind it is what keeps the standing seat.
        let bodies = bodies.into_iter().map(|b| match b {
            Known::ResourceReleased(mut d) if d.pid.is_some() => {
                d.started = None;
                d.since = None;
                Known::ResourceReleased(d)
            }
            b => b,
        });
        let events: Vec<Event> = bodies
            .into_iter()
            .map(|b| ev(ActorKind::Host, b).into_event())
            .collect();
        let s = State::fold(&events);
        let r = &s.resources["h:sim"];
        assert_eq!(
            r.holder.as_ref().map(|h| (h.pid, h.since)),
            Some((5, at(20))),
            "the standing hold survives its pid's re-queue"
        );
        assert_eq!(r.waiting.len(), 1);
        assert_eq!(r.waiting[0].since, at(60));
    }

    /// A pid takes the lock while its own older queue entry still stands. The take wipes
    /// the pid's waiting seats on the fold, and the entry cannot be announced again:
    /// one process never stands as holder and waiter at once when events reorder. The
    /// queue entry resurfaces only if the pid's hold releases without it.
    #[test]
    fn a_take_drops_the_pids_older_queue_entry_on_the_wire() {
        let at = |s: i64| DateTime::from_timestamp(s, 0).unwrap();
        let seat = |pid: u32, waiting: bool, since: i64| {
            if waiting {
                crate::scan::Seat::Waiting {
                    pid,
                    started: None,
                    cwd: None,
                    scope: None,
                    since: at(since),
                }
            } else {
                crate::scan::Seat::Holding {
                    pid,
                    started: None,
                    cwd: None,
                    scope: None,
                    since: at(since),
                }
            }
        };
        let prev = crate::scan::Lock {
            holder: Some(seat(7, false, 10)),
            waiting: vec![seat(5, true, 15)],
        };
        let now = crate::scan::Lock {
            holder: Some(seat(5, false, 20)),
            waiting: vec![seat(5, true, 15)],
        };
        let bodies: Vec<Known> = crate::scan::lock_changes(None, &prev)
            .iter()
            .chain(crate::scan::lock_changes(Some(&prev), &now).iter())
            .map(|c| crate::host::lock_change_event("h", "sim", c))
            .collect();
        let events: Vec<Event> = bodies
            .into_iter()
            .map(|b| ev(ActorKind::Host, b).into_event())
            .collect();
        let s = State::fold(&events);
        let r = &s.resources["h:sim"];
        assert_eq!(
            r.holder.as_ref().map(|h| (h.pid, h.since)),
            Some((5, at(20))),
            "the fresh take lands"
        );
        assert!(
            r.waiting.is_empty(),
            "the older queue entry of the holder's pid cannot re-land on this wire"
        );
    }

    #[test]
    fn refused_kills_keep_the_latest() {
        let events: Vec<Event> = (0..MAX_REFUSED as u32 + 3)
            .map(|pid| {
                agent_ev(Known::KillRefused(KillRefused {
                    host: "h".into(),
                    pid,
                    name: "zsh".into(),
                    reason: "your own ancestor".into(),
                }))
                .into_event()
            })
            .collect();
        let s = State::fold(&events);
        assert_eq!(s.refused_kills.len(), MAX_REFUSED);
        assert_eq!(s.refused_kills[0].pid, 3);
    }

    #[test]
    fn a_snapshot_without_watches_loads_and_only_the_named_hosts_latest_report_counts() {
        let mut v = serde_json::to_value(State::default()).unwrap();
        v.as_object_mut().unwrap().remove("watches");
        let s: State = serde_json::from_value(v).unwrap();
        assert!(s.watches.is_empty());
        let report = |host: &str, ok: bool| {
            ev(
                ActorKind::Host,
                Known::WatchReported(WatchReported {
                    host: host.into(),
                    name: "n".into(),
                    ok,
                    line: "l".into(),
                }),
            )
            .into_event()
        };
        // The actor is host:h; a report naming host g changes nothing.
        let evs = vec![report("h", false), report("g", true), report("g", false)];
        let s = State::fold(&evs);
        assert_eq!(s.watches.len(), 1, "{:?}", s.watches);
        assert!(s.watches.values().all(|w| !w.ok));
        let s = State::fold(&[report("h", false), report("h", true)]);
        assert!(
            s.watches.values().all(|w| w.ok),
            "the latest own report wins"
        );
        // #2714: one name in two repositories is two watches.
        let in_repo = |repo: &str, ok: bool| {
            let mut e = report("h", ok);
            e.project = repo.into();
            e
        };
        let s = State::fold(&[in_repo("o/a", false), in_repo("o/b", true)]);
        let seen: Vec<_> = s
            .watches
            .values()
            .map(|w| (w.repo.as_str(), w.ok))
            .collect();
        assert_eq!(seen, [("o/a", false), ("o/b", true)]);
    }

    #[test]
    fn refused_panes_keep_the_latest_with_who_typed() {
        let events: Vec<Event> = (0..MAX_REFUSED + 3)
            .map(|i| {
                agent_ev(Known::PaneRefused(PaneRefused {
                    host: "h".into(),
                    pane: format!("w{i}:p1"),
                    agent: "dv".into(),
                    command: "herdr pane send-text w:p1 hi".into(),
                }))
                .into_event()
            })
            .collect();
        let s = State::fold(&events);
        assert_eq!(s.refused_panes.len(), MAX_REFUSED);
        assert_eq!(s.refused_panes[0].pane, "w3:p1");
        assert_eq!(s.refused_panes[0].by, events[0].actor.id);
    }

    pub(super) fn spawn_req_ev(agent: &str, replaces: Option<&str>) -> Event {
        let name = agent.rsplit('/').next().unwrap_or(agent);
        let mut r: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": name, "agent": agent, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        r.replaces = replaces.map(str::to_string);
        ev(ActorKind::Host, Known::SpawnRequested(Box::new(r))).into_event()
    }

    /// #574: what a scoped token may assert about roots and replacements.
    #[test]
    fn a_scoped_writer_cannot_mint_a_root_or_replace_a_stranger() {
        let old = "agent:h/s/old";
        let mut s = State::default();
        s.apply(&spawn_req_ev(old, None));
        s.apply(&spawn_req_ev("agent:h/s/root", None));
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        s.apply(&role_led(old, Level::Implementer, Some("agent:h/s/lead")));
        let role_by = |who: &str, agent: &str, level| {
            from(
                who,
                Known::AgentRole(AgentRole {
                    agent: agent.into(),
                    level,
                    lead: None,
                    domain: None,
                }),
            )
            .into_event()
        };
        let spawn_by = |who: &str, replaces: Option<&str>, level: Option<Level>| {
            let mut r: SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": "new", "agent": "agent:h/s/new", "host": "h", "session": "s",
                "repo": "o/r", "branch": "b", "profile": "p", "brief": "x", "why": "t"
            }))
            .unwrap();
            r.replaces = replaces.map(str::to_string);
            r.level = level;
            from(who, Known::SpawnRequested(Box::new(r))).into_event()
        };
        let (lead, lead2, sub) = ("agent:h/s/lead", "agent:h/s/lead2", "agent:z/s/sub");
        let replacement = handoff_req_ev(lead2, lead);
        let mut asked = spawn_by("host:h", None, Some(Level::RootCoordinator));
        if let Body::Known(Known::SpawnRequested(r)) = &mut asked.body {
            r.agent = "agent:h/s/x".into();
        }
        s.apply(&prior_spawn_req_ev(lead));
        s.apply(&replacement);
        s.apply(&spawn_result_ev(&replacement, lead2, true, None));
        s.apply(&role_led(sub, Level::Implementer, Some(lead)));
        let root = Some(Level::RootCoordinator);
        let mut s2 = s.clone();
        let refuses = |e: &Event, host| s.refuses_provenance(e, host).is_some();
        let h = Some("h");
        // Roles: a stranger's root, and a stranger's role write, are refused.
        assert!(refuses(&role_by("agent:h/s/x", "agent:h/s/x", root), h));
        assert!(
            refuses(&role_by("agent:h/s/x", old, None), h),
            "clears another's role"
        );
        assert!(
            refuses(&role_by("agent:h/s/x", "agent:h/s/root", None), h),
            "clears the root"
        );
        // Allowed: a host for its own agent, the root for another, an agent for itself, its lead.
        assert!(
            refuses(&role_by("host:h", "agent:h/s/x", root), h),
            "no root spawn of x"
        );
        s2.apply(&asked);
        assert!(
            s2.refuses_provenance(&role_by("host:h", "agent:h/s/x", root), h)
                .is_none(),
            "a host declares the root it spawned"
        );
        assert!(!refuses(&role_by("agent:h/s/root", "agent:h/s/y", root), h));
        assert!(!refuses(
            &role_by("agent:h/s/x", "agent:h/s/x", Some(Level::Implementer)),
            h
        ));
        assert!(!refuses(&role_by("agent:h/s/lead", old, None), h));
        assert!(
            !refuses(&role_by("agent:h/s/x", "agent:h/s/x", root), None),
            "shared token"
        );
        // Spawn level: a scoped agent may not spawn a root; the root may.
        assert!(refuses(&spawn_by("agent:h/s/x", None, root), h));
        assert!(!refuses(&spawn_by("agent:h/s/root", None, root), h));
        assert!(
            refuses(&spawn_by("host:h", None, root), h),
            "no handoff of the root"
        );
        assert!(
            !refuses(&spawn_by("host:h", Some("agent:h/s/root"), root), h),
            "the root's own host handing it off"
        );
        assert!(
            refuses(&spawn_by("host:h", Some(old), root), h),
            "a handoff of someone else is no root's"
        );
        assert!(
            refuses(&spawn_by("host:z", None, root), Some("z")),
            "a host not the root's"
        );
        // A handoff's host repoints a sub-agent on another host, never to a root or a stranger.
        let repoint = |level, to: &str| {
            from(
                "host:h",
                Known::AgentRole(AgentRole {
                    agent: sub.into(),
                    level: Some(level),
                    lead: Some(to.into()),
                    domain: None,
                }),
            )
            .into_event()
        };
        assert!(!refuses(&repoint(Level::Implementer, lead2), h));
        assert!(refuses(&repoint(Level::RootCoordinator, lead2), h));
        assert!(refuses(&repoint(Level::Implementer, "agent:h/s/other"), h));
        // Replaces: a stranger is refused; the victim, its lead, the root and its own host pass.
        assert!(refuses(&spawn_by("agent:h/s/x", Some(old), None), h));
        assert!(
            refuses(&spawn_by("host:z", Some(old), None), Some("z")),
            "a foreign host"
        );
        assert!(!refuses(&spawn_by(old, Some(old), None), h));
        assert!(!refuses(&spawn_by("agent:h/s/lead", Some(old), None), h));
        assert!(!refuses(&spawn_by("agent:h/s/root", Some(old), None), h));
        assert!(!refuses(&spawn_by("host:h", Some(old), None), h));
    }

    pub(super) fn handoff_req_ev(agent: &str, replaces: &str) -> Event {
        spawn_req_ev(agent, Some(replaces))
    }

    /// A target spawn old enough that a legacy agent-id `replaces` resolves to it even when
    /// the test shaped the replacement request first.
    pub(super) fn prior_spawn_req_ev(agent: &str) -> Event {
        let mut e = spawn_req_ev(agent, None);
        e.ts -= chrono::Duration::minutes(1);
        e
    }

    pub(super) fn spawn_result_ev(re: &Event, agent: &str, ok: bool, error: Option<&str>) -> Event {
        Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: agent.into(),
                ok,
                pane: None,
                worktree: None,
                error: error.map(str::to_string),
                model: None,
            }),
        )
        .re(&re.id)
        .into_event()
    }

    pub(super) fn role(agent: &str, level: Level) -> Event {
        role_led(agent, level, None)
    }

    pub(super) fn role_led(agent: &str, level: Level, lead: Option<&str>) -> Event {
        ev(
            ActorKind::Agent,
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(Into::into),
                domain: None,
            }),
        )
        .into_event()
    }

    /// #548: the hub reads `agent.cleared` before any host writes it, so a rollback to it replays
    /// the log.
    #[test]
    fn agent_cleared_is_read() {
        let mut s = State::default();
        let cleared = Known::AgentCleared(AgentCleared {
            agent: "agent:h/s/a".into(),
        });
        let actor = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        s.apply(&Envelope::new(actor, "p", cleared).into_event());
        assert_eq!(s.unknown, 0);
    }

    #[test]
    fn unknown_events_are_counted_not_applied() {
        let mut v = serde_json::to_value(agent_ev(Known::TaskCreated(TaskCreated {
            title: "x".into(),
            url: None,
        })))
        .unwrap();
        v["type"] = "cost.spent".into();
        let e: Event = serde_json::from_value(v).unwrap();
        let s = State::fold([&e]);
        assert_eq!(s.unknown, 1);
        assert!(s.tasks.is_empty());
        assert_eq!(s.last.as_deref(), Some(e.id.as_str()));
    }

    #[test]
    fn newer_version_of_a_known_type_is_skipped() {
        let mut e = agent_ev(Known::TaskAssigned(TaskAssigned {
            expect: None,
            agent: "agent:h/s/a".into(),
            lead: None,
        }))
        .into_event();
        e.v = 2;
        let s = State::fold([&e]);
        assert_eq!(s.unknown, 1);
        assert_eq!(s.owner_of("task:p/1"), None);
    }

    #[test]
    fn late_state_change_does_not_revive_a_downed_agent() {
        let a = "agent:h/s/a".to_string();
        let mut s = State::default();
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
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentState(AgentStateChanged {
                    bg_job: None,
                    agent: a,
                    state: AgentState::Working,
                    session: None,
                }),
            )
            .into_event(),
        );
        assert!(s.agents.is_empty());
    }

    #[test]
    fn a_retire_is_answered_once_and_only_by_the_host_it_names() {
        use crate::event::{RetireRequested, RetireResult};
        let mut s = State::default();
        let req = by(
            "agent:mac/s/me",
            Known::RetireRequested(RetireRequested {
                agent: "agent:kir/s/dv-1".into(),
                host: "kir".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        );
        let id = req.id.clone();
        s.apply(&req.into_event());
        assert!(s.retires[&id].open());
        let answer = |host: &str, ok: bool| {
            by(
                host,
                Known::RetireResult(RetireResult {
                    agent: "agent:kir/s/dv-1".into(),
                    ok,
                    outcome: None,
                    text: format!("from {host}"),
                }),
            )
            .re(&id)
            .into_event()
        };
        s.apply(&answer("host:mac", true));
        assert!(s.retires[&id].open(), "another host cannot answer");
        s.apply(&answer("host:kir", false));
        s.apply(&answer("host:kir", true));
        let r = s.retires[&id].closed().unwrap();
        assert!(
            r.0 == crate::event::RetireOutcome::Refused && r.1 == "from host:kir",
            "the first answer stands"
        );
    }

    /// #1607: what holds a merge back is part of its requested state.
    #[test]
    fn a_merge_waits_until_its_gate_starts_or_it_is_answered() {
        use crate::event::{JobStarted, MergeRequested, MergeResult, MergeStarted, MergeWaiting};
        let mut s = State::default();
        let request = |s: &mut State| {
            let req = by(
                "agent:mac/s/me",
                Known::MergeRequested(MergeRequested {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: "abcdef1".into(),
                    host: "box".into(),
                    allow_pin_rewind: None,
                    skip_review: None,
                }),
            );
            let id = req.id.clone();
            s.apply(&req.into_event());
            id
        };
        let waits = |id: &str, host: &str, why: MergeWait| {
            by(host, Known::MergeWaiting(MergeWaiting { why }))
                .re(id)
                .into_event()
        };
        let update = MergeWait::SelfUpdate {
            target: "a".repeat(40),
        };
        let gate = MergeWait::gate(6);
        let starts = |id: &str| {
            by(
                "host:box",
                Known::JobStarted(JobStarted {
                    kind: "gate".into(),
                    target: "o/r#7@abcdef1".into(),
                    pid: 1,
                    started: Utc::now(),
                    output: "/log".into(),
                }),
            )
            .re(id)
            .into_event()
        };
        let answer = |id: &str| {
            let result = MergeResult {
                ok: true,
                text: "merged".into(),
            };
            by("host:box", Known::MergeResult(result))
                .re(id)
                .into_event()
        };

        let id = request(&mut s);
        assert_eq!(s.merges[&id].waiting(), None);
        s.apply(&waits(&id, "host:mac", gate.clone()));
        assert_eq!(
            s.merges[&id].waiting(),
            None,
            "another host does not say it"
        );
        s.apply(&waits(&id, "host:box", update.clone()));
        assert_eq!(s.merges[&id].waiting(), Some(&update));
        s.apply(&waits(&id, "host:box", gate.clone()));
        assert_eq!(s.merges[&id].waiting(), Some(&gate));
        s.apply(&starts(&id));
        s.apply(&waits(&id, "host:box", update.clone()));
        assert_eq!(s.merges[&id].run, MergeRun::Running, "a late wait");
        assert_eq!(s.merges[&id].waiting(), None);

        // A gate that is the host's own child says it has no job.
        let id = request(&mut s);
        let started = |host: &str| {
            by(host, Known::MergeStarted(MergeStarted {}))
                .re(&id)
                .into_event()
        };
        s.apply(&waits(&id, "host:box", gate.clone()));
        s.apply(&started("host:mac"));
        assert_eq!(s.merges[&id].waiting(), Some(&gate), "another host");
        s.apply(&started("host:box"));
        assert_eq!(s.merges[&id].run, MergeRun::Running);

        let id = request(&mut s);
        s.apply(&waits(&id, "host:box", gate.clone()));
        s.apply(&answer(&id));
        s.apply(&waits(&id, "host:box", update));
        s.apply(&starts(&id));
        assert_eq!(s.merges[&id].run, MergeRun::default(), "answered");
        assert_eq!(s.merges[&id].waiting(), None);
    }

    /// A state saved before `run` was on a merge still loads.
    #[test]
    fn a_merge_saved_without_its_run_is_requested() {
        let old = serde_json::json!({"request": {"repo": "o/r", "pr": 7, "sha": "abcdef1", "host": "box"},
            "by": "agent:mac/s/me", "project": "p", "since": "2026-01-01T00:00:00Z"});
        let m: Merge = serde_json::from_value(old).unwrap();
        assert_eq!(m.run, MergeRun::default());
    }

    #[test]
    fn a_merge_is_answered_once_and_only_by_the_host_it_names() {
        use crate::event::{MergeDone, MergeRequested, MergeResult};
        let mut s = State::default();
        let req = by(
            "agent:mac/s/me",
            Known::MergeRequested(MergeRequested {
                repo: "o/r".into(),
                pr: 7,
                sha: "abcdef1".into(),
                host: "box".into(),
                allow_pin_rewind: None,
                skip_review: None,
            }),
        );
        let id = req.id.clone();
        s.apply(&req.into_event());
        assert_eq!(s.merges[&id].by, "agent:mac/s/me");
        let answer = |host: &str, ok: bool| {
            by(
                host,
                Known::MergeResult(MergeResult {
                    ok,
                    text: format!("from {host}"),
                }),
            )
            .re(&id)
            .into_event()
        };
        s.apply(&answer("host:mac", true));
        assert!(s.merges[&id].result.is_none(), "another host cannot answer");
        s.apply(&answer("host:box", false));
        s.apply(&answer("host:box", true));
        let r = s.merges[&id].result.as_ref().unwrap();
        assert!(
            !r.ok && r.text == "from host:box",
            "the first answer stands"
        );
        let before = s.clone();
        s.apply(
            &by(
                "host:box",
                Known::MergeDone(MergeDone {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: "a".repeat(40),
                    commit: None,
                    skip_review: None,
                }),
            )
            .into_event(),
        );
        assert_eq!(
            s.merges, before.merges,
            "merge.done is a record in the log only"
        );
    }

    #[test]
    fn an_answered_ok_merge_outlives_the_prune_while_its_pr_lifecycle_is_open() {
        use crate::event::{MergeDone, MergeRequested, MergeResult};
        let t0 = "2026-12-06T10:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let mut s = State::default();
        let mut req = by(
            "agent:mac/s/me",
            Known::MergeRequested(MergeRequested {
                repo: "o/r".into(),
                pr: 7,
                sha: "a".repeat(40),
                host: "box".into(),
                allow_pin_rewind: None,
                skip_review: None,
            }),
        )
        .into_event();
        req.ts = t0;
        let id = req.id.clone();
        s.apply(&req);
        let mut result = by(
            "host:box",
            Known::MergeResult(MergeResult {
                ok: true,
                text: "merge issued".into(),
            }),
        )
        .re(&id)
        .into_event();
        result.ts = t0 + chrono::Duration::minutes(1);
        s.apply(&result);
        let tick = |at: DateTime<Utc>| {
            let mut e = by(
                "host:box",
                Known::MergeResult(MergeResult {
                    ok: false,
                    text: "unrelated".into(),
                }),
            )
            .re("no-such-request")
            .into_event();
            e.ts = at;
            e
        };
        s.apply(&tick(t0 + chrono::Duration::hours(25)));
        assert!(
            s.merges.contains_key(&id),
            "an issued merge is still the watcher evidence while the PR is open"
        );
        let mut done = by(
            "host:box",
            Known::MergeDone(MergeDone {
                repo: "o/r".into(),
                pr: 7,
                sha: "a".repeat(40),
                commit: Some("m".into()),
                skip_review: None,
            }),
        )
        .into_event();
        done.ts = t0 + chrono::Duration::hours(26);
        s.apply(&done);
        s.apply(&tick(t0 + chrono::Duration::hours(51)));
        assert!(
            !s.merges.contains_key(&id),
            "the terminal lifecycle no longer needs the request record"
        );
    }

    #[test]
    fn a_tree_sweep_is_answered_once_and_only_by_the_host_it_names() {
        let mut s = State::default();
        let req = by(
            "host:mac",
            Known::TreesRequested(TreesRequested {
                agent: "agent:mac/s/dv-1".into(),
                host: "box".into(),
                repo: "o/r".into(),
            }),
        )
        .re("retire-1");
        let id = req.id.clone();
        s.apply(&req.into_event());
        let w = &s.sweeps[&id];
        assert_eq!(w.request.host, "box");
        assert_eq!(w.retire.as_deref(), Some("retire-1"));
        assert_eq!(w.phase, SweepPhase::Requested);
        let answer = |host: &str, ok: bool, text: &str| {
            by(
                host,
                Known::TreesResult(TreesResult {
                    agent: "agent:mac/s/dv-1".into(),
                    ok,
                    text: text.into(),
                }),
            )
            .re(&id)
            .into_event()
        };
        s.apply(&answer("host:mac", true, "mac"));
        assert!(
            s.sweeps[&id].result().is_none(),
            "another host cannot answer"
        );
        s.apply(&answer("host:box", false, "no clone"));
        s.apply(&answer("host:box", true, "second"));
        assert_eq!(
            s.sweeps[&id].phase,
            SweepPhase::Failed {
                answer: TreesResult {
                    agent: "agent:mac/s/dv-1".into(),
                    ok: false,
                    text: "no clone".into()
                }
            },
            "the first answer stands; a second is refused"
        );
        // A request nobody answered within the host's pickup window is expired — derived,
        // since nothing writes it.
        let w = &s.sweeps[&id];
        assert!(!w.expired(w.since + crate::state::REQUEST_MAX_AGE));
        let mut s2 = State::default();
        s2.apply(&by("host:mac", Known::TreesRequested(w.request.clone())).into_event());
        let w2 = s2.sweeps.values().next().unwrap();
        assert!(
            w2.expired(w2.since + crate::state::REQUEST_MAX_AGE + chrono::Duration::seconds(1))
        );
    }

    pub(super) fn by(id: &str, body: Known) -> Envelope<Known> {
        let kind = if id.starts_with("host:") {
            ActorKind::Host
        } else {
            ActorKind::Agent
        };
        let actor = Actor {
            kind,
            id: id.into(),
        };
        Envelope::new(actor, "p", body)
    }

    fn update_result(host: &str, commit: &str) -> Known {
        Known::UpdateResult(UpdateResult {
            host: host.into(),
            outcome: crate::event::UpdateOutcome::Replaced {
                commit: commit.into(),
            },
        })
    }

    #[test]
    fn a_host_reports_when_its_process_started() {
        let mut s = State::default();
        let health = |uptime_s: Option<u64>| {
            ev(
                ActorKind::Host,
                Known::HostHealth(Box::new(HostHealth {
                    host: "h".into(),
                    numbers_apart: None,
                    held: None,
                    disk_free: 1,
                    disk_total: 2,
                    agents: 0,
                    machine: None,
                    disk: None,
                    repos: Vec::new(),
                    claude_untrusted: None,
                    commit: None,
                    behind_since: None,
                    renames: None,
                    succeeds: None,
                    gives: None,
                    scanned_at: None,
                    heavy_running: None,
                    heavy: None,
                    homebrew: None,
                    with_cleanup: None,
                    rotate_refused: None,
                    stats: uptime_s.map(|u| HostStats {
                        uptime_s: u,
                        ..HostStats::default()
                    }),
                    programs: None,
                })),
            )
            .into_event()
        };
        let e = health(Some(600));
        s.apply(&e);
        assert_eq!(
            s.hosts["h"].started,
            Some(e.ts - chrono::Duration::seconds(600))
        );
        s.apply(&health(None));
        assert_eq!(s.hosts["h"].started, None, "an old host says nothing");
    }

    /// #1644: `mux_down` follows the entry's kind, subject and missing `recovered_at`, never
    /// its words, and a report with no entry clears it.
    #[test]
    fn a_host_says_no_agent_can_start_there_from_the_unrecovered_entry_alone() {
        let mut s = State::default();
        let mut secs = 0;
        let mut report = |entries: serde_json::Value| {
            let data = serde_json::json!({
                "host": "h", "disk_free": 1, "disk_total": 2, "agents": 0,
                "stats": { "uptime_s": 1, "max_rss_kb": 0, "cpu_ms": 0, "rings": 0,
                    "ring_failures": 0, "herdr_errors": 1, "write_failures": 0, "spooled": 0,
                    "recent": entries },
            });
            let d = serde_json::from_value(data).unwrap();
            let mut e = ev(ActorKind::Host, Known::HostHealth(Box::new(d)));
            secs += 10;
            e.ts += chrono::Duration::seconds(secs);
            let e = e.into_event();
            s.apply(&e);
            (s.hosts["h"].mux_down.clone(), e.project)
        };
        let entry = |kind: &str, subject: &str, text: &str| serde_json::json!([{ "at": Utc::now(), "kind": kind, "subject": subject, "text": text }]);
        let own = format!("{NO_START}the herdr session `s` is not running.");
        let got = report(entry("herdr", MUX_SUBJECT, &own)).0;
        assert_eq!(got.as_deref(), Some(own.as_str()));
        // A host of today words it otherwise.
        let old = entry("herdr", "presence", "The watch on herdr's panes stopped.");
        let (got, session) = report(old.clone());
        let got = got.unwrap();
        assert!(got.starts_with(NO_START), "{got}");
        assert!(got.contains(&format!("`{session}`")), "{got}");
        // Two ways it went unreached are two entries: the newest is shown.
        let newer = format!("{NO_START}a newer reason.");
        let mut two = entry("herdr", MUX_SUBJECT, &own);
        let second = entry("herdr", MUX_SUBJECT, &newer)[0].clone();
        two.as_array_mut().unwrap().push(second);
        assert_eq!(report(two).0.as_deref(), Some(newer.as_str()));
        let mut recovered = old;
        recovered[0]["recovered_at"] = serde_json::json!(Utc::now());
        for quiet in [
            recovered,
            serde_json::json!([]),
            entry("herdr", "watch", &own),
            entry("ring", MUX_SUBJECT, &own),
        ] {
            assert!(report(entry("herdr", MUX_SUBJECT, &own)).0.is_some());
            assert_eq!(report(quiet.clone()).0, None, "{quiet}");
        }
    }

    /// #1332: the report of a host that has not read its repositories yet keeps the earlier ones;
    /// one that has read them replaces them, also with none.
    #[test]
    fn a_startup_health_keeps_the_repos_and_agents_reported_before() {
        let mut s = State::default();
        let mut secs = 0;
        let mut report = |s: &mut State, mut data: serde_json::Value| {
            data["host"] = "h".into();
            data["disk_free"] = 1.into();
            data["disk_total"] = 2.into();
            let d: HostHealth = serde_json::from_value(data).unwrap();
            let mut e = ev(ActorKind::Host, Known::HostHealth(Box::new(d)));
            secs += 10;
            e.ts += chrono::Duration::seconds(secs);
            s.apply(&e.into_event());
        };
        let start = serde_json::json!({ "agents": 0, "commit": "new" });
        report(&mut s, start.clone());
        assert!(!s.hosts["h"].repos_known(), "never reported");
        let sampled = serde_json::json!({ "sampled_at": Utc::now(), "breakdown": [] });
        report(
            &mut s,
            serde_json::json!({
                "agents": 3, "repos": ["o/r"], "claude_untrusted": ["o/r"], "disk": sampled,
            }),
        );
        report(&mut s, start);
        let h = &s.hosts["h"];
        assert_eq!(
            (h.repos.as_slice(), h.agents),
            (&["o/r".to_string()][..], 3)
        );
        assert_eq!(h.claude_untrusted, Some(vec!["o/r".to_string()]));
        assert_eq!(
            h.commit.as_deref(),
            Some("new"),
            "the rest is the new report's"
        );
        // Running, but its repositories unreadable: the agents are counted.
        report(&mut s, serde_json::json!({ "agents": 1, "disk": sampled }));
        let h = &s.hosts["h"];
        assert_eq!((h.repos.len(), h.agents), (1, 1));
        report(
            &mut s,
            serde_json::json!({ "agents": 0, "claude_untrusted": [], "disk": sampled }),
        );
        let h = &s.hosts["h"];
        assert!(h.repos.is_empty() && h.repos_known(), "it serves none now");
    }

    /// #1526: a breakdown left out is told from one measured and empty by its `breakdown_at`.
    #[test]
    fn a_health_without_the_breakdown_keeps_the_one_of_the_same_measurement() {
        let mut s = State::default();
        let mut secs = 0;
        let mut report = |disk: serde_json::Value| {
            let data = serde_json::json!({
                "host": "h", "disk_free": 1, "disk_total": 2, "agents": 0, "disk": disk,
            });
            let d: HostHealth = serde_json::from_value(data).unwrap();
            let mut e = ev(ActorKind::Host, Known::HostHealth(Box::new(d)));
            secs += 60;
            e.ts += chrono::Duration::seconds(secs);
            s.apply(&e.into_event());
            let d = s.hosts["h"].disk.clone();
            d.map(|d| {
                (
                    d.sampled_at,
                    d.breakdown.into_iter().map(|e| e.path).collect::<Vec<_>>(),
                )
            })
        };
        let at = |m: i64| Utc::now() + chrono::Duration::minutes(m);
        let (t0, t1, t2) = (at(0), at(1), at(30));
        let had = |at, paths: &[&str]| {
            Some((at, paths.iter().map(|p| p.to_string()).collect::<Vec<_>>()))
        };
        let list = |p: &str| serde_json::json!([{ "root": "cache", "path": p, "bytes": 9 }]);
        // The shape every host writes today: the list in each report.
        let full = |at, m, p| serde_json::json!({ "sampled_at": at, "breakdown_at": m, "breakdown": list(p) });
        let short = |at, m| serde_json::json!({ "sampled_at": at, "breakdown_at": m });
        assert_eq!(report(full(t0, t0, "/a")), had(t0, &["/a"]));
        assert_eq!(report(full(t1, t0, "/a")), had(t1, &["/a"]));
        assert_eq!(report(short(t2, t0)), had(t2, &["/a"]), "left out: kept");
        assert_eq!(report(short(t2, t0)), had(t2, &["/a"]), "and again");
        assert_eq!(report(short(t2, t1)), had(t2, &[]), "measured, and empty");
        assert_eq!(
            report(full(t2, t2, "/b")),
            had(t2, &["/b"]),
            "measured anew"
        );
        let none = serde_json::json!({ "sampled_at": t2 });
        assert_eq!(
            report(none),
            had(t2, &[]),
            "never measured: nothing is kept"
        );
        assert_eq!(report(full(t2, t2, "/b")), had(t2, &["/b"]));
        // The report a host sends as it starts has no disk; the full one after it brings the list.
        assert_eq!(report(serde_json::Value::Null), None);
        assert_eq!(report(short(t2, t2)), had(t2, &[]), "nothing to keep");
    }

    /// #2791: each report says it anew, so neither an empty list nor a host rolled back to a
    /// build without the field leaves an old one standing.
    #[test]
    fn host_health_names_the_leads_whose_handover_is_refused_and_the_next_report_clears_them() {
        let old = serde_json::json!({"host": "h", "disk_free": 1, "disk_total": 2, "agents": 0});
        let with = |list: serde_json::Value| {
            let mut new = old.clone();
            new["rotate_refused"] = list;
            new
        };
        let refused = serde_json::json!([{"agent": "agent:h/s/lead", "why": "no profile"}]);
        let mut s = State::default();
        for (body, said) in [
            (old.clone(), 0),
            (with(refused.clone()), 1),
            (with(serde_json::json!([])), 0),
            (with(refused.clone()), 1),
            (old.clone(), 0),
        ] {
            let health: HostHealth = serde_json::from_value(body.clone()).unwrap();
            assert_eq!(serde_json::to_value(&health).unwrap(), body);
            s.apply(&by("host:h", Known::HostHealth(Box::new(health))).into_event());
            let host = &s.hosts["h"];
            assert_eq!(host.rotate_refused.len(), said, "{body}");
            // An older snapshot has no such key, and a newer one may say more of a lead.
            let mut kept = serde_json::to_value(host).unwrap();
            assert_eq!(kept.get("rotate_refused").is_some(), said > 0);
            if said > 0 {
                assert_eq!(kept["rotate_refused"], refused);
                kept["rotate_refused"][0]["later"] = 1.into();
            }
            assert_eq!(&serde_json::from_value::<Host>(kept).unwrap(), host);
        }
    }

    #[test]
    fn host_health_says_a_homebrew_install_and_an_older_report_does_not() {
        // The shape every host writes now: no `homebrew`.
        let old = serde_json::json!({"host": "h", "disk_free": 1, "disk_total": 2, "agents": 0});
        let mut new = old.clone();
        new["homebrew"] = true.into();
        let mut s = State::default();
        for (body, said) in [(&old, false), (&new, true), (&old, false)] {
            let health: HostHealth = serde_json::from_value(body.clone()).unwrap();
            s.apply(&by("host:h", Known::HostHealth(Box::new(health))).into_event());
            assert_eq!(s.hosts["h"].homebrew, said, "{body}");
        }
        assert_eq!(
            serde_json::to_value(&s.hosts["h"]).unwrap().get("homebrew"),
            None
        );
    }

    #[test]
    fn an_older_host_health_does_not_rewind_the_record() {
        let mut s = State::default();
        let health = |commit: &str, plus: i64| {
            let mut e = ev(
                ActorKind::Host,
                Known::HostHealth(Box::new(HostHealth {
                    host: "h".into(),
                    disk_free: 1,
                    disk_total: 2,
                    agents: 0,
                    machine: None,
                    disk: None,
                    repos: Vec::new(),
                    numbers_apart: None,
                    held: None,
                    claude_untrusted: None,
                    commit: Some(commit.into()),
                    behind_since: None,
                    renames: None,
                    succeeds: None,
                    gives: None,
                    scanned_at: None,
                    heavy_running: None,
                    heavy: None,
                    homebrew: None,
                    with_cleanup: None,
                    rotate_refused: None,
                    stats: None,
                    programs: None,
                })),
            );
            e.ts += chrono::Duration::seconds(plus);
            e.into_event()
        };
        let first = health("aaa", 10);
        let at = first.ts;
        s.apply(&first);
        // Folded late: a heartbeat older than the stored one rewinds nothing.
        s.apply(&health("bbb", 5));
        assert_eq!(
            s.hosts["h"].commit.as_deref(),
            Some("aaa"),
            "a late older heartbeat is refused"
        );
        assert_eq!(s.hosts["h"].ts, at);
        // A newer one replaces.
        s.apply(&health("ccc", 20));
        assert_eq!(s.hosts["h"].commit.as_deref(), Some("ccc"));
    }

    #[test]
    fn an_update_request_remembers_the_one_host_it_asks() {
        let mut s = State::default();
        let ask = |host: Option<&str>| {
            ev(
                ActorKind::Host,
                Known::UpdateRequested(UpdateRequested {
                    host: host.map(String::from),
                    target: None,
                }),
            )
            .into_event()
        };
        let (all, one) = (ask(None), ask(Some("h")));
        s.apply(&all);
        s.apply(&one);
        assert_eq!(s.updates[&all.id].host, None);
        assert_eq!(s.updates[&one.id].host.as_deref(), Some("h"));
    }

    #[test]
    fn each_host_answers_its_own_update_once_and_the_request_is_pruned_after_a_day() {
        let req = by(
            "agent:h/s/a",
            Known::UpdateRequested(UpdateRequested::default()),
        );
        let id = req.id.clone();
        let mut s = State::default();
        s.apply(&req.into_event());
        assert_eq!(s.updates[&id].by, "agent:h/s/a");
        assert!(s.updates[&id].results.is_empty());
        // another host may not answer for h1
        let forged = by("host:h2", update_result("h1", "bad")).re(&id);
        s.apply(&forged.into_event());
        assert!(s.updates[&id].results.is_empty());
        for (actor, host, commit) in [("h1", "h1", "abc"), ("h1", "h1", "x"), ("h2", "h2", "def")] {
            let e = by(&format!("host:{actor}"), update_result(host, commit)).re(&id);
            s.apply(&e.into_event());
        }
        let got: Vec<_> = s.updates[&id]
            .results
            .iter()
            .map(|(h, r)| (h.as_str(), r.commit().unwrap()))
            .collect();
        assert_eq!(
            got,
            [("h1", "abc"), ("h2", "def")],
            "the first answer stands"
        );
        let mut late = by("host:h1", update_result("h1", "x")).re("other");
        late.ts += UPDATE_KEPT + chrono::Duration::seconds(1);
        s.apply(&late.into_event());
        assert!(s.updates.is_empty(), "pruned a day after the request");
    }

    #[test]
    fn an_old_shape_request_and_answer_parse_strictly_and_fold() {
        let req = by(
            "host:h",
            Known::UpdateRequested(UpdateRequested {
                host: Some("h".into()),
                target: None,
            }),
        );
        let id = req.id.clone();
        let mut wire =
            serde_json::to_value(by("host:h", update_result("h", "abc")).re(&id)).unwrap();
        // The literal old writer's data, and the combination its reader also took.
        for (data, want) in [
            (
                serde_json::json!({"host": "h", "ok": true, "commit": "abc"}),
                Some("abc"),
            ),
            (serde_json::json!({"host": "h", "ok": true}), None),
        ] {
            wire["data"] = data;
            let mut s = State::default();
            s.apply(&req.clone().into_event());
            s.apply(&crate::event::parse_strict(&wire).unwrap().into_event());
            let got = &s.updates[&id].results["h"];
            assert!(got.ok());
            assert_eq!(got.commit(), want);
        }
    }

    #[test]
    fn an_update_request_remembers_the_target_it_was_asked_for() {
        let mut s = State::default();
        let req = by(
            "host:h",
            Known::UpdateRequested(UpdateRequested {
                host: Some("h".into()),
                target: Some("abc".into()),
            }),
        );
        let id = req.id.clone();
        s.apply(&req.into_event());
        assert_eq!(s.updates[&id].target.as_deref(), Some("abc"));
    }

    #[test]
    fn each_update_outcome_folds_its_own_state() {
        let req = by(
            "host:h",
            Known::UpdateRequested(UpdateRequested {
                host: Some("h".into()),
                target: None,
            }),
        );
        let id = req.id.clone();
        for (data, want) in [
            (
                serde_json::json!({"host": "h", "outcome": {"status": "current", "commit": "abc"}}),
                HostUpdate::Current {
                    commit: Some("abc".into()),
                },
            ),
            // A skipped pull leaves the host on the commit it ran: current, not updated.
            (
                serde_json::json!({"host": "h", "outcome": {"status": "skipped", "running": "abc", "target": "def"}}),
                HostUpdate::Current {
                    commit: Some("abc".into()),
                },
            ),
            (
                serde_json::json!({"host": "h", "outcome": {"status": "replaced", "commit": "def"}}),
                HostUpdate::Updated {
                    commit: Some("def".into()),
                },
            ),
            (
                serde_json::json!({"host": "h", "outcome": {"status": "failed", "running": "abc", "error": "boom"}}),
                HostUpdate::Failed {
                    commit: Some("abc".into()),
                    error: Some("boom".into()),
                },
            ),
        ] {
            let mut wire =
                serde_json::to_value(by("host:h", update_result("h", "x")).re(&id)).unwrap();
            wire["data"] = data;
            let mut s = State::default();
            s.apply(&req.clone().into_event());
            s.apply(&crate::event::parse_strict(&wire).unwrap().into_event());
            assert_eq!(s.updates[&id].results["h"], want);
        }
    }

    #[test]
    fn update_answers_in_state_keep_the_shape_old_binaries_read() {
        let u = Update {
            by: "host:h".into(),
            since: Utc::now(),
            host: None,
            target: None,
            results: [(
                "h".to_string(),
                HostUpdate::Failed {
                    commit: Some("aaa".into()),
                    error: Some("boom".into()),
                },
            )]
            .into(),
        };
        let wire = serde_json::to_value(&u).unwrap();
        assert_eq!(
            wire["results"]["h"],
            serde_json::json!({"host": "h", "ok": false, "commit": "aaa", "error": "boom"})
        );
        assert_eq!(serde_json::from_value::<Update>(wire).unwrap(), u);
        // `current` and `updated` share the one `ok` shape old binaries read; reading it back
        // keeps `updated`, the answer the old fold made of it.
        let u = Update {
            results: [(
                "h".to_string(),
                HostUpdate::Current {
                    commit: Some("aaa".into()),
                },
            )]
            .into(),
            ..u
        };
        let wire = serde_json::to_value(&u).unwrap();
        assert_eq!(
            wire["results"]["h"],
            serde_json::json!({"host": "h", "ok": true, "commit": "aaa"})
        );
        assert_eq!(
            serde_json::from_value::<Update>(wire).unwrap().results["h"],
            HostUpdate::Updated {
                commit: Some("aaa".into())
            }
        );
    }

    #[test]
    fn an_update_request_for_one_host_refuses_another_hosts_answer() {
        let req = by(
            "host:h",
            Known::UpdateRequested(UpdateRequested {
                host: Some("h".into()),
                target: None,
            }),
        );
        let id = req.id.clone();
        let mut s = State::default();
        s.apply(&req.into_event());
        let answer = by("host:other", update_result("other", "abc")).re(&id);
        s.apply(&answer.into_event());
        assert!(
            s.updates[&id].results.is_empty(),
            "a request for h does not take other's answer"
        );
    }

    #[test]
    fn a_disk_sweep_ask_is_answered_once_by_the_host_it_names_and_pruned_after_a_day() {
        use crate::event::{SweepRequested, SweepResult};
        let answer = |h: &str, r: &str| {
            Known::SweepResult(SweepResult {
                host: h.into(),
                report: r.into(),
            })
        };
        let req = by(
            "agent:h/s/a",
            Known::SweepRequested(SweepRequested {
                host: Some("h1".into()),
            }),
        );
        let id = req.id.clone();
        let mut s = State::default();
        s.apply(&req.into_event());
        assert_eq!(s.disk_sweeps[&id].by, "agent:h/s/a");
        assert_eq!(s.disk_sweeps[&id].host.as_deref(), Some("h1"));
        let forged = by("host:h2", answer("h1", "bad")).re(&id);
        s.apply(&forged.into_event());
        assert!(
            s.disk_sweeps[&id].results.is_empty(),
            "another host may not answer for h1"
        );
        s.apply(&by("host:h2", answer("h2", "bad")).re(&id).into_event());
        assert!(
            s.disk_sweeps[&id].results.is_empty(),
            "a host the ask did not name may not answer it (#527)"
        );
        for r in ["freed 1.0 GB", "again"] {
            s.apply(&by("host:h1", answer("h1", r)).re(&id).into_event());
        }
        assert_eq!(
            s.disk_sweeps[&id].results["h1"].report, "freed 1.0 GB",
            "first answer stands"
        );
        let mut late = by("host:h1", answer("h1", "x")).re("other");
        late.ts += UPDATE_KEPT + chrono::Duration::seconds(1);
        s.apply(&late.into_event());
        assert!(s.disk_sweeps.is_empty(), "pruned a day after the request");
    }

    #[test]
    fn a_failed_update_outlives_the_day_while_its_host_runs_the_commit_it_failed_on() {
        let mut s = State::default();
        let health = |commit: &str, plus: i64| {
            let mut e = ev(
                ActorKind::Host,
                Known::HostHealth(Box::new(HostHealth {
                    host: "h".into(),
                    disk_free: 1,
                    disk_total: 2,
                    agents: 0,
                    machine: None,
                    disk: None,
                    repos: Vec::new(),
                    numbers_apart: None,
                    held: None,
                    claude_untrusted: None,
                    commit: Some(commit.into()),
                    behind_since: None,
                    renames: None,
                    succeeds: None,
                    gives: None,
                    scanned_at: None,
                    heavy_running: None,
                    heavy: None,
                    homebrew: None,
                    with_cleanup: None,
                    rotate_refused: None,
                    stats: None,
                    programs: None,
                })),
            );
            e.ts += chrono::Duration::seconds(plus);
            e.into_event()
        };
        let req = by("host:h", Known::UpdateRequested(UpdateRequested::default()));
        let id = req.id.clone();
        s.apply(&req.into_event());
        s.apply(&health("aaa", 1));
        let mut fail = ev(
            ActorKind::Host,
            Known::UpdateResult(UpdateResult {
                host: "h".into(),
                outcome: crate::event::UpdateOutcome::Failed {
                    running: Some("aaa".into()),
                    error: "boom".into(),
                },
            }),
        )
        .re(&id);
        fail.ts += chrono::Duration::seconds(2);
        s.apply(&fail.into_event());
        // A day and a bit later the host still runs aaa: kept.
        s.apply(&health("aaa", UPDATE_KEPT.num_seconds() + 60));
        assert_eq!(s.updates.len(), 1, "kept while on aaa");
        // It moved on: pruned.
        s.apply(&health("bbb", UPDATE_KEPT.num_seconds() + 120));
        assert!(s.updates.is_empty(), "history once it runs another commit");
    }

    #[test]
    fn only_the_newest_failed_update_per_host_outlives_the_day() {
        let mut s = State::default();
        let health = |plus: i64| {
            let mut e = ev(
                ActorKind::Host,
                Known::HostHealth(Box::new(HostHealth {
                    host: "h".into(),
                    disk_free: 1,
                    disk_total: 2,
                    agents: 0,
                    machine: None,
                    disk: None,
                    repos: Vec::new(),
                    numbers_apart: None,
                    held: None,
                    claude_untrusted: None,
                    commit: Some("aaa".into()),
                    behind_since: None,
                    renames: None,
                    succeeds: None,
                    gives: None,
                    scanned_at: None,
                    heavy_running: None,
                    heavy: None,
                    homebrew: None,
                    with_cleanup: None,
                    rotate_refused: None,
                    stats: None,
                    programs: None,
                })),
            );
            e.ts += chrono::Duration::seconds(plus);
            e.into_event()
        };
        s.apply(&health(1));
        let mut ids = Vec::new();
        for hour in [0, 2] {
            let mut req = by("host:h", Known::UpdateRequested(UpdateRequested::default()));
            req.ts += chrono::Duration::hours(hour);
            ids.push(req.id.clone());
            s.apply(&req.into_event());
            let mut fail = ev(
                ActorKind::Host,
                Known::UpdateResult(UpdateResult {
                    host: "h".into(),
                    outcome: crate::event::UpdateOutcome::Failed {
                        running: Some("aaa".into()),
                        error: "no".into(),
                    },
                }),
            )
            .re(&ids[ids.len() - 1]);
            fail.ts += chrono::Duration::hours(hour) + chrono::Duration::seconds(1);
            s.apply(&fail.into_event());
        }
        // 23 h after the first: both fit the day.
        s.apply(&health(23 * 3600));
        assert_eq!(s.updates.len(), 2);
        // 25 h after the first: past the day and not the newest, so gone; the second stays.
        s.apply(&health(25 * 3600));
        assert_eq!(s.updates.keys().collect::<Vec<_>>(), [&ids[1]]);
        // 30 h after the first, 28 h after the second: kept as the newest failure on aaa.
        s.apply(&health(30 * 3600));
        assert_eq!(s.updates.keys().collect::<Vec<_>>(), [&ids[1]]);
    }

    #[test]
    fn the_newest_failure_is_kept_per_host_and_only_one_on_the_hosts_current_commit() {
        let trigger = ev(
            ActorKind::Host,
            Known::HostHealth(Box::new(HostHealth {
                host: "other".into(),
                disk_free: 1,
                disk_total: 2,
                agents: 0,
                machine: None,
                disk: None,
                repos: Vec::new(),
                numbers_apart: None,
                held: None,
                claude_untrusted: None,
                commit: None,
                behind_since: None,
                renames: None,
                succeeds: None,
                gives: None,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: None,
                with_cleanup: None,
                rotate_refused: None,
                stats: None,
                programs: None,
            })),
        )
        .into_event();
        let now = trigger.ts;
        let host = |commit: &str| Host {
            session: String::new(),
            with_cleanup: Vec::new(),
            rotate_refused: Vec::new(),
            disk_free: 50_000_000_000,
            disk_total: 100_000_000_000,
            agents: 0,
            machine: None,
            disk: None,
            repos: Vec::new(),
            mux_down: None,
            away: None,
            no_check: None,
            claude_untrusted: None,
            commit: Some(commit.into()),
            behind_since: None,
            held: None,
            renames: false,
            succeeds: false,
            gives: false,
            scanned_at: None,
            heavy_running: None,
            heavy: None,
            homebrew: false,
            ts: now,
            started: None,
            programs: Vec::new(),
        };
        let res = |h: &str, ok: bool, commit: Option<&str>| {
            let r = if ok {
                HostUpdate::Updated {
                    commit: Some(commit.unwrap_or("abc1234").to_string()),
                }
            } else {
                HostUpdate::Failed {
                    commit: commit.map(String::from),
                    error: Some("no".to_string()),
                }
            };
            (h.to_string(), r)
        };
        let up = |hours: i64, results: Vec<(String, HostUpdate)>| Update {
            by: "host:x".into(),
            since: now - chrono::Duration::hours(hours),
            host: None,
            target: None,
            results: results.into_iter().collect(),
        };
        let mut s = State::default();
        s.hosts.insert("a".into(), host("aaa"));
        s.hosts.insert("b".into(), host("bbb"));
        // Each host's newest failure on its own commit survives; each older one goes.
        s.updates
            .insert("a-old".into(), up(60, vec![res("a", false, Some("aaa"))]));
        s.updates
            .insert("a-new".into(), up(40, vec![res("a", false, Some("aaa"))]));
        s.updates
            .insert("b-old".into(), up(70, vec![res("b", false, Some("bbb"))]));
        s.updates
            .insert("b-new".into(), up(50, vec![res("b", false, Some("bbb"))]));
        // One update failing on both hosts stays while either needs it.
        s.updates.insert(
            "both".into(),
            up(
                30,
                vec![res("a", false, Some("aaa")), res("b", false, Some("bbb"))],
            ),
        );
        // A newer one that failed on another commit, or succeeded, does not displace the
        // newest failure on the commit the host runs.
        s.updates.insert(
            "a-elsewhere".into(),
            up(26, vec![res("a", false, Some("zzz"))]),
        );
        s.updates
            .insert("a-ok".into(), up(25, vec![res("a", true, Some("aaa"))]));
        s.updates.insert("fresh".into(), up(1, vec![]));
        s.apply(&trigger);
        let mut left: Vec<&str> = s.updates.keys().map(String::as_str).collect();
        left.sort();
        assert_eq!(left, ["both", "fresh"], "{left:?}");
    }

    #[test]
    fn a_later_success_ends_the_retention_of_an_older_failure() {
        let trigger = ev(
            ActorKind::Host,
            Known::HostHealth(Box::new(HostHealth {
                host: "a".into(),
                disk_free: 1,
                disk_total: 2,
                agents: 0,
                machine: None,
                disk: None,
                repos: Vec::new(),
                numbers_apart: None,
                held: None,
                claude_untrusted: None,
                commit: Some("aaa".into()),
                behind_since: None,
                renames: None,
                succeeds: None,
                gives: None,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: None,
                with_cleanup: None,
                rotate_refused: None,
                stats: None,
                programs: None,
            })),
        )
        .into_event();
        let now = trigger.ts;
        let answer = |hours: i64, ok: bool| Update {
            by: "host:x".into(),
            since: now - chrono::Duration::hours(hours),
            host: None,
            target: None,
            results: [(
                "a".to_string(),
                if ok {
                    HostUpdate::Updated {
                        commit: Some("aaa".to_string()),
                    }
                } else {
                    HostUpdate::Failed {
                        commit: Some("aaa".to_string()),
                        error: Some("no".to_string()),
                    }
                },
            )]
            .into(),
        };
        let mut s = State::default();
        s.updates.insert("failed".into(), answer(40, false));
        s.updates.insert("current".into(), answer(30, true));
        s.apply(&trigger);
        assert!(
            s.updates.is_empty(),
            "cleared by the later success: {:?}",
            s.updates.keys()
        );
        // The other way round, the failure is the newest answer and stays.
        s.updates.insert("current".into(), answer(40, true));
        s.updates.insert("failed".into(), answer(30, false));
        s.apply(&trigger);
        assert_eq!(s.updates.keys().collect::<Vec<_>>(), ["failed"]);
    }

    #[test]
    fn host_health_carries_the_commit() {
        let health = Known::HostHealth(Box::new(HostHealth {
            host: "h1".into(),
            numbers_apart: None,
            held: None,
            disk_free: 1,
            disk_total: 2,
            agents: 0,
            machine: Some(MachineStats {
                load1: 1.0,
                load5: 2.0,
                load15: 3.0,
                cores: 8,
                memory_used: 4_000_000_000,
                memory_total: 8_000_000_000,
                ..Default::default()
            }),
            disk: Some(DiskReport {
                sampled_at: Utc::now(),
                breakdown_at: None,
                breakdown: vec![DiskEntry {
                    root: "home".into(),
                    path: "/u/big".into(),
                    bytes: 9,
                    agent: None,
                }],
            }),
            repos: vec!["o/r".into()],
            claude_untrusted: None,
            stats: None,
            commit: Some("abc".into()),
            behind_since: None,
            renames: None,
            succeeds: None,
            gives: None,
            scanned_at: None,
            heavy_running: None,
            heavy: None,
            homebrew: None,
            with_cleanup: None,
            rotate_refused: None,
            programs: None,
        }));
        let mut s = State::default();
        s.apply(&by("host:h1", health).into_event());
        let h = &s.hosts["h1"];
        assert_eq!(h.commit.as_deref(), Some("abc"));
        assert_eq!(h.machine.as_ref().map(|m| m.cores), Some(8));
        assert_eq!(h.disk_breakdown(1), vec!["/u/big 0.0 GB".to_string()]);
        assert_eq!(h.repos, vec!["o/r".to_string()]);
    }

    /// A `READY` tell naming the PR, as an implementer reports it.
    pub(super) fn ready_by(agent: &str, repo: &str, pr: u64, sha: &str) -> Event {
        let mut e = ev(
            ActorKind::Agent,
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "READY".into(),
                reference: format!("{repo}#{pr}"),
                text: format!("gates green at {sha}"),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        e.actor.id = agent.into();
        e.into_event()
    }

    /// #1216: a new life with no `agent.down` keeps nothing of the old one; a re-up of the
    /// same life keeps it all.
    #[test]
    fn a_new_life_without_a_down_drops_the_old_lifes_records() {
        let a = "agent:h/s/a";
        let up = |pane: &str| {
            ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: Some(pane.into()),
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        s.apply(&up("w:p1"));
        let now = Utc::now();
        let what = "READY o/r#7".into();
        s.delivered.insert(a.into(), Delivered { what, since: now });
        s.told.insert(a.into(), now);
        s.first_cwd.insert(a.into(), "/tree".into());
        s.apply(&ready_by(
            a,
            "o/r",
            7,
            "0123456789abcdef0123456789abcdef01234567",
        ));
        s.apply(&up("w:p1"));
        assert!(s.delivered.contains_key(a) && s.first_cwd.contains_key(a));
        s.apply(&up("w:p2"));
        assert!(!s.delivered.contains_key(a), "a new life delivered nothing");
        assert!(!s.told.contains_key(a) && !s.first_cwd.contains_key(a));
        assert!(!s.reports.contains_key(a));
    }

    /// #2007, the wire rule: a report with no program list reads as ever, and one with it too.
    #[test]
    fn old_and_new_shape_host_reports_both_fold() {
        let programs = serde_json::json!([{ "kind": "claude", "source": "built-in" }]);
        for listed in [None, Some(programs)] {
            let mut data = serde_json::json!({
                "host": "h", "disk_free": 1, "disk_total": 2, "agents": 0
            });
            if let Some(programs) = &listed {
                data["programs"] = programs.clone();
            }
            let e = crate::event::parse_strict(&serde_json::json!({
                "id": ulid::Ulid::new().to_string(),
                "v": 1,
                "ts": "2026-01-01T00:00:00Z", "project": "p",
                "actor": { "kind": "host", "id": "host:h" },
                "type": "host.health",
                "data": data,
            }))
            .unwrap()
            .into_event();
            let s = State::fold([&e]);
            assert_eq!(s.hosts["h"].programs.len(), usize::from(listed.is_some()));
            // A report without the list leaves the one before.
            let mut bare = e.clone();
            bare.id = ulid::Ulid::new().to_string();
            if let Body::Known(Known::HostHealth(d)) = &mut bare.body {
                d.programs = None;
            }
            let after = State::fold([&e, &bare]);
            assert_eq!(after.hosts["h"].programs, s.hosts["h"].programs);
        }
    }

    /// An older host's sample names no session, a newer one does, and a later one may carry more:
    /// each parses and folds.
    #[test]
    fn old_and_new_shape_usage_samples_both_fold() {
        let a = "agent:h/s/a";
        let up = ev(
            ActorKind::Host,
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            }),
        )
        .into_event();
        let mut s = State::fold([&up]);
        for (cwd, extra) in [
            ("/w/old", serde_json::json!({})),
            ("/w/new", serde_json::json!({ "session": up.id })),
            (
                "/w/next",
                serde_json::json!({ "session": up.id, "later": 1 }),
            ),
        ] {
            let mut data = extra;
            data["agent"] = a.into();
            data["cwd"] = cwd.into();
            let e = crate::event::parse_strict(&serde_json::json!({
                "id": ulid::Ulid::new().to_string(),
                "v": 1,
                "ts": "2026-01-01T00:00:00Z",
                "actor": { "kind": "host", "id": "host:h" },
                "project": "p",
                "type": "agent.usage",
                "data": data,
            }))
            .unwrap_or_else(|_| panic!("{cwd} is refused"));
            s.apply(&e.into_event());
            let got = s.agents[a].usage.as_ref().and_then(|u| u.cwd.as_deref());
            assert_eq!(got, Some(cwd));
        }
    }

    #[test]
    fn a_spawn_result_for_a_tree_a_retire_owns_is_refused_until_the_retire_ends() {
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t", "worktree": "/w/a"
        }))
        .unwrap();
        let request = ev(ActorKind::Agent, Known::SpawnRequested(Box::new(req)));
        let id = request.id.clone();
        let result = || {
            ev(
                ActorKind::Host,
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: "agent:h/s/a".into(),
                    ok: true,
                    pane: Some("p".into()),
                    worktree: Some("/w/a".into()),
                    error: None,
                    model: None,
                }),
            )
            .re(&id)
        };
        let failure = || {
            ev(
                ActorKind::Host,
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: "agent:h/s/a".into(),
                    ok: false,
                    pane: None,
                    worktree: None,
                    error: Some("stale".into()),
                    model: None,
                }),
            )
            .re(&id)
        };
        let t0 = Utc::now();
        let retiring = |path: &str| {
            ev(
                ActorKind::Host,
                Known::WorktreeRetiring(crate::event::WorktreeRetiring {
                    host: "h".into(),
                    path: path.into(),
                    by: "h".into(),
                    at: t0,
                    agent: None,
                }),
            )
        };
        let ended = |done| {
            ev(
                ActorKind::Host,
                Known::WorktreeRetireEnded(crate::event::WorktreeRetireEnded {
                    host: "h".into(),
                    path: "/w/a".into(),
                    done,
                    at: t0,
                }),
            )
        };
        let answered = |evs: Vec<Envelope<Known>>| {
            let evs: Vec<Event> = evs.into_iter().map(Envelope::into_event).collect();
            State::fold(&evs).spawns[&id].result().is_some()
        };
        assert!(
            answered(vec![request.clone(), result()]),
            "control: it answers"
        );
        assert!(!answered(vec![request.clone(), retiring("/w/a"), result()]));
        assert!(
            answered(vec![request.clone(), retiring("/w/a"), failure()]),
            "a failure launches nothing: the claim can be resolved while the retire runs"
        );
        assert!(answered(vec![
            request.clone(),
            retiring("/w/other"),
            result()
        ]));
        for done in [true, false] {
            assert!(answered(vec![
                request.clone(),
                retiring("/w/a"),
                ended(done),
                result()
            ]));
        }
        // An ok that folds before its request is judged when the request lands: still refused
        // while a retire owns the tree, taken once that retire ended.
        assert!(!answered(vec![retiring("/w/a"), result(), request.clone()]));
        assert!(!answered(vec![result(), retiring("/w/a"), request.clone()]));
        assert!(answered(vec![
            retiring("/w/a"),
            ended(true),
            result(),
            request.clone()
        ]));
        assert!(
            answered(vec![retiring("/w/a"), failure(), request.clone()]),
            "an early failure is taken while the retire runs"
        );
    }
    /// #617 review: removing an outer tree removes a nested checkout with it, so a retire of
    /// the outer tree owns a spawn claiming the nested one. Containment is component-wise: a
    /// sibling whose path only starts with the same characters is not inside it.
    #[test]
    fn a_retire_owns_a_spawn_tree_inside_it_but_not_a_sibling_prefix() {
        let retiring = std::collections::BTreeMap::from([(
            worktree_key("h", "/w/a"),
            RetiringTree {
                by: "h".into(),
                at: Utc::now(),
                agent: None,
            },
        )]);
        let req = |path: &str| {
            serde_json::from_value::<SpawnRequested>(serde_json::json!({
                "name": "rv", "agent": "agent:h/s/rv", "host": "h", "session": "s", "repo": "r",
                "branch": "b", "profile": "p", "brief": "x", "why": "t", "worktree": path
            }))
            .unwrap()
        };
        assert!(retire_owns(&retiring, &req("/w/a")));
        assert!(retire_owns(&retiring, &req("/w/a/src/platform")));
        assert!(!retire_owns(&retiring, &req("/w/a2/src/platform")));
    }

    #[test]
    fn a_success_is_the_tree_its_result_reports_not_the_requests_spelling() {
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-1", "agent": "agent:h/s/dv-1", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t", "worktree": "/linked/wt"
        }))
        .unwrap();
        let request = ev(ActorKind::Agent, Known::SpawnRequested(Box::new(req))).into_event();
        let id = request.id.clone();
        let retiring = ev(
            ActorKind::Host,
            Known::WorktreeRetiring(crate::event::WorktreeRetiring {
                host: "h".into(),
                path: "/real/wt".into(),
                by: "h".into(),
                at: Utc::now(),
                agent: None,
            }),
        )
        .into_event();
        let result = spawn_answer(
            "h",
            &id,
            SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-1".into(),
                ok: true,
                pane: Some("p".into()),
                worktree: Some("/real/wt".into()),
                error: None,
                model: None,
            },
        );
        let folded = State::fold(&[request, retiring, result]);
        assert!(
            folded.spawns[&id].result().is_none(),
            "the retire owns the tree the success reports"
        );
    }

    #[test]
    fn a_success_for_a_tree_a_retire_owns_is_refused_whether_the_request_named_it() {
        let ask = spawn_ask(None);
        let id = ask.id.clone();
        let folded = fold_all(vec![
            ask,
            retire_ev("h", "h", "/w/new", None, Utc::now()),
            ok_answer(&id),
        ]);
        assert!(
            folded.spawns[&id].result().is_none(),
            "the answer itself says which tree the spawn landed in"
        );
    }

    fn retire_ev(
        host: &str,
        by: &str,
        path: &str,
        agent: Option<&str>,
        at: DateTime<Utc>,
    ) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: format!("host:{host}"),
            },
            "p",
            Known::WorktreeRetiring(crate::event::WorktreeRetiring {
                host: host.into(),
                path: path.into(),
                by: by.into(),
                at,
                agent: agent.map(Into::into),
            }),
        )
    }

    #[test]
    fn the_first_retire_to_start_keeps_the_tree() {
        let t0 = Utc::now();
        let s = fold_all(vec![
            retire_ev("h", "h", "/w/a", None, t0),
            retire_ev("h", "h", "/w/a", None, t0 + chrono::Duration::minutes(1)),
        ]);
        assert_eq!(s.retiring[&worktree_key("h", "/w/a")].at, t0);
    }

    #[test]
    fn a_retire_started_by_another_than_the_host_is_refused() {
        let s = fold_all(vec![retire_ev("h", "other", "/w/a", None, Utc::now())]);
        assert!(s.retiring.is_empty());
    }

    fn spawn_ask(worktree: Option<&str>) -> Envelope<Known> {
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t", "worktree": worktree
        }))
        .unwrap();
        ev(ActorKind::Agent, Known::SpawnRequested(Box::new(req)))
    }

    fn ok_answer(id: &str) -> Envelope<Known> {
        ev(
            ActorKind::Host,
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("p".into()),
                worktree: Some("/w/new".into()),
                error: None,
                model: None,
            }),
        )
        .re(id)
    }

    fn answered_after(retire: Envelope<Known>, worktree: Option<&str>) -> bool {
        let ask = spawn_ask(worktree);
        let id = ask.id.clone();
        fold_all(vec![ask, retire, ok_answer(&id)]).spawns[&id]
            .result()
            .is_some()
    }

    #[test]
    fn a_retire_marked_with_the_agent_owns_the_spawn_that_names_no_path() {
        let marked = |path| retire_ev("h", "h", path, Some("agent:h/s/a"), Utc::now());
        assert!(!answered_after(marked("/w/other"), None));
        // A request that names its own path is judged by that path alone.
        assert!(answered_after(marked("/w/other"), Some("/w/a")));
        assert!(!answered_after(marked("/w/a"), Some("/w/a")));
        // Another agent's marker owns nothing of this one's.
        let other = retire_ev("h", "h", "/w/x", Some("agent:h/s/b"), Utc::now());
        assert!(answered_after(other, None));
    }

    type Mk = fn(&str, &str, DateTime<Utc>) -> Envelope<Known>;
    fn retire_fixture() -> (Mk, Mk) {
        let start = |actor: &str, host: &str, at: DateTime<Utc>| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: format!("host:{actor}"),
                },
                "p",
                Known::WorktreeRetiring(crate::event::WorktreeRetiring {
                    host: host.into(),
                    path: "/w/a".into(),
                    by: host.into(),
                    at,
                    agent: None,
                }),
            )
        };
        let end = |actor: &str, host: &str, at: DateTime<Utc>| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: format!("host:{actor}"),
                },
                "p",
                Known::WorktreeRetireEnded(crate::event::WorktreeRetireEnded {
                    host: host.into(),
                    path: "/w/a".into(),
                    done: false,
                    at,
                }),
            )
        };
        (start, end)
    }

    fn fold_all(evs: Vec<Envelope<Known>>) -> State {
        let evs: Vec<Event> = evs.into_iter().map(Envelope::into_event).collect();
        State::fold(&evs)
    }

    #[test]
    fn a_retire_event_from_another_host_is_refused() {
        let (start, end) = retire_fixture();
        let t0 = Utc::now();
        let key = worktree_key("a", "/w/a");
        assert!(
            fold_all(vec![start("a", "a", t0)])
                .retiring
                .contains_key(&key),
            "control: the owning host starts it"
        );
        assert!(
            fold_all(vec![start("b", "a", t0)]).retiring.is_empty(),
            "host b cannot start host a's retire"
        );
        assert!(
            fold_all(vec![start("a", "a", t0), end("b", "a", t0)])
                .retiring
                .contains_key(&key),
            "host b cannot end host a's retire"
        );
        assert!(
            fold_all(vec![start("a", "a", t0), end("a", "a", t0)])
                .retiring
                .is_empty()
        );
    }

    #[test]
    fn an_end_of_an_older_attempt_does_not_clear_the_newer_one() {
        let (start, end) = retire_fixture();
        let (t0, t1) = (Utc::now(), Utc::now() + chrono::Duration::minutes(5));
        let key = worktree_key("a", "/w/a");
        // Attempt 0 ends, attempt 1 starts, then attempt 0's end arrives again, late.
        let s = fold_all(vec![
            start("a", "a", t0),
            end("a", "a", t0),
            start("a", "a", t1),
            end("a", "a", t0),
        ]);
        assert_eq!(
            s.retiring[&key].at, t1,
            "the late end of attempt 0 is refused"
        );
        let s = fold_all(vec![start("a", "a", t1), end("a", "a", t1)]);
        assert!(s.retiring.is_empty(), "control: its own end clears it");
    }

    #[test]
    fn a_worktree_state_observed_before_gone_does_not_bring_the_tree_back() {
        let state = |ts: DateTime<Utc>| {
            let mut e = ev(
                ActorKind::Host,
                Known::WorktreeState(WorktreeState {
                    host: "h".into(),
                    path: "/w/a".into(),
                    repo: "/r".into(),
                    branch: None,
                    head: "abc".into(),
                    unpushed: 0,
                    dirty: 0,
                    dirty_submodules: 0,
                    files: vec![],
                    last_commit: ts,
                    in_main: false,
                    herdr: false,
                }),
            );
            e.ts = ts;
            e
        };
        let mut gone = ev(
            ActorKind::Host,
            Known::WorktreeGone(crate::event::WorktreeGone {
                host: "h".into(),
                path: "/w/a".into(),
            }),
        );
        let t = Utc::now();
        gone.ts = t;
        let key = worktree_key("h", "/w/a");
        let before = state(t - chrono::Duration::minutes(1));
        let after = state(t + chrono::Duration::minutes(1));
        assert!(
            fold_all(vec![before.clone()]).worktrees.contains_key(&key),
            "control"
        );
        assert!(
            !fold_all(vec![gone.clone(), before])
                .worktrees
                .contains_key(&key),
            "a delayed observation is refused"
        );
        assert!(
            fold_all(vec![gone, after]).worktrees.contains_key(&key),
            "a newer one is a new tree"
        );
    }

    /// #640 wire rule: a `spawn.requested` as the previous release writes it (`replaces` is the
    /// agent id, no `handoff`) still parses strictly and moves the same state machine.
    #[test]
    fn an_old_shape_handoff_still_parses_and_folds() {
        use crate::handoff::Handoff;
        let ev = |id: &str,
                  actor: &str,
                  kind: &str,
                  ty: &str,
                  re: Option<&str>,
                  data: serde_json::Value| {
            let mut v = serde_json::json!({
                "v": 1, "id": id, "ts": "2026-01-01T00:00:00Z", "actor": {"kind": kind, "id": actor},
                "project": "p", "type": ty, "data": data,
            });
            if let Some(re) = re {
                v["re"] = re.into();
            }
            crate::event::parse_strict(&v).unwrap();
            serde_json::from_value::<Event>(v).unwrap()
        };
        let asked = |name: &str, replaces: Option<&str>| {
            let mut v = serde_json::json!({
                "name": name, "agent": format!("agent:h/s/{name}"), "host": "h", "session": "s",
                "repo": "o/r", "branch": "b", "profile": "p", "brief": "x", "why": "t",
            });
            if let Some(r) = replaces {
                v["replaces"] = r.into();
            }
            v
        };
        let first = "01ARZ3NDEKTSV4RRFFQ69G5FA1";
        let second = "01ARZ3NDEKTSV4RRFFQ69G5FA2";
        let lead = "agent:h/s/lead";
        let mut s = State::default();
        s.apply(&ev(
            first,
            lead,
            "agent",
            "spawn.requested",
            None,
            asked("a", None),
        ));
        s.apply(&ev(
            second,
            lead,
            "agent",
            "spawn.requested",
            None,
            asked("a-2", Some("agent:h/s/a")),
        ));
        assert!(
            matches!(&s.spawns[first].handoff, Handoff::Requested { spawn, .. } if spawn == second)
        );
        // #3290: a replacement whose start is left open has no answer yet and is not lapsed, so
        // the old agent is not closed and keeps its tasks.
        s.apply(&ev(
            "01ARZ3NDEKTSV4RRFFQ69G5FA4",
            "host:h",
            "host",
            "spawn.started",
            Some(second),
            serde_json::json!({"agent": "agent:h/s/a-2", "run": "r1"}),
        ));
        s.lapse_handoffs("2026-01-01T00:20:00Z".parse().unwrap());
        assert!(matches!(
            &s.spawns[first].handoff,
            Handoff::Requested { .. }
        ));
        s.apply(&ev(
            "01ARZ3NDEKTSV4RRFFQ69G5FA3",
            "host:h",
            "host",
            "spawn.result",
            Some(second),
            serde_json::json!({"agent": "agent:h/s/a-2", "ok": true}),
        ));
        assert!(
            matches!(&s.spawns[first].handoff, Handoff::Replaced { by, .. } if by == "agent:h/s/a-2")
        );
    }

    /// Every variant `fold_one` hands to a `fold_<context>` has an arm of its own there. A variant
    /// added to a dispatch arm but not to its method would reach the method's `_ => {}` and fold
    /// to nothing, silently. A check of the source, since the compiler cannot see it.
    #[test]
    fn every_variant_fold_one_dispatches_has_an_arm_in_its_fold() {
        use std::collections::{BTreeMap, BTreeSet};
        // The lines of the fn that starts at `head`, up to its closing brace.
        let body = |src: &'static str, head: &str| -> Vec<&'static str> {
            let lines: Vec<&str> = src[src.find(head).unwrap()..].lines().collect();
            let end = lines.iter().position(|l| *l == "    }").unwrap();
            lines[..end].to_vec()
        };
        // An arm's pattern line (`Known::X(..)`, or `| Known::X(..)` continuing one): the part
        // before `=>` and the part after.
        let arm = |l: &'static str| {
            let pat = l.strip_prefix("            ")?;
            (pat.starts_with("Known::") || pat.starts_with("| Known::"))
                .then(|| pat.split_once("=>").unwrap_or((pat, "")))
        };
        let variants = |pat: &str| -> Vec<String> {
            pat.split('|')
                .filter_map(|p| p.trim().strip_prefix("Known::"))
                .map(|p| p[..p.find('(').unwrap()].to_string())
                .collect()
        };
        // fold_one, split into arms: an arm starts at a pattern line at the arms' indent and runs
        // to the next one. An arm whose body calls `self.fold_<context>(e, k)` anywhere sends
        // that method every variant of its pattern.
        let mut arms: Vec<(Vec<String>, Vec<&str>)> = vec![];
        let mut in_pattern = false;
        for l in body(include_str!("state.rs"), "    fn fold_one(") {
            let starts = l
                .strip_prefix("            ")
                .is_some_and(|p| p.starts_with("Known::") || p.starts_with("_ =>"));
            match arm(l) {
                Some((pat, _)) if starts || (in_pattern && pat.starts_with('|')) => {
                    if starts {
                        arms.push((vec![], vec![]));
                    }
                    let (vars, lines) = arms.last_mut().unwrap();
                    vars.extend(variants(pat));
                    lines.push(l);
                    in_pattern = !l.contains("=>");
                }
                _ => {
                    if starts {
                        arms.push((vec![], vec![]));
                    }
                    in_pattern = false;
                    if let Some((_, lines)) = arms.last_mut() {
                        lines.push(l);
                    }
                }
            }
        }
        let mut sent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (vars, lines) in arms {
            let code = lines.join("\n");
            for (at, _) in code.match_indices("self.fold_") {
                let m = &code[at + "self.fold_".len()..];
                let m = &m[..m.find('(').unwrap()];
                if code[at..].starts_with(&format!("self.fold_{m}(e, k)")) {
                    sent.entry(m.to_string())
                        .or_default()
                        .extend(vars.iter().cloned());
                }
            }
        }
        let files = [
            include_str!("state/asks.rs"),
            include_str!("state/batches.rs"),
            include_str!("state/ci.rs"),
            include_str!("state/episodes.rs"),
            include_str!("state/gates.rs"),
            include_str!("state/giveups.rs"),
            include_str!("state/goals.rs"),
            include_str!("state/jobs.rs"),
            include_str!("state/leads.rs"),
            include_str!("state/proposals.rs"),
            include_str!("state/org.rs"),
            include_str!("state/proofs.rs"),
            include_str!("state/restarts.rs"),
            include_str!("state/retire.rs"),
            include_str!("state/spawns.rs"),
            include_str!("state/sweeps.rs"),
            include_str!("state/tasks.rs"),
            include_str!("state/tokens.rs"),
            include_str!("state/tools.rs"),
        ];
        assert_eq!(
            sent.len(),
            files.len(),
            "the methods fold_one dispatches to: {sent:?}"
        );
        for (method, want) in &sent {
            let head = format!("    pub(super) fn fold_{method}(");
            let src = files.iter().find(|f| f.contains(&head)).unwrap();
            let got: BTreeSet<String> = body(src, &head)
                .into_iter()
                .filter_map(arm)
                .flat_map(|(pat, _)| variants(pat))
                .collect();
            assert_eq!(
                &got, want,
                "fold_{method}'s arms against its dispatch arm in fold_one"
            );
        }
    }
}
