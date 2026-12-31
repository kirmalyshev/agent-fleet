//! The explicit lifecycle of one pull request from READY evidence through independent review,
//! verdict and merge. The reducer keeps one value per `<owner/repo>#<pr>`; every event that
//! changes any of those facts goes through `next`, never directly into its fields.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One pull request's lifecycle. `Ended` by a merge is terminal. `Ended` by a close is terminal
/// for the attempt that ended: spooled evidence written before that end changes nothing, while
/// a READY written after it can open the reopened PR's new attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PrLifecycle {
    Open(Box<OpenPr>),
    Ended(PrEnded),
}

impl Default for PrLifecycle {
    fn default() -> Self {
        Self::Open(Box::default())
    }
}

/// A `review.posted` fact that has folded. It is evidence, not yet the review state: only the
/// successful spawn of its writer's review attempt can promote it to `Reviewed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewPost {
    pub sha: String,
    pub findings: u64,
    pub by: String,
    pub at: DateTime<Utc>,
}

/// The facts of a PR whose merge lifecycle has not ended. These are separate evidence tracks:
/// a verdict may arrive before its READY folds, and a merge request before either. They are in
/// one value so `Ended` cannot coexist with any of them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OpenPr {
    /// The plain worker now accountable for the PR: the first whose READY named it, moved
    /// across a handoff to the replacement that inherited the work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementer: Option<String>,
    /// Earlier implementers nearest first. A handoff continues the work; it does not make the
    /// worker it replaced an independent reviewer of that same work.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub implementer_predecessors: Vec<String>,
    /// The PR's authors while no implementer is bound (#1265): each lead or root that sent a
    /// READY tell on it (they never bind), and whoever a handoff put in the place of one. Kept
    /// here because the spawn records that prove a handoff expire. Read through `lead_author`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lead_authors: Vec<String>,
    /// That implementer's newest READY evidence. Unlike `State.reports`, a later ordinary tell
    /// does not overwrite it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<Ready>,
    /// The newest READY each worker wrote for this PR, whether or not the implementer binding
    /// had caught up with its handoff yet. Kept so a replacement's READY that folds before the
    /// successful handoff can be replayed through the same transition table when it lands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ready_evidence: Vec<ReadyEvidence>,
    #[serde(default)]
    pub review: ReviewState,
    /// Current-attempt review posts whose spawn evidence may fold before or after them. A fresh
    /// READY drops the prior attempt's posts; promotion compares writer, sha and attempt time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_posts: Vec<ReviewPost>,
    /// Every post promoted to `Reviewed`. A newer READY starts another attempt, but does not
    /// erase the fact that the reviewer of a finished attempt recorded its review.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recorded_reviews: Vec<ReviewPost>,
    /// The shas whose review attempt already failed once on a borrowed tree's HEAD mismatch
    /// and was re-asked in the light form (#713): the retry is once per sha, and forced light.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_mismatches: Vec<String>,
    /// Review rounds of this PR: the first READY is round 1, and one at a new sha is the next
    /// only when a CHANGES stood at the head it moves (`changes_stand`): a merge of main, or a
    /// push before any finding, is no round (#1448). A reader acts after the third (#454); the
    /// reducer only counts. Zero on a state written before the field.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rounds: u32,
    /// The reviewer of the attempt a new READY replaced, while it may still review the delta:
    /// the host hands it the new sha (`review.handoff`, #454). Cleared when that attempt was
    /// `Gone` or the reviewer retired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reviewer: Option<String>,
    /// The reviewer a lead or the root named (`review.named`, #1265): its post settles the
    /// review due at any later head, and its verdict counts, until the PR ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named_reviewer: Option<NamedReviewer>,
    /// Everybody asked to review the newest READY's sha, the host's reviewer and each named one
    /// (#2830): a review that settles that sha does not say that the others have finished.
    /// Emptied by a READY at another sha; at most `ASKED_KEPT`, one entry an agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asked: Vec<Asked>,
    #[serde(default)]
    pub verdict: VerdictState,
    /// The open CHANGES at the kept one's sha by writers other than its own (#1377), each
    /// writer's newest. Empty unless `verdict` is CHANGES.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub other_changes: BTreeMap<String, DateTime<Utc>>,
    #[serde(default)]
    pub merge: MergeState,
}

/// How many of those asked at one sha are kept, and the shas each answered at.
const ASKED_KEPT: usize = 8;
const SAID_KEPT: usize = 4;

/// One agent asked to review a READY's sha.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Asked {
    /// The READY's sha.
    pub sha: String,
    pub agent: String,
    pub at: DateTime<Utc>,
    /// The shas its reviews and verdicts were at, the newest last: which of them answers is the
    /// reader's question, as a merge of the base moves the head past the READY.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub said: Vec<String>,
}

impl Asked {
    fn says(&mut self, sha: &str) {
        self.said.retain(|s| !same_sha(s, sha));
        self.said.push(sha.to_ascii_lowercase());
        let over = self.said.len().saturating_sub(SAID_KEPT);
        self.said.drain(..over);
    }

    /// Whether it gave a review or a verdict at one of `shas`, or said that it gives none: nobody
    /// waits for it. Whether it reviewed is `OpenPr::reviewed_by`.
    pub(crate) fn answered(&self, shas: &[&str]) -> bool {
        (self.said.iter()).any(|s| shas.iter().any(|sha| same_sha(s, sha)))
    }
}

/// Who named the PR's reviewer, and when.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NamedReviewer {
    pub reviewer: String,
    pub by: String,
    pub at: DateTime<Utc>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A worker's durable READY fact as it folded. `implementer_candidate` is the fold's judgment
/// of the writer's role then; the transition table re-checks the binding it can make now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReadyEvidence {
    pub worker: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    pub implementer_candidate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    pub at: DateTime<Utc>,
}

/// A worker's READY at one full head sha. `worker` is the implementer currently accountable
/// for it; a successful handoff moves that accountability without erasing the evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Ready {
    pub sha: String,
    pub worker: String,
    /// The worker profile, repository and lead the fold knew when the READY landed, kept
    /// because the spawn record they came from prunes while the PR is still open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    pub at: DateTime<Utc>,
    /// Whether its author was told CHANGES, FIX or REVIEW since (#3185). `None`: not known, as in a
    /// state from before the field and for a READY that is counted only later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told: Option<ToldSince>,
}

/// What tells asked of the author after a READY: a tell writes no verdict.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToldSince {
    Nothing,
    /// The newest one.
    Changes(DateTime<Utc>),
}

/// The independent-review evidence at the READY's sha.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewState {
    /// No READY evidence names a sha yet.
    #[default]
    NotRequired,
    /// The READY is durable evidence; the host owes the reviewer spawn.
    Due {
        sha: String,
        worker: String,
        since: DateTime<Utc>,
    },
    /// The host wrote the reviewer spawn.
    Requested {
        sha: String,
        worker: String,
        spawn: String,
        task: String,
        reviewer: String,
        since: DateTime<Utc>,
        /// The reviewer's own current down, when the up/down race has it down before the
        /// spawn result lands. The merge gate applies the grace clock because the reducer has none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        down_since: Option<DateTime<Utc>>,
    },
    /// The reviewer spawn answered ok.
    Running {
        sha: String,
        worker: String,
        spawn: String,
        task: String,
        reviewer: String,
        since: DateTime<Utc>,
        /// The reviewer's own current down, when it is down. The merge gate applies the grace
        /// clock because the reducer has none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        down_since: Option<DateTime<Utc>>,
    },
    /// The reviewer wrote `review.posted` for this sha.
    Reviewed {
        sha: String,
        findings: u64,
        by: String,
        at: DateTime<Utc>,
    },
    /// Nobody can still post the review.
    Gone {
        sha: String,
        why: String,
        at: DateTime<Utc>,
    },
}

impl ReviewState {
    pub(crate) fn sha(&self) -> Option<&str> {
        match self {
            Self::NotRequired => None,
            Self::Due { sha, .. }
            | Self::Requested { sha, .. }
            | Self::Running { sha, .. }
            | Self::Reviewed { sha, .. }
            | Self::Gone { sha, .. } => Some(sha),
        }
    }

    fn worker(&self) -> Option<&str> {
        match self {
            Self::Due { worker, .. }
            | Self::Requested { worker, .. }
            | Self::Running { worker, .. } => Some(worker),
            _ => None,
        }
    }

    /// The reviewer of an attempt whose evidence is still being collected. Once the attempt is
    /// Reviewed or Gone, that reviewer may take other roles in later work without rewriting it.
    fn active_reviewer(&self) -> Option<&str> {
        match self {
            Self::Requested { reviewer, .. } | Self::Running { reviewer, .. } => Some(reviewer),
            _ => None,
        }
    }

    /// Whether this attempt has a reviewer at any sha. `Due` is only the obligation to spawn
    /// one, and `Gone` keeps no name, so neither is evidence a reviewer exists.
    pub(crate) fn has_reviewer(&self) -> bool {
        matches!(
            self,
            Self::Requested { .. } | Self::Running { .. } | Self::Reviewed { .. }
        )
    }

    /// The reviewer the lifecycle names at exactly this sha, while the review is owed or once
    /// it has posted. `Gone` keeps no name: nobody can still post it.
    pub(crate) fn reviewer_named_at(&self, sha: &str) -> Option<&str> {
        match self {
            Self::Requested {
                sha: at, reviewer, ..
            }
            | Self::Running {
                sha: at, reviewer, ..
            } if same_sha(at, sha) => Some(reviewer),
            Self::Reviewed { sha: at, by, .. } if same_sha(at, sha) => Some(by),
            _ => None,
        }
    }
}

/// The verdict evidence. A refused verdict can only be a READY verdict: CHANGES is a veto and
/// is never refused on writer grounds, so the type cannot represent the impossible pair.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum VerdictState {
    #[default]
    None,
    Ready {
        sha: String,
        by: String,
        at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_head: Option<bool>,
    },
    Changes {
        sha: String,
        by: String,
        at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_head: Option<bool>,
    },
    Refused {
        sha: String,
        by: String,
        why: String,
        at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_head: Option<bool>,
    },
}

impl VerdictState {
    fn accepted(&self) -> Option<(&str, &str, DateTime<Utc>)> {
        match self {
            Self::Ready { sha, by, at, .. } | Self::Changes { sha, by, at, .. } => {
                Some((sha, by, *at))
            }
            _ => None,
        }
    }

    fn refused_at(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Refused { at, .. } => Some(*at),
            _ => None,
        }
    }

    fn at(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::None => None,
            Self::Ready { at, .. } | Self::Changes { at, .. } | Self::Refused { at, .. } => {
                Some(*at)
            }
        }
    }
}

/// The newest merge request's evidence as the fold knows it. Running a gate is host-local, so
/// the log's explicit request states are requested and answered; `merge.done` ends the PR's
/// whole lifecycle instead of being a result flag here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum MergeState {
    #[default]
    None,
    Requested {
        id: String,
        sha: String,
        host: String,
        by: String,
        since: DateTime<Utc>,
    },
    Answered {
        id: String,
        sha: String,
        ok: bool,
        text: String,
        at: DateTime<Utc>,
    },
}

impl MergeState {
    fn at(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::None => None,
            Self::Requested { since, .. } => Some(*since),
            Self::Answered { at, .. } => Some(*at),
        }
    }
}

/// The terminal end of the PR's merge lifecycle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PrEnded {
    pub sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_review: Option<String>,
    /// The reviews this attempt recorded before it ended, kept so each reviewer's own end is
    /// still due after the terminal merge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recorded_reviews: Vec<ReviewPost>,
    /// The PR was closed without a merge: GitHub showed it (`pr.state`), or `merge.done`
    /// names no commit. False, as in every state written before the field, is a merge.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
    pub at: DateTime<Utc>,
    /// Who sent its last READY, and the lead of that READY: the writer, where a lead wrote the PR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// Who asked for the merge; `None` for one made outside the fleet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_by: Option<String>,
    /// What reviewers said of it too late to hold the merge (#2830): one entry per agent, sha and
    /// kind, the newest `LATE_KEPT`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub late: Vec<LatePost>,
}

/// How many late posts an ended PR keeps.
const LATE_KEPT: usize = 20;

/// A review or a CHANGES that came when the PR was merged already.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LatePost {
    pub sha: String,
    pub by: String,
    pub word: LateWord,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LateWord {
    Review { findings: u64 },
    Changes,
}

impl PrEnded {
    /// How `open` ended; `by` asked for the merge. A CHANGES that stands at the merged sha came
    /// after the merge was issued, or was passed over outside the fleet: it is kept as late.
    fn of(
        mut open: Box<OpenPr>,
        sha: String,
        closed: bool,
        by: Option<String>,
        at: DateTime<Utc>,
    ) -> Self {
        remember_review(&mut open);
        let (ready_by, lead) = match (&open.ready, lead_ready(&open)) {
            (Some(r), _) => (Some(r.worker.clone()), r.lead.clone()),
            (None, Some((_, _, who))) => (Some(who.to_string()), Some(who.to_string())),
            (None, None) => (None, None),
        };
        let stands =
            matches!(&open.verdict, VerdictState::Changes { sha: s, .. } if same_sha(s, &sha));
        let late = match stands && !closed {
            true => open.open_changes(),
            false => Vec::new(),
        };
        let late = late.into_iter().map(|(by, at)| LatePost {
            sha: sha.clone(),
            by: by.to_string(),
            word: LateWord::Changes,
            at,
        });
        Self {
            late: late.collect(),
            sha,
            commit: None,
            skip_review: None,
            recorded_reviews: open.recorded_reviews,
            closed,
            at,
            ready_by,
            lead,
            merged_by: by.filter(|_| !closed),
        }
    }

    fn keep_late(&mut self, post: LatePost) {
        let kind = std::mem::discriminant(&post.word);
        self.late.retain(|p| {
            !(p.by == post.by
                && same_sha(&p.sha, &post.sha)
                && std::mem::discriminant(&p.word) == kind)
        });
        self.late.push(post);
        let over = self.late.len().saturating_sub(LATE_KEPT);
        self.late.drain(..over);
    }
}

/// The lifecycle input one folded event carries. Side-effecting code never writes the state;
/// it writes protocol events, and the fold maps them to this enum.
#[derive(Debug, Clone, PartialEq)]
pub enum PrEvent {
    Ready {
        worker: String,
        sha: Option<String>,
        implementer_candidate: bool,
        profile: Option<String>,
        repo: Option<String>,
        lead: Option<String>,
        at: DateTime<Utc>,
        /// The writers of the PR's posted reviews that are not up (#1386,
        /// `State::gone_reviewers`).
        gone: Vec<String>,
    },
    /// `new` carries on `old`'s work: its handoff's replacement or, once `old` is gone, the
    /// agent its task was given to that told READY (#1586).
    ImplementerReplaced {
        old: String,
        new: String,
        profile: Option<String>,
        repo: Option<String>,
        lead: Option<String>,
        /// The writers of the PR's posted reviews that are not up (#1386,
        /// `State::gone_reviewers`).
        gone: Vec<String>,
    },
    /// A lead or the root is this PR's author (#1265): it sent a READY tell on it or, with
    /// `replaces`, a handoff put it in the place of such an author.
    LeadAuthor {
        agent: String,
        replaces: Option<String>,
    },
    ReviewerSpawn {
        id: String,
        worker: String,
        sha: String,
        task: String,
        reviewer: String,
        at: DateTime<Utc>,
    },
    ReviewerSpawnResult {
        spawn: String,
        ok: bool,
        /// The id the host's answer names: the agent that actually runs, which a post is
        /// judged against (#883). Empty when the answer names none.
        agent: String,
        error: Option<String>,
        at: DateTime<Utc>,
    },
    ReviewPosted {
        sha: String,
        findings: u64,
        by: String,
        at: DateTime<Utc>,
    },
    /// A lead or the root named the PR's reviewer (#1265); the fold checked the writer's rank.
    ReviewerNamed {
        reviewer: String,
        by: String,
        at: DateTime<Utc>,
    },
    /// A host handed the due sha to the standing reviewer (#454).
    ReviewerHandoff {
        sha: String,
        reviewer: String,
        spawn: String,
        task: String,
        at: DateTime<Utc>,
    },
    Verdict {
        sha: String,
        verdict: crate::event::Verdict,
        by: String,
        refused: Option<String>,
        /// The writer is the root or a reviewer made for the PR: its READY lifts a veto at its sha.
        lifts_veto: bool,
        /// The writers of open CHANGES that are holds against this writer (#1377,
        /// `State::held_against`): `lifts_veto` does not reach theirs.
        held: Vec<String>,
        at: DateTime<Utc>,
        at_head: Option<bool>,
    },
    MergeRequested {
        id: String,
        sha: String,
        host: String,
        by: String,
        at: DateTime<Utc>,
    },
    MergeResult {
        id: String,
        ok: bool,
        text: String,
        at: DateTime<Utc>,
    },
    MergeDone {
        sha: String,
        commit: Option<String>,
        skip_review: Option<String>,
        /// Who asked for the merge, when an agent did.
        by: Option<String>,
        at: DateTime<Utc>,
    },
    /// A `pr.state`: how GitHub shows the PR. Only merged and closed move the lifecycle.
    Observed {
        phase: crate::event::PrPhase,
        head: Option<String>,
        /// Who asked the fleet for the merge it shows, if anybody did.
        by: Option<String>,
        at: DateTime<Utc>,
    },
    /// A borrowed-tree reviewer stopped on a HEAD mismatch: the attempt failed, and once per
    /// sha the lifecycle owes a new attempt in the light form (#713).
    ReviewerMismatch {
        by: String,
        at: DateTime<Utc>,
    },
    ReviewerTaskClosed {
        task: String,
        at: DateTime<Utc>,
    },
    ReviewerRetired {
        agent: String,
        at: DateTime<Utc>,
    },
    ReviewerDown {
        agent: String,
        at: DateTime<Utc>,
    },
    ReviewerAssigned {
        task: String,
        agent: String,
        /// The agent this assignee's spawn replaces, when it is a handoff replacement.
        replaces: Option<String>,
        at: DateTime<Utc>,
    },
    ReviewerUp {
        agent: String,
    },
}

/// The sha form the CLI prints: eight hex digits, or the whole string when it is shorter.
pub(crate) fn short_sha(s: &str) -> &str {
    s.char_indices().nth(8).map_or(s, |(end, _)| &s[..end])
}

/// Whether two sha strings name the same commit, allowing the short sha a reviewer spawn
/// carries to match the READY's full sha.
pub(crate) fn same_sha(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    a.starts_with(&b) || b.starts_with(&a)
}

fn review_matches(review: &ReviewState, sha: &str) -> bool {
    review.sha().is_some_and(|s| same_sha(s, sha))
}

/// How an agent wrote a PR. Who may review, be named or give a verdict asks `author` and names
/// the kinds it refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Author {
    /// The bound implementer, or one before it: a handoff predecessor is still an implementer of
    /// the same work, never newly independent of it.
    Implementer,
    /// A lead or the root that told READY (#1265), or replaced the agent that did. Only with no
    /// implementer bound: with one, a lead's READY tell only passes the work on.
    Lead,
    /// It wrote a READY and is not bound: a plain worker, or anybody while nobody is bound. It
    /// cannot be named the reviewer; its verdict is judged like another agent's.
    Ready,
}

/// How `agent` is an author of the PR, or `None`.
pub(crate) fn author(open: &OpenPr, agent: &str) -> Option<Author> {
    let is = |a: &String| a == agent;
    if open.implementer.iter().any(is) || open.implementer_predecessors.iter().any(is) {
        return Some(Author::Implementer);
    }
    if open.implementer.is_none() && open.lead_authors.iter().any(is) {
        return Some(Author::Lead);
    }
    let told = |r: &ReadyEvidence| {
        is(&r.worker) && (r.implementer_candidate || open.implementer.is_none())
    };
    (open.ready.iter().any(|r| is(&r.worker)) || open.ready_evidence.iter().any(told))
        .then_some(Author::Ready)
}

/// Whether `reviewer` is independent of the work `worker` delivered.
pub(crate) fn independent_reviewer(open: &OpenPr, reviewer: &str, worker: &str) -> bool {
    reviewer != worker && author(open, reviewer) != Some(Author::Implementer)
}

/// Whether `agent` is the PR's author as a lead or the root.
pub(crate) fn lead_author(open: &OpenPr, agent: &str) -> bool {
    author(open, agent) == Some(Author::Lead)
}

/// The newest READY, with its sha, that an author told as a lead or the root: such a READY
/// binds no implementer and opens no review attempt, so a named reviewer's post rests on it
/// (#1451). `None` with an implementer bound. The last of the three is who told it.
pub(crate) fn lead_ready(open: &OpenPr) -> Option<(&str, DateTime<Utc>, &str)> {
    open.ready_evidence
        .iter()
        .filter(|r| lead_author(open, &r.worker))
        .filter_map(|r| r.sha.as_deref().map(|sha| (sha, r.at, r.worker.as_str())))
        .max_by_key(|(_, at, _)| *at)
}

/// Why a lead that is the author of `key` gives no verdict on it.
pub(crate) fn lead_author_refusal(key: &str, agent: &str) -> String {
    format!(
        "{agent} is {key}'s author: it sent the READY tell on it, or replaced the agent that did; its reviewer, or a lead or the root that did not write it, may give the verdict"
    )
}

/// Why `reviewer` cannot be this PR's named reviewer: it is an author of any kind, or the one
/// naming it. `None` when it can.
pub(crate) fn naming_refused(open: &OpenPr, reviewer: &str, by: &str) -> Option<String> {
    if reviewer == by {
        return Some(format!("{by} cannot name itself the reviewer"));
    }
    author(open, reviewer).map(|_| format!("{reviewer} is the PR's author"))
}

/// What makes `agent`'s refused review or verdict at `sha` count, to end the refusal with
/// (#1268): the command that names it the PR's reviewer or, when it is already named, the READY
/// that is missing. Empty when it can never be the reviewer: it is the PR's author.
pub(crate) fn naming_hint(
    open: Option<&OpenPr>,
    repo: &str,
    pr: u64,
    sha: &str,
    agent: &str,
) -> String {
    if open.is_some_and(|o| naming_refused(o, agent, "").is_some()) {
        return String::new();
    }
    let named = open
        .and_then(|o| o.named_reviewer.as_ref())
        .is_some_and(|n| n.reviewer == agent);
    if !named {
        return format!(
            "; to make {agent} the reviewer, a lead or the root runs `agent-fleet reviewer {repo}#{pr} {agent}`, then it writes this again"
        );
    }
    let newest = open.and_then(|o| {
        let ready = o.ready.as_ref().map(|r| r.sha.as_str());
        ready.or_else(|| lead_ready(o).map(|(sha, ..)| sha))
    });
    match newest {
        Some(ready) if same_sha(ready, sha) => String::new(),
        Some(ready) => format!(
            "; {agent} is the named reviewer, but the newest READY is at {}: the implementer tells READY at {} first",
            short_sha(ready),
            short_sha(sha)
        ),
        None => format!(
            "; {agent} is the named reviewer, but no READY is logged: the implementer tells READY at {} first",
            short_sha(sha)
        ),
    }
}

/// Whose review a verdict at `sha` by `writer` rests on when it is not the writer's own: the newest
/// one logged there by an agent that is not the PR's author, and its findings (#1268).
pub(crate) fn carried_review<'a>(
    open: &'a OpenPr,
    sha: &str,
    writer: &str,
) -> Option<(&'a str, u64)> {
    let reviewed = match &open.review {
        ReviewState::Reviewed {
            sha: at_sha,
            findings,
            by,
            at,
        } if same_sha(at_sha, sha) => Some((by.as_str(), *findings, *at)),
        _ => None,
    };
    let (by, findings, _) = open
        .review_posts
        .iter()
        .filter(|p| same_sha(&p.sha, sha))
        .map(|p| (p.by.as_str(), p.findings, p.at))
        .chain(reviewed)
        .filter(|(by, ..)| naming_refused(open, by, "").is_none())
        .max_by_key(|(_, _, at)| *at)?;
    (by != writer).then_some((by, findings))
}

/// A post of the named reviewer at the due sha, written after the READY that made it due,
/// settles the review whatever the host spawned (#1265). Named after another's review settled
/// that sha, its post written after the naming replaces that review (#1493). The naming is
/// checked again here: the implementer may have been bound after it.
fn settle_named(open: &mut OpenPr) {
    let Some(named) = open.named_reviewer.clone() else {
        return;
    };
    let (sha, since) = match (&open.review, lead_ready(open)) {
        (
            ReviewState::Due { sha, since, .. }
            | ReviewState::Requested { sha, since, .. }
            | ReviewState::Running { sha, since, .. }
            | ReviewState::Gone { sha, at: since, .. },
            _,
        ) => (sha.clone(), *since),
        // A lead's PR has no attempt: its READY is what the named reviewer answers.
        (ReviewState::Reviewed { sha: at, by, .. }, Some((sha, since, _)))
            if !(same_sha(at, sha) && *by == named.reviewer) =>
        {
            (sha.to_string(), since)
        }
        (ReviewState::NotRequired, Some((sha, since, _))) => (sha.to_string(), since),
        (ReviewState::Reviewed { sha, by, at, .. }, None)
            if *by != named.reviewer && named.at > *at =>
        {
            (sha.clone(), named.at)
        }
        _ => return,
    };
    let mut ready_at = open.ready.as_ref().map_or(since, |r| r.at);
    // Over a settled review, only a post the naming asked for counts.
    if matches!(open.review, ReviewState::Reviewed { .. }) {
        ready_at = ready_at.max(since);
    }
    if naming_refused(open, &named.reviewer, &named.by).is_some() {
        return;
    }
    let post = open
        .review_posts
        .iter()
        .find(|p| p.by == named.reviewer && same_sha(&p.sha, &sha) && p.at >= ready_at)
        .cloned();
    if let Some(post) = post {
        open.review = ReviewState::Reviewed {
            sha: post.sha,
            findings: post.findings,
            by: post.by,
            at: post.at,
        };
        remember_review(open);
    }
}

/// Promote a folded post only when the running review attempt proves both the writer and that
/// the post belongs to this attempt. `since` is the attempt's spawn request or handoff time, so
/// a spooled post of a prior same-sha attempt cannot satisfy a later one.
fn settle_review(open: &mut OpenPr) {
    settle_named(open);
    let ReviewState::Running {
        sha,
        worker,
        reviewer,
        since,
        ..
    } = &open.review
    else {
        return;
    };
    let post = independent_reviewer(open, reviewer, worker)
        .then(|| {
            open.review_posts
                .iter()
                .find(|post| post.by == *reviewer && same_sha(&post.sha, sha) && post.at >= *since)
        })
        .flatten();
    if let Some(post) = post.cloned() {
        open.review = ReviewState::Reviewed {
            sha: post.sha.clone(),
            findings: post.findings,
            by: post.by.clone(),
            at: post.at,
        };
        remember_review(open);
    }
}

impl OpenPr {
    /// Whether `agent` reviewed `sha`: a posted review, or a verdict that counts. Not the same as
    /// `Asked::answered`, which says that no merge waits for it: one that says it does not review
    /// has answered too.
    pub(crate) fn reviewed_by(&self, agent: &str, sha: &str) -> bool {
        let mut posts = self.recorded_reviews.iter().chain(&self.review_posts);
        let verdict = match &self.verdict {
            VerdictState::Ready { sha: at, by, .. } | VerdictState::Changes { sha: at, by, .. } => {
                same_sha(at, sha) && (by == agent || self.other_changes.contains_key(agent))
            }
            VerdictState::None | VerdictState::Refused { .. } => false,
        };
        verdict || posts.any(|p| p.by == agent && same_sha(&p.sha, sha))
    }

    /// Whether a CHANGES waits for its fix: the kept verdict is one at the READY's sha, or was
    /// written since that READY at what was the live head, which no READY names yet. One from
    /// before the READY of another sha is answered by that READY; one at an old sha says nothing.
    pub fn changes_stand(&self) -> bool {
        self.changes_stand_at(self.ready.as_ref().map(|r| (r.sha.as_str(), r.at)))
    }

    /// `changes_stand` against a READY of this sha and time.
    pub(crate) fn changes_stand_at(&self, ready: Option<(&str, DateTime<Utc>)>) -> bool {
        match (&self.verdict, ready) {
            (
                VerdictState::Changes {
                    sha, at, at_head, ..
                },
                Some((ready, since)),
            ) => same_sha(sha, ready) || (*at > since && *at_head == Some(true)),
            (VerdictState::Changes { .. }, None) => true,
            _ => false,
        }
    }

    /// Every open CHANGES and when it was written: the kept one first, then `other_changes`.
    /// Empty unless the kept verdict is CHANGES.
    pub fn open_changes(&self) -> Vec<(&str, DateTime<Utc>)> {
        let VerdictState::Changes { by, at, .. } = &self.verdict else {
            return Vec::new();
        };
        std::iter::once((by.as_str(), *at))
            .chain(self.other_changes.iter().map(|(by, at)| (by.as_str(), *at)))
            .collect()
    }
}

/// The newest READY's sha and time: the implementer's, else a lead's own.
pub(crate) fn newest_ready(open: &OpenPr) -> Option<(String, DateTime<Utc>)> {
    match &open.ready {
        Some(r) => Some((r.sha.clone(), r.at)),
        None => lead_ready(open).map(|(sha, at, _)| (sha.to_string(), at)),
    }
}

/// Brings `OpenPr::asked` up to the review state and the standing naming (#2830).
fn note_asked(open: &mut OpenPr) {
    let Some((sha, ready_at)) = newest_ready(open) else {
        return;
    };
    open.asked.retain(|a| same_sha(&a.sha, &sha));
    let attempt = match &open.review {
        ReviewState::Requested {
            sha: at,
            reviewer,
            since,
            ..
        }
        | ReviewState::Running {
            sha: at,
            reviewer,
            since,
            ..
        } if same_sha(at, &sha) => Some((reviewer.clone(), *since)),
        _ => None,
    };
    let named = (open.named_reviewer.as_ref())
        .filter(|n| naming_refused(open, &n.reviewer, &n.by).is_none())
        .map(|n| (n.reviewer.clone(), n.at.max(ready_at)));
    for (agent, at) in [attempt, named].into_iter().flatten() {
        ask(open, &sha, &agent, at);
    }
}

/// `agent` is asked at `sha`, once; what it said before is an answer too.
fn ask(open: &mut OpenPr, sha: &str, agent: &str, at: DateTime<Utc>) {
    if open.asked.iter().any(|a| a.agent == agent) {
        return;
    }
    let mut asked = Asked {
        sha: sha.to_ascii_lowercase(),
        agent: agent.to_string(),
        at,
        said: Vec::new(),
    };
    let posts = open.recorded_reviews.iter().chain(&open.review_posts);
    for post in posts.filter(|p| p.by == agent) {
        asked.says(&post.sha);
    }
    match &open.verdict {
        VerdictState::Ready { sha, by, .. }
        | VerdictState::Changes { sha, by, .. }
        | VerdictState::Refused { sha, by, .. }
            if by == agent || open.other_changes.contains_key(agent) =>
        {
            asked.says(sha)
        }
        _ => {}
    }
    open.asked.push(asked);
    let over = open.asked.len().saturating_sub(ASKED_KEPT);
    open.asked.drain(..over);
}

/// `by` gave a review or a verdict at `sha`.
fn answers(open: &mut OpenPr, by: &str, sha: &str) {
    if let Some(asked) = open.asked.iter_mut().find(|a| a.agent == by) {
        asked.says(sha);
    }
}

/// Keep a `Reviewed` state among the attempt's recorded reviews, once.
fn remember_review(open: &mut OpenPr) {
    let ReviewState::Reviewed {
        sha,
        findings,
        by,
        at,
    } = &open.review
    else {
        return;
    };
    if !open
        .recorded_reviews
        .iter()
        .any(|post| post.by == *by && same_sha(&post.sha, sha) && post.at == *at)
    {
        open.recorded_reviews.push(ReviewPost {
            sha: sha.clone(),
            findings: *findings,
            by: by.clone(),
            at: *at,
        });
    }
}

fn implementer_refusal(key: &str, worker: &str) -> String {
    format!("{worker} is {key}'s implementer; the lead or the root may give the verdict")
}

/// Refuses the kept READY verdict of `worker`, which has just become an author of the PR.
fn refuse_verdict(verdict: &mut VerdictState, worker: &str, why: String) {
    match verdict.clone() {
        VerdictState::Ready {
            sha,
            by,
            at,
            at_head,
        } if by == worker => {
            *verdict = VerdictState::Refused {
                sha,
                why,
                by,
                at,
                at_head,
            };
        }
        VerdictState::Refused {
            sha,
            by,
            at,
            at_head,
            ..
        } if by == worker => {
            *verdict = VerdictState::Refused {
                sha,
                why,
                by,
                at,
                at_head,
            };
        }
        _ => {}
    }
}

/// An accepted verdict, kept or incoming, as the transition table reads it.
struct Judged<'a> {
    sha: &'a str,
    at: DateTime<Utc>,
    /// The hub's observation: was `sha` the live head. `None`: it could not look.
    at_head: Option<bool>,
}

/// The one transition table of the kept verdict: whether `new` replaces `kept`. `ready` is the
/// newest READY, the head's stand-in only where the hub could not observe the live one. A
/// kept CHANGES and a verdict at its sha are `same_sha_changes`' instead. `changes`: `new` is a
/// CHANGES, which at the kept sha is never dropped for its time (#2852): its writer's clock may
/// be behind, so the order of the log counts.
fn verdict_replaces(kept: &Judged, new: &Judged, changes: bool, ready: Option<&Ready>) -> bool {
    if changes && same_sha(kept.sha, new.sha) {
        return true;
    }
    if new.at < kept.at {
        return false;
    }
    let named_by_ready = |sha: &str| ready.is_some_and(|r| same_sha(sha, &r.sha));
    match (same_sha(kept.sha, new.sha), new.at_head) {
        (true, _) => true,
        (false, Some(true)) => true,
        (false, Some(false)) => false,
        // Unobserved: it must not erase a verdict at the live head or at the newest READY's
        // sha, unless it names a READY that moved the head after that verdict.
        (false, None) if kept.at_head == Some(true) => {
            named_by_ready(new.sha) && ready.is_some_and(|r| r.at > kept.at)
        }
        (false, None) => named_by_ready(new.sha) || !named_by_ready(kept.sha),
    }
}

/// A verdict at the sha of a kept CHANGES (#1377). Every writer's CHANGES stays open, the
/// newest one kept and the others in `other_changes`. A READY removes, of those written no
/// later than it, its writer's own and, with `lifts_veto`, every one `held` does not name. The
/// kept verdict turns READY once none is left. The events stay in the log.
fn same_sha_changes(
    open: &mut OpenPr,
    verdict: crate::event::Verdict,
    by: &str,
    at: DateTime<Utc>,
    at_head: Option<bool>,
    lifts_veto: bool,
    held: &[String],
) {
    let VerdictState::Changes {
        sha,
        by: kept_by,
        at: kept_at,
        at_head: kept_head,
    } = open.verdict.clone()
    else {
        return;
    };
    // An unobserved second verdict at the same sha keeps what was seen of the head, unless a
    // READY has moved it since.
    let seen = if at >= kept_at && open.ready.as_ref().is_none_or(|r| r.at <= kept_at) {
        at_head.or(kept_head)
    } else {
        kept_head
    };
    let mut changes = std::mem::take(&mut open.other_changes);
    changes.insert(kept_by, kept_at);
    match verdict {
        crate::event::Verdict::Changes => {
            let newest = changes.entry(by.to_string()).or_insert(at);
            *newest = (*newest).max(at);
        }
        crate::event::Verdict::Ready => changes.retain(|writer, written| {
            *written > at || !(writer == by || (lifts_veto && !held.contains(writer)))
        }),
    }
    let newest = changes
        .iter()
        .max_by_key(|(writer, written)| (**written, writer.as_str() == by))
        .map(|(writer, written)| (writer.clone(), *written));
    open.verdict = match newest {
        Some((writer, written)) => {
            changes.remove(&writer);
            VerdictState::Changes {
                sha,
                by: writer,
                at: written,
                at_head: seen,
            }
        }
        None => VerdictState::Ready {
            sha,
            by: by.to_string(),
            at,
            at_head: seen,
        },
    };
    open.other_changes = changes;
}

fn apply_ready(open: &mut OpenPr, key: &str, evidence: &ReadyEvidence, gone: &[String]) {
    let mut bound = false;
    if open.implementer.is_none() && evidence.implementer_candidate {
        open.implementer = Some(evidence.worker.clone());
        bound = true;
    }
    if open.implementer.as_deref() == Some(evidence.worker.as_str()) {
        let newer = open.ready.as_ref().is_none_or(|r| r.at <= evidence.at);
        if let (Some(sha), true) = (&evidence.sha, newer) {
            let sha = sha.to_ascii_lowercase();
            let moved = open.ready.as_ref().is_none_or(|r| !same_sha(&r.sha, &sha));
            if open.rounds == 0 || (moved && open.changes_stand()) {
                open.rounds += 1;
            }
            open.ready = Some(Ready {
                sha: sha.clone(),
                worker: evidence.worker.clone(),
                profile: evidence.profile.clone(),
                repo: evidence.repo.clone(),
                lead: evidence.lead.clone(),
                at: evidence.at,
                told: Some(ToldSince::Nothing),
            });
            // #1386: a sha with a posted independent review owes no other while its verdict
            // stands or its writer is up to give one. Back from another sha, or after a
            // later attempt that posted nothing, that review stands again.
            let post = posted_review(open, &sha, &evidence.worker, gone);
            let settled = post.is_some();
            if let Some(post) = post {
                let stands = review_matches(&open.review, &sha)
                    && matches!(
                        open.review,
                        ReviewState::Requested { .. }
                            | ReviewState::Running { .. }
                            | ReviewState::Reviewed { .. }
                    );
                if !stands {
                    remember_review(open);
                    open.review = ReviewState::Reviewed {
                        sha: post.sha,
                        findings: post.findings,
                        by: post.by,
                        at: post.at,
                    };
                }
            }
            let reopen = !settled
                && match &open.review {
                    ReviewState::NotRequired
                    | ReviewState::Reviewed { .. }
                    | ReviewState::Gone { .. } => true,
                    ReviewState::Due { .. }
                    | ReviewState::Requested { .. }
                    | ReviewState::Running { .. } => {
                        !(review_matches(&open.review, &sha)
                            && open.review.worker() == Some(evidence.worker.as_str()))
                    }
                };
            if reopen {
                remember_review(open);
                match &open.review {
                    ReviewState::Requested { reviewer: r, .. }
                    | ReviewState::Running { reviewer: r, .. }
                    | ReviewState::Reviewed { by: r, .. } => open.last_reviewer = Some(r.clone()),
                    ReviewState::Gone { .. } => open.last_reviewer = None,
                    ReviewState::NotRequired | ReviewState::Due { .. } => {}
                }
                open.review_posts.retain(|post| post.at >= evidence.at);
                open.review = ReviewState::Due {
                    sha,
                    worker: evidence.worker.clone(),
                    since: evidence.at,
                };
            }
        }
    }
    if bound {
        let why = implementer_refusal(key, &evidence.worker);
        refuse_verdict(&mut open.verdict, &evidence.worker, why);
    }
}

/// The newest independent review posted at `sha` that settles it: any when an accepted verdict
/// stands at `sha`, else one whose writer is not `gone`.
fn posted_review(open: &OpenPr, sha: &str, worker: &str, gone: &[String]) -> Option<ReviewPost> {
    let judged = open
        .verdict
        .accepted()
        .is_some_and(|(at_sha, ..)| same_sha(at_sha, sha));
    let current = match &open.review {
        ReviewState::Reviewed {
            sha,
            findings,
            by,
            at,
        } => Some(ReviewPost {
            sha: sha.clone(),
            findings: *findings,
            by: by.clone(),
            at: *at,
        }),
        _ => None,
    };
    open.recorded_reviews
        .iter()
        .cloned()
        .chain(current)
        .filter(|p| same_sha(&p.sha, sha) && independent_reviewer(open, &p.by, worker))
        .filter(|p| judged || !gone.contains(&p.by))
        .max_by_key(|p| p.at)
}

/// Whether the open attempt holds a READY, verdict or merge request written after `at`.
fn newer_than(open: &OpenPr, at: DateTime<Utc>) -> bool {
    [
        open.ready.as_ref().map(|ready| ready.at),
        open.verdict.at(),
        open.merge.at(),
    ]
    .into_iter()
    .flatten()
    .any(|evidence_at| evidence_at > at)
}

/// The one transition table. A move it does not list returns the state unchanged; `Ended`
/// refuses every event written for the ended PR attempt, and a merged one refuses all.
pub fn next(key: &str, state: &PrLifecycle, event: &PrEvent) -> PrLifecycle {
    let mut state = state.clone();
    // A close ends the attempt it was written for, not every later use of the same PR number. A
    // READY written after it is the reopened PR's new attempt; spooled evidence written before it
    // stays terminal evidence of the old one. A merge is for good.
    if let PrLifecycle::Ended(ended) = &state {
        match event {
            PrEvent::Ready {
                sha: Some(_), at, ..
            } if ended.closed && at > &ended.at => {
                state = PrLifecycle::Open(Box::new(OpenPr {
                    recorded_reviews: ended.recorded_reviews.clone(),
                    ..OpenPr::default()
                }));
            }
            // Reopened and merged with no READY in between.
            PrEvent::MergeDone {
                commit: Some(_),
                by,
                ..
            }
            | PrEvent::Observed {
                phase: crate::event::PrPhase::Merged,
                by,
                ..
            } if ended.closed => {
                let mut merged = ended.clone();
                merged.closed = false;
                merged.merged_by = by.clone();
                return PrLifecycle::Ended(merged);
            }
            // The tick may see the merge before the word of who made it.
            PrEvent::MergeDone { by: Some(by), .. }
                if !ended.closed && ended.merged_by.is_none() =>
            {
                let mut merged = ended.clone();
                merged.merged_by = Some(by.clone());
                return PrLifecycle::Ended(merged);
            }
            // Too late to hold the merge, and not lost (#2830).
            PrEvent::ReviewPosted {
                sha,
                findings,
                by,
                at,
            } if !ended.closed => {
                let mut merged = ended.clone();
                merged.keep_late(LatePost {
                    sha: sha.to_ascii_lowercase(),
                    by: by.clone(),
                    word: LateWord::Review {
                        findings: *findings,
                    },
                    at: *at,
                });
                return PrLifecycle::Ended(merged);
            }
            PrEvent::Verdict {
                sha,
                verdict: crate::event::Verdict::Changes,
                by,
                at,
                ..
            } if !ended.closed => {
                let mut merged = ended.clone();
                merged.keep_late(LatePost {
                    sha: sha.to_ascii_lowercase(),
                    by: by.clone(),
                    word: LateWord::Changes,
                    at: *at,
                });
                return PrLifecycle::Ended(merged);
            }
            _ => return state,
        }
    }
    let PrLifecycle::Open(open) = &state else {
        return state;
    };
    let mut open = open.clone();
    match event {
        PrEvent::Ready {
            worker,
            sha,
            implementer_candidate,
            profile,
            repo,
            lead,
            at,
            gone,
        } => {
            let evidence = ReadyEvidence {
                worker: worker.clone(),
                sha: sha.as_ref().map(|sha| sha.to_ascii_lowercase()),
                implementer_candidate: *implementer_candidate,
                profile: profile.clone(),
                repo: repo.clone(),
                lead: lead.clone(),
                at: *at,
            };
            if let Some(kept) = open
                .ready_evidence
                .iter_mut()
                .find(|kept| kept.worker == evidence.worker)
            {
                if evidence.at >= kept.at {
                    *kept = evidence.clone();
                }
            } else {
                open.ready_evidence.push(evidence.clone());
            }
            apply_ready(open.as_mut(), key, &evidence, gone);
        }
        PrEvent::ImplementerReplaced {
            old,
            new,
            profile,
            repo,
            lead,
            gone,
        } => {
            let active_reviewer = open.review.active_reviewer().map(str::to_string);
            if open.implementer.as_deref() == Some(old.as_str())
                && new != old
                && !open.implementer_predecessors.contains(new)
                && active_reviewer.as_deref() != Some(new.as_str())
            {
                open.implementer = Some(new.clone());
                if !open.implementer_predecessors.contains(old) {
                    open.implementer_predecessors.insert(0, old.clone());
                }
                if let Some(ready) = &mut open.ready
                    && ready.worker == *old
                {
                    ready.worker = new.clone();
                    ready.profile = profile.clone();
                    ready.repo = repo.clone();
                    ready.lead = lead.clone();
                }
                match &mut open.review {
                    ReviewState::Due { worker, .. }
                    | ReviewState::Requested { worker, .. }
                    | ReviewState::Running { worker, .. }
                        if worker == old =>
                    {
                        *worker = new.clone();
                    }
                    _ => {}
                }
                if let Some(evidence) = open
                    .ready_evidence
                    .iter()
                    .filter(|evidence| evidence.worker == *new)
                    .max_by_key(|evidence| evidence.at)
                    .cloned()
                {
                    let mut evidence = evidence;
                    if evidence.profile.is_none() {
                        evidence.profile = profile.clone();
                    }
                    if evidence.repo.is_none() {
                        evidence.repo = repo.clone();
                    }
                    if evidence.lead.is_none() {
                        evidence.lead = lead.clone();
                    }
                    apply_ready(open.as_mut(), key, &evidence, gone);
                    // What was told between that READY and now was not counted for it.
                    if let Some(ready) = open.ready.as_mut().filter(|r| r.at == evidence.at) {
                        ready.told = None;
                    }
                }
                refuse_verdict(&mut open.verdict, new, implementer_refusal(key, new));
            }
        }
        PrEvent::LeadAuthor { agent, replaces } => {
            // A bound implementer is the author; a replacement takes over only from one.
            let takes_over = replaces
                .as_deref()
                .is_none_or(|old| lead_author(&open, old));
            if open.implementer.is_none() && takes_over && !open.lead_authors.contains(agent) {
                open.lead_authors.push(agent.clone());
                // A replacement carries the author's work on, so its earlier READY falls. A lead
                // that sends a tell after its own verdict keeps that one.
                if replaces.is_some() {
                    refuse_verdict(&mut open.verdict, agent, lead_author_refusal(key, agent));
                }
            }
        }
        PrEvent::ReviewerSpawn {
            id,
            worker,
            sha,
            task,
            reviewer,
            at,
        } => {
            let sha = sha.to_ascii_lowercase();
            let conflicts = open
                .review
                .sha()
                .is_some_and(|current| !same_sha(current, &sha));
            let worker_matches = match &open.review {
                ReviewState::Due {
                    worker: current,
                    since,
                    ..
                } => current == worker && at >= since,
                _ => false,
            };
            let ready_allows = open
                .ready
                .as_ref()
                .is_some_and(|ready| ready.worker == *worker && same_sha(&ready.sha, &sha));
            // Its sha may be settled already by a named reviewer's post: this one reads all the same.
            if ready_allows && independent_reviewer(&open, reviewer, worker) {
                ask(&mut open, &sha, reviewer, *at);
            }
            if independent_reviewer(&open, reviewer, worker)
                && worker_matches
                && ready_allows
                && !conflicts
                && matches!(open.review, ReviewState::Due { .. })
            {
                open.review = ReviewState::Requested {
                    sha,
                    worker: worker.clone(),
                    spawn: id.clone(),
                    task: task.clone(),
                    reviewer: reviewer.clone(),
                    since: *at,
                    down_since: None,
                };
            }
        }
        PrEvent::ReviewerSpawnResult {
            spawn,
            ok,
            agent,
            error,
            at,
        } => match open.review.clone() {
            ReviewState::Requested {
                sha,
                worker,
                spawn: id,
                task,
                reviewer,
                since,
                down_since,
            } if id == *spawn => {
                open.review = if *ok {
                    // The answer names who ran, not who the request named (#883).
                    let reviewer = if crate::event::is_agent_id(agent)
                        && independent_reviewer(&open, agent, &worker)
                    {
                        if *agent != reviewer {
                            open.asked.retain(|a| a.agent != reviewer);
                        }
                        agent.clone()
                    } else {
                        reviewer
                    };
                    ReviewState::Running {
                        sha,
                        worker,
                        spawn: id,
                        task,
                        reviewer,
                        since,
                        down_since,
                    }
                } else {
                    ReviewState::Gone {
                        sha,
                        why: format!(
                            "its spawn failed{}",
                            error
                                .as_deref()
                                .map(|e| format!(": {e}"))
                                .unwrap_or_default()
                        ),
                        at: *at,
                    }
                };
            }
            ReviewState::Running {
                sha,
                worker,
                spawn: id,
                task,
                reviewer,
                since,
                down_since,
            } if id == *spawn && !*ok => {
                open.review = ReviewState::Gone {
                    sha,
                    why: format!(
                        "its spawn failed{}",
                        error
                            .as_deref()
                            .map(|e| format!(": {e}"))
                            .unwrap_or_default()
                    ),
                    at: *at,
                };
                let _ = (worker, task, reviewer, since, down_since);
            }
            _ => {}
        },
        PrEvent::ReviewPosted {
            sha,
            findings,
            by,
            at,
        } => {
            let sha = sha.to_ascii_lowercase();
            answers(&mut open, by, &sha);
            open.review_posts.push(ReviewPost {
                sha,
                findings: *findings,
                by: by.clone(),
                at: *at,
            });
        }
        PrEvent::Verdict {
            sha,
            verdict,
            by,
            refused,
            lifts_veto,
            held,
            at,
            at_head,
        } => {
            let sha = sha.to_ascii_lowercase();
            answers(&mut open, by, &sha);
            if let Some(why) = refused {
                if open.verdict.accepted().is_none()
                    && open.verdict.refused_at().is_none_or(|since| since <= *at)
                {
                    open.verdict = VerdictState::Refused {
                        sha,
                        by: by.clone(),
                        why: why.clone(),
                        at: *at,
                        at_head: *at_head,
                    };
                }
            } else if matches!(&open.verdict, VerdictState::Changes { sha: kept, .. } if same_sha(&sha, kept))
            {
                same_sha_changes(&mut open, *verdict, by, *at, *at_head, *lifts_veto, held);
            } else {
                let at_head = *at_head;
                let changes = matches!(verdict, crate::event::Verdict::Changes);
                // A CHANGES at the kept commit stands as of the later of the two times, so no
                // READY written before the one it overrode lifts it by folding late.
                let stands = match &open.verdict {
                    VerdictState::Ready {
                        sha: kept,
                        at: since,
                        ..
                    }
                    | VerdictState::Refused {
                        sha: kept,
                        at: since,
                        ..
                    } if changes && same_sha(&sha, kept) => (*since).max(*at),
                    _ => *at,
                };
                let replace = match &open.verdict {
                    VerdictState::None => true,
                    VerdictState::Refused {
                        sha: kept,
                        at: since,
                        ..
                    } => since <= at || (changes && same_sha(&sha, kept)),
                    VerdictState::Ready {
                        sha: kept_sha,
                        at: kept_at,
                        at_head: kept_head,
                        ..
                    }
                    | VerdictState::Changes {
                        sha: kept_sha,
                        at: kept_at,
                        at_head: kept_head,
                        ..
                    } => {
                        let kept = Judged {
                            sha: kept_sha,
                            at: *kept_at,
                            at_head: *kept_head,
                        };
                        let new = Judged {
                            sha: &sha,
                            at: *at,
                            at_head,
                        };
                        verdict_replaces(&kept, &new, changes, open.ready.as_ref())
                    }
                };
                // An unobserved second verdict at the same sha keeps what was seen of the
                // head, unless a READY has moved it since.
                let at_head = match &open.verdict {
                    VerdictState::Ready {
                        sha: kept,
                        at: since,
                        at_head: seen,
                        ..
                    } if same_sha(&sha, kept)
                        && open.ready.as_ref().is_none_or(|r| r.at <= *since) =>
                    {
                        at_head.or(*seen)
                    }
                    _ => at_head,
                };
                if replace {
                    open.other_changes.clear();
                    open.verdict = match verdict {
                        crate::event::Verdict::Ready => VerdictState::Ready {
                            sha,
                            by: by.clone(),
                            at: *at,
                            at_head,
                        },
                        crate::event::Verdict::Changes => VerdictState::Changes {
                            sha,
                            by: by.clone(),
                            at: stands,
                            at_head,
                        },
                    };
                }
            }
        }
        PrEvent::MergeRequested {
            id,
            sha,
            host,
            by,
            at,
        } => {
            if open.merge.at().is_none_or(|since| since <= *at) {
                open.merge = MergeState::Requested {
                    id: id.clone(),
                    sha: sha.clone(),
                    host: host.clone(),
                    by: by.clone(),
                    since: *at,
                };
            }
        }
        PrEvent::MergeResult { id, ok, text, at } => {
            if let MergeState::Requested {
                id: current, sha, ..
            } = &open.merge
                && current == id
            {
                open.merge = MergeState::Answered {
                    id: id.clone(),
                    sha: sha.clone(),
                    ok: *ok,
                    text: text.clone(),
                    at: *at,
                };
            }
        }
        PrEvent::MergeDone {
            sha,
            commit,
            skip_review,
            by,
            at,
        } => {
            // Terminal evidence ends only attempts that existed when it was written. A close
            // itself is terminal at any head, but a spooled `merge.done` written before this
            // open attempt's READY, verdict or merge request must not end that newer attempt.
            if newer_than(&open, *at) {
                return PrLifecycle::Open(open);
            }
            // `merge` writes no commit for a PR it found closed, not merged.
            let closed = commit.is_none();
            return PrLifecycle::Ended(PrEnded {
                commit: commit.clone(),
                skip_review: skip_review.clone(),
                ..PrEnded::of(open, sha.clone(), closed, by.clone(), *at)
            });
        }
        PrEvent::Observed {
            phase,
            head,
            by,
            at,
        } => {
            use crate::event::PrPhase;
            let closed = match phase {
                PrPhase::Open | PrPhase::Draft => return PrLifecycle::Open(open),
                // A close older than this attempt's evidence was the attempt before.
                PrPhase::Closed if newer_than(&open, *at) => return PrLifecycle::Open(open),
                PrPhase::Closed => true,
                PrPhase::Merged => false,
            };
            let ready = open.ready.as_ref().map(|r| r.sha.clone());
            let sha = head.clone().or(ready).unwrap_or_default();
            return PrLifecycle::Ended(PrEnded::of(open, sha, closed, by.clone(), *at));
        }
        PrEvent::ReviewerMismatch { by, at } => {
            // The reviewer of a borrowed-tree attempt stopped rather than reviewing the wrong
            // commit: the attempt failed, it did not finish. Once per sha the review is due
            // again — the host's re-ask is forced into the light form, so a mismatching retry
            // cannot re-arm this and a light-form stopper stays a lead's problem (#713).
            let current = match &open.review {
                ReviewState::Requested {
                    sha,
                    worker,
                    reviewer,
                    ..
                }
                | ReviewState::Running {
                    sha,
                    worker,
                    reviewer,
                    ..
                } if reviewer == by => Some((sha.clone(), worker.clone())),
                _ => None,
            };
            // That it does not review is its answer: nobody waits for it, also where a second stop
            // leaves the attempt running.
            if let Some((sha, _)) = &current {
                answers(&mut open, by, sha);
            }
            if let Some((sha, worker)) = current
                && !open.review_mismatches.iter().any(|s| same_sha(s, &sha))
            {
                open.review_mismatches.push(sha.clone());
                open.review = ReviewState::Due {
                    sha,
                    worker,
                    since: *at,
                };
            }
        }
        PrEvent::ReviewerTaskClosed { task, at } => {
            let (sha, reviewer, why) = match &open.review {
                ReviewState::Requested {
                    sha,
                    task: current,
                    reviewer,
                    ..
                }
                | ReviewState::Running {
                    sha,
                    task: current,
                    reviewer,
                    ..
                } if current == task => (
                    sha.clone(),
                    reviewer.clone(),
                    "its task is closed".to_string(),
                ),
                _ => return PrLifecycle::Open(open),
            };
            open.asked.retain(|a| a.agent != reviewer);
            open.review = ReviewState::Gone { sha, why, at: *at };
        }
        PrEvent::ReviewerNamed { reviewer, by, at } => {
            let newer = open.named_reviewer.as_ref().is_none_or(|n| n.at <= *at);
            if newer && naming_refused(&open, reviewer, by).is_none() {
                open.named_reviewer = Some(NamedReviewer {
                    reviewer: reviewer.clone(),
                    by: by.clone(),
                    at: *at,
                });
            }
        }
        PrEvent::ReviewerHandoff {
            sha,
            reviewer,
            spawn,
            task,
            at,
        } => {
            if let ReviewState::Due {
                sha: due,
                worker,
                since,
            } = &open.review
                && same_sha(due, sha)
                && at >= since
                && open.last_reviewer.as_deref() == Some(reviewer.as_str())
                && open
                    .ready
                    .as_ref()
                    .is_some_and(|r| r.worker == *worker && same_sha(&r.sha, due))
                && independent_reviewer(&open, reviewer, worker)
            {
                open.review = ReviewState::Running {
                    sha: due.clone(),
                    worker: worker.clone(),
                    spawn: spawn.clone(),
                    task: task.clone(),
                    reviewer: reviewer.clone(),
                    since: *at,
                    down_since: None,
                };
            }
        }
        PrEvent::ReviewerRetired { agent, at } => {
            if open.last_reviewer.as_deref() == Some(agent.as_str()) {
                open.last_reviewer = None;
            }
            let (sha, why) = match &open.review {
                ReviewState::Requested { sha, reviewer, .. }
                | ReviewState::Running { sha, reviewer, .. }
                    if reviewer == agent =>
                {
                    (sha.clone(), "its agent is retired".to_string())
                }
                _ => return PrLifecycle::Open(open),
            };
            open.review = ReviewState::Gone { sha, why, at: *at };
        }
        PrEvent::ReviewerDown { agent, at } => {
            if let ReviewState::Requested {
                reviewer,
                down_since,
                ..
            }
            | ReviewState::Running {
                reviewer,
                down_since,
                ..
            } = &mut open.review
                && reviewer == agent
            {
                down_since.get_or_insert(*at);
            }
        }
        PrEvent::ReviewerAssigned {
            task,
            agent,
            replaces,
            at,
        } => {
            let predecessors = open.implementer_predecessors.clone();
            let implementer = open.implementer.clone();
            let independent = |worker: &str| {
                agent != worker
                    && implementer.as_deref() != Some(agent.as_str())
                    && !predecessors.iter().any(|old| old == agent)
            };
            match &mut open.review {
                ReviewState::Requested {
                    task: current,
                    worker,
                    reviewer,
                    since,
                    down_since,
                    ..
                } if current == task
                    && independent(worker)
                    && reviewer != agent
                    && replaces.as_deref() == Some(reviewer.as_str()) =>
                {
                    *reviewer = agent.clone();
                    *since = *at;
                    *down_since = None;
                }
                ReviewState::Running {
                    task: current,
                    worker,
                    reviewer,
                    since,
                    down_since,
                    ..
                } if current == task
                    && independent(worker)
                    && reviewer != agent
                    && replaces.as_deref() == Some(reviewer.as_str()) =>
                {
                    *reviewer = agent.clone();
                    *since = *at;
                    *down_since = None;
                }
                _ => {}
            }
        }
        PrEvent::ReviewerUp { agent } => {
            if let ReviewState::Requested {
                reviewer,
                down_since,
                ..
            }
            | ReviewState::Running {
                reviewer,
                down_since,
                ..
            } = &mut open.review
                && reviewer == agent
            {
                *down_since = None;
            }
        }
    }
    // Before a post that settles the sha hides who else was asked at it.
    note_asked(&mut open);
    settle_review(&mut open);
    PrLifecycle::Open(open)
}

#[cfg(test)]
mod reviewer_lookup_tests {
    use super::*;

    #[test]
    fn a_reviewer_is_named_at_the_shorthand_of_its_sha() {
        let review = ReviewState::Requested {
            sha: "0123456789abcdef0123456789abcdef01234567".into(),
            worker: "agent:h/s/dv-7".into(),
            spawn: "sp".into(),
            task: "task:r/rv-7".into(),
            reviewer: "agent:h/s/rv-7".into(),
            since: Utc::now(),
            down_since: None,
        };
        assert_eq!(review.reviewer_named_at("01234567"), Some("agent:h/s/rv-7"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "ffffffffffffffffffffffffffffffffffffffff";

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000 + seconds, 0).unwrap()
    }

    fn ready(worker: &str, sha: &str, seconds: i64, candidate: bool) -> PrEvent {
        PrEvent::Ready {
            worker: worker.into(),
            sha: Some(sha.into()),
            implementer_candidate: candidate,
            profile: Some("devin".into()),
            repo: Some("o/r".into()),
            lead: Some("agent:h/s/lead".into()),
            at: at(seconds),
            gone: Vec::new(),
        }
    }

    /// Each kind of author, and what each kind may still do.
    #[test]
    fn an_author_is_one_kind_and_each_rule_names_the_kinds_it_refuses() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let told = |implementer_candidate| ReadyEvidence {
            worker: a.into(),
            sha: None,
            implementer_candidate,
            profile: None,
            repo: None,
            lead: None,
            at: Utc::now(),
        };
        let open = |implementer: Option<&str>, before: &[&str], leads: &[&str], evidence| OpenPr {
            implementer: implementer.map(Into::into),
            implementer_predecessors: before.iter().map(|i| i.to_string()).collect(),
            lead_authors: leads.iter().map(|i| i.to_string()).collect(),
            ready_evidence: evidence,
            ..Default::default()
        };
        // What `a` is, whether it may review `b`'s work, and whether it may be named.
        for (what, open, kind, independent, nameable) in [
            ("nobody", open(None, &[], &[], vec![]), None, true, true),
            (
                "bound",
                open(Some(a), &[], &[a], vec![]),
                Some(Author::Implementer),
                false,
                false,
            ),
            (
                "before it",
                open(Some(b), &[a], &[], vec![]),
                Some(Author::Implementer),
                false,
                false,
            ),
            (
                "a lead",
                open(None, &[], &[a], vec![]),
                Some(Author::Lead),
                true,
                false,
            ),
            (
                "a lead passing it on",
                open(Some(b), &[], &[a], vec![told(false)]),
                None,
                true,
                true,
            ),
            (
                "a worker not bound",
                open(Some(b), &[], &[], vec![told(true)]),
                Some(Author::Ready),
                true,
                false,
            ),
            (
                "nobody bound",
                open(None, &[], &[], vec![told(false)]),
                Some(Author::Ready),
                true,
                false,
            ),
        ] {
            assert_eq!(author(&open, a), kind, "{what}");
            assert_eq!(independent_reviewer(&open, a, b), independent, "{what}");
            assert_eq!(naming_refused(&open, a, b).is_none(), nameable, "{what}");
        }
    }

    fn said(
        verdict: crate::event::Verdict,
        sha: &str,
        by: &str,
        seconds: i64,
        refused: Option<&str>,
    ) -> PrEvent {
        PrEvent::Verdict {
            sha: sha.into(),
            verdict,
            by: by.into(),
            refused: refused.map(Into::into),
            lifts_veto: true,
            held: Vec::new(),
            at: at(seconds),
            at_head: None,
        }
    }

    fn folded(events: &[PrEvent]) -> VerdictState {
        let state = events
            .iter()
            .fold(PrLifecycle::default(), |s, e| next("o/r#7", &s, e));
        let PrLifecycle::Open(open) = state else {
            panic!("ended");
        };
        open.verdict
    }

    /// #2852: the writer of a CHANGES has a clock behind that of the READY's writer.
    #[test]
    fn a_changes_at_the_same_commit_is_not_dropped_for_its_time() {
        use crate::event::Verdict::{Changes, Ready};
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        for (kept, what) in [
            (said(Ready, SHA, a, 90, None), "a ready"),
            (said(Ready, SHA, a, 90, Some("its own")), "a refused ready"),
        ] {
            let got = folded(&[kept.clone(), said(Changes, SHA, b, 0, None)]);
            assert!(
                matches!(&got, VerdictState::Changes { by, .. } if by == b),
                "after {what}: {got:?}"
            );
            // A READY that folds late, written before the one the CHANGES overrode, lifts
            // nothing, though its time is past the CHANGES writer's clock.
            let got = folded(&[
                kept,
                said(Changes, SHA, b, 0, None),
                said(Ready, SHA, a, 30, None),
            ]);
            assert!(
                matches!(&got, VerdictState::Changes { .. }),
                "after {what}, a late ready: {got:?}"
            );
        }
        // One written after the overridden READY lifts it.
        let got = folded(&[
            said(Ready, SHA, a, 90, None),
            said(Changes, SHA, b, 0, None),
            said(Ready, SHA, a, 91, None),
        ]);
        assert!(matches!(&got, VerdictState::Ready { .. }), "{got:?}");
        // A late old CHANGES of another commit is dropped as before.
        let got = folded(&[
            said(Ready, SHA, a, 90, None),
            said(Changes, OTHER, b, 0, None),
        ]);
        assert!(matches!(&got, VerdictState::Ready { .. }), "{got:?}");
    }

    #[test]
    fn every_state_refuses_the_moves_the_table_does_not_list() {
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::Verdict {
                sha: SHA.into(),
                verdict: crate::event::Verdict::Changes,
                by: "agent:h/s/lead".into(),
                refused: None,
                lifts_veto: false,
                held: Vec::new(),
                at: at(2),
                at_head: None,
            },
        );
        // A newer READY verdict for the older sha must not erase the current head's veto.
        s = next(
            "o/r#7",
            &s,
            &PrEvent::Verdict {
                sha: OTHER.into(),
                verdict: crate::event::Verdict::Ready,
                by: "agent:h/s/lead".into(),
                refused: None,
                lifts_veto: false,
                held: Vec::new(),
                at: at(3),
                at_head: None,
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(matches!(open.verdict, VerdictState::Changes { .. }));
        // A newer READY at a new head starts a fresh independent review.
        s = next("o/r#7", &s, &ready("agent:h/s/dv", OTHER, 4, true));
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(matches!(open.review, ReviewState::Due { .. }));
        // merge.done is terminal; late events of the old attempt are refused.
        s = next(
            "o/r#7",
            &s,
            &PrEvent::MergeDone {
                sha: OTHER.into(),
                commit: Some("m".into()),
                skip_review: None,
                by: None,
                at: at(5),
            },
        );
        let ended = s.clone();
        for e in [
            ready("agent:h/s/other", OTHER, 4, true),
            PrEvent::Verdict {
                sha: OTHER.into(),
                verdict: crate::event::Verdict::Ready,
                by: "agent:h/s/lead".into(),
                refused: None,
                lifts_veto: false,
                held: Vec::new(),
                at: at(6),
                at_head: None,
            },
        ] {
            assert_eq!(next("o/r#7", &s, &e), ended);
        }
    }

    /// #2830: a review and a CHANGES after the merge are kept on the ended PR, bounded, and move
    /// nothing else. A PR closed without a merge keeps none.
    #[test]
    fn a_late_review_and_changes_stay_with_the_merged_pr() {
        let rv = "agent:h/s/rv";
        let posted = |by: &str, sha: &str, findings, s| PrEvent::ReviewPosted {
            sha: sha.into(),
            findings,
            by: by.into(),
            at: at(s),
        };
        let changes = |s| PrEvent::Verdict {
            sha: SHA.into(),
            verdict: crate::event::Verdict::Changes,
            by: rv.into(),
            refused: None,
            lifts_veto: false,
            held: Vec::new(),
            at: at(s),
            at_head: None,
        };
        let done = |commit: Option<&str>, by: Option<&str>| PrEvent::MergeDone {
            sha: SHA.into(),
            commit: commit.map(Into::into),
            skip_review: None,
            by: by.map(Into::into),
            at: at(5),
        };
        let step = |s: &PrLifecycle, e: PrEvent| next("o/r#7", s, &e);
        let end = |s: &PrLifecycle| match s {
            PrLifecycle::Ended(e) => e.clone(),
            PrLifecycle::Open(_) => panic!("open"),
        };
        let mut told = ready("agent:h/s/dv", SHA, 1, true);
        if let PrEvent::Ready { lead, .. } = &mut told {
            *lead = Some("agent:h/s/lead".into());
        }
        let open = step(&PrLifecycle::default(), told);
        let merged = step(&open, done(Some("m"), Some("agent:h/s/other-lead")));
        let bare = end(&merged);
        assert_eq!(bare.ready_by.as_deref(), Some("agent:h/s/dv"));
        assert_eq!(bare.lead.as_deref(), Some("agent:h/s/lead"));
        assert_eq!(bare.merged_by.as_deref(), Some("agent:h/s/other-lead"));
        assert_eq!(bare.late, []);

        // The newest word of each kind stands, and the end itself does not move.
        let mut late = step(&merged, posted(rv, SHA, 1, 6));
        late = step(&late, changes(7));
        late = step(&late, posted(rv, SHA, 2, 8));
        let kept = end(&late);
        let words: Vec<LateWord> = kept.late.iter().map(|p| p.word).collect();
        assert_eq!(words, [LateWord::Changes, LateWord::Review { findings: 2 }]);
        assert_eq!(
            PrEnded {
                late: Vec::new(),
                ..kept
            },
            bare
        );
        for n in 0..30 {
            late = step(&late, posted(&format!("agent:h/s/r{n}"), SHA, 1, 9));
        }
        let kept = end(&late).late;
        assert_eq!(kept.len(), LATE_KEPT);
        assert_eq!(kept.last().unwrap().by, "agent:h/s/r29");

        // Between the merge and its `merge.done`: kept too, when it is of the merged sha.
        let kept = end(&step(&step(&open, changes(4)), done(Some("m"), None))).late;
        assert_eq!(kept.len(), 1);
        assert_eq!((kept[0].by.as_str(), kept[0].at), (rv, at(4)));
        let moved = step(
            &step(&open, changes(3)),
            ready("agent:h/s/dv", OTHER, 4, true),
        );
        let mut other = done(Some("m"), None);
        if let PrEvent::MergeDone { sha, .. } = &mut other {
            *sha = OTHER.into();
        }
        assert_eq!(end(&step(&moved, other)).late, []);

        // Seen on GitHub first: the word of who merged it is taken when it comes.
        let seen = PrEvent::Observed {
            phase: crate::event::PrPhase::Merged,
            head: Some(SHA.into()),
            by: None,
            at: at(5),
        };
        let seen = step(&open, seen);
        assert_eq!(end(&seen).merged_by, None);
        let by = end(&step(&seen, done(Some("m"), Some("agent:h/s/x")))).merged_by;
        assert_eq!(by.as_deref(), Some("agent:h/s/x"));

        let closed = step(&open, done(None, Some("agent:h/s/x")));
        assert_eq!(step(&closed, changes(6)), closed);
        assert_eq!(step(&closed, posted(rv, SHA, 1, 6)), closed);
    }

    /// An ended PR as an older hub wrote it still loads.
    #[test]
    fn an_ended_pr_of_an_older_hub_loads() {
        let old = serde_json::json!({ "sha": SHA, "commit": "m", "at": at(5) });
        let read: PrEnded = serde_json::from_value(old.clone()).unwrap();
        assert!(read.late.is_empty() && read.lead.is_none() && read.merged_by.is_none());
        assert_eq!(serde_json::to_value(&read).unwrap(), old);
    }

    /// docs/STATE-MACHINES.md: every review state against every review event, compared with the
    /// legal moves written out here, so a move added by accident fails. A pair not listed leaves
    /// the state as it was. Add a new state or event to both lists.
    #[test]
    fn the_review_table_lists_every_legal_move_and_no_other() {
        const DV: &str = "agent:h/s/dv";
        const RV: &str = "agent:h/s/rv";
        const NM: &str = "agent:h/s/nm";
        const LEAD: &str = "agent:h/s/lead";
        let named_posted = || PrEvent::ReviewPosted {
            sha: SHA.into(),
            findings: 0,
            by: NM.into(),
            at: at(6),
        };
        let kind = |s: &PrLifecycle| match s {
            PrLifecycle::Open(o) => match o.review {
                ReviewState::NotRequired => "NotRequired",
                ReviewState::Due { .. } => "Due",
                ReviewState::Requested { .. } => "Requested",
                ReviewState::Running { .. } => "Running",
                ReviewState::Reviewed { .. } => "Reviewed",
                ReviewState::Gone { .. } => "Gone",
            },
            PrLifecycle::Ended(_) => "Ended",
        };
        let step = |s: &PrLifecycle, e: PrEvent| next("o/r#7", s, &e);
        let spawn = || PrEvent::ReviewerSpawn {
            id: "sp".into(),
            worker: DV.into(),
            sha: SHA.into(),
            task: "task:r/rv".into(),
            reviewer: RV.into(),
            at: at(2),
        };
        let result = |ok| PrEvent::ReviewerSpawnResult {
            spawn: "sp".into(),
            ok,
            agent: RV.into(),
            error: None,
            at: at(3),
        };
        let posted = || PrEvent::ReviewPosted {
            sha: SHA.into(),
            findings: 1,
            by: RV.into(),
            at: at(4),
        };
        let due = step(&PrLifecycle::default(), ready(DV, SHA, 1, true));
        let requested = step(&due, spawn());
        let running = step(&requested, result(true));
        let reviewed = step(&running, posted());
        let gone = step(&requested, result(false));
        let sources = [
            ("NotRequired", PrLifecycle::default()),
            ("Due", due),
            ("Requested", requested),
            ("Running", running),
            ("Reviewed", reviewed),
            ("Gone", gone),
        ];
        for (name, state) in &sources {
            assert_eq!(kind(state), *name, "the fixture for {name}");
        }
        type Event = (&'static str, Box<dyn Fn() -> PrEvent>);
        let events: Vec<Event> = vec![
            ("ready at a new sha", Box::new(|| ready(DV, OTHER, 9, true))),
            ("reviewer spawn", Box::new(spawn)),
            ("spawn ok", Box::new(move || result(true))),
            ("spawn failed", Box::new(move || result(false))),
            ("review posted", Box::new(posted)),
            (
                "mismatch",
                Box::new(|| PrEvent::ReviewerMismatch {
                    by: RV.into(),
                    at: at(5),
                }),
            ),
            (
                "task closed",
                Box::new(|| PrEvent::ReviewerTaskClosed {
                    task: "task:r/rv".into(),
                    at: at(5),
                }),
            ),
            (
                "reviewer retired",
                Box::new(|| PrEvent::ReviewerRetired {
                    agent: RV.into(),
                    at: at(5),
                }),
            ),
            (
                "reviewer down",
                Box::new(|| PrEvent::ReviewerDown {
                    agent: RV.into(),
                    at: at(5),
                }),
            ),
            (
                "reviewer up",
                Box::new(|| PrEvent::ReviewerUp { agent: RV.into() }),
            ),
            // No standing reviewer in these fixtures: refused from every state (its legal move,
            // Due to Running, is tested at the State level).
            (
                "reviewer handoff",
                Box::new(|| PrEvent::ReviewerHandoff {
                    sha: SHA.into(),
                    reviewer: RV.into(),
                    spawn: "sp".into(),
                    task: "task:r/rv".into(),
                    at: at(5),
                }),
            ),
            (
                "lead author",
                Box::new(|| PrEvent::LeadAuthor {
                    agent: LEAD.into(),
                    replaces: None,
                }),
            ),
            // Named by nobody here: it moves nothing (the named table is below).
            ("named posted", Box::new(named_posted)),
            (
                "reviewer named",
                Box::new(|| PrEvent::ReviewerNamed {
                    reviewer: NM.into(),
                    by: LEAD.into(),
                    at: at(5),
                }),
            ),
        ];
        // (from, event, to): every other pair keeps its state.
        let legal: [(&str, &str, &str); 17] = [
            ("NotRequired", "ready at a new sha", "Due"),
            ("Due", "ready at a new sha", "Due"),
            ("Due", "reviewer spawn", "Requested"),
            ("Requested", "ready at a new sha", "Due"),
            ("Requested", "spawn ok", "Running"),
            ("Requested", "spawn failed", "Gone"),
            ("Requested", "mismatch", "Due"),
            ("Requested", "task closed", "Gone"),
            ("Requested", "reviewer retired", "Gone"),
            ("Running", "ready at a new sha", "Due"),
            ("Running", "spawn failed", "Gone"),
            ("Running", "review posted", "Reviewed"),
            ("Running", "mismatch", "Due"),
            ("Running", "task closed", "Gone"),
            ("Running", "reviewer retired", "Gone"),
            ("Reviewed", "ready at a new sha", "Due"),
            ("Gone", "ready at a new sha", "Due"),
        ];
        for (from, state) in &sources {
            for (name, event) in &events {
                let to = kind(&step(state, event()));
                let want = legal
                    .iter()
                    .find(|(f, e, _)| f == from && e == name)
                    .map_or(*from, |(_, _, t)| *t);
                assert_eq!(to, want, "{from} + {name}");
            }
        }
        // With a named reviewer (#1265), its post settles any review still owed at the READY's
        // sha, whatever the host spawned or lost; nothing else.
        let named_legal = ["Due", "Requested", "Running", "Gone"];
        for (from, state) in &sources {
            let named = step(
                state,
                PrEvent::ReviewerNamed {
                    reviewer: NM.into(),
                    by: LEAD.into(),
                    at: at(1),
                },
            );
            assert_eq!(kind(&named), *from, "naming alone moves nothing: {from}");
            let want = if named_legal.contains(from) {
                "Reviewed"
            } else {
                *from
            };
            assert_eq!(
                kind(&step(&named, named_posted())),
                want,
                "{from} + named posted"
            );
        }
        // merge.done ends every state.
        for (from, state) in &sources {
            let done = PrEvent::MergeDone {
                sha: SHA.into(),
                commit: None,
                skip_review: None,
                by: None,
                at: at(20),
            };
            assert_eq!(kind(&step(state, done)), "Ended", "{from}");
        }
    }

    /// #1265: a named reviewer is never the PR's author or its namer, and it holds for later
    /// heads: its post at a new READY's sha settles that review too.
    #[test]
    fn a_named_reviewer_is_never_the_author_and_holds_for_later_heads() {
        const DV: &str = "agent:h/s/dv";
        const NM: &str = "agent:h/s/nm";
        const LEAD: &str = "agent:h/s/lead";
        const NEXT: &str = "fedcba9876543210fedcba9876543210fedcba98";
        let name = |reviewer: &str, by: &str, s: i64| PrEvent::ReviewerNamed {
            reviewer: reviewer.into(),
            by: by.into(),
            at: at(s),
        };
        let named = |s: &PrLifecycle| match s {
            PrLifecycle::Open(o) => o.named_reviewer.as_ref().map(|n| n.reviewer.clone()),
            PrLifecycle::Ended(_) => None,
        };
        let mut s = next("o/r#7", &PrLifecycle::default(), &ready(DV, SHA, 1, true));
        for (reviewer, by) in [(DV, LEAD), (LEAD, LEAD)] {
            assert_eq!(
                named(&next("o/r#7", &s, &name(reviewer, by, 2))),
                None,
                "{reviewer}"
            );
        }
        s = next("o/r#7", &s, &name(NM, LEAD, 2));
        assert_eq!(named(&s).as_deref(), Some(NM));
        // An older naming folding late does not replace a newer one.
        assert_eq!(
            named(&next("o/r#7", &s, &name("agent:h/s/x", LEAD, 1))).as_deref(),
            Some(NM)
        );
        let post = |sha: &str, t: i64| PrEvent::ReviewPosted {
            sha: sha.into(),
            findings: 2,
            by: NM.into(),
            at: at(t),
        };
        s = next("o/r#7", &s, &post(SHA, 3));
        assert!(
            matches!(&s, PrLifecycle::Open(o) if matches!(&o.review, ReviewState::Reviewed { by, .. } if by == NM))
        );
        // A new head: the old post does not count for it; a new one does.
        s = next("o/r#7", &s, &ready(DV, NEXT, 10, true));
        assert!(matches!(&s, PrLifecycle::Open(o) if matches!(o.review, ReviewState::Due { .. })));
        assert_eq!(named(&s).as_deref(), Some(NM));
        s = next("o/r#7", &s, &post(NEXT, 11));
        assert!(
            matches!(&s, PrLifecycle::Open(o) if matches!(&o.review, ReviewState::Reviewed { sha, .. } if sha == NEXT))
        );
    }

    /// #1268: a reviewer named before the PR's implementer is known counts once it is; one that
    /// turns out to be the implementer does not.
    #[test]
    fn a_reviewer_named_before_the_first_ready_counts_unless_it_is_the_implementer() {
        const DV: &str = "agent:h/s/dv";
        const NM: &str = "agent:h/s/nm";
        let named = next(
            "o/r#7",
            &PrLifecycle::default(),
            &PrEvent::ReviewerNamed {
                reviewer: NM.into(),
                by: "agent:h/s/lead".into(),
                at: at(1),
            },
        );
        let post = PrEvent::ReviewPosted {
            sha: SHA.into(),
            findings: 0,
            by: NM.into(),
            at: at(3),
        };
        for (worker, counts) in [(DV, true), (NM, false)] {
            let s = next("o/r#7", &named, &ready(worker, SHA, 2, true));
            let s = next("o/r#7", &s, &post);
            let PrLifecycle::Open(o) = &s else {
                panic!("the PR is open");
            };
            assert_eq!(
                matches!(o.review, ReviewState::Reviewed { .. }),
                counts,
                "{worker}"
            );
        }
    }

    /// #1292: a post written before the naming, but after the READY, settles the review when the
    /// naming folds: the reviewer need not post again. One written before the READY does not.
    #[test]
    fn a_post_before_the_naming_settles_the_review_at_the_naming() {
        const NM: &str = "agent:h/s/nm";
        let due = next(
            "o/r#7",
            &PrLifecycle::default(),
            &ready("agent:h/s/dv", SHA, 2, true),
        );
        for (posted, settles) in [(3, true), (1, false)] {
            let s = next(
                "o/r#7",
                &due,
                &PrEvent::ReviewPosted {
                    sha: SHA.into(),
                    findings: 0,
                    by: NM.into(),
                    at: at(posted),
                },
            );
            let s = next(
                "o/r#7",
                &s,
                &PrEvent::ReviewerNamed {
                    reviewer: NM.into(),
                    by: "agent:h/s/lead".into(),
                    at: at(4),
                },
            );
            let PrLifecycle::Open(o) = &s else {
                panic!("the PR is open");
            };
            assert_eq!(
                matches!(o.review, ReviewState::Reviewed { .. }),
                settles,
                "posted at {posted}"
            );
        }
    }

    /// #1265: a lead is the author only while no implementer is bound, a replacement only of an
    /// author, and an author or its replacement is never the named reviewer.
    #[test]
    fn a_lead_is_the_author_only_while_no_implementer_is_bound() {
        const A: &str = "agent:h/s/lead";
        const B: &str = "agent:h/s/lead-2";
        const C: &str = "agent:h/s/other";
        let author = |agent: &str, replaces: Option<&str>| PrEvent::LeadAuthor {
            agent: agent.into(),
            replaces: replaces.map(str::to_string),
        };
        let fold = |events: &[PrEvent]| {
            let s = events
                .iter()
                .fold(PrLifecycle::default(), |s, e| next("o/r#7", &s, e));
            let PrLifecycle::Open(open) = s else {
                panic!("the PR is open");
            };
            open
        };
        let open = fold(&[author(A, None), author(B, Some(A)), author(B, Some(C))]);
        assert_eq!(open.lead_authors, [A, B]);
        for (agent, is) in [(A, true), (B, true), (C, false)] {
            assert_eq!(lead_author(&open, agent), is, "{agent}");
            assert_eq!(naming_refused(&open, agent, "").is_some(), is, "{agent}");
        }
        // Nobody's replacement: `other` wrote nothing.
        assert!(fold(&[author(B, Some(C))]).lead_authors.is_empty());
        // The worker's READY binds it, before or after the lead's tell: the lead passed it on.
        let worker = || ready("agent:h/s/dv", SHA, 1, true);
        let relay = || ready(A, SHA, 2, false);
        for events in [
            [worker(), relay(), author(A, None)],
            [relay(), author(A, None), worker()],
        ] {
            let open = fold(&events);
            assert_eq!(open.implementer.as_deref(), Some("agent:h/s/dv"));
            assert!(!lead_author(&open, A));
            assert_eq!(naming_refused(&open, A, ""), None);
            assert!(naming_refused(&open, "agent:h/s/dv", "").is_some());
        }
    }

    /// #1268: a refusal names the command that makes the reviewer count, never for the author,
    /// and the missing READY once it is named.
    #[test]
    fn a_refusal_names_the_command_that_names_the_reviewer() {
        const DV: &str = "agent:h/s/dv";
        const NM: &str = "agent:h/s/nm";
        let cmd = "`agent-fleet reviewer o/r#7 agent:h/s/nm`";
        assert!(naming_hint(None, "o/r", 7, SHA, NM).contains(cmd));
        let s = next("o/r#7", &PrLifecycle::default(), &ready(DV, SHA, 1, true));
        let PrLifecycle::Open(o) = &s else {
            panic!("the PR is open");
        };
        assert!(naming_hint(Some(o), "o/r", 7, SHA, NM).contains(cmd));
        assert_eq!(naming_hint(Some(o), "o/r", 7, SHA, DV), "");
        let s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerNamed {
                reviewer: NM.into(),
                by: "agent:h/s/lead".into(),
                at: at(2),
            },
        );
        let PrLifecycle::Open(o) = &s else {
            panic!("the PR is open");
        };
        assert_eq!(naming_hint(Some(o), "o/r", 7, SHA, NM), "");
        let moved = naming_hint(Some(o), "o/r", 7, OTHER, NM);
        assert!(moved.contains("the newest READY is at 01234567"), "{moved}");
        assert!(!moved.contains("agent-fleet reviewer"), "{moved}");
    }

    /// #1451: a lead's own PR has no implementer, so its READY opens no attempt; the named
    /// reviewer's post at that sha counts, one at another sha does not.
    #[test]
    fn a_named_reviewers_post_counts_on_a_leads_own_ready() {
        const LEAD: &str = "agent:h/s/lead";
        const NM: &str = "agent:h/s/nm";
        let post = |sha: &str, t: i64| PrEvent::ReviewPosted {
            sha: sha.into(),
            findings: 0,
            by: NM.into(),
            at: at(t),
        };
        let fold = |events: &[PrEvent]| {
            let mut s = PrLifecycle::default();
            for e in events {
                s = next("o/r#7", &s, e);
            }
            let PrLifecycle::Open(o) = s else {
                panic!("the PR is open");
            };
            o
        };
        let authored = [
            PrEvent::LeadAuthor {
                agent: LEAD.into(),
                replaces: None,
            },
            ready(LEAD, SHA, 1, false),
            PrEvent::ReviewerNamed {
                reviewer: NM.into(),
                by: "agent:h/s/root".into(),
                at: at(2),
            },
        ];
        let reviewed = |open: &OpenPr| match &open.review {
            ReviewState::Reviewed { sha, by, .. } => Some((sha.clone(), by.clone())),
            _ => None,
        };
        let other = fold(&[&authored[..], &[post(OTHER, 3)]].concat());
        assert_eq!(reviewed(&other), None);
        let hint = naming_hint(Some(&other), "o/r", 7, OTHER, NM);
        assert!(hint.contains("the newest READY is at 01234567"), "{hint}");
        let open = fold(&[&authored[..], &[post(SHA, 3)]].concat());
        assert_eq!(reviewed(&open), Some((SHA.into(), NM.into())));
        assert_eq!(open.recorded_reviews.len(), 1);
        // Round 2: the lead tells READY at a new head. A post there dated before that READY
        // answers nothing; one after it counts, and both reviews stay on record.
        let again = [&authored[..], &[post(SHA, 3), ready(LEAD, OTHER, 5, false)]].concat();
        let early = fold(&[&again[..], &[post(OTHER, 4)]].concat());
        assert_eq!(reviewed(&early), Some((SHA.into(), NM.into())));
        let second = fold(&[&again[..], &[post(OTHER, 6)]].concat());
        assert_eq!(reviewed(&second), Some((OTHER.into(), NM.into())));
        let on_record: Vec<&str> = second.recorded_reviews.iter().map(|p| &*p.sha).collect();
        assert_eq!(on_record, [SHA, OTHER]);
    }

    /// #883: the reviewer is who the host's answer names, so a post from the host that ran it
    /// counts even when the request named another host.
    #[test]
    fn a_review_from_the_agent_the_answer_names_is_counted() {
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawn {
                id: "sp1".into(),
                worker: "agent:h/s/dv".into(),
                sha: SHA.into(),
                task: "task:r/rv".into(),
                reviewer: "agent:h/s/rv".into(),
                at: at(10),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawnResult {
                spawn: "sp1".into(),
                ok: true,
                agent: "agent:h2/s/rv".into(),
                error: None,
                at: at(15),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewPosted {
                sha: SHA.into(),
                findings: 0,
                by: "agent:h2/s/rv".into(),
                at: at(20),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(
            matches!(open.review, ReviewState::Reviewed { .. }),
            "{:?}",
            open.review
        );
    }

    /// #713: a borrowed-tree reviewer that stops on a HEAD mismatch failed its attempt rather
    /// than finishing it. The review is due again once per sha — the host forces the retry
    /// into the light form — and a second mismatch stays a lead's problem.
    #[test]
    fn a_head_mismatch_re_asks_the_review_once() {
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        let spawn = |id: &str, name: &str, seconds: i64| PrEvent::ReviewerSpawn {
            id: id.into(),
            worker: "agent:h/s/dv".into(),
            sha: SHA.into(),
            task: format!("task:r/{name}"),
            reviewer: format!("agent:h/s/{name}"),
            at: at(seconds),
        };
        let result = |id: &str, seconds: i64| PrEvent::ReviewerSpawnResult {
            spawn: id.into(),
            ok: true,
            agent: String::new(),
            error: None,
            at: at(seconds),
        };
        let mismatch = |name: &str, seconds: i64| PrEvent::ReviewerMismatch {
            by: format!("agent:h/s/{name}"),
            at: at(seconds),
        };
        s = next("o/r#7", &s, &spawn("sp1", "rv7-01234567", 10));
        s = next("o/r#7", &s, &result("sp1", 15));
        // Somebody else's mismatch-shaped report is not the reviewer's.
        s = next("o/r#7", &s, &mismatch("someone", 18));
        s = next("o/r#7", &s, &mismatch("rv7-01234567", 20));
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(
            matches!(open.review, ReviewState::Due { ref sha, .. } if sha == SHA),
            "the failed attempt is owed again: {:?}",
            open.review
        );
        assert_eq!(open.review_mismatches.len(), 1);
        // The retry is a new attempt like any other.
        s = next("o/r#7", &s, &spawn("sp2", "rv7-01234567-r2", 30));
        s = next("o/r#7", &s, &result("sp2", 35));
        // Once per sha: a second mismatch does not re-arm it.
        s = next("o/r#7", &s, &mismatch("rv7-01234567-r2", 40));
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(
            matches!(open.review, ReviewState::Running { .. }),
            "no third attempt: {:?}",
            open.review
        );
        assert_eq!(open.review_mismatches.len(), 1);
    }

    /// #627: the live head moves past the last READY tell (a lead's own commit), and the
    /// verdict written there replaces the kept one; a later stale one does not take it back.
    #[test]
    fn a_verdict_at_the_live_head_replaces_the_one_at_the_older_ready() {
        use crate::event::Verdict::{Changes, Ready};
        const NEW: &str = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";
        let verdict = |sha: &str, verdict, seconds, at_head: Option<bool>| PrEvent::Verdict {
            sha: sha.into(),
            verdict,
            by: "agent:h/s/lead".into(),
            refused: None,
            lifts_veto: false,
            held: Vec::new(),
            at: at(seconds),
            at_head,
        };
        let kept = |s: &PrLifecycle| {
            let PrLifecycle::Open(open) = s else {
                panic!("open")
            };
            let (sha, _, _) = open.verdict.accepted().expect("a verdict");
            sha.to_string()
        };
        for old in [Ready, Changes] {
            let mut s = next(
                "o/r#7",
                &PrLifecycle::default(),
                &ready("agent:h/s/dv", SHA, 1, true),
            );
            s = next("o/r#7", &s, &verdict(SHA, old, 2, Some(true)));
            s = next("o/r#7", &s, &verdict(NEW, Ready, 3, Some(true)));
            assert_eq!(kept(&s), NEW, "kept {old:?}");
            // A late verdict for another sha, not the live head, the older READY included.
            for stale in [SHA, OTHER] {
                s = next("o/r#7", &s, &verdict(stale, Ready, 4, None));
                assert_eq!(kept(&s), NEW, "stale {stale}");
            }
            // An older write never wins, live head or not.
            s = next("o/r#7", &s, &verdict(OTHER, Ready, 0, Some(true)));
            assert_eq!(kept(&s), NEW);
            // A READY newer than the kept verdict moves the head again: a verdict at it
            // counts even from a writer that could not observe the head.
            s = next("o/r#7", &s, &ready("agent:h/s/dv", OTHER, 5, true));
            s = next("o/r#7", &s, &verdict(OTHER, Ready, 6, None));
            assert_eq!(kept(&s), OTHER);
        }
    }

    /// The writer that could not see the head (`at_head` false): what it may and may not move.
    #[test]
    fn a_verdict_without_the_live_head_moves_only_what_it_may() {
        use crate::event::Verdict::{Changes, Ready};
        let verdict = |sha: &str, verdict, seconds, at_head: Option<bool>| PrEvent::Verdict {
            sha: sha.into(),
            verdict,
            by: "agent:h/s/lead".into(),
            refused: None,
            lifts_veto: false,
            held: Vec::new(),
            at: at(seconds),
            at_head,
        };
        let kept = |s: &PrLifecycle| {
            let PrLifecycle::Open(open) = s else {
                panic!("open")
            };
            let (sha, _, _) = open.verdict.accepted().expect("a verdict");
            (
                sha.to_string(),
                matches!(open.verdict, VerdictState::Changes { .. }),
            )
        };
        let apply = |s: PrLifecycle, e: PrEvent| next("o/r#7", &s, &e);
        // No READY at all: the veto at the live head stands against another sha.
        let mut s = apply(PrLifecycle::default(), verdict(SHA, Changes, 1, Some(true)));
        s = apply(s, verdict(OTHER, Ready, 2, None));
        assert_eq!(kept(&s), (SHA.to_string(), true));
        // The same sha still replaces, and keeps what was known about the head.
        s = apply(s, verdict(SHA, Ready, 3, None));
        s = apply(s, verdict(OTHER, Ready, 4, None));
        assert_eq!(kept(&s), (SHA.to_string(), false));
        // A READY moved the head: a second verdict at the old sha does not claim it again.
        s = apply(s, ready("agent:h/s/dv", OTHER, 5, true));
        s = apply(s, verdict(SHA, Ready, 6, None));
        s = apply(s, verdict(OTHER, Ready, 7, None));
        assert_eq!(kept(&s), (OTHER.to_string(), false));
    }

    /// #1448: the first READY is round 1; one at a new sha is the next round only when a CHANGES
    /// stood at the head it moves. A merge of main, a push before any finding, a READY verdict in
    /// between or a stale CHANGES counts nothing.
    #[test]
    fn a_round_is_a_ready_that_answers_a_changes() {
        use crate::event::Verdict::{Changes, Ready};
        const THIRD: &str = "cccccccccccccccccccccccccccccccccccccccc";
        let verdict = |sha: &str, v, seconds, head| PrEvent::Verdict {
            sha: sha.into(),
            verdict: v,
            by: "agent:h/s/lead".into(),
            refused: None,
            lifts_veto: false,
            held: Vec::new(),
            at: at(seconds),
            at_head: head,
        };
        let told = |sha, seconds| ready("agent:h/s/dv", sha, seconds, true);
        let run = |events: &[PrEvent]| {
            let s = events
                .iter()
                .fold(PrLifecycle::default(), |s, e| next("o/r#7", &s, e));
            let PrLifecycle::Open(o) = s else {
                panic!("open")
            };
            (o.rounds, o.changes_stand())
        };
        for (what, events, want) in [
            (
                "merges of main",
                vec![told(SHA, 1), told(OTHER, 2), told(THIRD, 3)],
                (1, false),
            ),
            (
                "a CHANGES waits",
                vec![told(SHA, 1), verdict(SHA, Changes, 2, None)],
                (1, true),
            ),
            (
                "answered, then a merge of main",
                vec![
                    told(SHA, 1),
                    verdict(SHA, Changes, 2, None),
                    told(OTHER, 3),
                    told(THIRD, 4),
                ],
                (2, false),
            ),
            (
                "the same sha again does not answer it, the next one does",
                vec![
                    told(SHA, 1),
                    verdict(SHA, Changes, 2, None),
                    told(SHA, 3),
                    told(OTHER, 4),
                ],
                (2, false),
            ),
            (
                "lifted by its writer before the push",
                vec![
                    told(SHA, 1),
                    verdict(SHA, Changes, 2, None),
                    verdict(SHA, Ready, 3, None),
                    told(OTHER, 4),
                ],
                (1, false),
            ),
            (
                "at the live head, before the READY there",
                vec![
                    told(SHA, 1),
                    verdict(OTHER, Changes, 2, Some(true)),
                    told(THIRD, 3),
                ],
                (2, false),
            ),
            (
                "a stale CHANGES",
                vec![
                    told(SHA, 1),
                    told(OTHER, 2),
                    verdict(SHA, Changes, 3, Some(false)),
                    told(THIRD, 4),
                ],
                (1, false),
            ),
            (
                "a CHANGES at an old sha, the head unseen",
                vec![told(SHA, 1), told(OTHER, 2), verdict(SHA, Changes, 3, None)],
                (1, false),
            ),
        ] {
            assert_eq!(run(&events), want, "{what}");
        }
    }

    /// A state that counted every push keeps its higher count and goes on from there.
    #[test]
    fn an_old_round_count_loads_and_is_kept() {
        let s = next(
            "o/r#7",
            &PrLifecycle::default(),
            &ready("agent:h/s/dv", SHA, 1, true),
        );
        let PrLifecycle::Open(mut o) = s else {
            panic!("open")
        };
        o.rounds = 5;
        let old: PrLifecycle =
            serde_json::from_value(serde_json::to_value(PrLifecycle::Open(o)).unwrap()).unwrap();
        let s = next("o/r#7", &old, &ready("agent:h/s/dv", OTHER, 2, true));
        assert!(matches!(&s, PrLifecycle::Open(o) if o.rounds == 5), "{s:?}");
    }

    /// #454: a stale CHANGES (another sha, not the live head) leaves a kept READY alone.
    #[test]
    fn a_stale_changes_changes_nothing() {
        use crate::event::Verdict::{Changes, Ready};
        let verdict = |sha: &str, v, seconds, head| PrEvent::Verdict {
            sha: sha.into(),
            verdict: v,
            by: "agent:h/s/lead".into(),
            refused: None,
            lifts_veto: false,
            held: Vec::new(),
            at: at(seconds),
            at_head: head,
        };
        let s = next(
            "o/r#7",
            &PrLifecycle::default(),
            &ready("agent:h/s/dv", OTHER, 1, true),
        );
        let kept = next("o/r#7", &s, &verdict(OTHER, Ready, 4, Some(true)));
        for head in [Some(false), None] {
            assert_eq!(next("o/r#7", &kept, &verdict(SHA, Changes, 5, head)), kept);
        }
    }

    /// What the hub saw is not the live head moves no verdict at another sha, and another
    /// writer's READY does not lift a CHANGES at the same sha.
    #[test]
    fn a_stale_verdict_never_replaces_and_a_veto_survives() {
        use crate::event::Verdict::{Changes, Ready};
        let verdict = |sha: &str, verdict, by: &str, seconds, at_head| PrEvent::Verdict {
            sha: sha.into(),
            verdict,
            by: by.into(),
            refused: None,
            lifts_veto: false,
            held: Vec::new(),
            at: at(seconds),
            at_head,
        };
        let veto = next(
            "o/r#7",
            &PrLifecycle::default(),
            &verdict(SHA, Changes, "agent:h/s/lead", 1, Some(true)),
        );
        for e in [
            verdict(OTHER, Ready, "agent:h/s/rv", 2, Some(false)),
            verdict(OTHER, Changes, "agent:h/s/rv", 2, Some(false)),
            verdict(SHA, Ready, "agent:h/s/rv", 2, Some(true)),
            verdict(SHA, Ready, "agent:h/s/rv", 2, None),
        ] {
            assert_eq!(next("o/r#7", &veto, &e), veto, "{e:?}");
        }
        // Its own writer lifts it.
        let lifted = verdict(SHA, Ready, "agent:h/s/lead", 2, Some(true));
        assert_ne!(next("o/r#7", &veto, &lifted), veto);
    }

    /// #1176: a veto at a sha falls to a READY at the same sha from its own writer, the root or
    /// a reviewer made for the PR; the CHANGES stays in the log, and a READY older than it never
    /// lifts it.
    /// #1268: a verdict on another agent's review names it: the newest at that sha, never the
    /// author's, and none when the writer reviewed it itself.
    #[test]
    fn a_verdict_carries_the_newest_independent_review_at_its_sha() {
        let mut s = next(
            "o/r#7",
            &PrLifecycle::default(),
            &ready("agent:h/s/dv", SHA, 1, true),
        );
        let carried = |s: &PrLifecycle, sha: &str, writer: &str| match s {
            PrLifecycle::Open(o) => {
                carried_review(o, sha, writer).map(|(by, n)| (by.to_string(), n))
            }
            _ => panic!("open"),
        };
        assert_eq!(carried(&s, SHA, "agent:h/s/lead"), None);
        for (by, findings, seconds) in [
            ("agent:h/s/one", 3, 2),
            ("agent:h/s/two", 0, 3),
            ("agent:h/s/dv", 0, 4),
        ] {
            s = next(
                "o/r#7",
                &s,
                &PrEvent::ReviewPosted {
                    sha: SHA.into(),
                    findings,
                    by: by.into(),
                    at: at(seconds),
                },
            );
        }
        assert_eq!(
            carried(&s, SHA, "agent:h/s/lead"),
            Some(("agent:h/s/two".into(), 0))
        );
        assert_eq!(carried(&s, SHA, "agent:h/s/two"), None);
        assert_eq!(carried(&s, OTHER, "agent:h/s/lead"), None);
    }

    #[test]
    fn a_ready_from_the_root_or_a_reviewer_lifts_a_veto_at_the_same_sha() {
        use crate::event::Verdict::{Changes, Ready};
        let verdict = |v, by: &str, seconds, lifts_veto| PrEvent::Verdict {
            sha: SHA.into(),
            verdict: v,
            by: by.into(),
            refused: None,
            lifts_veto,
            held: Vec::new(),
            at: at(seconds),
            at_head: Some(true),
        };
        let veto = next(
            "o/r#7",
            &PrLifecycle::default(),
            &verdict(Changes, "agent:h/s/rv1", 5, false),
        );
        let kept = |s: &PrLifecycle| match s {
            PrLifecycle::Open(open) => matches!(open.verdict, VerdictState::Ready { .. }),
            _ => panic!("open"),
        };
        assert!(kept(&next(
            "o/r#7",
            &veto,
            &verdict(Ready, "agent:h/s/rv2", 6, true)
        )));
        assert!(!kept(&next(
            "o/r#7",
            &veto,
            &verdict(Ready, "agent:h/s/rv2", 6, false)
        )));
        assert!(!kept(&next(
            "o/r#7",
            &veto,
            &verdict(Ready, "agent:h/s/rv2", 4, true)
        )));
    }

    #[test]
    fn binding_the_writer_as_implementer_refines_an_earlier_refusals_why() {
        let mut s = PrLifecycle::default();
        s = next(
            "o/r#7",
            &s,
            &PrEvent::Verdict {
                sha: SHA.into(),
                verdict: crate::event::Verdict::Ready,
                by: "agent:h/s/dv".into(),
                refused: Some("agent:h/s/dv is no reviewer, lead or root for o/r#7".into()),
                lifts_veto: false,
                held: Vec::new(),
                at: at(1),
                at_head: None,
            },
        );
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 2, true));
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        let VerdictState::Refused { why, .. } = &open.verdict else {
            panic!("not refused: {:?}", open.verdict)
        };
        assert_eq!(
            why,
            "agent:h/s/dv is o/r#7's implementer; the lead or the root may give the verdict"
        );
    }

    #[test]
    fn a_reviewer_spawn_needs_the_due_ready_it_answers() {
        let spawn = |worker: &str, sha: &str| PrEvent::ReviewerSpawn {
            id: "sp".into(),
            worker: worker.into(),
            sha: sha.into(),
            task: "task:r/s-rv".into(),
            reviewer: "agent:h/s/rv".into(),
            at: at(2),
        };
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &spawn("agent:h/s/dv", SHA));
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(
            matches!(open.review, ReviewState::NotRequired),
            "a spawn with no READY created review evidence"
        );
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        s = next("o/r#7", &s, &spawn("agent:h/s/other", SHA));
        s = next("o/r#7", &s, &spawn("agent:h/s/dv", OTHER));
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(
            matches!(open.review, ReviewState::Due { .. }),
            "a spawn of another worker or sha moved the due review: {:?}",
            open.review
        );
    }

    #[test]
    fn a_review_handoff_clears_the_old_reviewers_down_clock() {
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawn {
                id: "sp".into(),
                worker: "agent:h/s/dv".into(),
                sha: SHA.into(),
                task: "task:r/s-rv".into(),
                reviewer: "agent:h/s/rv".into(),
                at: at(2),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawnResult {
                spawn: "sp".into(),
                ok: true,
                agent: String::new(),
                error: None,
                at: at(3),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerDown {
                agent: "agent:h/s/rv".into(),
                at: at(4),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerAssigned {
                task: "task:r/s-rv".into(),
                agent: "agent:h/s/rv2".into(),
                replaces: Some("agent:h/s/rv".into()),
                at: at(5),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        let ReviewState::Running {
            reviewer,
            since,
            down_since,
            ..
        } = &open.review
        else {
            panic!("running")
        };
        assert_eq!(reviewer, "agent:h/s/rv2");
        assert_eq!(*since, at(5));
        assert_eq!(*down_since, None);
    }

    #[test]
    fn a_review_handoff_never_launders_the_pr_workers_own_review() {
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawn {
                id: "sp".into(),
                worker: "agent:h/s/dv".into(),
                sha: SHA.into(),
                task: "task:r/s-rv".into(),
                reviewer: "agent:h/s/rv".into(),
                at: at(2),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerAssigned {
                task: "task:r/s-rv".into(),
                agent: "agent:h/s/dv".into(),
                replaces: Some("agent:h/s/rv".into()),
                at: at(3),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        let ReviewState::Requested { reviewer, .. } = &open.review else {
            panic!("not requested")
        };
        assert_eq!(reviewer, "agent:h/s/rv");
    }

    #[test]
    fn independence_the_active_reviewer_cannot_inherit_the_work_it_reviews() {
        let (worker, reviewer) = ("agent:h/s/dv", "agent:h/s/rv");
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready(worker, SHA, 1, true));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawn {
                id: "sp".into(),
                worker: worker.into(),
                sha: SHA.into(),
                task: "task:r/s-rv".into(),
                reviewer: reviewer.into(),
                at: at(2),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawnResult {
                spawn: "sp".into(),
                ok: true,
                agent: String::new(),
                error: None,
                at: at(3),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ImplementerReplaced {
                old: worker.into(),
                new: reviewer.into(),
                profile: Some("devin".into()),
                repo: Some("o/r".into()),
                lead: Some("agent:h/s/lead".into()),
                gone: Vec::new(),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert_eq!(open.implementer.as_deref(), Some(worker));
        let ReviewState::Running {
            worker: review_worker,
            reviewer: current,
            ..
        } = &open.review
        else {
            panic!("not running: {:?}", open.review)
        };
        assert_eq!(review_worker, worker);
        assert_eq!(current, reviewer);
    }

    #[test]
    fn independence_an_implementer_predecessor_cannot_take_the_review_over() {
        let (old, worker, reviewer) = ("agent:h/s/dv", "agent:h/s/dv2", "agent:h/s/rv");
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready(old, SHA, 1, true));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ImplementerReplaced {
                old: old.into(),
                new: worker.into(),
                profile: Some("devin".into()),
                repo: Some("o/r".into()),
                lead: Some("agent:h/s/lead".into()),
                gone: Vec::new(),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawn {
                id: "sp".into(),
                worker: worker.into(),
                sha: SHA.into(),
                task: "task:r/s-rv".into(),
                reviewer: reviewer.into(),
                at: at(2),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerAssigned {
                task: "task:r/s-rv".into(),
                agent: old.into(),
                replaces: Some(reviewer.into()),
                at: at(3),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        let ReviewState::Requested {
            reviewer: current, ..
        } = &open.review
        else {
            panic!("not requested: {:?}", open.review)
        };
        assert_eq!(current, reviewer);
    }

    #[test]
    fn independence_an_implementer_predecessor_cannot_be_the_initial_reviewer() {
        let (old, worker) = ("agent:h/s/dv", "agent:h/s/dv2");
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready(old, SHA, 1, true));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ImplementerReplaced {
                old: old.into(),
                new: worker.into(),
                profile: Some("devin".into()),
                repo: Some("o/r".into()),
                lead: Some("agent:h/s/lead".into()),
                gone: Vec::new(),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawn {
                id: "sp".into(),
                worker: worker.into(),
                sha: SHA.into(),
                task: "task:r/s-rv".into(),
                reviewer: old.into(),
                at: at(2),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(
            matches!(open.review, ReviewState::Due { .. }),
            "the predecessor's spawn must not start the independent review: {:?}",
            open.review
        );
    }

    #[test]
    fn independence_a_post_by_the_worker_or_a_predecessor_never_promotes() {
        for (reviewer, predecessors) in [
            ("agent:h/s/dv", vec![]),
            ("agent:h/s/old", vec!["agent:h/s/old".to_string()]),
        ] {
            let open = OpenPr {
                implementer: Some("agent:h/s/dv".into()),
                implementer_predecessors: predecessors,
                review: ReviewState::Running {
                    sha: SHA.into(),
                    worker: "agent:h/s/dv".into(),
                    spawn: "sp".into(),
                    task: "task:r/s-rv".into(),
                    reviewer: reviewer.into(),
                    since: at(1),
                    down_since: None,
                },
                ..Default::default()
            };
            let s = PrLifecycle::Open(Box::new(open));
            let s = next(
                "o/r#7",
                &s,
                &PrEvent::ReviewPosted {
                    sha: SHA.into(),
                    findings: 0,
                    by: reviewer.into(),
                    at: at(2),
                },
            );
            let PrLifecycle::Open(open) = &s else {
                panic!("open")
            };
            assert!(
                matches!(open.review, ReviewState::Running { .. }),
                "{reviewer} is not independent of the work: {:?}",
                open.review
            );
        }
    }

    #[test]
    fn a_fresh_ready_at_the_same_sha_reopens_a_gone_review_and_not_a_posted_one() {
        let spawn = PrEvent::ReviewerSpawn {
            id: "sp".into(),
            worker: "agent:h/s/dv".into(),
            sha: SHA.into(),
            task: "task:r/s-rv".into(),
            reviewer: "agent:h/s/rv".into(),
            at: at(2),
        };
        let running = PrEvent::ReviewerSpawnResult {
            spawn: "sp".into(),
            ok: true,
            agent: String::new(),
            error: None,
            at: at(3),
        };
        for finish in [
            PrEvent::ReviewPosted {
                sha: SHA.into(),
                findings: 0,
                by: "agent:h/s/rv".into(),
                at: at(4),
            },
            PrEvent::ReviewerTaskClosed {
                task: "task:r/s-rv".into(),
                at: at(4),
            },
        ] {
            let posted = matches!(finish, PrEvent::ReviewPosted { .. });
            let mut s = PrLifecycle::default();
            s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
            s = next("o/r#7", &s, &spawn);
            s = next("o/r#7", &s, &running);
            s = next("o/r#7", &s, &finish);
            s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 5, true));
            let PrLifecycle::Open(open) = &s else {
                panic!("open")
            };
            let settled = matches!(&open.review, ReviewState::Reviewed { sha, .. } if sha == SHA);
            let due = matches!(&open.review, ReviewState::Due { sha, .. } if sha == SHA);
            assert!(
                if posted { settled } else { due },
                "posted {posted}: {:?}",
                open.review
            );
        }
    }

    #[test]
    fn a_reviewer_down_before_the_spawn_result_carries_into_running() {
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawn {
                id: "sp".into(),
                worker: "agent:h/s/dv".into(),
                sha: SHA.into(),
                task: "task:r/s-rv".into(),
                reviewer: "agent:h/s/rv".into(),
                at: at(2),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerDown {
                agent: "agent:h/s/rv".into(),
                at: at(3),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawnResult {
                spawn: "sp".into(),
                ok: true,
                agent: String::new(),
                error: None,
                at: at(4),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        let ReviewState::Running { down_since, .. } = &open.review else {
            panic!("running: {:?}", open.review)
        };
        assert_eq!(*down_since, Some(at(3)));
    }

    #[test]
    fn events_of_the_prior_same_sha_review_attempt_do_not_move_the_next_one() {
        let spawn = |id: &str, reviewer: &str, at_s: i64| PrEvent::ReviewerSpawn {
            id: id.into(),
            worker: "agent:h/s/dv".into(),
            sha: SHA.into(),
            task: format!("task:r/{reviewer}"),
            reviewer: format!("agent:h/s/{reviewer}"),
            at: at(at_s),
        };
        let result = |id: &str, at_s: i64| PrEvent::ReviewerSpawnResult {
            spawn: id.into(),
            ok: true,
            agent: String::new(),
            error: None,
            at: at(at_s),
        };
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        s = next("o/r#7", &s, &spawn("sp1", "rv1", 2));
        s = next("o/r#7", &s, &result("sp1", 3));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerTaskClosed {
                task: "task:r/rv1".into(),
                at: at(4),
            },
        );
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 5, true));
        s = next("o/r#7", &s, &spawn("sp2", "rv2", 6));
        s = next("o/r#7", &s, &result("sp2", 7));
        // The old attempt's late report and duplicate result are not the new attempt's evidence.
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewPosted {
                sha: SHA.into(),
                findings: 0,
                by: "agent:h/s/rv1".into(),
                at: at(8),
            },
        );
        s = next("o/r#7", &s, &result("sp1", 9));
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(
            matches!(open.review, ReviewState::Running { .. }),
            "the second attempt is still running: {:?}",
            open.review
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewPosted {
                sha: SHA.into(),
                findings: 2,
                by: "agent:h/s/rv2".into(),
                at: at(10),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(matches!(
            open.review,
            ReviewState::Reviewed { findings: 2, .. }
        ));
    }

    #[test]
    fn binding_the_verdict_writer_as_implementer_refuses_a_ready_verdict() {
        let mut s = PrLifecycle::default();
        s = next(
            "o/r#7",
            &s,
            &PrEvent::Verdict {
                sha: SHA.into(),
                verdict: crate::event::Verdict::Ready,
                by: "agent:h/s/dv".into(),
                refused: None,
                lifts_veto: false,
                held: Vec::new(),
                at: at(1),
                at_head: None,
            },
        );
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 2, true));
        let PrLifecycle::Open(open) = s else {
            panic!("open")
        };
        assert!(matches!(open.verdict, VerdictState::Refused { .. }));
    }

    #[test]
    fn a_review_posted_before_the_spawn_result_still_counts_once_that_spawn_is_up() {
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawn {
                id: "sp".into(),
                worker: "agent:h/s/dv".into(),
                sha: SHA.into(),
                task: "task:r/s-rv".into(),
                reviewer: "agent:h/s/rv".into(),
                at: at(2),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewPosted {
                sha: SHA.into(),
                findings: 1,
                by: "agent:h/s/rv".into(),
                at: at(3),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(
            matches!(open.review, ReviewState::Requested { .. }),
            "the result has not proved the reviewer yet: {:?}",
            open.review
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawnResult {
                spawn: "sp".into(),
                ok: true,
                agent: String::new(),
                error: None,
                at: at(4),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(
            matches!(open.review, ReviewState::Reviewed { findings: 1, .. }),
            "the folded post is the successful attempt's evidence: {:?}",
            open.review
        );
    }

    #[test]
    fn a_review_posted_before_a_failed_spawn_result_never_counts() {
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawn {
                id: "sp".into(),
                worker: "agent:h/s/dv".into(),
                sha: SHA.into(),
                task: "task:r/s-rv".into(),
                reviewer: "agent:h/s/rv".into(),
                at: at(2),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewPosted {
                sha: SHA.into(),
                findings: 1,
                by: "agent:h/s/rv".into(),
                at: at(3),
            },
        );
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawnResult {
                spawn: "sp".into(),
                ok: false,
                agent: String::new(),
                error: Some("brief did not start".into()),
                at: at(4),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(
            matches!(open.review, ReviewState::Gone { .. }),
            "a failed spawn cannot authorize its post: {:?}",
            open.review
        );
    }

    #[test]
    fn a_fresh_ready_does_not_inherit_the_prior_attempts_pending_review_post() {
        let spawn = |id: &str, reviewer: &str, at_s: i64| PrEvent::ReviewerSpawn {
            id: id.into(),
            worker: "agent:h/s/dv".into(),
            sha: SHA.into(),
            task: format!("task:r/{reviewer}"),
            reviewer: format!("agent:h/s/{reviewer}"),
            at: at(at_s),
        };
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        s = next("o/r#7", &s, &spawn("sp1", "rv1", 2));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewPosted {
                sha: SHA.into(),
                findings: 1,
                by: "agent:h/s/rv1".into(),
                at: at(3),
            },
        );
        s = next("o/r#7", &s, &ready("agent:h/s/dv", OTHER, 4, true));
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 5, true));
        s = next("o/r#7", &s, &spawn("sp2", "rv1", 6));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ReviewerSpawnResult {
                spawn: "sp2".into(),
                ok: true,
                agent: String::new(),
                error: None,
                at: at(7),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        assert!(
            matches!(open.review, ReviewState::Running { .. }),
            "the new attempt needs its own post: {:?}",
            open.review
        );
    }

    #[test]
    fn merge_done_written_before_the_current_attempt_does_not_end_it() {
        let mut s = PrLifecycle::default();
        // The same sha can be a reopened PR's new attempt: the write time, not the sha alone,
        // distinguishes the terminal evidence's attempt.
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 3, true));
        let before = s.clone();
        s = next(
            "o/r#7",
            &s,
            &PrEvent::MergeDone {
                sha: SHA.into(),
                commit: None,
                skip_review: None,
                by: None,
                at: at(2),
            },
        );
        assert_eq!(s, before, "the close evidence predates this attempt");
    }

    /// #1215: a merge is for good; after a close a READY written later opens a new attempt, and
    /// one spooled from before the close does not.
    #[test]
    fn only_a_closed_pr_reopens_and_only_for_a_ready_written_after_the_close() {
        use crate::event::PrPhase;
        let open = next(
            "o/r#7",
            &PrLifecycle::default(),
            &ready("agent:h/s/dv", SHA, 1, true),
        );
        let observed = |phase, seconds| PrEvent::Observed {
            phase,
            head: Some(SHA.into()),
            by: None,
            at: at(seconds),
        };
        assert_eq!(next("o/r#7", &open, &observed(PrPhase::Open, 5)), open);
        assert_eq!(
            next("o/r#7", &open, &observed(PrPhase::Closed, 0)),
            open,
            "a close older than the READY was the attempt before"
        );
        for end in [
            observed(PrPhase::Merged, 5),
            PrEvent::MergeDone {
                sha: SHA.into(),
                commit: Some("m".into()),
                skip_review: None,
                by: None,
                at: at(5),
            },
        ] {
            let merged = next("o/r#7", &open, &end);
            let late = ready("agent:h/s/dv", OTHER, 6, true);
            assert_eq!(next("o/r#7", &merged, &late), merged);
        }
        let closed = next("o/r#7", &open, &observed(PrPhase::Closed, 5));
        assert!(matches!(&closed, PrLifecycle::Ended(e) if e.closed));
        let spooled = ready("agent:h/s/dv", SHA, 4, true);
        assert_eq!(next("o/r#7", &closed, &spooled), closed);
        let later = ready("agent:h/s/dv", SHA, 6, true);
        assert!(matches!(
            next("o/r#7", &closed, &later),
            PrLifecycle::Open(_)
        ));
        let merged = next("o/r#7", &closed, &observed(PrPhase::Merged, 9));
        assert!(matches!(merged, PrLifecycle::Ended(e) if !e.closed));
    }

    /// `merge` writes a `merge.done` with no commit for a PR it found closed (#1223).
    #[test]
    fn a_merge_done_with_no_commit_is_a_close() {
        let open = next(
            "o/r#7",
            &PrLifecycle::default(),
            &ready("agent:h/s/dv", SHA, 1, true),
        );
        let done = PrEvent::MergeDone {
            sha: SHA.into(),
            commit: None,
            skip_review: None,
            by: None,
            at: at(5),
        };
        assert!(matches!(next("o/r#7", &open, &done), PrLifecycle::Ended(e) if e.closed));
    }

    #[test]
    fn an_end_written_before_the_closed_field_reads_as_a_merge() {
        let old = r#"{"ended":{"sha":"a","at":"2026-01-01T00:00:00Z"}}"#;
        let life: PrLifecycle = serde_json::from_str(old).unwrap();
        assert!(matches!(life, PrLifecycle::Ended(e) if !e.closed));
    }

    #[test]
    fn a_handoff_moves_the_readys_profile_repo_and_lead_to_the_replacement() {
        let mut s = PrLifecycle::default();
        s = next("o/r#7", &s, &ready("agent:h/s/dv", SHA, 1, true));
        s = next(
            "o/r#7",
            &s,
            &PrEvent::ImplementerReplaced {
                old: "agent:h/s/dv".into(),
                new: "agent:h/s/dv-2".into(),
                profile: Some("codex".into()),
                repo: Some("o/other".into()),
                lead: Some("agent:h/s/new-lead".into()),
                gone: Vec::new(),
            },
        );
        let PrLifecycle::Open(open) = &s else {
            panic!("open")
        };
        let ready = open.ready.as_ref().expect("ready");
        assert_eq!(ready.worker, "agent:h/s/dv-2");
        assert_eq!(ready.profile.as_deref(), Some("codex"));
        assert_eq!(ready.repo.as_deref(), Some("o/other"));
        assert_eq!(ready.lead.as_deref(), Some("agent:h/s/new-lead"));
    }

    /// #1386: a repeated READY in every review state, with every kept verdict, by the
    /// implementer and by its handoff successor; and at a new sha.
    #[test]
    fn a_ready_at_a_reviewed_sha_owes_nothing() {
        const OLD: &str = "agent:h/s/dv";
        const NEW: &str = "agent:h/s/dv-2";
        let task = || "task:r/s-rv".to_string();
        let rv = || "agent:h/s/rv".to_string();
        let reviews = |worker: &str| {
            [
                (
                    "due",
                    ReviewState::Due {
                        sha: SHA.into(),
                        worker: worker.into(),
                        since: at(1),
                    },
                ),
                (
                    "requested",
                    ReviewState::Requested {
                        sha: SHA.into(),
                        worker: worker.into(),
                        spawn: "sp".into(),
                        task: task(),
                        reviewer: rv(),
                        since: at(1),
                        down_since: None,
                    },
                ),
                (
                    "running",
                    ReviewState::Running {
                        sha: SHA.into(),
                        worker: worker.into(),
                        spawn: "sp".into(),
                        task: task(),
                        reviewer: rv(),
                        since: at(1),
                        down_since: None,
                    },
                ),
                (
                    "reviewed",
                    ReviewState::Reviewed {
                        sha: SHA.into(),
                        findings: 0,
                        by: rv(),
                        at: at(2),
                    },
                ),
                (
                    "gone",
                    ReviewState::Gone {
                        sha: SHA.into(),
                        why: "spawn failed".into(),
                        at: at(2),
                    },
                ),
            ]
        };
        let verdicts = || {
            let (sha, by) = (SHA.to_string(), rv());
            [
                ("none", VerdictState::None),
                (
                    "ready",
                    VerdictState::Ready {
                        sha: sha.clone(),
                        by: by.clone(),
                        at: at(3),
                        at_head: None,
                    },
                ),
                (
                    "changes",
                    VerdictState::Changes {
                        sha: sha.clone(),
                        by: by.clone(),
                        at: at(3),
                        at_head: None,
                    },
                ),
                (
                    "refused",
                    VerdictState::Refused {
                        sha,
                        by,
                        why: "not independent".into(),
                        at: at(3),
                        at_head: None,
                    },
                ),
            ]
        };
        let after = |worker: &str,
                     review: ReviewState,
                     verdict: VerdictState,
                     sha: &str,
                     writer_up: bool| {
            let open = OpenPr {
                implementer: Some(worker.into()),
                implementer_predecessors: (worker == NEW)
                    .then(|| OLD.to_string())
                    .into_iter()
                    .collect(),
                review,
                verdict,
                ..OpenPr::default()
            };
            let state = PrLifecycle::Open(Box::new(open));
            let mut event = ready(worker, sha, 9, true);
            if let PrEvent::Ready { gone, .. } = &mut event
                && !writer_up
            {
                gone.push(rv());
            }
            match next("o/r#7", &state, &event) {
                PrLifecycle::Open(open) => *open,
                PrLifecycle::Ended(_) => panic!("ended"),
            }
        };
        for worker in [OLD, NEW] {
            for (name, review) in reviews(worker) {
                for (judged, verdict) in verdicts() {
                    for writer_up in [true, false] {
                        let case = format!("{worker}, {name}, verdict {judged}, up {writer_up}");
                        let open = after(worker, review.clone(), verdict.clone(), SHA, writer_up);
                        // A posted review settles with its verdict, or while its writer is up.
                        let reopens = match name {
                            "gone" => true,
                            "reviewed" => !writer_up && !matches!(judged, "ready" | "changes"),
                            _ => false,
                        };
                        if reopens {
                            assert!(matches!(open.review, ReviewState::Due { .. }), "{case}");
                        } else {
                            assert_eq!(open.review, review, "{case}");
                        }
                        assert_eq!(open.verdict, verdict, "{case}");

                        let open = after(worker, review.clone(), verdict.clone(), OTHER, writer_up);
                        assert!(
                            matches!(&open.review, ReviewState::Due { sha, .. } if sha == OTHER),
                            "{case}, new sha: {:?}",
                            open.review
                        );
                    }
                }
            }
        }
        // Back from another sha, its posted review stands again.
        let open = OpenPr {
            implementer: Some(OLD.into()),
            review: ReviewState::Due {
                sha: OTHER.into(),
                worker: OLD.into(),
                since: at(4),
            },
            recorded_reviews: vec![ReviewPost {
                sha: SHA.into(),
                findings: 0,
                by: rv(),
                at: at(2),
            }],
            ..OpenPr::default()
        };
        let state = PrLifecycle::Open(Box::new(open));
        let PrLifecycle::Open(open) = next("o/r#7", &state, &ready(OLD, SHA, 9, true)) else {
            panic!("open")
        };
        assert!(
            matches!(&open.review, ReviewState::Reviewed { sha, .. } if sha == SHA),
            "{:?}",
            open.review
        );
    }
}
