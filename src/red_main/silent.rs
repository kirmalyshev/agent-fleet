//! #3173: a running job whose machine is gone, seen minutes after and not when GitHub gives the
//! job up, up to the job's own limit later. A step's `timeout-minutes` is enforced by the runner,
//! so a step still in progress past it, and [`MARGIN`] more, has no runner any more.
//!
//! Told once for each job and attempt; what the fleet then does is in [`again`]. Two looks [`APART`] must agree, by GitHub's clock. A
//! job with a result is never looked at, so a red test is none of this. What the workflow file
//! does not say plainly has no known limit, and nothing is said of it.

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::usual::slow;
use super::{AT_ONCE, Cache, checks, filters, listed, recipients, text, told};
use crate::event::MsgSent;
use crate::forge;
use crate::prs::OpenPr;
use crate::state::State;

pub mod again;

/// Past a step's limit: the time a runner has to end the step and to say so.
const MARGIN: chrono::Duration = chrono::Duration::minutes(2);
/// Between the two looks: one answer of GitHub's may be old, or the step end just then.
pub const APART: Duration = Duration::from_secs(60);
/// With fewer calls left this hour there is no look: merges need them more.
const FEW: u64 = 500;

/// Whose checks a run is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Of {
    Pr {
        number: u64,
        branch: String,
        base: String,
    },
    Branch(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Silent {
    repo: String,
    of: Of,
    head: String,
    run: u64,
    attempt: u64,
    job: String,
    id: u64,
    step: String,
    number: u64,
    since: DateTime<Utc>,
    minutes: i64,
    /// The step is an action of the repository, where nobody has seen its limit kept.
    is_action: bool,
    /// The other jobs of the run that work or wait for a machine.
    others: Vec<String>,
}

impl Silent {
    fn is_past(&self, now: DateTime<Utc>) -> bool {
        now >= self.since + chrono::Duration::minutes(self.minutes) + MARGIN
    }

    fn is_same_step(&self, other: &Silent) -> bool {
        (self.id, self.number, self.since) == (other.id, other.number, other.since)
    }

    fn mark(&self) -> String {
        mark(self.run, &self.job, self.attempt)
    }

    /// The tell, with what comes `then`.
    fn says(&self, then: &str) -> String {
        format!(
            "{}: step `{}` stands since {} UTC and its own limit is {} min. It says nothing about the commit. {then}",
            self.mark(),
            self.step,
            self.since.format("%H:%M"),
            self.minutes,
        )
    }

    /// What a person or an agent does, as the fleet does not, for the reason `why`.
    fn by_hand(&self, why: &str) -> String {
        let (run, repo) = (self.run, &self.repo);
        let end = match self.others.as_slice() {
            [] => format!("end the run with `gh run cancel {run} -R {repo}`"),
            // Ending a run ends its healthy jobs too.
            others => format!(
                "`{}` still works or waits: let it end, then `gh run cancel {run} -R {repo}`",
                others.join("`, `")
            ),
        };
        format!(
            "The fleet does not start it again ({why}). Unless the run is over, {end}. Then please start it again: `gh run rerun {run} --failed -R {repo}`"
        )
    }

    /// Whether `job` is still in the step it was lost in.
    fn stands_in(&self, job: &Value) -> bool {
        let steps = job["steps"].as_array().into_iter().flatten();
        let mut open = steps.filter(|s| s["status"] == "in_progress");
        job["status"] == "in_progress" && open.any(|s| s["number"] == self.number)
    }

    fn to(&self, s: &State) -> Vec<String> {
        self.of.to(s, &self.repo)
    }

    fn reference(&self) -> String {
        self.of.reference(&self.repo)
    }
}

impl Of {
    /// Who is told: for a pull request the agent on its branch and that one's lead; for the
    /// default branch, or where no agent has the branch, whoever hears of a red.
    pub(super) fn to(&self, s: &State, repo: &str) -> Vec<String> {
        let mut to: Vec<String> = Vec::new();
        if let Of::Pr { branch, .. } = self
            && let Some((id, _)) = crate::tick::on_branch(s, repo, branch)
        {
            to.push(id.clone());
            let lead = crate::state::lead_of_agent(s, id).filter(|l| s.agents.contains_key(l));
            to.extend(lead.or_else(|| s.coordinator().map(String::from)));
            to.dedup();
        }
        if to.is_empty() {
            to.extend(recipients(s, repo).into_iter().map(String::from));
        }
        to
    }

    pub(super) fn reference(&self, repo: &str) -> String {
        match self {
            Of::Pr { number, .. } => format!("{repo}#{number}"),
            Of::Branch(branch) => format!("{repo}@{branch}"),
        }
    }
}

/// An unfinished run of an open pull request's head or the default branch, with all its jobs.
pub(super) struct Live {
    pub repo: String,
    pub of: Of,
    pub run: Value,
    pub jobs: Vec<Value>,
}

/// What one look saw.
pub struct Seen {
    pub lost: Vec<Silent>,
    pub(super) live: Vec<Live>,
    /// The repositories of which not every unfinished run was read.
    pub(super) unread: Vec<String>,
    /// By GitHub's clock.
    pub(super) at: DateTime<Utc>,
}

/// Whether GitHub's error is about the one repository that was asked for (gone, or no access), and
/// not a refusal for the limit, which counts for all, or no answer.
fn is_of_repo(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    let own = ["http 403", "http 404", "http 410", "http 451"];
    !error.contains("rate limit") && own.iter().any(|code| error.contains(code))
}

/// How far GitHub's clock is ahead of this machine's; `None` for no look: few calls are left, or
/// GitHub did not say. The first of `repos` that can be read answers for all.
async fn clock(gh: &str, repos: &[(&str, &[OpenPr])]) -> Option<chrono::Duration> {
    for (repo, _) in repos {
        let (there, left) = match forge::clock_and_calls(gh, repo).await {
            Ok(said) => said,
            Err(e) => {
                let e = format!("{e:#}");
                if is_of_repo(&e) {
                    eprintln!(
                        "agent-fleet: tick: {repo} cannot be read, so the next is asked: {e}"
                    );
                    continue;
                }
                eprintln!("agent-fleet: tick: no look for lost machines: {e}");
                return None;
            }
        };
        let here = Utc::now();
        if left < FEW {
            eprintln!("agent-fleet: tick: no look for lost machines: {left} calls left at GitHub");
            return None;
        }
        return Some(there - here);
    }
    None
}

/// The unfinished runs of `repo` that check a listed pull request's head or the default branch.
async fn live_runs(gh: &str, repo: &str, prs: &[OpenPr]) -> anyhow::Result<Vec<(Of, Value)>> {
    let mut runs: BTreeMap<u64, Value> = BTreeMap::new();
    for status in ["in_progress", "queued"] {
        for run in forge::runs_that_are(gh, repo, status).await? {
            runs.insert(run["id"].as_u64().unwrap_or_default(), run);
        }
    }
    let is_pulled = |r: &Value| text(r, "event").starts_with("pull_request");
    let main = match runs.values().all(is_pulled) {
        true => None,
        false => Some(forge::default_branch(gh, repo).await?),
    };
    let of = |run: &Value| {
        let (branch, head) = (text(run, "head_branch"), text(run, "head_sha"));
        let mine = |pr: &&OpenPr| pr.branch == branch && !head.is_empty() && pr.head == head;
        match prs.iter().find(mine) {
            Some(pr) => Some(Of::Pr {
                number: pr.number,
                branch: pr.branch.clone(),
                base: pr.base.clone(),
            }),
            None if is_pulled(run) => None,
            None => (main.as_deref() == Some(branch)).then(|| Of::Branch(branch.to_string())),
        }
    };
    Ok(runs
        .into_values()
        .filter_map(|run| Some((of(&run)?, run)))
        .collect())
}

/// The jobs of `run` with a step in progress that began at least [`MARGIN`] ago, each with no
/// limit yet.
fn running(repo: &str, of: &Of, run: &Value, jobs: &[Value], now: DateTime<Utc>) -> Vec<Silent> {
    let is_over = |j: &Value| j["status"] == "completed";
    let mut out = Vec::new();
    for j in jobs.iter().filter(|j| j["status"] == "in_progress") {
        let steps = j["steps"].as_array().into_iter().flatten();
        let mut open = steps.filter(|s| s["status"] == "in_progress");
        let (Some(step), None) = (open.next(), open.next()) else {
            continue;
        };
        let since = DateTime::parse_from_rfc3339(text(step, "started_at"));
        let (Ok(since), Some(id), Some(number)) =
            (since, j["id"].as_u64(), step["number"].as_u64())
        else {
            continue;
        };
        let others = jobs.iter().filter(|o| !is_over(o) && o["id"] != j["id"]);
        let found = Silent {
            repo: repo.to_string(),
            of: of.clone(),
            head: text(run, "head_sha").to_string(),
            run: run["id"].as_u64().unwrap_or_default(),
            attempt: j["run_attempt"].as_u64().unwrap_or(1),
            job: text(j, "name").to_string(),
            id,
            step: text(step, "name").to_string(),
            number,
            since: since.with_timezone(&Utc),
            minutes: 0,
            is_action: false,
            others: others.map(|o| text(o, "name").to_string()).collect(),
        };
        // Unless its limit is at least a minute it has none, so most steps need no file.
        if found.is_past(now) {
            out.push(found);
        }
    }
    out
}

/// `found` with the limit of its step, when it is past that.
async fn limited(
    (gh, cache): (&str, &Cache),
    run: &Value,
    mut found: Silent,
    now: DateTime<Utc>,
) -> Option<Silent> {
    // `.github/workflows/ci.yml`, for some runs with `@<ref>` behind it.
    let path = text(run, "path").split('@').next().unwrap_or_default();
    let file = cache
        .file(gh, &found.repo, path, text(run, "head_sha"))
        .await?;
    let limit = filters::limit(&file, &found.job, &found.step)?;
    (found.minutes, found.is_action) = (limit.minutes, limit.is_action);
    if !found.is_past(now) {
        return None;
    }
    if text(run, "event").starts_with("pull_request") {
        // GitHub runs the pull request merged with its base, whose file may give more time.
        let via = forge::Via {
            program: gh,
            limit: forge::LIMIT,
        };
        let base = forge::file(via, &found.repo, path, "").await.ok()?;
        let base = base.and_then(|f| filters::limit(&f, &found.job, &found.step));
        found.minutes = found.minutes.max(base.map_or(0, |l| l.minutes));
    }
    found.is_past(now).then_some(found)
}

/// One repository's first look: what is past its limit, with its run; and all that goes on, with
/// whether every run was read.
async fn first(
    (gh, cache): (&str, &Cache),
    repo: &str,
    prs: &[OpenPr],
    ahead: chrono::Duration,
) -> anyhow::Result<(Vec<(Value, Silent)>, Vec<Live>, bool)> {
    let runs = live_runs(gh, repo, prs).await?;
    let asks = runs.into_iter().map(|(of, run)| async move {
        let id = run["id"].as_u64()?;
        let jobs = forge::run_jobs(gh, repo, id).await.ok()?;
        let jobs = listed(&jobs)?.to_vec();
        Some(Live {
            repo: repo.to_string(),
            of,
            run,
            jobs,
        })
    });
    let asks: Vec<_> = asks.collect();
    let read: Vec<_> = stream::iter(asks).buffered(AT_ONCE).collect().await;
    let is_whole = read.iter().all(Option::is_some);
    let live: Vec<Live> = read.into_iter().flatten().collect();
    let mut out = Vec::new();
    for l in &live {
        for f in running(repo, &l.of, &l.run, &l.jobs, Utc::now() + ahead) {
            if let Some(f) = limited((gh, cache), &l.run, f, Utc::now() + ahead).await {
                out.push((l.run.clone(), f));
            }
        }
    }
    Ok((out, live, is_whole))
}

/// The jobs of `repos` whose machine is gone, after two looks `apart`, and all that was read;
/// `None` for no look.
pub async fn look(
    gh: &str,
    repos: &[(&str, &[OpenPr])],
    cache: &Cache,
    apart: Duration,
) -> Option<Seen> {
    let ahead = clock(gh, repos).await?;
    let looks = repos.iter().map(|(repo, prs)| async move {
        let found = first((gh, cache), repo, prs, ahead).await;
        found.unwrap_or_else(|e| {
            eprintln!("agent-fleet: tick: running jobs of {repo} unknown: {e:#}");
            (Vec::new(), Vec::new(), false)
        })
    });
    let looks = futures_util::future::join_all(looks).await;
    let mut seen = Seen {
        lost: Vec::new(),
        live: Vec::new(),
        unread: Vec::new(),
        at: Utc::now() + ahead,
    };
    let mut found = Vec::new();
    for ((repo, _), (past, live, is_whole)) in repos.iter().zip(looks) {
        found.extend(past);
        seen.live.extend(live);
        if !is_whole {
            seen.unread.push(repo.to_string());
        }
    }
    if found.is_empty() {
        return Some(seen);
    }
    tokio::time::sleep(apart).await;
    let again = found.into_iter().map(|(run, was)| async move {
        let jobs = forge::run_jobs(gh, &was.repo, was.run).await.ok()?;
        let now = running(&was.repo, &was.of, &run, listed(&jobs)?, Utc::now() + ahead);
        let same = now.into_iter().find(|n| n.is_same_step(&was))?;
        Some(Silent {
            minutes: was.minutes,
            is_action: was.is_action,
            ..same
        })
    });
    let again = futures_util::future::join_all(again).await;
    seen.lost = again.into_iter().flatten().collect();
    Some(seen)
}

/// What finds the tell again: it is sent once for each job and attempt.
pub(super) fn mark(run: u64, job: &str, attempt: u64) -> String {
    format!("run {run} job `{job}` (attempt {attempt}) has lost its machine")
}

/// Whether the ring told anyone of this job of `run` on the branch `reference` names.
pub(super) fn was_told(
    s: &State,
    spooled: &[MsgSent],
    reference: &str,
    (run, job): (u64, &str),
) -> bool {
    let (job, lost) = (
        format!("run {run} job `{job}` (attempt "),
        " has lost its machine",
    );
    let to = s.agents.keys();
    to.into_iter()
        .any(|to| told(s, spooled, to, reference, &[&job, lost]))
}

/// The tells for `found`, each with what comes then.
pub fn rings(s: &State, found: &[(Silent, String)], spooled: &[MsgSent]) -> Vec<MsgSent> {
    let mut out = Vec::new();
    for (f, then) in found {
        let (reference, mark, to) = (f.reference(), f.mark(), f.to(s));
        // One loss has one voice: told as slow before, only its new start is news.
        let slow = slow::mark(f.run, &f.job, f.attempt);
        // Told to anyone means done, also when the lead changed since.
        let is_told = |to: &String| {
            let mut marks = [&mark, &slow].into_iter();
            marks.any(|m| told(s, spooled, to, &reference, &[m]))
        };
        if to.iter().any(is_told) {
            continue;
        }
        out.extend(to.iter().map(|to| checks(to, &reference, f.says(then))));
    }
    out
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::json;

    use super::*;

    pub(in crate::red_main) const HEAD: &str = "8d83e945";
    pub(in crate::red_main) const FILE: &str = "\
name: Rust
jobs:
  mac-rest:
    runs-on: macos-26-intel
    timeout-minutes: 50
    steps:
    - uses: actions/checkout@v4
      timeout-minutes: 3
    - name: Lint AGENTS.md rules
      timeout-minutes: 3
      run: scripts/lint-agents.sh
    - name: Run tests
      timeout-minutes: 35
      run: cargo test
";

    /// A `gh` whose answers are files and which logs each call. `later-<run>` is what a run's jobs
    /// are from the second question on.
    pub(in crate::red_main) struct Gh(pub(in crate::red_main) tempfile::TempDir);

    impl Gh {
        /// It is `at` o'clock at GitHub, and run 7 of pull request 3153 goes on.
        pub(in crate::red_main) fn new(at: &str) -> Gh {
            let gh = Gh(tempfile::tempdir().unwrap());
            gh.at(at, 4000);
            let run = json!({"id": 7, "event": "pull_request", "head_branch": "names", "head_sha": HEAD,
                             "path": ".github/workflows/rust.yml"});
            gh.put("in_progress", &json!({"workflow_runs": [run]}).to_string());
            gh.put("queued", r#"{"workflow_runs":[]}"#);
            gh.put("file", FILE);
            gh.put("base", FILE);
            gh.put("toml", "[merge]\ngate = \"true\"\n");
            let dir = gh.0.path().display().to_string();
            crate::write_script(
                &gh.0.path().join("gh"),
                &format!(
                    r#"#!/bin/sh
cd '{dir}'
echo "$*" >>log
case "$*" in
  *repos/o/gone*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
  *repos/o/closed*) echo 'gh: Resource not accessible (HTTP 403)' >&2; exit 1 ;;
  "api -i repos/o/r")
    test ! -e limited || {{ echo 'gh: API rate limit exceeded for user ID 1. (HTTP 403)' >&2; exit 1; }}
    cat clock ;;
  *rate_limit*) echo '{{"resources":{{"core":{{"remaining":4590}}}}}}' ;;
  *"-X POST"*) test ! -e refuse ;;
  *contents/.agent-fleet/fleet.toml*) cat toml ;;
  *"runs?branch="*) cat runs ;;
  "api repos/o/r/actions/runs/7") cat run ;;
  *"runs?status=in_progress"*) cat in_progress ;;
  *"runs?status=queued"*) cat queued ;;
  *actions/runs/*/jobs*)
    if [ -e asked ] && [ -e later ]; then cat later; else cat jobs; fi; : >asked ;;
  *contents/*ref=*) cat file ;;
  *contents/*) cat base ;;
  "api repos/o/r --jq .default_branch") echo main ;;
  *) exit 3 ;;
esac
"#
                ),
            );
            gh
        }

        pub(in crate::red_main) fn put(&self, name: &str, text: &str) {
            std::fs::write(self.0.path().join(name), text).unwrap();
        }

        pub(in crate::red_main) fn at(&self, at: &str, left: u64) {
            let _ = std::fs::remove_file(self.0.path().join("asked"));
            self.put(
                "clock",
                &format!(
                    "HTTP/2.0 200 OK\r\nDate: Thu, 31 Dec 2026 {at} GMT\r\nX-Ratelimit-Remaining: {left}\r\n\r\n{{}}"
                ),
            );
        }

        pub(in crate::red_main) fn jobs(&self, name: &str, jobs: &[Value]) {
            self.put(
                name,
                &json!({"total_count": jobs.len(), "jobs": jobs}).to_string(),
            );
        }

        pub(in crate::red_main) async fn look(&self) -> Vec<Silent> {
            let pr = json!({"number": 3153, "title": "t", "headRefName": "names", "isDraft": true,
                            "url": "u", "baseRefName": "main", "headRefOid": HEAD});
            let prs = [serde_json::from_value(pr).unwrap()];
            let bin = self.0.path().join("gh").display().to_string();
            let seen = look(&bin, &[("o/r", &prs)], &Cache::default(), Duration::ZERO).await;
            seen.map_or(Vec::new(), |s| s.lost)
        }

        pub(in crate::red_main) fn calls(&self, of: &str) -> usize {
            let log = std::fs::read_to_string(self.0.path().join("log")).unwrap_or_default();
            log.lines().filter(|l| l.contains(of)).count()
        }
    }

    fn step(number: u64, name: &str, status: &str, at: Option<&str>) -> Value {
        json!({"number": number, "name": name, "status": status,
               "started_at": at.map(|at| format!("2026-12-31T{at}Z"))})
    }

    pub(in crate::red_main) fn job(id: u64, name: &str, status: &str, steps: &[Value]) -> Value {
        json!({"id": id, "name": name, "status": status, "run_attempt": 1, "steps": steps})
    }

    /// `mac-rest` in the step `name` since `at`, as GitHub showed it (#3153).
    pub(in crate::red_main) fn rest(name: &str, at: &str) -> Value {
        let steps = [
            step(1, "Set up job", "completed", Some("07:53:59")),
            step(2, "Run actions/checkout@v4", "completed", Some("07:54:01")),
            step(3, name, "in_progress", Some(at)),
            step(4, "Run ./.github/actions/rust-cache", "pending", None),
        ];
        job(51, "mac-rest", "in_progress", &steps)
    }

    pub(in crate::red_main) const LINT: &str = "Lint AGENTS.md rules";

    #[tokio::test]
    async fn the_lost_machine_of_3153_is_noticed_five_minutes_in_and_not_earlier() {
        let gh = Gh::new("07:54:20");
        for minute in 54..59 {
            // The other Mac job got its machine at 07:57:26.
            let unit = match minute {
                ..57 => job(52, "mac-unit", "queued", &[]),
                _ => job(
                    52,
                    "mac-unit",
                    "in_progress",
                    &[step(1, "Set up job", "completed", None)],
                ),
            };
            gh.jobs("jobs", &[rest(LINT, "07:54:16"), unit]);
            gh.at(&format!("07:{minute}:20"), 4000);
            assert_eq!(gh.look().await, [], "at 07:{minute}");
        }
        gh.at("07:59:20", 4000);
        let found = gh.look().await;
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].says(&found[0].by_hand("no gate")),
            "run 7 job `mac-rest` (attempt 1) has lost its machine: step `Lint AGENTS.md rules` stands since 07:54 UTC and its own limit is 3 min. It says nothing about the commit. The fleet does not start it again (no gate). Unless the run is over, `mac-unit` still works or waits: let it end, then `gh run cancel 7 -R o/r`. Then please start it again: `gh run rerun 7 --failed -R o/r`"
        );
        assert_eq!(found[0].reference(), "o/r#3153");
        // Alone, it need not wait for anybody.
        gh.jobs(
            "jobs",
            &[
                rest(LINT, "07:54:16"),
                job(52, "mac-unit", "completed", &[]),
            ],
        );
        gh.at("08:22:00", 4000);
        assert_eq!(gh.look().await[0].others, [""; 0]);
        assert_eq!(gh.calls("POST"), 0);
    }

    #[tokio::test]
    async fn what_is_inside_its_limit_or_ends_between_two_looks_is_not_lost() {
        let gh = Gh::new("08:20:00");
        gh.jobs("jobs", &[rest("Run tests", "07:54:16")]);
        assert_eq!(gh.look().await, [], "slow, inside its limit");
        gh.at("08:31:20", 4000);
        assert_eq!(gh.look().await.len(), 1, "the same step past it");
        // Its end came late, or it is another step or another attempt by now.
        let mut red = rest("Run tests", "07:54:16");
        red["status"] = json!("completed");
        red["conclusion"] = json!("failure");
        let mut again = rest("Run tests", "07:54:16");
        again["id"] = json!(61);
        for later in [red.clone(), again, rest("Run tests", "08:30:00")] {
            gh.jobs("later", &[later]);
            gh.at("08:31:20", 4000);
            assert_eq!(gh.look().await, []);
        }
        // A red test has a result, however long ago it began.
        std::fs::remove_file(gh.0.path().join("later")).unwrap();
        gh.jobs("jobs", &[red]);
        gh.at("12:00:00", 4000);
        assert_eq!(gh.look().await, []);
    }

    #[tokio::test]
    async fn a_step_with_no_plain_limit_is_not_judged_and_the_base_may_give_more_time() {
        let gh = Gh::new("08:10:00");
        gh.jobs("jobs", &[rest("Post Run actions/checkout@v4", "07:54:16")]);
        assert_eq!(gh.look().await, []);
        gh.jobs("jobs", &[rest(LINT, "07:54:16")]);
        assert_eq!(gh.look().await.len(), 1);
        gh.put(
            "base",
            &FILE.replace("timeout-minutes: 3\n", "timeout-minutes: 20\n"),
        );
        gh.at("08:10:00", 4000);
        assert_eq!(gh.look().await, []);
    }

    #[tokio::test]
    async fn the_calls_left_are_those_in_the_headers_of_a_real_answer() {
        let gh = Gh::new("08:10:00");
        let bin = gh.0.path().join("gh").display().to_string();
        let (at, left) = forge::clock_and_calls(&bin, "o/r").await.unwrap();
        assert_eq!(
            (at.to_rfc3339(), left),
            ("2026-12-31T08:10:00+00:00".into(), 4000)
        );
        gh.jobs("jobs", &[rest(LINT, "07:54:16")]);
        assert_eq!(gh.look().await.len(), 1);
        let asked = gh.calls("actions/");
        // None left, while `rate_limit` still says 4590.
        gh.at("08:10:00", 0);
        assert_eq!(gh.look().await, []);
        // An answer without the header is no count, whatever its body says.
        gh.put(
            "clock",
            "HTTP/2.0 200 OK\r\nDate: Thu, 31 Dec 2026 08:10:00 GMT\r\n\r\n{\"remaining\":4999}\nx-ratelimit-remaining: 4999",
        );
        assert_eq!(gh.look().await, []);
        gh.at("08:10:00", 4000);
        gh.put("limited", "");
        assert_eq!(gh.look().await, [], "refused");
        assert_eq!((gh.calls("actions/"), gh.calls("rate_limit")), (asked, 0));
    }

    #[tokio::test]
    async fn a_repository_that_cannot_be_read_keeps_no_other_from_its_look() {
        let gh = Gh::new("08:10:00");
        gh.jobs("jobs", &[rest(LINT, "07:54:16")]);
        let bin = gh.0.path().join("gh").display().to_string();
        let pr = json!({"number": 3153, "title": "t", "headRefName": "names", "isDraft": true,
                        "url": "u", "baseRefName": "main", "headRefOid": HEAD});
        let prs = [serde_json::from_value(pr).unwrap()];
        let look = async |repos: &[&str]| {
            let repos: Vec<_> = repos.iter().map(|r| (*r, &prs[..])).collect();
            look(&bin, &repos, &Cache::default(), Duration::ZERO).await
        };
        let seen = look(&["o/gone", "o/closed", "o/r"]).await.unwrap();
        assert_eq!(seen.lost.len(), 1);
        assert_eq!(seen.unread, ["o/gone", "o/closed"]);
        assert!(look(&["o/gone"]).await.is_none());
        // The limit is one for the account: nobody else is asked.
        gh.put("limited", "");
        let asked = gh.calls("api -i");
        assert!(look(&["o/r", "o/gone"]).await.is_none());
        assert_eq!(gh.calls("api -i"), asked + 1);
        for (error, is_its_own) in [
            (
                "gh: You have exceeded a secondary rate limit (HTTP 403)",
                false,
            ),
            ("gh: too many requests (HTTP 429)", false),
            ("gh: Bad gateway (HTTP 502)", false),
            ("error connecting to api.github.com", false),
            ("gh: Not Found (HTTP 404)", true),
        ] {
            assert_eq!(is_of_repo(error), is_its_own, "{error}");
        }
    }

    #[tokio::test]
    async fn few_calls_and_few_left_means_none() {
        let gh = Gh::new("08:10:00");
        gh.jobs("jobs", &[rest(LINT, "07:54:16")]);
        gh.at("08:10:00", 499);
        assert_eq!(gh.look().await, []);
        assert_eq!(gh.calls("actions/"), 0);
        // A run of a pull request that is not watched costs nothing more.
        let run =
            json!({"id": 8, "event": "pull_request", "head_branch": "names", "head_sha": "other"});
        gh.put("in_progress", &json!({"workflow_runs": [run]}).to_string());
        gh.at("08:10:00", 500);
        assert_eq!(gh.look().await, []);
        assert_eq!(gh.calls("actions/"), 2);
        // The default branch is looked at with no pull request.
        let run = json!({"id": 8, "event": "push", "head_branch": "main", "head_sha": "other",
                         "path": ".github/workflows/rust.yml@refs/heads/main"});
        gh.put("in_progress", &json!({"workflow_runs": [run]}).to_string());
        gh.at("08:10:00", 500);
        assert_eq!(gh.look().await[0].reference(), "o/r@main");
    }

    /// An agent `w` on branch `names` of `o/r`, spawned for `lead`, and the coordinator `root`.
    pub(in crate::red_main) fn fleet() -> State {
        use crate::event::{Actor, ActorKind, Envelope, Known};
        let mut s = State::default();
        let mut fold = |kind, id: &str, body| {
            let by = Actor {
                kind,
                id: id.into(),
            };
            s.apply(&Envelope::new(by, "r", body).into_event());
        };
        for name in ["root", "lead", "w"] {
            let up = json!({"agent": format!("agent:h/s/{name}"), "host": "h", "state": "working"});
            let up = Known::AgentUp(serde_json::from_value(up).unwrap());
            fold(ActorKind::Host, "host:h", up);
        }
        let role = json!({"agent": "agent:h/s/root", "level": "root-coordinator"});
        let role = Known::AgentRole(serde_json::from_value(role).unwrap());
        fold(ActorKind::Agent, "agent:h/s/root", role);
        let spawn = json!({"name": "w", "agent": "agent:h/s/w", "host": "h", "session": "s", "repo": "o/r",
                           "issue": 1, "branch": "names", "profile": "p", "brief": "",
                           "lead": "agent:h/s/lead", "why": "t"});
        let spawn = Known::SpawnRequested(serde_json::from_value(spawn).unwrap());
        fold(ActorKind::Agent, "agent:h/s/root", spawn);
        let ts = Utc::now();
        s.agents.get_mut("agent:h/s/w").unwrap().usage = Some(crate::state::Usage {
            rss_kb: None,
            cpu_pct: None,
            procs: None,
            cwd: Some("/w".into()),
            ts,
            behind: None,
        });
        let tree = crate::state::Worktree {
            state: crate::event::WorktreeState {
                host: "h".into(),
                path: "/w".into(),
                repo: "/r".into(),
                branch: Some("names".into()),
                head: HEAD.into(),
                unpushed: 0,
                dirty: 0,
                dirty_submodules: 0,
                files: vec![],
                last_commit: ts,
                in_main: false,
                herdr: false,
            },
            since: ts,
            orphaned: None,
        };
        s.worktrees
            .insert(crate::state::worktree_key("h", "/w"), tree);
        s
    }

    #[tokio::test]
    async fn the_author_and_its_lead_are_told_once_for_each_attempt() {
        let gh = Gh::new("08:10:00");
        gh.jobs("jobs", &[rest(LINT, "07:54:16")]);
        let mut found = gh.look().await.remove(0);
        let s = fleet();
        let rings = |s: &State, f: &Silent, spooled: &[MsgSent]| {
            rings(s, &[(f.clone(), "then".into())], spooled)
        };
        let to = |m: &[MsgSent]| m.iter().map(|m| m.to.clone()).collect::<Vec<_>>();
        let sent = rings(&s, &found, &[]);
        assert_eq!(to(&sent), ["agent:h/s/w", "agent:h/s/lead"]);
        assert_eq!(rings(&s, &found, &sent), []);
        // Out of the spool, and in the hub's mail: a host that starts again reads it there.
        let mut kept = s.clone();
        let by = crate::event::Actor {
            kind: crate::event::ActorKind::Host,
            id: "host:h".into(),
        };
        let body = crate::event::Known::MsgSent(sent[0].clone());
        kept.apply(&crate::event::Envelope::new(by, "r", body).into_event());
        assert_eq!(rings(&kept, &found, &[]), []);
        let slow = format!("{}: 40 min", slow::mark(found.run, &found.job, 1));
        let slow = [checks("agent:h/s/w", "o/r#3153", slow)];
        assert_eq!(rings(&s, &found, &slow), [], "one loss, one voice");
        // Lost again after a new start: a tell of its own.
        found.attempt = 2;
        assert_eq!(rings(&kept, &found, &[]).len(), 2);
        assert_eq!(rings(&s, &found, &slow).len(), 2);
        // With no agent on the branch, and for the default branch: who hears of a red.
        found.of = Of::Pr {
            number: 9,
            branch: "nobody".into(),
            base: "main".into(),
        };
        assert_eq!(to(&rings(&s, &found, &[])), ["agent:h/s/root"]);
        found.of = Of::Branch("main".into());
        assert_eq!(to(&rings(&s, &found, &[])), ["agent:h/s/root"]);
    }
}
