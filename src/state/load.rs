//! What waits on each lead (#2009): a direct report's message that asks something of its lead,
//! kept until a reply settles it, and where the reports' trees were changing files. Read by
//! `lead_advice`.
//!
//! One wait per report and lead (a card is its own): a `GO` on one task also ends the wait on
//! another, so the hours waited are a lower bound.

use super::*;
use crate::event::{PrPhase, Verdict};
use chrono::Duration;

/// The `msg.sent` kinds with which a report waits on its lead.
pub(crate) const WAIT_KINDS: [&str; 6] = ["READY", "QUESTION", "ASK", "BLOCKED", "DECIDE", "PLAN"];
/// The kinds that settle a wait, told to the one who waits. An `ACK` or `INFO` does not.
pub(crate) const SETTLE_KINDS: [&str; 4] = ["GO", "CHANGES", "ANSWER", "MERGED"];
/// The kind of a wait on a card (`ask.raised` addressed to the lead).
pub const CARD: &str = "CARD";

/// A settled wait is kept this long after it ended, for the answer times.
pub const ANSWERS_KEPT: Duration = Duration::hours(24);
/// How long a working stretch of a waiter is kept: longer than any window read over it.
const BUSY_KEPT: Duration = Duration::hours(6);
/// How long a tree's changed areas are kept after it was last seen.
const AREAS_KEPT: Duration = Duration::days(14);

/// One report waiting on its lead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Wait {
    pub lead: String,
    pub who: String,
    pub kind: String,
    /// The tell's `ref`, or the card's.
    #[serde(default, rename = "ref")]
    pub reference: String,
    /// The `ask.raised` of a card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
    pub since: DateTime<Utc>,
    /// The stretches in which the waiter worked: it was not held up then. The last one is open
    /// while it works.
    #[serde(default)]
    pub busy: Vec<(DateTime<Utc>, Option<DateTime<Utc>>)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<DateTime<Utc>>,
}

impl Wait {
    /// How long within `from..to` it waited and did not work.
    pub fn idle_within(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Duration {
        let (a, b) = (self.since.max(from), self.ended.map_or(to, |e| e.min(to)));
        if b <= a {
            return Duration::zero();
        }
        self.busy.iter().fold(b - a, |left, (s, e)| {
            let worked = e.map_or(b, |e| e.min(b)) - (*s).max(a);
            left - worked.max(Duration::zero())
        })
    }
}

/// What one report's tree changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TreeAreas {
    pub lead: String,
    /// `owner/name`, as its spawn named it.
    pub repo: String,
    pub areas: BTreeSet<String>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LeadLoad {
    /// Open ones, and those that ended within `ANSWERS_KEPT`.
    #[serde(default)]
    pub waits: Vec<Wait>,
    /// By worktree key.
    #[serde(default)]
    pub trees: BTreeMap<String, TreeAreas>,
    /// By lead id: when a report of its last did anything.
    #[serde(default)]
    pub active: BTreeMap<String, DateTime<Utc>>,
}

/// The area a changed file belongs to: its directory to two levels, a file right under `src/` by
/// its module. `None`: a file that says nothing about who should own the work.
pub fn area(path: &str) -> Option<String> {
    let (dirs, file) = path.rsplit_once('/')?;
    let mut dirs = dirs.split('/');
    match (dirs.next()?, dirs.next()) {
        ("docs" | "tests" | "schema", _) => None,
        ("src", None) => Some(format!("src/{}", file.split('.').next()?)),
        (a, None) => Some(a.to_string()),
        (a, Some(b)) => Some(format!("{a}/{b}")),
    }
}

impl State {
    /// The lead `who` reports to, as an agent id.
    fn load_lead(&self, who: &str) -> Option<String> {
        let lead = self.roles.get(who)?.lead.as_deref()?;
        self.recipient(lead).map(str::to_string)
    }

    fn end_waits(&mut self, ts: DateTime<Utc>, mut which: impl FnMut(&Wait) -> bool) {
        for w in &mut self.lead_load.waits {
            if w.ended.is_none() && which(w) {
                w.ended = Some(ts);
            }
        }
    }

    fn open_wait(
        &mut self,
        lead: String,
        who: &str,
        kind: &str,
        reference: &str,
        ts: DateTime<Utc>,
    ) {
        let waits = &mut self.lead_load.waits;
        if waits
            .iter()
            .any(|w| w.ended.is_none() && w.lead == lead && w.who == who && w.card.is_none())
            && kind != CARD
        {
            return;
        }
        let works = self
            .agents
            .get(who)
            .is_some_and(|a| a.state == AgentState::Working);
        waits.push(Wait {
            lead,
            who: who.to_string(),
            kind: kind.to_string(),
            reference: reference.to_string(),
            card: None,
            since: ts,
            busy: works.then_some((ts, None)).into_iter().collect(),
            ended: None,
        });
    }

    /// `fold_one` with the lead waits kept around it.
    pub(super) fn fold_counted(&mut self, e: &Event) {
        let (Body::Known(k), TYPE_VERSION) = (&e.body, e.v) else {
            return self.fold_one(e);
        };
        self.load_before(e, k);
        self.fold_one(e);
        self.load_after(e, k);
    }

    /// The refs of the open waits that name the pull request.
    fn waits_naming(&self, repo: &str, pr: u64) -> BTreeSet<String> {
        (self.lead_load.waits.iter())
            .filter(|w| self.refers_to_pr(&w.reference, repo, pr))
            .map(|w| w.reference.clone())
            .collect()
    }

    /// A pull request that is merged or closed is waited on no more.
    fn end_waits_of(&mut self, ts: DateTime<Utc>, repo: &str, pr: u64) {
        let who = self.implementer_of(repo, pr).map(str::to_string);
        let named = self.waits_naming(repo, pr);
        self.end_waits(ts, |w| {
            who.as_deref() == Some(&w.who) || named.contains(&w.reference)
        });
    }

    /// Before the event's own fold: who was whose report, and whose PR it was, are still as the
    /// event found them.
    fn load_before(&mut self, e: &Event, k: &Known) {
        let (ts, actor) = (e.ts, e.actor.id.as_str());
        match k {
            // A tell from another hub is a word: it opens and settles no wait here (#2570).
            Known::MsgSent(_) if crate::agent_id::peer_of(actor).is_some() => {}
            Known::MsgSent(d) => {
                let Some(to) = self.recipient(&d.to).map(str::to_string) else {
                    return;
                };
                let kind = d.kind.as_str();
                if SETTLE_KINDS.contains(&kind) {
                    let by_agent = e.actor.kind == ActorKind::Agent;
                    self.end_waits(ts, |w| w.who == to && (!by_agent || w.lead == actor));
                } else if e.actor.kind == ActorKind::Agent
                    && WAIT_KINDS.contains(&kind)
                    && self.load_lead(actor).as_ref() == Some(&to)
                {
                    self.open_wait(to, actor, kind, &d.reference, ts);
                }
            }
            Known::AskRaised(d) => {
                let to = d.addressee.as_deref().and_then(|a| self.recipient(a));
                match to.map(str::to_string) {
                    Some(to) if self.load_lead(actor).as_ref() == Some(&to) => {
                        let reference = d.reference.as_deref().unwrap_or_default();
                        self.open_wait(to, actor, CARD, reference, ts);
                        if let Some(w) = self.lead_load.waits.last_mut() {
                            w.card = Some(e.id.clone());
                        }
                    }
                    Some(_) => {}
                    // For the operator: what it asks about waits on no lead.
                    None => {
                        let reference = d.reference.as_deref();
                        self.lead_load.waits.retain(|w| {
                            w.ended.is_some()
                                || !(w.who == actor
                                    || w.card.as_ref().is_some_and(|c| d.passes.contains(c))
                                    || (w.lead == actor && reference == Some(&w.reference)))
                        });
                    }
                }
            }
            Known::AskAnswered(_) | Known::AskWithdrawn(_) => {
                if let Some(re) = &e.re {
                    self.end_waits(ts, |w| w.card.as_ref() == Some(re));
                }
            }
            // A wait names its pull request by its `ref` too: one with no implementer bound,
            // or bound to another agent, ends all the same.
            Known::ReviewVerdict(d) if matches!(d.verdict, Verdict::Ready | Verdict::Changes) => {
                let who = self.implementer_of(&d.repo, d.pr).map(str::to_string);
                let named = self.waits_naming(&d.repo, d.pr);
                self.end_waits(ts, |w| {
                    w.lead == actor
                        && (who.as_deref() == Some(&w.who) || named.contains(&w.reference))
                });
            }
            Known::MergeDone(d) => self.end_waits_of(ts, &d.repo, d.pr),
            Known::PrState(d) if matches!(d.state, PrPhase::Merged | PrPhase::Closed) => {
                self.end_waits_of(ts, &d.repo, d.pr);
            }
            Known::AgentDown(d) if self.same_session(&d.agent, d.session.as_deref()) => {
                self.end_waits(ts, |w| w.who == d.agent);
            }
            Known::WorktreeState(d) => {
                let areas: BTreeSet<String> = d.files.iter().filter_map(|f| area(f)).collect();
                let name = d.path.rsplit('/').next().unwrap_or_default();
                let spawned = self
                    .spawns
                    .values()
                    .filter(|s| s.request.host == d.host && s.request.name == name)
                    .max_by_key(|s| s.since);
                if let Some(s) = spawned
                    && !areas.is_empty()
                    && let Some(lead) = self.load_lead(&s.request.agent)
                {
                    let tree = TreeAreas {
                        lead,
                        repo: s.request.repo.clone(),
                        areas,
                        at: ts,
                    };
                    let key = worktree_key(&d.host, &d.path);
                    self.lead_load.trees.insert(key, tree);
                    self.lead_load.trees.retain(|_, t| ts - t.at <= AREAS_KEPT);
                }
            }
            _ => {}
        }
    }

    fn rename_load(&mut self, from: &str, to: &str) {
        let swap = |id: &mut String| {
            if id == from {
                *id = to.to_string();
            }
        };
        for w in &mut self.lead_load.waits {
            swap(&mut w.lead);
            swap(&mut w.who);
        }
        for t in self.lead_load.trees.values_mut() {
            swap(&mut t.lead);
        }
        if let Some(at) = self.lead_load.active.remove(from) {
            self.lead_load.active.insert(to.to_string(), at);
        }
    }

    /// After the event's own fold: whether the agent it names works now.
    fn load_after(&mut self, e: &Event, k: &Known) {
        // `agent-fleet rename` and a succession rewrite every record of the state themselves,
        // and only when they are accepted (`State::rename`). Never before the fold: its checks
        // would find the new name here (#2055).
        if let Known::AgentRenamed(d) = k
            && d.rule != RENAME
            && d.rule != SUCCEED
            && let Some(from) = &d.from
        {
            self.rename_load(from, &d.agent);
        }
        let who = match k {
            Known::AgentState(d) => &d.agent,
            Known::AgentSeen(d) => &d.agent,
            Known::AgentUp(d) => &d.agent,
            Known::MsgSent(_) | Known::AskRaised(_) if e.actor.kind == ActorKind::Agent => {
                &e.actor.id
            }
            _ => return,
        };
        let ts = e.ts;
        if let Some(lead) = self.load_lead(who) {
            self.lead_load.active.insert(lead, ts);
        }
        let works = self
            .agents
            .get(who)
            .is_some_and(|a| a.state == AgentState::Working);
        for w in &mut self.lead_load.waits {
            if w.ended.is_some() || w.who != *who {
                continue;
            }
            match w.busy.last_mut() {
                Some((_, end @ None)) if !works => *end = Some(ts),
                Some((_, None)) => {}
                _ if works => w.busy.push((ts, None)),
                _ => {}
            }
            w.busy
                .retain(|(_, end)| end.is_none_or(|end| ts - end <= BUSY_KEPT));
        }
        self.lead_load
            .waits
            .retain(|w| w.ended.is_none_or(|at| ts - at <= ANSWERS_KEPT));
    }
}
