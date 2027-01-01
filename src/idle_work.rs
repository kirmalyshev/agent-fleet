//! Agents at rest beside work nobody has (#2576): why each one rests, which pieces of work have
//! no agent, and whom to tell. Pure: it starts nobody and gives nothing.
//!
//! `rest` and `Work` are for every reader that asks why an agent stands or what is left to do.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::agent_id::short;
use crate::doctor::AgentHold;
use crate::event::{AgentState, ForgeTitle, Level};
use crate::issue_list::List;
use crate::lead_advice::{Lead, OLD};
use crate::pr_lifecycle::{PrLifecycle, ToldSince, VerdictState};
use crate::quota_pace::Pace;
use crate::state::State;

mod let_go;
pub use let_go::let_go;

/// A context this big is summarized soon, so the next piece goes to a fresh agent. No program
/// states a limit for a worker: this is the size at which the fleet hands its coordinator over.
const FULL: u64 = crate::fleet_config::DEFAULT_ROTATE_AT_TOKENS;
/// A background job of its own explains a rest this long, and no longer.
const OWN_JOB: Duration = Duration::minutes(60);
/// What its lead told it is still being taken up this long.
const TOLD: Duration = Duration::minutes(30);
/// How long an agent stands, and nobody under its lead works, before the lead is told.
const STANDS: Duration = Duration::minutes(15);
/// A lead that started something this short ago is at it.
const STARTED: Duration = Duration::minutes(60);
/// The coordinator hears it when the lead has started nothing for this long after its ring.
const THEN_ROOT: Duration = Duration::minutes(30);
/// One lead is not told again, and the coordinator gets no second line over all leads, before.
const AGAIN: Duration = Duration::hours(4);
/// The line over all leads: this many agents, each at rest for this long.
const MANY: usize = 3;
pub(crate) const LONG: Duration = Duration::minutes(60);
/// What this pass named is left out elsewhere for so long.
const NAMED_FOR: Duration = Duration::days(1);
/// A ring names this many pieces of work.
const NAMED: usize = 3;

/// Why an agent that does not work rests: the first that fits, in this order. Worked out from
/// the state, never stored.
#[derive(Debug, Clone, PartialEq)]
pub enum Why {
    /// Its account or program is out of quota.
    Limit,
    /// A question of its own, or its program's, is open.
    Asked,
    /// A blocker, a dependency, a declared wait or the word of its lead that it rests, in its
    /// words. The last of these comes after what the agent has to answer.
    Held(String),
    OwnJob,
    /// CHANGES stand on its pull request, or a tell asked for some after its READY.
    ReviewToAnswer,
    /// Its READY waits for a verdict.
    InReview,
    /// Its lead told it something a moment ago.
    Told,
    /// An open task and no READY: `IDLE` is about that.
    OwesTask,
    /// It holds no task and handed nothing in: the cleanup's.
    Ended,
    /// Could take more, but its context is full: a fresh agent is the answer.
    Full,
    /// Could take more.
    Free,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rest {
    pub why: Why,
    /// `None`: nothing says since when (a dependency, an outage nobody reported the start of).
    pub since: Option<DateTime<Utc>>,
}

impl Why {
    /// Whether nothing explains the rest.
    pub fn unexplained(&self) -> bool {
        matches!(self, Why::Full | Why::Free)
    }
}

/// What the open pull requests of an agent wait for.
#[derive(Default)]
struct OnPrs<'a> {
    /// Since when it has CHANGES to answer.
    changes: Option<DateTime<Utc>>,
    /// Those it said READY for.
    ready: Vec<&'a str>,
    /// When it said a READY that has no verdict.
    unjudged: Option<DateTime<Utc>>,
    refused: bool,
}

impl<'a> OnPrs<'a> {
    fn read(s: &'a State, id: &str) -> Self {
        let mut out = Self::default();
        let mine = s.prs.iter().filter_map(|(key, p)| match p {
            PrLifecycle::Open(o) if o.implementer.as_deref() == Some(id) => Some((key, o)),
            _ => None,
        });
        for (key, pr) in mine {
            if let VerdictState::Changes { at, .. } = &pr.verdict {
                out.changes = out.changes.or(Some(*at));
            }
            out.refused |= matches!(pr.verdict, VerdictState::Refused { .. });
            let Some(r) = &pr.ready else {
                continue;
            };
            out.ready.push(key);
            // A tell writes no verdict (#3185). A report or a READY verdict since answers it.
            if let Some(ToldSince::Changes(at)) = r.told
                && s.reports.get(id).is_none_or(|said| said.since < at)
                && !matches!(&pr.verdict, VerdictState::Ready { at: judged, .. } if *judged >= at)
            {
                out.changes = out.changes.or(Some(at));
            }
            if pr.verdict == VerdictState::None {
                out.unjudged = Some(r.at);
            }
        }
        out
    }

    /// The pull request it said READY for, when every one of its own has its yes.
    fn judged_ready(&self) -> Option<&'a str> {
        let waits = self.changes.is_some() || self.unjudged.is_some() || self.refused;
        self.ready.first().copied().filter(|_| !waits)
    }
}

/// Why `id` rests; `None` when it works or is not up.
pub fn rest(s: &State, id: &str, now: DateTime<Utc>) -> Option<Rest> {
    let a = s.agents.get(id)?;
    if a.state == AgentState::Working {
        return None;
    }
    let idle = Some(a.since);
    let say = |why, since| Some(Rest { why, since });
    if s.stopped_on_account(id) || crate::state::limited(s, id, now) {
        let row = a.kind.as_ref().map(|k| format!("{}:{k}", a.host));
        let row = row.and_then(|k| s.quotas.get(&k));
        return say(Why::Limit, row.and_then(|q| q.exhausted_since));
    }
    let open = s.asks.values().filter_map(|q| q.open());
    let asked = open.filter(|q| q.by == id).map(|q| q.since).min();
    let told_lead = s.unanswered(&a.host, now, Duration::zero());
    let waits = told_lead.into_iter().find(|(who, _)| *who == id);
    if let Some(since) = asked.or(waits.map(|(_, w)| w.since)) {
        return say(Why::Asked, Some(since));
    }
    if !matches!(a.state, AgentState::Idle | AgentState::Done) {
        return say(Why::Asked, idle);
    }
    let (kept, held): (Vec<_>, Vec<_>) =
        crate::doctor::holds_of(s, id, now).partition(|h| matches!(h, AgentHold::Kept { .. }));
    let held_by = |h: &AgentHold| say(Why::Held(h.text()), h.since());
    if let Some(h) = held.first() {
        return held_by(h);
    }
    if a.bg_job && now - a.since < OWN_JOB {
        return say(Why::OwnJob, idle);
    }
    let prs = OnPrs::read(s, id);
    if let Some(at) = prs.changes {
        return say(Why::ReviewToAnswer, Some(at));
    }
    let (ready, unjudged) = (!prs.ready.is_empty(), prs.unjudged);
    if crate::idle::told_unanswered(s, id, a) && now - a.since < TOLD {
        return say(Why::Told, s.told.get(id).copied());
    }
    // It explains the rest alone: what the agent has to answer comes first.
    if let Some(h) = kept.first() {
        return held_by(h);
    }
    if unjudged.is_some() {
        return say(Why::InReview, unjudged);
    }
    let holds_task = (s.tasks.values()).any(|t| t.owner() == Some(id) && !t.state().is_terminal());
    match (holds_task, ready) {
        (true, false) => return say(Why::OwesTask, idle),
        (false, false) => return say(Why::Ended, idle),
        _ => {}
    }
    let full =
        s.context.get(id).is_some_and(|c| c.tokens >= FULL) || s.compactions.contains_key(id);
    say(if full { Why::Full } else { Why::Free }, idle)
}

/// A piece of work no agent has.
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    /// The task's id, also of an issue that is no task yet.
    pub task: String,
    /// What a person calls it: `owner/name#n`, or the task.
    pub name: String,
    /// For the board alone: of an issue it is a stranger's words.
    pub title: ForgeTitle,
    /// The title a ring may quote: that of a task somebody in the fleet named.
    pub said: Option<String>,
    /// Why this one, with no word of an issue's title; `None` where only its date speaks for it.
    pub why: Option<String>,
}

/// What the pass over the red gates found a moment ago, which the state may not say yet.
#[derive(Debug, Clone, Default)]
pub struct Gates {
    /// The tasks it ended.
    pub ended: BTreeSet<String>,
    /// The open tasks whose gate is green again, and at which commit (#3030).
    pub green: BTreeMap<String, String>,
}

/// What of the work has no agent, read once for all leads.
pub struct Work<'a> {
    s: &'a State,
    gates: &'a Gates,
    list: &'a List,
    tasks: Vec<(&'a str, &'a crate::state::Task)>,
    issues: Vec<(&'a str, u64)>,
}

impl<'a> Work<'a> {
    pub fn read(s: &'a State, list: &'a List, gates: &'a Gates, now: DateTime<Utc>) -> Self {
        let mut tasks = crate::lead_advice::unheld_now(s, now);
        tasks.retain(|(id, _)| !gates.ended.contains(*id));
        let linked: BTreeSet<String> = (s.tasks.values())
            .filter_map(|t| Some(t.url.as_deref()?.to_lowercase()))
            .collect();
        let known = |repo: &str, n: u64| {
            s.tasks.contains_key(&crate::state::task_id(repo, n))
                || linked.contains(&format!("https://github.com/{repo}/issues/{n}").to_lowercase())
        };
        let issues = (list.repos.iter())
            .flat_map(|(repo, r)| r.open.iter().map(move |(n, i)| (repo, r, *n, i)))
            // A task of its own, whatever its state, says more than the issue.
            .filter(|(repo, r, n, i)| {
                !i.assigned && now - i.touched < OLD && !r.has_pull(*n) && !known(repo, *n)
            })
            .map(|(repo, _, n, _)| (repo.as_str(), n))
            .collect();
        Self {
            s,
            gates,
            list,
            tasks,
            issues,
        }
    }

    pub fn len(&self) -> usize {
        self.tasks.len() + self.issues.len()
    }

    /// Whether `task`, or the issue it would be of, still has nobody.
    fn has(&self, task: &str) -> bool {
        let issue = |(repo, n): &(&str, u64)| crate::state::task_id(repo, *n) == task;
        self.tasks.iter().any(|(id, _)| *id == task) || self.issues.iter().any(issue)
    }

    /// The pieces in `l`'s repositories, the one to give first: tasks as they are offered to a
    /// free lead, then issues, what matches the lead first, then the newest.
    pub fn of(&self, l: &Lead) -> Vec<Piece> {
        let mut out: Vec<Piece> = crate::lead_advice::ranked(self.s, l, &self.tasks)
            .into_iter()
            .map(|o| Piece {
                name: o.task.clone(),
                why: match self.gates.green.get(&o.task) {
                    Some(sha) => Some(format!("the gate is already green again at {sha}")),
                    None => o.why,
                },
                task: o.task,
                said: o.said,
                title: o.title.into(),
            })
            .collect();
        let mut issues: Vec<_> = (self.issues.iter())
            .filter(|(repo, _)| l.repos.iter().any(|r| r.eq_ignore_ascii_case(repo)))
            .filter_map(|(repo, n)| Some((*repo, *n, self.list.repos[*repo].open.get(n)?)))
            .map(|(repo, n, i)| {
                let one = std::slice::from_ref(l);
                let mut fit =
                    crate::lead_advice::for_work(self.s, one, Some(repo), i.title.for_ranking());
                let fit = fit.pop();
                (fit, i.created, repo, n, &i.title)
            })
            .collect();
        issues.sort_by_key(|(fit, created, ..)| {
            let fit = fit.as_ref().map(|f| (f.domain, f.score));
            std::cmp::Reverse((fit, *created))
        });
        out.extend(issues.into_iter().map(|(fit, _, repo, n, title)| Piece {
            task: crate::state::task_id(repo, n),
            name: format!("{repo}#{n}"),
            title: title.clone(),
            said: None,
            why: fit.map(|_| crate::lead_advice::FITS.to_string()),
        }));
        out
    }
}

/// An agent nothing keeps, as a ring and `doctor` name it.
#[derive(Debug, Clone, PartialEq)]
struct Stands {
    id: String,
    lead: String,
    full: bool,
    since: DateTime<Utc>,
    /// `None`: no reading of its context, so not taken for full.
    tokens: Option<u64>,
}

impl Stands {
    fn text(&self) -> String {
        let since = self.since.format("%-d %b %H:%MZ");
        let context = match (self.full, self.tokens) {
            (true, _) => "its context is full: its next piece goes to a fresh agent".to_string(),
            (false, Some(t)) => format!("{}k tokens", t / 1000),
            (false, None) => "the size of its context is not known".to_string(),
        };
        format!("{} has rested since {since} ({context})", short(&self.id))
    }
}

/// The implementers under each lead: who works, who rests with a reason, who stands.
#[derive(Debug, Default)]
struct Team {
    works: usize,
    kept: usize,
    stands: Vec<Stands>,
    /// When the last of it that does not work stopped.
    stopped: Option<DateTime<Utc>>,
}

/// Each implementer that is up, with its lead of now.
fn implementers(s: &State) -> impl Iterator<Item = (&String, &crate::state::Agent, String)> {
    s.agents.iter().filter_map(|(id, a)| {
        let role = s.roles.get(id).filter(|r| r.level == Level::Implementer)?;
        let lead = s.recipient(role.lead.as_deref()?)?;
        Some((id, a, s.current(lead).to_string()))
    })
}

fn teams(s: &State, now: DateTime<Utc>) -> BTreeMap<String, Team> {
    let mut out: BTreeMap<String, Team> = BTreeMap::new();
    for (id, a, lead) in implementers(s) {
        let team = out.entry(lead.clone()).or_default();
        let Some(r) = rest(s, id, now) else {
            team.works += 1;
            continue;
        };
        team.stopped = team.stopped.max(Some(a.since));
        if !r.why.unexplained() {
            team.kept += 1;
            continue;
        }
        team.stands.push(Stands {
            id: id.clone(),
            lead,
            full: r.why == Why::Full,
            since: a.since,
            tokens: s.context.get(id).map(|c| c.tokens),
        });
    }
    for t in out.values_mut() {
        t.stands.sort_by_key(|a| a.since);
    }
    out
}

/// When `lead` last started something: an agent, or a task for one of its own. A handoff carries
/// on what was there, also the lead's own, so it starts nothing.
fn started(s: &State, lead: &str) -> Option<DateTime<Utc>> {
    let spawned =
        (s.spawns.values()).filter(|sp| sp.request.replaces.is_none() && s.current(&sp.by) == lead);
    let given = s.tasks.values().filter(|t| {
        let to = t.owner().filter(|o| *o != lead);
        to.is_some_and(|o| s.chain(o).first().is_some_and(|l| s.current(l) == lead))
    });
    spawned
        .map(|sp| sp.since)
        .chain(given.filter_map(|t| t.assigned_at()))
        .max()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Rung {
    at: DateTime<Utc>,
    /// The coordinator heard of it too.
    #[serde(default)]
    root: bool,
}

/// What was rung, by lead, and when the coordinator last got the line over all leads.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(default)]
    leads: BTreeMap<String, Rung>,
    /// By lead: when it last started something. A task that ended no longer says when it was
    /// given, so each pass keeps what it saw.
    #[serde(default)]
    started: BTreeMap<String, DateTime<Utc>>,
    #[serde(default)]
    all: Option<DateTime<Utc>>,
    /// By agent: the open pull request beside which its lead heard that it rests (`let_go`).
    #[serde(default)]
    let_go: BTreeMap<String, String>,
    /// When a line or a ring of this pass last named a pull request (`owner/repo#n`) or a piece
    /// of work (its task), for a day: another look leaves it out then.
    #[serde(default)]
    named: BTreeMap<String, DateTime<Utc>>,
}

impl Ledger {
    /// Whether this pass told somebody of `what` in the last day.
    pub fn named_lately(&self, what: &str, now: DateTime<Utc>) -> bool {
        self.named.get(what).is_some_and(|at| now - *at < NAMED_FOR)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ring {
    pub to: String,
    pub reference: String,
    pub text: String,
}

/// What a pass sees beside the state.
pub struct Seen<'a> {
    pub work: &'a Work<'a>,
    pub leads: &'a [Lead],
    /// How many more agents the machines have room for; `None`: not known.
    pub room: Option<u64>,
    pub pace: &'a Pace,
    /// The coordinator, when it is up.
    pub root: Option<&'a str>,
    /// The leads this host tells.
    pub mine: &'a dyn Fn(&str) -> bool,
}

fn reference(lead: &str) -> String {
    format!("idle:{}", short(lead))
}

/// The rings that are due, and the ledger once they are said.
pub fn due(s: &State, seen: &Seen, mut ledger: Ledger, now: DateTime<Utc>) -> (Vec<Ring>, Ledger) {
    let teams = teams(s, now);
    for lead in teams.keys() {
        let known = ledger.started.get(lead).copied();
        if let Some(at) = started(s, lead).max(known) {
            ledger.started.insert(lead.clone(), at);
        }
    }
    ledger.named.retain(|_, at| now - *at < NAMED_FOR);
    let Ledger { leads, started, .. } = &mut ledger;
    started.retain(|lead, _| s.agents.may_be_remembered(lead, now));
    leads.retain(|lead, rung| {
        let since = started.get(lead).is_some_and(|at| *at > rung.at);
        s.agents.may_be_remembered(lead, now) && (now - rung.at < AGAIN || !since)
    });
    if seen.room == Some(0) {
        return (Vec::new(), ledger);
    }
    let mut rings = Vec::new();
    let mut taken = BTreeSet::new();
    let mut pieces = |lead: &str| -> Vec<Piece> {
        let l = seen.leads.iter().find(|l| l.id == lead);
        let mut p = l.map(|l| seen.work.of(l)).unwrap_or_default();
        p.retain(|p| !taken.contains(&p.task));
        p.truncate(NAMED);
        taken.extend(p.iter().map(|p| p.task.clone()));
        p
    };
    let facts = |of: &[&Stands], work: &[Piece]| {
        let who: Vec<String> = of.iter().map(|a| a.text()).collect();
        let work: Vec<String> = work.iter().map(piece_text).collect();
        let keys = accounts(s, of);
        let quota = seen.pace.text(&keys, now);
        let room = match (seen.pace.none_more(&keys, now), seen.room) {
            (true, room) => format!(
                "No new agent now: {quota}{}. A free one takes the next piece only in place of other work",
                room.map_or(String::new(), |n| format!(
                    "; the machines have room for {n}"
                ))
            ),
            (false, Some(n)) => format!("Room for {n} more on the machines; {quota}"),
            (false, None) => format!("Room on the machines is not known; {quota}"),
        };
        format!(
            "{}. Nobody has: {}. {room}. To give one: `agent-fleet task add <task> --to <agent>`; \
             to park one, so that it is not named again: `agent-fleet task add <task> --queued`, \
             then `agent-fleet block <task> \"<why>\" --until \"<when>\"`",
            who.join("; "),
            work.join("; "),
        )
    };
    for (lead, team) in &teams {
        let stand: Vec<&Stands> = (team.stands.iter())
            .filter(|a| now - a.since >= STANDS)
            .collect();
        let quiet = team.stopped.is_none_or(|at| now - at >= STANDS);
        if !(seen.mine)(lead)
            || stand.is_empty()
            || team.works > 0
            || !quiet
            || (ledger.started.get(lead)).is_some_and(|at| now - *at < STARTED)
            || seen.pace.spent(&accounts(s, &stand), now)
        {
            continue;
        }
        let rung = ledger.leads.get(lead);
        let to = match rung {
            None => lead.clone(),
            Some(r) if !r.root && now - r.at >= THEN_ROOT => match seen.root {
                Some(root) if root != lead => root.to_string(),
                _ => continue,
            },
            Some(_) => continue,
        };
        let work = pieces(lead);
        if work.is_empty() {
            continue;
        }
        let facts = facts(&stand, &work);
        let text = match rung {
            None => format!("nobody works under you. {facts}"),
            Some(r) => format!(
                "{} was told at {} and has started no agent and given no task since: nobody works under it. {facts}",
                short(lead),
                r.at.format("%-d %b %H:%MZ")
            ),
        };
        match ledger.leads.get_mut(lead) {
            Some(r) => r.root = true,
            None => {
                let rung = Rung {
                    at: now,
                    root: false,
                };
                ledger.leads.insert(lead.clone(), rung);
            }
        }
        rings.push(Ring {
            to,
            reference: reference(lead),
            text,
        });
    }
    (ledger.named).extend(taken.into_iter().map(|task| (task, now)));
    // Over all leads: each may have one at work and still leave many standing.
    let long: Vec<&Stands> = (teams.values())
        .flat_map(|t| &t.stands)
        .filter(|a| now - a.since >= LONG)
        .collect();
    let Some(root) = seen.root.filter(|r| (seen.mine)(r)) else {
        return (rings, ledger);
    };
    if long.len() < MANY
        || ledger.all.is_some_and(|at| now - at < AGAIN)
        || seen.pace.spent(&accounts(s, &long), now)
    {
        return (rings, ledger);
    }
    let mut work: Vec<Piece> = Vec::new();
    for lead in long.iter().map(|a| &a.lead).collect::<BTreeSet<_>>() {
        let l = seen.leads.iter().find(|l| l.id == *lead);
        let of = l.map(|l| seen.work.of(l)).unwrap_or_default();
        work.extend(
            of.into_iter()
                .find(|p| work.iter().all(|w| w.task != p.task)),
        );
    }
    if work.is_empty() {
        return (rings, ledger);
    }
    work.truncate(NAMED);
    (ledger.named).extend(work.iter().map(|p| (p.task.clone(), now)));
    let works: usize = teams.values().map(|t| t.works).sum();
    ledger.all = Some(now);
    // One voice: what this line says of a lead is not said again beside it. A lead whose agents
    // have stood for less is not in it, and keeps its own.
    let said: BTreeSet<String> = long.iter().map(|a| reference(&a.lead)).collect();
    rings
        .retain(|r| r.to != root || r.reference == reference(root) || !said.contains(&r.reference));
    let leads: BTreeSet<&str> = long.iter().map(|a| short(&a.lead)).collect();
    let leads: Vec<&str> = leads.into_iter().collect();
    rings.push(Ring {
        to: root.to_string(),
        reference: "idle:all".into(),
        text: format!(
            "{} agents stand for an hour or longer and nothing keeps them, {works} work (leads: {}). {}",
            long.len(),
            leads.join(", "),
            facts(&long, &work)
        ),
    });
    (rings, ledger)
}

fn piece_text(p: &Piece) -> String {
    let why = p.why.as_deref().unwrap_or("by date alone");
    let task = match p.name == p.task {
        true => String::new(),
        false => format!(", as {}", p.task),
    };
    let said = (p.said.as_ref()).map_or(String::new(), |t| format!(" \"{t}\""));
    format!("{}{task}{said} ({why})", p.name)
}

/// The accounts the agents run on, as `State.quotas` keys them.
fn accounts(s: &State, of: &[&Stands]) -> BTreeSet<String> {
    of.iter()
        .filter_map(|a| s.agents.get(&a.id))
        .filter_map(|a| Some(format!("{}:{}", a.host, a.kind.as_deref()?)))
        .collect()
}

/// `idle-work`: who stands beside work nobody has. `issues-unread`: a repository whose issues
/// this machine could not read.
pub fn findings(s: &State, list: &List, now: DateTime<Utc>) -> Vec<crate::doctor::Finding> {
    let gates = Gates::default();
    let work = Work::read(s, list, &gates, now);
    let teams = teams(s, now);
    let stands: Vec<&Stands> = teams.values().flat_map(|t| &t.stands).collect();
    let mut out = Vec::new();
    if !stands.is_empty() && work.len() > 0 {
        let sum = |f: fn(&Team) -> usize| teams.values().map(f).sum::<usize>();
        let who: Vec<String> = (stands.iter())
            .map(|a| format!("{}, lead {}", a.text(), short(&a.lead)))
            .collect();
        let full = stands.iter().filter(|a| a.full).count();
        let counts = [
            (sum(|t| t.works), "work"),
            (sum(|t| t.kept), "rest with a reason"),
            (stands.len() - full, "free"),
            (full, "finished (context full)"),
        ];
        let counts: Vec<String> = (counts.iter())
            .filter(|(n, _)| *n > 0)
            .map(|(n, what)| format!("{n} {what}"))
            .collect();
        let text = format!(
            "agents: {}; {} tasks and issues have nobody: {}",
            counts.join(", "),
            work.len(),
            who.join("; ")
        );
        out.push(crate::doctor::finding("idle-work", "agents", text));
    }
    let unread = list.unread();
    out.extend(unread.map(|(repo, why)| crate::doctor::finding("issues-unread", repo, why)));
    out
}

/// The repositories whose issues are read: those a lead had an agent's tree in within 7 days.
pub fn repos(s: &State, connected: &BTreeSet<String>, now: DateTime<Utc>) -> BTreeSet<String> {
    let trees = (s.lead_load.trees.values()).filter(|t| now - t.at < Duration::days(7));
    let worked: BTreeSet<String> = trees.map(|t| t.repo.to_lowercase()).collect();
    (connected.iter())
        .filter(|r| worked.contains(&r.to_lowercase()))
        .cloned()
        .collect()
}

pub mod page;
#[cfg(test)]
mod tests;
