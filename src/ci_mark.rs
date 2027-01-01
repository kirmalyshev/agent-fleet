//! #1563: a fixed mark beside the moving one of `ci_time`, which a slow creep passes under: the
//! time of a PR's checks, and of jobs of the pushes to the default branch, against the minutes in
//! the repository's `.agent-fleet/ci.toml`; and a Rust cache over its limit. A repository without
//! the file is not watched. The file is its own, not a table of `fleet.toml`, which an older
//! binary would refuse whole for a key it does not know.
//!
//! Each is said once, and again only after it was back under. What was said, and what the runs of
//! the branch showed, is kept on this host (`ci-mark.json`): a coordinator that moves says it once
//! more.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::event::{MsgSent, TellKind};
use crate::state::State;

const CONFIG: &str = ".agent-fleet/ci.toml";
const KEPT: &str = "ci-mark.json";
/// The runs of the branch, and the heads of PRs, a median is taken over.
const RUNS: usize = 5;
/// The title of the warning of `.github/actions/rust-cache`.
const OVER_LIMIT: &str = "Rust cache over its limit";

/// `.agent-fleet/ci.toml`. A key it does not know is ignored.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Marks {
    /// Minutes of a PR's checks.
    pr_checks_min: Option<u64>,
    /// The workflow of the default branch whose jobs are timed, as its file is named.
    workflow: Option<String>,
    /// Minutes of each job of it.
    main_min: BTreeMap<String, u64>,
    /// Who hears of it where no lead of CI is up by role, then the repository's lead, then these.
    lead: Option<String>,
    last: Option<String>,
}

/// One run of the branch: the seconds of each job that succeeded, and the jobs that warned of
/// their cache.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Run {
    #[serde(default)]
    jobs: BTreeMap<String, u64>,
    #[serde(default)]
    over: BTreeSet<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Repo {
    /// By GitHub's run id, so the newest last.
    #[serde(default)]
    runs: BTreeMap<u64, Run>,
    /// What was said and has not been back under since.
    #[serde(default)]
    said: BTreeSet<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Book(BTreeMap<String, Repo>);

impl Book {
    fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(KEPT))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub(crate) fn save(&self, dir: &Path) {
        let written = serde_json::to_vec(self)
            .map_err(std::io::Error::other)
            .and_then(|b| std::fs::write(dir.join(KEPT), b));
        if let Err(e) = written {
            eprintln!("agent-fleet: tick: {KEPT}: {e}");
        }
    }

    /// The tell `said` was written: not again until it was back under.
    pub(crate) fn said(&mut self, said: &Owed) {
        let repo = self.0.entry(said.repo.clone()).or_default();
        repo.said.insert(said.key.clone());
    }
}

/// One tell to write, and what it is about.
#[derive(Debug)]
pub(crate) struct Owed {
    repo: String,
    key: String,
    pub(crate) ring: MsgSent,
}

fn median(mut n: Vec<u64>) -> Option<u64> {
    n.sort_unstable();
    let high = *n.get(n.len() / 2)?;
    Some((n[(n.len() - 1) / 2] + high) / 2)
}

/// Who is up to hear of it, never a name that is gone: the lead of CI by role, the one the
/// settings name, the repository's lead, then the last one the settings name.
fn to(s: &State, repo: &str, marks: &Marks, now: DateTime<Utc>) -> Option<String> {
    let up = |name: &Option<String>| {
        let name = name.as_deref()?;
        s.agents
            .keys()
            .find(|id| id.rsplit('/').next() == Some(name))
            .cloned()
    };
    crate::ci_time::lead_of_ci(s, repo)
        .or_else(|| up(&marks.lead))
        .or_else(|| s.repo_lead(crate::state::task_project(repo), now))
        .or_else(|| up(&marks.last))
}

/// What is over now, and what it says of each; and what of `said` is back under, which it drops.
/// With too few times to tell, a thing is neither.
fn judge(marks: &Marks, pr_secs: &[u64], repo: &mut Repo) -> Vec<(String, String)> {
    let mut over = Vec::new();
    let mut time = |key: String, what: &str, secs: Vec<u64>, min: u64, said: &mut BTreeSet<_>| {
        let n = secs.len();
        let Some(usual) = median(secs).filter(|_| n >= RUNS) else {
            return;
        };
        if usual <= min * 60 {
            said.remove(&key);
        } else if !said.contains(&key) {
            let text = format!(
                "{what} take {usual} s, over the mark of {min} min in {CONFIG} (median of {n})"
            );
            over.push((key, text));
        }
    };
    if let Some(min) = marks.pr_checks_min {
        let from = pr_secs.len().saturating_sub(RUNS.max(10));
        let secs = pr_secs[from..].to_vec();
        time("pr".into(), "a PR's checks", secs, min, &mut repo.said);
    }
    for (job, min) in &marks.main_min {
        let newest = repo.runs.values().rev();
        let secs = newest.filter_map(|r| r.jobs.get(job).copied());
        let secs = secs.take(RUNS).collect();
        let what = format!("runs of `{job}` on the default branch");
        time(format!("job {job}"), &what, secs, *min, &mut repo.said);
    }
    // The newest run that has the job says whether its cache is still over.
    let mut newest: BTreeMap<&String, bool> = BTreeMap::new();
    for run in repo.runs.values().rev() {
        for job in run.jobs.keys() {
            newest.entry(job).or_insert(run.over.contains(job));
        }
    }
    for (job, warned) in newest {
        let key = format!("cache {job}");
        if !warned {
            repo.said.remove(&key);
        } else if !repo.said.contains(&key) {
            let text = format!("the {OVER_LIMIT} in job `{job}` of the default branch");
            over.push((key, text));
        }
    }
    over
}

async fn ask(gh: &str, path: &str) -> Result<Value> {
    let out = crate::forge::github::text(gh, &["api", path]).await?;
    serde_json::from_str(&out).with_context(|| format!("gh api {path}: bad JSON"))
}

/// The seconds of a job that succeeded.
fn took(job: &Value) -> Option<u64> {
    if job["conclusion"] != "success" {
        return None;
    }
    let at = |key: &str| DateTime::parse_from_rfc3339(job[key].as_str()?).ok();
    u64::try_from((at("completed_at")? - at("started_at")?).num_seconds()).ok()
}

/// The newest completed runs of the pushes to `branch`, each read once.
async fn read(gh: &str, repo: &str, branch: &str, workflow: &str, kept: &mut Repo) -> Result<()> {
    let list = ask(
        gh,
        &format!(
            "repos/{repo}/actions/workflows/{workflow}/runs?branch={branch}&event=push&status=completed&per_page={RUNS}"
        ),
    )
    .await?;
    let runs = list["workflow_runs"].as_array().context("no runs")?;
    for id in runs.iter().filter_map(|r| r["id"].as_u64()) {
        if kept.runs.contains_key(&id) {
            continue;
        }
        let jobs = ask(
            gh,
            &format!("repos/{repo}/actions/runs/{id}/jobs?per_page=100"),
        )
        .await?;
        let mut run = Run::default();
        for job in jobs["jobs"].as_array().context("no jobs")? {
            let (Some(name), Some(secs)) = (job["name"].as_str(), took(job)) else {
                continue;
            };
            run.jobs.insert(name.to_string(), secs);
            let check = job["id"].as_u64().context("a job without an id")?;
            let notes = ask(gh, &format!("repos/{repo}/check-runs/{check}/annotations")).await?;
            let warned = notes.as_array().into_iter().flatten();
            if warned.into_iter().any(|n| n["title"] == OVER_LIMIT) {
                run.over.insert(name.to_string());
            }
        }
        kept.runs.insert(id, run);
    }
    while kept.runs.len() > RUNS * 2 {
        kept.runs.pop_first();
    }
    Ok(())
}

fn marks(root: &Path) -> Option<Marks> {
    let text = std::fs::read_to_string(root.join(CONFIG)).ok()?;
    toml::from_str(&text)
        .inspect_err(|e| eprintln!("agent-fleet: tick: {}: {e}", root.join(CONFIG).display()))
        .ok()
}

/// What this tick owes of the repositories with marks, and the book to save after it.
pub(crate) async fn look(
    gh: &str,
    dir: &Path,
    checkouts: &BTreeMap<String, PathBuf>,
    s: &State,
    now: DateTime<Utc>,
) -> (Vec<Owed>, Book) {
    let mut book = Book::load(dir);
    let mut owed = Vec::new();
    for (repo, root) in checkouts {
        let Some(marks) = marks(root) else {
            continue;
        };
        let slug = repo.to_ascii_lowercase();
        let kept = book.0.entry(slug.clone()).or_default();
        if let (Some(workflow), Some(branch)) = (&marks.workflow, crate::git::default_branch(root))
            && let Err(e) = read(gh, repo, &branch, workflow, kept).await
        {
            eprintln!("agent-fleet: tick: the runs of {repo} unknown: {e:#}");
        }
        let history = s.ci.get(&slug).into_iter();
        let pr_secs: Vec<u64> = history
            .flat_map(|h| h.base.iter().chain(&h.recent))
            .map(|r| r.times.secs)
            .collect();
        let over = judge(&marks, &pr_secs, kept);
        let Some(to) = to(s, &slug, &marks, now) else {
            continue;
        };
        owed.extend(over.into_iter().map(|(key, text)| Owed {
            repo: slug.clone(),
            ring: MsgSent {
                to: to.clone(),
                kind: TellKind::Info.wire().into(),
                reference: format!("{slug}@ci-mark"),
                text,
                closes: Vec::new(),
                group: None,
                answer_by: None,
            },
            key,
        }));
    }
    (owed, book)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Level;
    use crate::state::Role;

    fn marks() -> Marks {
        toml::from_str(
            "pr_checks_min = 8\nworkflow = \"rust.yml\"\nlast = \"fleet-lead\"\nlater_key = 1\n[main_min]\ntest = 9\n",
        )
        .unwrap()
    }

    fn runs(repo: &mut Repo, from: u64, secs: u64, over: bool) {
        for id in from..from + RUNS as u64 {
            let run = Run {
                jobs: [("test".to_string(), secs)].into(),
                over: over.then(|| "test".to_string()).into_iter().collect(),
            };
            repo.runs.insert(id, run);
        }
    }

    fn keys(over: &[(String, String)]) -> Vec<&str> {
        over.iter().map(|(k, _)| k.as_str()).collect()
    }

    #[test]
    fn each_is_said_once_and_again_only_after_it_was_back_under() {
        let marks = marks();
        let mut repo = Repo::default();
        // Too few to tell.
        assert!(judge(&marks, &[900; 4], &mut repo).is_empty());
        runs(&mut repo, 10, 541, true);
        let over = judge(&marks, &[481; 5], &mut repo);
        assert_eq!(keys(&over), ["pr", "job test", "cache test"]);
        // Not yet said: owed again.
        assert_eq!(judge(&marks, &[481; 5], &mut repo).len(), 3);
        repo.said.extend(over.into_iter().map(|(k, _)| k));
        runs(&mut repo, 20, 900, true);
        assert!(
            judge(&marks, &[900; 5], &mut repo).is_empty(),
            "worse is not new"
        );
        // At the mark is not over it.
        runs(&mut repo, 30, 540, false);
        assert!(judge(&marks, &[480; 5], &mut repo).is_empty());
        assert!(repo.said.is_empty());
        runs(&mut repo, 40, 541, true);
        assert_eq!(judge(&marks, &[481; 5], &mut repo).len(), 3);
    }

    #[test]
    fn the_tell_goes_to_who_is_up_now_and_never_to_a_name_that_is_gone() {
        let now = Utc::now();
        let mut s = State::default();
        let up = |s: &mut State, name: &str, domain: Option<&str>| {
            let id = format!("agent:h/s/{name}");
            let agent = serde_json::json!({"host": "h", "state": "idle", "since": now});
            s.agents
                .insert(id.clone(), serde_json::from_value(agent).unwrap());
            let role = Role {
                level: Level::DomainLead,
                lead: None,
                domain: domain.map(String::from),
                by: id.clone(),
                since: now,
            };
            s.roles.insert(id, role);
        };
        let marks = Marks {
            lead: Some("named".into()),
            ..marks()
        };
        let who = |s: &State| to(s, "o/r", &marks, now);
        assert_eq!(who(&s), None, "nobody is up: owed again");
        up(&mut s, "fleet-lead", None);
        assert_eq!(who(&s).as_deref(), Some("agent:h/s/fleet-lead"));
        up(&mut s, "named", None);
        assert_eq!(who(&s).as_deref(), Some("agent:h/s/named"));
        up(&mut s, "ci", Some("ci"));
        assert_eq!(who(&s).as_deref(), Some("agent:h/s/ci"));
        // Closed: their roles stay in the log, they hear nothing.
        s.agents.remove("agent:h/s/ci");
        s.agents.remove("agent:h/s/named");
        assert_eq!(who(&s).as_deref(), Some("agent:h/s/fleet-lead"));
    }

    #[test]
    fn a_job_counts_only_when_it_succeeded() {
        let job = |conclusion: &str| {
            serde_json::json!({"conclusion": conclusion, "started_at": "2027-01-01T00:00:00Z",
                "completed_at": "2027-01-01T00:09:01Z"})
        };
        assert_eq!(took(&job("success")), Some(541));
        assert_eq!(took(&job("cancelled")), None);
    }

    /// This repository's own file, with the jobs the workflow has.
    #[test]
    fn the_repositorys_own_marks_name_jobs_of_its_workflow() {
        let marks: Marks = toml::from_str(include_str!("../.agent-fleet/ci.toml")).unwrap();
        let workflow = include_str!("../.github/workflows/rust.yml");
        assert_eq!(marks.workflow.as_deref(), Some("rust.yml"));
        assert_eq!(marks.pr_checks_min, Some(8));
        for job in marks.main_min.keys() {
            // `test-files` comes with #3324.
            assert!(
                job == "test-files" || workflow.contains(&format!("\n  {job}:\n")),
                "{job}"
            );
        }
    }
}
