//! Whether CI on a base branch is red (#1433). PRs take their macOS check after the merge,
//! so a red branch is told to the leads and the coordinator, and `agent-fleet merge` takes only
//! its fix. Read from GitHub each time: the only thing kept is the jobs of finished runs
//! ([`Cache`]). A failed job is cleared by the same job passing on a newer commit, or by a whole
//! green run; so does a run started by hand that the same jobs passed in (#2555, [`by_hand`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use futures_util::stream::{self, StreamExt};
use serde_json::Value;

use crate::event::{Level, MsgSent};

mod filters;
pub mod gone;
pub mod lost;
pub mod mend;
pub mod night;
pub mod silent;
pub mod usual;

/// One workflow with a failure on the branch that no newer commit has passed.
#[derive(Clone, Debug, PartialEq)]
pub struct Red {
    pub workflow: String,
    /// GitHub's id of the workflow of `run`; 0 when the list did not say.
    pub workflow_id: u64,
    /// The newest green run's commit; `None` when none of the runs read is green.
    pub green: Option<String>,
    /// The commits whose failure still stands, newest first; never empty.
    pub failed: Vec<String>,
    /// The newest of those runs.
    pub run: u64,
    /// The oldest run read whose failure still stands: a streak that began after a dismissed run
    /// is a new one.
    pub first_run: u64,
    /// The jobs waited for. Empty: a run whose failed jobs are not known, so only a whole green
    /// run clears it.
    pub jobs: Vec<String>,
    /// The newest unfinished run of a commit newer than the failed ones: it may clear this.
    pub waiting: Option<Waiting>,
    /// A run by hand that may have mended this, when that could not be told.
    pub unsure: Option<String>,
    /// The failed jobs are known and all ran on a Mac.
    pub mac: bool,
    /// #2775: whether its mend is in.
    pub state: mend::State,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Waiting {
    pub run: u64,
    pub sha: String,
    /// GitHub's word: `queued`, `in_progress`.
    pub status: String,
    pub since: String,
}

fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

impl Red {
    /// What failed, what is waited for and since when; `told` finds an episode again by
    /// `first` and `since`.
    pub fn says(&self) -> String {
        let waits = match self.jobs.as_slice() {
            [] => "a green run".to_string(),
            jobs => format!("job `{}` to pass", jobs.join("`, `")),
        };
        let unsure = self.unsure.as_ref().map(|u| format!("; {u}"));
        format!(
            "{} failed at {}, waiting for {waits}, {}, {}{}{}",
            self.workflow,
            short(&self.failed[0]),
            self.first(),
            self.since(),
            unsure.unwrap_or_default(),
            self.state.says()
        )
    }

    /// What a refusal adds when a newer commit's run is not finished; else nothing.
    pub fn awaits(&self) -> String {
        let Some(w) = &self.waiting else {
            return String::new();
        };
        let ends = match self.jobs.as_slice() {
            [] => "its success ends".to_string(),
            jobs => format!("job `{}` passing there ends", jobs.join("`, `")),
        };
        format!(
            "; a repair may be merged already: run {} of {} is {} since {}; {ends} this red, a failure does not, so merge again then",
            w.run,
            short(&w.sha),
            w.status,
            w.since
        )
    }

    fn first(&self) -> String {
        let oldest = self.failed.last().map_or("", |s| short(s));
        format!("first failed at {oldest}")
    }

    fn since(&self) -> String {
        match &self.green {
            Some(g) => format!("green last at {}", short(g)),
            None => "no green run among the last read".into(),
        }
    }
}

/// A red that a run started by hand took away.
#[derive(Clone, Debug, PartialEq)]
pub struct Lifted {
    pub workflow: String,
    /// The oldest commit whose failure stood.
    pub first: String,
    /// The run by hand.
    pub by: u64,
}

impl Lifted {
    pub fn says(&self) -> String {
        format!(
            "the red {} (first failed at {}) is lifted by run {}, started by hand",
            self.workflow,
            short(&self.first),
            self.by
        )
    }
}

/// A run that failed only because GitHub cancelled a job before any of its steps ran (#320's
/// proof): it says nothing about the commit.
#[derive(Debug, PartialEq)]
pub struct Dropped {
    pub workflow: String,
    pub sha: String,
    pub run: u64,
}

/// What a branch's CI says.
#[derive(Debug, Default, PartialEq)]
pub struct Ci {
    pub red: Vec<Red>,
    pub lifted: Vec<Lifted>,
    /// Newer than the failure or the green run that decided, so still owed a re-run.
    pub dropped: Vec<Dropped>,
    /// What was not read, where a failure could hide: said by whoever asked.
    pub unread: Vec<String>,
    /// Scheduled runs with something to say; only [`read_gated`] reads them.
    pub nights: Vec<night::Night>,
    /// Notices whose workflow cannot turn green; only [`read_gated`] looks.
    pub gone: Vec<gone::Finding>,
    /// Jobs of a newest run whose machine GitHub lost or never gave: no red, one re-run.
    pub lost: Vec<lost::Lost>,
}

/// How many push runs are listed; older ones are not looked at.
const LISTED: usize = 50;

/// How many runs' jobs are asked for side by side.
const AT_ONCE: usize = 6;

/// The jobs of finished runs, which never change; a re-run is a new attempt, so another key.
/// [`Cache::save`] writes only what was asked for since [`Cache::load`], so nothing piles up.
#[derive(Default)]
pub struct Cache {
    old: BTreeMap<String, Value>,
    used: Mutex<BTreeMap<String, Value>>,
    /// Whether the last [`read`] with this cache found a red on a Mac.
    mac_red: AtomicBool,
    /// The newest push runs of each repository's default branch, as the last [`read`] listed them.
    pushes: Mutex<BTreeMap<String, Value>>,
}

impl Cache {
    /// An absent or unreadable file is an empty cache.
    pub fn load(path: &Path) -> Self {
        let old = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        Cache {
            old: old.unwrap_or_default(),
            used: Mutex::default(),
            mac_red: AtomicBool::default(),
            pushes: Mutex::default(),
        }
    }

    /// #2775: a Mac job that has started may then be what proves a mend.
    pub fn mac_red(&self) -> bool {
        self.mac_red.load(Ordering::Relaxed)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&*self.used.lock().unwrap())?)
            .with_context(|| tmp.display().to_string())?;
        std::fs::rename(&tmp, path).with_context(|| path.display().to_string())
    }

    /// The jobs of one run of the list; `None` when GitHub did not give them.
    async fn jobs(&self, bin: &str, repo: &str, run: &Value) -> Option<Value> {
        let id = id_of(run);
        let key = format!("{repo} {id} {}", run["attempt"]);
        let finished = run["status"] == "completed";
        // Asked before in this process, else kept in the file.
        let kept = self.used.lock().unwrap().get(&key).cloned();
        let kept = kept.or_else(|| self.old.get(&key).cloned());
        let kept = kept.filter(|_| finished);
        let found = match kept {
            Some(v) => v,
            None => {
                let path = format!("repos/{repo}/actions/runs/{id}/jobs?per_page=100");
                let out = crate::forge::github::text(bin, &["api", &path])
                    .await
                    .ok()?;
                serde_json::from_str(&out).ok()?
            }
        };
        if finished && listed(&found).is_some() {
            self.used.lock().unwrap().insert(key, found.clone());
        }
        Some(found)
    }

    /// GitHub's annotations of the job `id`; `None` when it did not give them. Kept once they
    /// hold a failure: GitHub can list that one a moment after the job ended.
    async fn annotations(&self, bin: &str, repo: &str, id: u64) -> Option<Value> {
        let key = format!("{repo} job {id} annotations");
        let kept = self.used.lock().unwrap().get(&key).cloned();
        let found = match kept.or_else(|| self.old.get(&key).cloned()) {
            Some(v) => v,
            None => crate::forge::annotations(bin, repo, id).await.ok()?,
        };
        let mut all = found.as_array().into_iter().flatten();
        if all.any(|a| a["annotation_level"] == "failure") {
            self.used.lock().unwrap().insert(key, found.clone());
        }
        Some(found)
    }

    /// The file at `path` at the commit `sha`, which never changes; `None` when there is none, or
    /// GitHub did not give it.
    async fn file(&self, bin: &str, repo: &str, path: &str, sha: &str) -> Option<String> {
        if path.is_empty() || sha.is_empty() {
            return None;
        }
        let key = format!("{repo} {sha} {path}");
        let kept = self.used.lock().unwrap().get(&key).cloned();
        let found = match kept.or_else(|| self.old.get(&key).cloned()) {
            Some(v) => v,
            None => {
                let via = crate::forge::Via {
                    program: bin,
                    limit: crate::forge::LIMIT,
                };
                Value::from(crate::forge::file(via, repo, path, sha).await.ok()??)
            }
        };
        self.used.lock().unwrap().insert(key, found.clone());
        found.as_str().map(String::from)
    }
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// The jobs that passed, of one run's push or by hand: what clears a failed job of that name.
fn passed_in(jobs: &[Value]) -> impl Iterator<Item = String> + '_ {
    jobs.iter()
        .filter(|j| j["conclusion"] == "success")
        .map(|j| text(j, "name").to_string())
}

/// Jobs that passed in a run by hand, by the push run they count against.
type Passed = BTreeMap<u64, BTreeSet<String>>;

/// Whether the commit `head` is `sha` or contains it.
async fn contains(bin: &str, repo: &str, head: &str, sha: &str) -> Result<bool> {
    if head == sha {
        return Ok(true);
    }
    let status = crate::forge::compare_status(bin, repo, sha, head).await?;
    Ok(matches!(status.as_str(), "ahead" | "identical"))
}

/// What a red is judged from, for the look at the runs by hand.
struct Look<'a> {
    bin: &'a str,
    repo: &'a str,
    cache: &'a Cache,
    push: &'a Value,
    pulls: &'a Value,
    jobs: &'a BTreeMap<u64, Value>,
}

/// What one workflow's runs by hand do to its red.
enum Hand {
    /// The run that lifts it, and what that run passed for each push run before it.
    Lifts(u64, Passed),
    Holds,
    CannotTell(String),
}

/// What the runs by hand `hand` do to `red` (#2555). One counts against the push runs whose
/// latest attempt started before it and whose commit it has or contains, once every job still
/// failed in those has passed in it, and never once a job of it failed or was cancelled: a job
/// that was skipped, or that it lacks, keeps them all. Each run by itself, the newest that lifts
/// first.
async fn by_hand(look: &Look<'_>, red: &Red, hand: &[Value]) -> Hand {
    let Look {
        bin,
        repo,
        cache,
        push,
        pulls,
        jobs,
    } = *look;
    let push = push.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut untold = None;
    let ours = |h: &&Value| {
        name_of(h) == red.workflow && matches!(h["conclusion"].as_str(), Some("success" | ""))
    };
    for h in hand.iter().filter(ours) {
        let older: Vec<&Value> = push
            .iter()
            .filter(|r| name_of(r) == red.workflow)
            .filter(|r| text(r, "startedAt") < text(h, "startedAt"))
            .collect();
        let stands = |r: &&&Value| red.failed.iter().any(|sha| sha == text(r, "headSha"));
        let Some(newest) = older.iter().find(stands) else {
            continue;
        };
        let by = id_of(h);
        let cannot = |why: String| {
            format!("whether run {by}, started by hand, mends it cannot be told: {why}")
        };
        // The branch only moves forward, so the newest of them stands for the older ones.
        match contains(bin, repo, text(h, "headSha"), text(newest, "headSha")).await {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => {
                untold.get_or_insert(cannot(format!("{e:#}")));
                continue;
            }
        }
        let found = cache.jobs(bin, repo, h).await;
        let Some(all) = found.as_ref().and_then(listed) else {
            untold.get_or_insert(cannot("its jobs were not read whole".into()));
            continue;
        };
        if all
            .iter()
            .any(|j| failed(j) || j["conclusion"] == "cancelled")
        {
            continue;
        }
        if red.jobs.is_empty() {
            untold.get_or_insert(cannot("the failed jobs are not known".into()));
            continue;
        }
        let ok: BTreeSet<String> = passed_in(all).collect();
        let mine: Passed = older.iter().map(|r| (id_of(r), ok.clone())).collect();
        let older: Value = older.into_iter().cloned().collect();
        let left = judge_with(&older, pulls, jobs, &mine);
        if !left.iter().any(|r| r.workflow == red.workflow) {
            return Hand::Lifts(by, mine);
        }
    }
    untold.map_or(Hand::Holds, Hand::CannotTell)
}

/// `red` less what runs by hand lift of it; those that could not be judged are said on the red.
async fn lift(look: &Look<'_>, branch: &str, mut red: Vec<Red>) -> (Vec<Red>, Vec<Lifted>) {
    let Look {
        bin,
        repo,
        push,
        pulls,
        jobs,
        ..
    } = *look;
    let fields = "workflowName,conclusion,status,attempt,headSha,databaseId,startedAt";
    let event = "workflow_dispatch";
    let listed = crate::forge::runs_started_by(bin, repo, branch, event, fields, LISTED);
    let hand = match listed.await {
        Ok(hand) => hand,
        Err(e) => {
            for r in &mut red {
                r.unsure = Some(format!("runs started by hand were not read: {e:#}"));
            }
            return (red, Vec::new());
        }
    };
    let mut passed = Passed::new();
    let mut lifted = Vec::new();
    let mut unsure = BTreeMap::new();
    for r in &red {
        match by_hand(look, r, &hand).await {
            Hand::Lifts(by, mine) => {
                passed.extend(mine);
                lifted.push(Lifted {
                    workflow: r.workflow.clone(),
                    first: r.failed.last().cloned().unwrap_or_default(),
                    by,
                });
            }
            Hand::CannotTell(why) => {
                unsure.insert(r.workflow.clone(), why);
            }
            Hand::Holds => {}
        }
    }
    if !lifted.is_empty() {
        red = judge_with(push, pulls, jobs, &passed);
        lifted.retain(|l| !red.iter().any(|r| r.workflow == l.workflow));
    }
    for r in &mut red {
        r.unsure = unsure.remove(&r.workflow);
    }
    (red, lifted)
}

pub(crate) fn failed(run: &Value) -> bool {
    matches!(
        run["conclusion"].as_str(),
        Some("failure" | "timed_out" | "startup_failure")
    )
}

/// Whether a failed run's jobs (`GET repos/<repo>/actions/runs/<id>/jobs`) prove nothing: all
/// are listed, some did not pass, and each of those never ran.
fn no_job_failed(v: &Value) -> bool {
    let Some(jobs) = v["jobs"].as_array() else {
        return false;
    };
    let mut bad = jobs
        .iter()
        .filter(|j| {
            !matches!(
                j["conclusion"].as_str(),
                Some("success" | "skipped" | "neutral")
            )
        })
        .peekable();
    v["total_count"].as_u64() == Some(jobs.len() as u64)
        && bad.peek().is_some()
        && bad.all(|j| crate::merge::never_ran(j) || lost::is(j))
}

/// The jobs of one run, when all of them are listed.
fn listed(v: &Value) -> Option<&Vec<Value>> {
    let jobs = v["jobs"].as_array()?;
    (v["total_count"].as_u64() == Some(jobs.len() as u64)).then_some(jobs)
}

fn name_of(run: &Value) -> &str {
    run["workflowName"].as_str().unwrap_or_default()
}

fn id_of(run: &Value) -> u64 {
    run["databaseId"].as_u64().unwrap_or_default()
}

/// The workflow's runs newer than its newest green one, newest first, and that one's commit.
fn since_green<'a>(push: &'a [Value], workflow: &str) -> (Vec<&'a Value>, Option<String>) {
    let mut newer = Vec::new();
    for r in push.iter().filter(|r| name_of(r) == workflow) {
        if r["conclusion"] == "success" {
            return (newer, r["headSha"].as_str().map(String::from));
        }
        newer.push(r);
    }
    (newer, None)
}

/// `push` is the branch's push runs, newest first; `pulls` some `pull_request` runs; `jobs` what
/// could be read of the runs' jobs (`GET repos/<repo>/actions/runs/<id>/jobs`), by run. Only a
/// workflow that also checks PRs counts: a failed deploy does not stop merges.
///
/// A job that failed stands until the job of that name passed in a newer run, which may still be
/// going; cancelled, skipped or running proves nothing either way. A failed run whose jobs do
/// not say what failed stands until a whole run is green.
pub fn judge(push: &Value, pulls: &Value, jobs: &BTreeMap<u64, Value>) -> Vec<Red> {
    judge_with(push, pulls, jobs, &Passed::new())
}

/// [`judge`] with what passed by hand.
fn judge_with(
    push: &Value,
    pulls: &Value,
    jobs: &BTreeMap<u64, Value>,
    by_hand: &Passed,
) -> Vec<Red> {
    let list = |v: &'_ Value| v.as_array().cloned().unwrap_or_default();
    let checks_prs: BTreeSet<String> = list(pulls).iter().map(|r| name_of(r).to_string()).collect();
    let runs = list(push);
    let mut out = Vec::new();
    for workflow in checks_prs {
        let (newer, green) = since_green(&runs, &workflow);
        let mut passed = BTreeSet::new();
        let mut owed = BTreeSet::new();
        let mut unknown = false;
        let mut stands = Vec::new();
        let mut run = 0;
        let mut first_run = 0;
        let mut workflow_id = 0;
        let mut waiting = None;
        for r in newer {
            let found = jobs.get(&id_of(r));
            let all = found.and_then(listed);
            let name = |j: &Value| j["name"].as_str().unwrap_or_default().to_string();
            let bad: Vec<String> = all
                .into_iter()
                .flatten()
                .filter(|j| failed(j) && !crate::merge::never_ran(j) && !lost::is(j))
                .map(name)
                .collect();
            let hand = by_hand.get(&id_of(r));
            let still: Vec<&String> = bad
                .iter()
                .filter(|j| !passed.contains(*j) && !hand.is_some_and(|h| h.contains(*j)))
                .collect();
            // A run that failed with nothing to say what did: as if it could not be read.
            let dark = failed(r) && bad.is_empty() && !found.is_some_and(no_job_failed);
            if dark || !still.is_empty() {
                if stands.is_empty() {
                    run = id_of(r);
                    workflow_id = r["workflowDatabaseId"].as_u64().unwrap_or_default();
                }
                first_run = id_of(r);
                stands.push(r["headSha"].as_str().unwrap_or_default().to_string());
            } else if stands.is_empty() && waiting.is_none() && r["conclusion"] == "" {
                let text = |key: &str| r[key].as_str().unwrap_or_default().to_string();
                waiting = Some(Waiting {
                    run: id_of(r),
                    sha: text("headSha"),
                    status: text("status"),
                    since: text("createdAt"),
                });
            }
            unknown |= dark;
            owed.extend(still.into_iter().cloned());
            passed.extend(all.into_iter().flat_map(|jobs| passed_in(jobs)));
        }
        if !stands.is_empty() {
            out.push(Red {
                unsure: None,
                mac: false,
                state: mend::State::Red,
                workflow,
                workflow_id,
                green,
                failed: stands,
                run,
                first_run,
                waiting,
                jobs: if unknown {
                    Vec::new()
                } else {
                    owed.into_iter().collect()
                },
            });
        }
    }
    out
}

/// What `branch` requires by its protection and its rulesets: whether any status check, and
/// their names. Without `every`, a protection that lists some answers for both, and the
/// rulesets are not asked.
async fn required(
    bin: &str,
    repo: &str,
    branch: &str,
    every: bool,
) -> Result<(bool, BTreeSet<String>)> {
    let json = |out: String| serde_json::from_str::<Value>(&out).context("gh api: bad JSON");
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let context = |c: &Value| c["context"].as_str().map(String::from);
    let at = format!("repos/{repo}/branches/{branch}");
    let v = json(crate::forge::github::text(bin, &["api", &at]).await?)?;
    let p = &v["protection"]["required_status_checks"];
    let mut any = false;
    let mut names = BTreeSet::new();
    if p["enforcement_level"] != "off" {
        let (contexts, checks) = (list(&p["contexts"]), list(&p["checks"]));
        any = !contexts.is_empty() || !checks.is_empty();
        names.extend(contexts.iter().filter_map(|c| c.as_str().map(String::from)));
        names.extend(checks.iter().filter_map(context));
    }
    if any && !every {
        return Ok((any, names));
    }
    let at = format!("repos/{repo}/rules/branches/{branch}");
    match crate::forge::github::text(bin, &["api", &at]).await {
        Ok(out) => {
            let rules = list(&json(out)?);
            let status = rules
                .iter()
                .filter(|r| r["type"] == "required_status_checks");
            for r in status {
                // A rule with an empty list counts as required all the same.
                any = true;
                let checks = list(&r["parameters"]["required_status_checks"]);
                names.extend(checks.iter().filter_map(context));
            }
        }
        // A private repository on a free plan can have no ruleset: GitHub says so with a 403.
        Err(e) if format!("{e:#}").contains("Upgrade to GitHub Pro") => {}
        Err(e) => return Err(e),
    }
    Ok((any, names))
}

/// The check names protection and rulesets require on `branch`; none when it requires none.
pub async fn required_names(bin: &str, repo: &str, branch: &str) -> Result<BTreeSet<String>> {
    Ok(required(bin, repo, branch, true).await?.1)
}

/// Whether `branch` requires any status check, by its protection or a ruleset.
async fn requires_checks(bin: &str, repo: &str, branch: &str) -> Result<bool> {
    Ok(required(bin, repo, branch, false).await?.0)
}

/// What CI says of `repo`'s `branch`, for a repository with a `[merge] gate`: nothing when the
/// branch requires no status check, for then the gate alone decides. The jobs are read of every
/// run since a workflow's last green one that failed, was cancelled or is still going: a run
/// ends `cancelled` with a failed job in it when another of its jobs was replaced. Jobs that
/// cannot be read leave a failed run failed, and are named in [`Ci::unread`].
pub async fn read(bin: &str, repo: &str, branch: &str, cache: &Cache) -> Result<Ci> {
    let runs = |args: &'static [&'static str], extra: Vec<String>| async move {
        let limit = LISTED.to_string();
        let mut all = vec!["run", "list", "-R", repo, "--limit", &limit];
        all.extend(args);
        all.extend(extra.iter().map(String::as_str));
        let out = crate::forge::github::text(bin, &all).await?;
        serde_json::from_str::<Value>(&out).context("gh run list: bad JSON")
    };
    let push = runs(
        &[
            "--event",
            "push",
            "--json",
            "workflowName,workflowDatabaseId,conclusion,status,attempt,headSha,databaseId,createdAt,startedAt",
        ],
        vec!["--branch".into(), branch.into()],
    )
    .await?;
    let listed_now = push.clone();
    cache.pushes.lock().unwrap().insert(repo.into(), listed_now);
    let runs_of = push.as_array().map(Vec::as_slice).unwrap_or_default();
    // Each workflow's newest run is green: no second call.
    let workflows: BTreeSet<&str> = runs_of.iter().map(name_of).collect();
    if workflows
        .iter()
        .all(|w| since_green(runs_of, w).0.is_empty())
    {
        return Ok(Ci::default());
    }
    // Asked only now: a green branch costs no further call.
    if !requires_checks(bin, repo, branch).await? {
        return Ok(Ci::default());
    }
    let pulls = runs(
        &["--event", "pull_request", "--json", "workflowName"],
        Vec::new(),
    )
    .await?;
    let checks_prs: BTreeSet<&str> = pulls
        .as_array()
        .into_iter()
        .flatten()
        .map(name_of)
        .collect();
    // The runs whose jobs are judged, asked side by side: a red branch has tens of them.
    let may_hold_failed =
        |r: &&Value| failed(r) || matches!(r["conclusion"].as_str(), Some("cancelled" | ""));
    let asks: Vec<_> = checks_prs
        .iter()
        .flat_map(|w| since_green(runs_of, w).0)
        .filter(may_hold_failed)
        .map(|r| async move { (id_of(r), cache.jobs(bin, repo, r).await) })
        .collect();
    let mut asked: BTreeMap<u64, Option<Value>> =
        stream::iter(asks).buffered(AT_ONCE).collect().await;
    // #2713: before anything is judged, the jobs GitHub lost are marked.
    let mut read: BTreeMap<u64, Value> = asked
        .iter()
        .filter_map(|(run, found)| Some((*run, found.clone()?)))
        .collect();
    lost::mark(bin, repo, cache, runs_of, &mut read).await;
    let lost = lost::found(runs_of, &checks_prs, &read);
    asked.extend(read.into_iter().map(|(run, found)| (run, Some(found))));
    let mut dropped = Vec::new();
    let mut jobs = BTreeMap::new();
    let mut unread = Vec::new();
    for &workflow in &checks_prs {
        let (newer, green) = since_green(runs_of, workflow);
        let of_it = runs_of.iter().filter(|r| name_of(r) == workflow).count();
        if green.is_none() && of_it > 0 && runs_of.len() >= LISTED {
            unread.push(format!(
                "{workflow}: no green run among the last {LISTED}; older runs are not read"
            ));
        }
        let mut decided = false;
        for r in newer {
            if !may_hold_failed(&r) {
                continue;
            }
            let run = id_of(r);
            let found = asked.remove(&run).flatten();
            if found.as_ref().and_then(listed).is_none() {
                unread.push(format!(
                    "{workflow}: the jobs of run {run} were not read whole; a failed job there may be missed"
                ));
            }
            if failed(r) && !decided {
                match found.as_ref().filter(|j| no_job_failed(j)) {
                    // A re-run would help a cancelled job, not a refused one: only it is told.
                    Some(j) => {
                        let cancelled = |a: &Vec<Value>| {
                            a.iter()
                                .any(|j| crate::merge::cancelled_unrun(j) && !lost::is(j))
                        };
                        if j["jobs"].as_array().is_some_and(cancelled) {
                            dropped.push(Dropped {
                                workflow: workflow.to_string(),
                                sha: r["headSha"].as_str().unwrap_or_default().to_string(),
                                run,
                            });
                        }
                    }
                    None => decided = true,
                }
            }
            if let Some(j) = found {
                jobs.insert(run, j);
            }
        }
    }
    let mut red = judge(&push, &pulls, &jobs);
    let mut lifted = Vec::new();
    // Asked only of a red branch.
    if !red.is_empty() {
        let look = Look {
            bin,
            repo,
            cache,
            push: &push,
            pulls: &pulls,
            jobs: &jobs,
        };
        (red, lifted) = lift(&look, branch, red).await;
        let checks = &checks_prs;
        mend::mark(
            (bin, repo, branch),
            runs_of,
            checks,
            &jobs,
            &mut red,
            &mut unread,
        )
        .await;
    }
    let mac_red = red.iter().any(|r| r.mac);
    cache.mac_red.store(mac_red, Ordering::Relaxed);
    Ok(Ci {
        red,
        lifted,
        dropped,
        unread,
        nights: Vec::new(),
        gone: Vec::new(),
        lost,
    })
}

/// What CI says of `repo`'s default branch, with its name; nothing for a repository whose
/// effective `[merge]` (`machine` is this machine's) has no gate, as `agent-fleet merge` judges.
pub async fn read_gated(
    bin: &str,
    repo: &str,
    machine: &crate::fleet_config::MergeConfig,
    cache: &Cache,
) -> Result<Option<(String, Ci)>> {
    let branch = crate::forge::default_branch(bin, repo).await?;
    let mut ci = read(bin, repo, &branch, cache).await?;
    // #2254: a red night holds nothing, so only this reads them, not a merge.
    match night::read(bin, repo, &branch, cache, &mut ci.unread).await {
        Ok(nights) => ci.nights = nights,
        Err(e) => ci.unread.push(format!("scheduled runs: {e:#}")),
    }
    // The config is read only when there is something to say.
    if ci == Ci::default()
        || crate::merge::config(bin, repo, &branch, machine)
            .await?
            .gate
            .is_none()
    {
        return Ok(None);
    }
    gone::look(bin, repo, &branch, &mut ci, cache).await;
    Ok(Some((branch, ci)))
}

/// Whether a PR body names itself the fix: a line `Fixes-main: <sha>` whose sha (7 hex digits
/// or more) starts one of the failed commits.
pub fn fix_named(body: &str, reds: &[Red]) -> bool {
    body.lines()
        .filter_map(|l| l.trim().strip_prefix("Fixes-main:"))
        .map(|v| v.trim().to_ascii_lowercase())
        .any(|v| {
            v.len() >= 7
                && reds
                    .iter()
                    .any(|r| r.failed.iter().any(|sha| sha.starts_with(&v)))
        })
}

/// GitHub lists at most this many files of a comparison, and reads a `paths` filter over as many.
const FILES: usize = 300;

/// What of `reds` holds the PR whose changes are `base...head` (#2254), and what to say: a line
/// for each red it goes past, and one with the reason for each that holds (#2713). The merge and the queue ask only here. A red is gone past only when
/// its workflow would not run on those files, before the merge or after it; all that is not known
/// holds.
pub async fn holding(
    bin: &str,
    repo: &str,
    base: &str,
    head: &str,
    reds: &[Red],
) -> (Vec<Red>, Vec<String>) {
    // Those whose workflow is gone for good first (#2628): no file of the change matters there.
    let mut left = Vec::new();
    let mut said = Vec::new();
    for red in reds {
        if matches!(red.state, mend::State::Mended { .. }) {
            said.push(format!(
                "goes past the red {} (run {}){}",
                red.workflow,
                red.run,
                red.state.says()
            ));
            continue;
        }
        match gone::removed_after(bin, repo, base, red).await {
            Ok(Some(by)) => said.push(format!(
                "goes past the red {} (run {}): {} removed its workflow file, after the failed {}, and no workflow of that name is on {base}",
                red.workflow,
                red.run,
                short(&by),
                short(&red.failed[0])
            )),
            Ok(None) => left.push(red.clone()),
            Err(e) => {
                said.push(format!(
                    "cannot tell whether the workflow of the red {} was removed, so it holds: {e:#}",
                    red.workflow
                ));
                left.push(red.clone());
            }
        }
    }
    if left.is_empty() {
        return (left, said);
    }
    match gone_past(bin, repo, base, head, &left).await {
        Ok(judged) => {
            let mut verdicts = judged.iter();
            left.retain(|_| matches!(verdicts.next(), Some((false, _))));
            said.extend(judged.into_iter().map(|(_, line)| line));
        }
        Err(e) => said.push(format!(
            "cannot tell what a red {base} concerns, so it holds: {e:#}"
        )),
    }
    (left, said)
}

/// The text of the workflow file `name` on `base`.
async fn workflow_file(bin: &str, repo: &str, base: &str, name: &str) -> Result<String> {
    let file = format!(
        "repos/{repo}/contents/.github/workflows/{}?ref={}",
        crate::merge::enc(name),
        crate::merge::enc(base)
    );
    let accept = "Accept: application/vnd.github.raw+json";
    crate::forge::github::text(bin, &["api", "-H", accept, &file]).await
}

/// `(workflow, why)` for each red the changes `base...head` cannot reach.
async fn gone_past(
    bin: &str,
    repo: &str,
    base: &str,
    head: &str,
    reds: &[Red],
) -> Result<Vec<(bool, String)>> {
    let base_ref = crate::merge::enc(base);
    let compare = format!("repos/{repo}/compare/{base_ref}...{head}");
    let jq = ".files[] | [.filename, .previous_filename] | @json";
    let out = crate::forge::github::text(bin, &["api", &compare, "--jq", jq]).await?;
    let mut files = Vec::new();
    for line in out.lines().filter(|l| !l.trim().is_empty()) {
        let (name, before): (String, Option<String>) =
            serde_json::from_str(line).context("gh api compare: bad JSON")?;
        files.push(name);
        files.extend(before);
    }
    let listed = out.lines().count();
    let held = |r: &Red, why: &str| {
        let line = format!("held by the red {} (run {}): {why}", r.workflow, r.run);
        (false, line)
    };
    if listed == 0 || listed >= FILES {
        let why = format!("{listed} changed files are listed, so not all of them are known");
        return Ok(reds.iter().map(|r| held(r, &why)).collect());
    }
    let folder = format!("repos/{repo}/contents/.github/workflows");
    let at = format!("{folder}?ref={base_ref}");
    let jq = ".[] | select(.type == \"file\") | .name";
    let out = crate::forge::github::text(bin, &["api", &at, "--jq", jq]).await?;
    let mut texts = BTreeMap::new();
    for name in out
        .lines()
        .filter(|n| n.ends_with(".yml") || n.ends_with(".yaml"))
    {
        texts.insert(name, workflow_file(bin, repo, base, name).await?);
    }
    Ok(reds
        .iter()
        .map(|r| {
            let mut named = texts
                .iter()
                .map(|(file, text)| (*file, filters::read(text)))
                .filter(|(_, w)| w.0 == Some(r.workflow.as_str()));
            // Two files of one name: which one failed is not known.
            let (Some((file, (_, patterns))), None) = (named.next(), named.next()) else {
                return held(r, &format!("not one workflow file on {base} has that name"));
            };
            if let Some(why) = reaches(repo, file, &texts, &files) {
                return held(r, &why);
            }
            let Some(patterns) = patterns else {
                let why = "its push and pull_request do not both have `paths` that can be read";
                return held(r, why);
            };
            if let Some(f) = files
                .iter()
                .find(|f| patterns.iter().any(|p| filters::names(p, f)))
            {
                return held(r, &format!("its paths on {base} match {f}"));
            }
            let line = format!(
                "goes past the red {} (run {}): its push and pull_request paths on {base} match none of the {listed} changed files",
                r.workflow, r.run
            );
            (true, line)
        })
        .collect())
}

/// Why `files` change what the workflow of `file` is made of, whatever its `paths` say: a PR runs
/// its own copy of it, of what it calls and of its local actions (#2713).
fn reaches(
    repo: &str,
    file: &str,
    texts: &BTreeMap<&str, String>,
    files: &[String],
) -> Option<String> {
    let mut todo = vec![file.to_string()];
    let mut seen = BTreeSet::new();
    let mut actions = false;
    while let Some(name) = todo.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let path = format!(".github/workflows/{name}");
        if files.contains(&path) {
            return Some(format!("it changes {path}"));
        }
        let Some(text) = texts.get(name.as_str()) else {
            return Some(format!("{path} is called and cannot be read"));
        };
        let Some(used) = filters::local_uses(text, repo) else {
            return Some(format!("{path} has a `uses` that is not plain text"));
        };
        for what in used {
            match what.strip_prefix(".github/workflows/") {
                Some(called) => todo.push(called.to_string()),
                None => actions = true,
            }
        }
    }
    let action = files.iter().find(|f| f.starts_with(".github/actions/"));
    action
        .filter(|_| actions)
        .map(|f| format!("it changes {f}, and the workflow uses a local action"))
}

/// The root and `repo`'s up leads: who hears of a red branch.
fn recipients<'a>(s: &'a crate::state::State, repo: &str) -> BTreeSet<&'a str> {
    let leads = s
        .roles
        .iter()
        .filter(|(id, r)| {
            matches!(r.level, Level::DomainLead | Level::ImplementationLead)
                && s.agents.contains_key(id.as_str())
                && s.leads_repo(id, repo) != Some(false)
        })
        .map(|(id, _)| id.as_str());
    s.coordinator().into_iter().chain(leads).collect()
}

/// The texts of the `CHECKS` tells of `reference` that `to` has, in its mail or spooled.
fn tells<'a>(
    s: &'a crate::state::State,
    spooled: &'a [MsgSent],
    to: &'a str,
    reference: &'a str,
) -> impl Iterator<Item = &'a str> {
    s.mail
        .values()
        .map(|m| &m.msg)
        .map(|m| (&m.to, &m.kind, &m.reference, &m.text))
        .chain(
            spooled
                .iter()
                .map(|m| (&m.to, &m.kind, &m.reference, &m.text)),
        )
        .filter(move |(t, k, r, _)| {
            *t == to
                && **k == crate::event::TellKind::Checks.wire()
                && r.eq_ignore_ascii_case(reference)
        })
        .map(|(_, _, _, text)| text.as_str())
}

/// Whether `to` has the `CHECKS` tell of `reference` with all of `marks`, in its mail or spooled.
fn told(
    s: &crate::state::State,
    spooled: &[MsgSent],
    to: &str,
    reference: &str,
    marks: &[&str],
) -> bool {
    tells(s, spooled, to, reference).any(|text| marks.iter().all(|m| text.contains(m)))
}

fn checks(to: &str, reference: &str, text: String) -> MsgSent {
    MsgSent {
        to: to.into(),
        kind: crate::event::TellKind::Checks.wire().into(),
        reference: reference.into(),
        text,
        closes: Vec::new(),
        group: None,
        answer_by: None,
    }
}

/// One tell for each lifted red to whom was told of it, naming the run that did it.
pub fn lifted_rings(
    s: &crate::state::State,
    repo: &str,
    branch: &str,
    lifted: &[Lifted],
    spooled: &[MsgSent],
) -> Vec<MsgSent> {
    let reference = format!("{repo}@{branch}");
    let mut out = Vec::new();
    for l in lifted {
        let workflow = format!(" {} failed at ", l.workflow);
        let first = format!("first failed at {}", short(&l.first));
        let text = format!("{branch} is no longer red: {}", l.says());
        for to in recipients(s, repo) {
            if told(s, spooled, to, &reference, &[&workflow, &first])
                && !told(s, spooled, to, &reference, &[&l.says()])
            {
                out.push(checks(to, &reference, text.clone()));
            }
        }
    }
    out
}

/// One tell to the coordinator for each dropped run: nothing checked that commit there.
pub fn dropped_rings(
    s: &crate::state::State,
    repo: &str,
    branch: &str,
    dropped: &[Dropped],
    spooled: &[MsgSent],
) -> Vec<MsgSent> {
    let reference = format!("{repo}@{branch}");
    let Some(to) = s.coordinator() else {
        return Vec::new();
    };
    dropped
        .iter()
        .filter_map(|d| {
            let mark = format!("run {} ", d.run);
            (!told(s, spooled, to, &reference, &[&mark])).then(|| {
                let text = format!(
                    "{branch}: {mark}of {} at {} never ran a cancelled job, so it checked nothing there; `gh run rerun {} --failed -R {repo}`",
                    d.workflow,
                    short(&d.sha),
                    d.run
                );
                checks(to, &reference, text)
            })
        })
        .collect()
}

const YOURS: &str = "It is yours";
const TAKEN: &str = "has taken it";
const NOBODY: &str = ". No one lead has it now";

/// The one up lead of domain `ci`, in any case, among `to`; none, or several: nobody.
fn owner<'a>(s: &crate::state::State, to: &BTreeSet<&'a str>) -> Option<&'a str> {
    let mut ci = to.iter().copied().filter(|id| {
        s.roles.get(*id).is_some_and(|r| {
            matches!(r.level, Level::DomainLead | Level::ImplementationLead)
                && r.domain
                    .as_deref()
                    .is_some_and(|d| d.eq_ignore_ascii_case("ci"))
        })
    });
    ci.next().filter(|_| ci.next().is_none())
}

/// The tells one tick owes for a red branch: one per workflow to the coordinator and each up
/// lead that may work for `repo`, and none while the same one (the same last green run) is in
/// its mail or in `spooled`.
pub fn rings(
    s: &crate::state::State,
    repo: &str,
    branch: &str,
    reds: &[Red],
    spooled: &[MsgSent],
) -> Vec<MsgSent> {
    let reference = format!("{repo}@{branch}");
    let to = recipients(s, repo);
    let owner = owner(s, &to);
    let mut out = Vec::new();
    for red in reds {
        let text = format!(
            "{branch} is red: {}; `agent-fleet merge` takes only a PR whose body has `Fixes-main: {}` (or one the red workflow's paths cannot reach)",
            red.says(),
            short(&red.failed[0])
        );
        let workflow = format!(" {} failed at ", red.workflow);
        let (first, since) = (red.first(), red.since());
        let marks = [workflow.as_str(), &first, &since];
        for &to in &to {
            // #2713: the owner hears that it is theirs, also after a plain tell or another
            // owner's; with none, who was told of one hears once that nobody has it.
            let (due, text) = match owner {
                Some(owner) if owner == to => {
                    let mine = [marks[0], marks[1], marks[2], YOURS];
                    let due = !told(s, spooled, to, &reference, &mine);
                    (due, format!("{text}. {YOURS}: your domain is ci, mend it"))
                }
                Some(owner) => (
                    !told(s, spooled, to, &reference, &marks),
                    format!("{text}. {owner} (domain ci) {TAKEN}: nothing for you to do"),
                ),
                None => {
                    let ever = |mark| {
                        let marks = [marks[0], marks[1], marks[2], mark];
                        told(s, spooled, to, &reference, &marks)
                    };
                    let had_owner = ever(TAKEN) || ever(YOURS);
                    let due = if had_owner {
                        !ever(NOBODY)
                    } else {
                        !told(s, spooled, to, &reference, &marks)
                    };
                    let nobody = if had_owner { NOBODY } else { "" };
                    (due, format!("{text}{nobody}"))
                }
            };
            if due {
                out.push(checks(to, &reference, text));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, Known};
    use serde_json::json;

    fn run(workflow: &str, conclusion: &str, sha: &str, id: u64) -> Value {
        json!({"workflowName": workflow, "conclusion": conclusion, "headSha": sha, "databaseId": id})
    }

    fn pulls() -> Value {
        json!([{"workflowName": "ci"}])
    }

    #[test]
    fn the_newest_finished_run_of_a_pr_workflow_decides() {
        let red = |push: Value| judge(&push, &pulls(), &BTreeMap::new());
        // Running and cancelled runs say nothing; a deploy that checks no PR does not count.
        let push = json!([
            run("ci", "", "eeeeeeeeee", 5),
            run("deploy", "failure", "eeeeeeeeee", 9),
            run("ci", "cancelled", "dddddddddd", 4),
            run("ci", "failure", "cccccccccc", 3),
            run("ci", "failure", "bbbbbbbbbb", 2),
            run("ci", "success", "aaaaaaaaaa", 1),
        ]);
        assert_eq!(
            red(push),
            [Red {
                workflow_id: 0,
                workflow: "ci".into(),
                green: Some("aaaaaaaaaa".into()),
                failed: vec!["cccccccccc".into(), "bbbbbbbbbb".into()],
                run: 3,
                first_run: 2,
                jobs: Vec::new(),
                unsure: None,
                mac: false,
                state: Default::default(),
                // The running one is the newest: it may clear this.
                waiting: Some(Waiting {
                    run: 5,
                    sha: "eeeeeeeeee".into(),
                    status: String::new(),
                    since: String::new(),
                }),
            }]
        );
        let cleared = json!([
            run("ci", "success", "dddddddddd", 4),
            run("ci", "failure", "cccccccccc", 3),
        ]);
        assert!(red(cleared).is_empty());
        assert!(red(json!([])).is_empty());
        assert_eq!(
            red(json!([run("ci", "timed_out", "cccccccccc", 3)]))[0].green,
            None
        );
    }

    fn reds() -> Vec<Red> {
        vec![Red {
            workflow_id: 0,
            workflow: "ci".into(),
            green: Some("aaaaaaaaaa".into()),
            failed: vec!["cccccccccc".into()],
            run: 3,
            first_run: 3,
            jobs: vec!["test".into()],
            waiting: None,
            unsure: None,
            mac: false,
            state: Default::default(),
        }]
    }

    #[test]
    fn a_newer_unfinished_run_is_named_as_the_one_awaited() {
        let mut going = run("ci", "", "dddddddddd", 4);
        going["status"] = "queued".into();
        going["createdAt"] = "2026-12-26T01:40:00Z".into();
        let push = json!([going, run("ci", "failure", "cccccccccc", 3)]);
        let said = judge(&push, &pulls(), &BTreeMap::new())[0].awaits();
        assert!(
            said.contains("run 4 of dddddddd is queued since 2026-12-26T01:40:00Z"),
            "{said}"
        );
        assert_eq!(reds()[0].awaits(), "");
    }

    /// Today's workflows: only these two may be gone past, so none becomes passable unseen.
    #[test]
    fn only_the_apps_workflows_have_paths_for_a_push_and_a_pull_request() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/.github/workflows");
        let mut passable: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|f| {
                let text = std::fs::read_to_string(f.unwrap().path()).unwrap();
                let (name, patterns) = filters::read(&text);
                patterns.map(|_| name.expect("a name").to_string())
            })
            .collect();
        passable.sort_unstable();
        assert_eq!(passable, ["Desktop app", "Phone app"]);
    }

    const PHONE: &str = include_str!("../.github/workflows/mobile.yml");

    #[test]
    fn a_filter_that_is_not_known_gives_none() {
        let on = |push: &str, pr: &str| {
            format!("name: w\non:\n  push:\n{push}  pull_request:\n{pr}jobs:\n")
        };
        let a = "    paths:\n    - 'a/**'\n";
        let (name, patterns) = filters::read(PHONE);
        assert_eq!(name, Some("Phone app"));
        assert!(patterns.unwrap().contains(&"mobile/**"));
        // A push filter of its own is part of what is asked.
        let both = on(a, "    paths:\n    - b.rs # why\n");
        assert_eq!(filters::read(&both).1, Some(vec!["a/**", "b.rs"]));
        for text in [
            on("    branches: [main]\n", a),
            on(a, "    branches: [main]\n"),
            on(a, "    paths-ignore:\n    - a\n"),
            on(a, "    paths: [a]\n"),
            on(a, "    paths: *other\n"),
            on(a, "    paths:\n"),
            on(a, "    paths:\n    - '!a'\n"),
            on(a, "    paths:\n    - 'src/*.rs'\n"),
            "name: w\non: [push, pull_request]\n".into(),
        ] {
            assert_eq!(filters::read(&text).1, None, "{text}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_red_is_gone_past_only_when_its_workflow_would_not_run_on_the_change() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("mobile.yml"), PHONE).unwrap();
        std::fs::write(
            d.join("rust.yml"),
            include_str!("../.github/workflows/rust.yml"),
        )
        .unwrap();
        let gh = d.join("gh");
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\nd='{}'\ncase \"$*\" in\n*compare*) cat \"$d/files\" ;;\n\
                 *workflows?ref=*) printf 'mobile.yml\\nrust.yml\\n' ;;\n\
                 *mobile.yml*) cat \"$d/mobile.yml\" ;;\n*rust.yml*) cat \"$d/rust.yml\" ;;\n\
                 *) exit 1 ;;\nesac\n",
                d.display()
            ),
        );
        let red = |workflow: &str| Red {
            workflow_id: 0,
            workflow: workflow.into(),
            ..reds().remove(0)
        };
        let ask = async |files: &[(&str, Option<&str>)], workflow: &str| {
            let lines: String = files
                .iter()
                .map(|f| json!([f.0, f.1]).to_string() + "\n")
                .collect();
            std::fs::write(d.join("files"), lines).unwrap();
            holding(gh.to_str().unwrap(), "o/r", "main", "abc", &[red(workflow)]).await
        };
        let (holds, said) = ask(&[("src/merge.rs", None)], "Phone app").await;
        assert!(holds.is_empty(), "{holds:?}");
        assert!(
            said[0].contains("goes past the red Phone app (run 3)"),
            "{said:?}"
        );
        // #2574: a `.github` file the red workflow is not made of goes by its `paths`.
        for file in [".github/workflows/rust.yml", ".github/actions/a/action.yml"] {
            let (holds, said) = ask(&[(file, None)], "Phone app").await;
            assert!(holds.is_empty(), "{said:?}");
        }
        for (files, why) in [
            (
                &[("src/hub/phones.rs", None)][..],
                "match src/hub/phones.rs",
            ),
            (
                &[("src/merge.rs", None), ("mobile/a.ts", None)],
                "match mobile/a.ts",
            ),
            (&[("docs/a.ts", Some("mobile/a.ts"))], "match mobile/a.ts"),
            (
                &[(".github/workflows/mobile.yml", None)],
                "it changes .github/workflows/mobile.yml",
            ),
            (&[], "not all of them are known"),
            (&[("x", None); 300], "not all of them are known"),
        ] {
            let (holds, said) = ask(files, "Phone app").await;
            assert_eq!(holds.len(), 1, "{files:?}");
            assert!(said[0].contains(why), "{said:?}");
        }
        for workflow in ["Rust", "a workflow no file names"] {
            assert_eq!(ask(&[("x", None)], workflow).await.0.len(), 1, "{workflow}");
        }
        let (holds, said) = holding("/nonexistent/gh", "o/r", "main", "abc", &reds()).await;
        assert_eq!(holds, reds());
        assert!(said[0].contains("so it holds"), "{said:?}");
    }

    #[test]
    fn a_red_holds_what_changes_the_workflows_it_calls_and_its_local_actions() {
        let texts = |a: &str, b: &str| {
            BTreeMap::from([
                ("a.yml", format!("jobs:\n  one:\n    {a}\n")),
                ("b.yml", format!("jobs:\n  two:\n    steps:\n    - {b}\n")),
            ])
        };
        let why = |t: &BTreeMap<&str, String>, file: &str| {
            reaches("o/r", "a.yml", t, &[file.to_string()]).unwrap_or_default()
        };
        let call = "uses: ./.github/workflows/b.yml";
        let action = ".github/actions/x/action.yml";
        // Through a call, by the path or by the repository's own name.
        for call in [call, "uses: O/R/.github/workflows/b.yml@main"] {
            let t = texts(call, "uses: ./.github/actions/x");
            assert!(why(&t, ".github/workflows/b.yml").starts_with("it changes"));
            assert!(why(&t, action).ends_with("uses a local action"));
            assert_eq!(why(&t, ".github/workflows/c.yml"), "");
            assert_eq!(why(&t, "src/x.rs"), "");
        }
        let t = texts(call, "uses: actions/checkout@v4 # uses: ./x");
        assert_eq!(why(&t, action), "");
        for odd in [
            "\"uses\": ./x",
            "- {uses: ./x}",
            "uses : ./x",
            "uses: >",
            "uses:",
            "uses: *a",
        ] {
            let t = texts(call, odd);
            assert!(why(&t, "src/x.rs").ends_with("not plain text"), "{odd}");
        }
        let t = texts("uses: ./.github/workflows/gone.yml", "run: x");
        assert!(why(&t, "src/x.rs").ends_with("cannot be read"));
    }

    #[test]
    fn a_red_has_one_owner_the_up_lead_of_domain_ci() {
        let mut s = crate::state::State::default();
        let mut apply = |id: &str, body: Known| {
            let by = Actor {
                kind: ActorKind::Agent,
                id: id.into(),
            };
            s.apply(&Envelope::new(by, "p", body).into_event());
            s.clone()
        };
        let (root, ci, other, second) = (
            "agent:h/s/root",
            "agent:h/s/ci",
            "agent:h/s/other",
            "agent:h/s/ci2",
        );
        let mut up = |id: &str, level: &str, domain: &str| {
            let up = json!({"agent": id, "host": "host:h", "state": "idle"});
            apply(id, Known::AgentUp(serde_json::from_value(up).unwrap()));
            let role = json!({"agent": id, "level": level, "domain": domain});
            apply(id, Known::AgentRole(serde_json::from_value(role).unwrap()))
        };
        up(root, "root-coordinator", "");
        let without = up(other, "domain-lead", "docs");
        let with = up(ci, "domain-lead", "CI");
        let two = up(second, "domain-lead", "ci");
        let reds = reds();
        let tell =
            |s: &crate::state::State, spooled: &[MsgSent]| rings(s, "o/r", "main", &reds, spooled);
        let text = |out: &[MsgSent], to: &str| {
            let found = out.iter().find(|m| m.to == to);
            found.map(|m| m.text.clone()).unwrap_or_default()
        };
        let mut sent = tell(&with, &[]);
        assert!(text(&sent, ci).ends_with("mend it"), "{sent:?}");
        for to in [root, other] {
            assert!(text(&sent, to).contains("agent:h/s/ci (domain ci) has taken it"));
        }
        assert!(tell(&with, &sent).is_empty());
        // The owner gone, or two of them: who heard of one is told once that nobody has it.
        for now in [&without, &two] {
            let next = tell(now, &sent);
            assert!(
                text(&next, root).ends_with("No one lead has it now"),
                "{next:?}"
            );
            let mut all = sent.clone();
            all.extend(next);
            assert!(tell(now, &all).is_empty());
        }
        // An owner that comes later is told it is theirs, after the plain tell.
        sent = tell(&without, &[]);
        assert!(!text(&sent, root).contains("taken"));
        let next = tell(&with, &sent);
        assert_eq!(next.len(), 1, "{next:?}");
        assert!(text(&next, ci).contains("It is yours"));
    }

    #[test]
    fn a_fix_names_a_failed_commit_on_its_own_line() {
        assert!(fix_named("why\n\nFixes-main: ccccccc\n", &reds()));
        assert!(fix_named("Fixes-main: CCCCCCCCCC", &reds()));
        for body in [
            "",
            "Fixes-main: cccc",
            "Fixes-main: aaaaaaaaaa",
            "see Fixes-main: ccccccc",
            "Fixes-main:",
        ] {
            assert!(!fix_named(body, &reds()), "{body}");
        }
    }

    #[test]
    fn a_red_episode_is_told_once_to_the_coordinator_and_the_leads() {
        let mut s = crate::state::State::default();
        for (name, level) in [
            ("root", "root-coordinator"),
            ("lead", "domain-lead"),
            ("imp", "implementer"),
        ] {
            let id = format!("agent:h/s/{name}");
            let up = json!({"agent": id, "host": "host:h", "state": "idle"});
            let role = json!({"agent": id, "level": level});
            for body in [
                Known::AgentUp(serde_json::from_value(up).unwrap()),
                Known::AgentRole(serde_json::from_value(role).unwrap()),
            ] {
                let by = Actor {
                    kind: ActorKind::Agent,
                    id: id.clone(),
                };
                s.apply(&Envelope::new(by, "p", body).into_event());
            }
        }
        let got = rings(&s, "o/r", "main", &reds(), &[]);
        let to: Vec<&str> = got.iter().map(|m| m.to.as_str()).collect();
        assert_eq!(to, ["agent:h/s/lead", "agent:h/s/root"]);
        assert_eq!(got[0].reference, "o/r@main");
        assert!(
            got[0].text.contains("green last at aaaaaaaa"),
            "{}",
            got[0].text
        );
        assert!(
            got[0].text.contains("Fixes-main: cccccccc"),
            "{}",
            got[0].text
        );
        let mut again = reds();
        again[0].failed.insert(0, "dddddddddd".into());
        assert!(
            rings(&s, "o/r", "main", &again, &got).is_empty(),
            "the same episode"
        );
        again[0].green = Some("eeeeeeeeee".into());
        assert_eq!(rings(&s, "o/r", "main", &again, &got).len(), 2, "a new one");
        // A job can clear a failure with no green run between: the next one is told again.
        let mut next = reds();
        next[0].failed = vec!["ffffffffff".into()];
        assert_eq!(
            rings(&s, "o/r", "main", &next, &got).len(),
            2,
            "after a job passed"
        );
    }

    #[tokio::test]
    async fn only_a_gated_repository_has_a_red_branch_to_tell() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("fleet.toml");
        let gh = dir.path().join("gh");
        crate::write_script(
            &gh,
            &format!(
                r#"#!/bin/sh
case "$*" in
  "api repos/o/r --jq .default_branch") echo main ;;
  *"--event schedule"*) echo '[]' ;;
  *"--event push"*) echo '[{{"workflowName":"ci","conclusion":"failure","headSha":"cccccccccc","databaseId":3}}]' ;;
  *"--event pull_request"*) echo '[{{"workflowName":"ci"}}]' ;;
  *contents*) cat {} 2>/dev/null || {{ echo "gh: Not Found (HTTP 404)" >&2; exit 1; }} ;;
  "api repos/o/r/branches/main") echo '{{"protection":{{"required_status_checks":{{"contexts":["build"]}}}}}}' ;;
  *) exit 3 ;;
esac
"#,
                file.display()
            ),
        );
        let gh = gh.to_str().unwrap();
        let gated = crate::fleet_config::MergeConfig {
            gate: Some("gate.sh".into()),
            ..Default::default()
        };
        let open = crate::fleet_config::MergeConfig::default();
        assert_eq!(
            read_gated(gh, "o/r", &open, &Cache::default())
                .await
                .unwrap(),
            None
        );
        let (branch, ci) = read_gated(gh, "o/r", &gated, &Cache::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!((branch.as_str(), ci.red.len()), ("main", 1));
        // The repository's own file wins wholesale over the machine's.
        std::fs::write(&file, "[merge]\n").unwrap();
        assert_eq!(
            read_gated(gh, "o/r", &gated, &Cache::default())
                .await
                .unwrap(),
            None
        );
        std::fs::write(&file, "[merge]\ngate = \"gate.sh\"\n").unwrap();
        assert!(
            read_gated(gh, "o/r", &open, &Cache::default())
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_branch_that_requires_no_check_is_not_judged_by_its_runs() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        let none = r#"{"protection":{"required_status_checks":{"enforcement_level":"off","contexts":[]}}}"#;
        let ruled = r#"[{"type":"required_status_checks"}]"#;
        let free = "echo 'gh: Upgrade to GitHub Pro or make this repository public (HTTP 403)' >&2; exit 1";
        let script = |rules: &str| {
            format!(
                r#"#!/bin/sh
case "$*" in
  *"--event schedule"*) echo '[]' ;;
  *"--event push"*) echo '[{{"workflowName":"ci","conclusion":"failure","headSha":"cccccccccc","databaseId":3}}]' ;;
  *"--event pull_request"*) echo '[{{"workflowName":"ci"}}]' ;;
  "api repos/o/r/branches/main") echo '{none}' ;;
  "api repos/o/r/rules/branches/main") {rules} ;;
  *runs/3/jobs*) exit 1 ;;
  *) exit 3 ;;
esac
"#
            )
        };
        let bin = gh.to_str().unwrap();
        for rules in ["echo '[]'", free] {
            crate::write_script(&gh, &script(rules));
            assert_eq!(
                read(bin, "o/r", "main", &Cache::default()).await.unwrap(),
                Ci::default(),
                "{rules}"
            );
        }
        // A ruleset requires checks as protection does, and one that cannot be read is no proof.
        crate::write_script(&gh, &script(&format!("echo '{ruled}'")));
        assert_eq!(
            read(bin, "o/r", "main", &Cache::default())
                .await
                .unwrap()
                .red
                .len(),
            1
        );
        crate::write_script(&gh, &script("exit 1"));
        assert!(read(bin, "o/r", "main", &Cache::default()).await.is_err());
    }

    /// A run's jobs as `name`, `conclusion` pairs; each ran a step.
    fn ran(of: &[(&str, &str)]) -> Value {
        let of: Vec<Value> = of
            .iter()
            .map(|(name, c)| {
                let steps = json!([{"name": "Run tests", "conclusion": c}]);
                json!({"name": name, "conclusion": c, "runner_name": "r", "steps": steps})
            })
            .collect();
        jobs(&of)
    }

    /// The verdict on runs listed newest first as `conclusion`, `sha`, jobs.
    fn judged(runs: &[(&str, &str, Option<Value>)]) -> Vec<Red> {
        let mut push = Vec::new();
        let mut jobs = BTreeMap::new();
        for (i, (conclusion, sha, of)) in runs.iter().enumerate() {
            let id = (runs.len() - i) as u64;
            push.push(run("ci", conclusion, sha, id));
            jobs.extend(of.clone().map(|j| (id, j)));
        }
        judge(&json!(push), &pulls(), &jobs)
    }

    #[test]
    fn a_failed_job_stands_until_that_job_passed_on_a_newer_commit() {
        let test_red = || ran(&[("test", "failure"), ("mac", "success")]);
        let both_red = || ran(&[("test", "failure"), ("mac", "failure")]);
        let waits = |runs: &[(&str, &str, Option<Value>)]| {
            let red = judged(runs);
            red.first().map(|r| (r.failed[0].clone(), r.jobs.join(",")))
        };
        let at = |sha: &str, jobs: &str| Some((sha.to_string(), jobs.to_string()));

        // Passed at B while B's Mac job is still going.
        let going = ran(&[("test", "success"), ("mac", "")]);
        let got = waits(&[("", "b", Some(going)), ("failure", "a", Some(test_red()))]);
        assert_eq!(got, None);
        // B fails a job of its own, running or finished.
        for conclusion in ["", "failure", "cancelled"] {
            let b = ran(&[("test", "success"), ("mac", "failure")]);
            let got = waits(&[
                (conclusion, "b", Some(b)),
                ("failure", "a", Some(test_red())),
            ]);
            assert_eq!(got, at("b", "mac"), "{conclusion}");
        }
        // Cancelled, skipped, running and absent prove nothing.
        for other in ["cancelled", "skipped", "", "neutral"] {
            let b = ran(&[("test", other)]);
            let got = waits(&[("", "b", Some(b)), ("failure", "a", Some(test_red()))]);
            assert_eq!(got, at("a", "test"), "{other}");
        }
        let got = waits(&[("", "b", None), ("failure", "a", Some(test_red()))]);
        assert_eq!(got, at("a", "test"));
        // A pass older than the failure does not count.
        let fine = ran(&[("test", "success")]);
        let got = waits(&[
            ("failure", "b", Some(test_red())),
            ("cancelled", "a", Some(fine)),
        ]);
        assert_eq!(got, at("b", "test"));
        // Every failed job must have passed: one is not enough, two runs may share the work.
        let b = ran(&[("test", "success"), ("mac", "")]);
        let got = waits(&[
            ("", "b", Some(b.clone())),
            ("failure", "a", Some(both_red())),
        ]);
        assert_eq!(got, at("a", "mac"));
        let c = ran(&[("test", ""), ("mac", "success")]);
        let got = waits(&[
            ("", "c", Some(c)),
            ("", "b", Some(b)),
            ("failure", "a", Some(both_red())),
        ]);
        assert_eq!(got, None);
        // An older failed Mac job is still owed after a newer run failed elsewhere.
        let older = ran(&[("test", "success"), ("mac", "failure")]);
        let newer = ran(&[("test", "failure"), ("mac", "cancelled")]);
        let fixed = ran(&[("test", "success")]);
        let red = judged(&[
            ("", "c", Some(fixed)),
            ("failure", "b", Some(newer)),
            ("failure", "a", Some(older)),
        ]);
        assert_eq!(red[0].failed, ["a"]);
        assert_eq!(red[0].run, 1);
        assert_eq!(red[0].jobs, ["mac"]);
        assert!(red[0].says().contains("waiting for job `mac` to pass"));
    }

    #[test]
    fn a_failure_that_cannot_be_read_waits_for_a_green_run() {
        let passed = || ran(&[("test", "success"), ("mac", "success")]);
        let cut = json!({"total_count": 2, "jobs": [{"name": "test", "conclusion": "failure"}]});
        // Cancelled after a step ran: the run failed, no job of it says why.
        let odd = jobs(&[job("cancelled", &["success"])]);
        for (why, of) in [
            ("unread", None),
            ("cut short", Some(cut)),
            ("none failed", Some(odd)),
        ] {
            let red = judged(&[("", "b", Some(passed())), ("failure", "a", of)]);
            assert_eq!(red[0].failed, ["a"], "{why}");
            assert!(red[0].jobs.is_empty(), "{why}");
            assert!(red[0].says().contains("waiting for a green run"), "{why}");
        }
        let green = judged(&[("success", "b", None), ("failure", "a", None)]);
        assert!(green.is_empty());
    }

    fn job(conclusion: &str, steps: &[&str]) -> Value {
        let steps: Vec<Value> = steps
            .iter()
            .map(|c| json!({"name": "Run tests", "conclusion": c}))
            .collect();
        json!({"conclusion": conclusion, "steps": steps})
    }

    fn jobs(jobs: &[Value]) -> Value {
        json!({"total_count": jobs.len(), "jobs": jobs})
    }

    #[test]
    fn a_failed_run_says_nothing_only_when_no_job_of_it_ran_and_failed() {
        let (green, dropped) = (job("success", &["success"]), job("cancelled", &[]));
        assert!(no_job_failed(&jobs(&[green.clone(), dropped.clone()])));
        for (why, other) in [
            ("failed beside it", job("failure", &["failure"])),
            ("timed out", job("timed_out", &[])),
            ("cancelled after a step", job("cancelled", &["success"])),
        ] {
            assert!(!no_job_failed(&jobs(&[dropped.clone(), other])), "{why}");
        }
        // Nothing to explain the failure by, a list cut short, no list at all.
        assert!(!no_job_failed(&jobs(&[green])));
        assert!(!no_job_failed(&jobs(&[])));
        assert!(!no_job_failed(
            &json!({"total_count": 2, "jobs": [dropped]})
        ));
        assert!(!no_job_failed(&json!({})));
    }

    /// `gh` for a branch that requires checks: `push` runs, and each run's jobs from the file
    /// of its id beside it; a run with no file cannot be read. Every jobs call is logged.
    struct Gh {
        dir: tempfile::TempDir,
    }

    impl Gh {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let at = dir.path().display();
            let script = format!(
                r#"#!/bin/sh
case "$*" in
  *"--event schedule"*) echo '[]' ;;
  *"--event workflow_dispatch"*"--branch main"*) echo hand >> {at}/asked_hand; cat {at}/hand 2>/dev/null || echo '[]' ;;
  *compare/*) a=${{2#*compare/}}; [ ! -d {at}/$a ] || exit 1; cat {at}/$a 2>/dev/null || echo ahead ;;
  *"--event push"*) cat {at}/push ;;
  *"--event pull_request"*) echo '[{{"workflowName":"ci"}}]' ;;
  "api repos/o/r/branches/main") echo '{{"protection":{{"required_status_checks":{{"contexts":["build"]}}}}}}' ;;
  *actions/runs/*) id=${{2#*actions/runs/}}; id=${{id%%/*}}; echo $id >> {at}/asked; cat {at}/$id ;;
  *) exit 3 ;;
esac
"#
            );
            crate::write_script(&dir.path().join("gh"), &script);
            Gh { dir }
        }

        /// Newest first: `conclusion`, run id, attempt.
        fn push(&self, runs: &[(&str, u64, u64)]) {
            let runs: Vec<Value> = runs
                .iter()
                .map(|(c, id, attempt)| {
                    let status = if c.is_empty() {
                        "in_progress"
                    } else {
                        "completed"
                    };
                    let mut r = run("ci", c, &format!("sha{id}"), *id);
                    r["status"] = status.into();
                    r["attempt"] = (*attempt).into();
                    // A later attempt of a run starts after everything listed here.
                    r["startedAt"] = format!("t{:03}", id + (attempt - 1) * 100).into();
                    r
                })
                .collect();
            std::fs::write(self.dir.path().join("push"), json!(runs).to_string()).unwrap();
        }

        /// Runs by hand of `ci`, newest first: `conclusion` (empty: still going), id, commit.
        fn hand(&self, runs: &[(&str, u64, &str)]) {
            let runs: Vec<Value> = runs
                .iter()
                .map(|(c, id, sha)| {
                    let mut r = run("ci", c, sha, *id);
                    r["status"] = if c.is_empty() {
                        "in_progress"
                    } else {
                        "completed"
                    }
                    .into();
                    r["attempt"] = 1.into();
                    r["startedAt"] = format!("t{id:03}").into();
                    r
                })
                .collect();
            std::fs::write(self.dir.path().join("hand"), json!(runs).to_string()).unwrap();
        }

        fn jobs_of(&self, id: u64, of: &Value) {
            std::fs::write(self.dir.path().join(id.to_string()), of.to_string()).unwrap();
        }

        async fn read(&self, cache: &Cache) -> Ci {
            let gh = self.dir.path().join("gh");
            read(gh.to_str().unwrap(), "o/r", "main", cache)
                .await
                .unwrap()
        }

        /// The runs whose jobs were asked for since the last call of this.
        fn asked(&self) -> Vec<String> {
            let file = self.dir.path().join("asked");
            let got = std::fs::read_to_string(&file).unwrap_or_default();
            let _ = std::fs::remove_file(file);
            // Asked side by side, so in no order: newest first.
            let mut got: Vec<String> = got.lines().map(String::from).collect();
            got.sort_by(|a, b| b.cmp(a));
            got
        }
    }

    #[tokio::test]
    async fn a_failed_job_in_a_cancelled_or_running_run_is_red() {
        let gh = Gh::new();
        let web_red = ran(&[("web", "failure"), ("mac", "cancelled")]);
        for conclusion in ["cancelled", ""] {
            gh.push(&[(conclusion, 2, 1), ("success", 1, 1)]);
            gh.jobs_of(2, &web_red);
            let ci = gh.read(&Cache::default()).await;
            assert_eq!(ci.red[0].failed, ["sha2"], "{conclusion:?}");
            assert_eq!(ci.red[0].jobs, ["web"]);
            assert!(ci.unread.is_empty());
        }
        // The same job green in a newer run clears it, cancelled or not.
        gh.push(&[("cancelled", 3, 1), ("cancelled", 2, 1), ("success", 1, 1)]);
        gh.jobs_of(3, &ran(&[("web", "success"), ("mac", "cancelled")]));
        gh.jobs_of(2, &web_red);
        assert!(gh.read(&Cache::default()).await.red.is_empty());
    }

    #[tokio::test]
    async fn a_replaced_job_alone_or_one_that_got_no_machine_makes_nothing_red() {
        let gh = Gh::new();
        gh.push(&[("cancelled", 3, 1), ("cancelled", 2, 1), ("success", 1, 1)]);
        // The Mac job replaced while it waited, and one GitHub refused a machine.
        let replaced = json!({"name": "mac", "conclusion": "cancelled", "steps": []});
        let refused =
            json!({"name": "web", "conclusion": "failure", "runner_name": "", "steps": []});
        gh.jobs_of(3, &jobs(&[replaced]));
        gh.jobs_of(2, &jobs(&[refused]));
        assert_eq!(gh.read(&Cache::default()).await, Ci::default());
    }

    #[tokio::test]
    async fn the_jobs_of_a_finished_run_are_asked_once_and_a_rerun_is_read_anew() {
        let gh = Gh::new();
        let file = gh.dir.path().join("ci-jobs.json");
        gh.push(&[("", 3, 1), ("cancelled", 2, 1), ("success", 1, 1)]);
        gh.jobs_of(3, &ran(&[("web", "")]));
        gh.jobs_of(2, &ran(&[("web", "failure")]));
        let tick = async || {
            let cache = Cache::load(&file);
            let ci = gh.read(&cache).await;
            cache.save(&file).unwrap();
            ci
        };
        assert_eq!(tick().await.red.len(), 1);
        assert_eq!(gh.asked(), ["3", "2"]);
        // The finished run is kept, the running one is not.
        assert_eq!(tick().await.red.len(), 1);
        assert_eq!(gh.asked(), ["3"]);
        // A re-run has the same id and other jobs.
        gh.push(&[("cancelled", 2, 2), ("success", 1, 1)]);
        gh.jobs_of(2, &ran(&[("web", "success")]));
        assert!(tick().await.red.is_empty());
        assert_eq!(gh.asked(), ["2"]);
        // What was not asked for again is dropped from the file.
        gh.push(&[("success", 4, 1)]);
        tick().await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{}");
    }

    /// One cache for two looks, as the merges of a lot share it: a run that ended is not asked
    /// about again, and one that has turned red since is read.
    #[tokio::test]
    async fn a_second_look_asks_no_jobs_of_an_ended_run() {
        let gh = Gh::new();
        gh.push(&[("cancelled", 2, 1), ("success", 1, 1)]);
        gh.jobs_of(2, &ran(&[("web", "success")]));
        let cache = Cache::default();
        assert!(gh.read(&cache).await.red.is_empty());
        assert_eq!(gh.asked(), ["2"]);
        assert!(gh.read(&cache).await.red.is_empty());
        assert!(gh.asked().is_empty());
        gh.push(&[("failure", 3, 1), ("cancelled", 2, 1), ("success", 1, 1)]);
        gh.jobs_of(3, &ran(&[("web", "failure")]));
        assert_eq!(gh.read(&cache).await.red.len(), 1);
        assert_eq!(gh.asked(), ["3"]);
    }

    #[tokio::test]
    async fn what_was_not_read_is_said() {
        let gh = Gh::new();
        gh.push(&[("cancelled", 2, 1), ("success", 1, 1)]);
        let ci = gh.read(&Cache::default()).await;
        assert!(ci.red.is_empty());
        assert!(ci.unread[0].contains("jobs of run 2"), "{:?}", ci.unread);
        // A list with no green run in it may have left an older failure out.
        let many: Vec<(&str, u64, u64)> =
            (1..=LISTED as u64).map(|id| ("skipped", id, 1)).collect();
        gh.push(&many);
        let ci = gh.read(&Cache::default()).await;
        assert_eq!(ci.unread.len(), 1, "{:?}", ci.unread);
        assert!(ci.unread[0].contains("older runs are not read"));
    }

    #[tokio::test]
    async fn a_dropped_run_is_passed_over_for_the_next_older_one_and_told_once() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        let push = json!([
            run("ci", "failure", "dddddddddd", 4),
            run("ci", "failure", "cccccccccc", 3),
            run("ci", "success", "aaaaaaaaaa", 1),
        ]);
        let dropped = jobs(&[job("cancelled", &[])]);
        let real = jobs(&[job("failure", &["failure"])]);
        let script = |older: &str| {
            format!(
                r#"#!/bin/sh
case "$*" in
  *"--event schedule"*) echo '[]' ;;
  *"--event push"*) echo '{push}' ;;
  *"--event pull_request"*) echo '[{{"workflowName":"ci"}}]' ;;
  *runs/4/jobs*) echo '{dropped}' ;;
  *runs/3/jobs*) {older} ;;
  "api repos/o/r/branches/main") echo '{{"protection":{{"required_status_checks":{{"contexts":["build"]}}}}}}' ;;
  *) exit 3 ;;
esac
"#
            )
        };
        let bin = gh.to_str().unwrap();
        crate::write_script(&gh, &script(&format!("echo '{dropped}'")));
        let ci = read(bin, "o/r", "main", &Cache::default()).await.unwrap();
        assert!(ci.red.is_empty(), "{ci:?}");
        assert_eq!(ci.dropped.len(), 2);

        // Jobs that cannot be read leave the run failed.
        for older in [format!("echo '{real}'"), "exit 1".into()] {
            crate::write_script(&gh, &script(&older));
            let ci = read(bin, "o/r", "main", &Cache::default()).await.unwrap();
            assert_eq!(ci.red[0].failed, ["cccccccccc"], "{older}");
            assert_eq!(ci.red[0].run, 3);
            assert_eq!(ci.dropped.len(), 1);
        }

        // Refused jobs (billing off) say nothing either, and no re-run is asked for.
        let refused = json!({"conclusion": "failure", "runner_name": "", "steps": []});
        let refused = jobs(&[refused]);
        crate::write_script(
            &gh,
            &script(&format!("echo '{refused}'"))
                .replace(&dropped.to_string(), &refused.to_string()),
        );
        let ci = read(bin, "o/r", "main", &Cache::default()).await.unwrap();
        assert_eq!(ci, Ci::default());
        crate::write_script(&gh, &script("exit 1"));

        let mut s = crate::state::State::default();
        let id = "agent:h/s/root".to_string();
        let up = json!({"agent": id, "host": "host:h", "state": "idle"});
        let role = json!({"agent": id, "level": "root-coordinator"});
        for body in [
            Known::AgentUp(serde_json::from_value(up).unwrap()),
            Known::AgentRole(serde_json::from_value(role).unwrap()),
        ] {
            let by = Actor {
                kind: ActorKind::Agent,
                id: id.clone(),
            };
            s.apply(&Envelope::new(by, "p", body).into_event());
        }
        let ci = read(bin, "o/r", "main", &Cache::default()).await.unwrap();
        let got = dropped_rings(&s, "o/r", "main", &ci.dropped, &[]);
        assert!(got[0].text.contains("gh run rerun 4 --failed -R o/r"));
        assert!(dropped_rings(&s, "o/r", "main", &ci.dropped, &got).is_empty());
    }

    /// A branch red by `build` of run 5, with these runs by hand, each with the jobs `of`.
    fn red_with(hand: &[(&str, u64, &str)], of: &[(&str, &str)]) -> Gh {
        let gh = Gh::new();
        gh.push(&[("failure", 5, 1), ("success", 4, 1)]);
        gh.jobs_of(5, &ran(&[("build", "failure"), ("web", "success")]));
        for (_, id, _) in hand {
            gh.jobs_of(*id, &ran(of));
        }
        gh.hand(hand);
        gh
    }

    const BOTH: &[(&str, &str)] = &[("build", "success"), ("web", "success")];

    #[tokio::test]
    async fn a_run_by_hand_lifts_the_red_once_its_red_jobs_passed_and_is_named() {
        // Green and ended, on the red commit and on a newer one; still going with a job to come.
        let going: &[(&str, &str)] = &[("build", "success"), ("web", "")];
        for (conclusion, sha, of) in [
            ("success", "sha5", BOTH),
            ("success", "newer", BOTH),
            ("", "newer", going),
        ] {
            let gh = red_with(&[(conclusion, 9, sha)], of);
            let ci = gh.read(&Cache::default()).await;
            assert!(ci.red.is_empty(), "{:?}", ci.red);
            assert_eq!(
                ci.lifted[0].says(),
                "the red ci (first failed at sha5) is lifted by run 9, started by hand"
            );
        }
    }

    /// A run by hand: its conclusion, id and jobs.
    type Case<'a> = (&'a str, u64, &'a [(&'a str, &'a str)]);

    #[tokio::test]
    async fn a_run_by_hand_that_proves_less_lifts_nothing() {
        let of = |a, b| [("build", a), ("web", b)];
        let cases: [Case; 7] = [
            ("failure", 9, BOTH),
            ("cancelled", 9, BOTH),
            ("", 9, &of("success", "failure")),
            ("", 9, &of("success", "cancelled")),
            ("success", 9, &of("skipped", "success")),
            ("success", 9, &[("web", "success")]),
            // Started before the red run.
            ("success", 3, BOTH),
        ];
        for (conclusion, id, jobs) in cases {
            let gh = red_with(&[(conclusion, id, "newer")], jobs);
            let ci = gh.read(&Cache::default()).await;
            assert_eq!(ci.red.len(), 1, "{conclusion} {id} {jobs:?}");
            assert!(ci.lifted.is_empty() && ci.red[0].unsure.is_none());
        }
        // On an older head: the commit does not contain the red one.
        let gh = red_with(&[("success", 9, "older")], BOTH);
        std::fs::write(gh.dir.path().join("sha5...older"), "behind").unwrap();
        assert_eq!(gh.read(&Cache::default()).await.red.len(), 1);
    }

    /// One job each in two runs is no one run that they passed in.
    #[tokio::test]
    async fn two_runs_by_hand_do_not_add_up() {
        let gh = red_with(&[("success", 9, "newer"), ("success", 8, "newer")], BOTH);
        gh.jobs_of(5, &ran(&[("build", "failure"), ("web", "failure")]));
        gh.jobs_of(9, &ran(&[("build", "success")]));
        gh.jobs_of(8, &ran(&[("web", "success")]));
        assert_eq!(
            gh.read(&Cache::default()).await.red[0].jobs,
            ["build", "web"]
        );
    }

    #[tokio::test]
    async fn a_red_push_or_rerun_after_the_run_by_hand_counts_again() {
        // A rerun of the old red run, started after the run by hand, red again.
        let gh = red_with(&[("success", 9, "newer")], BOTH);
        gh.push(&[("failure", 5, 2), ("success", 4, 1)]);
        assert_eq!(gh.read(&Cache::default()).await.red.len(), 1);
        // A newer push, red in another job: it alone is owed.
        let gh = red_with(&[("success", 6, "sha5")], BOTH);
        gh.push(&[("failure", 7, 1), ("failure", 5, 1), ("success", 4, 1)]);
        gh.jobs_of(7, &ran(&[("build", "success"), ("web", "failure")]));
        let ci = gh.read(&Cache::default()).await;
        assert_eq!(
            (ci.red[0].jobs.as_slice(), ci.red[0].failed.len()),
            (&["web".to_string()][..], 1)
        );
        assert!(ci.lifted.is_empty());
    }

    #[tokio::test]
    async fn what_cannot_be_told_keeps_the_red_and_says_so() {
        // The comparison, the run's jobs, and the red's own jobs.
        let gh = red_with(&[("success", 9, "newer")], BOTH);
        std::fs::create_dir(gh.dir.path().join("sha5...newer")).unwrap();
        let unreadable = red_with(&[("success", 9, "newer")], BOTH);
        std::fs::remove_file(unreadable.dir.path().join("9")).unwrap();
        let dark = red_with(&[("success", 9, "newer")], BOTH);
        std::fs::remove_file(dark.dir.path().join("5")).unwrap();
        for gh in [gh, unreadable, dark] {
            let ci = gh.read(&Cache::default()).await;
            assert!(ci.lifted.is_empty());
            let said = ci.red[0].says();
            assert!(
                said.contains("whether run 9, started by hand, mends it cannot be told"),
                "{said}"
            );
        }
    }

    #[tokio::test]
    async fn a_green_branch_asks_for_no_run_by_hand() {
        let gh = Gh::new();
        gh.push(&[("success", 5, 1)]);
        assert_eq!(gh.read(&Cache::default()).await, Ci::default());
        assert!(!gh.dir.path().join("asked_hand").exists());
    }

    #[test]
    fn a_lift_is_told_once_and_only_to_who_heard_of_the_red() {
        let mut s = crate::state::State::default();
        let id = "agent:h/s/root";
        let up = json!({"agent": id, "host": "host:h", "state": "idle"});
        let role = json!({"agent": id, "level": "root-coordinator"});
        for body in [
            Known::AgentUp(serde_json::from_value(up).unwrap()),
            Known::AgentRole(serde_json::from_value(role).unwrap()),
        ] {
            let by = Actor {
                kind: ActorKind::Agent,
                id: id.into(),
            };
            s.apply(&Envelope::new(by, "p", body).into_event());
        }
        let lifted = [Lifted {
            workflow: "ci".into(),
            first: "abcdef0123".into(),
            by: 9,
        }];
        assert!(lifted_rings(&s, "o/r", "main", &lifted, &[]).is_empty());
        let red = Red {
            workflow_id: 0,
            workflow: "ci".into(),
            green: None,
            failed: vec!["abcdef0123".into()],
            run: 5,
            first_run: 5,
            jobs: Vec::new(),
            waiting: None,
            unsure: None,
            mac: false,
            state: Default::default(),
        };
        let mut said = rings(&s, "o/r", "main", &[red], &[]);
        let told = lifted_rings(&s, "o/r", "main", &lifted, &said);
        assert_eq!(told.len(), 1);
        assert!(told[0].text.contains("lifted by run 9"), "{}", told[0].text);
        said.extend(told);
        assert!(lifted_rings(&s, "o/r", "main", &lifted, &said).is_empty());
    }
}
