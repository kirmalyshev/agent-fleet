//! #3173: how long a job of the default branch usually takes, and how long it usually waits for a
//! machine: the middle of its last [`RUNS`] green runs there. A run that was started again, and one
//! that is not green, says nothing of it. With fewer than [`LEAST`] nothing is known, and then
//! nothing is said.
//!
//! What was read is in a file of the machine, so a finished run is asked for once.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::*;
use crate::state::State;

mod slow;
mod waits;

#[cfg(test)]
pub(super) use slow::mark as slow_mark;

/// The runs of a workflow that count, and at most how many are read of a repository in one tick.
const RUNS: usize = 20;
const LEAST: usize = 10;

/// One job of a green run, in seconds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Took {
    job: String,
    ran: i64,
    waited: i64,
    /// Those of the machine it asked for.
    labels: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Past {
    run: u64,
    workflow: String,
    jobs: Vec<Took>,
}

/// The green runs of each repository, by its name in small letters, oldest first.
#[derive(Default)]
pub struct Usual {
    path: PathBuf,
    runs: BTreeMap<String, Vec<Past>>,
}

/// The middle of `n`, the lower one of two.
fn median(mut n: Vec<i64>) -> Option<i64> {
    n.sort_unstable();
    n.get(n.len().checked_sub(1)? / 2).copied()
}

/// The seconds from `from` to `to` in a job of GitHub's; `None` when one is missing or they are
/// the wrong way round, as for a job that never ran.
fn between(job: &Value, from: &str, to: &str) -> Option<i64> {
    let at = |key| chrono::DateTime::parse_from_rfc3339(text(job, key)).ok();
    let secs = (at(to)? - at(from)?).num_seconds();
    (secs >= 0).then_some(secs)
}

/// The labels of the machine that `job` asks for.
pub(super) fn labels(job: &Value) -> BTreeSet<String> {
    let all = job["labels"].as_array().into_iter().flatten();
    all.filter_map(|l| Some(l.as_str()?.to_ascii_lowercase()))
        .collect()
}

fn took(job: &Value) -> Option<Took> {
    if job["conclusion"] != "success" || text(job, "runner_name").is_empty() {
        return None;
    }
    Some(Took {
        job: text(job, "name").to_string(),
        ran: between(job, "started_at", "completed_at")?,
        waited: between(job, "created_at", "started_at")?,
        labels: labels(job),
    })
}

impl Usual {
    /// A file that cannot be read is begun anew, and until then nothing is known.
    pub fn load(path: &Path) -> Usual {
        let runs = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                eprintln!(
                    "agent-fleet: tick: {}: {e}; the usual times are read anew",
                    path.display()
                );
                BTreeMap::new()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => {
                eprintln!("agent-fleet: tick: {}: {e}", path.display());
                BTreeMap::new()
            }
        };
        Usual {
            path: path.to_path_buf(),
            runs,
        }
    }

    /// Reads the jobs of the green ones of `pushes`, the newest push runs of the default branch of
    /// `repo` as `gh run list` gives them, that are not read yet: one call for each.
    pub async fn learn(&mut self, bin: &str, repo: &str, pushes: &Value) {
        let known = self.runs.entry(repo.to_ascii_lowercase()).or_default();
        let mut listed_of: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
        for r in pushes.as_array().into_iter().flatten() {
            if r["conclusion"] == "success" && r["attempt"] == 1 {
                listed_of.entry(name_of(r)).or_default().push(id_of(r));
            }
        }
        let new = listed_of.iter().flat_map(|(workflow, runs)| {
            let newest = runs.iter().take(RUNS);
            newest.map(move |run| (workflow.to_string(), *run))
        });
        let mut new: Vec<_> = new
            .filter(|(_, run)| !known.iter().any(|p| p.run == *run))
            .collect();
        new.sort_by_key(|(_, run)| std::cmp::Reverse(*run));
        new.truncate(RUNS);
        let asks = new.into_iter().map(|(workflow, run)| async move {
            let jobs = crate::forge::run_jobs(bin, repo, run).await.ok()?;
            let jobs = listed(&jobs)?.iter().filter_map(took).collect();
            Some(Past {
                run,
                workflow,
                jobs,
            })
        });
        let read: Vec<_> = stream::iter(asks).buffered(AT_ONCE).collect().await;
        if read.iter().all(Option::is_none) {
            return;
        }
        known.extend(read.into_iter().flatten());
        known.sort_by_key(|p| p.run);
        let mut kept: BTreeMap<String, usize> = BTreeMap::new();
        let mut keep: Vec<Past> = Vec::new();
        for p in known.drain(..).rev() {
            let n = kept.entry(p.workflow.clone()).or_default();
            *n += 1;
            if *n <= RUNS {
                keep.push(p);
            }
        }
        keep.reverse();
        *known = keep;
        if let Err(e) = store(&self.path, &self.runs) {
            eprintln!("agent-fleet: tick: usual times not kept: {e:#}");
        }
    }

    fn of(&self, repo: &str) -> &[Past] {
        let runs = self.runs.get(&repo.to_ascii_lowercase());
        runs.map(Vec::as_slice).unwrap_or_default()
    }

    /// How many seconds `job` of `workflow` usually runs, its waiting not counted.
    pub(super) fn runs_for(&self, repo: &str, workflow: &str, job: &str) -> Option<i64> {
        let of_it = self.of(repo).iter().filter(|p| p.workflow == workflow);
        let ran = of_it.filter_map(|p| Some(p.jobs.iter().find(|j| j.job == job)?.ran));
        let ran: Vec<i64> = ran.collect();
        (ran.len() >= LEAST).then(|| median(ran))?
    }

    /// How many seconds a job usually waits for a machine with these `labels`. One value for each
    /// run, or the many jobs of one jam would soon be the usual; and the shortest of it, as a job
    /// that its `concurrency` group held looks in a finished run as if it had waited.
    pub(super) fn waits_for(&self, repo: &str, labels: &BTreeSet<String>) -> Option<i64> {
        let waited = self.of(repo).iter().rev().filter_map(|p| {
            let same = p.jobs.iter().filter(|j| j.labels == *labels);
            same.map(|j| j.waited).min()
        });
        let waited: Vec<i64> = waited.take(RUNS).collect();
        (waited.len() >= LEAST).then(|| median(waited))?
    }
}

/// A file of the machine that says what was told. `Err` when it cannot be read: then what was told
/// is not known, and nothing is said.
fn load<T: Default + serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    match std::fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).with_context(|| path.display().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

fn store(path: &Path, what: &impl Serialize) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(what)?)?;
    std::fs::rename(&tmp, path).with_context(|| path.display().to_string())
}

/// `tells`, once `book` is on disk: one that is not written down would be told each tick.
fn once(path: &Path, book: &impl Serialize, tells: Vec<MsgSent>) -> Vec<MsgSent> {
    match store(path, book) {
        Ok(()) => tells,
        Err(e) => {
            eprintln!("agent-fleet: tick: nothing is said of slow or waiting jobs: {e:#}");
            Vec::new()
        }
    }
}

/// The words owed for slow jobs and long waits among what `seen` read. `dir` has the machine's
/// files, `who` hears of the machines of a repository. Starts and ends nothing.
pub async fn rings(
    (gh, files, pushes): (&str, &Cache, &Cache),
    s: &State,
    dir: &Path,
    seen: &silent::Seen,
    spooled: &[MsgSent],
    who: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Vec<MsgSent> {
    let mut usual = Usual::load(&dir.join("ci-usual.json"));
    let lists = pushes.pushes.lock().unwrap().clone();
    for (repo, list) in &lists {
        usual.learn(gh, repo, list).await;
    }
    let mut out = Vec::new();
    let path = dir.join("ci-slow.json");
    match load::<slow::Book>(&path) {
        Ok(mut book) => {
            let of = (gh, files);
            let tells = slow::look(of, s, &usual, &mut book, &seen.live, seen.at, spooled).await;
            out.extend(once(&path, &book, tells));
        }
        Err(e) => eprintln!("agent-fleet: tick: nothing is said of slow jobs: {e:#}"),
    }
    let path = dir.join("ci-waits.json");
    match load::<waits::Book>(&path) {
        Ok(mut book) => {
            let (live, unread) = (&seen.live, &seen.unread);
            let tells = waits::look(gh, &usual, &mut book, live, unread, seen.at, who).await;
            out.extend(once(&path, &book, tells));
        }
        Err(e) => eprintln!("agent-fleet: tick: nothing is said of long waits: {e:#}"),
    }
    out
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::json;

    use super::*;

    /// Ten green runs in which `job` ran and waited so many seconds.
    pub(super) fn usual(repo: &str, job: &str, label: &str, ran: i64, waited: i64) -> Usual {
        let took = Took {
            job: job.into(),
            ran,
            waited,
            labels: BTreeSet::from([label.to_string()]),
        };
        let past = |run| Past {
            run,
            workflow: "Rust".into(),
            jobs: vec![took.clone()],
        };
        Usual {
            path: PathBuf::new(),
            runs: BTreeMap::from([(repo.to_string(), (1..=10).map(past).collect())]),
        }
    }

    const T0: i64 = 1_798_700_000;

    fn at(secs: i64) -> String {
        chrono::DateTime::from_timestamp(T0 + secs, 0)
            .unwrap()
            .to_rfc3339()
    }

    /// A job that passed, after `waited` seconds, in `ran`.
    fn job(name: &str, label: &str, waited: i64, ran: i64) -> Value {
        json!({"name": name, "conclusion": "success", "runner_name": "r", "labels": [label],
               "created_at": at(0), "started_at": at(waited), "completed_at": at(waited + ran)})
    }

    /// A `gh` that gives the jobs of run `n` from the file `n`, and logs each question.
    fn gh(dir: &Path) -> String {
        let bin = dir.join("gh");
        let path = dir.display();
        crate::write_script(
            &bin,
            &format!(
                "#!/bin/sh\ncd '{path}'\necho \"$*\" >>log\nrun=${{2#*runs/}}\ncat \"${{run%%/*}}\"\n"
            ),
        );
        bin.display().to_string()
    }

    fn put(dir: &Path, run: u64, jobs: &[Value]) {
        let jobs = json!({"total_count": jobs.len(), "jobs": jobs});
        std::fs::write(dir.join(run.to_string()), jobs.to_string()).unwrap();
    }

    fn run(id: u64, conclusion: &str, attempt: u64) -> Value {
        json!({"workflowName": "Rust", "databaseId": id, "conclusion": conclusion, "attempt": attempt})
    }

    fn asked(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("log")).map_or(0, |l| l.lines().count())
    }

    #[tokio::test]
    async fn usual_is_the_middle_of_the_green_first_runs_and_each_is_asked_for_once() {
        let dir = tempfile::tempdir().unwrap();
        let (d, bin) = (dir.path(), gh(dir.path()));
        let file = d.join("ci-usual.json");
        let mac = BTreeSet::from(["mac".to_string()]);
        let mut list = Vec::new();
        for id in 1..=9 {
            // Its group held the other one.
            let held = job("other", "Mac", 9000, 1);
            let test = job("test", "Mac", 60 * id as i64, 100 + id as i64);
            put(d, id, &[held, test]);
            list.push(run(id, "success", 1));
        }
        // Neither is usual: a red one, and one that was started again.
        for (id, conclusion, attempt) in [(20, "failure", 1), (21, "success", 2)] {
            put(d, id, &[job("test", "Mac", 9000, 9000)]);
            list.push(run(id, conclusion, attempt));
        }
        let mut usual = Usual::load(&file);
        usual.learn(&bin, "O/r", &json!(list)).await;
        assert_eq!(asked(d), 9);
        assert_eq!(
            usual.runs_for("o/r", "Rust", "test"),
            None,
            "nine are too few"
        );
        assert_eq!(usual.waits_for("o/r", &mac), None);

        put(d, 10, &[job("test", "Mac", 600, 110)]);
        list.push(run(10, "success", 1));
        usual.learn(&bin, "o/r", &json!(list)).await;
        // As a host that just started.
        let mut usual = Usual::load(&file);
        usual.learn(&bin, "o/r", &json!(list)).await;
        assert_eq!(asked(d), 10, "a finished run is asked for once");
        assert_eq!(usual.runs_for("o/R", "Rust", "test"), Some(105));
        assert_eq!(usual.waits_for("o/r", &mac), Some(300));
        assert_eq!(usual.runs_for("o/r", "Other", "test"), None);
        assert_eq!(usual.runs_for("o/r", "Rust", "only-on-pull-requests"), None);
        assert_eq!(usual.waits_for("o/r", &BTreeSet::new()), None);
    }

    #[tokio::test]
    async fn only_the_newest_twenty_count_and_a_jam_of_many_jobs_is_one_value() {
        let dir = tempfile::tempdir().unwrap();
        let (d, bin) = (dir.path(), gh(dir.path()));
        let linux = BTreeSet::from(["linux".to_string()]);
        let mut usual = Usual::load(&d.join("ci-usual.json"));
        for id in 1..=30 {
            let (waited, jobs) = if id > 24 { (2400, 12) } else { (1, 1) };
            let of = |n| job(&format!("job {n}"), "linux", waited, id as i64);
            put(d, id, &(1..=jobs).map(of).collect::<Vec<_>>());
            // The list has the newest first, and only so many.
            let list: Vec<Value> = (1..=id).rev().map(|i| run(i, "success", 1)).collect();
            usual.learn(&bin, "o/r", &json!(list)).await;
        }
        assert_eq!(usual.of("o/r").len(), RUNS);
        assert_eq!(
            usual.runs_for("o/r", "Rust", "job 1"),
            Some(20),
            "of 11 to 30"
        );
        assert_eq!(usual.waits_for("o/r", &linux), Some(1));
    }

    #[test]
    fn a_file_that_cannot_be_read_knows_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ci-usual.json");
        std::fs::write(&file, "{").unwrap();
        assert_eq!(Usual::load(&file).runs_for("o/r", "Rust", "test"), None);
    }

    #[tokio::test]
    async fn what_was_told_is_not_known_so_nothing_is_said() {
        use crate::red_main::silent::{Live, Of, Seen, tests::fleet};
        let dir = tempfile::tempdir().unwrap();
        let (d, bin) = (dir.path(), gh(dir.path()));
        let waits = json!({"id": 1, "name": "test", "status": "queued", "labels": ["mac"],
                           "created_at": at(0)});
        put(d, 7, std::slice::from_ref(&waits));
        let runs = usual("o/r", "test", "mac", 60, 60).runs;
        store(&d.join("ci-usual.json"), &runs).unwrap();
        let seen = Seen {
            lost: Vec::new(),
            live: vec![Live {
                repo: "o/r".into(),
                of: Of::Branch("main".into()),
                run: json!({"id": 7, "name": "Rust", "head_branch": "main"}),
                jobs: vec![waits],
            }],
            unread: Vec::new(),
            at: chrono::DateTime::from_timestamp(T0 + 3600, 0).unwrap(),
        };
        let (cache, s) = (Cache::default(), fleet());
        let who = |_: &str| Some("lead".to_string());
        let ask = || rings((&bin, &cache, &cache), &s, d, &seen, &[], &who);
        std::fs::write(d.join("ci-waits.json"), "{").unwrap();
        assert_eq!(ask().await, []);
        let seen = json!({"told": [], "seen": {"1": {"repo": "o/r", "was_held": false, "queued": at(60)}}});
        std::fs::write(d.join("ci-waits.json"), seen.to_string()).unwrap();
        assert_eq!(ask().await.len(), 1);
        assert_eq!(ask().await, [], "it is written down");
    }
}
