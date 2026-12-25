//! `agent-fleet leads` (#2009): who leads what and how loaded, which lead new work goes to, and
//! which lead is no longer needed. A pure read of the folded state by rules; it starts and stops
//! nobody.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use chrono::{DateTime, Duration, Utc};

use crate::event::Level;
use crate::fleet_config::LeadLimits;
use crate::state::{CARD, State, Wait};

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

fn open_task_of(s: &State, lead: &str, team: &[&str]) -> bool {
    s.tasks.values().any(|t| {
        !t.state().is_terminal()
            && (t.lead.as_deref() == Some(lead) || t.owner().is_some_and(|o| team.contains(&o)))
    })
}

fn idle_since(s: &State, lead: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let team = reports(s, lead);
    if s.is_root(lead) || !team.is_empty() || open_task_of(s, lead, &team) {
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
        if let Some(d) = &l.domain {
            let _ = write!(o, " (domain: {d})");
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
    o
}

#[cfg(test)]
#[path = "lead_advice/tests.rs"]
mod tests;
