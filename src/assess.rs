//! How long a new task may take, by rules from the record of earlier ones (#2198): the usual
//! time and the slow quarter of its repository, and of the tasks alike it where there are
//! enough. No model: the rules stand in `assess_rules.toml`. A pure read of the log. A title is
//! compared only with titles of the same repository.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{ActorKind, Body, Event, Known, TaskAssessed, TaskState, Times};

/// How long after a task's end a tell may still name its pull request.
const LINK_GRACE_MIN: i64 = 60;
/// Words too common in a title to tell two tasks apart.
const COMMON: [&str; 24] = [
    "the", "and", "for", "its", "from", "with", "into", "when", "are", "that", "one", "can", "has",
    "per", "then", "does", "this", "out", "under", "before", "after", "not", "only", "every",
];

/// The kinds a task may be given.
pub const KINDS: [&str; 6] = [
    "fix",
    "feature",
    "text-look",
    "research",
    "data",
    "operation",
];

/// The event types a record is made of.
pub const TYPES: [&str; 7] = [
    "task.created",
    "task.assessed",
    "task.assigned",
    "task.state",
    "spawn.requested",
    "msg.sent",
    "merge.done",
];

#[derive(Debug, Deserialize)]
pub struct Rules {
    alike: Alike,
    kind: Vec<KindRule>,
    second_look: Vec<SecondLook>,
}

#[derive(Debug, Deserialize)]
struct KindRule {
    name: String,
    /// How sure the rule is, in words; without it nothing is said of the kind.
    says: Option<String>,
    /// Whether the kind's own usual time is said.
    #[serde(default)]
    times: bool,
    starts: Vec<String>,
    words: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct SecondLook {
    names: String,
    words: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Alike {
    min: usize,
    take: usize,
    similarity: f64,
}

impl Rules {
    /// The rules the binary carries.
    pub fn shipped() -> Self {
        toml::from_str(include_str!("assess_rules.toml")).expect("the shipped rules parse")
    }

    /// The first kind rule `title` matches.
    fn kind(&self, title: &str) -> Option<&KindRule> {
        let lower = title.to_lowercase();
        let words = words(title);
        let starts = |s: &String| {
            lower
                .strip_prefix(s.as_str())
                .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
        };
        self.kind.iter().find(|k| {
            k.starts.iter().any(starts) || k.words.iter().any(|w| words.contains(w.as_str()))
        })
    }

    /// What `title` names that wants a second look.
    fn second_look(&self, title: &str) -> Vec<String> {
        let words = words(title);
        self.second_look
            .iter()
            .filter(|s| s.words.iter().any(|w| words.contains(w.as_str())))
            .map(|s| s.names.clone())
            .collect()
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

/// One finished task as the log has it.
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    /// The kind last given for it (`task.assessed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Who gave that kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_by: Option<ActorKind>,
    /// The advice as it was first given for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<TaskAssessed>,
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
        kind: Option<String>,
        kind_by: Option<ActorKind>,
        kept: Option<TaskAssessed>,
    }
    let mut tasks: BTreeMap<&str, Seen> = BTreeMap::new();
    let mut spawns = Spawns::new();
    let mut named = Named::new();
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
            // It may be written before the task is: a spawn advises first.
            (Known::TaskAssessed(d), Some(t)) => {
                let s = tasks.entry(t).or_default();
                if d.kind.is_some() {
                    s.kind = d.kind.clone();
                    s.kind_by = Some(e.actor.kind);
                }
                if s.kept.is_none() && (d.repo_times.is_some() || d.rule_kind.is_some()) {
                    s.kept = Some(d.clone());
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
            let scope = spawn.map(|x| x.1.to_string()).unwrap_or(s.project);
            Some(Record {
                task: task.to_string(),
                title: s.title,
                scope: scope.to_lowercase(),
                start,
                end: merged.unwrap_or(done),
                expect_s: s.expect_s,
                kind: s.kind,
                kind_by: s.kind_by,
                kept: s.kept,
                issue: spawn.and_then(|x| x.2),
                prs: prs.into_iter().map(|(_, pr)| pr).collect(),
            })
        })
        .collect();
    out.sort_by(|a, b| (a.start, &a.task).cmp(&(b.start, &b.task)));
    out
}

/// The times of `took`; `None` with fewer than `min`.
fn times(mut took: Vec<u64>, min: usize) -> Option<Times> {
    took.sort_unstable();
    let last = took.len().checked_sub(1)?;
    (took.len() >= min).then(|| Times {
        n: took.len(),
        usual_s: took[last / 2],
        slow_s: took[(last * 3).div_ceil(4)],
    })
}

/// What the record says of a task.
#[derive(Debug, Clone, Serialize)]
pub struct Advice {
    pub repo: String,
    /// Of every finished task of the repository.
    pub repo_times: Option<Times>,
    /// Of the tasks alike this one.
    pub alike_times: Option<Times>,
    /// The tasks alike, the most alike first: their issue or pull request, else their id.
    pub alike: Vec<String>,
    /// The kind the title says, when a rule that is sure enough to say it matched, and how sure.
    pub kind: Option<String>,
    /// The usual time of the repository's tasks of that kind, where the kind's is the closer guess.
    pub kind_times: Option<Times>,
    /// What the title names that wants a second look: a rule, not a guess.
    pub second_look: Vec<String>,
    /// The name of the kind rule the title matched, sure enough to say or not.
    pub rule_kind: Option<String>,
}

impl Advice {
    /// What the log keeps of it, with the kind its writer gave.
    pub fn kept(&self, kind: Option<String>) -> TaskAssessed {
        TaskAssessed {
            kind,
            rule_kind: self.rule_kind.clone(),
            repo_times: self.repo_times,
            alike_times: self.alike_times,
            kind_times: self.kind_times,
            alike: self.alike.clone(),
        }
    }
}

/// The finished tasks of `past` that are alike `title`, the most alike first.
fn alike<'a>(rules: &Rules, title: &str, past: &[&'a Record]) -> Vec<&'a Record> {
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
    let told = |w: &String| !COMMON.contains(&w.as_str());
    let mine: BTreeSet<String> = words(title).into_iter().filter(told).collect();
    let mut near: Vec<(f64, &Record)> = past
        .iter()
        .zip(&titles)
        .filter_map(|(r, theirs)| {
            let theirs: BTreeSet<&String> = theirs.iter().filter(|w| told(w)).collect();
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
            (all > 0.0 && shared / all >= rules.alike.similarity).then(|| (shared / all, *r))
        })
        .collect();
    near.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.start.cmp(&a.1.start)));
    near.truncate(rules.alike.take);
    near.into_iter().map(|(_, r)| r).collect()
}

/// What `records` say of `title` in `repo`. `issue` is the task's own, whose earlier runs do not
/// count as alike.
pub fn advise(
    rules: &Rules,
    records: &[Record],
    title: &str,
    repo: &str,
    issue: Option<u64>,
) -> Advice {
    let repo = repo.to_lowercase();
    let past: Vec<&Record> = records.iter().filter(|r| r.scope == repo).collect();
    let others: Vec<&Record> = past
        .iter()
        .copied()
        .filter(|r| issue.is_none() || r.issue != issue)
        .collect();
    let near = alike(rules, title, &others);
    let took = |of: &[&Record]| of.iter().map(|r| r.took_s()).collect();
    let said = rules.kind(title).filter(|k| k.says.is_some());
    let of_kind = said.filter(|k| k.times).map(|k| {
        let same = |r: &&&Record| rules.kind(&r.title).is_some_and(|x| x.name == k.name);
        others.iter().filter(same).map(|r| r.took_s()).collect()
    });
    Advice {
        rule_kind: rules.kind(title).map(|k| k.name.clone()),
        kind: said.and_then(|k| k.says.clone()),
        kind_times: of_kind.and_then(|took| times(took, rules.alike.min)),
        second_look: rules.second_look(title),
        repo_times: times(took(&past), rules.alike.min),
        alike_times: times(took(&near), rules.alike.min),
        alike: near
            .iter()
            .map(|r| match r.issue.or_else(|| r.prs.first().copied()) {
                Some(n) => format!("#{n}"),
                None => r.task.clone(),
            })
            .collect(),
        repo,
    }
}

fn span(seconds: u64) -> String {
    let min = (seconds + 30) / 60;
    match min {
        0..60 => format!("{min} min"),
        60..2880 => format!("{} h {:02} min", min / 60, min % 60),
        _ => format!("{} days", (min + 720) / 1440),
    }
}

/// The advice in words: the repository's number first, as it is the surer one.
pub fn render(a: &Advice) -> String {
    let line = |t: Times| {
        format!(
            "usually {}, three in four within {} (by {} finished tasks)",
            span(t.usual_s),
            span(t.slow_s),
            t.n
        )
    };
    let mut o = match a.repo_times {
        Some(t) => format!("a task in {}: {}\n", a.repo, line(t)),
        None => format!("no history for {}: too few finished tasks\n", a.repo),
    };
    match a.alike_times {
        Some(t) => {
            let _ = writeln!(
                o,
                "tasks alike this one: {}: {}",
                line(t),
                a.alike.join(", ")
            );
        }
        None => o.push_str("tasks alike this one: no history for this\n"),
    }
    match &a.kind {
        Some(says) => {
            let _ = writeln!(o, "kind: {says}");
        }
        None => o.push_str("kind: not clear from the title\n"),
    }
    if let Some(t) = a.kind_times {
        let _ = writeln!(o, "tasks of this kind here: {}", line(t));
    }
    if !a.second_look.is_empty() {
        let _ = writeln!(
            o,
            "needs a second look: the title names {}",
            a.second_look.join(" and ")
        );
    }
    o
}

/// The two lines a spawn prints: the usual time and, where no `--expect` was given, that time
/// as a proposal. It changes nothing.
pub fn render_spawn(a: &Advice, expect_given: bool) -> String {
    let mut o = match a.repo_times {
        Some(t) => format!(
            "assess: a task in {} usually takes {}, three in four within {}",
            a.repo,
            span(t.usual_s),
            span(t.slow_s)
        ),
        None => format!("assess: no history for {}", a.repo),
    };
    if let Some(t) = a.alike_times {
        let _ = write!(o, "; tasks alike this one {}", span(t.usual_s));
    }
    if let Some(says) = &a.kind {
        let _ = write!(o, "; kind: {says}");
    }
    if !a.second_look.is_empty() {
        let _ = write!(
            o,
            "; needs a second look: the title names {}",
            a.second_look.join(" and ")
        );
    }
    o.push('\n');
    if let Some(t) = a.repo_times.filter(|_| !expect_given) {
        let _ = writeln!(
            o,
            "assess: no --expect given; proposed: --expect {}m",
            ((t.usual_s + 30) / 60).max(1)
        );
    }
    o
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

fn median(mut v: Vec<u64>) -> Option<u64> {
    v.sort_unstable();
    v.get(v.len().checked_sub(1)? / 2).copied()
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

/// The guesses for one set of tasks, against what they took.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Guesses {
    pub repo: Off,
    pub all: Off,
    /// Over those of the set that have alike tasks enough.
    pub alike: Off,
    /// Over those of the set that were started with an `--expect`.
    pub expect: Off,
}

/// The time of the kind against the repository's, over the same tasks.
#[derive(Debug, Clone, Default, Serialize)]
pub struct KindTimes {
    pub kind: Off,
    pub repo: Off,
}

/// A kind the rules say, against the tasks a person or another agent sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Sorted {
    /// Tasks sorted as this kind, and those of them the rules found.
    pub there: usize,
    pub found: usize,
    /// Sorted tasks the rules called this kind, and those of them that were.
    pub said: usize,
    pub right: usize,
}

/// How good the advice is over the newest tasks of the record.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Score {
    pub finished: usize,
    pub judged: usize,
    /// Every judged task whose repository had a history.
    pub every: Guesses,
    /// Those of them with alike tasks enough, so that all guesses meet the same tasks.
    pub with_alike: Guesses,
    /// Those of them started with an `--expect`, the same way.
    pub with_expect: Guesses,
    /// Over the tasks of a kind whose own time is said.
    pub with_kind: KindTimes,
    /// Each kind the rules say, over the sorted tasks of the whole record.
    pub sorted: BTreeMap<String, Sorted>,
    /// The same against the kinds agents gave, and those people gave.
    pub by_agents: BTreeMap<String, Sorted>,
    pub by_people: BTreeMap<String, Sorted>,
    /// Judged tasks whose advice was kept, so that it is scored as it was given.
    pub kept: usize,
}

/// Judge each of the newest `newest` of `records` by what had ended before it began, and set
/// what it took against it.
pub fn score(
    rules: &Rules,
    records: &[Record],
    newest: usize,
    sorted: &BTreeMap<String, String>,
) -> Score {
    let (mut kind_guess, mut repo_guess) = (vec![], vec![]);
    let mut kept = 0;
    let from = records.len().saturating_sub(newest);
    // (repo, all, alike, expect) as (guess, took): every task, those with alike, with expect.
    let mut sets: [[Vec<(u64, u64)>; 4]; 3] = Default::default();
    for r in &records[from..] {
        let past: Vec<&Record> = records.iter().filter(|p| p.end < r.start).collect();
        let of_repo: Vec<&Record> = past
            .iter()
            .copied()
            .filter(|p| p.scope == r.scope)
            .collect();
        let k = r.kept.as_ref();
        let worked_out = || {
            times(
                of_repo.iter().map(|p| p.took_s()).collect(),
                rules.alike.min,
            )
        };
        let Some(repo) = k.and_then(|k| k.repo_times).or_else(worked_out) else {
            continue;
        };
        kept += usize::from(k.is_some());
        let all = median(past.iter().map(|p| p.took_s()).collect()).unwrap_or(repo.usual_s);
        let near = match k {
            Some(k) => k.alike_times,
            None => {
                let near = alike(rules, &r.title, &of_repo);
                times(near.iter().map(|p| p.took_s()).collect(), rules.alike.min)
            }
        };
        let of_kind = match k {
            Some(k) => k.kind_times,
            None => rules.kind(&r.title).filter(|k| k.times).and_then(|k| {
                let same = |p: &&&Record| rules.kind(&p.title).is_some_and(|x| x.name == k.name);
                let took = of_repo.iter().filter(same).map(|p| p.took_s()).collect();
                times(took, rules.alike.min)
            }),
        };
        if let Some(kind) = of_kind {
            kind_guess.push((kind.usual_s, r.took_s()));
            repo_guess.push((repo.usual_s, r.took_s()));
        }
        let of = [true, near.is_some(), r.expect_s.is_some()];
        for (set, _) in sets.iter_mut().zip(of).filter(|(_, of)| *of) {
            set[0].push((repo.usual_s, r.took_s()));
            set[1].push((all, r.took_s()));
            set[2].extend(near.map(|n| (n.usual_s, r.took_s())));
            set[3].extend(r.expect_s.map(|e| (e, r.took_s())));
        }
    }
    let [every, with_alike, with_expect] = sets.map(|[repo, all, alike, expect]| Guesses {
        repo: off(&repo),
        all: off(&all),
        alike: off(&alike),
        expect: off(&expect),
    });
    Score {
        finished: records.len(),
        judged: records.len() - from,
        every,
        with_alike,
        with_expect,
        with_kind: KindTimes {
            kind: off(&kind_guess),
            repo: off(&repo_guess),
        },
        sorted: against(rules, records, sorted),
        by_agents: against(rules, records, &given(records, ActorKind::Agent)),
        by_people: against(rules, records, &given(records, ActorKind::Human)),
        kept,
    }
}

/// The kinds `by` gave, by task id.
fn given(records: &[Record], by: ActorKind) -> BTreeMap<String, String> {
    records
        .iter()
        .filter(|r| r.kind_by == Some(by))
        .filter_map(|r| Some((r.task.clone(), r.kind.clone()?)))
        .collect()
}

/// The kinds the rules say against the kinds `sorted` gives the tasks, by task id.
fn against(
    rules: &Rules,
    records: &[Record],
    sorted: &BTreeMap<String, String>,
) -> BTreeMap<String, Sorted> {
    let mut out: BTreeMap<String, Sorted> = rules
        .kind
        .iter()
        .filter(|k| k.says.is_some() && !sorted.is_empty())
        .map(|k| (k.name.clone(), Sorted::default()))
        .collect();
    for r in records {
        let Some(truth) = sorted.get(&r.task) else {
            continue;
        };
        // As it was said then, where that was kept.
        let said = match &r.kept {
            Some(k) => k.rule_kind.as_ref(),
            None => rules.kind(&r.title).map(|k| &k.name),
        };
        if let Some(s) = out.get_mut(truth) {
            s.there += 1;
            s.found += usize::from(said == Some(truth));
        }
        if let Some(s) = said.and_then(|k| out.get_mut(k)) {
            s.said += 1;
            s.right += usize::from(said == Some(truth));
        }
    }
    out
}

/// A sorted sample: one `<task id> <kind>` a line.
pub fn read_sorted(file: &std::path::Path) -> std::io::Result<BTreeMap<String, String>> {
    Ok(std::fs::read_to_string(file)?
        .lines()
        .filter_map(|l| l.trim().split_once(char::is_whitespace))
        .map(|(task, kind)| (task.to_string(), kind.trim().to_string()))
        .collect())
}

/// The table, with no title in it.
pub fn render_score(s: &Score) -> String {
    let mut o = format!(
        "{} finished tasks; the newest {} judged, each by what had ended before it began\n",
        s.finished, s.judged
    );
    for (name, g) in [
        ("with a history of the repository", &s.every),
        ("with 3 or more alike", &s.with_alike),
        ("started with an --expect", &s.with_expect),
    ] {
        let _ = writeln!(o, "{name}:");
        for (guess, x) in [
            ("median of the repository", &g.repo),
            ("median of all", &g.all),
            ("alike tasks", &g.alike),
            ("--expect as given", &g.expect),
        ] {
            let _ = writeln!(
                o,
                "  {guess}: off by a factor of {:.1}, {} min (n={})",
                x.factor, x.minutes, x.n
            );
        }
    }
    let k = &s.with_kind;
    let _ = writeln!(
        o,
        "of a kind whose time is said: the kind's median off by a factor of {:.1}, {} min; the \
         repository's {:.1}, {} min (n={})",
        k.kind.factor, k.kind.minutes, k.repo.factor, k.repo.minutes, k.kind.n
    );
    let _ = writeln!(o, "scored as the advice was given: {} of them", s.kept);
    if [&s.sorted, &s.by_agents, &s.by_people]
        .iter()
        .all(|t| t.is_empty())
    {
        o.push_str("kind: no sorted sample given (--truth), and no task was given a kind\n");
    }
    for (of, table) in [
        ("", &s.sorted),
        (" (given by agents)", &s.by_agents),
        (" (given by people)", &s.by_people),
    ] {
        for (kind, x) in table {
            let _ = writeln!(
                o,
                "kind {kind}{of}: found {} of {}, right {} of {} times said",
                x.found, x.there, x.right, x.said
            );
        }
    }
    o
}

#[cfg(test)]
mod tests;
