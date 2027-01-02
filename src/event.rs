//! The event envelope and the v1 core types. Strict on write, tolerant on read.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use serde_json::{Value, json};

use crate::short_cmd::ShortCmd;
use crate::state::State;

/// Wire protocol. Bumped on a breaking change to the envelope or a core type.
pub const PROTOCOL: u32 = 1;
/// Version of the `agent-fleet api schema` document layout.
pub const SCHEMA_VERSION: u32 = 1;
/// Per-type schema version every v1 core type carries in `v`.
pub const TYPE_VERSION: u32 = 1;
/// Largest serialized event the hub accepts. Big content belongs in a file the event links to.
pub const MAX_EVENT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ActorKind {
    Agent,
    Human,
    Host,
    Hub,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Actor {
    pub kind: ActorKind,
    /// `agent:<host>/<session>/<name>`, `host:<name>`, `human:<handle>`.
    pub id: String,
}

/// Who the hub writes the operator's answers as.
pub const BOARD_ACTOR: &str = "human:board";

/// An agent's lifecycle state, as the terminal multiplexer reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AgentState {
    Idle,
    Working,
    Blocked,
    Done,
    Unknown,
}

/// Why an agent is stuck, as its host reads it off the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StuckCause {
    /// The program's account is out of quota.
    Quota,
    /// A short rate-limit wait: `until` is when to retry.
    RateLimit,
    /// A prompt sits in the input box, never sent.
    Unsent,
    /// The program's context is nearly full.
    ContextFull,
    /// An error on screen waits on a nudge or a human.
    Error,
    /// A permission or trust prompt (herdr reports `blocked`, or the program signaled one).
    Permission,
    /// The program is asking the operator something.
    Question,
    /// The program reports an account problem (billing, hold, auth).
    Account,
    /// Its worktree holds or waits on a resource; a legitimate wait, not a hang.
    Resource,
    /// Its task is deliberately held: an open blocker or an unfinished dep.
    Held,
    /// Idle after working, nothing blocking on screen.
    Waiting,
    /// None of the above matched.
    Unknown,
}

impl StuckCause {
    pub fn name(self) -> &'static str {
        match self {
            Self::Quota => "quota",
            Self::RateLimit => "rate_limit",
            Self::Unsent => "unsent",
            Self::ContextFull => "context_full",
            Self::Error => "error",
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Account => "account",
            Self::Resource => "resource",
            Self::Held => "held",
            Self::Waiting => "waiting",
            Self::Unknown => "unknown",
        }
    }
}

/// Task lifecycle, aligned with the A2A task states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TaskState {
    Submitted,
    Working,
    InputRequired,
    Completed,
    Failed,
    Canceled,
}

impl TaskState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Canceled)
    }
}

/// An agent's declared level of responsibility, low to high.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Level {
    Implementer,
    ImplementationLead,
    DomainLead,
    RootCoordinator,
}

impl Level {
    /// The short label views show, e.g. `impl-lead`.
    pub fn short(self) -> &'static str {
        match self {
            Self::Implementer => "impl",
            Self::ImplementationLead => "impl-lead",
            Self::DomainLead => "domain",
            Self::RootCoordinator => "root",
        }
    }
}

impl std::fmt::Display for Level {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Implementer => "implementer",
            Self::ImplementationLead => "implementation-lead",
            Self::DomainLead => "domain-lead",
            Self::RootCoordinator => "root-coordinator",
        })
    }
}

/// A new event id. Ids of one process sort in the order they were issued, also within one
/// millisecond: an `agent.up` is refused when it is older than the session it would replace.
pub fn new_id() -> String {
    static IDS: std::sync::Mutex<Option<ulid::Generator>> = std::sync::Mutex::new(None);
    let mut ids = IDS.lock().unwrap_or_else(|p| p.into_inner());
    ids.get_or_insert_with(ulid::Generator::new)
        .generate()
        // 2^80 ids in one millisecond.
        .unwrap_or_else(|_| ulid::Ulid::new())
        .to_string()
}

/// Every event: the envelope fields plus a `type` tag and its `data`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "Event")]
pub struct Envelope<B> {
    /// ULID chosen by the writer. Appending the same id twice is a no-op.
    pub id: String,
    /// Schema version of this event's type.
    pub v: u32,
    pub ts: DateTime<Utc>,
    pub actor: Actor,
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The event this one answers or follows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub re: Option<String>,
    #[serde(flatten)]
    pub body: B,
}

/// An event as read from a log: a core type, or anything else kept verbatim.
pub type Event = Envelope<Body>;

// Nearly every body is a `Known`: a box would save nothing and cost an allocation per event.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    Known(Known),
    /// `{"type": …, "data": …}` that does not parse as a core type: an unknown type, or a known
    /// type whose `data` this binary cannot read. A newer `v` with readable `data` stays `Known`;
    /// `State::apply` skips it.
    Unknown(Value),
}

impl Serialize for Body {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Body::Known(k) => k.serialize(s),
            Body::Unknown(v) => v.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Body {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Ok(match Known::deserialize(&v) {
            Ok(k) => Body::Known(k),
            Err(_) => Body::Unknown(v),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "data", deny_unknown_fields)]
pub enum Known {
    #[serde(rename = "agent.up")]
    AgentUp(AgentUp),
    #[serde(rename = "agent.state")]
    AgentState(AgentStateChanged),
    #[serde(rename = "agent.seen")]
    AgentSeen(AgentSeen),
    #[serde(rename = "agent.down")]
    AgentDown(AgentDown),
    #[serde(rename = "agent.cleared")]
    AgentCleared(AgentCleared),
    #[serde(rename = "agent.tools")]
    AgentTools(Box<AgentTools>),
    #[serde(rename = "host.health")]
    HostHealth(Box<HostHealth>),
    #[serde(rename = "agent.usage")]
    AgentUsage(AgentUsage),
    #[serde(rename = "agent.role")]
    AgentRole(AgentRole),
    #[serde(rename = "agent.renamed")]
    AgentRenamed(AgentRenamed),
    #[serde(rename = "agent.quota")]
    AgentQuota(AgentQuota),
    #[serde(rename = "worktree.state")]
    WorktreeState(WorktreeState),
    #[serde(rename = "worktree.gone")]
    WorktreeGone(WorktreeGone),
    #[serde(rename = "worktree.retiring")]
    WorktreeRetiring(WorktreeRetiring),
    #[serde(rename = "worktree.retire_ended")]
    WorktreeRetireEnded(WorktreeRetireEnded),
    #[serde(rename = "worktree.procs")]
    WorktreeProcs(WorktreeProcs),
    #[serde(rename = "resource.taken")]
    ResourceTaken(ResourceHold),
    #[serde(rename = "resource.waiting")]
    ResourceWaiting(ResourceHold),
    #[serde(rename = "resource.released")]
    ResourceReleased(ResourceReleased),
    #[serde(rename = "resource.limit")]
    ResourceLimit(ResourceLimit),
    #[serde(rename = "kill.refused")]
    KillRefused(KillRefused),
    #[serde(rename = "pane.refused")]
    PaneRefused(PaneRefused),
    #[serde(rename = "task.assessed")]
    TaskAssessed(TaskAssessed),
    #[serde(rename = "watch.reported")]
    WatchReported(WatchReported),
    #[serde(rename = "lead.declared")]
    LeadDeclared(LeadDeclared),
    #[serde(rename = "lead.stopped")]
    LeadStopped(LeadStopped),
    #[serde(rename = "task.created")]
    TaskCreated(TaskCreated),
    #[serde(rename = "task.assigned")]
    TaskAssigned(TaskAssigned),
    #[serde(rename = "task.unassigned")]
    TaskUnassigned(TaskUnassigned),
    #[serde(rename = "task.state")]
    TaskState(TaskStateChanged),
    #[serde(rename = "task.renamed")]
    TaskRenamed(TaskRenamed),
    #[serde(rename = "task.dep.added")]
    DepAdded(Dep),
    #[serde(rename = "task.dep.removed")]
    DepRemoved(Dep),
    #[serde(rename = "blocker.raised")]
    BlockerRaised(BlockerRaised),
    #[serde(rename = "blocker.resolved")]
    BlockerResolved(BlockerResolved),
    #[serde(rename = "ask.raised")]
    AskRaised(AskRaised),
    #[serde(rename = "ask.answered")]
    AskAnswered(AskAnswered),
    #[serde(rename = "ask.withdrawn")]
    AskWithdrawn(AskWithdrawn),
    #[serde(rename = "answer.held")]
    AnswerHeld(AnswerHeld),
    #[serde(rename = "answer.undone")]
    AnswerUndone(AnswerUndone),
    #[serde(rename = "msg.sent")]
    MsgSent(MsgSent),
    #[serde(rename = "msg.delivered")]
    MsgDelivered(MsgDelivered),
    #[serde(rename = "msg.read")]
    MsgRead(MsgRead),
    #[serde(rename = "handoff")]
    Handoff(Handoff),
    #[serde(rename = "spawn.requested")]
    SpawnRequested(Box<SpawnRequested>),
    #[serde(rename = "spawn.started")]
    SpawnStarted(SpawnStarted),
    #[serde(rename = "spawn.result")]
    SpawnResult(SpawnResult),
    #[serde(rename = "spawn.queued")]
    SpawnQueued(SpawnQueued),
    #[serde(rename = "spawn.unqueued")]
    SpawnUnqueued(SpawnUnqueued),
    #[serde(rename = "spawn.retry")]
    SpawnRetry(SpawnRetry),
    #[serde(rename = "retire.requested")]
    RetireRequested(RetireRequested),
    #[serde(rename = "retire.result")]
    RetireResult(RetireResult),
    #[serde(rename = "restart.requested")]
    RestartRequested(RestartRequested),
    #[serde(rename = "restart.result")]
    RestartResult(RestartResult),
    #[serde(rename = "giveup.requested")]
    GiveupRequested(GiveupRequested),
    #[serde(rename = "giveup.result")]
    GiveupResult(GiveupResult),
    #[serde(rename = "trees.requested")]
    TreesRequested(TreesRequested),
    #[serde(rename = "trees.result")]
    TreesResult(TreesResult),
    #[serde(rename = "merge.requested")]
    MergeRequested(MergeRequested),
    #[serde(rename = "merge.waiting")]
    MergeWaiting(MergeWaiting),
    #[serde(rename = "merge.started")]
    MergeStarted(MergeStarted),
    #[serde(rename = "merge.result")]
    MergeResult(MergeResult),
    #[serde(rename = "merge.done")]
    MergeDone(MergeDone),
    #[serde(rename = "merge.batch")]
    MergeBatch(BatchStep),
    #[serde(rename = "review.verdict")]
    ReviewVerdict(ReviewVerdict),
    #[serde(rename = "review.posted")]
    ReviewPosted(ReviewPosted),
    #[serde(rename = "review.named")]
    ReviewerNamed(ReviewerNamed),
    #[serde(rename = "review.handoff")]
    ReviewHandoff(ReviewHandoff),
    #[serde(rename = "agent.unmanaged")]
    AgentUnmanaged(AgentUnmanaged),
    #[serde(rename = "proc.orphaned")]
    ProcessOrphaned(ProcessOrphaned),
    #[serde(rename = "proc.service")]
    ProcessService(ProcessService),
    #[serde(rename = "proc.kept")]
    ProcessKept(ProcessKept),
    #[serde(rename = "proc.unkept")]
    ProcessUnkept(ProcessUnkept),
    #[serde(rename = "proc.detached")]
    ProcessDetached(ProcessDetached),
    #[serde(rename = "tree.claim")]
    TreeClaim(TreeClaim),
    #[serde(rename = "agent.adopted")]
    AgentAdopted(AgentAdopted),
    #[serde(rename = "proc.killed")]
    ProcessKilled(ProcessKilled),
    #[serde(rename = "proc.hog")]
    ProcessHog(ProcessHog),
    #[serde(rename = "proc.hung")]
    ProcessHung(ProcessHung),
    #[serde(rename = "agent.stuck")]
    AgentStuck(AgentStuck),
    #[serde(rename = "agent.signal")]
    AgentSignal(AgentSignal),
    #[serde(rename = "update.requested")]
    UpdateRequested(UpdateRequested),
    #[serde(rename = "update.result")]
    UpdateResult(UpdateResult),
    #[serde(rename = "sweep.requested")]
    SweepRequested(SweepRequested),
    #[serde(rename = "sweep.result")]
    SweepResult(SweepResult),
    #[serde(rename = "sweep.kept")]
    SweepKept(SweepKept),
    #[serde(rename = "disk.freed")]
    DiskFreed(DiskFreed),
    #[serde(rename = "tokens.used")]
    TokensUsed(TokensUsed),
    #[serde(rename = "rotate.nudged")]
    RotateNudged(RotateNudged),
    #[serde(rename = "rotate.started")]
    RotateStarted(RotateStarted),
    #[serde(rename = "rotate.failed")]
    RotateFailed(RotateFailed),
    #[serde(rename = "pr.state")]
    PrState(PrState),
    #[serde(rename = "gate.started")]
    GateStarted(GateStarted),
    #[serde(rename = "gate.lane")]
    GateLane(GateLane),
    #[serde(rename = "gate.finished")]
    GateFinished(GateFinished),
    #[serde(rename = "job.started")]
    JobStarted(JobStarted),
    #[serde(rename = "job.ended")]
    JobEnded(JobEnded),
    #[serde(rename = "goal.workflow")]
    GoalWorkflow(GoalWorkflow),
    #[serde(rename = "goal.round_asked")]
    GoalRoundAsked(GoalRoundAsked),
    #[serde(rename = "goal.round_answered")]
    GoalRoundAnswered(GoalRoundAnswered),
    #[serde(rename = "goal.summed_up")]
    GoalSummedUp(GoalSummedUp),
    #[serde(rename = "goal.understood")]
    GoalUnderstood(GoalUnderstood),
    #[serde(rename = "goal.stage")]
    GoalStage(GoalStage),
    #[serde(rename = "goal.paused")]
    GoalPaused(GoalPaused),
    #[serde(rename = "goal.resumed")]
    GoalResumed(GoalResumed),
    #[serde(rename = "goal.no_questions")]
    GoalNoQuestions(GoalNoQuestions),
    #[serde(rename = "goal.created")]
    GoalCreated(GoalCreated),
    #[serde(rename = "goal.changed")]
    GoalChanged(GoalChanged),
    #[serde(rename = "goal.change_proposed")]
    GoalChangeProposed(GoalChangeProposed),
    #[serde(rename = "goal.change_accepted")]
    GoalChangeAccepted(GoalChangeAccepted),
    #[serde(rename = "goal.change_refused")]
    GoalChangeRefused(GoalChangeRefused),
    #[serde(rename = "goal.accepted")]
    GoalAccepted(GoalAccepted),
    #[serde(rename = "goal.given")]
    GoalGiven(GoalGiven),
    #[serde(rename = "goal.confirmed")]
    GoalConfirmed(GoalConfirmed),
    #[serde(rename = "goal.moved")]
    GoalMoved(GoalMoved),
    #[serde(rename = "goal.said")]
    GoalSaid(GoalSaid),
    #[serde(rename = "goal.wait_added")]
    GoalWaitAdded(GoalWaitAdded),
    #[serde(rename = "goal.wait_ended")]
    GoalWaitEnded(GoalWaitEnded),
    #[serde(rename = "goal.close_proposed")]
    GoalCloseProposed(GoalCloseProposed),
    #[serde(rename = "goal.returned")]
    GoalReturned(GoalReturned),
    #[serde(rename = "goal.closed")]
    GoalClosed(GoalClosed),
    #[serde(rename = "goal.reopened")]
    GoalReopened(GoalReopened),
    #[serde(rename = "goal.ordered")]
    GoalOrdered(GoalOrdered),
    #[serde(rename = "task.ordered")]
    TaskOrdered(TaskOrdered),
    #[serde(rename = "task.goal")]
    TaskGoalSet(TaskGoalSet),
    #[serde(rename = "task.record")]
    TaskRecord(TaskRecord),
    #[serde(rename = "task.looked")]
    TaskLooked(TaskLooked),
    #[serde(rename = "task.due")]
    TaskDue(TaskDue),
    #[serde(rename = "journal.noted")]
    JournalNoted(JournalNoted),
    #[serde(rename = "answer.marked")]
    AnswerMarked(AnswerMarked),
    #[serde(rename = "decision.noted")]
    DecisionNoted(DecisionNoted),
    /// One failed run's red notice, dismissed by hand (#2586), written by `dismiss-red`.
    #[serde(rename = "red.dismissed")]
    RedDismissed(RedDismissed),
    #[serde(rename = "decision.struck")]
    DecisionStruck(DecisionStruck),
    #[serde(rename = "decision.restored")]
    DecisionRestored(DecisionRestored),
    #[serde(rename = "decision.claimed")]
    DecisionClaimed(DecisionClaimed),
    #[serde(rename = "said.kept")]
    SaidKept(SaidKept),
    #[serde(rename = "lead.project")]
    ProjectLead(ProjectLead),
    #[serde(rename = "goal.checked")]
    GoalChecked(GoalChecked),
    #[serde(rename = "project.ordered")]
    ProjectOrdered(ProjectOrdered),
    #[serde(rename = "goal.linked")]
    GoalLinked(GoalLinked),
    #[serde(rename = "task.linked")]
    TaskLinked(TaskLinked),
    #[serde(rename = "proposal.made")]
    ProposalMade(ProposalMade),
    #[serde(rename = "proposal.accepted")]
    ProposalAccepted(ProposalAccepted),
    #[serde(rename = "proposal.declined")]
    ProposalDeclined(ProposalDeclined),
    #[serde(rename = "proposal.ended")]
    ProposalEnded(ProposalEnded),
}

// The limits of the texts of goal events, in characters. What they say stays in the state: a lead
// cannot put a whole plan in there.

/// A goal's text, "how we will know it", a why, a wait's `what`, what is left, the words of a no.
pub const MAX_GOAL_WORDS: usize = 500;
/// The lead's own sentences on where the goal stands.
pub const MAX_GOAL_SAID: usize = 300;
/// A name: a project, whom a wait is on, its PR.
pub const MAX_GOAL_NAME: usize = 100;
/// What a proposal to close says was reached: this many lines, each this long.
pub const MAX_REACHED: usize = 10;
pub const MAX_REACHED_LINE: usize = 200;
/// A round of questions (#3035): this many, each with at most so many options.
pub const MAX_QUESTIONS: usize = 12;
pub const MAX_OPTIONS: usize = 6;
pub const MAX_QUESTION_TEXT: usize = 1000;
/// Each of the five parts of a summary.
pub const MAX_SUMMARY_PART: usize = 1000;
/// A whole `goal.round_asked`, in bytes.
pub const MAX_ROUND_BYTES: usize = 64 * 1024;

fn over_round_limit(d: &GoalRoundAsked) -> Option<(&'static str, usize)> {
    let long = |field, text: &str, max| (text.chars().count() > max).then_some((field, max));
    if d.questions.len() > MAX_QUESTIONS {
        return Some(("questions", MAX_QUESTIONS));
    }
    let question = |q: &Question| {
        long("title", &q.title, MAX_GOAL_NAME)
            .or_else(|| long("text", &q.text, MAX_QUESTION_TEXT))
            .or_else(|| (q.options.len() > MAX_OPTIONS).then_some(("options", MAX_OPTIONS)))
            .or_else(|| {
                (q.options.iter().chain(&q.recommended))
                    .find_map(|o| long("options", o, MAX_GOAL_WORDS))
            })
            .or_else(|| (q.recommended.len() > MAX_OPTIONS).then_some(("recommended", MAX_OPTIONS)))
            .or_else(|| long("facts", q.facts.as_deref()?, MAX_GOAL_WORDS))
    };
    (d.questions.iter().find_map(question)).or_else(|| {
        let bytes = serde_json::to_vec(d).map_or(0, |v| v.len());
        (bytes > MAX_ROUND_BYTES).then_some(("bytes", MAX_ROUND_BYTES))
    })
}

/// The first field of a goal event that is over its limit, and the limit. The hub refuses it,
/// and the fold changes nothing for it.
pub fn over_goal_limit(k: &Known) -> Option<(&'static str, usize)> {
    fn long(field: &'static str, text: &str, max: usize) -> Option<(&'static str, usize)> {
        (text.chars().count() > max).then_some((field, max))
    }
    fn words(field: &'static str, text: &Option<String>) -> Option<(&'static str, usize)> {
        long(field, text.as_deref()?, MAX_GOAL_WORDS)
    }
    match k {
        Known::GoalWorkflow(d) => words("words", &d.words),
        Known::GoalNoQuestions(d) => long("start", &d.start, MAX_GOAL_NAME),
        Known::GoalRoundAsked(d) => over_round_limit(d),
        Known::GoalRoundAnswered(d) => (d.answers.len() > MAX_QUESTIONS)
            .then_some(("answers", MAX_QUESTIONS))
            .or_else(|| {
                (d.answers.iter()).find_map(|a| {
                    words("words", &a.words).or_else(|| {
                        (a.picked.len() > MAX_OPTIONS).then_some(("picked", MAX_OPTIONS))
                    })
                })
            })
            .or_else(|| words("not_yet", &d.not_yet))
            .or_else(|| long("via", &d.via, MAX_GOAL_NAME)),
        Known::GoalSummedUp(d) => {
            (d.parts().into_iter()).find_map(|(field, text)| long(field, text, MAX_SUMMARY_PART))
        }
        Known::GoalStage(d) => words("why", &d.why),
        Known::GoalPaused(d) => {
            long("why", &d.why, MAX_GOAL_WORDS).or_else(|| long("ends", &d.ends, MAX_GOAL_WORDS))
        }
        Known::GoalCreated(d) => long("text", &d.text, MAX_GOAL_WORDS)
            .or_else(|| words("known", &d.known))
            .or_else(|| long("project", &d.project, MAX_GOAL_NAME)),
        Known::GoalChanged(d) => words("text", &d.text)
            .or_else(|| words("known", &d.known))
            .or_else(|| words("why", &d.why)),
        Known::GoalChangeProposed(d) => words("text", &d.text)
            .or_else(|| words("known", &d.known))
            .or_else(|| long("why", &d.why, MAX_GOAL_WORDS)),
        Known::GoalChangeRefused(d) => words("words", &d.words),
        Known::GoalMoved(d) => long("project", &d.project, MAX_GOAL_NAME),
        Known::GoalSaid(d) => long("text", &d.text, MAX_GOAL_SAID),
        Known::GoalWaitAdded(d) => long("what", &d.what, MAX_GOAL_WORDS)
            .or_else(|| long("on", &d.on, MAX_GOAL_NAME))
            .or_else(|| long("pr", d.pr.as_deref()?, MAX_GOAL_NAME)),
        Known::GoalCloseProposed(d) => (d.reached.len() > MAX_REACHED)
            .then_some(("reached", MAX_REACHED))
            .or_else(|| (d.reached.iter()).find_map(|l| long("reached", l, MAX_REACHED_LINE)))
            .or_else(|| words("left", &d.left)),
        Known::GoalReturned(d) => words("words", &d.words),
        Known::GoalClosed(d) => words("why", &d.why),
        Known::ProjectLead(d) => long("project", &d.project, MAX_GOAL_NAME)
            .or_else(|| long("lead", d.lead.as_deref()?, MAX_NAMED_ID)),
        Known::ProjectOrdered(d) => long("project", &d.project, MAX_GOAL_NAME)
            .or_else(|| long("before", d.before.as_deref()?, MAX_GOAL_NAME)),
        Known::GoalChecked(d) => words("words", &d.words),
        Known::GoalLinked(d) => long("url", &d.url, MAX_LINK)
            .or_else(|| long("title", d.title.as_deref()?, MAX_GOAL_NAME)),
        Known::TaskLinked(d) => long("url", &d.url, MAX_LINK)
            .or_else(|| long("title", d.title.as_deref()?, MAX_GOAL_NAME)),
        Known::ProposalMade(d) => long("proposal", &d.proposal, MAX_GOAL_NAME)
            .or_else(|| long("project", &d.project, MAX_GOAL_NAME))
            .or_else(|| long("text", &d.text, MAX_GOAL_WORDS))
            .or_else(|| words("gain", &d.gain))
            .or_else(|| words("cost", &d.cost)),
        Known::ProposalAccepted(d) => long("proposal", &d.proposal, MAX_GOAL_NAME)
            .or_else(|| long("goal", d.goal.as_deref()?, MAX_NAMED_ID))
            .or_else(|| long("task", d.task.as_deref()?, MAX_NAMED_ID)),
        Known::ProposalDeclined(d) => {
            long("proposal", &d.proposal, MAX_GOAL_NAME).or_else(|| words("why", &d.why))
        }
        Known::ProposalEnded(d) => long("proposal", &d.proposal, MAX_GOAL_NAME)
            .or_else(|| long("outcome", &d.outcome, MAX_GOAL_WORDS)),
        Known::DecisionNoted(d) => long("words", &d.words, MAX_GOAL_WORDS)
            .or_else(|| words("question", &d.question))
            .or_else(|| long("said", &d.said, MAX_GOAL_NAME)),
        _ => None,
    }
}

/// A link's address, in characters.
pub const MAX_LINK: usize = 500;
/// An agent's, a goal's or a task's id where a proposal or a project names one.
pub const MAX_NAMED_ID: usize = 200;

/// Who leads a project above the leads of its goals (#2823). No `lead`: nobody is named. Read
/// now, written once every host reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectLead {
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
}

/// The project lead read the proposed goal and finds it fit for the person's yes (#2823):
/// `version` of its words, and in `words` what was seen. It opens nothing. Read now, written once
/// every host reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalChecked {
    pub goal: String,
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
}

/// Put `project` before `before`, or last of the placed projects (#2823). Read now, written once
/// every host reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectOrdered {
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

/// What a link is to its goal or task: where it came from, or anything else that belongs to it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkRole {
    Source,
    #[default]
    Related,
}

impl LinkRole {
    /// Not written, so that a link without a role reads as before.
    pub fn is_related(&self) -> bool {
        *self == Self::Related
    }
}

/// One more link on a goal, or with `removed` one less (#2823). Read now, written once every
/// host reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalLinked {
    pub goal: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "LinkRole::is_related")]
    pub role: LinkRole,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// `goal.linked` for the envelope's task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskLinked {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "LinkRole::is_related")]
    pub role: LinkRole,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// An agent proposes work (#2823); `proposal` names it from here on. Read now, written once every
/// host reads it, as are the three events that follow it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposalMade {
    pub proposal: String,
    pub project: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<String>,
}

/// A proposal is taken: the goal or the task it became, if one is named.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposalAccepted {
    pub proposal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposalDeclined {
    pub proposal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// What came of an accepted proposal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposalEnded {
    pub proposal: String,
    pub outcome: String,
}

/// `goal:<slug>`, the slug of `a-z`, `0-9` and `-`. One name in the whole fleet.
pub fn is_goal_id(id: &str) -> bool {
    id.strip_prefix("goal:").is_some_and(|slug| {
        !slug.is_empty()
            && slug.len() <= MAX_GOAL_NAME
            && slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

/// A goal (#2130): what should be true in the end. Its words are version 1; the fold numbers
/// every later one. The envelope's `re` is the text from Start new it came from, if it did:
/// that the words are really that text's is the hub's to check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalCreated {
    pub goal: String,
    pub project: String,
    pub text: String,
    /// How we will know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<String>,
    /// Written for work that was already open: the person accepts it or leaves it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub proposed: bool,
}

/// New words for a goal. A missing `text` or `known` stays as it is, an empty `known` takes it
/// away, an empty `text` is refused. `again` names an older version that is taken again: the hub
/// copies its words into `text` and `known` (empty when it had none). The fold takes the words as
/// they stand here; that they are those of that version is the hub's to check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalChanged {
    pub goal: String,
    /// The version it stands on: on any but the newest it changes nothing.
    pub on: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub again: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// A change of the person's words that the goal's lead or the coordinator asks for. Its fields
/// read as those of `goal.changed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalChangeProposed {
    pub goal: String,
    pub on: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub again: Option<u32>,
    pub why: String,
}

/// The change `re` names is taken: its words are the next version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalChangeAccepted {
    pub goal: String,
    /// The person's words the coordinator quoted, for its own proposal (#3306). Read only:
    /// no command writes it yet (the wire rule).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
}

/// The change `re` names is not taken: the person keeps the words, or its writer takes it back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalChangeRefused {
    pub goal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
}

/// The person makes `version` theirs: a lead's words, or a goal proposed for old work.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalAccepted {
    pub goal: String,
    pub version: u32,
}

/// Who answers for the goal from now on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalGiven {
    pub goal: String,
    pub lead: String,
}

/// The goal's lead works to `version`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalConfirmed {
    pub goal: String,
    pub version: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalMoved {
    pub goal: String,
    pub project: String,
}

/// The lead's one or two sentences on where the goal stands, at most `MAX_GOAL_SAID` characters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalSaid {
    pub goal: String,
    pub text: String,
}

/// Something the goal waits for with no agent on it. Its event id names the wait.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalWaitAdded {
    pub goal: String,
    pub what: String,
    /// `operator`, or a name in words.
    pub on: String,
    /// `owner/repo#n`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<String>,
    /// Since when; absent: since this event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
}

/// The wait `re` names is over.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalWaitEnded {}

/// The goal's lead says it is reached. Its event id names the proposal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalCloseProposed {
    pub goal: String,
    pub version: u32,
    pub reached: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<String>,
}

/// "Not yet" to the proposal to close that `re` names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalReturned {
    pub goal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalOutcome {
    Reached,
    Dropped,
}

/// The goal ends; `re` is the proposal to close, if there was one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalClosed {
    pub goal: String,
    pub outcome: GoalOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// An ended goal is open again. `re` is the `goal.closed` it undoes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalReopened {
    pub goal: String,
}

/// `goal.workflow`: whether the goal begins with an interview (#3035). `none` skips it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalWorkflow {
    pub goal: String,
    pub mode: WorkflowMode,
    /// The person's words, quoted, where the coordinator skips for them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowMode {
    Interview,
    None,
}

/// `goal.round_asked`: the questions a goal's lead asks the person at once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalRoundAsked {
    pub goal: String,
    /// The number shown. What an answer names is the event.
    pub round: u32,
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Question {
    /// 1, 2, ... in the order they stand.
    pub q: u32,
    pub title: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// One, or more where `several` may be picked. With options, each is one of them.
    pub recommended: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub several: bool,
    /// What the lead looked up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts: Option<String>,
}

/// `goal.round_answered`: its `re` is the `goal.round_asked`, or, with `not_yet`, the
/// `goal.summed_up` the person does not confirm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalRoundAnswered {
    pub goal: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<RoundAnswer>,
    /// Every question with no answer yet takes the recommendation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rest_as_recommended: bool,
    /// What is not right yet in the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_yet: Option<String>,
    /// `board`, `phone`, `terminal` or `pane`.
    pub via: String,
}

/// One answer: exactly one of the recommendation, or what was picked and written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoundAnswer {
    pub q: u32,
    /// The options picked, as they stood.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub picked: Vec<String>,
    /// An own answer, as given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub as_recommended: bool,
}

/// `goal.summed_up`: what the lead understood, for the person's yes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalSummedUp {
    pub goal: String,
    pub means: String,
    pub reached_when: String,
    pub form: String,
    pub not_wanted: String,
    pub risks: String,
}

impl GoalSummedUp {
    pub fn parts(&self) -> [(&'static str, &str); 5] {
        [
            ("means", &self.means),
            ("reached_when", &self.reached_when),
            ("form", &self.form),
            ("not_wanted", &self.not_wanted),
            ("risks", &self.risks),
        ]
    }
}

/// `goal.understood`: the person's yes to the summary its `re` names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalUnderstood {
    pub goal: String,
}

/// `goal.stage`: the lead moves on, or back with `why`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalStage {
    pub goal: String,
    pub stage: Stage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// The stages after "understood", in their order.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Design,
    Architecture,
    Breakdown,
    Work,
}

/// `goal.paused`: nothing new starts until it is resumed. What runs goes on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalPaused {
    pub goal: String,
    pub why: String,
    /// What ends the pause.
    pub ends: String,
    /// When to remind of it. It ends nothing by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
}

/// `goal.resumed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalResumed {
    pub goal: String,
}

/// `goal.no_questions`: the person's "Start without questions" at a Start new text. A goal
/// written from that text takes no interview.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalNoQuestions {
    /// The Start new text's event.
    pub start: String,
}

/// `goal.ordered`: put `goal` before `before`, or last of the placed goals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalOrdered {
    pub goal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

/// `task.ordered`: the same for the envelope's task, among the tasks of its goal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskOrdered {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

/// `task.goal`: the envelope's task hangs on `goal`, or on none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskGoalSet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LookOutcome {
    Kept,
    Changed,
    /// The task leaves the goal; it is not cancelled.
    Dropped,
}

/// What the goal's lead says of the envelope's task after a change to the words.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskLooked {
    pub goal: String,
    pub version: u32,
    pub outcome: LookOutcome,
}

/// When the envelope's task is due (#2656); none: no longer. Written with a zone, any one, and
/// kept in UTC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskDue {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<DateTime<Utc>>,
}

/// One line of the journal (#2656): read off the log, never folded, and it rings nobody.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JournalNoted {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
}

/// The most characters of one journal line.
pub const MAX_JOURNAL: usize = 1000;

/// Whether the answer `re` names is a decision, or only a question or a comment (#2130).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerMarked {
    pub decision: bool,
}

/// The coordinator, or the repository's lead, takes back the notice of a red workflow up to one
/// failed run. A newer failure is told again. It holds or frees no merge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RedDismissed {
    /// `owner/repo`.
    pub repo: String,
    /// The workflow's name, as the runs list it.
    pub workflow: String,
    /// The failed run the notice named.
    pub run: u64,
    pub reason: String,
}

/// What the person said in a chat, written down by an agent; no question had to be asked. It is
/// never an approval.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionNoted {
    pub words: String,
    /// What it answers, if somebody asked it in the chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    /// None: the whole project of the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// `chat`, or the id of the Start new text.
    pub said: String,
    /// The writer's own earlier note that this one puts right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrects: Option<String>,
    /// The earlier decision, a note or an answer, that no longer holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<String>,
    /// Whether it holds from now on, or answered one case (#2584); absent: not said. Read now,
    /// written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<bool>,
    /// Whether `words` are the person's own words, not a summary of them (#2584); absent: not said.
    /// Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quoted: Option<bool>,
}

/// The person strikes out the note `re` names. It is not deleted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionStruck {}

/// The person takes back the strike `re` names.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionRestored {}

/// The person says of the answer `re` names that the decision was theirs to make (#2823). Read
/// now, written once every host reads it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionClaimed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
}

/// Who spoke the words of a `said.kept`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    /// What a person typed in the agent's pane.
    Person,
    /// The agent's answer to it.
    Agent,
}

/// Words said in the pane of the agent that writes this (#2509), passwords and tokens masked
/// before they leave the machine. The hub keeps `text` in a table of its own, so that it can be
/// forgotten, and stores the event without it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SaidKept {
    pub speaker: Speaker,
    /// The length of the masked text, in characters.
    pub chars: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// A release gate run began (#1167). Its event id names the run: every `gate.lane` and the
/// `gate.finished` of that run carry it as `re`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GateStarted {
    /// Which gate, e.g. `release`; a project may have more than one.
    pub gate: String,
}

/// How one lane of a gate ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LaneResult {
    Green,
    Red,
    /// Skipped on purpose; counts as no failure.
    Waived,
}

/// One lane of a gate run finished (`re` = its `gate.started`). A later report of the same
/// lane name replaces the earlier one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GateLane {
    pub name: String,
    pub result: LaneResult,
    /// How long the lane ran, in seconds.
    pub secs: u64,
}

/// A gate run's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GateVerdict {
    Green,
    Red,
}

/// A gate run ended at `sha` with `verdict` (`re` = its `gate.started`). The first
/// `gate.finished` of a run is final.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GateFinished {
    /// The commit the gate ran against.
    pub sha: String,
    pub verdict: GateVerdict,
}

/// A host detached long work from itself (#1412). Its event id names the job: its `job.ended`
/// carries it as `re`. This event's `re`, when set, is the request the job serves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobStarted {
    /// What runs, e.g. `gate`.
    pub kind: String,
    /// What it runs for, e.g. `owner/repo#7@<sha>`.
    pub target: String,
    pub pid: u32,
    /// When `pid` started: a reused pid started later.
    pub started: DateTime<Utc>,
    /// The file on the host that takes the job's output.
    pub output: String,
}

/// A job ended (`re` = its `job.started`). The first end of a job is final.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobEnded {
    /// Its exit code; absent when the process is gone and left none (lost).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
}

/// #456 point 8: the tell kinds the fleet writes or classifies, in one list. `msg.sent` `kind`
/// stays a free string on the wire, and a kind this list lacks parses as `Other`, which reads
/// exactly as before. `tell` and `broadcast` send only an agent's kind (`is_agent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TellKind {
    Ready,
    Done,
    Merged,
    Report,
    Retire,
    Open,
    Fix,
    Ack,
    Info,
    Fyi,
    Note,
    Ask,
    Answer,
    Decide,
    Decision,
    Blocked,
    Handoff,
    HandoffAsk,
    Continue,
    Resume,
    Idle,
    Slow,
    Stalled,
    Hung,
    Orphan,
    Unread,
    StillWaiting,
    /// #2967: the hub's word to the sender of a question that nobody answered.
    Unanswered,
    Unblocked,
    Deadletter,
    TellDigest,
    Tick,
    Rotate,
    Account,
    Quota,
    RateLimit,
    SpawnFailed,
    NeverStarted,
    ProfileHeld,
    Escalated,
    Update,
    Held,
    Unmanaged,
    Review,
    Go,
    Changes,
    Question,
    Chain,
    Digest,
    Approved,
    Stop,
    Hold,
    OrphanPr,
    /// #848: the coordinator tick's word to a PR's agent that its checks ended.
    Checks,
    /// #2173: a card that waits on the operator, brought to the coordinator's conversation.
    Card,
    /// #2367: a machine that stays overloaded while a heavy job runs (`load_watch`).
    HighLoad,
    /// #2548: the host's word to an agent it brought back after a crash: its turn to go on.
    Back,
    Other,
}

/// What a tell of one kind does to a lead, where `[tells] quiet_to_leads` is on (#2823).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TellRing {
    /// An agent's word somebody acts on: rung at once.
    AtOnce,
    /// An agent's word for information: it waits and rings together with the others.
    Waits,
    /// The fleet's own kinds, and a kind not known: rung as with the switch off.
    AsToday,
}

impl TellKind {
    /// Whether a lead is rung for this kind at once. The one place that says it: a new kind
    /// does not compile until it is placed.
    pub fn ring(self) -> TellRing {
        match self {
            Self::Info | Self::Fyi | Self::Note | Self::Ack => TellRing::Waits,
            Self::Done
            | Self::Merged
            | Self::Ready
            | Self::Report
            | Self::Answer
            | Self::Ask
            | Self::Question
            | Self::Decide
            | Self::Review
            | Self::Changes
            | Self::Go
            | Self::Stop
            | Self::Hold
            | Self::Blocked
            | Self::Handoff
            | Self::Open
            | Self::Fix
            | Self::Retire => TellRing::AtOnce,
            Self::Decision
            | Self::HandoffAsk
            | Self::Continue
            | Self::Resume
            | Self::Idle
            | Self::Slow
            | Self::Stalled
            | Self::Hung
            | Self::Orphan
            | Self::Unread
            | Self::StillWaiting
            | Self::Unanswered
            | Self::Unblocked
            | Self::Deadletter
            | Self::TellDigest
            | Self::Tick
            | Self::Rotate
            | Self::Account
            | Self::Quota
            | Self::RateLimit
            | Self::SpawnFailed
            | Self::NeverStarted
            | Self::ProfileHeld
            | Self::Escalated
            | Self::Update
            | Self::Held
            | Self::Unmanaged
            | Self::Chain
            | Self::Digest
            | Self::Approved
            | Self::OrphanPr
            | Self::Checks
            | Self::Card
            | Self::HighLoad
            | Self::Back
            | Self::Other => TellRing::AsToday,
        }
    }

    /// Every named kind and its wire spelling.
    pub const NAMED: [(TellKind, &'static str); 57] = [
        (Self::Ready, "READY"),
        (Self::Done, "DONE"),
        (Self::Merged, "MERGED"),
        (Self::Report, "REPORT"),
        (Self::Retire, "RETIRE"),
        (Self::Open, "OPEN"),
        (Self::Fix, "FIX"),
        (Self::Ack, "ACK"),
        (Self::Info, "INFO"),
        (Self::Fyi, "FYI"),
        (Self::Note, "NOTE"),
        (Self::Ask, "ASK"),
        (Self::Answer, "ANSWER"),
        (Self::Decide, "DECIDE"),
        (Self::Decision, "DECISION"),
        (Self::Blocked, "BLOCKED"),
        (Self::Handoff, "HANDOFF"),
        (Self::HandoffAsk, "HANDOFF?"),
        (Self::Continue, "CONTINUE"),
        (Self::Resume, "RESUME"),
        (Self::Idle, "IDLE"),
        (Self::Slow, "SLOW"),
        (Self::Stalled, "STALLED"),
        (Self::Hung, "HUNG"),
        (Self::Orphan, "ORPHAN"),
        (Self::Unread, "UNREAD"),
        (Self::StillWaiting, "STILL-WAITING"),
        (Self::Unanswered, "UNANSWERED"),
        (Self::Unblocked, "UNBLOCKED"),
        (Self::Deadletter, "DEADLETTER"),
        (Self::TellDigest, "TELL-DIGEST"),
        (Self::Tick, "TICK"),
        (Self::Rotate, "ROTATE"),
        (Self::Account, "ACCOUNT"),
        (Self::Quota, "QUOTA"),
        (Self::RateLimit, "RATE_LIMIT"),
        (Self::SpawnFailed, "SPAWN-FAILED"),
        (Self::NeverStarted, "NEVER_STARTED"),
        (Self::ProfileHeld, "PROFILE-HELD"),
        (Self::Escalated, "ESCALATED"),
        (Self::Update, "UPDATE"),
        (Self::Held, "HELD"),
        (Self::Unmanaged, "UNMANAGED"),
        (Self::Review, "REVIEW"),
        (Self::Go, "GO"),
        (Self::Changes, "CHANGES"),
        (Self::Question, "QUESTION"),
        (Self::Chain, "CHAIN"),
        (Self::Digest, "DIGEST"),
        (Self::Approved, "APPROVED"),
        (Self::Stop, "STOP"),
        (Self::Hold, "HOLD"),
        (Self::OrphanPr, "orphan-pr"),
        (Self::Checks, "CHECKS"),
        (Self::Card, "CARD"),
        (Self::HighLoad, "HIGH-LOAD"),
        (Self::Back, "BACK"),
    ];

    /// A kind that asks for an answer: it waits for one until the reader reports.
    pub fn asks(self) -> bool {
        matches!(self, Self::Ask | Self::Question | Self::Blocked)
    }

    /// An agent's kind that asks nothing of its reader: a word for information, or a report other
    /// than READY. A kind not known may ask.
    pub fn asks_nothing(self) -> bool {
        self.ring() == TellRing::Waits || self.is_report() && self != Self::Ready
    }

    /// The wire spelling of a named kind; `Other` has none, so naming it fails the build.
    pub const fn wire(self) -> &'static str {
        let mut i = 0;
        while i < Self::NAMED.len() {
            if Self::NAMED[i].0 as u8 == self as u8 {
                return Self::NAMED[i].1;
            }
            i += 1;
        }
        panic!("TellKind::Other has no wire spelling")
    }

    /// A kind an agent sends with `tell` or `broadcast`. The rest are the fleet's own (host
    /// notices, digests, dead letters, the tick, the hub's answers), written by the fleet
    /// directly and never through the CLI.
    pub fn is_agent(self) -> bool {
        matches!(
            self,
            Self::Ready
                | Self::Done
                | Self::Merged
                | Self::Report
                | Self::Retire
                | Self::Open
                | Self::Fix
                | Self::Ack
                | Self::Info
                | Self::Fyi
                | Self::Note
                | Self::Ask
                | Self::Answer
                | Self::Decide
                | Self::Blocked
                | Self::Handoff
                | Self::Review
                | Self::Go
                | Self::Changes
                | Self::Question
                | Self::Stop
                | Self::Hold
        )
    }

    /// The wire spelling of a kind an agent typed (any case), or why it is refused: one the
    /// list lacks, or one only the fleet sends.
    pub fn named(kind: &str) -> Result<&'static str, String> {
        let upper = kind.trim().to_ascii_uppercase();
        let agents = Self::NAMED.iter().filter(|(k, _)| k.is_agent());
        match agents.clone().find(|(_, k)| *k == upper) {
            Some((_, k)) => Ok(k),
            None => Err(format!(
                "tell kind `{kind}` refused: not an agent's; use one of: {}",
                agents.map(|(_, k)| *k).collect::<Vec<_>>().join(" ")
            )),
        }
    }

    /// The kind a wire string names; exact, as the fold compares kinds.
    pub fn parse(kind: &str) -> Self {
        Self::NAMED
            .iter()
            .find(|(_, k)| *k == kind)
            .map_or(Self::Other, |(t, _)| *t)
    }

    /// A status report: nothing for the recipient to act on now, nor for its sender if unread.
    pub fn is_status(self) -> bool {
        matches!(
            self,
            Self::Merged | Self::Done | Self::Retire | Self::Open | Self::Fix
        )
    }

    /// Informational: nothing for the recipient to act on, nor for its sender if unread.
    pub fn is_informational(self) -> bool {
        matches!(self, Self::Ack | Self::Info | Self::Fyi)
    }

    /// Reports the work finished: refused from an agent that skipped its mail.
    pub fn is_report(self) -> bool {
        matches!(self, Self::Done | Self::Merged | Self::Ready | Self::Report)
    }
}

/// #456: what a PR looked like on GitHub when the writer read it, so the coordinator's tick can
/// wake on a state transition instead of a text diff. The coordinator tick writes one when an
/// open PR's observation changes, and the merged or closed one when it leaves the open list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrState {
    /// `owner/repo`.
    pub repo: String,
    pub pr: u64,
    pub state: PrPhase,
    /// The head commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<PrChecks>,
    /// GitHub's review decision, e.g. `approved`, `changes_requested`, `review_required`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mergeable: Option<bool>,
    /// #2012: how long `head`'s checks took, once all are green. Absent otherwise and from older
    /// writers; no writer sets it yet (wire rule, step 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<CiTimes>,
    /// #2573: the PR's title, from the listing the writer reads.
    #[serde(deserialize_with = "some_title")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<ForgeTitle>,
}

/// The most characters of a [`ForgeTitle`].
const TITLE_MOST: usize = 200;

/// A title as a forge gives it: a stranger's words, on a public repository. It is cleaned and
/// cut where it is read, and it has no `Display`: the board's page is the one reader, so it can
/// reach no ring, brief or prompt by being formatted into one.
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "String")]
pub struct ForgeTitle(String);

impl ForgeTitle {
    /// A forge's words as a title; none where cleaning leaves nothing.
    pub fn said(words: &str) -> Option<Self> {
        Some(Self::from(words.to_string())).filter(Self::has_words)
    }

    fn has_words(&self) -> bool {
        !self.0.trim().is_empty()
    }

    /// The words, for the page to draw as plain text. `tests/forge_title.rs` holds its callers.
    pub fn for_page(&self) -> &str {
        &self.0
    }

    /// The words, only to rank work by: no word of them may come out again.
    /// `tests/forge_title.rs` holds its callers.
    pub fn for_ranking(&self) -> &str {
        &self.0
    }
}

/// A title as it is kept and listed: no hidden character, no more than `TITLE_MOST`.
pub(crate) fn clean_title(words: &str) -> String {
    let kept = words
        .chars()
        .filter_map(|c| match crate::state::is_hidden_char(c) {
            false => Some(c),
            true => c.is_whitespace().then_some(' '),
        });
    kept.take(TITLE_MOST).collect()
}

impl From<String> for ForgeTitle {
    fn from(said: String) -> Self {
        Self(clean_title(&said))
    }
}

/// A title with nothing left after cleaning is none.
fn some_title<'de, D: Deserializer<'de>>(said: D) -> Result<Option<ForgeTitle>, D::Error> {
    let title = Option::<ForgeTitle>::deserialize(said)?;
    Ok(title.filter(ForgeTitle::has_words))
}

impl std::fmt::Debug for ForgeTitle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ForgeTitle(..)")
    }
}

/// How long one head's checks took, in seconds: from the first check's start to the end of the
/// last required one, and each job's own run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CiTimes {
    pub secs: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub jobs: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrPhase {
    Open,
    Draft,
    Merged,
    Closed,
}

impl PrPhase {
    /// The phase table: open and draft move freely and end merged or closed; a closed PR may
    /// reopen (or merge after a reopen no tick saw); merged is terminal.
    pub fn may_become(self, next: PrPhase) -> bool {
        use PrPhase::*;
        match (self, next) {
            (Open | Draft, _) => true,
            (Closed, _) => true,
            (Merged, Merged) => true,
            (Merged, Open | Draft | Closed) => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrChecks {
    Pending,
    Pass,
    Fail,
}

/// The host asked the root coordinator `agent` to rotate its `session` (an `agent.up` id), for
/// `why`. The tell carries the instructions; this event carries the session-scoped fact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RotateNudged {
    pub agent: String,
    pub session: String,
    pub why: String,
}

/// `agent` started rotation `attempt` of its `session`. Attempts increase monotonically for an
/// agent id; events of an older one or another session are refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RotateStarted {
    pub agent: String,
    pub session: String,
    pub attempt: u32,
}

/// #458: `agent-fleet coordinator rotate` failed to hand the root coordinator `agent` to a fresh
/// session, for `reason`. The rotating coordinator writes its own; its host writes the one
/// failure the session cannot, a detached finish process already gone. `session` and `attempt`
/// name the rotation they belong to; older writers omit them and the fold treats their reports
/// as legacy, never as facts about a newer session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RotateFailed {
    pub agent: String,
    pub reason: String,
    /// The session (`agent.up` id) whose rotation failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    /// Whether the old session had already left the pane, so no coordinator is necessarily up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_shell: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentUp {
    pub agent: String,
    pub host: String,
    /// Agent program, e.g. `claude`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub state: AgentState,
    /// Multiplexer pane currently hosting the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentStateChanged {
    pub agent: String,
    pub state: AgentState,
    /// The session (`agent.up` event id) this state belongs to; the fold refuses another
    /// session's (#455). Absent from older writers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The agent's screen says its own background shell still runs, so a `done` is not a stop
    /// (#853). Absent from older writers; no writer sets it yet (wire rule, step 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg_job: Option<bool>,
}

/// An agent already up seen again in the same pane (a re-listing after a herdr reconnect): the
/// heartbeat of the session its `agent.up` opened. Only `agent.up` opens a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSeen {
    pub agent: String,
    /// The id of the `agent.up` that opened the session.
    pub session: String,
    pub state: AgentState,
}

/// An agent's name was set by the fleet, not by herdr: the host restored the name herdr dropped
/// when the agent restarted in its pane, `adopt` named a pane, or `rename` (#711) renamed a live
/// agent. Written just before the `agent.up` that carries the name (`rename`: none follows,
/// the incarnation goes on under the new id); `rule` says which.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentRenamed {
    /// The agent's full id after the rename.
    pub agent: String,
    pub pane: String,
    /// The id it had until now (a pane-id name, `agent:<host>/<session>/<pane>`), when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The rule that did it, e.g. `pane-name-memory`.
    pub rule: String,
    /// Rule `succeed` (#1356): the id an earlier incarnation of `agent` keeps its own session and
    /// spawn records under. No other rule has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<String>,
}

/// The conversation that was rung is over: the program changed session in place (`/clear`) or
/// its pane is back at a shell. Those tells have had no ring.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentCleared {
    pub agent: String,
}

/// What an agent's program was started with, and what was left out (#3377): names only, never a
/// variable, the value of an argument or the path of a file that holds a key. Written by its host
/// at a start and a restart. Read now, written by nothing yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentTools {
    pub agent: String,
    pub host: String,
    /// The `agent.up` id it is about; the fold refuses another session's.
    pub session: String,
    /// Absent, as each field here: the host cannot tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The permission level, in the words of `Asking::level`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    /// The browser tools it has, by name; empty: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<Vec<String>>,
    /// The MCP servers it has, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub servers: Option<Vec<String>>,
    /// The folders it was given to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folders: Option<Vec<String>>,
    /// What the machine has and the agent does not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<Without>,
}

/// One tool an agent was started without.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Without {
    pub name: String,
    /// The setting that took it away, e.g. `profiles.<name>.browser`; absent: nobody named it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setting: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentDown {
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The session (`agent.up` event id) this down ends; the fold refuses another session's
    /// (#455). Absent from older writers: then it ends whichever session is up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostHealth {
    pub host: String,
    /// Bytes available to unprivileged users on the worktree volume, from the last disk sample.
    pub disk_free: u64,
    pub disk_total: u64,
    pub agents: u32,
    /// The machine's load, core count and memory. Absent in reports from before host-load
    /// heartbeats, or when the platform cannot read them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineStats>,
    /// When the disk numbers were sampled, and the cached `dust` breakdown of what uses them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<DiskReport>,
    /// Repositories this host serves (`[repos]` merged with its `--repo` flags), so routing can
    /// tell whether another host can take a spawn. Empty with no `claude_untrusted`: not known
    /// yet, so the ones reported before stand (#1332).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// Of those, the ones whose checkout Claude Code would ask to trust ("Is this a project you
    /// trust?") for one of the repository's claude review profiles, or whose fleet.toml does not
    /// load: the fleet never answers it, so no claude reviewer of that repository is placed on
    /// this host (#487, #489). Sent, empty or not, by every host that can read its home and its
    /// connected repositories: absent (an older host, or one that could not read them) proves
    /// nothing, so no reviewer is moved there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_untrusted: Option<Vec<String>>,
    /// Of `repos`, the ones whose forge numbers issues and pull requests apart, so `#<n>` is an
    /// issue there and a pull request `#pr<n>`. Absent says nothing of any (#2141).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numbers_apart: Option<Vec<String>>,
    /// The release its `[update] hold` keeps it at (#2003). Nothing writes it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<HeldRelease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<HostStats>,
    /// The commit the host's binary was built from; absent when built outside a git checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Since when the host's fetch has found `origin/main` ahead of `commit`; absent when it is
    /// not behind, or cannot tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind_since: Option<DateTime<Utc>>,
    /// The host follows `agent-fleet rename` (#711): it renames the herdr pane and its own
    /// record of it. Absent from an older host, whose agents the hub does not rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renames: Option<bool>,
    /// The host follows `agent.renamed` of rule `succeed` (#1356). Absent from an older host,
    /// whose replica would keep two ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub succeeds: Option<bool>,
    /// The host does what `needs` of a spawn and `more` of a restart ask (#3377). Absent from a
    /// host that refuses both. Read now, written by nothing yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gives: Option<bool>,
    /// When the host's last worktree scan began, sent after that scan's `worktree.state` and
    /// `worktree.gone` events (#801): a scanned tree missing from the fold then is gone. Absent
    /// from an older host; no writer sends it yet (wire phase 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scanned_at: Option<DateTime<Utc>>,
    /// How many jobs of the machine's heavy queue run now (#1646); absent from an older host,
    /// one with no `[heavy]` section, or one that could not count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy_running: Option<u32>,
    /// The machine's heavy queue beyond its oldest job, which the `heavy` resource names (#2598);
    /// absent from an older host, one with no `[heavy]` section, or one that could not read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heavy: Option<HeavyQueue>,
    /// `true`: the host's binary was installed with Homebrew, which alone updates it (#1834).
    /// Absent from every other host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homebrew: Option<bool>,
    /// The connected repositories whose default branch has cleanup scripts of its own, so the
    /// board offers none (#1902). None: this report did not look, and the last answer stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub with_cleanup: Option<Vec<String>>,
    /// The agent programs the host knows, and where each comes from (#2007). Absent from an
    /// older host: the list reported before stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub programs: Option<Vec<HostProgram>>,
    /// The leads on this host that are due to hand themselves over and are not asked, as the
    /// handover would be refused (#2791); empty: none. Absent from an older host, and from a
    /// report that did not look. Nothing writes it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate_refused: Option<Vec<RotateRefused>>,
}

/// A lead that its host does not ask to hand itself over, and why the handover would be refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RotateRefused {
    pub agent: String,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostProgram {
    pub kind: String,
    /// `built-in`, `shipped` or `local`.
    pub source: String,
}

/// A release a machine holds: `[update] hold` in its fleet.toml, and `host.health.held`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HeldRelease {
    pub release: String,
    /// What the release's tag named when the hold was made: a tag moved since is refused.
    pub commit: String,
    pub since: DateTime<Utc>,
}

/// One machine's load and memory at a `host.health` report. Load is the system load average;
/// memory is bytes. `cores` is the online CPU count the load is compared against.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MachineStats {
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    pub cores: u32,
    pub memory_used: u64,
    pub memory_total: u64,
    /// Swap in use and provisioned, bytes; zero when the platform cannot read them.
    #[serde(default)]
    pub swap_used: u64,
    #[serde(default)]
    pub swap_total: u64,
    /// The battery of a host that has one, as its watch last read it (#2472).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<PowerStats>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PowerStats {
    pub on_battery: bool,
    pub percent: u8,
}

impl PowerStats {
    /// What a listing of hosts says of it: nothing on AC.
    pub fn words(&self) -> Option<String> {
        self.on_battery
            .then(|| format!("on battery at {}%", self.percent))
    }
}

/// One large directory in a host's cached disk-use breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskEntry {
    /// What it measures: `worktrees` (one worktree), `cache`, `swap`, or `other` (used minus
    /// everything measured, never walked).
    pub root: String,
    pub path: String,
    pub bytes: u64,
    /// The fleet-spawned agent a cache path is attributed to through its spawn record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// The disk sample `disk_free`/`disk_total` came from. Free space is statvfs, never a traversal;
/// `breakdown` is the separate, cached `dust` answer to what uses the space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskReport {
    pub sampled_at: DateTime<Utc>,
    /// When `breakdown` was measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakdown_at: Option<DateTime<Utc>>,
    /// Empty with the `breakdown_at` of the report before: left out, and the fold keeps the
    /// list it has (#1526). Empty with another `breakdown_at`: measured, and nothing found.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub breakdown: Vec<DiskEntry>,
}

/// What runs in a machine's heavy queue, and what holds the next job (#2598).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HeavyQueue {
    pub running: Vec<HeavyJob>,
    /// Why the oldest waiter does not start: the load, the memory or the gap between starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HeavyJob {
    pub pid: u32,
    /// When it was admitted.
    pub since: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Its command line, cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub scope: Option<ShortCmd>,
    /// The agent it is of, by the marks of its process: nobody else is charged for it (#3066).
    /// Absent: not told, and it is whoever's tree `cwd` is in. Read only until every host and the
    /// hub read it; no writer sets it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// The host agent's own vitals. Counters run from the host's start, so a drop in `uptime_s`
/// between two reports is a restart.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostStats {
    pub uptime_s: u64,
    /// Peak resident memory of the host process.
    pub max_rss_kb: u64,
    /// User + system CPU time of the host process.
    pub cpu_ms: u64,
    /// Doorbells typed into an agent.
    pub rings: u64,
    /// Rings that failed or were not followed by `working`.
    pub ring_failures: u64,
    /// Failed herdr calls and dropped herdr subscriptions.
    pub herdr_errors: u64,
    /// Events this host could neither send nor spool.
    pub write_failures: u64,
    /// Events this host sent to the spool instead of the hub.
    pub spooled: u64,
    /// The last things that failed, newest last, at most 10. Empty from a host that sends
    /// only the counts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<HostError>,
}

/// One failure behind a `HostStats` counter. No text of a message, a screen or a multiplexer's
/// answer goes in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostError {
    pub at: DateTime<Utc>,
    /// The counter it is of: `ring`, `herdr` or `write`.
    pub kind: String,
    /// The agent or the command that failed.
    pub subject: String,
    /// What happened, in plain words.
    pub text: String,
    /// When a later try of it ended well; absent while none has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered_at: Option<DateTime<Utc>>,
}

/// What an agent's processes cost: the pane's whole process tree, sampled by its host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentUsage {
    pub agent: String,
    /// Memory, CPU and process count, from `/proc` on Linux and one `ps` call on macOS; absent
    /// when the pane has no process tree, and then just `cwd` is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_kb: Option<u64>,
    /// CPU since the previous sample, in percent of one core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub procs: Option<u32>,
    /// Where the agent works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The session (`agent.up` id) the sample is of; the fold refuses another one's (#502).
    /// Absent from older writers: then whichever session is up takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// #458: the program's live context size in tokens (claude: the last request's input).
    /// The host's usage scan sets it from the agent's fresh statusline snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    /// #458: the program's own session id (claude's `session_id`) the context size is of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_session: Option<String>,
    /// #1968: the program runs an older version than the one installed. Absent when it runs the
    /// installed one, when that cannot be told, and from older writers. The host's scan sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<Behind>,
}

/// The version an agent's program runs and the newer one installed for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Behind {
    pub running: String,
    pub installed: String,
}

/// An agent's declared level and the lead it reports to. Without `level` the agent's role is
/// removed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentRole {
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<Level>,
    /// Whom the agent reports to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// What a domain lead owns, e.g. `payments`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

/// The usage quota one agent program account reports on a host, e.g. claude's `5h` and `week`
/// windows. Each machine is logged in to its own accounts, so the quota is per host. Sent when anything
/// but `read_at` changes, and once at host start; agy's probe is the exception, republished so
/// its `read_at` keeps proving freshness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentQuota {
    pub host: String,
    /// The quota account key: usually the agent program (`claude`); a claude profile with its own
    /// `CLAUDE_CONFIG_DIR` reports as `claude@<configured value, with non-path characters percent-encoded>`, and a profile that pays with its own key (`env_file`) as `key@<the key files, encoded so>`. A plain string, so a new program needs no schema change.
    pub kind: String,
    pub windows: Vec<QuotaWindow>,
    /// The account's plan, when the program reports it, e.g. `plus`, `Pro`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// The program reports it is out of quota.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exhausted: bool,
    /// When the numbers were read at the source: their staleness, not the scan's.
    pub read_at: DateTime<Utc>,
}

/// One quota window: `used_pct` of the limit spent, resetting at `resets_at`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuotaWindow {
    /// The window's name, e.g. `5h`, `day`, `week`.
    pub name: String,
    /// 0–100.
    pub used_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<DateTime<Utc>>,
}

/// A git worktree on a host, as its last scan found it. Sent when it changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorktreeState {
    pub host: String,
    pub path: String,
    /// The main checkout the worktree belongs to.
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub head: String,
    /// Commits on HEAD that no remote has.
    pub unpushed: u32,
    /// Modified and untracked files.
    pub dirty: u32,
    /// Of `dirty`, submodule pointers that moved.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dirty_submodules: u32,
    /// Files changed against the default branch, plus dirty ones; at most `MAX_FILES`.
    pub files: Vec<String>,
    pub last_commit: DateTime<Utc>,
    /// Everything this branch changed is already in the default branch (merged, squashed or
    /// never started): it holds no work of its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_main: bool,
    /// A linked worktree under herdr's worktree directory, where herdr and `agent-fleet spawn`
    /// create them: only these can be `forgotten`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub herdr: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Most files a `worktree.state` lists.
pub const MAX_FILES: usize = 200;

/// Processes running in a worktree that no agent's process tree holds: dev servers, databases,
/// test runs, shells. Sent each scan while there are any, then once with `procs: 0`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorktreeProcs {
    pub host: String,
    pub path: String,
    pub procs: u32,
    pub rss_kb: u64,
    pub cpu_pct: u32,
    /// Distinct process names, at most 8.
    pub names: Vec<String>,
    /// At most 20.
    pub pids: Vec<u32>,
    /// The directory is gone: nothing that could stop these processes knows they are there.
    pub orphaned: bool,
    /// When the scan's process table read began. The pid list is legacy evidence with no
    /// per-pid start times; this conservative read time is its reuse bound. Absent only in
    /// records written before the field existed, which fail closed as kill proof.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<DateTime<Utc>>,
}

/// A process holds (`resource.taken`) or queues for (`resource.waiting`) a resource on its host:
/// a lock the host reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResourceHold {
    pub host: String,
    /// The host's name for it, e.g. `sim` or `build.1`.
    pub resource: String,
    pub pid: u32,
    /// When the process started: tells the seat from a later process's under a reused pid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// What the process says it is doing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// When it took the resource or joined the queue.
    pub since: DateTime<Utc>,
    /// The agent it is of, by the marks of its process: nobody else is charged for it (#3066).
    /// Absent: not told, and it is whoever's tree `cwd` is in. Read only until every host and the
    /// hub read it; no writer sets it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// `pid` let go of the resource or left its queue. Without `pid`: nobody holds or waits for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResourceReleased {
    pub host: String,
    pub resource: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The released seat's process start: a release naming an earlier attempt does not
    /// clear a later process's seat under the same pid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
    /// When the released seat took the lock or joined the queue: a release naming an
    /// earlier seat does not clear a re-take by the same process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
}

/// A capacity rule: at most `max` worktrees hold any of `resources` on `host` at once, until
/// `until`. Replaces the rule of the same `name`; an empty `resources` removes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResourceLimit {
    pub host: String,
    pub name: String,
    pub resources: Vec<String>,
    pub max: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
}

/// `agent-fleet kill` refused to signal `pid` on `host`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KillRefused {
    pub host: String,
    pub pid: u32,
    pub name: String,
    pub reason: String,
}

/// The usual time of some finished tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Times {
    pub n: usize,
    /// The median, in seconds.
    pub usual_s: u64,
    /// Three in four took no longer than this.
    pub slow_s: u64,
}

/// What `assess` said of the task when it was given out, and the kind a person or an agent gave
/// it (#2198). The log alone keeps it: the fold holds nothing of it. No title and no text.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAssessed {
    /// The kind its writer gave: they know the work. The last one given counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The kind the rules read off the title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_kind: Option<String>,
    /// The repository's usual time, as said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_times: Option<Times>,
    /// That of the tasks alike it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alike_times: Option<Times>,
    /// That of the tasks of its kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_times: Option<Times>,
    /// The tasks alike it: their issue or pull request, else their id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alike: Vec<String>,
}

/// `agent-fleet hook bash` refused `command` (the herdr argv it found, joined): it types into
/// `pane` on `host`, which `agent` holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneRefused {
    pub host: String,
    pub pane: String,
    pub agent: String,
    #[schemars(with = "String")]
    // lint-allow(wire): the same field, a string on the wire as before; only its Rust type is new.
    pub command: ShortCmd,
}

/// A host's latest read of one thing it watches (a log's last refusal line, a unit's state):
/// `ok` false is a finding until a later report of the same `name` says `ok`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchReported {
    pub host: String,
    pub name: String,
    pub ok: bool,
    pub line: String,
}

/// A host's whole set of standing leads, as its machine fleet.toml `[leads]` declares them
/// (#1265). It replaces that host's earlier set, so a removed declaration goes with it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeadDeclared {
    pub host: String,
    pub leads: Vec<DeclaredLead>,
}

/// The declaring host stops starting a standing lead (#1265): it kept going down, so a person
/// looks first. It holds until the lead comes up or its declaration changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeadStopped {
    pub host: String,
    pub repo: String,
    pub why: String,
}

/// One standing lead: the repository it leads, its agent id on the declaring host, the profile
/// it starts with and the brief file it is given there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeclaredLead {
    pub repo: String,
    pub agent: String,
    pub profile: String,
    pub brief: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorktreeGone {
    pub host: String,
    pub path: String,
}

/// A retire owns the tree (`tree::Tree::Retiring`): until `worktree.retire_ended`, no
/// `spawn.result` for a spawn that claims it is taken (#505).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorktreeRetiring {
    pub host: String,
    pub path: String,
    /// The host that runs the retire.
    pub by: String,
    pub at: DateTime<Utc>,
    /// The agent whose spawn claims the tree, when the tree is marked with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// The retire of the tree ended: done or refused, the tree is no longer owned by it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorktreeRetireEnded {
    pub host: String,
    pub path: String,
    /// True: removed (`RetireDone`). False: kept (`RetireRefused`).
    pub done: bool,
    /// The `at` of the `worktree.retiring` this ends: the attempt. An end of any other attempt
    /// is refused (#505).
    pub at: DateTime<Utc>,
}

/// `task rename` (#711): the task's slug, its title, or both change. The envelope's `task` is
/// the id it has until now; its state, history, blockers, asks and owner move to `to`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskRenamed {
    /// The task's new id, `task:<project>/<slug>` in the same project; absent keeps the id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// The new title; absent keeps the title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCreated {
    pub title: String,
    /// Where the spec lives (an issue, a doc).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAssigned {
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// The expected open time this assignment carries, copied from the spawn that caused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<Expect>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskUnassigned {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskStateChanged {
    pub state: TaskState,
    /// Why, when the writer is not the one whose work it is (#2576), or what an end leaves
    /// (#3172: `task done --all`, `--rest`, `--given-up`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// How the `reason` begins of a `task.state` that ends nothing: it repeats the outcome of an end
/// that is in the log and says more of it (#3172). A hub from before refuses it.
const SAID_LATER: &str = "said after the end: ";

impl TaskStateChanged {
    /// `words` about the end `state` of a task that has ended.
    pub fn later(state: TaskState, words: &str) -> Self {
        Self {
            state,
            reason: Some(format!("{SAID_LATER}{words}")),
        }
    }

    /// What was said, where this is no end but words about one: whoever counts ends skips it.
    pub fn said_later(&self) -> Option<&str> {
        self.reason.as_deref()?.strip_prefix(SAID_LATER)
    }
}

/// `task.record`: what the forge says of the issue or pull request that is the task's record
/// (#2573). A `task.state` says what an agent or a host made of the task; this says how the record
/// ended, which an agent's own close does not. The host's record pass writes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskRecord {
    pub state: RecordState,
    /// When the forge says the record came to this state; where it gives none (a reopening),
    /// when the writer asked. Required: an undated word would let an older one in behind it.
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordState {
    /// Not closed, or closed and then reopened.
    Open,
    /// An issue closed as completed, or a merged pull request.
    Completed,
    /// Closed any other way.
    NotPlanned,
}

impl TaskRecord {
    /// The move table: any state may follow any, the forge allows each, by date. A later word
    /// stands, a repeat of the state included, so its date moves; an older one changes nothing,
    /// whatever its state. Of one date, the one read last stands.
    pub fn may_follow(&self, stands: Option<&TaskRecord>) -> bool {
        stands.is_none_or(|s| self.at >= s.at)
    }
}

/// `task` is blocked by `on`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Dep {
    pub on: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlockerRaised {
    /// The agent a lead keeps at rest on purpose (#2576), on an event with no task. Readers only
    /// for now: no writer sets it until the hub and every host read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    pub what: String,
    /// Who or what has to act: an agent, a resource, an ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unblocks_when: Option<String>,
    /// When the hold ends, as an instant (#183). Readers only for now: no writer sets it until
    /// the hub and every host read it, so an older binary never meets the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_at: Option<DateTime<Utc>>,
    /// A process on the raiser's host the block waits on (a lock holder). That host resolves
    /// the blocker once the pid is gone or no longer started at `started`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// When `pid` started, read when the blocker was raised: a reused pid started later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
}

/// Resolves the `blocker.raised` named by the envelope's `re`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlockerResolved {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AskRaised {
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    /// A link to the context needed to answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Set on a host's escalation (#567): the stall only a person can clear, `<cause>@<host>`.
    /// One open ask per cause; the host withdraws it when the cause clears.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// The options that are sent only with the operator's note (#1239): the board opens a text
    /// field for one and never sends it bare. Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_options: Vec<String>,
    /// The asker's mark that the answer can wait (#1239): the card sits under "Not urgent".
    /// Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_urgent: bool,
    /// The lead who runs the work the question is about (#1252), an agent id: most asks are
    /// raised by the root coordinator for somebody else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// The work the question is about (#1252), `owner/repo#n`: its task names the lead when
    /// `lead` does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// The name of the rule by which this is the operator's decision (#1741), grouped on as
    /// written. Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// One sentence: why the rule applies here (#1741). Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The agent this question is for (#1750), a lead's id or `coordinator`; absent: the
    /// operator. Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addressee: Option<String>,
    /// The questions this card to the operator passes on (#1750), by their `ask.raised` ids.
    /// Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub passes: Vec<String>,
    /// The one option that is a yes to merges, and to which (#2898). `State::refuses_merge_yes`
    /// says which mark the hub takes. `ask --merge-yes` writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_yes: Option<MergeYes>,
    /// The one option that is a yes to work, and to which issues (#3172).
    /// `State::refuses_builds` says which the hub takes. Read now, written once every host
    /// reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builds: Option<Builds>,
}

/// Work the operator is asked for: `option`, alone or with a note behind it, agrees to each of
/// `issues`. It approves nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Builds {
    /// The text of one of the card's options.
    pub option: String,
    /// Each `owner/repo#n`.
    pub issues: Vec<String>,
}

/// What a merge card's yes is: `option`, pressed as it is written, approves each of `merges` at
/// exactly its head. Any other answer, the option with a note included, approves none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeYes {
    /// The text of one of the card's options.
    pub option: String,
    pub merges: Vec<MergeAsked>,
}

/// One merge the operator is asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeAsked {
    /// `owner/repo`.
    pub repo: String,
    pub pr: u64,
    /// The full head, 40 hex: the yes is of this one.
    pub head: String,
}

/// The answer to the `ask.raised` named by `re`: the operator's, given on the board, or, for a
/// question with an `addressee`, that agent's or the root coordinator's (#1750). The answer
/// reaches the asker as the `msg.sent` named by `msg`, written in the same step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AskAnswered {
    /// A chosen option or free text.
    pub answer: String,
    /// An approval, not just an answer. Never implied by choosing an option.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approve: bool,
    /// For an approval: the exact question text the approval applies to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approves: Option<String>,
    /// The `msg.sent` that carries the answer to the asker.
    pub msg: String,
    /// The asker should have answered this without the operator (#1741; `true` since #2881 only
    /// on a card sent back to the lead); absent: not
    /// asked, which is neither yes nor no. Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avoidable: Option<bool>,
    /// The row of the table of who decides what by which the answerer decided (#2823). Read now,
    /// written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// One sentence: why that rule (#2823). Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// The `ask.raised` named by `re` is dropped unanswered: a withdrawal decides nothing, so
/// unlike `ask.answered` it is agent-written — by the asker, an agent on the asker's lead
/// chain, or the root coordinator — or, for a host's escalation, host-written. The hub refuses
/// anyone else, and an ask already answered or withdrawn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AskWithdrawn {
    /// Why the ask no longer needs an answer.
    pub reason: String,
    /// What the operator answered in chat, when that is why (#1741). A record: it decides nothing
    /// by itself. Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// Whether `answer` holds from now on, or answered one case (#2584); absent: not said. Read now,
    /// written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<bool>,
    /// Whether `answer` is the person's own words, not a summary of them (#2584); absent: not said.
    /// Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quoted: Option<bool>,
}

/// An operator's answer to the `ask.raised` named by `re`, saved at the press and not sent yet
/// (#1269): the hub sends it at `until`, unless an `answer.undone` names this event first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerHeld {
    /// A chosen option or free text.
    pub answer: String,
    /// An approval, not just an answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approve: bool,
    /// For a change of an answer already given: the answer it replaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// The page's own id of the press: the same one again is the same press.
    pub press: String,
    /// When the hub sends it, by the hub's clock.
    pub until: DateTime<Utc>,
    /// The tick of `ask.answered` (#1741), held with the answer. Read now, written once every
    /// host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avoidable: Option<bool>,
}

/// The operator took back the held answer `held` of the ask named by `re` before it was sent
/// (#1269): the ask is open again, or has the answer it had before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerUndone {
    /// The id of the `answer.held`.
    pub held: String,
}

/// A doorbell: a short prompt pointing at an event or a task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MsgSent {
    /// A full agent id, or `coordinator`: whichever up agent holds the root-coordinator role
    /// when the message is delivered.
    pub to: String,
    /// What the recipient should do, e.g. `REVIEW`, `FYI`, `UNBLOCKED`.
    pub kind: String,
    /// The event or task the message is about.
    #[serde(rename = "ref")]
    pub reference: String,
    pub text: String,
    /// A host's `DEADLETTER` digest: the tells it hands over, each taken off its recipient's
    /// queue by this one event. A host's `UNREAD` letter: the further tells it hands back (marked,
    /// still queued).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closes: Vec<String>,
    /// A broadcast: every recipient's `msg.sent` shares this id (`agent-fleet broadcast`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// By when its sender needs the answer (#2967). Read, not written yet: an older binary
    /// refuses the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_by: Option<DateTime<Utc>>,
}

/// The `msg.sent` named by `re` reached the agent, which then turned `observed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MsgDelivered {
    pub to: String,
    pub observed: AgentState,
    /// When the ring that worked was typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rung: Option<DateTime<Utc>>,
    /// Rings it took, this one included.
    // `Some(0)`: closed unrung, a stale status report (host.rs delivery_loop).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<u32>,
    /// The ring asked for an ack (`(ack: agent-fleet read)`): the tell stays unread, and is rung
    /// again, until its recipient's `msg.read`. Absent on rings older than the ack.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ack: bool,
    /// The id of the `agent.up` of the recipient the ring was made to: a report naming an older
    /// one is refused. A rollback must land on a binary that reads it (the fold half of #504 or
    /// later): an older one refuses the whole log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The ring is proven taken: its program reported a `prompt` holding this doorbell's id after
    /// the ring, or a mailbox doorbell was read at a tool call, so the agent holds the text and
    /// `hook unread` need not print it again (#811). The fold ignores it when a compaction, a
    /// reset or a new program came after `rung`. The host sets it; see PROTOCOL.md.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub taken: bool,
}

/// The recipient read the `msg.sent` named by `re` itself (`agent-fleet read`): its ack. Only
/// the agent the message reached counts; anyone else's `msg.read` is ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MsgRead {}

/// An agent program running outside every herdr pane tree on `host`, reported by the host's
/// process scan. `procs: 0`-style clearing: the next scan without it sends the same event minus
/// `program`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentUnmanaged {
    pub host: String,
    pub pid: u32,
    /// The program (`claude`, `devin`, `codex`); absent clears the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// When it was first seen unmanaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    /// The process's start: pins the record against pid reuse — a set records it, a clear
    /// names the start it clears and is refused for a record started at another time.
    /// Absent in events from a binary that does not write it; an unnamed clear still
    /// clears, as it always has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
}

/// A process an agent started that the watch tick found hung: at most 1% CPU, no change to a
/// stdout/stderr file, and no new or working child for two ticks in a row. `pid` is the
/// topmost hung process, `pids` it and every hung process under it. `evidence` absent clears
/// it (see `watch::to_clear`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessHung {
    pub host: String,
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pids: Vec<u32>,
    /// The agent that started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub command: Option<ShortCmd>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
    /// CPU, the last output, the deepest descendant's command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// When it was first found hung.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    /// When the host last confirmed it hung; it re-reports every tick it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<DateTime<Utc>>,
    /// Who has been told about this hang. Absent on a report from a binary that does not write
    /// it: the fold then keeps the notice it already holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<HangNotice>,
}

/// How far the notice of one hung process has gone. It only moves forward: `Untold`, then
/// `OwnerTold`, then `Escalated` (`hang_next` in `state.rs` is the table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HangNotice {
    Untold,
    OwnerTold { at: DateTime<Utc> },
    Escalated { at: DateTime<Utc> },
}

/// A process on the writer's host doctor proved an orphan: reparented to init with its
/// device gone, a lock's recorded owner dead, or a reparented leftover of a retired,
/// deleted or unheld worktree. `why` absent clears it — the process is gone or somebody's
/// parent chain claimed it. A positive proof without `started` folds nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessOrphaned {
    pub host: String,
    pub pid: u32,
    /// Where it runs, when the platform reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The proof: `"group leader dead"`, `"device gone"`, `"<resource> lock owner dead"`,
    /// `"worktree retired"`, `"worktree gone"`, `"stray in an unheld worktree"`, or
    /// `"stray in a live worktree"` (reported, but the fleet never proves it killable —
    /// the tree's own agent can still `kill` it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// When the proof first held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    /// The proved process's start time: the process-attempt id. A positive proof without it
    /// folds nothing, and a kill matches the live process against it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
}

/// A process on the writer's host a service manager runs: a member of a systemd
/// `*.service` cgroup on Linux (a `*.scope` — a login session, a pane — is never one),
/// or a job `launchctl list` names on macOS. Reported only for pids an orphan proof
/// would otherwise hold. Service-managed is intentional: the watch never proves it an
/// orphan and `proc`/`ps`/`doctor` show it kept. `unit` absent clears it — the process
/// is gone or its cgroup moved. A positive report without `started` folds nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessService {
    pub host: String,
    pub pid: u32,
    /// The unit or label that owns it, e.g. `"nginx.service"`; absent clears the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// The process's start time: the record dies with the process it named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
}

/// An agent's declaration that a process on `host` it runs on purpose is not an orphan:
/// the watch skips it and `proc`/`ps`/`doctor` show it kept, until `until` passes, the
/// process exits (`proc.unkept`), the owning `agent` retires, or — with no `until`
/// set — the owning agent stays down past a restart's length. A descendant that started at or after the kept
/// process shares the cover whatever its own cwd. Written by the owning agent or its lead — or,
/// for a process no worktree owns, by the agent named in `--for` itself, a domain-lead or
/// the root-coordinator (`agent` is then `--for` or the caller). A second keep for the same
/// `<host>:<pid>` replaces the first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessKept {
    pub host: String,
    pub pid: u32,
    /// The agent the process belongs to; its retire ends the keep.
    pub agent: String,
    /// Why it runs on purpose, e.g. `"serving the review build"`.
    pub why: String,
    /// When the keep lapses on its own; absent means until retire or the process exits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    /// The process's start time: the keep dies with the process it named.
    pub started: DateTime<Utc>,
    /// The start's boot identity (boot id and ticks): a wall-clock step cannot move it.
    /// `agent-fleet keep` sets it from the same process-table read as `started` (Linux).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<crate::proof::BootStart>,
    /// Where the process ran when declared. Descendant cover walks parentage instead:
    /// a descendant of the kept process is covered whatever its cwd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// The host's scan ends a keep because the process attempt it names is gone or a zombie;
/// another start on the pid is no end (a stepped clock moves a Linux start). Only the keep's own host writes it; a start that does not name the
/// standing keep's attempt folds nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessUnkept {
    pub host: String,
    pub pid: u32,
    /// The process start time of the attempt whose keep ends.
    pub started: DateTime<Utc>,
}

/// A job `agent` started on `host` with `agent-fleet run --detach`: `pid` is the leader,
/// which `run` made its own process group, so `pid` is also the group id. While the
/// leader lives the group is `agent`'s however it reparents — never an orphan, the watch
/// covers it like the agent's own, and `agent`'s retire stops it by process group.
/// `started` pins the leader against pid reuse; `started` absent clears the record — the
/// host's scan found the leader gone — and only that host may clear it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessDetached {
    pub host: String,
    /// The leader's pid — also its process-group id.
    pub pid: u32,
    /// The agent the job belongs to; its retire stops the group.
    pub agent: String,
    /// The command line it started, for `ps` to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub cmd: Option<ShortCmd>,
    /// The leader's start time; absent clears the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
    /// The session the job started in (Linux `/proc/<pid>/stat`, macOS `getsid`): its processes stay its
    /// agent's once the leader exits or they leave the group, even when their environment is
    /// unreadable (#470).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<u32>,
    /// Written by the host alone, with `started`: its scan found the leader alive at that start
    /// and, where its environment reads, carrying the job mark of `agent` (#483). Until
    /// then the record gives its agent neither the group nor the session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirmed: bool,
}

/// A worktree an agent made on `host` — often not its own host, over ssh — claimed as its own
/// (#884). Only the agent it names writes it, and it names, never proves: retire lists the
/// claimed trees in its answer and removes nothing on a claim. `agent-fleet claim-tree` writes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TreeClaim {
    pub agent: String,
    /// The host the tree is on.
    pub host: String,
    /// The tree's absolute path on `host`.
    pub tree: String,
}

/// An agent somebody started by hand joins the fleet (#1382): what a spawn would have recorded.
/// Folds as an answered spawn of its own, so its READY starts a reader and every check sees its
/// work. Its lead, itself, the root coordinator or its host writes it, for an agent that is up
/// and that no spawn record describes. The fleet never retires or hands it off on its own, and
/// never removes its worktree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentAdopted {
    pub agent: String,
    /// The repository it works on, `<owner>/<repo>`.
    pub repo: String,
    /// The profile of that repository's fleet.toml it counts as: it names the reader.
    pub profile: String,
    /// The linked worktree it works in, absolute. Absent when it works in the main checkout or
    /// in none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// That worktree's branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Whom it reports to. Absent when its role names a lead already.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
}

/// The process tree an agent's `agent-fleet kill` signalled on `host` (#143): the named pids
/// and every descendant the process table showed just before the signal. A leftover of that
/// tree that reparented to init is still the actor's own. `agent-fleet kill` writes it after it signals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessKilled {
    pub host: String,
    pub pids: Vec<KilledPid>,
}

/// The most pids one `proc.killed` carries.
pub const MAX_KILLED_PIDS: usize = 256;

/// One process of a killed tree: `started` pins it against pid reuse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KilledPid {
    pub pid: u32,
    pub started: DateTime<Utc>,
}

/// A process group on the writer's host that stayed at or over 50% CPU for three scans and at
/// least 15 minutes while no agent pane or held lock owned it. `cpu_pct` and `stopped` both
/// absent clears the report; `stopped` records what the host's kill path did to a group every
/// member of which was a proved orphan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessHog {
    pub host: String,
    /// The process-group id.
    pub pgid: u32,
    /// Live members when the sample was taken.
    pub procs: u32,
    /// The first members, at most `hog::MAX_PIDS`; shorter than `procs` when truncated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pids: Vec<u32>,
    /// Summed CPU in percent of one core; absent with `stopped` absent clears the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<u32>,
    /// Root-first parent chain of the hottest member, `name(pid)` entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<String>,
    /// The oldest member start: group identity against pgid reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
    /// When the first hot sample in this run was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    /// How the stop ended, as the stop path reports it (for example `stopped 100 TERM, 101 TERM`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<DateTime<Utc>>,
    /// Every member runs as another uid or from an OS path: `doctor` gives it one info line, not
    /// a hog finding (#263).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub foreign: bool,
}

/// Why an agent on the writer's host is stopped, read off its screen. Sent when the cause
/// appears or changes; `cause` absent clears the record once the agent works again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentStuck {
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<StuckCause>,
    /// What the screen showed, or what was done about it.
    pub detail: String,
    /// When the condition lifts: a quota window's reset, a rate-limit's retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    /// The session (`agent.up` id) the record is about; the fold refuses another one's (#477).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// A structured signal from the agent's own program — a harness hook (`agent-fleet hook
/// signal` / the statusline wrapper) writes it, or the host does for a program whose log is
/// the structured stream (agy). `prompt` and `turn_end` open a new episode:
/// the fold drops the agent's stored signal on them. `detail` carries the program's own
/// text (an error message, a question) when there is one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSignal {
    pub agent: String,
    /// The agent program, e.g. `claude`; a plain string, so a new program needs no schema change.
    pub program: String,
    /// What the program said: `rate_limit`, `error`, `account`, `permission`, `idle`,
    /// `question`, `asked` (the tool a permission is asked for), `sandbox` (why it has none; no `detail`: it has one), `unguarded` (it asks nothing and has no guard), `quota`, `resumed`, `compacting`, `compacted`, `context_reset`, `context_full`, `prompt`,
    /// `turn_end`.
    pub signal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `agent-fleet spawn` (or `handoff`) asks the host agent on `host` to create a worktree (or a
/// workspace in an existing one), start the agent and give it the brief. The requester and the
/// host may be on different machines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnRequested {
    /// The agent's name in its session.
    pub name: String,
    /// The full id it will have: `agent:<host>/<session>/<name>`.
    pub agent: String,
    pub host: String,
    /// The herdr session it runs in.
    pub session: String,
    /// `owner/repo`; the host maps it to a checkout (`agent-fleet repo add`, `host --repo`).
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<u64>,
    pub branch: String,
    /// The routing profile that was picked. The host resolves its `kind`, `args`, `unset_env`,
    /// `env` and the `ready` script from its checkout's `.agent-fleet/fleet.toml`, else the machine's
    /// — a request never carries executable configuration.
    pub profile: String,
    /// The rendered brief.
    pub brief: String,
    /// The `agent.role` level declared once the agent is up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<Level>,
    /// Whom the agent reports to; absent means the requester.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// An existing checkout: open a workspace there instead of creating a worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Run in the host's own checkout of `repo`: no worktree, no branch, and retire only closes
    /// the pane. Mutually exclusive with `worktree`, except that a handoff carrying an in-place
    /// checkout forward sets both: `worktree` pins the checkout the replaced agent used.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_place: bool,
    /// The spawn request id of the agent incarnation to close once the new one has taken its
    /// brief (a handoff). Events written before #640 name the agent id instead; the fold reads
    /// both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// Which initiator asked for the handoff, when `replaces` is set. Absent on events written
    /// before #640.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<crate::handoff::Why>,
    /// `Some(true)`: once it runs, the new agent takes the name of the one it `replaces`
    /// (#1356); until then it works under `agent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takes_name: Option<bool>,
    /// How long the task is expected to stay open; fixed here so a later config or profile
    /// change does not rewrite history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<Expect>,
    /// MCP servers the agent keeps besides its profile's `mcp`, by exact name (#1271); the host
    /// looks them up.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<String>,
    /// What the work needs besides, which the host checks before it makes anything (#3377). Read
    /// now, written by nothing yet: a host that reads it and cannot check it refuses the spawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<Needs>,
    /// Every step of the routing decision, for the views.
    pub why: String,
    /// The kind of work the requester named; the profile is chosen by it (#2823). Read now,
    /// written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// How hard the requester judged the work to be (#2823); how long it may stay open is
    /// `expect`. Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<String>,
    /// The role the agent was started in, where its level does not say it: a reader, an
    /// analysis (#2823). Read now, written once every host reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// What a spawn's work needs besides its MCP servers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Needs {
    /// Browser tools.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub browser: bool,
    /// Folders on the agent's host that it may read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
}

/// Where a requested agent starts, see [`SpawnRequested::place`].
pub enum StartPlace<'a> {
    /// In this existing tree.
    Tree(&'a str),
    /// In the host's own checkout of the repository.
    Checkout,
    /// In a worktree the host makes for it.
    New,
}

impl SpawnRequested {
    /// Asked by the host that starts it and by `handoff --dry-run`, so both say the same (#3075).
    pub fn place(&self) -> StartPlace<'_> {
        match &self.worktree {
            Some(tree) => StartPlace::Tree(tree),
            None if self.in_place => StartPlace::Checkout,
            None => StartPlace::New,
        }
    }
}

/// Where an expected task duration came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ExpectSource {
    /// `agent-fleet spawn --expect`.
    Flag,
    /// The routing profile's p90 minutes-to-done over the last 14 days at spawn time.
    ProfileP90,
    /// `[slow] default_expect`: no flag and no profile history.
    Default,
}

/// How long a task is expected to stay open, fixed when it is spawned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    pub seconds: u64,
    pub source: ExpectSource,
}

/// The `spawn.requested` named by `re`, answered by the host that ran it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnResult {
    pub agent: String,
    pub ok: bool,
    /// The pane the agent runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    /// The worktree or checkout the agent works in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The branch the spawn used, when not the requested one: the request's was taken
    /// (`<branch>-2`, #1219). `None` otherwise, and on a failed answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The model the host started the agent with, as the start named it; of its profile, this
    /// alone is told. Read now, written once the hub and every host read it (#3258).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// The host began the `spawn.requested` named by `re` and will run it. Written before the host
/// touches a worktree, pane or agent, so a restarted host can tell a spawn its old run began
/// from one nobody started (#503). `run` names the host process that began it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnStarted {
    pub agent: String,
    pub run: String,
}

/// A spawn refused because its host is over its load, disk, memory or swap limit, kept for the
/// host it was asked on to start once the limits allow (`queued::serve`). The actor is the
/// requester: the start is written as it, and its lead hears of one that cannot start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnQueued {
    /// `owner/repo#N`, or `owner/repo` for work with no issue.
    pub target: String,
    /// The `agent-fleet spawn` arguments that start it, the target first.
    pub args: Vec<String>,
    /// The host that retries it: the one `spawn` ran on.
    pub host: String,
    /// The directory `spawn` ran in, where the retry runs too.
    pub dir: String,
    /// Why it was refused.
    pub reason: String,
}

/// How a queued spawn left the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Unqueued {
    /// `spawn.requested` was written.
    Started,
    /// The requester took it out (`agent-fleet unqueue`).
    Dropped,
    /// It could not start within `queued::MAX_WAIT`; its lead was told.
    Expired,
    /// The retry failed for a reason other than the limits; its lead was told.
    Failed,
}

/// The `spawn.queued` named by `re` leaves the queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnUnqueued {
    pub outcome: Unqueued,
    /// What the retry printed, or why it was dropped.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// The entry's host begins attempt `attempt` of the retry on the `spawn.queued` named by `re`:
/// written before the retry's child runs, so a host that stops mid-attempt can tell it from a
/// retry nobody ran. Only the entry's host may write one, and only a newer attempt than the
/// entry's moves it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnRetry {
    /// The 1-based attempt the host is starting.
    pub attempt: u32,
}

/// `agent-fleet retire` run on a host that is not the agent's asks the agent's host to run the
/// retire itself: the pane, the locks and the repository's hook are all that host's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetireRequested {
    /// The agent's full id: `agent:<host>/<session>/<name>`.
    pub agent: String,
    /// The host that runs it: the agent's.
    pub host: String,
    /// `delete`, `keep` or `stash`: what to do with real uncommitted changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decide: Option<String>,
    /// The rule that asked, when a rule and not a person did: `idle.auto_retire` or
    /// `review.recorded`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// `--replace-lead <reason>`: why a standing lead may be retired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_lead: Option<String>,
}

/// How a retire ended. Only `retired`, `stashed` and `gone` mean the agent is retired: they
/// alone release its tasks, drop its process keeps and ask other hosts for its trees (#507).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetireOutcome {
    Retired,
    /// Retired after the uncommitted changes were saved as a patch.
    Stashed,
    /// `--decide keep`: nothing removed, the agent stays.
    Kept,
    /// The tree was already gone.
    Gone,
    Refused,
    /// No host ran it within the request's age limit.
    Expired,
}

impl RetireOutcome {
    pub fn removed(self) -> bool {
        matches!(self, Self::Retired | Self::Stashed | Self::Gone)
    }

    /// Whether the asker got what it asked for.
    pub fn ok(self) -> bool {
        !matches!(self, Self::Refused | Self::Expired)
    }
}

impl RetireResult {
    pub fn new(agent: String, outcome: RetireOutcome, text: String) -> Self {
        Self {
            agent,
            ok: outcome.ok(),
            outcome: Some(outcome),
            text,
        }
    }

    pub fn outcome(&self) -> RetireOutcome {
        self.outcome.unwrap_or(if self.ok {
            RetireOutcome::Retired
        } else {
            RetireOutcome::Refused
        })
    }
}

/// The `retire.requested` named by `re`, answered by the host that ran it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetireResult {
    pub agent: String,
    /// False when nothing was retired: refused over uncommitted changes, or an error.
    pub ok: bool,
    /// What became of it. Absent from an older host: `ok` then reads as retired or refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<RetireOutcome>,
    /// What `agent-fleet retire` prints on that host.
    pub text: String,
}

/// A give-up of a tree nobody owns (#1830), asked of the host the tree is on. That host checks
/// the event's actor against its own record, as for `retire --worktree --give-up` run there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GiveupRequested {
    pub host: String,
    /// The tree, as that host spells it.
    pub path: String,
}

/// The `giveup.requested` named by `re`, answered by the host it names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GiveupResult {
    /// Whether the tree is gone.
    pub ok: bool,
    /// What `retire` prints on that host.
    pub text: String,
}

/// `agent-fleet restart` asks the agent's host to end its program and resume the same session
/// in the same pane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestartRequested {
    /// The agent's full id: `agent:<host>/<session>/<name>`.
    pub agent: String,
    /// The host that runs it: the agent's.
    pub host: String,
    /// MCP servers the agent gets besides the ones it runs with, by exact name (#1271).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<String>,
    /// The permission level to restart it from and to (#2894). Read by every build before any
    /// writer writes it: a host that reads it and cannot do it refuses the restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widen: Option<Widen>,
    /// What else changes in what the agent may use (#3377). Read now, written by nothing yet: a
    /// host that reads it and cannot do it refuses the restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more: Option<More>,
}

/// What a restart changes besides the MCP servers it adds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct More {
    /// Folders on the agent's host that it may read from now on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
    /// MCP servers that were given and are taken back, by exact name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drop_servers: Vec<String>,
    /// Folders that were given and are taken back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drop_folders: Vec<String>,
}

/// Two permission levels of one program, each as `Asking::level` words it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Widen {
    pub from: String,
    pub to: String,
}

/// How a restart ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RestartOutcome {
    Restarted,
    /// The agent was left as it was.
    Refused,
    /// The agent did not come back; `text` says how to recover it.
    Failed,
}

/// The `restart.requested` named by `re`, answered by the host it names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestartResult {
    pub agent: String,
    pub outcome: RestartOutcome,
    pub text: String,
}

/// A retire asks each other up host to take the trees the retired agent left there (its gates
/// run on another host over ssh): linked worktrees of any clone of `repo` that host knows, whose
/// directory name is the agent's (`cache::tree_owner`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TreesRequested {
    /// The retired agent's full id.
    pub agent: String,
    /// The host that takes them.
    pub host: String,
    /// `owner/repo`: the agent's repository.
    pub repo: String,
}

/// The `trees.requested` named by `re`, answered by the host it names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TreesResult {
    pub agent: String,
    /// False when the host could not look: no clone of the repository, or an error.
    pub ok: bool,
    /// What was taken and what stayed, with why (pids for a tree in use).
    pub text: String,
}

/// `agent-fleet merge` for a repository whose fleet.toml `[merge] host` names another host asks
/// that host to run the whole merge: the verdict, pin and head checks, its gate, `gh pr merge`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeRequested {
    /// `owner/repo`.
    pub repo: String,
    pub pr: u64,
    /// The approved head sha, or a prefix of it (7 to 40 hex digits).
    pub sha: String,
    /// The host that runs it.
    pub host: String,
    /// `--allow-pin-rewind`: the reason a submodule pin may move backwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_pin_rewind: Option<String>,
    /// `--skip-review`: why a due independent review may be missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_review: Option<String>,
}

/// The gate of the merge asked by `re` started on the host it names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeStarted {}

/// Why the merge asked by `re` has not started. The host that is to run it says so when the
/// reason appears or changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeWaiting {
    pub why: MergeWait,
}

/// A reader that does not know a `kind` cannot read a state that holds it: a later reason is
/// `other` until every reader has its own kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MergeWait {
    /// A due self-update of the host, to `target`, goes first.
    SelfUpdate {
        target: String,
    },
    /// The gate of another PR runs.
    Gate {
        pr: u64,
        /// This merge's place in the line for the gate, 1 the next (#2979). Read by every
        /// reader; no host writes it yet.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<u32>,
        /// When this merge was asked for, which its place goes by. As `place`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<DateTime<Utc>>,
    },
    Other {
        text: String,
    },
}

impl MergeWait {
    /// The gate of `pr` runs, with no word of the line behind it.
    pub(crate) fn gate(pr: u64) -> Self {
        Self::Gate {
            pr,
            place: None,
            since: None,
        }
    }
}

impl MergeWait {
    /// The wait as a host writes it (#2979). A place in the line goes as `other`, in the words
    /// of [`std::fmt::Display`], which every reader has. The typed `place` and `since` wait for
    /// every hub and host to read them (#2980 reads them); then this returns `self` unchanged.
    pub(crate) fn written(self) -> Self {
        match self {
            Self::Gate { place: Some(_), .. } => Self::Other {
                text: self.to_string(),
            },
            why => why,
        }
    }
}

/// "2nd", "3rd", "4th" ... "11th" ... "21st".
fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

impl std::fmt::Display for MergeWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SelfUpdate { target } => write!(
                f,
                "a self-update of its host to {} goes first",
                target.chars().take(12).collect::<String>()
            ),
            Self::Gate {
                pr,
                place: Some(place),
                since,
            } => {
                write!(f, "the merge gate of #{pr} runs first; ")?;
                match place {
                    1 => f.write_str("next in line")?,
                    n => write!(f, "{} in line", ordinal(*n))?,
                }
                since.map_or(Ok(()), |t| write!(f, " (since {})", t.format("%H:%MZ")))
            }
            Self::Gate { pr, .. } => write!(f, "the merge gate of #{pr} runs first"),
            Self::Other { text } => f.write_str(text),
        }
    }
}

/// The `merge.requested` named by `re`, answered by the host that ran it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeResult {
    /// False when nothing was merged: a refusal, a failed gate, an expired request, or an error.
    pub ok: bool,
    /// What `agent-fleet merge` prints on that host: its last 4 KiB.
    pub text: String,
}

/// A PR of a batch merge and the approved head it is merged at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BatchMember {
    pub pr: u64,
    pub sha: String,
}

/// One step of a batch merge (#2006). `started` opens it and its event id is the batch's; every
/// later step has `re` = that id. Which step may follow which: `batch::Batch::apply`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub enum BatchStep {
    /// `members` in merge order.
    Started {
        /// `owner/repo`.
        repo: String,
        members: Vec<BatchMember>,
    },
    LeftOut {
        pr: u64,
        why: String,
    },
    /// Check number `round` of the stack `prs`, the front of the queued ones, whose tree is
    /// `tree`.
    Checking {
        round: u32,
        prs: Vec<u64>,
        tree: String,
    },
    Checked {
        round: u32,
        ok: bool,
    },
    Merged {
        pr: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    /// The PR that breaks the check, with the failing step's output.
    Broke {
        pr: u64,
        report: String,
        /// Set when the gate refused the PR's body alone (#3225): [`crate::batch::body_hash`]
        /// of the body it judged. Absent: the code, or nobody knows. Read by every reader;
        /// no host writes it yet.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    Stopped {
        why: String,
    },
    Done {},
}

/// A PR's merge lifecycle ended — `agent-fleet merge` merged it or found it no longer open.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeDone {
    /// `owner/repo`.
    pub repo: String,
    pub pr: u64,
    /// The approved head that was merged.
    pub sha: String,
    /// The merge commit on the base branch, or the head where none is named; absent for a PR
    /// closed without a merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// `--skip-review`: why a due independent review was missing, when it was overridden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_review: Option<String>,
}

/// What a `review.verdict` says of the sha it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Ready,
    Changes,
}

/// A verdict on a PR at a sha, written by `agent-fleet verdict` (which also posts the
/// `VERDICT:` comment, the human-readable trail). `merge` reads this event's fold, not the
/// comment's text: every fleet agent posts under one GitHub account, so a comment's author
/// cannot say whose verdict it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewVerdict {
    /// `owner/repo`.
    pub repo: String,
    pub pr: u64,
    /// The head sha the verdict names (7 to 40 hex digits).
    pub sha: String,
    pub verdict: Verdict,
    /// Whether `sha` was the PR's live head on GitHub when the hub took the verdict (#627);
    /// absent when the hub could not look. The hub's own word: a client's value is overwritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_head: Option<bool>,
}

/// The independent reviewer's report on a PR at a sha. The PR comment is the human-readable
/// trail; this event is the durable evidence the merge gate reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewPosted {
    /// `owner/repo`.
    pub repo: String,
    pub pr: u64,
    /// The reviewed head sha (7 to 40 hex digits).
    pub sha: String,
    /// The findings count the review comment's last line carries.
    pub findings: u64,
}

/// A lead or the root names the reviewer of a PR (#1265). It holds for every later head of
/// that PR until it ends; a later naming replaces it. The fold keeps it only from a lead or the
/// root, and never names the PR's implementer, a predecessor of it, its READY writer or the
/// namer itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewerNamed {
    /// `owner/repo`.
    pub repo: String,
    pub pr: u64,
    /// The full agent id of the reviewer.
    pub reviewer: String,
}

/// A host hands a PR's new sha to the reviewer that already reviewed it (#454): the reviewer is
/// still up, so it reviews the delta instead of a cold spawn. The lifecycle moves a `Due`
/// review at `sha` to `Running` naming `reviewer`; the earlier ok spawn `spawn` is its proof.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewHandoff {
    /// `owner/repo`.
    pub repo: String,
    pub pr: u64,
    /// The new head sha (7 to 40 hex digits) the reviewer now reviews.
    pub sha: String,
    /// The standing reviewer's agent id.
    pub reviewer: String,
    /// The earlier spawn that made `reviewer` for this PR, and its task.
    pub spawn: String,
    pub task: String,
}

/// `agent-fleet self-update` asks every host to pull its clone's `main`, then rebuild and
/// restart when the pulled commits change the binary; a host's own timer asks only itself, with
/// `host`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateRequested {
    /// Only this host runs it. Absent: every host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The `origin/main` commit the requester saw. A host's timer writes it for its own ask;
    /// `agent-fleet self-update` and older releases write none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// `agent-fleet sweep` asks a host (or every host) to run its disk sweep now (#226): the same
/// proofs as its own, with no pressure threshold. Only a host acts on it, for itself.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SweepRequested {
    /// Only this host runs it. Absent: every host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// One host's answer to the `sweep.requested` named by `re`: its sweep's report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SweepResult {
    pub host: String,
    /// What it freed on each filesystem, what it removed and what it kept, and why.
    pub report: String,
}

/// One item a host's disk sweep kept instead of removing: a clone or a tree, with why. One
/// event per kept item, so "what did the sweep keep, and was it only regenerable data" is a
/// query on the log. Only the host it names writes it; nothing writes it yet (readers first).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SweepKept {
    pub host: String,
    /// The kept clone or tree.
    pub path: String,
    /// A short code for why it was kept (`agent_up`, `down_too_short`, `cache_timeout`, ...).
    pub reason: String,
    /// Its size in bytes, when measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// Of `bytes`, what is ignored or regenerable (build output, caches), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regenerable: Option<u64>,
}

/// What one cleanup freed, by kind of data: the detail of the `retire.result` or sweep notice
/// (`msg.sent`) that `re` names, which alone says how much was freed. A sweep that freed in more
/// than one repository writes one per repository. Only the host it names writes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskFreed {
    pub host: String,
    /// The repository the bytes came from; absent when they belong to none or it is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub bytes: FreedKinds,
}

fn none_freed(n: &u64) -> bool {
    *n == 0
}

/// Bytes freed of each kind; a kind left out freed none.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct FreedKinds {
    /// A removed worktree's own files: what is none of the kinds below.
    #[serde(skip_serializing_if = "none_freed")]
    pub worktree_files: u64,
    #[serde(skip_serializing_if = "none_freed")]
    pub build_output: u64,
    #[serde(skip_serializing_if = "none_freed")]
    pub packages: u64,
    #[serde(skip_serializing_if = "none_freed")]
    pub caches: u64,
    #[serde(skip_serializing_if = "none_freed")]
    pub temporary: u64,
    #[serde(skip_serializing_if = "none_freed")]
    pub transcripts: u64,
}

/// The tokens a host counted for one agent, on one task or on none, over the answers of one day:
/// the total so far, never what is new, so a report sent again adds nothing. The task is the
/// envelope's `task`. Only the host it names writes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TokensUsed {
    pub host: String,
    /// The agent whose answers these are.
    pub agent: String,
    /// The day of the answers, UTC.
    pub day: chrono::NaiveDate,
    #[serde(default)]
    pub models: Vec<ModelTokens>,
    /// Why the counts are partial; empty when they are whole.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<TokenGap>,
}

/// One model's share of a `tokens.used`, at one effort. An absent count is unknown: the program
/// does not tell it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelTokens {
    pub model: String,
    /// The reasoning effort the answers ran at; absent when the program does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Input read for the first time: neither written to the cache nor read from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    /// What a price needs beyond the four counts. Absent: whoever counted these did not say, so
    /// their price is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing: Option<TokenBilling>,
}

/// How a provider bills the counts beside it. The counts less the parts in `off_list` are at
/// list price; `cache_write_long` and `above` speak of those alone, so nothing is taken off
/// twice.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TokenBilling {
    /// The part of the list-price `cache_write` kept for the longer of the provider's two
    /// lifetimes; absent when the program does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_long: Option<u64>,
    /// For each prompt size the provider prices apart, the part of the list-price counts from
    /// requests above it. A size with zero counts says that no request was above it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub above: Vec<TokensAbove>,
    /// The part of the counts not at list price, one per reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off_list: Vec<TokensOffList>,
}

/// The counts of the requests whose prompt (all input, cached or not) was above `prompt_over`
/// tokens: part of the counts beside it, not more.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TokensAbove {
    pub prompt_over: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_long: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

/// The counts of the answers not at list price for one reason: part of the counts beside it,
/// not more. An answer with two reasons is in one part only, the first of `batch`, `fast`,
/// `region`. A reader prices none of them, whether it knows the word or not.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TokensOffList {
    pub why: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

/// Why a token count is partial.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TokenGap {
    /// Some of the work is in no file the host counts.
    Program,
    /// Some session file could not be read, or was gone.
    Unread,
}

/// One host's answer to the `update.requested` named by `re`.
///
/// Written as `{host, outcome}` since every hub and host reads it; a legacy
/// `{host, ok, commit?, error?}` answer is still read (two-phase wire change). A legacy answer
/// with no commit or no error still folds.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateResult {
    pub host: String,
    /// What its update did.
    pub outcome: UpdateOutcome,
}

impl UpdateResult {
    /// `false` only for `Failed`: the other outcomes name what the host runs.
    #[allow(dead_code)]
    pub fn ok(&self) -> bool {
        !matches!(self.outcome, UpdateOutcome::Failed { .. })
    }

    /// The commit the host runs — `running` when a skipped pull or a failure leaves it on the
    /// build it had; `None` only when the binary cannot say it.
    pub fn commit(&self) -> Option<&str> {
        match &self.outcome {
            UpdateOutcome::Current { commit } => Some(commit),
            UpdateOutcome::Skipped { running, .. } => Some(running),
            UpdateOutcome::Replaced { commit } => Some(commit.as_str()).filter(|c| !c.is_empty()),
            UpdateOutcome::Failed { running, .. } => running.as_deref(),
        }
    }

    /// What stopped it, for `Failed`.
    #[allow(dead_code)]
    pub fn error(&self) -> Option<&str> {
        match &self.outcome {
            UpdateOutcome::Failed { error, .. } => Some(error.as_str()).filter(|e| !e.is_empty()),
            _ => None,
        }
    }
}

/// What a host's update did, as the `update.result` `outcome`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum UpdateOutcome {
    /// The binary already runs `commit`: the pull found it at head, or the request's `target`
    /// is the commit it runs (answered however old the request is).
    Current { commit: String },
    /// `target` changed nothing the binary is built from; it still runs `running`.
    Skipped { running: String, target: String },
    /// Built and installed; the host restarts onto `commit`. Always written, because a deployed
    /// reader refuses the shape without it; empty only when a legacy `ok` answer named none.
    Replaced {
        #[serde(default)]
        #[schemars(required)]
        commit: String,
    },
    /// It did not get there: `running` is the commit it still runs (absent when the binary
    /// cannot say it) and `error` what stopped it. `error` is always written, because a deployed
    /// reader refuses the shape without it; empty only when a legacy answer named none.
    Failed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        running: Option<String>,
        #[serde(default)]
        #[schemars(required)]
        error: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateResultNext {
    host: String,
    outcome: UpdateOutcome,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateResultNow {
    host: String,
    ok: bool,
    #[serde(default)]
    commit: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum UpdateResultWire {
    Now(UpdateResultNow),
    Next(UpdateResultNext),
}

impl<'de> Deserialize<'de> for UpdateResult {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match UpdateResultWire::deserialize(d)? {
            // A legacy `ok` answer cannot say current or replaced: read it as `replaced`, the
            // `Updated` its readers have always made of it.
            UpdateResultWire::Now(r) => Self {
                host: r.host,
                outcome: if r.ok {
                    UpdateOutcome::Replaced {
                        commit: r.commit.unwrap_or_default(),
                    }
                } else {
                    UpdateOutcome::Failed {
                        running: r.commit,
                        error: r.error.unwrap_or_default(),
                    }
                },
            },
            UpdateResultWire::Next(r) => Self {
                host: r.host,
                outcome: r.outcome,
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    pub to: String,
    /// The exact next step.
    pub next: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<String>,
    /// Persistent paths or links.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub learned: Option<String>,
}

impl Known {
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::GoalWorkflow(_) => "goal.workflow",
            Self::GoalRoundAsked(_) => "goal.round_asked",
            Self::GoalRoundAnswered(_) => "goal.round_answered",
            Self::GoalSummedUp(_) => "goal.summed_up",
            Self::GoalUnderstood(_) => "goal.understood",
            Self::GoalStage(_) => "goal.stage",
            Self::GoalPaused(_) => "goal.paused",
            Self::GoalResumed(_) => "goal.resumed",
            Self::GoalNoQuestions(_) => "goal.no_questions",
            Self::GoalCreated(_) => "goal.created",
            Self::ProjectLead(_) => "lead.project",
            Self::GoalChecked(_) => "goal.checked",
            Self::ProjectOrdered(_) => "project.ordered",
            Self::GoalLinked(_) => "goal.linked",
            Self::TaskLinked(_) => "task.linked",
            Self::ProposalMade(_) => "proposal.made",
            Self::ProposalAccepted(_) => "proposal.accepted",
            Self::ProposalDeclined(_) => "proposal.declined",
            Self::ProposalEnded(_) => "proposal.ended",
            Self::GoalChanged(_) => "goal.changed",
            Self::GoalChangeProposed(_) => "goal.change_proposed",
            Self::GoalChangeAccepted(_) => "goal.change_accepted",
            Self::GoalChangeRefused(_) => "goal.change_refused",
            Self::GoalAccepted(_) => "goal.accepted",
            Self::GoalGiven(_) => "goal.given",
            Self::GoalConfirmed(_) => "goal.confirmed",
            Self::GoalMoved(_) => "goal.moved",
            Self::GoalSaid(_) => "goal.said",
            Self::GoalWaitAdded(_) => "goal.wait_added",
            Self::GoalWaitEnded(_) => "goal.wait_ended",
            Self::GoalCloseProposed(_) => "goal.close_proposed",
            Self::GoalReturned(_) => "goal.returned",
            Self::GoalClosed(_) => "goal.closed",
            Self::GoalReopened(_) => "goal.reopened",
            Self::GoalOrdered(_) => "goal.ordered",
            Self::TaskOrdered(_) => "task.ordered",
            Self::TaskGoalSet(_) => "task.goal",
            Self::TaskRecord(_) => "task.record",
            Self::TaskLooked(_) => "task.looked",
            Self::TaskDue(_) => "task.due",
            Self::JournalNoted(_) => "journal.noted",
            Self::AnswerMarked(_) => "answer.marked",
            Self::DecisionNoted(_) => "decision.noted",
            Self::DecisionStruck(_) => "decision.struck",
            Self::RedDismissed(_) => "red.dismissed",
            Self::SaidKept(_) => "said.kept",
            Self::DecisionRestored(_) => "decision.restored",
            Self::DecisionClaimed(_) => "decision.claimed",
            Self::AgentUp(_) => "agent.up",
            Self::AgentState(_) => "agent.state",
            Self::AgentSeen(_) => "agent.seen",
            Self::AgentDown(_) => "agent.down",
            Self::AgentCleared(_) => "agent.cleared",
            Self::AgentTools(_) => "agent.tools",
            Self::HostHealth(_) => "host.health",
            Self::AgentUsage(_) => "agent.usage",
            Self::AgentRole(_) => "agent.role",
            Self::AgentRenamed(_) => "agent.renamed",
            Self::AgentQuota(_) => "agent.quota",
            Self::WorktreeState(_) => "worktree.state",
            Self::WorktreeGone(_) => "worktree.gone",
            Self::WorktreeRetiring(_) => "worktree.retiring",
            Self::WorktreeRetireEnded(_) => "worktree.retire_ended",
            Self::WorktreeProcs(_) => "worktree.procs",
            Self::ResourceTaken(_) => "resource.taken",
            Self::ResourceWaiting(_) => "resource.waiting",
            Self::ResourceReleased(_) => "resource.released",
            Self::ResourceLimit(_) => "resource.limit",
            Self::KillRefused(_) => "kill.refused",
            Self::PaneRefused(_) => "pane.refused",
            Self::TaskAssessed(_) => "task.assessed",
            Self::WatchReported(_) => "watch.reported",
            Self::LeadDeclared(_) => "lead.declared",
            Self::LeadStopped(_) => "lead.stopped",
            Self::TaskCreated(_) => "task.created",
            Self::TaskRenamed(_) => "task.renamed",
            Self::TaskAssigned(_) => "task.assigned",
            Self::TaskUnassigned(_) => "task.unassigned",
            Self::TaskState(_) => "task.state",
            Self::DepAdded(_) => "task.dep.added",
            Self::DepRemoved(_) => "task.dep.removed",
            Self::BlockerRaised(_) => "blocker.raised",
            Self::BlockerResolved(_) => "blocker.resolved",
            Self::AskRaised(_) => "ask.raised",
            Self::AskAnswered(_) => "ask.answered",
            Self::AskWithdrawn(_) => "ask.withdrawn",
            Self::AnswerHeld(_) => "answer.held",
            Self::AnswerUndone(_) => "answer.undone",
            Self::MsgSent(_) => "msg.sent",
            Self::MsgDelivered(_) => "msg.delivered",
            Self::MsgRead(_) => "msg.read",
            Self::Handoff(_) => "handoff",
            Self::SpawnRequested(_) => "spawn.requested",
            Self::SpawnStarted(_) => "spawn.started",
            Self::SpawnResult(_) => "spawn.result",
            Self::SpawnQueued(_) => "spawn.queued",
            Self::SpawnUnqueued(_) => "spawn.unqueued",
            Self::SpawnRetry(_) => "spawn.retry",
            Self::RetireRequested(_) => "retire.requested",
            Self::RetireResult(_) => "retire.result",
            Self::RestartRequested(_) => "restart.requested",
            Self::RestartResult(_) => "restart.result",
            Self::GiveupRequested(_) => "giveup.requested",
            Self::GiveupResult(_) => "giveup.result",
            Self::TreesRequested(_) => "trees.requested",
            Self::TreesResult(_) => "trees.result",
            Self::MergeRequested(_) => "merge.requested",
            Self::MergeWaiting(_) => "merge.waiting",
            Self::MergeStarted(_) => "merge.started",
            Self::MergeResult(_) => "merge.result",
            Self::MergeDone(_) => "merge.done",
            Self::MergeBatch(_) => "merge.batch",
            Self::ReviewVerdict(_) => "review.verdict",
            Self::ReviewPosted(_) => "review.posted",
            Self::ReviewerNamed(_) => "review.named",
            Self::ReviewHandoff(_) => "review.handoff",
            Self::AgentUnmanaged(_) => "agent.unmanaged",
            Self::ProcessOrphaned(_) => "proc.orphaned",
            Self::ProcessService(_) => "proc.service",
            Self::ProcessKept(_) => "proc.kept",
            Self::ProcessUnkept(_) => "proc.unkept",
            Self::ProcessDetached(_) => "proc.detached",
            Self::TreeClaim(_) => "tree.claim",
            Self::AgentAdopted(_) => "agent.adopted",
            Self::ProcessKilled(_) => "proc.killed",
            Self::ProcessHog(_) => "proc.hog",
            Self::ProcessHung(_) => "proc.hung",
            Self::AgentStuck(_) => "agent.stuck",
            Self::AgentSignal(_) => "agent.signal",
            Self::UpdateRequested(_) => "update.requested",
            Self::UpdateResult(_) => "update.result",
            Self::SweepRequested(_) => "sweep.requested",
            Self::SweepResult(_) => "sweep.result",
            Self::SweepKept(_) => "sweep.kept",
            Self::DiskFreed(_) => "disk.freed",
            Self::TokensUsed(_) => "tokens.used",
            Self::RotateNudged(_) => "rotate.nudged",
            Self::RotateStarted(_) => "rotate.started",
            Self::RotateFailed(_) => "rotate.failed",
            Self::GateStarted(_) => "gate.started",
            Self::GateLane(_) => "gate.lane",
            Self::GateFinished(_) => "gate.finished",
            Self::JobStarted(_) => "job.started",
            Self::JobEnded(_) => "job.ended",
            Self::PrState(_) => "pr.state",
        }
    }

    /// Actor kinds allowed to write this type. `human` appears only where the board's answer
    /// channel writes it (`ask.answered`, the `msg.sent` that carries it, `answer.held` and
    /// `answer.undone`); `POST /events` refuses every human actor.
    pub fn writers(&self) -> &'static [ActorKind] {
        use ActorKind::*;
        match self {
            Self::AgentUp(_)
            | Self::AgentState(_)
            | Self::AgentSeen(_)
            | Self::AgentDown(_)
            | Self::AgentCleared(_)
            | Self::AgentTools(_)
            | Self::HostHealth(_)
            | Self::AgentUsage(_)
            | Self::WorktreeState(_)
            | Self::WorktreeGone(_)
            | Self::WorktreeRetiring(_)
            | Self::WorktreeRetireEnded(_)
            | Self::WorktreeProcs(_)
            | Self::ResourceTaken(_)
            | Self::ResourceWaiting(_)
            | Self::ResourceReleased(_)
            | Self::AgentQuota(_)
            | Self::AgentUnmanaged(_)
            | Self::ProcessOrphaned(_)
            | Self::ProcessService(_)
            | Self::ProcessUnkept(_)
            | Self::ProcessHog(_)
            | Self::ProcessHung(_)
            | Self::WatchReported(_)
            | Self::LeadDeclared(_)
            | Self::LeadStopped(_)
            | Self::AgentStuck(_) => &[Host],
            Self::MsgDelivered(_)
            | Self::SpawnStarted(_)
            | Self::SpawnResult(_)
            | Self::SpawnRetry(_)
            | Self::RetireResult(_)
            | Self::RestartResult(_)
            | Self::TreesResult(_)
            | Self::MergeWaiting(_)
            | Self::MergeStarted(_)
            | Self::MergeResult(_)
            | Self::ReviewHandoff(_)
            | Self::UpdateRequested(_)
            | Self::UpdateResult(_)
            | Self::SweepResult(_)
            | Self::GiveupResult(_)
            | Self::SweepKept(_)
            | Self::DiskFreed(_)
            | Self::TokensUsed(_)
            | Self::JobStarted(_)
            | Self::JobEnded(_) => &[Host],
            Self::SweepRequested(_) => &[Agent, Host, Human],
            Self::RestartRequested(_) | Self::GiveupRequested(_) => &[Agent, Host],
            Self::Handoff(_)
            | Self::MsgRead(_)
            | Self::ProcessKept(_)
            | Self::TreeClaim(_)
            | Self::ProcessKilled(_)
            | Self::ReviewVerdict(_)
            | Self::ReviewPosted(_)
            | Self::ReviewerNamed(_)
            | Self::RotateStarted(_) => &[Agent],
            Self::RotateNudged(_) => &[Host],
            Self::GateStarted(_) | Self::GateLane(_) | Self::GateFinished(_) => &[Agent],
            // The rotating session reports its own failures; its host may report the one
            // failure the session cannot — the detached finish process is already gone.
            Self::RotateFailed(_) => &[Agent, Host],
            // The coordinator's tick reads GitHub as the coordinator or its host.
            Self::PrState(_) => &[Agent, Host],
            // A host raises and withdraws the escalation of a stall only a person can clear (#567).
            Self::AgentSignal(_) | Self::AskRaised(_) | Self::AskWithdrawn(_) => &[Agent, Host],
            // An agent answers only a question for it: the hub and the fold check which (#1750).
            Self::AskAnswered(_) => &[Human, Agent],
            Self::AnswerHeld(_) | Self::AnswerUndone(_) => &[Human],
            Self::MsgSent(_) | Self::AgentRenamed(_) => &[Agent, Host, Human],
            Self::AgentAdopted(_) => &[Agent, Host],
            Self::TaskRenamed(_) => &[Agent],
            // A goal's stages (#3035).
            Self::GoalWorkflow(_) => &[Agent, Human, Hub],
            Self::GoalRoundAsked(_) | Self::GoalSummedUp(_) | Self::GoalStage(_) => &[Agent],
            Self::GoalRoundAnswered(_) | Self::GoalPaused(_) | Self::GoalResumed(_) => {
                &[Agent, Human]
            }
            Self::GoalUnderstood(_) | Self::GoalNoQuestions(_) => &[Human],
            // Goals (#2130). The fold says which agent and which person: these are the kinds.
            Self::GoalCreated(_)
            | Self::GoalChanged(_)
            | Self::GoalChangeRefused(_)
            | Self::GoalGiven(_)
            | Self::GoalMoved(_)
            | Self::GoalWaitAdded(_)
            | Self::GoalReturned(_)
            | Self::GoalClosed(_)
            | Self::TaskGoalSet(_)
            | Self::GoalOrdered(_)
            | Self::TaskOrdered(_)
            | Self::ProjectLead(_)
            | Self::ProjectOrdered(_)
            | Self::GoalLinked(_)
            | Self::TaskLinked(_)
            | Self::ProposalAccepted(_)
            | Self::ProposalDeclined(_) => &[Agent, Human],
            Self::GoalChangeProposed(_)
            | Self::GoalConfirmed(_)
            | Self::GoalSaid(_)
            | Self::GoalCloseProposed(_)
            | Self::TaskLooked(_)
            | Self::GoalChecked(_)
            | Self::ProposalMade(_)
            | Self::ProposalEnded(_) => &[Agent],
            Self::GoalAccepted(_) | Self::GoalReopened(_) => &[Human],
            // An agent: the coordinator on the person's quoted words, which the hub checks.
            Self::GoalChangeAccepted(_) => &[Agent, Human],
            Self::GoalWaitEnded(_) => &[Agent, Human, Hub],
            Self::TaskDue(_) | Self::JournalNoted(_) => &[Agent, Human],
            // What the forge says: only the host asks it.
            Self::TaskRecord(_) => &[Host],
            // A note is an agent's, striking it out the person's: no page shows one as pressed.
            Self::DecisionNoted(_) | Self::RedDismissed(_) | Self::SaidKept(_) => &[Agent],
            Self::DecisionStruck(_) | Self::DecisionRestored(_) | Self::DecisionClaimed(_) => {
                &[Human]
            }
            Self::AnswerMarked(_) => &[Agent, Human],
            Self::TaskAssessed(_) => &[Agent, Human],
            _ => &[Agent, Host],
        }
    }

    /// The goal the event's data names.
    pub(crate) fn goal(&self) -> Option<&str> {
        Some(match self {
            Self::GoalWorkflow(d) => &d.goal,
            Self::GoalRoundAsked(d) => &d.goal,
            Self::GoalRoundAnswered(d) => &d.goal,
            Self::GoalSummedUp(d) => &d.goal,
            Self::GoalUnderstood(d) => &d.goal,
            Self::GoalStage(d) => &d.goal,
            Self::GoalPaused(d) => &d.goal,
            Self::GoalResumed(d) => &d.goal,
            Self::GoalCreated(d) => &d.goal,
            Self::GoalChanged(d) => &d.goal,
            Self::GoalChangeProposed(d) => &d.goal,
            Self::GoalChangeAccepted(d) => &d.goal,
            Self::GoalChangeRefused(d) => &d.goal,
            Self::GoalAccepted(d) => &d.goal,
            Self::GoalGiven(d) => &d.goal,
            Self::GoalConfirmed(d) => &d.goal,
            Self::GoalMoved(d) => &d.goal,
            Self::GoalSaid(d) => &d.goal,
            Self::GoalWaitAdded(d) => &d.goal,
            Self::GoalCloseProposed(d) => &d.goal,
            Self::GoalReturned(d) => &d.goal,
            Self::GoalClosed(d) => &d.goal,
            Self::GoalReopened(d) => &d.goal,
            Self::GoalChecked(d) => &d.goal,
            Self::GoalLinked(d) => &d.goal,
            Self::TaskGoalSet(d) => return d.goal.as_deref(),
            Self::TaskLooked(d) => &d.goal,
            Self::GoalOrdered(d) => &d.goal,
            Self::DecisionNoted(d) => return d.goal.as_deref(),
            Self::JournalNoted(d) => return d.goal.as_deref(),
            _ => return None,
        })
    }

    fn needs_task(&self) -> bool {
        matches!(
            self,
            Self::TaskCreated(_)
                | Self::TaskAssessed(_)
                | Self::TaskRenamed(_)
                | Self::TaskAssigned(_)
                | Self::TaskUnassigned(_)
                | Self::TaskState(_)
                | Self::DepAdded(_)
                | Self::DepRemoved(_)
                | Self::BlockerRaised(_)
                | Self::AskRaised(_)
                | Self::Handoff(_)
                | Self::TaskGoalSet(_)
                | Self::TaskOrdered(_)
                | Self::TaskLooked(_)
                | Self::TaskRecord(_)
                | Self::TaskDue(_)
                | Self::TaskLinked(_)
        )
    }

    fn needs_re(&self) -> bool {
        matches!(
            self,
            Self::GoalRoundAnswered(_)
                | Self::GoalUnderstood(_)
                | Self::BlockerResolved(_)
                | Self::AskAnswered(_)
                | Self::AskWithdrawn(_)
                | Self::AnswerHeld(_)
                | Self::AnswerUndone(_)
                | Self::MsgDelivered(_)
                | Self::MsgRead(_)
                | Self::SpawnStarted(_)
                | Self::SpawnResult(_)
                | Self::SpawnUnqueued(_)
                | Self::SpawnRetry(_)
                | Self::RetireResult(_)
                | Self::GiveupResult(_)
                | Self::TreesResult(_)
                | Self::MergeWaiting(_)
                | Self::MergeStarted(_)
                | Self::MergeResult(_)
                | Self::MergeBatch(
                    BatchStep::LeftOut { .. }
                        | BatchStep::Checking { .. }
                        | BatchStep::Checked { .. }
                        | BatchStep::Merged { .. }
                        | BatchStep::Broke { .. }
                        | BatchStep::Stopped { .. }
                        | BatchStep::Done {}
                )
                | Self::UpdateResult(_)
                | Self::SweepResult(_)
                | Self::DiskFreed(_)
                | Self::GateLane(_)
                | Self::GateFinished(_)
                | Self::JobEnded(_)
                | Self::GoalChangeAccepted(_)
                | Self::GoalChangeRefused(_)
                | Self::GoalWaitEnded(_)
                | Self::GoalReturned(_)
                | Self::GoalReopened(_)
                | Self::AnswerMarked(_)
                | Self::DecisionStruck(_)
                | Self::DecisionRestored(_)
                | Self::DecisionClaimed(_)
        )
    }
}

impl Envelope<Known> {
    pub fn new(actor: Actor, project: impl Into<String>, body: Known) -> Self {
        Self {
            id: new_id(),
            v: TYPE_VERSION,
            ts: Utc::now(),
            actor,
            project: project.into(),
            task: None,
            re: None,
            body,
        }
    }

    pub fn task(mut self, task: impl Into<String>) -> Self {
        self.task = Some(task.into());
        self
    }

    pub fn re(mut self, re: impl Into<String>) -> Self {
        self.re = Some(re.into());
        self
    }

    pub fn into_event(self) -> Event {
        Envelope {
            id: self.id,
            v: self.v,
            ts: self.ts,
            actor: self.actor,
            project: self.project,
            task: self.task,
            re: self.re,
            body: Body::Known(self.body),
        }
    }
}

/// The role name a `msg.sent` may address instead of an agent id: the root coordinator.
pub const COORDINATOR: &str = "coordinator";

/// `agent:<host>/<session>/<name>`, each part non-empty.
pub fn is_agent_id(id: &str) -> bool {
    id.strip_prefix("agent:")
        .map(|rest| rest.splitn(3, '/').collect::<Vec<_>>())
        .is_some_and(|p| p.len() == 3 && p.iter().all(|x| !x.is_empty()))
}

/// Why the hub refuses an event. Maps 1:1 onto an HTTP status.
#[derive(Debug, Clone, PartialEq)]
pub enum Reject {
    BadRequest(String),
    Forbidden(String),
    Conflict(String),
    Internal(String),
}

/// Strict validation for writes: a known type at a known version, no unknown fields, an allowed
/// actor, and the envelope fields the type needs.
/// Whether `id` is a ULID in its one canonical spelling (upper case). The parser accepts lower
/// case too, but the log compares ids by bytes and a case-insensitive disk maps two spellings
/// to one path (#766).
pub fn is_canonical_ulid(id: &str) -> bool {
    ulid::Ulid::from_string(id).is_ok_and(|u| u.to_string() == id)
}

pub fn parse_strict(raw: &Value) -> Result<Envelope<Known>, Reject> {
    parse(raw, false)
}

/// `parse_strict` for the board's human channel: a `human` actor is allowed where `writers` lists it.
pub fn parse_human(raw: &Value) -> Result<Envelope<Known>, Reject> {
    parse(raw, true)
}

fn parse(raw: &Value, human_channel: bool) -> Result<Envelope<Known>, Reject> {
    // Checked before the shape, so a human event is refused as such whatever else is wrong with it.
    if !human_channel && raw.pointer("/actor/kind").and_then(Value::as_str) == Some("human") {
        return Err(Reject::Forbidden(
            "actor.kind=human: v1 has no human channel".into(),
        ));
    }
    // serde cannot deny unknown fields through `flatten`, so the envelope keys are checked here.
    const KEYS: [&str; 9] = [
        "id", "v", "ts", "type", "actor", "project", "task", "re", "data",
    ];
    if let Some(k) = raw
        .as_object()
        .and_then(|o| o.keys().find(|k| !KEYS.contains(&k.as_str())))
    {
        return Err(Reject::BadRequest(format!("unknown envelope field `{k}`")));
    }
    let size = raw.to_string().len();
    if size > MAX_EVENT_BYTES {
        return Err(Reject::BadRequest(format!(
            "event is {size} bytes; the limit is {MAX_EVENT_BYTES} (put large content in a file and link it)"
        )));
    }
    let e: Envelope<Known> =
        serde_json::from_value(raw.clone()).map_err(|err| Reject::BadRequest(err.to_string()))?;
    if !is_canonical_ulid(&e.id) {
        return Err(Reject::BadRequest(format!(
            "id {:?} is not a ULID in upper case",
            e.id
        )));
    }
    if e.v != TYPE_VERSION {
        return Err(Reject::BadRequest(format!(
            "{} v{} is not supported (this hub speaks v{TYPE_VERSION})",
            e.body.type_name(),
            e.v
        )));
    }
    if !e.body.writers().contains(&e.actor.kind) {
        return Err(Reject::Forbidden(format!(
            "actor.kind={:?} may not write {}",
            e.actor.kind,
            e.body.type_name()
        )));
    }
    let kind = serde_json::to_value(e.actor.kind).unwrap_or_default();
    if !e
        .actor
        .id
        .starts_with(&format!("{}:", kind.as_str().unwrap_or("?")))
    {
        return Err(Reject::BadRequest(format!(
            "actor.id {:?} does not match actor.kind {kind}",
            e.actor.id
        )));
    }
    if e.project.is_empty() || e.actor.id.is_empty() {
        return Err(Reject::BadRequest(
            "project and actor.id must be set".into(),
        ));
    }
    let evidence_sha = match &e.body {
        Known::ReviewVerdict(v) => Some((e.body.type_name(), v.sha.as_str())),
        Known::ReviewPosted(r) => Some((e.body.type_name(), r.sha.as_str())),
        Known::ReviewHandoff(r) => Some((e.body.type_name(), r.sha.as_str())),
        Known::GateFinished(g) => Some((e.body.type_name(), g.sha.as_str())),
        _ => None,
    };
    if let Some((kind, sha)) = evidence_sha
        && !(7..=40).contains(&sha.len())
    {
        return Err(Reject::BadRequest(format!(
            "{kind} sha {sha:?} is not 7 to 40 hex digits"
        )));
    }
    if let Some((kind, sha)) = evidence_sha
        && !sha.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(Reject::BadRequest(format!(
            "{kind} sha {sha:?} is not 7 to 40 hex digits"
        )));
    }
    let recipients: Vec<&String> = match &e.body {
        // The board is told only the answer to a task; `State::refuses_board_answer` says which.
        Known::MsgSent(m) if m.to == COORDINATOR || m.to == BOARD_ACTOR => vec![],
        Known::MsgSent(m) => vec![&m.to],
        Known::Handoff(h) => vec![&h.to],
        Known::TaskAssigned(a) => vec![&a.agent],
        Known::AgentRole(r) => r.lead.iter().chain([&r.agent]).collect(),
        Known::SpawnRequested(s) => s.lead.iter().chain([&s.agent]).collect(),
        Known::SpawnStarted(s) => vec![&s.agent],
        Known::SpawnResult(r) => vec![&r.agent],
        Known::AgentStuck(s) => vec![&s.agent],
        Known::ProcessHung(h) => h.agent.iter().collect(),
        Known::ProcessKept(k) => vec![&k.agent],
        Known::ProcessDetached(d) => vec![&d.agent],
        Known::TreeClaim(c) => vec![&c.agent],
        Known::AgentAdopted(a) => a.lead.iter().chain([&a.agent]).collect(),
        Known::AgentSignal(s) => vec![&s.agent],
        Known::TokensUsed(t) => vec![&t.agent],
        Known::GoalGiven(g) => vec![&g.lead],
        _ => vec![],
    };
    if let Some(to) = recipients.into_iter().find(|to| !is_agent_id(to)) {
        return Err(Reject::BadRequest(format!(
            "{to:?} is not an agent id (agent:<host>/<session>/<name>)"
        )));
    }
    // A spawn request id since #640; an agent id on events written before it.
    if let Known::SpawnRequested(s) = &e.body
        && let Some(r) = &s.replaces
        && !is_agent_id(r)
        && ulid::Ulid::from_string(r).is_err()
    {
        return Err(Reject::BadRequest(format!(
            "replaces {r:?} is neither a spawn id nor an agent id"
        )));
    }
    if let Some(goal) = e.body.goal()
        && !is_goal_id(goal)
    {
        return Err(Reject::BadRequest(format!(
            "{goal:?} is not a goal id (goal:<slug> of a-z, 0-9 and -)"
        )));
    }
    if let Known::DecisionNoted(d) = &e.body {
        for (field, id) in [("corrects", &d.corrects), ("changes", &d.changes)] {
            if let Some(id) = id
                && !is_canonical_ulid(id)
            {
                return Err(Reject::BadRequest(format!(
                    "{field} {id:?} is not an event id"
                )));
            }
        }
    }
    if let Some((field, max)) = over_goal_limit(&e.body) {
        let what = if field == "reached" && max == MAX_REACHED {
            "lines"
        } else {
            "characters"
        };
        return Err(Reject::BadRequest(format!(
            "{}: `{field}` is at most {max} {what}",
            e.body.type_name()
        )));
    }
    if let Known::JournalNoted(j) = &e.body {
        if j.text.trim().is_empty() || j.text.chars().count() > MAX_JOURNAL {
            return Err(Reject::BadRequest(format!(
                "journal.noted: `text` is 1 to {MAX_JOURNAL} characters"
            )));
        }
        // Refused, not rewritten: the writer checks before it spools, so it reaches no disk.
        if crate::mask::mask(&j.text) != j.text {
            return Err(Reject::BadRequest(
                "journal.noted: `text` looks like it holds a password or a token: say it in \
                 other words"
                    .into(),
            ));
        }
    }
    // A host's escalation is about a cause, not one task (#567), and only a host writes one.
    let escalation = matches!(&e.body, Known::AskRaised(a) if a.cause.is_some());
    if escalation && e.actor.kind != ActorKind::Host {
        return Err(Reject::BadRequest(
            "ask.raised `cause` is a host's escalation: only a host sets it".into(),
        ));
    }
    // A question is for one agent or for the operator; only an operator card passes others on.
    if let Known::AskRaised(a) = &e.body
        && let Some(to) = &a.addressee
    {
        if !is_agent_id(to) && to != COORDINATOR {
            return Err(Reject::BadRequest(format!(
                "addressee {to:?} is neither an agent id nor {COORDINATOR}"
            )));
        }
        if a.cause.is_some() || !a.passes.is_empty() {
            return Err(Reject::BadRequest(
                "a host's escalation and a card that passes questions on are for the operator: no `addressee`".into(),
            ));
        }
    }
    // An agent's own `wait` (#254) is a blocker on no task and no owner.
    let wait = matches!(&e.body, Known::BlockerRaised(b) if b.owner.is_none())
        && e.actor.kind == ActorKind::Agent;
    if e.body.needs_task() && e.task.is_none() && !escalation && !wait {
        return Err(Reject::BadRequest(format!(
            "{} needs `task`",
            e.body.type_name()
        )));
    }
    if e.body.needs_re() && e.re.is_none() {
        return Err(Reject::BadRequest(format!(
            "{} needs `re`",
            e.body.type_name()
        )));
    }
    Ok(e)
}

/// The `agent-fleet api schema` document, laid out like herdr's `api schema`.
pub fn api_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "agent-fleet api schema",
        "protocol": PROTOCOL,
        "schema_version": SCHEMA_VERSION,
        "schemas": {
            "event": schemars::schema_for!(Envelope<Known>),
            "state": schemars::schema_for!(State),
        }
    })
}

#[cfg(test)]
mod tests {
    /// #2823: an answer and a spawn written before the new fields read as before, and are written
    /// as before.
    #[test]
    fn an_answer_and_a_spawn_of_the_old_shape_are_read() {
        let old = serde_json::json!({"answer": "yes", "msg": "m"});
        let a: AskAnswered = serde_json::from_value(old.clone()).unwrap();
        assert_eq!((&a.rule, &a.why), (&None, &None));
        assert_eq!(serde_json::to_value(&a).unwrap(), old);
        let old = serde_json::json!({
            "name": "n", "agent": "agent:h/s/n", "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "x", "why": "w"
        });
        let s: SpawnRequested = serde_json::from_value(old.clone()).unwrap();
        assert_eq!((&s.class, &s.estimate, &s.role), (&None, &None, &None));
        assert_eq!(serde_json::to_value(&s).unwrap(), old);
        // A role this binary does not know is kept, never refused.
        let mut new = old.clone();
        new["role"] = serde_json::json!("a role of later");
        let s: SpawnRequested = serde_json::from_value(new.clone()).unwrap();
        assert_eq!(s.role.as_deref(), Some("a role of later"));
        assert_eq!(serde_json::to_value(&s).unwrap(), new);
    }

    /// #2823: every kind is placed, and only these four wait.
    #[test]
    fn every_tell_kind_rings_or_waits() {
        let of = |ring: TellRing| -> Vec<&str> {
            let named = TellKind::NAMED.iter().filter(|(k, _)| k.ring() == ring);
            named.map(|(_, wire)| *wire).collect()
        };
        assert_eq!(of(TellRing::Waits), ["ACK", "INFO", "FYI", "NOTE"]);
        for (kind, wire) in TellKind::NAMED {
            let fleets_own = kind.ring() == TellRing::AsToday;
            assert_eq!(kind.is_agent(), !fleets_own, "{wire}");
        }
        assert_eq!(TellKind::Other.ring(), TellRing::AsToday);
    }

    use super::*;

    /// #456 point 8: every named kind reads back as itself, no spelling is listed twice, and a
    /// free-form kind still reads, as `Other`, classified as nothing.
    #[test]
    fn pr_phase_table_lists_every_legal_move() {
        use PrPhase::*;
        // docs/STATE-MACHINES.md: open and draft move freely, closed may reopen, merged is
        // terminal; the written list of what is refused is the three moves out of merged.
        let all = [Open, Draft, Merged, Closed];
        let refused = [(Merged, Open), (Merged, Draft), (Merged, Closed)];
        for from in all {
            for to in all {
                assert_eq!(
                    from.may_become(to),
                    !refused.contains(&(from, to)),
                    "{from:?}->{to:?}"
                );
            }
        }
    }

    #[test]
    fn tell_kinds_parse_from_their_wire_spelling_and_an_unknown_one_still_reads() {
        let mut seen = std::collections::BTreeSet::new();
        for (k, wire) in TellKind::NAMED {
            assert_eq!(TellKind::parse(wire), k, "{wire}");
            assert!(seen.insert(wire), "{wire} twice");
        }
        let other = TellKind::parse("SOMETHING-NEW");
        assert_eq!(other, TellKind::Other);
        assert!(!other.is_status() && !other.is_informational() && !other.is_report());
        assert_eq!(
            TellKind::parse("ready"),
            TellKind::Other,
            "exact, as the fold compares"
        );
        assert_eq!(
            TellKind::named(" ready "),
            Ok("READY"),
            "tell sends the wire spelling"
        );
        assert_eq!(TellKind::named("stop"), Ok("STOP"), "the merge brake");
        assert_eq!(TellKind::named("HOLD"), Ok("HOLD"));
        let refused = TellKind::named("PING").unwrap_err();
        assert!(
            refused.contains("`PING`") && refused.contains(" GO "),
            "{refused}"
        );
        for fleet in [
            "TELL-DIGEST",
            "DEADLETTER",
            "TICK",
            "IDLE",
            "HELD",
            "HANDOFF?",
            "BACK",
            "orphan-pr",
            "CHECKS",
        ] {
            let refused = TellKind::named(fleet).unwrap_err();
            assert!(!refused.contains(&format!(" {fleet} ")), "{refused}");
        }
        let m: MsgSent = serde_json::from_value(serde_json::json!({
            "to": "coordinator", "kind": "SOMETHING-NEW", "ref": "r", "text": "t"
        }))
        .unwrap();
        assert_eq!(m.kind, "SOMETHING-NEW", "the wire keeps a free string");
    }

    #[test]
    fn both_shapes_of_an_update_answer_and_ask_parse_and_the_new_one_is_written() {
        let answer = |data: serde_json::Value| {
            let mut v = serde_json::to_value(Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::UpdateRequested(UpdateRequested::default()),
            ))
            .unwrap();
            v["type"] = "update.result".into();
            v["re"] = v["id"].clone();
            v["data"] = data;
            match parse_strict(&v).map(|e| e.body) {
                Ok(Known::UpdateResult(r)) => r,
                other => panic!("{v}: {other:?}"),
            }
        };
        // The old shape is read as `replaced`: it cannot say current or replaced.
        let old = serde_json::json!({"host": "h", "ok": true, "commit": "abc"});
        let next =
            serde_json::json!({"host": "h", "outcome": {"status": "replaced", "commit": "abc"}});
        for data in [old, next.clone()] {
            assert_eq!(serde_json::to_value(answer(data)).unwrap(), next);
        }
        // Combinations no writer made, which the old reader took: still read.
        assert!(answer(serde_json::json!({"host": "h", "ok": true})).ok());
        assert!(!answer(serde_json::json!({"host": "h", "ok": false})).ok());
        for data in [
            serde_json::json!({"host": "h"}),
            serde_json::json!({"host": "h", "target": "abc"}),
        ] {
            let ask: UpdateRequested = serde_json::from_value(data).unwrap();
            assert_eq!(ask.host.as_deref(), Some("h"));
        }
    }

    #[test]
    fn each_update_outcome_writes_and_reads_its_own_shape() {
        for (outcome, data) in [
            (
                UpdateOutcome::Current {
                    commit: "abc".into(),
                },
                serde_json::json!({"status": "current", "commit": "abc"}),
            ),
            (
                UpdateOutcome::Skipped {
                    running: "abc".into(),
                    target: "def".into(),
                },
                serde_json::json!({"status": "skipped", "running": "abc", "target": "def"}),
            ),
            (
                UpdateOutcome::Replaced {
                    commit: "def".into(),
                },
                serde_json::json!({"status": "replaced", "commit": "def"}),
            ),
            (
                UpdateOutcome::Failed {
                    running: Some("abc".into()),
                    error: "boom".into(),
                },
                serde_json::json!({"status": "failed", "running": "abc", "error": "boom"}),
            ),
        ] {
            let want = serde_json::json!({"host": "h", "outcome": data});
            let r: UpdateResult = serde_json::from_value(want.clone()).unwrap();
            assert_eq!(r.outcome, outcome);
            assert_eq!(serde_json::to_value(&r).unwrap(), want);
        }
        assert!(
            UpdateResult {
                host: "h".into(),
                outcome: UpdateOutcome::Failed {
                    running: None,
                    error: String::new()
                }
            }
            .error()
            .is_none()
        );
        // The reader still accepts an outcome with neither field (wire rule).
        for (data, want) in [
            (
                serde_json::json!({"status": "replaced"}),
                UpdateOutcome::Replaced {
                    commit: String::new(),
                },
            ),
            (
                serde_json::json!({"status": "failed"}),
                UpdateOutcome::Failed {
                    running: None,
                    error: String::new(),
                },
            ),
        ] {
            let r: UpdateResult =
                serde_json::from_value(serde_json::json!({"host": "h", "outcome": data})).unwrap();
            assert_eq!(r.outcome, want);
        }
        // A legacy answer naming no commit or error reads, then writes the fields a deployed
        // reader requires.
        let legacy: UpdateResult =
            serde_json::from_value(serde_json::json!({"host": "h", "ok": true})).unwrap();
        assert_eq!(
            serde_json::to_value(&legacy).unwrap(),
            serde_json::json!({"host": "h", "outcome": {"status": "replaced", "commit": ""}})
        );
        let legacy: UpdateResult =
            serde_json::from_value(serde_json::json!({"host": "h", "ok": false})).unwrap();
        assert_eq!(
            serde_json::to_value(&legacy).unwrap(),
            serde_json::json!({"host": "h", "outcome": {"status": "failed", "error": ""}})
        );
    }

    #[test]
    fn host_stats_read_with_and_without_the_recent_failures() {
        let old = json!({"uptime_s": 1, "max_rss_kb": 1, "cpu_ms": 1, "rings": 1,
            "ring_failures": 1, "herdr_errors": 0, "write_failures": 0, "spooled": 0});
        let stats: HostStats = serde_json::from_value(old.clone()).unwrap();
        assert!(stats.recent.is_empty());
        assert_eq!(serde_json::to_value(&stats).unwrap(), old);

        let mut new = old;
        new["recent"] = json!([{"at": "2026-01-01T00:00:00Z", "kind": "ring",
            "subject": "w", "text": "the agent did not start working"}]);
        let stats: HostStats = serde_json::from_value(new.clone()).unwrap();
        assert_eq!(serde_json::to_value(&stats).unwrap(), new);
    }

    /// #2979: the place in the line for the gate is read before any host writes it.
    #[test]
    fn a_merges_wait_reads_with_and_without_its_place_and_is_written_without() {
        let old = serde_json::json!({"why": {"kind": "gate", "pr": 6}});
        let read: MergeWaiting = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(read.why, MergeWait::gate(6));
        assert_eq!(serde_json::to_value(&read).unwrap(), old);
        let new = serde_json::json!({"why": {"kind": "gate", "pr": 6, "place": 2,
            "since": "2026-01-01T07:20:00Z"}});
        let read: MergeWaiting = serde_json::from_value(new.clone()).unwrap();
        assert!(matches!(
            read.why,
            MergeWait::Gate {
                pr: 6,
                place: Some(2),
                since: Some(_)
            }
        ));
        assert_eq!(
            read.why.to_string(),
            "the merge gate of #6 runs first; 2nd in line (since 07:20Z)"
        );
        assert_eq!(serde_json::to_value(&read).unwrap(), new);
        let odd = serde_json::json!({"why": {"kind": "gate", "pr": 6, "places": 2}});
        assert!(serde_json::from_value::<MergeWaiting>(odd).is_err());
    }

    /// #2979: a placed wait is written in the shape every older binary reads, `other`; one with
    /// no place is the `gate` it was.
    #[test]
    fn a_placed_wait_is_written_as_other_and_one_with_no_place_as_before() {
        let placed = |place| MergeWait::Gate {
            pr: 6,
            place: Some(place),
            since: Some("2026-01-01T07:20:59Z".parse().unwrap()),
        };
        let json = |why: MergeWait| serde_json::to_value(why.written()).unwrap();
        let text = "the merge gate of #6 runs first; 2nd in line (since 07:20Z)";
        assert_eq!(
            json(placed(2)),
            serde_json::json!({"kind": "other", "text": text})
        );
        let old = serde_json::json!({"kind": "gate", "pr": 6});
        assert_eq!(json(MergeWait::gate(6)), old);
        let said = |n| placed(n).to_string();
        for (n, word) in [
            (1, "next"),
            (3, "3rd"),
            (4, "4th"),
            (11, "11th"),
            (12, "12th"),
            (21, "21st"),
        ] {
            let want = format!("; {word} in line (since 07:20Z)");
            assert!(said(n).ends_with(&want), "{}", said(n));
        }
    }

    #[test]
    fn a_blocker_reads_the_old_shape_and_wake_at_stays_absent_when_unset() {
        let old: BlockerRaised =
            serde_json::from_value(serde_json::json!({"what": "w", "unblocks_when": "19:00"}))
                .unwrap();
        assert!(old.wake_at.is_none());
        assert!(!serde_json::to_string(&old).unwrap().contains("wake_at"));
        let new: BlockerRaised = serde_json::from_value(
            serde_json::json!({"what": "w", "wake_at": "2025-01-01T19:00:00Z"}),
        )
        .unwrap();
        assert!(new.wake_at.is_some());
    }

    #[test]
    fn the_seat_fields_read_the_old_wire_shape_and_stay_absent_when_unset() {
        // Events are deny_unknown_fields, so the phase-1 wire shape remains the
        // compatibility case: fields absent on the wire read as `None`, and `None`
        // serializes back to absent. Both directions are pinned here.
        let hold: ResourceHold = serde_json::from_value(serde_json::json!({
            "host": "h", "resource": "r", "pid": 7, "since": "2025-01-01T00:00:00Z"
        }))
        .unwrap();
        assert!(hold.started.is_none());
        assert!(!serde_json::to_string(&hold).unwrap().contains("started"));

        let released: ResourceReleased = serde_json::from_value(serde_json::json!({
            "host": "h", "resource": "r", "pid": 7
        }))
        .unwrap();
        assert!(released.started.is_none() && released.since.is_none());
        let s = serde_json::to_string(&released).unwrap();
        assert!(!s.contains("started") && !s.contains("since"), "{s}");

        let unmanaged: AgentUnmanaged = serde_json::from_value(serde_json::json!({
            "host": "h", "pid": 7, "program": "claude"
        }))
        .unwrap();
        assert!(unmanaged.started.is_none());
        assert!(
            !serde_json::to_string(&unmanaged)
                .unwrap()
                .contains("started")
        );

        // And a peer that does write them is still read.
        let hold: ResourceHold = serde_json::from_value(serde_json::json!({
            "host": "h", "resource": "r", "pid": 7,
            "started": "2025-01-01T00:00:00Z", "since": "2025-01-01T00:00:00Z"
        }))
        .unwrap();
        assert!(hold.started.is_some());
    }

    #[test]
    fn in_place_defaults_to_false_and_is_only_written_when_true() {
        let mut r: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        assert!(!r.in_place);
        assert!(!serde_json::to_string(&r).unwrap().contains("in_place"));
        r.in_place = true;
        assert!(
            serde_json::to_string(&r)
                .unwrap()
                .contains("\"in_place\":true")
        );
    }

    fn agent() -> Actor {
        Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/a".into(),
        }
    }

    fn created() -> Value {
        let e = Envelope::new(
            agent(),
            "p",
            Known::TaskCreated(TaskCreated {
                title: "t".into(),
                url: None,
            }),
        )
        .task("task:p/1");
        serde_json::to_value(e).unwrap()
    }

    #[test]
    fn a_doorbell_to_a_pane_id_is_refused() {
        let tell = |to: &str| {
            let e = Envelope::new(
                agent(),
                "p",
                Known::MsgSent(MsgSent {
                    to: to.into(),
                    kind: "ANSWER".into(),
                    reference: "x".into(),
                    text: "t".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            );
            parse_strict(&serde_json::to_value(e).unwrap())
        };
        assert!(
            matches!(tell("wDN:p1"), Err(Reject::BadRequest(ref m)) if m.contains("not an agent id"))
        );
        assert!(tell("agent:h/s").is_err());
        assert!(tell("agent:h/s/b").is_ok());
        assert!(
            tell("agent:h/s/w1:p2").is_ok(),
            "an unnamed agent is named by its pane"
        );
        assert!(
            tell(COORDINATOR).is_ok(),
            "the root coordinator's role name"
        );
    }

    #[test]
    fn wire_shape_is_envelope_plus_type_and_data() {
        let v = created();
        assert_eq!(v["type"], "task.created");
        assert_eq!(v["data"]["title"], "t");
        assert_eq!(v["v"], 1);
        assert!(parse_strict(&v).is_ok());
    }

    #[test]
    fn event_ids_are_issued_in_the_order_they_are_made() {
        let ids: Vec<String> = (0..50)
            .map(|_| {
                Envelope::new(
                    agent(),
                    "p",
                    Known::TaskCreated(TaskCreated {
                        title: "t".into(),
                        url: None,
                    }),
                )
                .id
            })
            .collect();
        assert!(ids.is_sorted(), "ids issued in one process sort in order");
        assert!(
            ids.iter().collect::<std::collections::BTreeSet<_>>().len() == ids.len(),
            "no id repeats"
        );
    }

    #[test]
    fn unknown_type_is_kept_on_read_and_refused_on_write() {
        let mut v = created();
        v["type"] = "decision.recorded".into();
        v["data"] = json!({"scope": "x"});
        let e: Event = serde_json::from_value(v.clone()).unwrap();
        assert!(matches!(e.body, Body::Unknown(_)));
        assert_eq!(serde_json::to_value(&e).unwrap(), v, "round-trips verbatim");
        assert!(matches!(parse_strict(&v), Err(Reject::BadRequest(_))));
    }

    #[test]
    fn unknown_fields_are_refused_on_write() {
        let mut v = created();
        v["data"]["extra"] = 1.into();
        assert!(matches!(parse_strict(&v), Err(Reject::BadRequest(_))));
        let mut v = created();
        v["extra"] = 1.into();
        assert!(matches!(parse_strict(&v), Err(Reject::BadRequest(_))));
    }

    #[test]
    fn a_claimed_decision_reads_with_and_without_words_and_only_from_the_person() {
        let mut v = json!({
            "id": new_id(), "v": TYPE_VERSION, "ts": "2026-01-01T00:00:00Z",
            "type": "decision.claimed", "actor": {"kind": "human", "id": "human:board"},
            "project": "p", "re": new_id(), "data": {},
        });
        assert!(parse_human(&v).is_ok());
        v["data"] = json!({"words": "mine"});
        let read = parse_human(&v).unwrap().body;
        assert!(matches!(read, Known::DecisionClaimed(c) if c.words.as_deref() == Some("mine")));
        v["actor"] = json!({"kind": "agent", "id": "agent:h/s/a"});
        assert!(matches!(parse_strict(&v), Err(Reject::Forbidden(_))));
    }

    #[test]
    fn the_human_channel_is_only_for_answers() {
        let human = Actor {
            kind: ActorKind::Human,
            id: "human:board".into(),
        };
        let answered = Envelope::new(
            human.clone(),
            "p",
            Known::AskAnswered(AskAnswered {
                rule: None,
                why: None,
                avoidable: None,
                answer: "a".into(),
                approve: false,
                approves: None,
                msg: ulid::Ulid::new().to_string(),
            }),
        )
        .re(ulid::Ulid::new().to_string());
        let v = serde_json::to_value(answered).unwrap();
        assert!(
            matches!(parse_strict(&v), Err(Reject::Forbidden(_))),
            "not on POST /events"
        );
        assert!(parse_human(&v).is_ok());
        // An agent's `ask.answered` parses (#1750): which question it may answer is the hub's and
        // the fold's to say. A human writes nothing else.
        let mut v2 = v.clone();
        v2["actor"] = json!({"kind": "agent", "id": "agent:h/s/a"});
        assert!(parse_strict(&v2).is_ok());
        let down = Envelope::new(
            human,
            "p",
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/a".into(),
                reason: None,
                session: None,
            }),
        );
        let v3 = serde_json::to_value(down).unwrap();
        assert!(matches!(parse_human(&v3), Err(Reject::Forbidden(_))));
    }

    #[test]
    fn actor_rules() {
        let mut v = created();
        v["actor"]["kind"] = "human".into();
        assert!(matches!(parse_strict(&v), Err(Reject::Forbidden(_))));
        let e = Envelope::new(
            agent(),
            "p",
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/a".into(),
                reason: None,
                session: None,
            }),
        );
        let v = serde_json::to_value(e).unwrap();
        assert!(
            matches!(parse_strict(&v), Err(Reject::Forbidden(_))),
            "presence is host-only"
        );
    }

    #[test]
    fn a_keep_is_an_agents_write_for_an_agent_id() {
        let e = |actor: Actor| {
            Envelope::new(
                actor,
                "p",
                Known::ProcessKept(ProcessKept {
                    start: None,
                    host: "h".into(),
                    pid: 42,
                    agent: "agent:h/s/a".into(),
                    why: "review server".into(),
                    until: None,
                    started: Utc::now(),
                    cwd: None,
                }),
            )
        };
        assert!(parse_strict(&serde_json::to_value(e(agent())).unwrap()).is_ok());
        // a host may not write it: the declaration is the agent's
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        assert!(matches!(
            parse_strict(&serde_json::to_value(e(host)).unwrap()),
            Err(Reject::Forbidden(_))
        ));
        // the owner it names must be an agent id
        let mut v = serde_json::to_value(e(agent())).unwrap();
        v["data"]["agent"] = "w1:p2".into();
        assert!(matches!(parse_strict(&v), Err(Reject::BadRequest(_))));
    }

    #[test]
    fn an_update_request_names_its_host_on_the_wire_and_omits_it_for_all() {
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let wire = |host_field: Option<&str>| {
            serde_json::to_value(Envelope::new(
                host.clone(),
                "p",
                Known::UpdateRequested(UpdateRequested {
                    host: host_field.map(String::from),
                    target: None,
                }),
            ))
            .unwrap()
        };
        let one = wire(Some("h"));
        assert_eq!(one["data"]["host"], "h");
        assert!(matches!(
            parse_strict(&one),
            Ok(Envelope { body: Known::UpdateRequested(UpdateRequested { host: Some(h), .. }), .. }) if h == "h"
        ));
        assert!(
            wire(None)["data"].get("host").is_none(),
            "absent asks every host"
        );
    }

    #[test]
    fn only_a_host_may_ask_every_host_to_update() {
        let ask = |actor: Actor| {
            let v = serde_json::to_value(Envelope::new(
                actor,
                "p",
                Known::UpdateRequested(UpdateRequested::default()),
            ))
            .unwrap();
            parse_strict(&v)
        };
        assert!(matches!(ask(agent()), Err(Reject::Forbidden(_))));
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        assert!(ask(host).is_ok());
    }

    #[test]
    fn required_envelope_fields() {
        let mut v = created();
        v.as_object_mut().unwrap().remove("task");
        assert!(matches!(parse_strict(&v), Err(Reject::BadRequest(_))));
        let mut v = created();
        v["id"] = "not-a-ulid".into();
        assert!(matches!(parse_strict(&v), Err(Reject::BadRequest(_))));
        let mut v = created();
        v["v"] = 2.into();
        assert!(matches!(parse_strict(&v), Err(Reject::BadRequest(_))));
        let mut v = created();
        v["actor"]["id"] = "host:h".into();
        assert!(
            matches!(parse_strict(&v), Err(Reject::BadRequest(_))),
            "id must match kind"
        );
        let mut v = created();
        v["data"]["title"] = "x".repeat(MAX_EVENT_BYTES).into();
        assert!(
            matches!(parse_strict(&v), Err(Reject::BadRequest(_))),
            "oversized"
        );
    }

    #[test]
    fn review_evidence_shas_are_seven_to_forty_hex_digits_on_the_wire() {
        let posted = |sha: &str| {
            serde_json::to_value(Envelope::new(
                agent(),
                "p",
                Known::ReviewPosted(ReviewPosted {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: sha.into(),
                    findings: 0,
                }),
            ))
            .unwrap()
        };
        for sha in ["", "abc123", "zzzzzzz"] {
            assert!(
                matches!(parse_strict(&posted(sha)), Err(Reject::BadRequest(_))),
                "review.posted sha {sha:?} was accepted"
            );
        }
        assert!(parse_strict(&posted("abcdef1")).is_ok());
        let verdict = |sha: &str| {
            serde_json::to_value(Envelope::new(
                agent(),
                "p",
                Known::ReviewVerdict(ReviewVerdict {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: sha.into(),
                    verdict: Verdict::Ready,
                    at_head: None,
                }),
            ))
            .unwrap()
        };
        assert!(matches!(
            parse_strict(&verdict("")),
            Err(Reject::BadRequest(_))
        ));
        assert!(parse_strict(&verdict("abcdef1")).is_ok());
    }

    /// #1271, wire phase 1: `mcp` is read, and an empty one is not written.
    #[test]
    fn a_spawn_and_a_restart_request_without_mcp_keep_the_old_shape() {
        let old = serde_json::json!({ "agent": "agent:h/s/a", "host": "h" });
        let mut r: RestartRequested = serde_json::from_value(old.clone()).unwrap();
        assert!(r.mcp.is_empty());
        assert_eq!(serde_json::to_value(&r).unwrap(), old);
        r.mcp = vec!["db".into()];
        let new = serde_json::to_value(&r).unwrap();
        assert_eq!(new["mcp"], serde_json::json!(["db"]));
        assert_eq!(serde_json::from_value::<RestartRequested>(new).unwrap(), r);

        let old = serde_json::json!({ "name": "a", "agent": "agent:h/s/a", "host": "h",
            "session": "s", "repo": "o/r", "branch": "b", "profile": "p", "brief": "x",
            "why": "w" });
        let r: SpawnRequested = serde_json::from_value(old.clone()).unwrap();
        assert!(r.mcp.is_empty());
        assert_eq!(serde_json::to_value(&r).unwrap(), old);
    }

    /// #3377, wire phase 1: each new field is read, and absent it is not written.
    #[test]
    fn what_a_spawn_a_restart_and_a_host_say_of_tools_is_read_and_the_old_shape_kept() {
        fn reads<T>(old: serde_json::Value, key: &str, value: serde_json::Value)
        where
            T: Serialize + serde::de::DeserializeOwned,
        {
            let read: T = serde_json::from_value(old.clone()).unwrap();
            assert_eq!(serde_json::to_value(&read).unwrap(), old);
            let mut new = old;
            new[key] = value;
            let read: T = serde_json::from_value(new.clone()).unwrap();
            assert_eq!(serde_json::to_value(&read).unwrap(), new);
        }
        let json = |t: &str| serde_json::from_str(t).unwrap();
        reads::<RestartRequested>(
            json(r#"{"agent": "agent:h/s/a", "host": "h"}"#),
            "more",
            json(
                r#"{"folders": ["/d/pictures"], "drop_servers": ["db"], "drop_folders": ["/d/old"]}"#,
            ),
        );
        reads::<SpawnRequested>(
            json(
                r#"{"name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s",
                    "repo": "o/r", "branch": "b", "profile": "p", "brief": "x", "why": "w"}"#,
            ),
            "needs",
            json(r#"{"browser": true, "folders": ["/d/pictures"]}"#),
        );
        reads::<HostHealth>(
            json(r#"{"host": "h", "disk_free": 1, "disk_total": 2, "agents": 0}"#),
            "gives",
            json("true"),
        );
    }

    #[test]
    fn a_note_and_an_answer_told_in_chat_read_quoted_and_keep_the_old_shape() {
        fn reads<T>(old: serde_json::Value, quoted: fn(&T) -> Option<bool>)
        where
            T: Serialize + serde::de::DeserializeOwned,
        {
            let read: T = serde_json::from_value(old.clone()).unwrap();
            assert_eq!(quoted(&read), None);
            assert_eq!(serde_json::to_value(&read).unwrap(), old);
            let mut new = old;
            new["quoted"] = serde_json::json!(true);
            let read: T = serde_json::from_value(new.clone()).unwrap();
            assert_eq!(quoted(&read), Some(true));
            assert_eq!(serde_json::to_value(&read).unwrap(), new);
        }
        let note = serde_json::json!({ "words": "w", "said": "chat" });
        reads::<DecisionNoted>(note, |d| d.quoted);
        let back = serde_json::json!({ "reason": "r", "answer": "a" });
        reads::<AskWithdrawn>(back, |d| d.quoted);
    }

    #[test]
    fn a_note_and_an_answer_told_in_chat_read_standing_and_keep_the_old_shape() {
        fn reads<T>(old: serde_json::Value, standing: fn(&T) -> Option<bool>)
        where
            T: Serialize + serde::de::DeserializeOwned,
        {
            let read: T = serde_json::from_value(old.clone()).unwrap();
            assert_eq!(standing(&read), None);
            assert_eq!(serde_json::to_value(&read).unwrap(), old);
            let mut new = old;
            new["standing"] = serde_json::json!(true);
            let read: T = serde_json::from_value(new.clone()).unwrap();
            assert_eq!(standing(&read), Some(true));
            assert_eq!(serde_json::to_value(&read).unwrap(), new);
        }
        let note = serde_json::json!({ "words": "w", "said": "chat" });
        reads::<DecisionNoted>(note, |d| d.standing);
        let back = serde_json::json!({ "reason": "r", "answer": "a" });
        reads::<AskWithdrawn>(back, |d| d.standing);
    }

    #[test]
    fn committed_schema_is_current() {
        let committed = include_str!("../schema/agent-fleet.schema.json");
        let current = serde_json::to_string_pretty(&api_schema()).unwrap() + "\n";
        assert!(
            committed == current,
            "schema/agent-fleet.schema.json is stale: run `agent-fleet api schema > schema/agent-fleet.schema.json`"
        );
    }

    /// #2656: a journal line has a length, holds no password, and no due time comes without a zone.
    #[test]
    fn a_journal_line_is_bounded_and_refuses_what_looks_like_a_secret() {
        let line = |text: &str| {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            };
            let body = Known::JournalNoted(JournalNoted {
                text: text.into(),
                goal: None,
            });
            parse_strict(&serde_json::to_value(Envelope::new(actor, "p", body)).unwrap())
        };
        assert!(line("released the key to the other desk").is_ok());
        assert!(line(&"a ".repeat(MAX_JOURNAL / 2)).is_ok());
        for refused in [
            "",
            "  ",
            &"é".repeat(MAX_JOURNAL + 1),
            "the password=hunter2 works",
        ] {
            assert!(
                matches!(line(refused), Err(Reject::BadRequest(_))),
                "{refused}"
            );
        }
    }
}
