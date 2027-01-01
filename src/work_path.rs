//! Work that was begun and did not reach its end (#3172): a task that ended while its issue is
//! open and nobody said what is left, and a READY nobody merged. Each piece's stage is worked out
//! at each look and never stored; a ledger says what was told of it. Pure. The look ends at main:
//! what is on main and in no release, or released and not on a host, it does not name.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::agent_id::short;
use crate::event::PrPhase;
use crate::idle_work::Ring;
use crate::issue_list::{List, Repo};
use crate::pr_lifecycle::{MergeState, OpenPr, PrLifecycle, ToldSince, VerdictState};
use crate::state::{Record, State, Task};

/// An end stands so long before its lead hears of it, and a lead hears so seldom.
const DAY: Duration = Duration::days(1);
/// A READY waits so long before its lead hears of it.
const READY_FOR: Duration = Duration::hours(12);
/// A message names so many pieces; the others come with the next one.
const NAMED: usize = 20;
/// How long the ledger remembers a piece, and `doctor` counts the ends.
const KEPT: Duration = Duration::days(30);
const COUNTED: Duration = Duration::days(7);

/// What was said of the end of a task: the kept reason of `task done`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Word {
    None,
    All,
    NoCode,
    Rest,
    GivenUp,
}

impl Word {
    fn of(reason: Option<&str>) -> Self {
        match reason.unwrap_or_default() {
            "all" => Self::All,
            r if r.starts_with("all, no code: ") => Self::NoCode,
            r if r.starts_with("rest: ") => Self::Rest,
            r if r.starts_with("given up: ") => Self::GivenUp,
            _ => Self::None,
        }
    }
}

/// Where a piece, an issue with its newest task, stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    /// An open task, an open pull request or an open card has it.
    InWork,
    /// The task ended and its issue is open, and `task done` said nothing of what is left.
    Unsaid,
    /// Said to be all, and no merged pull request about it is known.
    NotOnMain,
    /// Said to be all and merged, and its issue is open.
    LeftOpen,
    /// A rest was said, and no task has it.
    RestLost,
    Over,
    /// A READY nobody merged: of a pull request, not of an issue.
    Ready,
}

/// What a stage is read from.
#[derive(Debug, Clone, Copy)]
struct Facts {
    /// A task, a pull request or a card that is open has the issue.
    held: bool,
    word: Word,
    issue_open: bool,
    merged: bool,
}

impl Facts {
    /// The one table: each set of facts has one stage.
    fn stage(self) -> Stage {
        match (self.held, self.word, self.issue_open, self.merged) {
            (true, ..) => Stage::InWork,
            (_, Word::GivenUp | Word::NoCode, ..) => Stage::Over,
            (_, Word::All, _, false) => Stage::NotOnMain,
            (_, Word::All, true, true) => Stage::LeftOpen,
            (_, Word::None, true, _) => Stage::Unsaid,
            (_, Word::Rest, true, _) => Stage::RestLost,
            (_, Word::All | Word::None | Word::Rest, false, _) => Stage::Over,
        }
    }
}

/// A piece that stands where somebody has to act.
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    /// The task, or `owner/repo#n` of a READY.
    pub key: String,
    pub stage: Stage,
    pub since: DateTime<Utc>,
    /// Who hears of it; `None`: nobody is up.
    to: Option<String>,
    text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Said {
    stage: Stage,
    at: DateTime<Utc>,
    /// Since when it stood so: a newer READY, or a newer end, is another piece.
    since: DateTime<Utc>,
    /// The coordinator heard of it too.
    #[serde(default)]
    root: bool,
}

/// What was told, of which piece and to whom.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    /// Only what ended after the first look counts.
    #[serde(default)]
    start: Option<DateTime<Utc>>,
    #[serde(default)]
    said: BTreeMap<String, Said>,
    /// When each receiver last got its message.
    #[serde(default)]
    told: BTreeMap<String, DateTime<Utc>>,
    /// The tasks that ended with no word for a day, and when they ended.
    #[serde(default)]
    unsaid: BTreeMap<String, DateTime<Utc>>,
}

/// The repository the look is for: the fleet's own. The others follow after a week without a
/// false message.
pub fn own_repo() -> Option<String> {
    crate::fleet_config::slug_from_url(env!("CARGO_PKG_REPOSITORY"))
}

/// The messages that are due over `repo`, one for each receiver, and the ledger once they are
/// said. Nothing is said, and nothing forgotten, while the list of `repo` was not just read.
/// `elsewhere`: whether another pass told somebody of a pull request or a task in the last day.
pub fn due(
    s: &State,
    list: &List,
    repo: &str,
    elsewhere: &dyn Fn(&str) -> bool,
    mut ledger: Ledger,
    now: DateTime<Utc>,
) -> (Vec<Ring>, Ledger) {
    let start = *ledger.start.get_or_insert(now);
    let Some(read) = list.repos.get(repo).filter(|r| r.is_fresh(now)) else {
        return (Vec::new(), ledger);
    };
    let mut pieces = ended(s, read, repo, start, now);
    for p in pieces.iter().filter(|p| p.stage == Stage::Unsaid) {
        ledger.unsaid.entry(p.key.clone()).or_insert(p.since);
    }
    pieces.extend(ready(s, read, repo, start, elsewhere, now));
    ledger.unsaid.retain(|_, at| now - *at < KEPT);
    ledger.told.retain(|_, at| now - *at < DAY);
    // What moved on is named again should it come back. A READY that is not named now, while its
    // merge runs or another pass told of it, stays said.
    ledger
        .said
        .retain(|key, said| match pieces.iter().find(|p| p.key == *key) {
            // An earlier time is no news: the list forgets how a pull request ended.
            Some(p) => p.stage == said.stage && p.since <= said.since,
            None => said.stage == Stage::Ready && read_open(read, key),
        });
    let root = s.coordinator();
    let mut lines: BTreeMap<&str, Vec<(&Piece, bool)>> = BTreeMap::new();
    for p in &pieces {
        let Some(to) = p.to.as_deref() else {
            continue;
        };
        match (ledger.said.get(&p.key), root) {
            (None, _) => lines.entry(to).or_default().push((p, false)),
            (Some(said), Some(root)) if !said.root && root != to && now - said.at >= DAY => {
                lines.entry(root).or_default().push((p, true));
            }
            _ => {}
        }
    }
    let mut rings = Vec::new();
    for (to, mut all) in lines {
        if ledger.told.contains_key(to) {
            continue;
        }
        all.sort_by_key(|(p, second)| (*second, p.stage, p.since));
        let more = all.len().saturating_sub(NAMED);
        all.truncate(NAMED);
        for (p, second) in &all {
            let first = Said {
                stage: p.stage,
                at: now,
                since: p.since,
                root: false,
            };
            let said = ledger.said.entry(p.key.clone()).or_insert(first);
            said.root |= *second;
        }
        ledger.told.insert(to.to_string(), now);
        rings.push(Ring {
            to: to.to_string(),
            reference: format!("path:{}", short(to)),
            text: message(&all, more),
        });
    }
    (rings, ledger)
}

fn read_open(read: &Repo, key: &str) -> bool {
    let n = key.rsplit_once('#').and_then(|(_, n)| n.parse().ok());
    n.is_some_and(|n| read.is_open_pull(n))
}

fn message(all: &[(&Piece, bool)], more: usize) -> String {
    let mut text = format!("{} did not reach the end:", count(all.len() + more));
    for (p, second) in all {
        let again = if *second {
            " (its lead heard a day ago)"
        } else {
            ""
        };
        text += &format!("\n- {}{again}", p.text);
    }
    if more > 0 {
        text += &format!("\n- and {more} more, with the next message");
    }
    if all.iter().any(|(p, _)| p.stage != Stage::Ready) {
        text += "\nSay of each task which it is. Nothing is left: agent-fleet task done <task> --all \
                 (for work with no code: --no-code \"<why>\"). A part is left: agent-fleet task \
                 done <task> --rest \"<what>\" --due <time>. It will not be done: agent-fleet \
                 task done <task> --given-up \"<why>\"";
    }
    text
}

fn count(n: usize) -> String {
    match n {
        1 => "1 piece of work".into(),
        n => format!("{n} pieces of work"),
    }
}

/// The issues of `repo` whose newest task ended a day ago or longer, and not at a good end.
fn ended(
    s: &State,
    read: &Repo,
    repo: &str,
    start: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Vec<Piece> {
    let mut newest: BTreeMap<u64, (&String, &Task)> = BTreeMap::new();
    let mut open: Vec<u64> = Vec::new();
    let connected = s.connected_repos();
    for (id, t) in &s.tasks {
        let Some(i) = crate::state::issue_record(id, t, &connected).filter(|i| is(i, repo)) else {
            continue;
        };
        if !t.state().is_terminal() {
            open.push(i.n);
        } else if newest.get(&i.n).is_none_or(|(_, o)| o.since < t.since) {
            newest.insert(i.n, (id, t));
        }
    }
    let mut out = Vec::new();
    for (n, (id, t)) in newest {
        if t.since < start || open.contains(&n) {
            continue;
        }
        let pulls = read.ended(n);
        let last = pulls.map(|p| p.at).max();
        let since = last.map_or(t.since, |at| at.max(t.since));
        if now - since < DAY {
            continue;
        }
        let facts = Facts {
            held: read.has_pull(n) || asked(s, id, repo, n),
            word: Word::of(t.reason.as_deref()),
            issue_open: read.open.contains_key(&n),
            merged: merged(s, read, repo, n, t),
        };
        let issue = format!("{repo}#{n}");
        let text = match facts.stage() {
            Stage::InWork | Stage::Over | Stage::Ready => continue,
            Stage::Unsaid => {
                format!("{id} ended with no word of what is left, and {issue} is open")
            }
            Stage::NotOnMain => {
                format!(
                    "{id} was said to be all of {issue}, and no merged pull request about it is known"
                )
            }
            Stage::LeftOpen => {
                format!("{id} was said to be all of {issue}, it was merged, and the issue is open")
            }
            Stage::RestLost => format!(
                "{id} ended with a rest that no task has ({}), and {issue} is open",
                t.reason.as_deref().unwrap_or_default()
            ),
        };
        out.push(Piece {
            key: id.clone(),
            stage: facts.stage(),
            since,
            to: lead_of(s, t),
            text,
        });
    }
    out
}

fn is(i: &Record, repo: &str) -> bool {
    i.repo.eq_ignore_ascii_case(repo)
}

/// Whether an open card is about the piece.
fn asked(s: &State, task: &str, repo: &str, n: u64) -> bool {
    let issue = format!("{repo}#{n}");
    let is = |r: &String| r.eq_ignore_ascii_case(&issue);
    s.asks.values().filter_map(|a| a.open()).any(|a| {
        a.task.as_deref() == Some(task)
            || a.reference.as_ref().is_some_and(is)
            || a.builds.as_ref().is_some_and(|b| b.issues.iter().any(is))
    })
}

/// Whether a pull request about issue `n` was merged, or may have been before that was noted.
fn merged(s: &State, read: &Repo, repo: &str, n: u64, t: &Task) -> bool {
    let begun = t.begun_at();
    let known = read.noted.zip(begun).is_some_and(|(noted, at)| at >= noted);
    let own = |(key, pr): (&String, &PrLifecycle)| {
        let PrLifecycle::Ended(end) = pr else {
            return false;
        };
        let here = key
            .rsplit_once('#')
            .is_some_and(|(r, _)| r.eq_ignore_ascii_case(repo));
        here && !end.closed
            && end.ready_by.is_some()
            && end.ready_by.as_deref() == t.last_held()
            && begun.is_none_or(|at| end.at >= at)
    };
    !known || read.ended(n).any(|p| p.merged) || s.prs.iter().any(own)
}

/// The lead of the task that is up, else the one above, else the coordinator.
fn lead_of(s: &State, t: &Task) -> Option<String> {
    let by = t.last_held().or(t.created_by.as_deref());
    first_up(s, t.lead.as_deref(), by)
}

fn first_up(s: &State, lead: Option<&str>, by: Option<&str>) -> Option<String> {
    let above = by.map(|by| s.chain(s.current(by))).unwrap_or_default();
    let own = by.filter(|by| s.lead_or_root(s.current(by)));
    (lead.into_iter().chain(own).chain(above))
        .filter_map(|l| s.recipient(l))
        .map(|l| s.current(l))
        .find(|l| s.agents.contains_key(l) && !s.outside_tree(l))
        .or(s.coordinator())
        .map(str::to_string)
}

/// The READYs of `repo` that nobody merged for 12 hours and for no reason the state knows.
fn ready(
    s: &State,
    read: &Repo,
    repo: &str,
    start: DateTime<Utc>,
    elsewhere: &dyn Fn(&str) -> bool,
    now: DateTime<Utc>,
) -> Vec<Piece> {
    let mut out = Vec::new();
    for (key, pr) in &s.prs {
        let PrLifecycle::Open(o) = pr else {
            continue;
        };
        let Some((r, n)) = key.rsplit_once('#') else {
            continue;
        };
        let (Ok(n), Some(said)) = (n.parse::<u64>(), &o.ready) else {
            continue;
        };
        let since = said.at.max(start);
        let tasks: Vec<_> = crate::release_wait::naming(s, repo, n).collect();
        if !r.eq_ignore_ascii_case(repo)
            || now - since < READY_FOR
            || !read.is_open_pull(n)
            || acts(o)
            || elsewhere(key)
            || tasks.iter().any(|(id, _)| elsewhere(id))
        {
            continue;
        }
        let own = (s.tasks.iter())
            .filter(|(_, t)| t.owner() == Some(&said.worker) && !t.state().is_terminal());
        let on = (tasks.iter().copied().chain(own))
            .find_map(|(id, t)| Some((id, s.why_blocked(id, t)?)));
        let why = match on {
            Some((id, on)) => format!("{id} says it waits for: {on}"),
            None => "nothing on record says what it waits for".into(),
        };
        let verdict = match o.verdict {
            VerdictState::None => "has no verdict and is not merged",
            _ => "is not merged",
        };
        // A draft is how a lead marks what waits, so it is named and not passed over.
        let phase = s.pr_states.get(key).map(|p| p.state.state);
        let draft = if phase == Some(PrPhase::Draft) {
            ", still a draft"
        } else {
            ""
        };
        let told = match said.told {
            Some(ToldSince::Changes(at)) => format!(
                " (its author was told CHANGES, FIX or REVIEW on {}, of this or another one)",
                at.format("%-d %b %H:%MZ")
            ),
            _ => String::new(),
        };
        let at = said.at.format("%-d %b %H:%MZ");
        out.push(Piece {
            key: key.clone(),
            stage: Stage::Ready,
            since,
            to: first_up(s, said.lead.as_deref(), Some(&said.worker)),
            text: format!("{key}, READY since {at}{draft}, {verdict}: {why}{told}"),
        });
    }
    out
}

/// Whether somebody has it in hand: its author has to act, or its merge runs. A tell is no proof of
/// the first: which pull request it meant is not known, so it is said in the line.
fn acts(o: &OpenPr) -> bool {
    matches!(o.verdict, VerdictState::Changes { .. })
        || matches!(o.merge, MergeState::Requested { .. })
}

/// `work-path`: what stands now, and how many ends had no word in the last week.
pub fn findings(
    s: &State,
    list: &List,
    repo: &str,
    ledger: &Ledger,
    now: DateTime<Utc>,
) -> Vec<crate::doctor::Finding> {
    let (Some(start), Some(read)) = (ledger.start, list.repos.get(repo)) else {
        return Vec::new();
    };
    if !read.is_fresh(now) {
        return Vec::new();
    }
    let mut pieces = ended(s, read, repo, start, now);
    pieces.extend(ready(s, read, repo, start, &|_| false, now));
    if pieces.is_empty() {
        return Vec::new();
    }
    let week = |at: &DateTime<Utc>| now - *at < COUNTED;
    let silent = ledger.unsaid.values().filter(|at| week(at)).count();
    let connected = s.connected_repos();
    let said = (s.tasks.iter())
        .filter(|(id, t)| {
            let word = Word::of(t.reason.as_deref()) != Word::None;
            word && t.state().is_terminal()
                && t.since >= start
                && week(&t.since)
                && !ledger.unsaid.contains_key(*id)
                && crate::state::issue_record(id, t, &connected).is_some_and(|i| is(&i, repo))
        })
        .count();
    let texts: Vec<&str> = pieces.iter().map(|p| p.text.as_str()).collect();
    let detail = format!(
        "{} did not reach the end: {}. In the last 7 days {silent} of {} ends that left something \
         to say had no word for a day",
        count(pieces.len()),
        texts.join("; "),
        silent + said
    );
    vec![crate::doctor::finding("work-path", repo, detail)]
}

#[cfg(test)]
mod tests;
