//! #2713: a job whose machine GitHub lost, or never gave, says nothing about the commit. The
//! only proof is GitHub's annotation of that very job: its one failure annotation is, whole, one
//! of [`SENTENCES`]. Any doubt, or no answer, leaves the job as it was: red. The newest run of a
//! workflow gets one re-run of such a job; GitHub's attempt number remembers it.
//!
//! A job that only sums others (`build-macos`, #2916) is lost with them, and is not counted: the
//! re-run of a part runs it again.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::stream::{self, StreamExt};
use serde_json::Value;

use super::{AT_ONCE, Cache, checks, failed, id_of, listed, name_of, recipients, short, told};
use crate::event::MsgSent;
use crate::forge;
use crate::release::{MAC, MAC_PARTS};

const SENTENCES: [&str; 2] = [
    "The hosted runner lost communication with the server. Anything in your workflow that terminates the runner process, starves it for CPU/Memory, or blocks its network access can cause this error.",
    "The job was not acquired by Runner of type hosted even after multiple attempts",
];

/// The newest run of a workflow holds such a job, and no job of it failed for another reason.
#[derive(Clone, Debug, PartialEq)]
pub struct Lost {
    pub workflow: String,
    pub sha: String,
    pub run: u64,
    pub job: String,
    pub id: u64,
    pub then: Then,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Then {
    /// The first attempt, and the run's one such job: run it again.
    Rerun,
    /// Lost on a later attempt: said, and left alone.
    Never,
    /// More than one job of the run: a person runs them again.
    Hand,
}

/// The mark [`mark`] puts on a job, and [`super::judge`] reads: it proves nothing.
pub(super) fn is(job: &Value) -> bool {
    job["lost"] == true
}

fn name(job: &Value) -> &str {
    job["name"].as_str().unwrap_or_default()
}

/// The sum of the Mac parts fails with a lost one. Where a part is lost and none failed for
/// itself, the sum is lost with them.
fn mark_sum(jobs: &mut [Value]) {
    let mut parts = jobs.iter().filter(|j| MAC_PARTS.contains(&name(j)));
    let lost = parts.clone().any(is);
    if !lost || parts.any(|j| failed(j) && !is(j)) {
        return;
    }
    for j in jobs.iter_mut() {
        if MAC.contains(&name(j)) && failed(j) {
            j["lost"] = Value::Bool(true);
            j["sum"] = Value::Bool(true);
        }
    }
}

fn proven(annotations: &Value) -> bool {
    let Some(all) = annotations.as_array() else {
        return false;
    };
    let mut failures = all.iter().filter(|a| a["annotation_level"] == "failure");
    let one = failures.next().and_then(|a| a["message"].as_str());
    // A full page may hold a second one.
    all.len() < 100 && failures.next().is_none() && one.is_some_and(|m| SENTENCES.contains(&m))
}

/// Marks the lost jobs among `jobs` of `runs`, asking GitHub of each job that could be one.
pub(super) async fn mark(
    bin: &str,
    repo: &str,
    cache: &Cache,
    runs: &[Value],
    jobs: &mut BTreeMap<u64, Value>,
) {
    let mut ask = Vec::new();
    for r in runs {
        let run = id_of(r);
        let Some(all) = jobs.get(&run).and_then(listed) else {
            continue;
        };
        for j in all {
            // A job never given a machine ends `cancelled`, and only its run says it failed.
            let could = failed(j) && !crate::merge::never_ran(j)
                || failed(r) && crate::merge::cancelled_unrun(j);
            if let Some(id) = j["id"].as_u64().filter(|_| could) {
                ask.push((run, id));
            }
        }
    }
    let asks: Vec<_> = ask
        .into_iter()
        .map(|(run, id)| async move { (run, id, cache.annotations(bin, repo, id).await) })
        .collect();
    let answers: Vec<_> = stream::iter(asks).buffered(AT_ONCE).collect().await;
    for (run, id, said) in answers {
        if !said.as_ref().is_some_and(proven) {
            continue;
        }
        let all = jobs.get_mut(&run).and_then(|v| v["jobs"].as_array_mut());
        for j in all.into_iter().flatten() {
            if j["id"].as_u64() == Some(id) {
                j["lost"] = Value::Bool(true);
            }
        }
    }
    for run in jobs.values_mut() {
        if let Some(all) = run["jobs"].as_array_mut() {
            mark_sum(all);
        }
    }
}

/// What is owed for the lost jobs: of each workflow's newest run only, since a newer run checks
/// the same changes and a re-run of an older one could push it out of the queue. A run with a
/// job that failed for another reason is left alone: running it again would hide that red
/// for as long as the job takes.
pub(super) fn found(
    runs: &[Value],
    workflows: &BTreeSet<&str>,
    jobs: &BTreeMap<u64, Value>,
) -> Vec<Lost> {
    let mut out = Vec::new();
    for workflow in workflows {
        let Some(r) = runs.iter().find(|r| name_of(r) == *workflow) else {
            continue;
        };
        let Some(all) = jobs.get(&id_of(r)).and_then(listed) else {
            continue;
        };
        let other = |j: &Value| failed(j) && !is(j) && !crate::merge::never_ran(j);
        if !failed(r) || all.iter().any(other) {
            continue;
        }
        let own = |j: &&Value| is(j) && j["sum"] != true;
        let lost: Vec<&Value> = all.iter().filter(own).collect();
        let then = match r["attempt"].as_u64() {
            Some(1) if lost.len() == 1 => Then::Rerun,
            Some(1) => Then::Hand,
            _ => Then::Never,
        };
        out.extend(lost.into_iter().map(|j| Lost {
            workflow: workflow.to_string(),
            sha: r["headSha"].as_str().unwrap_or_default().to_string(),
            run: id_of(r),
            job: name(j).to_string(),
            id: j["id"].as_u64().unwrap_or_default(),
            then,
        }));
    }
    out
}

/// Re-runs what is owed one, and the tells for all of it: one to whoever hears of a red, and
/// none, and no re-run, while the same one is in its mail or in `spooled`.
pub async fn act(
    gh: &str,
    s: &crate::state::State,
    repo: &str,
    branch: &str,
    lost: &[Lost],
    spooled: &[MsgSent],
) -> Vec<MsgSent> {
    let reference = format!("{repo}@{branch}");
    let to = recipients(s, repo);
    let mut out = Vec::new();
    for l in lost {
        let at = format!("run {} job `{}`", l.run, l.job);
        let mark = match l.then {
            Then::Never => format!("{at} is never tested"),
            Then::Rerun | Then::Hand => format!("{at} was lost"),
        };
        let new: Vec<&str> = to
            .iter()
            .copied()
            .filter(|to| !told(s, spooled, to, &reference, &[&mark]))
            .collect();
        // Told to anyone means done: the re-run is not asked for again.
        if new.len() < to.len() || new.is_empty() {
            continue;
        }
        // #3173: the ring said it while the job still ran, so only a start is news.
        let job = (l.run, l.job.as_str());
        let is_said = super::silent::was_told(s, spooled, &reference, job);
        if is_said && l.then != Then::Rerun {
            continue;
        }
        let by_hand = format!("`gh run rerun {} --failed -R {repo}`", l.run);
        let what = format!(
            "{branch}: {mark} by GitHub, at {} of {}; it says nothing about the commit, so no red",
            short(&l.sha),
            l.workflow
        );
        let then = match l.then {
            Then::Never => "it was run before, so it is not started again".into(),
            Then::Hand => format!("more than one job was lost: {by_hand}"),
            Then::Rerun => {
                let via = forge::Via {
                    program: gh,
                    limit: forge::LIMIT,
                };
                match forge::rerun_job(via, repo, &l.id.to_string()).await {
                    Ok(()) => "started again, once".into(),
                    Err(e) => format!("it could not be started again ({e:#}): {by_hand}"),
                }
            }
        };
        let text = format!("{what}; {then}");
        out.extend(
            new.into_iter()
                .map(|to| checks(to, &reference, text.clone())),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::{Ci, read};
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, Known};
    use serde_json::json;

    fn run(conclusion: &str, sha: &str, id: u64, attempt: u64) -> Value {
        json!({"workflowName": "ci", "conclusion": conclusion, "headSha": sha,
               "databaseId": id, "attempt": attempt, "status": "completed"})
    }

    fn job(id: u64, name: &str, conclusion: &str) -> Value {
        // A lost job's running step has no result.
        json!({"id": id, "name": name, "conclusion": conclusion, "runner_name": "r",
               "steps": [{"name": "Run tests", "conclusion": Value::Null}]})
    }

    fn said(messages: &[&str]) -> Value {
        let mut all = vec![json!({"annotation_level": "notice", "message": "queue times"})];
        all.extend(
            messages
                .iter()
                .map(|m| json!({"annotation_level": "failure", "message": m})),
        );
        json!(all)
    }

    /// A `gh` whose answers are files, and which logs each call.
    struct Gh(tempfile::TempDir);

    impl Gh {
        fn new(runs: &[Value]) -> Self {
            let gh = Gh(tempfile::tempdir().unwrap());
            gh.put("push", &json!(runs));
            let dir = gh.0.path().display().to_string();
            crate::write_script(
                &gh.0.path().join("gh"),
                &format!(
                    r#"#!/bin/sh
cd '{dir}'
echo "$*" >>log
case "$*" in
  *"--event push"*) cat push ;;
  *"--event pull_request"*) echo '[{{"workflowName":"ci"}}]' ;;
  "api repos/o/r/branches/main") echo '{{"protection":{{"required_status_checks":{{"contexts":["b"]}}}}}}' ;;
  *"-X POST"*) test ! -e refuse ;;
  *check-runs/*) id=${{2#*check-runs/}}; cat "said-${{id%%/*}}" ;;
  *actions/runs/*/jobs*) id=${{2#*actions/runs/}}; cat "jobs-${{id%%/*}}" ;;
  *) exit 3 ;;
esac
"#
                ),
            );
            gh
        }

        fn put(&self, name: &str, v: &Value) {
            std::fs::write(self.0.path().join(name), v.to_string()).unwrap();
        }

        fn jobs(&self, run: u64, jobs: &[Value]) {
            let v = json!({"total_count": jobs.len(), "jobs": jobs});
            self.put(&format!("jobs-{run}"), &v);
        }

        fn bin(&self) -> String {
            self.0.path().join("gh").display().to_string()
        }

        fn calls(&self, of: &str) -> usize {
            let log = std::fs::read_to_string(self.0.path().join("log")).unwrap_or_default();
            log.lines().filter(|l| l.contains(of)).count()
        }

        async fn read(&self, cache: &Cache) -> Ci {
            read(&self.bin(), "o/r", "main", cache).await.unwrap()
        }
    }

    /// Run 3 failed on its first attempt with the Mac job 31, green before it.
    fn lost_mac(sentence: &str) -> Gh {
        let gh = Gh::new(&[
            run("failure", "cccccccccc", 3, 1),
            run("success", "aaaaaaaaaa", 1, 1),
        ]);
        gh.jobs(3, &[job(31, "mac", "failure"), job(32, "test", "success")]);
        gh.put("said-31", &said(&[sentence]));
        gh
    }

    fn coordinator() -> crate::state::State {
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
        s
    }

    #[test]
    fn only_one_failure_annotation_with_a_whole_sentence_proves_it() {
        for sentence in SENTENCES {
            assert!(proven(&said(&[sentence])), "{sentence}");
            let long = format!("{sentence} Or not.");
            for doubt in [
                said(&[&long]),
                said(&[&sentence[..40]]),
                said(&[sentence, "Process completed with exit code 1."]),
                said(&[sentence, sentence]),
                said(&[]),
                json!({"message": "Not Found"}),
            ] {
                assert!(!proven(&doubt), "{doubt}");
            }
        }
    }

    #[tokio::test]
    async fn a_lost_job_is_no_red_and_is_asked_of_once() {
        for sentence in SENTENCES {
            let gh = lost_mac(sentence);
            let cache = Cache::default();
            let ci = gh.read(&cache).await;
            assert!(ci.red.is_empty() && ci.dropped.is_empty(), "{ci:?}");
            assert_eq!((ci.lost[0].id, ci.lost[0].then), (31, Then::Rerun));
            gh.read(&cache).await;
            assert_eq!(gh.calls("check-runs"), 1);
        }
        // Never given a machine: GitHub ends the job `cancelled` and the run `failure`.
        let gh = lost_mac(SENTENCES[1]);
        let mut never = job(31, "mac", "cancelled");
        never["steps"] = json!([]);
        gh.jobs(3, &[never]);
        let ci = gh.read(&Cache::default()).await;
        assert!(ci.red.is_empty() && ci.dropped.is_empty(), "{ci:?}");
        assert_eq!(ci.lost.len(), 1);
    }

    #[tokio::test]
    async fn doubt_or_no_answer_stays_red_and_no_answer_is_not_kept() {
        let gh = lost_mac("Process completed with exit code 1.");
        let ci = gh.read(&Cache::default()).await;
        assert_eq!((ci.red.len(), ci.lost.len()), (1, 0));

        let gh = lost_mac(SENTENCES[0]);
        std::fs::remove_file(gh.0.path().join("said-31")).unwrap();
        let cache = Cache::default();
        let ci = gh.read(&cache).await;
        assert_eq!((ci.red.len(), ci.lost.len()), (1, 0));
        gh.put("said-31", &said(&[SENTENCES[0]]));
        assert!(gh.read(&cache).await.red.is_empty(), "asked again");
    }

    /// Read within seconds of the job's end: nothing yet, then the sentence.
    #[tokio::test]
    async fn an_answer_with_no_failure_yet_is_asked_again() {
        for early in [said(&[]), json!([])] {
            let gh = lost_mac(SENTENCES[0]);
            gh.put("said-31", &early);
            let cache = Cache::default();
            assert_eq!(gh.read(&cache).await.red.len(), 1, "{early}");
            gh.put("said-31", &said(&[SENTENCES[0]]));
            assert!(gh.read(&cache).await.red.is_empty(), "{early}");
        }
    }

    /// #2916: the sum of the Mac parts fails with a lost part, and the part still gets its re-run.
    #[tokio::test]
    async fn a_sum_of_a_lost_part_is_lost_with_it() {
        let gh = lost_mac(SENTENCES[0]);
        let exit = said(&["Process completed with exit code 1."]);
        let jobs = |other: &str| {
            [
                job(31, "mac-unit", "failure"),
                job(32, "mac-rest", other),
                job(33, "build-macos", "failure"),
            ]
        };
        gh.put("said-32", &exit);
        gh.put("said-33", &exit);
        gh.jobs(3, &jobs("success"));
        let ci = gh.read(&Cache::default()).await;
        assert!(ci.red.is_empty(), "{ci:?}");
        assert_eq!((ci.lost.len(), ci.lost[0].id), (1, 31), "{ci:?}");
        assert_eq!(ci.lost[0].then, Then::Rerun);

        gh.jobs(3, &jobs("failure"));
        let ci = gh.read(&Cache::default()).await;
        assert_eq!(ci.red[0].jobs, ["build-macos", "mac-rest"], "{ci:?}");
        assert!(ci.lost.is_empty(), "{ci:?}");
    }

    #[tokio::test]
    async fn another_failed_job_in_the_run_stays_red_and_nothing_is_run_again() {
        let gh = lost_mac(SENTENCES[0]);
        gh.jobs(3, &[job(31, "mac", "failure"), job(32, "test", "failure")]);
        gh.put("said-32", &said(&["Process completed with exit code 1."]));
        let ci = gh.read(&Cache::default()).await;
        assert_eq!(ci.red[0].jobs, ["test"]);
        assert!(ci.lost.is_empty(), "{ci:?}");
    }

    /// 27 Dec, 16:11: the lost run is not the newest; the newer Mac runs are cancelled or
    /// running.
    #[tokio::test]
    async fn an_older_lost_run_is_no_red_and_is_not_run_again() {
        for (newest, mac) in [("", ""), ("cancelled", "cancelled")] {
            let gh = lost_mac(SENTENCES[0]);
            gh.put(
                "push",
                &json!([
                    run(newest, "eeeeeeeeee", 5, 1),
                    run("failure", "cccccccccc", 3, 1),
                    run("success", "aaaaaaaaaa", 1, 1),
                ]),
            );
            gh.jobs(5, &[job(51, "test", "success"), job(52, "mac", mac)]);
            let ci = gh.read(&Cache::default()).await;
            assert!(ci.red.is_empty() && ci.lost.is_empty(), "{ci:?}");
        }
    }

    #[tokio::test]
    async fn one_rerun_and_a_second_loss_is_said_as_never_tested() {
        let gh = lost_mac(SENTENCES[0]);
        let s = coordinator();
        let ci = gh.read(&Cache::default()).await;
        let first = act(&gh.bin(), &s, "o/r", "main", &ci.lost, &[]).await;
        assert!(first[0].text.contains("started again, once"), "{first:?}");
        let again = act(&gh.bin(), &s, "o/r", "main", &ci.lost, &first).await;
        assert!(again.is_empty());
        assert_eq!(gh.calls("actions/jobs/31/rerun"), 1);

        gh.put("push", &json!([run("failure", "cccccccccc", 3, 2)]));
        let ci = gh.read(&Cache::default()).await;
        assert!(ci.red.is_empty(), "{ci:?}");
        assert_eq!(ci.lost[0].then, Then::Never);
        let second = act(&gh.bin(), &s, "o/r", "main", &ci.lost, &first).await;
        assert!(second[0].text.contains("is never tested"), "{second:?}");
        assert_eq!(gh.calls("-X POST"), 1);
    }

    #[tokio::test]
    async fn two_lost_jobs_or_a_refused_rerun_are_left_to_a_person_with_the_command() {
        let gh = lost_mac(SENTENCES[0]);
        std::fs::write(gh.0.path().join("refuse"), "").unwrap();
        let s = coordinator();
        let ci = gh.read(&Cache::default()).await;
        let refused = act(&gh.bin(), &s, "o/r", "main", &ci.lost, &[]).await;
        let command = "gh run rerun 3 --failed -R o/r";
        assert!(refused[0].text.contains(command), "{refused:?}");

        gh.jobs(3, &[job(31, "mac", "failure"), job(32, "test", "failure")]);
        gh.put("said-32", &said(&[SENTENCES[0]]));
        let ci = gh.read(&Cache::default()).await;
        assert!(ci.red.is_empty(), "{ci:?}");
        let posts = gh.calls("-X POST");
        let two = act(&gh.bin(), &s, "o/r", "main", &ci.lost, &[]).await;
        assert_eq!(two.len(), 2);
        assert!(two[0].text.contains(command), "{two:?}");
        assert_eq!(gh.calls("-X POST"), posts);
    }

    #[tokio::test]
    async fn a_job_the_ring_spoke_of_is_only_told_when_it_starts() {
        let gh = lost_mac(SENTENCES[0]);
        let ci = gh.read(&Cache::default()).await;
        let s = coordinator();
        let ring = "run 3 job `mac` (attempt 1) has lost its machine: and so on";
        let ring = [checks("agent:h/s/root", "o/r@main", ring.into())];
        let never = Lost {
            then: Then::Never,
            ..ci.lost[0].clone()
        };
        let hand = Lost {
            then: Then::Hand,
            ..never.clone()
        };
        let both = [never, hand];
        assert_eq!(act(&gh.bin(), &s, "o/r", "main", &both, &ring).await, []);
        let slow = "run 3 job `mac` (attempt 1) is slower than usual: and so on";
        let slow = [checks("agent:h/s/root", "o/r@main", slow.into())];
        // A guess holds back no proof, also when it was told at an earlier attempt.
        for l in both.chunks(1) {
            let said = act(&gh.bin(), &s, "o/r", "main", l, &slow).await;
            assert_eq!(said, act(&gh.bin(), &s, "o/r", "main", l, &[]).await);
            let words = match l[0].then {
                Then::Never => "is never tested",
                _ => "gh run rerun 3 --failed",
            };
            assert!(said[0].text.contains(words), "{said:?}");
        }
        assert_eq!(
            act(&gh.bin(), &s, "o/r", "main", &both[..1], &[])
                .await
                .len(),
            1
        );
        let started = act(&gh.bin(), &s, "o/r", "main", &ci.lost, &ring).await;
        assert!(started[0].text.ends_with("started again, once"));
        assert_eq!(gh.calls("POST"), 1);
    }
}
