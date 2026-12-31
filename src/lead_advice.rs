//! `agent-fleet leads` (#2009): who leads what and how loaded, which lead new work goes to,
//! which lead is no longer needed, and what to do about one that is over its limits (`advice`).
//! A pure read of the folded state by rules; it starts and stops nobody.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::event::Level;
use crate::fleet_config::LeadLimits;
use crate::state::{CARD, LeadPhase, NoLead, State, Wait};

mod offers;
pub use offers::{OLD, Offers, offers};

/// Why work of a stranger's title is named before other work: not which of its words fit.
pub(crate) const FITS: &str = "it fits what this lead works on";
pub(crate) use offers::{ranked, unheld_now};

/// The window the waited hours are summed over.
const WINDOW: Duration = Duration::hours(4);
/// How often within `hold_min` the limits are read again.
const STEP: Duration = Duration::minutes(5);
/// A lead with no report and no open task this long is no longer needed.
const UNNEEDED: Duration = Duration::hours(24);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Nothing waits on it and it has room for reports.
    Free,
    Busy,
    /// Over its limits for `hold_min`.
    Overloaded,
}

/// What a lead carries at one time.
#[derive(Debug, Clone, PartialEq)]
pub struct Load {
    pub reports: usize,
    /// Open waits as `(kind, who, age)`, oldest first.
    pub waiting: Vec<(String, String, Duration)>,
    /// Agent-hours its reports waited without working in the last `WINDOW`.
    pub waited_hours: f64,
}

impl Load {
    pub fn oldest(&self) -> Duration {
        self.waiting.first().map_or(Duration::zero(), |w| w.2)
    }

    /// Enough reports, and they wait too long.
    pub fn over(&self, l: &LeadLimits) -> bool {
        self.reports >= l.reports
            && (self.waited_hours > l.waited_hours
                || (self.waiting.len() >= 3 && self.oldest() > Duration::minutes(l.oldest_min)))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Lead {
    pub id: String,
    pub domain: Option<String>,
    pub repos: BTreeSet<String>,
    pub load: Load,
    pub status: Status,
    /// The median time its answers of the last 24 h took, and how many they were.
    pub answers: Option<(Duration, usize)>,
    /// The areas its reports' trees changed, most trees first.
    pub areas: Vec<(String, usize)>,
    /// Since when it has had no report and no open task, when that is `UNNEEDED` or more.
    pub idle_since: Option<DateTime<Utc>>,
}

/// The agents up that report to `lead`.
fn reports<'a>(s: &'a State, lead: &str) -> Vec<&'a str> {
    s.agents
        .keys()
        .filter(|id| {
            let above = s.roles.get(*id).and_then(|r| r.lead.as_deref());
            above.and_then(|l| s.recipient(l)) == Some(lead)
        })
        .map(String::as_str)
        .collect()
}

/// `lead`'s load as of `at`. Its reports are those up now: the log keeps no team of the past.
pub fn load(s: &State, lead: &str, at: DateTime<Utc>) -> Load {
    let open = |w: &&Wait| w.since <= at && w.ended.is_none_or(|e| e > at);
    let mine = || s.lead_load.waits.iter().filter(|w| w.lead == lead);
    let mut waiting: Vec<_> = mine()
        .filter(open)
        .map(|w| (w.kind.clone(), w.who.clone(), at - w.since))
        .collect();
    waiting.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
    let waited: Duration = mine().map(|w| w.idle_within(at - WINDOW, at)).sum();
    Load {
        reports: reports(s, lead).len(),
        waiting,
        waited_hours: waited.num_seconds() as f64 / 3600.0,
    }
}

/// Whether `lead` has been over its limits for all of `hold_min`.
pub fn overloaded(s: &State, lead: &str, limits: &LeadLimits, now: DateTime<Utc>) -> bool {
    let steps = limits.hold_min.max(0) / STEP.num_minutes();
    (0..=steps).all(|i| load(s, lead, now - STEP * i as i32).over(limits))
}

fn answers(s: &State, lead: &str, now: DateTime<Utc>) -> Option<(Duration, usize)> {
    let mut took: Vec<Duration> = s
        .lead_load
        .waits
        .iter()
        .filter(|w| w.lead == lead)
        .filter_map(|w| {
            let end = w.ended.filter(|e| now - *e <= crate::state::ANSWERS_KEPT)?;
            Some(end - w.since)
        })
        .collect();
    took.sort();
    Some((*took.get(took.len() / 2)?, took.len()))
}

fn repos(s: &State, lead: &str) -> BTreeSet<String> {
    let trees = s.lead_load.trees.values().filter(|t| t.lead == lead);
    let spawned = reports(s, lead)
        .into_iter()
        .filter_map(|r| crate::state::find_spawn(s, r))
        .map(|sp| sp.request.repo.clone());
    let declared = s
        .standing_leads
        .values()
        .filter(|slot| slot.holder == lead)
        .map(|slot| slot.repo.clone());
    trees
        .map(|t| t.repo.clone())
        .chain(spawned)
        .chain(declared)
        .collect()
}

fn areas(s: &State, lead: &str, repo: Option<&str>) -> Vec<(String, usize)> {
    let mut per: BTreeMap<&str, usize> = BTreeMap::new();
    let trees = s
        .lead_load
        .trees
        .values()
        .filter(|t| t.lead == lead && repo.is_none_or(|r| t.repo.eq_ignore_ascii_case(r)));
    for a in trees.flat_map(|t| &t.areas) {
        *per.entry(a).or_default() += 1;
    }
    let mut out: Vec<(String, usize)> = per.into_iter().map(|(a, n)| (a.into(), n)).collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// What a lead that is gone is still named for (#2823).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lost {
    Project(String),
    Goal(String),
}

impl Lost {
    pub fn what(&self) -> String {
        match self {
            Lost::Project(p) => format!("project {p}"),
            Lost::Goal(g) => format!("goal {g}"),
        }
    }

    /// The command that names another.
    fn mend(&self) -> String {
        let quoted = crate::cmdline::sh_quote;
        match self {
            Lost::Project(p) => format!("agent-fleet role <agent> --leads {}", quoted(p)),
            Lost::Goal(g) => format!("agent-fleet goal give {} <agent>", quoted(g)),
        }
    }
}

/// `lost` of one gone lead, as its tell and `doctor` say it.
pub fn left_by(lead: &str, lost: &[Lost]) -> String {
    let each: Vec<String> = (lost.iter())
        .map(|l| format!("{} (`{}`)", l.what(), l.mend()))
        .collect();
    let lead = crate::agent_id::short(lead);
    format!("{lead} is gone and still leads {}", each.join(", "))
}

/// Each gone lead still named for a project or an open goal, by who ran its work last, that the
/// fleet does not bring back by itself: the host of a `[leads]` slot that is not stopped does.
pub fn gone_leads(s: &State, now: DateTime<Utc>) -> BTreeMap<String, Vec<Lost>> {
    let projects = s
        .project_leads
        .iter()
        .filter(|(_, lead)| s.agent_gone(lead, now).is_some())
        .map(|(project, lead)| (lead.as_str(), Lost::Project(project.clone())));
    let goals = s
        .goals
        .iter()
        .filter(|(id, _)| s.goal_marks(id, now).no_lead == Some(NoLead::Gone))
        .filter_map(|(id, g)| Some((g.answers().lead()?, Lost::Goal(id.clone()))));
    let mut out = BTreeMap::<String, Vec<Lost>>::new();
    for (lead, lost) in projects.chain(goals) {
        let lead = s.running_now(lead);
        let restarted = s.standing_leads.values().any(|slot| {
            s.running_now(&slot.holder) == lead
                && !matches!(slot.phase(), LeadPhase::Stopped { .. })
        });
        if !restarted {
            out.entry(lead).or_default().push(lost);
        }
    }
    out
}

fn open_task_of(s: &State, lead: &str, team: &[&str]) -> bool {
    s.tasks.values().any(|t| {
        !t.state().is_terminal()
            && (t.lead.as_deref() == Some(lead) || t.owner().is_some_and(|o| team.contains(&o)))
    })
}

fn idle_since(s: &State, lead: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let team = reports(s, lead);
    // A named project lead is needed while it has nobody under it (#2823).
    let project = (s.project_leads.keys()).any(|p| s.project_lead(p).as_deref() == Some(lead));
    if s.is_root(lead) || project || !team.is_empty() || open_task_of(s, lead, &team) {
        return None;
    }
    let since = s
        .lead_load
        .active
        .get(lead)
        .copied()
        .or_else(|| s.roles.get(lead).map(|r| r.since))?;
    (now - since >= UNNEEDED).then_some(since)
}

/// Every lead that is up, those of `repo` when one is named: the agents with a lead's level and
/// those an agent up reports to. `limits` answers for a repository, or for none.
pub fn leads(
    s: &State,
    repo: Option<&str>,
    limits: &dyn Fn(Option<&str>) -> LeadLimits,
    now: DateTime<Utc>,
) -> Vec<Lead> {
    s.agents
        .keys()
        .filter(|id| {
            s.roles
                .get(*id)
                .is_some_and(|r| r.level != Level::Implementer)
                || !reports(s, id).is_empty()
        })
        .filter_map(|id| {
            let repos = repos(s, id);
            if repo.is_some_and(|r| !repos.iter().any(|x| x.eq_ignore_ascii_case(r))) {
                return None;
            }
            let areas = areas(s, id, repo);
            // The repository most of its reports' trees are in.
            let main = repo.map(str::to_string).or_else(|| {
                let mut per: BTreeMap<&str, usize> = BTreeMap::new();
                for t in s.lead_load.trees.values().filter(|t| t.lead == *id) {
                    *per.entry(&t.repo).or_default() += 1;
                }
                per.into_iter()
                    .max_by_key(|(_, n)| *n)
                    .map(|(r, _)| r.to_string())
                    .or_else(|| repos.iter().next().cloned())
            });
            let limits = limits(main.as_deref());
            let load = load(s, id, now);
            let status = if overloaded(s, id, &limits, now) {
                Status::Overloaded
            } else if load.waiting.is_empty() && load.reports < limits.reports {
                Status::Free
            } else {
                Status::Busy
            };
            Some(Lead {
                id: id.clone(),
                domain: s.roles.get(id).and_then(|r| r.domain.clone()),
                repos,
                load,
                status,
                answers: answers(s, id, now),
                areas,
                idle_since: idle_since(s, id, now),
            })
        })
        .collect()
}

/// A lead that new work may go to, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub lead: String,
    pub domain: bool,
    pub score: usize,
    pub why: Vec<String>,
}

fn words(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// The word of an area that names it, when it names anything.
fn stem(area: &str) -> Option<&str> {
    let last = area.rsplit('/').next()?;
    (last.len() >= 3 && !["src", "bin", "lib", "main", "mod"].contains(&last)).then_some(last)
}

/// Whom `text` (an issue, or what is to be done) goes to among `leads`: a declared domain counts
/// first, then the trees and the task titles of an area the text names. The best one, and the
/// next when it is about equal (80%); none when nothing matches.
pub fn for_work(s: &State, leads: &[Lead], repo: Option<&str>, text: &str) -> Vec<Match> {
    let said = words(text);
    let lower = text.to_lowercase();
    let mut out: Vec<Match> = leads
        .iter()
        .filter_map(|l| {
            let mut why = Vec::new();
            let domain = l.domain.as_deref().is_some_and(|d| {
                let d = words(d);
                !d.is_empty() && d.is_subset(&said)
            });
            if domain {
                why.push(format!("its domain is {}", l.domain.as_deref()?));
            }
            let mut score = 0;
            let mut named = BTreeSet::new();
            for (area, trees) in areas(s, &l.id, repo) {
                let stem = stem(&area).map(str::to_lowercase);
                if lower.contains(&area.to_lowercase())
                    || stem.as_ref().is_some_and(|w| said.contains(w))
                {
                    score += trees;
                    named.extend(stem);
                    why.push(format!("{trees} of its trees changed {area}"));
                }
            }
            let tasks = s
                .tasks
                .values()
                .filter(|t| {
                    t.lead.as_deref() == Some(&l.id) && !words(&t.title).is_disjoint(&named)
                })
                .count();
            if tasks > 0 {
                score += tasks;
                why.push(format!("{tasks} of its tasks name the same"));
            }
            (domain || score > 0).then(|| Match {
                lead: l.id.clone(),
                domain,
                score,
                why,
            })
        })
        .collect();
    out.sort_by_key(|m| std::cmp::Reverse((m.domain, m.score)));
    if let Some((domain, score)) = out.first().map(|m| (m.domain, m.score)) {
        out.retain(|m| m.domain == domain && m.score * 5 >= score * 4);
        out.truncate(2);
    }
    out
}

/// Areas many changes pass through: they say nothing about who should own the work.
const CATCH_ALLS: [&str; 3] = ["src/cli", "src/event", "src/state"];
/// The share of the waited hours, and the reports, that make an area a proposed domain.
const DOMAIN_SHARE: f64 = 0.4;
const DOMAIN_REPORTS: usize = 3;
/// Most open tasks an advice lists.
const TASKS_LISTED: usize = 10;

/// What to do about a lead that is over its limits. The advice is said again when this changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Verdict {
    /// A second lead is worth it.
    SecondLead,
    /// Hold new starts: this free lead matches the work.
    GiveTo(String),
    /// Hold new starts: no host has room for another agent.
    NoRoom,
    /// The root's: what waits on it may wait for a person, so a second lead is never advised.
    NoCard,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Advice {
    pub lead: String,
    pub verdict: Verdict,
    /// One line: who is over, the numbers and what to do.
    pub headline: String,
    /// What the headline rests on, one line each.
    pub lines: Vec<String>,
}

impl Advice {
    pub fn text(&self) -> String {
        std::iter::once(&self.headline)
            .chain(&self.lines)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The hours `who` waited on `lead` without working, in the last `WINDOW`.
fn hours_of(s: &State, lead: &str, who: &str, now: DateTime<Utc>) -> f64 {
    let waits = s.lead_load.waits.iter();
    let waited: Duration = waits
        .filter(|w| w.lead == lead && w.who == who)
        .map(|w| w.idle_within(now - WINDOW, now))
        .sum();
    waited.num_seconds() as f64 / 3600.0
}

/// The open tasks of `lead` and of its reports as `(waited hours, title, name in a message)`,
/// the most waited first.
fn open_tasks(s: &State, lead: &str, now: DateTime<Utc>) -> Vec<(f64, String, String)> {
    let team = reports(s, lead);
    let mut out: Vec<(f64, String, String)> = s
        .tasks
        .iter()
        .filter(|(_, t)| {
            !t.state().is_terminal()
                && (t.lead.as_deref() == Some(lead) || t.owner().is_some_and(|o| team.contains(&o)))
        })
        .map(|(id, t)| {
            let hours = t.owner().map_or(0.0, |o| hours_of(s, lead, o, now));
            (hours, t.title.clone(), t.said(id).to_string())
        })
        .collect();
    out.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    out
}

/// The one area whose trees hold `DOMAIN_SHARE` of the waited hours across `DOMAIN_REPORTS`
/// reports, as `(area, share, reports)`.
fn domain_of(s: &State, lead: &str, now: DateTime<Utc>) -> Option<(String, f64, usize)> {
    let mut per: BTreeMap<String, (f64, usize)> = BTreeMap::new();
    let mut total = 0.0;
    for who in reports(s, lead) {
        let hours = hours_of(s, lead, who, now);
        if hours <= 0.0 {
            continue;
        }
        total += hours;
        let tree = s
            .agents
            .get(who)
            .and_then(|a| crate::state::worktree_of(s, a));
        let areas: BTreeSet<String> = tree
            .into_iter()
            .flat_map(|(_, w)| w.state.files.iter().filter_map(|f| crate::state::area(f)))
            .filter(|a| !CATCH_ALLS.contains(&a.as_str()))
            .collect();
        for a in areas {
            let e = per.entry(a).or_default();
            *e = (e.0 + hours, e.1 + 1);
        }
    }
    per.into_iter()
        .filter(|(_, (h, n))| *n >= DOMAIN_REPORTS && *h >= total * DOMAIN_SHARE)
        .max_by(|a, b| a.1.0.total_cmp(&b.1.0))
        .map(|(a, (h, n))| (a, h / total, n))
}

/// One advice per overloaded lead. `room`: whether any host has room for another agent.
pub fn advice(
    s: &State,
    limits: &dyn Fn(Option<&str>) -> LeadLimits,
    room: bool,
    now: DateTime<Utc>,
) -> Vec<Advice> {
    let all = leads(s, None, limits, now);
    all.iter()
        .filter(|l| l.status == Status::Overloaded)
        .map(|l| {
            let tasks = open_tasks(s, &l.id, now);
            let root = s.is_root(&l.id);
            let titles: Vec<&str> = tasks.iter().map(|t| t.1.as_str()).collect();
            let free: Vec<Lead> = all
                .iter()
                .filter(|o| {
                    o.id != l.id
                        && o.status == Status::Free
                        && !s.is_root(&o.id)
                        && !o.repos.is_disjoint(&l.repos)
                })
                .cloned()
                .collect();
            let taker = for_work(s, &free, None, &titles.join("\n"))
                .into_iter()
                .next()
                .map(|m| m.lead);
            let verdict = match taker {
                _ if root => Verdict::NoCard,
                Some(t) => Verdict::GiveTo(t),
                None if !room => Verdict::NoRoom,
                None => Verdict::SecondLead,
            };
            let what = match &verdict {
                Verdict::SecondLead => {
                    "a second lead is worth it: name its domain from the open tasks".into()
                }
                Verdict::GiveTo(t) => format!(
                    "hold new starts under it: {} is free and matches, give the work there",
                    name(t)
                ),
                Verdict::NoRoom => {
                    "hold new starts: no host has room for another agent".to_string()
                }
                Verdict::NoCard => "these wait, and no card says for whom".to_string(),
            };
            let mut lines = Vec::new();
            if verdict == Verdict::NoCard {
                for (kind, who, age) in &l.load.waiting {
                    let kind = if kind == CARD { "card" } else { kind };
                    lines.push(format!("  {} {kind} {}", name(who), span(*age)));
                }
            } else {
                if verdict == Verdict::SecondLead
                    && let Some((area, share, n)) = domain_of(s, &l.id, now)
                {
                    lines.push(format!(
                        "Proposed domain: {area} ({:.0}% of the waiting, {n} reports)",
                        share * 100.0
                    ));
                }
                if !tasks.is_empty() {
                    lines.push("Open tasks, by agent-hours waited in 4h:".into());
                }
                for (hours, _, title) in tasks.iter().take(TASKS_LISTED) {
                    lines.push(format!("  {hours:.1}h {title}"));
                }
                if tasks.len() > TASKS_LISTED {
                    lines.push(format!("  and {} more", tasks.len() - TASKS_LISTED));
                }
                // A task named by its id alone says nothing of what it is about.
                if tasks
                    .iter()
                    .take(TASKS_LISTED)
                    .any(|(_, t, said)| t != said)
                {
                    lines.push(crate::state::WHERE_TO_LOOK.into());
                }
            }
            Advice {
                lead: l.id.clone(),
                headline: format!("{} is over: {}. {what}.", name(&l.id), numbers(l)),
                verdict,
                lines,
            }
        })
        .collect()
}

fn span(d: Duration) -> String {
    let m = d.num_minutes();
    match m {
        ..120 => format!("{m}m"),
        _ => format!("{}h", m / 60),
    }
}

fn numbers(l: &Lead) -> String {
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for (kind, ..) in &l.load.waiting {
        let kind = if kind == CARD { "card" } else { kind };
        *kinds.entry(kind).or_default() += 1;
    }
    let mut out = format!("{} report(s)", l.load.reports);
    if kinds.is_empty() {
        out.push_str(", nothing waits");
    } else {
        let kinds: Vec<String> = kinds.iter().map(|(k, n)| format!("{n} {k}")).collect();
        let _ = write!(
            out,
            ", {} waiting ({}), oldest {}",
            l.load.waiting.len(),
            kinds.join(", "),
            span(l.load.oldest())
        );
    }
    let _ = write!(out, ", {:.1} agent-hours waited in 4h", l.load.waited_hours);
    match l.answers {
        Some((median, n)) => {
            let _ = write!(out, ", answers in {} median ({n} in 24h)", span(median));
        }
        None => out.push_str(", no answer in 24h"),
    }
    out
}

fn status(s: Status) -> &'static str {
    match s {
        Status::Free => "free",
        Status::Busy => "busy",
        Status::Overloaded => "overloaded",
    }
}

fn name(id: &str) -> &str {
    crate::agent_id::short(id)
}

pub fn render(leads: &[Lead], now: DateTime<Utc>) -> String {
    let mut o = String::new();
    for l in leads {
        let _ = write!(o, "{}: {}", name(&l.id), status(l.status));
        match &l.domain {
            Some(d) => {
                let _ = write!(o, " (domain: {d})");
            }
            None => o.push_str(" (no domain)"),
        }
        let _ = writeln!(o, ": {}", numbers(l));
        if !l.repos.is_empty() {
            let repos: Vec<&str> = l.repos.iter().map(String::as_str).collect();
            let _ = writeln!(o, "  repos: {}", repos.join(", "));
        }
        if !l.areas.is_empty() {
            let top: Vec<String> = l
                .areas
                .iter()
                .take(5)
                .map(|(a, n)| format!("{a} ({n})"))
                .collect();
            let _ = writeln!(o, "  areas: {}", top.join(", "));
        }
        if let Some(since) = l.idle_since {
            let _ = writeln!(
                o,
                "  not needed: no report and no open task for {}",
                span(now - since)
            );
        }
    }
    if o.is_empty() {
        o.push_str("no lead is up\n");
    }
    o
}

pub fn render_for(matches: &[Match], leads: &[Lead]) -> String {
    let mut o = String::new();
    for m in matches {
        let Some(l) = leads.iter().find(|l| l.id == m.lead) else {
            continue;
        };
        let _ = writeln!(
            o,
            "{}: {}; {}: {}",
            name(&m.lead),
            m.why.join("; "),
            status(l.status),
            numbers(l)
        );
    }
    match matches.len() {
        0 => o.push_str("no lead's domain or areas match: pick one yourself\n"),
        1 => {}
        _ => o.push_str("about equal: you pick\n"),
    }
    let bare: Vec<&str> = leads
        .iter()
        .filter(|l| l.domain.is_none())
        .map(|l| name(&l.id))
        .collect();
    if !bare.is_empty() {
        let _ = writeln!(
            o,
            "no domain declared, so only their areas can match: {}",
            bare.join(", ")
        );
    }
    o
}

#[cfg(test)]
#[path = "lead_advice/tests.rs"]
mod tests;
