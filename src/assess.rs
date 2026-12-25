//! What a new task is, judged by rules from the record of earlier ones (#2198): its kind, what
//! tasks alike it took here, and what to be careful about. No model: the rules stand in
//! `assess_rules.toml`. A pure read of the log, and each task is judged only by what had ended
//! before it began. A title is compared only with titles of the same repository.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{Body, Event, Known, TaskState, Verdict};

/// How long after a task's end a tell may still name its pull request.
const LINK_GRACE_MIN: i64 = 60;
/// How long after a task's end a fix naming it counts against it.
const LATER_FIX_DAYS: i64 = 7;
/// Words too common in a title to tell two tasks apart.
const COMMON: [&str; 24] = [
    "the", "and", "for", "its", "from", "with", "into", "when", "are", "that", "one", "can", "has",
    "per", "then", "does", "this", "out", "under", "before", "after", "not", "only", "every",
];

#[derive(Debug, Deserialize)]
pub struct Rules {
    alike: Alike,
    kind: Vec<KindRule>,
    careful: Vec<CarefulRule>,
    came_back: CameBack,
}

#[derive(Debug, Deserialize)]
struct Alike {
    min: usize,
    take: usize,
    similarity: f64,
}

#[derive(Debug, Deserialize)]
struct KindRule {
    name: String,
    starts: Vec<String>,
    words: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct CarefulRule {
    why: String,
    words: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct CameBack {
    fixes: usize,
}

/// The kind of a title no rule matches.
const FEATURE: &str = "feature";

impl Rules {
    /// The rules the binary carries.
    pub fn shipped() -> Self {
        toml::from_str(include_str!("assess_rules.toml")).expect("the shipped rules parse")
    }

    pub fn kind(&self, title: &str) -> &str {
        let lower = title.to_lowercase();
        let words = words(title);
        let starts = |s: &String| {
            lower
                .strip_prefix(s.as_str())
                .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
        };
        self.kind
            .iter()
            .find(|k| {
                k.starts.iter().any(starts) || k.words.iter().any(|w| words.contains(w.as_str()))
            })
            .map_or(FEATURE, |k| &k.name)
    }
}

/// The words of a title, lower case, each once; numbers are no words.
fn words(title: &str) -> BTreeSet<String> {
    title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .map(|w| w.trim_matches('-'))
        .filter(|w| w.chars().count() >= 2 && !w.chars().all(|c| c.is_ascii_digit()))
        .map(str::to_string)
        .collect()
}

/// `area` of `area: what`, when the head of the title is one or two words.
fn area(title: &str) -> Option<String> {
    let (head, _) = title.split_once(':')?;
    (head.split_whitespace().count() <= 2).then(|| head.trim().to_lowercase())
}

/// One finished task as the log has it.
#[derive(Debug, Clone, Serialize)]
pub struct Record {
    pub task: String,
    pub title: String,
    /// Its repository, else its project.
    pub scope: String,
    pub start: DateTime<Utc>,
    /// The merge of its pull request, else its completion.
    pub end: DateTime<Utc>,
    /// The expected open time it was started with.
    pub expect_s: Option<u64>,
    pub prs: Vec<u64>,
    pub issue: Option<u64>,
    pub verdicts: usize,
    pub changes: usize,
    pub merged: bool,
}

impl Record {
    pub fn took_s(&self) -> u64 {
        u64::try_from((self.end - self.start).num_seconds()).unwrap_or(0)
    }
}

/// An agent's spawns: when, the repository, the issue.
type Spawns<'a> = HashMap<&'a str, Vec<(DateTime<Utc>, &'a str, Option<u64>)>>;
/// The pull requests the tells of each agent named, and when.
type Named<'a> = HashMap<&'a str, Vec<(DateTime<Utc>, String, u64)>>;

/// The completed tasks of `events` that were assigned, oldest start first. A task's pull
/// requests are the ones its agent's `READY` named while it ran, and the ones a `CHANGES` or a
/// `MERGED` to that agent named.
pub fn records(events: &[Event]) -> Vec<Record> {
    #[derive(Default)]
    struct Seen {
        title: String,
        project: String,
        agent: Option<String>,
        start: Option<DateTime<Utc>>,
        done: Option<DateTime<Utc>>,
        expect_s: Option<u64>,
    }
    let mut tasks: BTreeMap<&str, Seen> = BTreeMap::new();
    let mut spawns = Spawns::new();
    let mut named = Named::new();
    let mut verdicts: HashMap<(String, u64), (usize, usize)> = HashMap::new();
    let mut merges: HashMap<(String, u64), DateTime<Utc>> = HashMap::new();
    for e in events {
        let Body::Known(k) = &e.body else { continue };
        match (k, e.task.as_deref()) {
            (Known::TaskCreated(d), Some(t)) => {
                let s = tasks.entry(t).or_default();
                if s.title.is_empty() {
                    s.title = d.title.clone();
                    s.project = e.project.clone();
                }
            }
            (Known::TaskAssigned(d), Some(t)) => {
                if let Some(s) = tasks.get_mut(t).filter(|s| s.start.is_none()) {
                    s.agent = Some(d.agent.clone());
                    s.start = Some(e.ts);
                    s.expect_s = d.expect.as_ref().map(|x| x.seconds);
                }
            }
            (Known::TaskState(d), Some(t)) => {
                if let Some(s) = tasks.get_mut(t) {
                    s.done = (d.state == TaskState::Completed).then_some(e.ts);
                }
            }
            (Known::SpawnRequested(d), _) => {
                spawns
                    .entry(&d.agent)
                    .or_default()
                    .push((e.ts, &d.repo, d.issue));
            }
            (Known::MsgSent(d), _) => {
                let agent = match d.kind.as_str() {
                    "READY" => e.actor.id.as_str(),
                    "CHANGES" | "MERGED" => d.to.as_str(),
                    _ => continue,
                };
                if let Some((repo, pr)) = d.reference.split_once('#')
                    && repo.contains('/')
                    && let Ok(pr) = pr.parse()
                {
                    let prs = named.entry(agent).or_default();
                    prs.push((e.ts, repo.to_lowercase(), pr));
                }
            }
            (Known::ReviewVerdict(d), _) => {
                let v = verdicts.entry((d.repo.to_lowercase(), d.pr)).or_default();
                v.0 += 1;
                v.1 += usize::from(d.verdict == Verdict::Changes);
            }
            (Known::MergeDone(d), _) => {
                merges.entry((d.repo.to_lowercase(), d.pr)).or_insert(e.ts);
            }
            _ => {}
        }
    }
    let mut out: Vec<Record> = tasks
        .into_iter()
        .filter_map(|(task, s)| {
            let (start, done, agent) = (s.start?, s.done?, s.agent?);
            let spawn = spawns
                .get(agent.as_str())
                .and_then(|v| v.iter().rev().find(|x| x.0 <= done));
            let until = done + Duration::minutes(LINK_GRACE_MIN);
            let prs: BTreeSet<(String, u64)> = named
                .get(agent.as_str())
                .into_iter()
                .flatten()
                .filter(|(ts, ..)| *ts >= start && *ts <= until)
                .map(|(_, repo, pr)| (repo.clone(), *pr))
                .collect();
            let merged = prs.iter().filter_map(|k| merges.get(k)).max().copied();
            let (total, changes) = prs
                .iter()
                .filter_map(|k| verdicts.get(k))
                .fold((0, 0), |a, v| (a.0 + v.0, a.1 + v.1));
            let scope = spawn.map(|x| x.1.to_string()).unwrap_or(s.project);
            Some(Record {
                task: task.to_string(),
                title: s.title,
                scope: scope.to_lowercase(),
                start,
                end: merged.unwrap_or(done),
                expect_s: s.expect_s,
                issue: spawn.and_then(|x| x.2),
                verdicts: total,
                changes,
                merged: merged.is_some(),
                prs: prs.into_iter().map(|(_, pr)| pr).collect(),
            })
        })
        .collect();
    out.sort_by(|a, b| (a.start, &a.task).cmp(&(b.start, &b.task)));
    out
}

/// A `--truth` file: one `<task id> <kind>` a line.
pub fn read_truth(file: &std::path::Path) -> std::io::Result<BTreeMap<String, String>> {
    Ok(std::fs::read_to_string(file)?
        .lines()
        .filter_map(|l| l.trim().split_once(char::is_whitespace))
        .map(|(task, kind)| (task.to_string(), kind.trim().to_string()))
        .collect())
}

/// What the rules say of one task.
#[derive(Debug, Clone, Serialize)]
pub struct Judgement {
    pub kind: String,
    /// The median of what the alike tasks took, in seconds; `None`: no history for this.
    pub took_s: Option<u64>,
    /// The tasks it goes by.
    pub alike: Vec<String>,
    pub careful: Vec<String>,
}

/// Judge `title` in `scope` by `past`, the tasks that had ended.
pub fn judge(rules: &Rules, title: &str, scope: &str, past: &[&Record]) -> Judgement {
    let past: Vec<&&Record> = past.iter().filter(|r| r.scope == scope).collect();
    let titles: Vec<BTreeSet<String>> = past.iter().map(|r| words(&r.title)).collect();
    let mut df: HashMap<&str, usize> = HashMap::new();
    for w in titles.iter().flatten() {
        *df.entry(w).or_default() += 1;
    }
    let weight = |w: &str| {
        #[allow(clippy::cast_precision_loss)]
        let (n, d) = (past.len() as f64 + 1.0, df.get(w).map_or(1, |d| *d) as f64);
        (n / d).ln()
    };
    let mine: BTreeSet<String> = words(title)
        .into_iter()
        .filter(|w| !COMMON.contains(&w.as_str()))
        .collect();
    let mut near: Vec<(f64, &Record)> = past
        .iter()
        .zip(&titles)
        .filter_map(|(r, theirs)| {
            let theirs: BTreeSet<&String> = theirs
                .iter()
                .filter(|w| !COMMON.contains(&w.as_str()))
                .collect();
            let shared: f64 = mine
                .iter()
                .filter(|w| theirs.contains(w))
                .map(|w| weight(w))
                .sum();
            let all: f64 = mine
                .iter()
                .chain(theirs.iter().copied().filter(|w| !mine.contains(*w)))
                .map(|w| weight(w))
                .sum();
            (all > 0.0 && shared / all >= rules.alike.similarity).then(|| (shared / all, **r))
        })
        .collect();
    near.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.start.cmp(&a.1.start)));
    near.truncate(rules.alike.take);
    let took_s = (near.len() >= rules.alike.min)
        .then(|| median(near.iter().map(|(_, r)| r.took_s()).collect()))
        .flatten();
    let title_words = words(title);
    let mut careful: Vec<String> = rules
        .careful
        .iter()
        .filter(|c| c.words.iter().any(|w| title_words.contains(w)))
        .map(|c| c.why.clone())
        .collect();
    if let Some(a) = area(title) {
        let fixes = past
            .iter()
            .filter(|r| area(&r.title).as_ref() == Some(&a) && rules.kind(&r.title) == "fix")
            .count();
        if fixes >= rules.came_back.fixes {
            careful.push(format!("fixes came back here: {fixes} earlier in `{a}`"));
        }
    }
    Judgement {
        kind: rules.kind(title).to_string(),
        took_s,
        alike: near.iter().map(|(_, r)| r.task.clone()).collect(),
        careful,
    }
}

fn median(mut v: Vec<u64>) -> Option<u64> {
    v.sort_unstable();
    v.get(v.len().checked_sub(1)? / 2).copied()
}

/// How far guesses were off, over the tasks each could guess.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Off {
    pub n: usize,
    /// The median of `max(guess/took, took/guess)`: 1 is exact.
    pub factor: f64,
    /// The median distance, in minutes.
    pub minutes: u64,
}

fn off(pairs: &[(u64, u64)]) -> Off {
    #[allow(clippy::cast_precision_loss)]
    let mut factors: Vec<f64> = pairs
        .iter()
        .map(|&(g, t)| {
            let (g, t) = (g.max(60) as f64, t.max(60) as f64);
            (g / t).max(t / g)
        })
        .collect();
    factors.sort_by(f64::total_cmp);
    Off {
        n: pairs.len(),
        factor: factors
            .get(factors.len().saturating_sub(1) / 2)
            .copied()
            .unwrap_or_default(),
        minutes: median(pairs.iter().map(|&(g, t)| g.abs_diff(t) / 60).collect())
            .unwrap_or_default(),
    }
}

/// Of the tasks in one group, how many a verdict judged and how many of those it sent back; and
/// how many a later fix named.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Outcome {
    pub tasks: usize,
    pub reviewed: usize,
    pub changed: usize,
    pub fixed_later: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub task: String,
    pub scope: String,
    pub title: String,
    #[serde(flatten)]
    pub judgement: Judgement,
}

/// How good the advice is over the newest tasks of the record.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Score {
    pub finished: usize,
    pub judged: usize,
    pub with_history: usize,
    /// The alike tasks' median, the median of all earlier tasks, and `--expect`, each over the
    /// same judged tasks: all with a history, and of those the ones that carried an `--expect`.
    pub alike: Off,
    pub all_median: Off,
    pub alike_of_expected: Off,
    pub all_median_of_expected: Off,
    pub expect: Off,
    /// The median of the repository's earlier tasks, a harder guess to beat: over all with a
    /// history, and over those with an `--expect`.
    pub repo_median: Off,
    pub repo_median_of_expected: Off,
    /// The simple guesses over every judged task, a history or not: all, the repository, and,
    /// of the tasks that carried one, `--expect`.
    pub every_all_median: Off,
    pub every_repo_median: Off,
    pub every_expect: Off,
    pub careful: Outcome,
    pub not_careful: Outcome,
    /// Kinds a person gave (`truth`), and how often the rules say the same.
    pub sorted: usize,
    pub right: usize,
    /// Given by a person, named by the rules: how often.
    pub confused: BTreeMap<String, usize>,
    pub rows: Vec<Row>,
}

/// Judge each of the newest `newest` of `records` by what had ended before it began, and set
/// what came against it. `truth` is the kind a person gave a task.
pub fn score(
    rules: &Rules,
    records: &[Record],
    newest: usize,
    truth: &BTreeMap<String, String>,
) -> Score {
    let from = records.len().saturating_sub(newest);
    let mut s = Score {
        finished: records.len(),
        judged: records.len() - from,
        ..Score::default()
    };
    let (mut alike, mut all, mut alike_e, mut all_e, mut expect) =
        (vec![], vec![], vec![], vec![], vec![]);
    let (mut repo, mut repo_e) = (vec![], vec![]);
    let (mut every_all, mut every_repo, mut every_expect) = (vec![], vec![], vec![]);
    for r in &records[from..] {
        let past: Vec<&Record> = records.iter().filter(|p| p.end < r.start).collect();
        let j = judge(rules, &r.title, &r.scope, &past);
        if let Some(simple) = median(past.iter().map(|p| p.took_s()).collect()) {
            let of_repo = past.iter().filter(|p| p.scope == r.scope);
            let of_repo = median(of_repo.map(|p| p.took_s()).collect()).unwrap_or(simple);
            every_all.push((simple, r.took_s()));
            every_repo.push((of_repo, r.took_s()));
            every_expect.extend(r.expect_s.map(|e| (e, r.took_s())));
        }
        if let Some(guess) = j.took_s
            && let Some(simple) = median(past.iter().map(|p| p.took_s()).collect())
        {
            s.with_history += 1;
            alike.push((guess, r.took_s()));
            all.push((simple, r.took_s()));
            let of_repo = past.iter().filter(|p| p.scope == r.scope);
            let of_repo = median(of_repo.map(|p| p.took_s()).collect()).unwrap_or(simple);
            repo.push((of_repo, r.took_s()));
            if let Some(e) = r.expect_s {
                alike_e.push((guess, r.took_s()));
                all_e.push((simple, r.took_s()));
                expect.push((e, r.took_s()));
                repo_e.push((of_repo, r.took_s()));
            }
        }
        let out = if j.careful.is_empty() {
            &mut s.not_careful
        } else {
            &mut s.careful
        };
        out.tasks += 1;
        out.reviewed += usize::from(r.verdicts > 0);
        out.changed += usize::from(r.changes > 0);
        out.fixed_later += usize::from(fixed_later(rules, r, records));
        if let Some(t) = truth.get(&r.task) {
            s.sorted += 1;
            if *t == j.kind {
                s.right += 1;
            } else {
                *s.confused.entry(format!("{t} as {}", j.kind)).or_default() += 1;
            }
        }
        s.rows.push(Row {
            task: r.task.clone(),
            scope: r.scope.clone(),
            title: r.title.clone(),
            judgement: j,
        });
    }
    s.alike = off(&alike);
    s.all_median = off(&all);
    s.alike_of_expected = off(&alike_e);
    s.all_median_of_expected = off(&all_e);
    s.expect = off(&expect);
    s.every_all_median = off(&every_all);
    s.every_repo_median = off(&every_repo);
    s.every_expect = off(&every_expect);
    s.repo_median = off(&repo);
    s.repo_median_of_expected = off(&repo_e);
    s
}

/// Whether a fix that began within `LATER_FIX_DAYS` of `r`'s end names its pull request or issue.
fn fixed_later(rules: &Rules, r: &Record, records: &[Record]) -> bool {
    let names: Vec<String> = r
        .prs
        .iter()
        .chain(&r.issue)
        .map(|n| format!("#{n}"))
        .collect();
    records.iter().any(|f| {
        f.scope == r.scope
            && f.start > r.end
            && f.start < r.end + Duration::days(LATER_FIX_DAYS)
            && rules.kind(&f.title) == "fix"
            && f.title
                .split(|c: char| !c.is_alphanumeric() && c != '#')
                .any(|w| names.iter().any(|n| n == w))
    })
}

/// The table, with no title in it.
pub fn render(s: &Score) -> String {
    let mut o = String::new();
    let _ = writeln!(
        o,
        "{} finished tasks; the newest {} judged, {} with a history (3 or more alike)",
        s.finished, s.judged, s.with_history
    );
    for (name, x) in [
        ("alike tasks", &s.alike),
        ("median of all", &s.all_median),
        ("median of the repository", &s.repo_median),
        ("with --expect: alike tasks", &s.alike_of_expected),
        ("with --expect: median of all", &s.all_median_of_expected),
        (
            "with --expect: median of the repository",
            &s.repo_median_of_expected,
        ),
        ("with --expect: --expect", &s.expect),
        ("every judged: median of all", &s.every_all_median),
        (
            "every judged: median of the repository",
            &s.every_repo_median,
        ),
        ("every judged with --expect: --expect", &s.every_expect),
    ] {
        let _ = writeln!(
            o,
            "time, {name}: off by a factor of {:.1}, {} min (n={})",
            x.factor, x.minutes, x.n
        );
    }
    for (name, x) in [("careful", &s.careful), ("not careful", &s.not_careful)] {
        let _ = writeln!(
            o,
            "{name}: {} tasks, CHANGES on {} of {} reviewed, a later fix on {}",
            x.tasks, x.changed, x.reviewed, x.fixed_later
        );
    }
    if s.sorted > 0 {
        let _ = writeln!(
            o,
            "kind: right for {} of {} sorted by hand",
            s.right, s.sorted
        );
        for (what, n) in &s.confused {
            let _ = writeln!(o, "  {n}× {what}");
        }
    }
    o
}

#[cfg(test)]
mod tests;
