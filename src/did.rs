//! What the fleet did (#2008), read off the log: PRs merged, PRs sent back before the merge, the
//! time from the first `READY` to the merge, and the questions that went to a lead or to the
//! operator, and the time lost waiting (`waiting`). Pure, like the reducer: no I/O, no clock. A `Tally` only grows, so a reader adds
//! what the log got since it last looked. One fact counts once, and a renamed lead is one lead.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::agent_id::short;
use crate::event::{ActorKind, Body, COORDINATOR, Event, Known, Level, PrPhase, Verdict};
use crate::stats::Dist;

pub mod field;
pub mod kinds;
pub mod names;
mod waiting;
pub use waiting::{On, Wait};

/// The event types a `Tally` reads: a reader of the log asks for these and no others.
pub const TYPES: [&str; 25] = [
    "agent.down",
    "agent.renamed",
    "agent.role",
    "agent.state",
    "agent.up",
    "ask.answered",
    "ask.raised",
    "ask.withdrawn",
    "merge.done",
    "msg.sent",
    "pr.state",
    "proc.hung",
    "proc.killed",
    "retire.result",
    "review.posted",
    "review.verdict",
    "spawn.requested",
    "spawn.result",
    "task.assigned",
    "task.created",
    "task.renamed",
    "task.state",
    "task.unassigned",
    "worktree.gone",
    "worktree.state",
];

/// `agent.renamed` of this rule gives a successor the name its predecessor had: the name stays
/// the same lead, so no question moves.
const SUCCEED: &str = crate::state::SUCCEED;

/// The questions to one that is no lead and reports to none.
pub const OTHERS: &str = "Others";

#[derive(Debug, Default, Clone)]
struct Pr {
    /// The forge's title, the newest one a `pr.state` said.
    title: Option<String>,
    /// The first `READY` an agent told for it.
    ready: Option<DateTime<Utc>>,
    merged: Option<DateTime<Utc>>,
    /// The first sign that it was reviewed: a `CHANGES`, a posted review or a merge by the fleet.
    reviewed: Option<DateTime<Utc>>,
    sent_back: bool,
    /// The `CHANGES` that did so.
    changes: Vec<String>,
    /// The agent that told that `READY`, and the task it held then if it held exactly one.
    worker: Option<String>,
    task: Option<String>,
}

impl Pr {
    fn saw(&mut self, at: DateTime<Utc>) {
        self.reviewed = Some(self.reviewed.map_or(at, |r| r.min(at)));
    }

    fn done(&mut self, at: DateTime<Utc>) {
        self.merged = Some(self.merged.map_or(at, |m| m.min(at)));
    }
}

/// One question: its day and whom it was for, `None` the operator.
#[derive(Debug, Clone)]
struct Asked {
    day: NaiveDate,
    lead: Option<String>,
}

/// A question to the operator, as it was raised.
#[derive(Debug, Clone)]
struct Card {
    id: String,
    at: DateTime<Utc>,
    by: String,
    project: String,
}

#[derive(Debug, Default, Clone)]
pub struct Tally {
    /// By `owner/repo` in lower case and number.
    prs: BTreeMap<(String, u64), Pr>,
    asked: Vec<Asked>,
    cards: Vec<Card>,
    /// When each task was made, and the open tasks each agent holds.
    created: BTreeMap<String, DateTime<Utc>>,
    holding: BTreeMap<String, BTreeSet<String>>,
    /// The operator's questions not closed yet, by their `ask.raised` ids.
    open: BTreeSet<String>,
    /// The operator's closed ones, by the day they closed: answered, and taken back unanswered.
    closed: BTreeMap<NaiveDate, (u64, u64)>,
    /// The agents declared of a lead level, now or before, under the name they have now.
    leads: BTreeSet<String>,
    /// Whom each agent reports to; one named there is not a lead by that alone.
    reports_to: BTreeMap<String, String>,
    /// Who holds the root coordinator's role: what the role name `coordinator` means.
    root: Option<String>,
    waiting: waiting::Waiting,
    kinds: kinds::Kinds,
}

impl Tally {
    fn pr(&mut self, repo: &str, pr: u64) -> &mut Pr {
        self.prs.entry((repo.to_ascii_lowercase(), pr)).or_default()
    }

    /// Events are added in log order.
    pub fn add(&mut self, e: &Event) {
        let Body::Known(k) = &e.body else { return };
        let person = e.actor.kind != ActorKind::Host;
        self.kinds.add(e, k);
        match k {
            Known::MsgSent(m) if person => {
                let agent = e.actor.kind == ActorKind::Agent;
                let lead = self.leads.contains(&e.actor.id);
                let to = match &self.root {
                    Some(root) if m.to == COORDINATOR => root.clone(),
                    _ => m.to.clone(),
                };
                if agent {
                    self.waiting.said(&e.actor.id, &m.kind, e.ts);
                    if let Some((repo, n)) = crate::state::pr::pr_of(&m.reference, &m.text) {
                        self.waiting.named(&repo, n, &e.actor.id, lead, e.ts);
                    }
                }
                let waits_on = !lead && self.is_reported_to(&to);
                self.waiting
                    .told(&e.actor.id, &to, &m.kind, agent, waits_on, e.ts);
                let is = |kind: &str| m.kind.eq_ignore_ascii_case(kind);
                if is("ASK") || is("QUESTION") {
                    // The card or lead question raised beside this tell is counted as `ask.raised`.
                    if !crate::asklog::is_ask_tell_of_event(&m.text) {
                        self.told(e, &m.to);
                    }
                    return;
                }
                if !is("READY") && !is("CHANGES") {
                    return;
                }
                let Some((repo, n)) = crate::state::pr::pr_of(&m.reference, &m.text) else {
                    return;
                };
                let at = e.ts;
                if is("READY") {
                    if e.actor.kind == ActorKind::Agent {
                        let task = self
                            .holding
                            .get(&e.actor.id)
                            .filter(|held| held.len() == 1)
                            .and_then(|held| held.first().cloned());
                        let pr = self.pr(&repo, n);
                        if pr.ready.is_none() {
                            pr.ready = Some(at);
                            pr.worker = Some(e.actor.id.clone());
                            pr.task = task;
                        }
                    }
                } else {
                    // Its reference names the change: one that only speaks of a PR in its text, as
                    // of a plan, sends none back, and nor does one after the merge.
                    let named = crate::state::pr::pr_of(&m.reference, "").is_some();
                    let pr = self.pr(&repo, n);
                    if named && pr.merged.is_none() {
                        pr.sent_back = true;
                        pr.changes.push(e.id.clone());
                    }
                    pr.saw(at);
                }
            }
            Known::ReviewVerdict(v) if matches!(v.verdict, Verdict::Ready | Verdict::Changes) => {
                self.waiting.verdict(&v.repo, v.pr, &e.actor.id, e.ts);
            }
            Known::ReviewPosted(r) => self.pr(&r.repo, r.pr).saw(e.ts),
            // No commit: `merge` found the PR closed.
            Known::MergeDone(d) if d.commit.is_some() => {
                self.waiting.merged(&d.repo, d.pr, e.ts);
                let pr = self.pr(&d.repo, d.pr);
                pr.done(e.ts);
                pr.saw(e.ts);
            }
            // Merged on GitHub itself: nothing says it was reviewed.
            Known::PrState(s) => {
                self.waiting
                    .pr_state(&s.repo, s.pr, s.state, s.checks, e.ts);
                if let Some(title) = &s.title {
                    self.pr(&s.repo, s.pr).title = Some(title.for_page().to_string());
                }
                if s.state == PrPhase::Merged {
                    self.pr(&s.repo, s.pr).done(e.ts);
                }
            }
            Known::AskRaised(a) if e.actor.kind == ActorKind::Agent => {
                let operator = a.addressee.is_none();
                if operator {
                    self.open.insert(e.id.clone());
                    self.cards.push(Card {
                        id: e.id.clone(),
                        at: e.ts,
                        by: e.actor.id.clone(),
                        project: e.project.clone(),
                    });
                }
                self.waiting.asked(&e.id, &e.actor.id, operator, e.ts);
                self.asked.push(Asked {
                    day: e.ts.date_naive(),
                    lead: a.addressee.clone(),
                });
            }
            Known::AskAnswered(_) | Known::AskWithdrawn(_) => {
                if let Some(re) = &e.re {
                    self.close(re, k, e.ts);
                    self.waiting.closed(re, e.ts);
                }
            }
            Known::AgentUp(a) => self.waiting.state(&a.agent, Some(a.state), e.ts),
            Known::AgentState(a) => self.waiting.state(&a.agent, Some(a.state), e.ts),
            Known::AgentDown(a) => self.waiting.state(&a.agent, None, e.ts),
            Known::TaskAssigned(a) => {
                if let Some(task) = &e.task {
                    self.waiting.task(task, Some(&a.agent), e.ts);
                    self.give_back(task);
                    let held = self.holding.entry(a.agent.clone()).or_default();
                    held.insert(task.clone());
                }
            }
            Known::TaskUnassigned(_) => {
                if let Some(task) = &e.task {
                    self.waiting.task(task, None, e.ts);
                    self.give_back(task);
                }
            }
            Known::TaskCreated(_) => {
                if let Some(task) = &e.task {
                    self.created.entry(task.clone()).or_insert(e.ts);
                }
            }
            Known::TaskState(t) if t.state.is_terminal() => {
                if let Some(task) = &e.task {
                    self.waiting.task(task, None, e.ts);
                    self.give_back(task);
                }
            }
            Known::TaskRenamed(t) => {
                if let (Some(task), Some(to)) = (&e.task, &t.to) {
                    self.waiting.renamed_task(task, to);
                    self.renamed_task(task, to);
                    self.kinds.renamed_task(task, to);
                }
            }
            Known::AgentRole(r) => {
                match r.level {
                    Some(Level::Implementer) | None => {}
                    Some(level) => {
                        self.leads.insert(r.agent.clone());
                        self.waiting.leads(&r.agent, e.ts);
                        if level == Level::RootCoordinator {
                            self.root = Some(r.agent.clone());
                        }
                    }
                }
                if let Some(lead) = &r.lead {
                    self.reports_to.insert(r.agent.clone(), lead.clone());
                }
            }
            Known::AgentRenamed(r) => {
                if r.rule == SUCCEED {
                    // The predecessor's seat moves aside, then the successor takes the name.
                    if let Some(prev) = &r.prev {
                        self.waiting.rename(&r.agent, prev, e.ts);
                    }
                }
                if let Some(from) = &r.from {
                    self.waiting.rename(from, &r.agent, e.ts);
                    self.kinds.renamed_agent(from, &r.agent);
                    if r.rule != SUCCEED {
                        self.rename(from, &r.agent);
                    }
                }
            }
            _ => {}
        }
    }

    /// No agent holds `task` any more.
    fn give_back(&mut self, task: &str) {
        for held in self.holding.values_mut() {
            held.remove(task);
        }
    }

    fn renamed_task(&mut self, from: &str, to: &str) {
        if let Some(at) = self.created.remove(from) {
            self.created.insert(to.to_string(), at);
        }
        for held in self.holding.values_mut() {
            if held.remove(from) {
                held.insert(to.to_string());
            }
        }
        let done = self.prs.values_mut().filter_map(|p| p.task.as_mut());
        for task in done.filter(|t| *t == from) {
            *task = to.to_string();
        }
    }

    /// One of the operator's questions is closed. One raised again in place of another is
    /// counted as the new one only, where the withdrawal says it was replaced.
    fn close(&mut self, ask: &str, how: &Known, at: DateTime<Utc>) {
        if !self.open.remove(ask) {
            return;
        }
        let answered = match how {
            Known::AskWithdrawn(d) => {
                let answered = crate::asklog::chat_answer(d).is_some();
                if !answered && d.reason.to_lowercase().contains("replace") {
                    // The one raised in its place is the question the person saw.
                    self.cards.retain(|c| c.id != ask);
                    return;
                }
                answered
            }
            _ => true,
        };
        let day = self.closed.entry(at.date_naive()).or_default();
        if answered {
            day.0 += 1;
        } else {
            day.1 += 1;
        }
    }

    /// A question told to a lead by one who is none: an implementer's.
    fn told(&mut self, e: &Event, to: &str) {
        if self.leads.contains(&e.actor.id) {
            return;
        }
        let to = match &self.root {
            Some(root) if to == COORDINATOR => root,
            _ => to,
        };
        if self.is_reported_to(to) {
            self.asked.push(Asked {
                day: e.ts.date_naive(),
                lead: Some(to.to_string()),
            });
        }
    }

    /// A lead, or one an agent reports to, or the role name of the root.
    fn is_reported_to(&self, agent: &str) -> bool {
        agent == COORDINATOR
            || self.leads.contains(agent)
            || self.reports_to.values().any(|lead| lead == agent)
    }

    /// Under whom a question to `to` counts: `to` if it was declared a lead, else the first lead
    /// above it, else `OTHERS`.
    fn counted_under<'a>(&'a self, mut to: &'a str) -> &'a str {
        let mut seen = BTreeSet::new();
        while !self.leads.contains(to) && to != COORDINATOR && seen.insert(to) {
            match self.reports_to.get(to) {
                Some(lead) => to = lead,
                None => return OTHERS,
            }
        }
        if self.leads.contains(to) || to == COORDINATOR {
            to
        } else {
            OTHERS
        }
    }

    fn rename(&mut self, from: &str, to: &str) {
        let workers = self.prs.values_mut().filter_map(|p| p.worker.as_mut());
        let askers = self.cards.iter_mut().map(|c| &mut c.by);
        for agent in workers.chain(askers).filter(|a| *a == from) {
            *agent = to.to_string();
        }
        if let Some(tasks) = self.holding.remove(from) {
            self.holding
                .entry(to.to_string())
                .or_default()
                .extend(tasks);
        }
        for lead in self.asked.iter_mut().filter_map(|a| a.lead.as_mut()) {
            if lead == from {
                *lead = to.to_string();
            }
        }
        if self.leads.remove(from) {
            self.leads.insert(to.to_string());
        }
        if let Some(lead) = self.reports_to.remove(from) {
            self.reports_to.insert(to.to_string(), lead);
        }
        for lead in self.reports_to.values_mut().filter(|l| *l == from) {
            *lead = to.to_string();
        }
        if self.root.as_deref() == Some(from) {
            self.root = Some(to.to_string());
        }
    }

    pub fn report(&self, now: DateTime<Utc>) -> Report {
        let day = |at: DateTime<Utc>| at.date_naive();
        let prs: Vec<Done> = self
            .prs
            .iter()
            .filter(|(_, p)| p.merged.is_some() || p.reviewed.is_some())
            .map(|((repo, pr), p)| Done {
                repo: repo.clone(),
                pr: *pr,
                merged: p.merged.map(day),
                ready_min: p
                    .ready
                    .zip(p.merged)
                    .filter(|(ready, merged)| ready <= merged)
                    .map(|(ready, merged)| (merged - ready).num_minutes() as u64),
                reviewed: p.reviewed.map(day),
                sent_back: p.sent_back,
            })
            .collect();
        let mut asked: BTreeMap<(NaiveDate, Option<&str>), u64> = BTreeMap::new();
        for a in &self.asked {
            let under = a.lead.as_deref().map(|to| self.counted_under(to));
            *asked.entry((a.day, under)).or_default() += 1;
        }
        let waits = self.waiting.report(now);
        let first = |to_lead: bool| {
            self.asked
                .iter()
                .filter(|a| a.lead.is_some() == to_lead)
                .map(|a| a.day)
                .min()
        };
        Report {
            today: now.date_naive(),
            since: Since {
                merges: prs.iter().filter_map(|p| p.merged).min(),
                reviews: prs.iter().filter_map(|p| p.reviewed).min(),
                asked_operator: first(false),
                asked_leads: first(true),
                waiting: waits.iter().map(|w| w.day).min(),
            },
            answers: Some(Answers {
                open: self.open.len() as u64,
                days: self
                    .closed
                    .iter()
                    .map(|(&day, &(answered, back))| AnswerDay {
                        day,
                        answered,
                        back,
                    })
                    .collect(),
            }),
            prs,
            questions: asked
                .into_iter()
                .map(|((day, lead), n)| Questions {
                    day,
                    lead: lead.map(String::from),
                    n,
                })
                .collect(),
            waits,
            kinds: None,
        }
    }
}

/// `GET /did` and `agent-fleet stats --did`. The days are UTC.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub today: NaiveDate,
    /// The day each number is first recorded; absent where the log has none.
    pub since: Since,
    /// The PRs merged or reviewed.
    pub prs: Vec<Done>,
    /// By day and whom they were for.
    pub questions: Vec<Questions>,
    /// By day and whom the agents waited for. Absent from a hub from before.
    #[serde(default)]
    pub waits: Vec<Wait>,
    /// What became of the operator's questions. Absent from a hub from before, whose
    /// `questions` for the operator are every card raised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<Answers>,
    /// What the fleet did for the person, by kind. Absent from a hub from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<kinds::Report>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answers {
    /// Raised and not closed now.
    pub open: u64,
    pub days: Vec<AnswerDay>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnswerDay {
    /// The day the questions were closed.
    pub day: NaiveDate,
    /// On the card, or in chat with the answer on record.
    pub answered: u64,
    /// Withdrawn before an answer.
    pub back: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Since {
    pub merges: Option<NaiveDate>,
    pub reviews: Option<NaiveDate>,
    pub asked_operator: Option<NaiveDate>,
    pub asked_leads: Option<NaiveDate>,
    #[serde(default)]
    pub waiting: Option<NaiveDate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Done {
    pub repo: String,
    pub pr: u64,
    pub merged: Option<NaiveDate>,
    /// Minutes from the first `READY` to the merge.
    pub ready_min: Option<u64>,
    pub reviewed: Option<NaiveDate>,
    /// It got at least one `CHANGES`.
    pub sent_back: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Questions {
    pub day: NaiveDate,
    /// `None`: the operator; `OTHERS`: an agent under no lead.
    pub lead: Option<String>,
    pub n: u64,
}

/// Whether a day is in a period.
type Within<'a> = &'a dyn Fn(NaiveDate) -> bool;

/// The same numbers over the last 7 and 30 days, today counted, and all of the log.
pub fn render(r: &Report) -> String {
    let periods = [
        ("7 days", Some(7)),
        ("30 days", Some(30)),
        ("all time", None),
    ]
    .map(|(name, days): (&str, Option<u64>)| {
        let start = days.map(|n| r.today - chrono::Days::new(n - 1));
        (name, move |d: NaiveDate| start.is_none_or(|s| d >= s))
    });
    let mut out = format!("{:<28}", "what the fleet did");
    for (name, _) in &periods {
        out.push_str(&format!("{name:>10}"));
    }
    out.push('\n');
    let mut row = |label: &str, of: &dyn Fn(Within) -> String| {
        out.push_str(&format!("{label:<28}"));
        for (_, within) in &periods {
            out.push_str(&format!("{:>10}", of(within)));
        }
        out.push('\n');
    };
    let merged = |within: Within| -> Vec<&Done> {
        r.prs
            .iter()
            .filter(|p| p.merged.is_some_and(within))
            .collect()
    };
    let reviewed = |within: Within| -> Vec<&Done> {
        r.prs
            .iter()
            .filter(|p| p.reviewed.is_some_and(within))
            .collect()
    };
    let asked = |within: &dyn Fn(NaiveDate) -> bool, lead: &dyn Fn(Option<&str>) -> bool| -> u64 {
        r.questions
            .iter()
            .filter(|q| within(q.day) && lead(q.lead.as_deref()))
            .map(|q| q.n)
            .sum()
    };
    let ready =
        |within: Within| Dist::of(merged(within).iter().filter_map(|p| p.ready_min).collect());
    row("PRs merged", &|w| merged(w).len().to_string());
    row("reviewed PRs", &|w| reviewed(w).len().to_string());
    row("  of them sent back", &|w| {
        reviewed(w)
            .iter()
            .filter(|p| p.sent_back)
            .count()
            .to_string()
    });
    row("READY to merged, p50 min", &|w| ready(w).p50.to_string());
    row("READY to merged, p90 min", &|w| ready(w).p90.to_string());
    match &r.answers {
        Some(a) => {
            let of = |w: Within, back: bool| -> String {
                let days = a.days.iter().filter(|d| w(d.day));
                let n: u64 = days.map(|d| if back { d.back } else { d.answered }).sum();
                n.to_string()
            };
            row("questions you answered", &|w| of(w, false));
            row("  taken back unanswered", &|w| of(w, true));
        }
        None => row("cards raised", &|w| asked(w, &|l| l.is_none()).to_string()),
    }
    row("questions to a lead", &|w| {
        asked(w, &|l| l.is_some()).to_string()
    });
    let leads: BTreeSet<&str> = r
        .questions
        .iter()
        .filter_map(|q| q.lead.as_deref())
        .collect();
    for lead in leads {
        row(&format!("  {}", short(lead)), &|w| {
            asked(w, &|l| l == Some(lead)).to_string()
        });
    }
    // The last row is apart: a lead with nothing else to wait for waits for its team's work.
    let waiting = [
        ("hours waiting for you", On::Operator, None),
        ("hours waiting for CI", On::Ci, None),
        ("hours waiting for a lead", On::Lead, None),
        ("hours waiting, not known", On::Unknown, Some(false)),
        ("hours a lead stood, team", On::Unknown, Some(true)),
    ];
    // A hub from before counts no waiting: no rows, not zeros.
    for (label, on, lead) in waiting.into_iter().filter(|_| r.since.waiting.is_some()) {
        row(label, &|w| {
            let seconds: u64 = r
                .waits
                .iter()
                .filter(|x| x.on == on && lead.is_none_or(|l| x.lead == l) && w(x.day))
                .map(|x| x.seconds)
                .sum();
            (seconds / 3600).to_string()
        });
    }
    // A hub from before counts none of these: no rows, not zeros.
    if let Some(k) = &r.kinds {
        kinds::rows(k, &mut out);
    }
    let since = |label: &str, day: Option<NaiveDate>| {
        day.map_or_else(String::new, |d| format!("  {label} {d}\n"))
    };
    out.push_str("recorded since:\n");
    out.push_str(&since("merges", r.since.merges));
    out.push_str(&since("reviews", r.since.reviews));
    if let Some(a) = &r.answers {
        out.push_str(&format!("open now: {}\n", a.open));
    }
    out.push_str(&since("questions to you", r.since.asked_operator));
    out.push_str(&since("questions to a lead", r.since.asked_leads));
    out.push_str(&since("waiting", r.since.waiting));
    for (label, day) in r.kinds.iter().flat_map(|k| k.since.days()) {
        out.push_str(&since(label, day));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAD: &str = "agent:h/s/lead";
    const WORKER: &str = "agent:h/s/worker";

    fn event(n: u32, day: u32, kind: &str, actor: &str, body: serde_json::Value) -> Event {
        let mut v = serde_json::json!({
            "id": format!("01J{n:023}"), "v": 1, "ts": format!("2026-03-{day:02}T10:{n:02}:00Z"),
            "actor": {"kind": kind, "id": actor}, "project": "p",
        });
        v.as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    fn tell(n: u32, day: u32, from: &str, to: &str, kind: &str, text: &str) -> Event {
        let body = serde_json::json!({"type": "msg.sent",
            "data": {"to": to, "kind": kind, "ref": "o/r#1", "text": text}});
        event(n, day, "agent", from, body)
    }

    fn role(n: u32, agent: &str, level: &str) -> Event {
        let body = serde_json::json!({"type": "agent.role",
            "data": {"agent": agent, "level": level}});
        event(n, 1, "host", "host:h", body)
    }

    fn tally(events: Vec<Event>) -> Report {
        let mut t = Tally::default();
        for e in &events {
            assert!(matches!(e.body, Body::Known(_)), "{e:?}");
            t.add(e);
        }
        t.report("2026-03-20T12:00:00Z".parse().unwrap())
    }

    /// A PR told ready twice, sent back twice, merged by the fleet and then seen merged on
    /// GitHub is one of each. One merged on GitHub alone was not reviewed here, and a closed one
    /// is not merged.
    #[test]
    fn one_fact_counts_once() {
        let done = |n, pr, commit: serde_json::Value| {
            let body = serde_json::json!({"type": "merge.done",
                "data": {"repo": "O/R", "pr": pr, "sha": "a".repeat(40), "commit": commit}});
            event(n, 3, "agent", LEAD, body)
        };
        let seen = |n, pr| {
            let body = serde_json::json!({"type": "pr.state",
                "data": {"repo": "o/r", "pr": pr, "state": "merged"}});
            event(n, 4, "host", "host:h", body)
        };
        let r = tally(vec![
            tell(1, 2, WORKER, LEAD, "READY", "ready"),
            tell(2, 2, LEAD, WORKER, "CHANGES", "one"),
            tell(3, 2, WORKER, LEAD, "READY", "again"),
            tell(4, 2, LEAD, WORKER, "CHANGES", "two"),
            done(5, 1, "c".repeat(40).into()),
            seen(6, 1),
            seen(7, 2),
            seen(8, 2),
            done(9, 3, serde_json::Value::Null),
        ]);
        let got: Vec<_> = r
            .prs
            .iter()
            .map(|p| (p.pr, p.merged.is_some(), p.reviewed.is_some(), p.sent_back))
            .collect();
        assert_eq!(got, [(1, true, true, true), (2, true, false, false)]);
        // From the first READY, a day before.
        assert_eq!(r.prs[0].ready_min, Some(24 * 60 + 4));
        assert_eq!(r.since.merges, r.prs[0].merged);
    }

    #[test]
    fn questions_go_to_a_lead_or_the_operator_and_a_renamed_lead_is_one() {
        let ask = |n, to: Option<&str>| {
            let mut data = serde_json::json!({"question": "?", "options": []});
            if let Some(to) = to {
                data["addressee"] = to.into();
            }
            event(
                n,
                6,
                "agent",
                WORKER,
                serde_json::json!({"type": "ask.raised", "data": data}),
            )
        };
        let renamed = {
            let body = serde_json::json!({"type": "agent.renamed", "data": {
                "agent": "agent:h/s/boss", "pane": "1", "from": LEAD, "rule": "rename"}});
            event(20, 7, "host", "host:h", body)
        };
        let r = tally(vec![
            role(1, LEAD, "implementation-lead"),
            role(2, "agent:h/s/root", "root-coordinator"),
            tell(3, 5, WORKER, LEAD, "ASK", "which?"),
            tell(4, 5, WORKER, COORDINATOR, "QUESTION", "and?"),
            // Not an implementer's, not to a lead, and the tell of a card.
            tell(5, 5, LEAD, "agent:h/s/root", "ASK", "a lead's own"),
            tell(6, 5, WORKER, "agent:h/s/peer", "ASK", "a peer"),
            tell(
                7,
                5,
                WORKER,
                LEAD,
                "ASK",
                &format!("x {}", crate::asklog::CARD_MARK),
            ),
            ask(8, None),
            ask(9, Some(LEAD)),
            tell(
                10,
                6,
                WORKER,
                LEAD,
                "ASK",
                &format!("y {}", crate::state::how_to_answer("q")),
            ),
            renamed,
            tell(21, 8, WORKER, "agent:h/s/boss", "ASK", "later"),
        ]);
        let got: Vec<_> = r
            .questions
            .iter()
            .map(|q| (q.day.format("%d").to_string(), q.lead.as_deref(), q.n))
            .collect();
        let day = |d: &str| d.to_string();
        assert_eq!(
            got,
            [
                (day("05"), Some("agent:h/s/boss"), 1),
                (day("05"), Some("agent:h/s/root"), 1),
                (day("06"), None, 1),
                (day("06"), Some("agent:h/s/boss"), 1),
                (day("08"), Some("agent:h/s/boss"), 1),
            ]
        );
        let text = render(&r);
        assert!(
            text.contains("questions to a lead                  0         4         4\n"),
            "{text}"
        );
        assert!(
            text.contains("questions you answered               0         0         0\n")
                && text.contains("open now: 1\n"),
            "{text}"
        );
        let mut old = r.clone();
        old.answers = None;
        let text = render(&old);
        assert!(
            text.contains("cards raised                         0         1         1\n"),
            "{text}"
        );
        let mut before = r.clone();
        before.since.waiting = None;
        assert!(!render(&before).contains("hours"), "{}", render(&before));
    }

    /// One agent with a task stands still for a day: each hour counts once, for the first of the
    /// operator, CI and a lead that it waits for, and nothing counts while it works, has no task
    /// or is down.
    #[test]
    fn time_lost_waiting_counts_once_and_only_with_a_task() {
        let at = |h: u32, actor: &str, kind: &str, data: serde_json::Value| {
            let v = serde_json::json!({
                "id": format!("01J{h:023}"), "v": 1, "ts": format!("2026-03-02T{h:02}:00:00Z"),
                "actor": {"kind": kind, "id": actor}, "project": "p", "task": "task:p/1",
                "re": format!("01J{:023}", 5), "type": data["type"], "data": data["data"],
            });
            serde_json::from_value::<Event>(v).unwrap()
        };
        let state = |h, state: &str| {
            let d = serde_json::json!({"type": "agent.state",
                "data": {"agent": WORKER, "state": state}});
            at(h, "host:h", "host", d)
        };
        let pr = |h, checks: &str| {
            let d = serde_json::json!({"type": "pr.state",
                "data": {"repo": "o/r", "pr": 1, "state": "open", "checks": checks}});
            at(h, "host:h", "host", d)
        };
        let said = |h, from: &str, to: &str, kind: &str| {
            let d = serde_json::json!({"type": "msg.sent",
                "data": {"to": to, "kind": kind, "ref": "o/r#1", "text": "x"}});
            at(h, from, "agent", d)
        };
        let events = vec![
            // Still for an hour before it has a task: not counted.
            state(0, "idle"),
            at(
                1,
                LEAD,
                "agent",
                serde_json::json!({"type": "task.assigned",
                "data": {"agent": WORKER}}),
            ),
            // 1-2 nobody known, then CI from 2.
            said(2, WORKER, LEAD, "REPORT"),
            pr(2, "pending"),
            // 5-7 the operator, over CI.
            at(
                5,
                WORKER,
                "agent",
                serde_json::json!({"type": "ask.raised",
                "data": {"question": "?", "options": []}}),
            ),
            at(
                7,
                "human:o",
                "human",
                serde_json::json!({"type": "ask.withdrawn",
                "data": {"reason": "answered"}}),
            ),
            pr(8, "pass"),
            // 8-9 nobody, READY at 9: the lead until it works again at 12.
            said(9, WORKER, LEAD, "READY"),
            state(12, "working"),
            state(13, "done"),
            // 13-14 the lead still, CHANGES at 14: nobody, down at 15.
            said(14, LEAD, WORKER, "CHANGES"),
            at(
                15,
                "host:h",
                "host",
                serde_json::json!({"type": "agent.down",
                "data": {"agent": WORKER}}),
            ),
        ];
        let mut t = Tally::default();
        t.add(&role(30, LEAD, "implementation-lead"));
        events.iter().for_each(|e| t.add(e));
        let r = t.report("2026-03-03T00:00:00Z".parse().unwrap());
        let hours = |on| {
            r.waits
                .iter()
                .filter(|w| w.on == on)
                .map(|w| w.seconds as f64 / 3600.0)
                .sum::<f64>()
        };
        assert_eq!(
            [On::Operator, On::Ci, On::Lead, On::Unknown].map(hours),
            [2.0, 4.0, 4.0, 3.0]
        );
        assert!(render(&r).contains("hours waiting for CI"));
    }

    /// The operator's questions by what became of them: an answer on the card or in chat, taken
    /// back without one, or open. A replaced card is its successor, and no other's is counted.
    #[test]
    fn what_became_of_the_operators_questions() {
        let ask = |n, addressee: Option<&str>| {
            let mut data = serde_json::json!({"question": "?"});
            if let Some(a) = addressee {
                data["addressee"] = a.into();
            }
            event(
                n,
                1,
                "agent",
                WORKER,
                serde_json::json!({"type": "ask.raised", "data": data}),
            )
        };
        let close = |n, of: u32, actor: &str, kind: &str, data: serde_json::Value| {
            let body = serde_json::json!({"type": kind, "data": data});
            let mut e = event(n, 3, actor, WORKER, body);
            e.re = Some(format!("01J{of:023}"));
            e
        };
        let back = |n, of, data| close(n, of, "agent", "ask.withdrawn", data);
        let r = tally(vec![
            ask(1, None),
            ask(2, None),
            ask(3, None),
            ask(4, None),
            ask(5, None),
            ask(6, None),
            ask(7, Some(LEAD)),
            close(
                11,
                1,
                "human",
                "ask.answered",
                serde_json::json!({"answer": "yes", "msg": "m"}),
            ),
            back(
                12,
                2,
                serde_json::json!({"reason": "Answered in chat: yes"}),
            ),
            back(
                13,
                3,
                serde_json::json!({"reason": "settled", "answer": "no"}),
            ),
            back(14, 4, serde_json::json!({"reason": "no longer needed"})),
            back(
                15,
                5,
                serde_json::json!({"reason": "replaced by a better card"}),
            ),
            // One for a lead, and a second close, count nothing.
            back(16, 7, serde_json::json!({"reason": "no longer needed"})),
            back(17, 4, serde_json::json!({"reason": "again"})),
        ]);
        let a = r.answers.unwrap();
        assert_eq!(a.open, 1);
        let got: Vec<_> = a
            .days
            .iter()
            .map(|d| (d.day.to_string(), d.answered, d.back))
            .collect();
        assert_eq!(got, [("2026-03-03".to_string(), 3, 1)]);
    }

    /// An implementer that another reports to is no lead: a question to it counts under its own
    /// lead, or with none under `Others`, and its own questions are still an implementer's.
    #[test]
    fn one_only_named_as_a_lead_is_no_lead() {
        let under = |n, agent: &str, lead: &str| {
            let body = serde_json::json!({"type": "agent.role",
                "data": {"agent": agent, "level": "implementer", "lead": lead}});
            event(n, 1, "host", "host:h", body)
        };
        let r = tally(vec![
            role(1, LEAD, "implementation-lead"),
            under(2, WORKER, LEAD),
            under(3, "agent:h/s/helper", WORKER),
            under(4, "agent:h/s/lone-helper", "agent:h/s/lone"),
            tell(5, 5, "agent:h/s/helper", WORKER, "ASK", "to my maker"),
            tell(
                6,
                5,
                "agent:h/s/lone-helper",
                "agent:h/s/lone",
                "ASK",
                "to mine",
            ),
            tell(7, 5, WORKER, LEAD, "ASK", "mine"),
        ]);
        let got: Vec<_> = r
            .questions
            .iter()
            .map(|q| (q.lead.as_deref(), q.n))
            .collect();
        assert_eq!(got, [(Some(OTHERS), 1), (Some(LEAD), 2)]);
    }

    /// Nothing counts for one whose work has ended: it stands `done` or `idle` after its `DONE`
    /// or with its PR merged, the task only never closed. New work counts again, and an `ACK`
    /// settles nothing.
    #[test]
    fn an_agent_whose_work_ended_waits_for_nobody() {
        let at = |h: u32, actor: &str, data: serde_json::Value| {
            let kind = if actor == "host:h" { "host" } else { "agent" };
            let v = serde_json::json!({
                "id": format!("01J{h:023}"), "v": 1, "ts": format!("2026-03-02T{h:02}:00:00Z"),
                "actor": {"kind": kind, "id": actor}, "project": "p",
                "task": format!("task:p/{}", h / 10), "type": data["type"], "data": data["data"],
            });
            serde_json::from_value::<Event>(v).unwrap()
        };
        let task = |h| {
            let d = serde_json::json!({"type": "task.assigned", "data": {"agent": WORKER}});
            at(h, LEAD, d)
        };
        let state = |h, state: &str| {
            let d = serde_json::json!({"type": "agent.state",
                "data": {"agent": WORKER, "state": state}});
            at(h, "host:h", d)
        };
        let said = |h, from: &str, to: &str, kind: &str| {
            let d = serde_json::json!({"type": "msg.sent",
                "data": {"to": to, "kind": kind, "ref": "o/r#1", "text": "x"}});
            at(h, from, d)
        };
        let merged = serde_json::json!({"type": "pr.state",
            "data": {"repo": "o/r", "pr": 1, "state": "merged"}});
        let mut t = Tally::default();
        t.add(&role(30, LEAD, "implementation-lead"));
        for e in [
            task(1),
            // 2-4 for the lead: the ACK at 3 is no answer.
            said(2, WORKER, LEAD, "READY"),
            state(2, "done"),
            said(3, LEAD, WORKER, "ACK"),
            // Merged at 4: nothing until new work at 10.
            at(4, "host:h", merged),
            task(10),
            // 10-12 nobody known; its DONE at 12 ends that.
            said(12, WORKER, LEAD, "DONE"),
            // Blocked is waiting, whatever it said: 14-15.
            state(14, "blocked"),
            state(15, "done"),
        ] {
            t.add(&e);
        }
        let got: Vec<_> = t
            .report("2026-03-03T00:00:00Z".parse().unwrap())
            .waits
            .iter()
            .map(|w| (w.on, w.seconds / 3600))
            .collect();
        assert_eq!(got, [(On::Lead, 2), (On::Unknown, 3)]);
    }

    #[test]
    fn a_verdict_of_the_lead_settles_the_wait_for_it() {
        let at = |h: u32, actor: &str, data: serde_json::Value| {
            let v = serde_json::json!({
                "id": format!("01J{h:023}"), "v": 1, "ts": format!("2026-03-02T{h:02}:00:00Z"),
                "actor": {"kind": "agent", "id": actor}, "project": "p", "task": "task:p/1",
                "type": data["type"], "data": data["data"],
            });
            serde_json::from_value::<Event>(v).unwrap()
        };
        let mut t = Tally::default();
        t.add(&role(30, LEAD, "implementation-lead"));
        for e in [
            at(
                1,
                LEAD,
                serde_json::json!({"type": "task.assigned", "data": {"agent": WORKER}}),
            ),
            at(
                2,
                WORKER,
                serde_json::json!({"type": "msg.sent", "data":
                {"to": LEAD, "kind": "READY", "ref": "o/r#1", "text": "x"}}),
            ),
            at(
                2,
                WORKER,
                serde_json::json!({"type": "agent.state", "data":
                {"agent": WORKER, "state": "idle"}}),
            ),
            at(
                5,
                LEAD,
                serde_json::json!({"type": "review.verdict", "data":
                {"repo": "o/r", "pr": 1, "sha": "a".repeat(40), "verdict": "changes"}}),
            ),
            at(
                6,
                WORKER,
                serde_json::json!({"type": "agent.state", "data":
                {"agent": WORKER, "state": "working"}}),
            ),
        ] {
            assert!(matches!(e.body, Body::Known(_)), "{e:?}");
            t.add(&e);
        }
        let got: Vec<_> = t
            .report("2026-03-03T00:00:00Z".parse().unwrap())
            .waits
            .iter()
            .map(|w| (w.on, w.seconds / 3600))
            .collect();
        assert_eq!(got, [(On::Lead, 3), (On::Unknown, 1)]);
    }
}
