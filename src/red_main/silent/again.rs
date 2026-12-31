//! #3173: ends a run in which only a lost job is left, and starts that job again, once for each
//! job and head. GitHub starts no job of a run that still goes on, and can end only whole runs, so
//! a run with a healthy job in it is waited for. [`may`] is the one place that allows it.
//!
//! What was begun is in a file of the machine ([`Book`]), written before GitHub is asked: a host
//! that stops in between goes on from there. GitHub's attempt number tells of anyone else's new
//! start, which counts as the one.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::*;

/// Where one lost job is on its way to a new start.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    /// Another job of the run still works.
    Waits,
    /// GitHub was asked to end the run.
    Ending,
    /// The one new start is used.
    Started,
    /// Somebody else has it now, or a person is asked.
    Left,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Move {
    Wait,
    End,
    Start,
    Leave,
}

/// The one table; `None` where the move is not allowed.
fn next(from: Option<Stage>, on: Move) -> Option<Stage> {
    use Stage::{Ending, Left, Started, Waits};
    match (from, on) {
        (None | Some(Waits), Move::Wait) => Some(Waits),
        // Again from `Ending`: the host may have stopped before it asked.
        (None | Some(Waits | Ending), Move::End) => Some(Ending),
        (Some(Waits | Ending), Move::Start) => Some(Started),
        (None | Some(Waits | Ending), Move::Leave) => Some(Left),
        _ => None,
    }
}

/// A run asked to end is over within 5 minutes, says GitHub; after this a person is asked.
const ENDS: chrono::Duration = chrono::Duration::minutes(20);
/// GitHub starts no job of a run older than this again.
const KEPT: chrono::Duration = chrono::Duration::days(30);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    job: Silent,
    stage: Stage,
    at: DateTime<Utc>,
}

/// The lost jobs this machine has to do with, in `ci-lost.json`.
pub struct Book {
    path: PathBuf,
    entries: Vec<Entry>,
}

impl Book {
    /// `Err` for a file that cannot be read: what was started is then not known.
    pub fn load(path: PathBuf) -> Result<Book> {
        let mut entries: Vec<Entry> = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).with_context(|| path.display().to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).with_context(|| path.display().to_string()),
        };
        entries.retain(|e| Utc::now() - e.at < KEPT);
        Ok(Book { path, entries })
    }

    fn of(&self, job: &Silent) -> Option<&Entry> {
        self.entries.iter().find(|e| e.job.is_same_work(job))
    }

    /// Whether all that is red at `pr`'s head is a lost job that this goes on with: the job, what
    /// was cancelled with its run, and the sum of the Mac parts. No word of it to the PR's agent:
    /// one of a head is not sent twice, and the job's real end is still to come.
    pub fn is_on(&self, repo: &str, pr: &OpenPr) -> bool {
        let open = self.entries.iter().find(|e| {
            matches!(e.stage, Stage::Waits | Stage::Ending)
                && e.job.repo.eq_ignore_ascii_case(repo)
                && e.job.head == pr.head
                && matches!(e.job.of, Of::Pr { number, .. } if number == pr.number)
        });
        open.is_some_and(|e| {
            let is_of_it = |c: &forge::Check| {
                let name = c.name.as_deref().unwrap_or_default();
                name == e.job.job || is_sum(name) || c.conclusion.as_deref() == Some("CANCELLED")
            };
            let red = |c: &&forge::Check| c.failed();
            pr.checks.iter().flatten().filter(red).all(is_of_it)
        })
    }

    /// Makes the move and writes it down; `Err` when it is not allowed or not on disk, and then
    /// nothing may be asked of GitHub. A job of another run or attempt than the entry's is late.
    fn step(&mut self, job: &Silent, on: Move) -> Result<()> {
        let old = self.of(job);
        let is_late = old.is_some_and(|e| (e.job.run, e.job.attempt) != (job.run, job.attempt));
        let stage = next(old.map(|e| e.stage), on)
            .filter(|_| !is_late)
            .with_context(|| format!("no {on:?} from {:?}", old.map(|e| e.stage)))?;
        // The time of a stage is that of its beginning.
        let at = old.filter(|e| e.stage == stage).map(|e| e.at);
        let entry = Entry {
            job: job.clone(),
            stage,
            at: at.unwrap_or_else(Utc::now),
        };
        let mut entries = self.entries.clone();
        entries.retain(|e| !e.job.is_same_work(job));
        entries.push(entry);
        self.write(entries)
    }

    /// The work is not wanted any more, and nothing was started.
    fn drop(&mut self, job: &Silent) -> Result<()> {
        let mut entries = self.entries.clone();
        entries.retain(|e| !e.job.is_same_work(job));
        self.write(entries)
    }

    fn write(&mut self, entries: Vec<Entry>) -> Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&entries)?)?;
        std::fs::File::open(&tmp)?.sync_all()?;
        std::fs::rename(&tmp, &self.path).with_context(|| self.path.display().to_string())?;
        self.entries = entries;
        Ok(())
    }
}

impl Silent {
    /// The same job at the same head, in whichever run: it is started again once.
    fn is_same_work(&self, other: &Silent) -> bool {
        self.repo.eq_ignore_ascii_case(&other.repo)
            && (&self.head, &self.job) == (&other.head, &other.job)
    }
}

/// Whether the fleet may end this run and start its job again; `Err` says why not. The repository
/// has a gate, and the run is the default branch's or of a pull request an agent here holds.
async fn may(gh: &str, s: &State, dir: &Path, job: &Silent) -> Result<(), String> {
    if job.attempt > 1 {
        return Err("it was started again before".into());
    }
    let base = match &job.of {
        Of::Branch(branch) => branch,
        Of::Pr { branch, base, .. } => {
            if crate::tick::on_branch(s, &job.repo, branch).is_none() {
                return Err("no agent of this fleet holds the pull request".into());
            }
            base
        }
    };
    let gate = async {
        let machine = crate::merge::machine_config(Some(dir), &job.repo)?;
        let config = crate::merge::config(gh, &job.repo, base, &machine).await?;
        anyhow::Ok(config.gate.is_some())
    };
    match gate.await {
        Ok(true) => Ok(()),
        Ok(false) => Err("the repository has no merge gate".into()),
        Err(e) => Err(format!("whether it may is not known: {e:#}")),
    }
}

/// Why the job is not started when a newer run of the same workflow is on the branch: in the older
/// one it could push the newer one out of the queue. So no command to do it by hand either.
async fn newer(gh: &str, job: &Silent) -> Result<Option<String>> {
    let (Of::Branch(branch) | Of::Pr { branch, .. }) = &job.of;
    let runs = forge::runs_on(gh, &job.repo, branch).await?;
    let id = |r: &Value| r["id"].as_u64().unwrap_or_default();
    let ours = runs.iter().find(|r| id(r) == job.run);
    let ours = ours.context("the run is not listed")?;
    let same = |r: &&Value| ["workflow_id", "event"].iter().all(|k| r[k] == ours[k]);
    let newest = runs.iter().filter(same).map(id).max();
    Ok(newest
        .filter(|n| *n > job.run)
        .map(|n| format!("It is not started again: run {n} of the same workflow is newer")))
}

/// What is done about each of `found`, as its tell says it; nothing for one that is over by now.
pub async fn act(
    gh: &str,
    s: &State,
    dir: &Path,
    book: Result<&mut Book, &str>,
    found: Vec<Silent>,
) -> Vec<(Silent, String)> {
    let mut out = Vec::new();
    let mut book = book;
    for f in &found {
        let then = match &mut book {
            Ok(book) => one(gh, s, dir, book, f, &found).await,
            Err(why) => Some(f.by_hand(why)),
        };
        out.extend(then.map(|then| (f.clone(), then)));
    }
    out
}

async fn one(
    gh: &str,
    s: &State,
    dir: &Path,
    book: &mut Book,
    f: &Silent,
    found: &[Silent],
) -> Option<String> {
    let is_known = |e: &&Entry| {
        (e.job.run, e.job.attempt) != (f.run, f.attempt)
            || matches!(e.stage, Stage::Started | Stage::Left)
    };
    if book.of(f).filter(is_known).is_some() {
        return Some(f.by_hand("it does so once for each job and commit"));
    }
    if f.is_action {
        return Some(
            f.by_hand("the step is an action of the repository, where its limit may not be kept"),
        );
    }
    if found
        .iter()
        .filter(|o| (&o.repo, o.run) == (&f.repo, f.run))
        .count()
        > 1
    {
        return Some(f.by_hand("more than one job of the run is lost"));
    }
    if let Err(why) = may(gh, s, dir, f).await {
        return Some(f.by_hand(&why));
    }
    match newer(gh, f).await {
        Ok(None) => {}
        Ok(why) => return why,
        Err(e) => return Some(f.by_hand(&format!("its runs are not known: {e:#}"))),
    }
    // Once more, right before: a job may have begun, and the step may have ended.
    let jobs = forge::run_jobs(gh, &f.repo, f.run).await.ok()?;
    let jobs = listed(&jobs)?;
    let is_left = |j: &&Value| j["status"] != "completed" && j["id"] != f.id;
    let others: Vec<&str> = jobs
        .iter()
        .filter(is_left)
        .map(|j| text(j, "name"))
        .collect();
    let mine = jobs.iter().find(|j| j["id"] == f.id)?;
    if !f.stands_in(mine) {
        return None;
    }
    if !others.is_empty() {
        return Some(match book.step(f, Move::Wait) {
            Ok(()) => format!(
                "The fleet starts it again, once, when `{}` is through",
                others.join("`, `")
            ),
            Err(e) => f.by_hand(&format!("it cannot be written down: {e:#}")),
        });
    }
    let is_asked = book.of(f).is_some_and(|e| e.stage == Stage::Ending);
    if let Err(e) = book.step(f, Move::End) {
        return Some(f.by_hand(&format!("it cannot be written down: {e:#}")));
    }
    match forge::cancel_run(gh, &f.repo, f.run).await {
        // Asked a tick ago too, and GitHub may refuse what it is doing already: `go_on` starts
        // the job, or gives up after `ENDS`.
        Err(e) if !is_asked => {
            let _ = book.step(f, Move::Leave);
            Some(f.by_hand(&format!("the run could not be ended: {e:#}")))
        }
        _ => Some("No other job of the run works, so the fleet has ended it, and starts this job again, once, as soon as GitHub says the run is over".into()),
    }
}

/// Goes on with what was begun: starts the job of each run that is over. `lists` are the open pull
/// requests. The tells say how it went.
pub async fn go_on(
    gh: &str,
    s: &State,
    dir: &Path,
    book: &mut Book,
    lists: &[(&str, &[OpenPr])],
) -> Vec<MsgSent> {
    let mut out = Vec::new();
    let open = |e: &&Entry| matches!(e.stage, Stage::Waits | Stage::Ending);
    let begun: Vec<Entry> = book.entries.iter().filter(open).cloned().collect();
    for e in begun {
        let f = &e.job;
        let said = match over(gh, s, dir, &e, lists).await {
            Ok(Next::Not) => continue,
            Ok(Next::Drop) => {
                let _ = book.drop(f);
                continue;
            }
            Ok(Next::Leave(why)) => {
                let _ = book.step(f, Move::Leave);
                match why {
                    Some(why) => why,
                    None => continue,
                }
            }
            Ok(Next::Start) => {
                let via = forge::Via {
                    program: gh,
                    limit: forge::LIMIT,
                };
                // Not written before: a start that is not in the file has a newer attempt.
                match forge::rerun_job(via, &f.repo, &f.id.to_string()).await {
                    Ok(()) => {
                        if let Err(e) = book.step(f, Move::Start) {
                            eprintln!("agent-fleet: tick: {}: not written: {e:#}", f.job);
                        }
                        "It is started again, once".to_string()
                    }
                    Err(e) => {
                        let _ = book.step(f, Move::Leave);
                        f.by_hand(&format!("GitHub did not start it: {e:#}"))
                    }
                }
            }
            Err(e) => {
                eprintln!(
                    "agent-fleet: tick: run {} of {} unknown: {e:#}",
                    f.run, f.repo
                );
                continue;
            }
        };
        let text = format!(
            "run {} job `{}`, whose machine was lost: {said}",
            f.run, f.job
        );
        let reference = f.reference();
        out.extend(
            f.to(s)
                .iter()
                .map(|to| checks(to, &reference, text.clone())),
        );
    }
    out
}

enum Next {
    /// The run goes on, or is not known to be over.
    Not,
    Start,
    /// With what is told. `None` only where somebody else has the job already, or its result is
    /// told as any other is: elsewhere the ring's promise would end in silence.
    Leave(Option<String>),
    /// The pull request ended or has a new head.
    Drop,
}

async fn over(
    gh: &str,
    s: &State,
    dir: &Path,
    e: &Entry,
    lists: &[(&str, &[OpenPr])],
) -> Result<Next> {
    let f = &e.job;
    let run = forge::run_now(gh, &f.repo, f.run).await?;
    if run["run_attempt"].as_u64() != Some(f.attempt) {
        return Ok(Next::Leave(None));
    }
    if run["status"] != "completed" {
        let is_stuck = e.stage == Stage::Ending && Utc::now() - e.at > ENDS;
        return Ok(if is_stuck {
            Next::Leave(Some(f.by_hand("GitHub has not ended the run")))
        } else {
            Next::Not
        });
    }
    if let Of::Pr { number, .. } = &f.of {
        let Some((_, prs)) = lists.iter().find(|(r, _)| r.eq_ignore_ascii_case(&f.repo)) else {
            return Ok(Next::Not);
        };
        if !prs.iter().any(|p| p.number == *number && p.head == f.head) {
            return Ok(Next::Drop);
        }
    }
    let jobs = forge::run_jobs(gh, &f.repo, f.run).await?;
    let jobs = listed(&jobs).context("not all jobs are listed")?;
    let mine = jobs.iter().find(|j| j["id"] == f.id);
    let mine = mine.context("the job is not listed")?;
    let steps = mine["steps"].as_array().into_iter().flatten();
    let step = steps.into_iter().find(|s| s["number"] == f.number);
    // It has a result after all: a red test stays red.
    let has_result =
        step.is_none_or(|s| matches!(s["conclusion"].as_str(), Some("success" | "failure")));
    let ended = match e.stage {
        // GitHub gave it up by itself. Cancelled, somebody ended the run, and has a reason.
        Stage::Waits => mine["conclusion"] == "failure",
        _ => matches!(mine["conclusion"].as_str(), Some("cancelled" | "failure")),
    };
    if has_result {
        return Ok(Next::Leave(None));
    }
    // Before the cancelled ones: the newer run may be what cancelled this one.
    if let Some(why) = newer(gh, f).await? {
        return Ok(Next::Leave(Some(why)));
    }
    if !ended {
        return Ok(Next::Leave(None));
    }
    // On the default branch a new attempt would hide the other job's red while it runs.
    let is_red = |j: &Value| j["id"] != f.id && j["conclusion"] == "failure";
    if matches!(f.of, Of::Branch(_)) && jobs.iter().any(|j| is_red(j) && !is_sum(text(j, "name"))) {
        let why = f.by_hand("another job of the run is red");
        return Ok(Next::Leave(Some(why)));
    }
    Ok(match may(gh, s, dir, f).await {
        Ok(()) => Next::Start,
        Err(why) => Next::Leave(Some(f.by_hand(&why))),
    })
}

/// A job that only sums the Mac parts: it is red because of the lost one.
fn is_sum(name: &str) -> bool {
    crate::release::MAC.contains(&name) && !crate::release::MAC_PARTS.contains(&name)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::tests::{FILE, Gh, HEAD, LINT, fleet, job, rest};
    use super::*;

    /// Run 7 with these jobs, over or not, at its first attempt, and the newest one.
    fn lost(jobs: &[Value]) -> Gh {
        let gh = Gh::new("08:22:00");
        gh.jobs("jobs", jobs);
        gh.put("runs", &runs(&[7]));
        gh.put("run", &run("in_progress", 1));
        gh
    }

    fn runs(ids: &[u64]) -> String {
        let of = |id: &u64| json!({"id": id, "workflow_id": 3, "event": "pull_request"});
        json!({"workflow_runs": ids.iter().map(of).collect::<Vec<_>>()}).to_string()
    }

    fn run(status: &str, attempt: u64) -> String {
        json!({"id": 7, "status": status, "run_attempt": attempt}).to_string()
    }

    /// `mac-rest` when its run is over: its running step has no result.
    fn ended(conclusion: &str, step: Value) -> Value {
        let mut j = rest(LINT, "07:54:16");
        (j["status"], j["conclusion"]) = (json!("completed"), json!(conclusion));
        j["steps"][2]["conclusion"] = step;
        j
    }

    fn bin(gh: &Gh) -> String {
        gh.0.path().join("gh").display().to_string()
    }

    /// As a host that just started: what was begun is read from the disk.
    fn book(gh: &Gh) -> Book {
        Book::load(gh.0.path().join("ci-lost.json")).unwrap()
    }

    fn stage(gh: &Gh) -> Vec<Stage> {
        book(gh).entries.iter().map(|e| e.stage).collect()
    }

    async fn acts(gh: &Gh, s: &State, found: Vec<Silent>) -> Vec<String> {
        let did = act(&bin(gh), s, gh.0.path(), Ok(&mut book(gh)), found).await;
        did.into_iter().map(|(_, then)| then).collect()
    }

    async fn goes_on(gh: &Gh, s: &State, head: &str) -> Vec<MsgSent> {
        let pr = json!({"number": 3153, "title": "t", "headRefName": "names", "isDraft": true,
                        "url": "u", "headRefOid": head});
        let prs = [serde_json::from_value(pr).unwrap()];
        go_on(&bin(gh), s, gh.0.path(), &mut book(gh), &[("o/r", &prs)]).await
    }

    #[test]
    fn the_table_lists_every_move() {
        use Stage::{Ending, Left, Started, Waits};
        let all = [None, Some(Waits), Some(Ending), Some(Started), Some(Left)];
        for (on, to) in [
            (Move::Wait, [Some(Waits), Some(Waits), None, None, None]),
            (
                Move::End,
                [Some(Ending), Some(Ending), Some(Ending), None, None],
            ),
            (
                Move::Start,
                [None, Some(Started), Some(Started), None, None],
            ),
            (
                Move::Leave,
                [Some(Left), Some(Left), Some(Left), None, None],
            ),
        ] {
            assert_eq!(all.map(|from| next(from, on)), to, "{on:?}");
        }
    }

    #[tokio::test]
    async fn the_healthy_job_is_waited_for_then_the_run_is_ended_and_the_lost_job_started_once() {
        let s = fleet();
        let gh = lost(&[
            rest(LINT, "07:54:16"),
            job(52, "mac-unit", "in_progress", &[]),
        ]);
        let found = gh.look().await;
        assert_eq!(
            acts(&gh, &s, found).await,
            ["The fleet starts it again, once, when `mac-unit` is through"]
        );
        assert_eq!(goes_on(&gh, &s, HEAD).await, []);
        assert_eq!((stage(&gh), gh.calls("POST")), (vec![Stage::Waits], 0));

        gh.jobs(
            "jobs",
            &[
                rest(LINT, "07:54:16"),
                job(52, "mac-unit", "completed", &[]),
            ],
        );
        let found = gh.look().await;
        let said = acts(&gh, &s, found.clone()).await;
        assert!(said[0].contains("the fleet has ended it"), "{said:?}");
        assert_eq!(gh.calls("-X POST repos/o/r/actions/runs/7/cancel"), 1);
        assert_eq!(goes_on(&gh, &s, HEAD).await, [], "it is not over");
        assert_eq!(stage(&gh), [Stage::Ending]);

        gh.put("run", &run("completed", 1));
        gh.jobs("jobs", &[ended("cancelled", json!("cancelled"))]);
        let sent = goes_on(&gh, &s, HEAD).await;
        let to: Vec<&str> = sent.iter().map(|m| &*m.to).collect();
        assert_eq!(to, ["agent:h/s/w", "agent:h/s/lead"]);
        assert_eq!(
            sent[0].text,
            "run 7 job `mac-rest`, whose machine was lost: It is started again, once"
        );
        assert_eq!(gh.calls("-X POST repos/o/r/actions/jobs/51/rerun"), 1);
        assert_eq!(goes_on(&gh, &s, HEAD).await, []);
        assert_eq!((stage(&gh), gh.calls("POST")), (vec![Stage::Started], 2));

        // Lost again, at the next attempt or in another run at this head: only told.
        for (run, attempt) in [(7, 2), (8, 1)] {
            let again = Silent {
                run,
                attempt,
                ..found[0].clone()
            };
            let said = acts(&gh, &s, vec![again]).await;
            assert!(said[0].contains("once for each job and commit"), "{said:?}");
        }
        assert_eq!(gh.calls("POST"), 2);
    }

    #[tokio::test]
    async fn where_the_fleet_may_not_it_only_tells() {
        let s = fleet();
        let gh = lost(&[rest(LINT, "07:54:16")]);
        let f = gh.look().await.remove(0);
        let attempt = Silent {
            attempt: 2,
            ..f.clone()
        };
        let action = Silent {
            is_action: true,
            ..f.clone()
        };
        let second = Silent {
            id: 52,
            job: "mac-unit".into(),
            ..f.clone()
        };
        for (s, found, why) in [
            (
                &State::default(),
                vec![f.clone()],
                "no agent of this fleet holds",
            ),
            (&s, vec![attempt], "started again before"),
            (&s, vec![action], "an action of the repository"),
            (&s, vec![f.clone(), second], "more than one job"),
        ] {
            let said = acts(&gh, s, found).await;
            assert!(said[0].contains(why), "{said:?}");
        }
        gh.put("runs", &runs(&[9, 7]));
        assert_eq!(
            acts(&gh, &s, vec![f.clone()]).await,
            ["It is not started again: run 9 of the same workflow is newer"]
        );
        gh.put("runs", &runs(&[7]));
        gh.put("toml", "");
        assert!(acts(&gh, &s, vec![f.clone()]).await[0].contains("no merge gate"));
        gh.put("toml", "[merge]\ngate = \"true\"\n");
        // What was done before is not known.
        gh.put("ci-lost.json", "{");
        assert!(Book::load(gh.0.path().join("ci-lost.json")).is_err());
        let said = act(&bin(&gh), &s, gh.0.path(), Err("not known"), vec![f]).await;
        assert!(said[0].1.contains("(not known)"));
        assert_eq!(gh.calls("POST"), 0);
    }

    #[tokio::test]
    async fn a_step_of_the_repositorys_own_action_is_marked() {
        let gh = lost(&[rest("Run ./.github/actions/rust-cache", "07:54:16")]);
        gh.put(
            "file",
            &FILE.replace("- name: Run tests", "- uses: ./.github/actions/rust-cache"),
        );
        gh.at("08:40:00", 4000);
        assert!(gh.look().await[0].is_action);
    }

    #[tokio::test]
    async fn right_before_it_ends_a_run_it_looks_once_more() {
        let s = fleet();
        let gh = lost(&[rest(LINT, "07:54:16")]);
        let found = gh.look().await;
        gh.jobs(
            "later",
            &[rest(LINT, "07:54:16"), job(53, "sum", "queued", &[])],
        );
        assert!(acts(&gh, &s, found.clone()).await[0].contains("when `sum` is through"));
        gh.jobs("later", &[ended("success", json!("success"))]);
        assert_eq!(acts(&gh, &s, found).await, [""; 0]);
        assert_eq!(gh.calls("POST"), 0);
    }

    #[tokio::test]
    async fn a_refusal_of_github_is_told_and_not_tried_again() {
        let s = fleet();
        let gh = lost(&[rest(LINT, "07:54:16")]);
        gh.put("refuse", "");
        let found = gh.look().await;
        let said = acts(&gh, &s, found.clone()).await;
        assert!(said[0].contains("the run could not be ended"), "{said:?}");
        assert_eq!(stage(&gh), [Stage::Left]);
        acts(&gh, &s, found).await;
        goes_on(&gh, &s, HEAD).await;
        assert_eq!(gh.calls("POST"), 1);
    }

    #[tokio::test]
    async fn a_second_cancel_that_is_refused_changes_nothing() {
        let s = fleet();
        let gh = lost(&[rest(LINT, "07:54:16")]);
        let found = gh.look().await;
        let first = acts(&gh, &s, found.clone()).await;
        let begun = book(&gh).entries;
        // The next tick: GitHub still ends the run, and refuses to be asked again.
        gh.put("refuse", "");
        assert_eq!(
            acts(&gh, &s, found).await,
            first,
            "no other word, so no second tell"
        );
        assert_eq!(gh.calls("/cancel"), 2);
        assert_eq!(book(&gh).entries, begun, "nor a new time");
        std::fs::remove_file(gh.0.path().join("refuse")).unwrap();
        gh.put("run", &run("completed", 1));
        gh.jobs("jobs", &[ended("cancelled", Value::Null)]);
        goes_on(&gh, &s, HEAD).await;
        assert_eq!(gh.calls("/rerun"), 1);
        assert_eq!(stage(&gh), [Stage::Started]);
    }

    #[tokio::test]
    async fn a_newer_run_by_then_is_told_once_without_the_command() {
        let s = fleet();
        for (of, conclusion, to) in [
            (None, "cancelled", vec!["agent:h/s/w", "agent:h/s/lead"]),
            (Some(Of::Branch("main".into())), "failure", vec![]),
        ] {
            let gh = lost(&[
                rest(LINT, "07:54:16"),
                job(52, "mac-unit", "in_progress", &[]),
            ]);
            let mut f = gh.look().await.remove(0);
            f.of = of.unwrap_or(f.of);
            let said = acts(&gh, &s, vec![f.clone()]).await;
            assert!(said[0].contains("when `mac-unit` is through"), "{said:?}");
            gh.put("runs", &runs(&[9, 7]));
            gh.put("run", &run("completed", 1));
            gh.jobs("jobs", &[ended(conclusion, Value::Null)]);
            let sent = goes_on(&gh, &s, HEAD).await;
            assert!(!sent.is_empty());
            if !to.is_empty() {
                assert_eq!(sent.iter().map(|m| &*m.to).collect::<Vec<_>>(), to);
            }
            for m in &sent {
                assert_eq!(
                    m.text,
                    "run 7 job `mac-rest`, whose machine was lost: It is not started again: run 9 of the same workflow is newer"
                );
            }
            assert_eq!(goes_on(&gh, &s, HEAD).await, []);
            assert_eq!((stage(&gh), gh.calls("POST")), (vec![Stage::Left], 0));
        }
    }

    #[tokio::test]
    async fn a_run_not_over_after_twenty_minutes_is_left_to_a_person() {
        let s = fleet();
        let gh = lost(&[rest(LINT, "07:54:16")]);
        let f = gh.look().await.remove(0);
        for (stage_now, minutes, told) in
            [(Move::End, 19, 0), (Move::Wait, 60, 0), (Move::End, 21, 2)]
        {
            gh.put("ci-lost.json", "[]");
            let mut b = book(&gh);
            b.step(&f, stage_now).unwrap();
            let mut entries = b.entries.clone();
            entries[0].at -= chrono::Duration::minutes(minutes);
            b.write(entries).unwrap();
            let sent = goes_on(&gh, &s, HEAD).await;
            assert_eq!(sent.len(), told, "{stage_now:?} {minutes}");
            if told > 0 {
                assert!(sent[0].text.contains("GitHub has not ended the run"));
                assert_eq!(stage(&gh), [Stage::Left]);
            }
        }
        assert_eq!(gh.calls("POST"), 0);
    }

    /// Each has its own record, and only GitHub tells them of each other.
    #[tokio::test]
    async fn of_two_fleets_on_one_repository_one_starts_the_job() {
        let s = fleet();
        for second_asked in [false, true] {
            let gh = lost(&[rest(LINT, "07:54:16")]);
            let mut f = gh.look().await.remove(0);
            f.of = Of::Branch("main".into());
            let theirs = tempfile::tempdir().unwrap();
            let theirs = || Book::load(theirs.path().join("ci-lost.json")).unwrap();
            acts(&gh, &s, vec![f.clone()]).await;
            let on = if second_asked { Move::End } else { Move::Wait };
            theirs().step(&f, on).unwrap();
            gh.put("run", &run("completed", 1));
            gh.jobs("jobs", &[ended("cancelled", Value::Null)]);
            // One that only waited sees a run that somebody else cancelled.
            if !second_asked {
                let sent = go_on(&bin(&gh), &s, gh.0.path(), &mut theirs(), &[("o/r", &[])]).await;
                assert_eq!((sent, gh.calls("/rerun")), (vec![], 0));
            }
            goes_on(&gh, &s, HEAD).await;
            // One that asked too, and comes later, sees the new attempt.
            gh.put("run", &run("in_progress", 2));
            let sent = go_on(&bin(&gh), &s, gh.0.path(), &mut theirs(), &[("o/r", &[])]).await;
            assert_eq!((sent, gh.calls("/rerun")), (vec![], 1));
        }
    }

    #[tokio::test]
    async fn of_a_run_that_is_over_only_a_job_with_no_result_is_started() {
        let s = fleet();
        let given_up = ended("failure", Value::Null);
        for (stage_now, attempt, head, mine, starts) in [
            // GitHub gave it up by itself while another job was waited for.
            (Move::Wait, 1, HEAD, given_up.clone(), 1),
            (Move::End, 1, HEAD, ended("cancelled", Value::Null), 1),
            // Somebody else ended the run, or started it again; a new head; a red test.
            (Move::Wait, 1, HEAD, ended("cancelled", Value::Null), 0),
            (Move::End, 2, HEAD, given_up.clone(), 0),
            (Move::End, 1, "new", given_up.clone(), 0),
            (Move::End, 1, HEAD, ended("failure", json!("failure")), 0),
        ] {
            let gh = lost(&[rest(LINT, "07:54:16")]);
            let f = gh.look().await.remove(0);
            book(&gh).step(&f, stage_now).unwrap();
            gh.put("run", &run("completed", attempt));
            gh.jobs("jobs", std::slice::from_ref(&mine));
            let sent = goes_on(&gh, &s, head).await;
            let case = format!("{stage_now:?} {attempt} {head} {mine}");
            assert_eq!(gh.calls("/rerun"), starts, "{case}");
            assert_eq!(sent.len(), 2 * starts, "{case}");
            let done = !stage(&gh)
                .iter()
                .any(|s| matches!(s, Stage::Waits | Stage::Ending));
            assert!(done, "{case}");
        }
    }

    #[tokio::test]
    async fn no_red_is_told_of_the_job_it_goes_on_with_and_every_other_is() {
        let gh = lost(&[rest(LINT, "07:54:16")]);
        let f = gh.look().await.remove(0);
        let pr = |head: &str, checks: &[(&str, &str)]| -> OpenPr {
            let checks: Vec<Value> = checks
                .iter()
                .map(|(n, c)| json!({"name": n, "status": "COMPLETED", "conclusion": c}))
                .collect();
            let pr = json!({"number": 3153, "title": "t", "headRefName": "names", "isDraft": true,
                            "url": "u", "headRefOid": head, "statusCheckRollup": checks});
            serde_json::from_value(pr).unwrap()
        };
        let ended = [
            ("mac-rest", "CANCELLED"),
            ("after", "CANCELLED"),
            ("test", "SUCCESS"),
        ];
        let given_up = [("mac-rest", "FAILURE"), ("build-macos", "FAILURE")];
        let red = [("mac-rest", "CANCELLED"), ("test", "FAILURE")];
        assert!(!book(&gh).is_on("o/r", &pr(HEAD, &ended)), "nothing begun");
        book(&gh).step(&f, Move::End).unwrap();
        assert!(book(&gh).is_on("o/r", &pr(HEAD, &ended)));
        assert!(book(&gh).is_on("o/r", &pr(HEAD, &given_up)));
        assert!(!book(&gh).is_on("o/r", &pr(HEAD, &red)));
        assert!(!book(&gh).is_on("o/r", &pr("new", &ended)));
        book(&gh).step(&f, Move::Leave).unwrap();
        assert!(
            !book(&gh).is_on("o/r", &pr(HEAD, &ended)),
            "a person has it now"
        );
    }

    #[tokio::test]
    async fn another_jobs_red_on_the_default_branch_is_not_hidden() {
        let s = fleet();
        let red = |name: &str| {
            let mut j = job(54, name, "completed", &[]);
            j["conclusion"] = json!("failure");
            j
        };
        for (other, starts) in [("clippy", 0), ("build-macos", 1)] {
            let gh = lost(&[rest(LINT, "07:54:16")]);
            let mut f = gh.look().await.remove(0);
            f.of = Of::Branch("main".into());
            book(&gh).step(&f, Move::End).unwrap();
            gh.put("run", &run("completed", 1));
            gh.jobs("jobs", &[ended("cancelled", Value::Null), red(other)]);
            let sent = goes_on(&gh, &s, HEAD).await;
            assert_eq!(sent[0].reference, "o/r@main");
            assert_eq!(gh.calls("/rerun"), starts, "{other}");
        }
    }
}
