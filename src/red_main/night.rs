//! A red night (#2254): the scheduled runs of a gated repository's default branch. The leads are
//! told; nothing here holds a merge, for `agent-fleet merge` reads push runs only.

use super::{Cache, checks, failed, id_of, listed, lost, name_of, no_job_failed, short, tells};
use crate::event::MsgSent;
use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Runs in a row without a green or a red answer that are said once.
const DARK: usize = 3;

/// What a night has to say.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum What {
    Failed,
    /// No job of the last runs got a step: refused for billing, or no runner for them.
    NoStart,
    /// The last runs answered nothing, though one of them started.
    Dark,
    /// GitHub lost or never gave the machine of the newest one, and nothing of it passed.
    Untested,
}

/// A scheduled workflow with something to say since its last green run.
#[derive(Debug, PartialEq)]
pub struct Night {
    pub workflow: String,
    /// GitHub's id of the workflow of `run`; 0 when the list did not say.
    pub workflow_id: u64,
    /// The newest failed run, or the newest without an answer.
    pub run: u64,
    /// The day `run` was made, `2026-12-15`; empty when the list did not say.
    pub day: String,
    /// The oldest run since the last green one; of a workflow that does not start, the oldest of
    /// that row of runs. 0 for a silence older than the list: where it began is not known.
    pub first_run: u64,
    pub sha: String,
    /// The last green run, scheduled or started by hand; `None` when none is listed.
    pub green: Option<u64>,
    pub what: What,
}

/// Whether no job of a run got a step, of `all` its jobs. A run with no jobs at all is not one: its
/// workflow file is broken.
fn unstarted(all: &[Value]) -> bool {
    !all.is_empty()
        && all.iter().all(|j| {
            j["steps"].as_array().is_some_and(Vec::is_empty) && j["conclusion"] != "success"
        })
}

/// What the nights say. A run whose jobs were not read goes to `unread`: it is unknown, neither red
/// nor over, and nothing is said of its workflow this time (#3275).
pub(super) async fn read(
    bin: &str,
    repo: &str,
    branch: &str,
    cache: &Cache,
    unread: &mut Vec<String>,
) -> Result<Vec<Night>> {
    let fields =
        "workflowName,workflowDatabaseId,conclusion,status,attempt,headSha,databaseId,createdAt";
    let list =
        |event| crate::forge::runs_started_by(bin, repo, branch, event, fields, super::LISTED);
    let scheduled = list("schedule").await?;
    let finished = |r: &&Value| !matches!(r["conclusion"].as_str(), Some("" | "skipped"));
    let open: BTreeSet<&str> = scheduled
        .iter()
        .map(name_of)
        .filter(|w| {
            let newest = scheduled.iter().filter(finished).find(|r| name_of(r) == *w);
            newest.is_some_and(|r| r["conclusion"] != "success")
        })
        .collect();
    if open.is_empty() {
        return Ok(Vec::new());
    }
    // A green run by hand shows a repair the same day; a red one by hand says nothing here.
    let by_hand = list("workflow_dispatch").await?;
    let mut out = Vec::new();
    for workflow in open {
        let green_by_hand = by_hand.iter().filter(|r| r["conclusion"] == "success");
        let mut runs: Vec<&Value> = scheduled
            .iter()
            .chain(green_by_hand)
            .filter(|r| name_of(r) == workflow)
            .filter(finished)
            .collect();
        runs.sort_by_key(|r| std::cmp::Reverse(id_of(r)));
        let green = runs.iter().position(|r| r["conclusion"] == "success");
        let since = &runs[..green.unwrap_or(runs.len())];
        let mut red = None;
        let mut untested = None;
        let mut unknown = false;
        // The newest runs in a row of which no job got a step.
        let mut idle = Vec::new();
        // Jobs a newer run passed: an older failure of one of them is answered.
        let mut passed = BTreeSet::new();
        for (at, &r) in since.iter().enumerate() {
            let mut jobs = BTreeMap::new();
            if let Some(found) = cache.jobs(bin, repo, r).await {
                jobs.insert(id_of(r), found);
            }
            // #2713: a lost machine says nothing about the commit. A night holds nothing, so
            // nothing is run again.
            lost::mark(bin, repo, cache, std::slice::from_ref(r), &mut jobs).await;
            let jobs = jobs.remove(&id_of(r));
            let whole = jobs.as_ref().and_then(listed).is_some();
            // Of a list that is not whole, a failed job it shows still counts.
            let shown = jobs.as_ref().and_then(|v| v["jobs"].as_array());
            let all = shown.map_or(&[][..], Vec::as_slice);
            let named = |j: &Value| j["name"].as_str().unwrap_or_default().to_string();
            let bad: Vec<String> = all
                .iter()
                .filter(|j| failed(j) && !crate::merge::never_ran(j) && !lost::is(j))
                .filter(|_| !unstarted(all))
                .map(named)
                .collect();
            let ok = |j: &&Value| j["conclusion"] == "success";
            if at == 0 && all.iter().any(lost::is) && !all.iter().any(|j| ok(&j)) {
                untested = Some(r);
            }
            // A failed run whose jobs were read and cannot say otherwise failed.
            let is_red = if bad.is_empty() {
                let silent = jobs.as_ref().is_some_and(no_job_failed) || unstarted(all);
                whole && failed(r) && !silent
            } else {
                bad.iter().any(|name| !passed.contains(name))
            };
            if is_red {
                red = Some(r);
                break;
            }
            // It may be the red one, or have passed the job an older run failed.
            if !whole {
                unread.push(format!(
                    "scheduled {workflow}: the jobs of run {} were not read whole, so nothing is said of it or of an older run",
                    id_of(r)
                ));
                unknown = true;
                break;
            }
            if idle.len() == at && unstarted(all) {
                idle.push(r);
            }
            passed.extend(all.iter().filter(ok).map(named));
        }
        if unknown {
            continue;
        }
        let newest = since.first().copied();
        let oldest = since.last().copied();
        let no_start = newest.filter(|_| idle.len() >= DARK);
        let dark = newest.filter(|_| since.len() >= DARK && no_start.is_none());
        // The list slides over a long silence: its oldest run there is no beginning.
        let cut = green.is_none() && scheduled.len() >= super::LISTED;
        let other = dark
            .map(|r| (r, What::Dark))
            .or(untested.map(|r| (r, What::Untested)))
            .filter(|_| red.is_none() && no_start.is_none());
        // A failure stands beside the silence after it: one does not hide the other.
        let said = [
            red.map(|r| (r, What::Failed, oldest)),
            no_start.map(|r| {
                let seen = !cut || idle.len() < since.len();
                (r, What::NoStart, idle.last().copied().filter(|_| seen))
            }),
            other.map(|(r, what)| (r, what, oldest.filter(|_| !cut))),
        ];
        for (r, what, first) in said.into_iter().flatten() {
            let made = r["createdAt"].as_str().unwrap_or_default();
            out.push(Night {
                workflow: workflow.to_string(),
                workflow_id: r["workflowDatabaseId"].as_u64().unwrap_or_default(),
                run: id_of(r),
                day: made.get(..10).unwrap_or_default().to_string(),
                first_run: first.map_or(0, id_of),
                sha: r["headSha"].as_str().unwrap_or_default().to_string(),
                green: green.map(|at| id_of(runs[at])),
                what,
            });
        }
    }
    Ok(out)
}

/// Run `run` as a tell names it, with its day where that is known.
pub(super) fn dated(run: u64, day: &str) -> String {
    match day {
        "" => format!("run {run}"),
        day => format!("run {run} of {day}"),
    }
}

/// How the tell of each kind begins, before its branch.
fn begins(workflow: &str, what: What) -> String {
    match what {
        What::Failed => format!("scheduled {workflow} failed on"),
        What::NoStart => format!("scheduled {workflow} does not start on"),
        What::Dark => format!("scheduled {workflow}: no green and no red answer on"),
        What::Untested => format!("scheduled {workflow}: not tested, a machine was lost, on"),
    }
}

/// The nights of `workflow` that `to` was told of and still has in its mail or `spooled`: what,
/// and of which run. A branch's notice that is back reads like a night's, but for the day.
pub(super) fn heard(
    s: &crate::state::State,
    spooled: &[MsgSent],
    to: &str,
    reference: &str,
    workflow: &str,
) -> Vec<(What, u64)> {
    let number = |text: &str| {
        let end = text.find(|c: char| !c.is_ascii_digit());
        text[..end.unwrap_or(text.len())].parse().ok()
    };
    let again = format!(": {workflow} failed again after run ");
    tells(s, spooled, to, reference)
        .filter_map(|text| {
            if let Some((_, rest)) = text.split_once(&again) {
                let (_, run) = rest.split_once("was dismissed: run ")?;
                return run
                    .contains(" of ")
                    .then(|| number(run))?
                    .map(|run| (What::Failed, run));
            }
            [What::Failed, What::NoStart, What::Dark, What::Untested]
                .into_iter()
                .find_map(|what| {
                    let rest = text.strip_prefix(&begins(workflow, what))?;
                    Some((what, number(rest.split_once(", run ")?.1)?))
                })
        })
        .collect()
}

/// One tell for each episode: since one green run, a failure is said once, and so is a silence. Never
/// of a run older than one already told (#3275). A failure goes to the root and the repository's up
/// leads; a workflow that does not start, which no change of code mends, to the root alone.
pub fn rings(
    s: &crate::state::State,
    repo: &str,
    branch: &str,
    nights: &[Night],
    spooled: &[MsgSent],
) -> Vec<MsgSent> {
    let reference = format!("{repo}@{branch}");
    let all = super::recipients(s, repo);
    let mut out = Vec::new();
    for n in nights {
        let since = match n.green {
            Some(run) => format!("green last: run {run};"),
            None => "no green run listed;".into(),
        };
        let (why, end) = match n.what {
            // It comes again about daily, once it was read and has left the mail.
            What::NoStart => (
                " no job of its last runs got a step (billing, or no runner);",
                format!(
                    ". If it is to stay so: `agent-fleet dismiss-red {repo} {} {} --reason <why>`",
                    crate::cmdline::sh_quote(&n.workflow),
                    n.run
                ),
            ),
            _ => ("", String::new()),
        };
        let text = format!(
            "{} {branch} at {}, {};{why} {since} no merge is held: a green run, scheduled or by hand on {branch}, ends this{end}",
            begins(&n.workflow, n.what),
            short(&n.sha),
            dated(n.run, &n.day)
        );
        // By the run told and not by the words: the last green run leaves the list in time.
        let known = |(what, run): (What, u64)| {
            let same = match n.what {
                // A row that ended and a new one are two.
                What::NoStart => matches!(what, What::NoStart | What::Dark) && run >= n.first_run,
                What::Dark => {
                    matches!(what, What::NoStart | What::Dark) && n.green.is_none_or(|g| g < run)
                }
                _ => what == n.what && n.green.is_none_or(|g| g < run),
            };
            same || run > n.run
        };
        let root = s.coordinator();
        for to in all
            .iter()
            .filter(|to| n.what != What::NoStart || Some(**to) == root)
        {
            if !heard(s, spooled, to, &reference, &n.workflow)
                .into_iter()
                .any(known)
            {
                out.push(checks(to, &reference, text.clone()));
            }
        }
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;

    /// `scheduled` and `by_hand` are `(id, conclusion)`, newest first; `job` how the one job of
    /// each failed or cancelled run ended, and whether it ran.
    async fn nights(
        scheduled: &[(u64, &str)],
        by_hand: &[(u64, &str)],
        (job, ran): (&str, bool),
    ) -> Vec<Night> {
        let dir = tempfile::tempdir().unwrap();
        let runs = |r: &[(u64, &str)]| {
            Value::from_iter(r.iter().map(|(id, conclusion)| {
                json!({"workflowName": "night", "conclusion": conclusion, "databaseId": id,
                       "headSha": "abcdef0123", "attempt": 1})
            }))
        };
        let steps: &[Value] = if ran { &[json!({"name": "x"})] } else { &[] };
        let jobs = json!({"total_count": 1, "jobs": [
            {"name": "test", "conclusion": job, "steps": steps, "runner_id": u8::from(ran)}]});
        let gh = dir.path().join("gh");
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n*'--event schedule'*) echo '{}' ;;\n\
                 *'--event workflow_dispatch'*) echo '{}' ;;\n*) echo '{jobs}' ;;\nesac\n",
                runs(scheduled),
                runs(by_hand)
            ),
        );
        let gh = gh.to_str().unwrap();
        read(gh, "o/r", "main", &Cache::default(), &mut Vec::new())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_red_night_stands_until_a_green_run_scheduled_or_by_hand() {
        let red = ("failure", true);
        let got = nights(&[(5, "failure"), (3, "success")], &[], red).await;
        assert_eq!(
            (got[0].run, got[0].green, got[0].what),
            (5, Some(3), What::Failed)
        );
        assert!(
            nights(&[(5, "success"), (3, "failure")], &[], red)
                .await
                .is_empty()
        );
        // A run still going says nothing; a red run by hand neither.
        let going = [(7, ""), (5, "failure")];
        assert_eq!(nights(&going, &[(9, "failure")], red).await[0].run, 5);
        assert!(nights(&going, &[(9, "success")], red).await.is_empty());
        assert_eq!(
            nights(&going, &[(4, "success")], red).await[0].green,
            Some(4)
        );
    }

    #[tokio::test]
    async fn a_dropped_night_is_said_only_from_the_third_in_a_row() {
        let dropped = ("cancelled", false);
        let two = [(5, "cancelled"), (4, "failure")];
        assert!(nights(&two, &[], dropped).await.is_empty());
        let three = [(6, "cancelled"), (5, "cancelled"), (4, "failure")];
        let got = nights(&three, &[], dropped).await;
        assert_eq!((got[0].run, got[0].what), (6, What::NoStart));
        // One that got a step and was stopped half way did start.
        let got = nights(&three, &[], ("cancelled", true)).await;
        assert_eq!((got[0].run, got[0].what), (6, What::Dark));
    }

    #[tokio::test]
    async fn a_lost_night_is_not_tested_and_a_later_pass_of_the_job_answers_it() {
        const LOST: &str =
            "The job was not acquired by Runner of type hosted even after multiple attempts";
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        let run = |id: u64, conclusion: &str| {
            json!({"workflowName": "night", "conclusion": conclusion, "databaseId": id,
                   "headSha": "abcdef0123", "attempt": 1})
        };
        // The night of each run: its one job's conclusion, and whether it was lost.
        let read = async |runs: &[(u64, &str, &str)]| {
            let list = Value::from_iter(runs.iter().map(|(id, c, _)| run(*id, c)));
            let mut cases = String::new();
            for (id, _, job) in runs {
                let conclusion = if *job == "lost" { "failure" } else { job };
                let jobs = json!({"total_count": 1, "jobs": [{"id": id, "name": "test",
                    "conclusion": conclusion, "steps": [{"name": "x"}], "runner_id": 1}]});
                let said = if *job == "lost" {
                    json!([{"annotation_level": "failure", "message": LOST}])
                } else {
                    json!([])
                };
                cases += &format!(
                    "*check-runs/{id}/annotations*) echo '{said}' ;;\n*runs/{id}/jobs*) echo '{jobs}' ;;\n"
                );
            }
            crate::write_script(
                &gh,
                &format!(
                    "#!/bin/sh\ncase \"$*\" in\n*'--event schedule'*) echo '{list}' ;;\n\
                     *'--event workflow_dispatch'*) echo '[]' ;;\n{cases}*) exit 1 ;;\nesac\n"
                ),
            );
            let gh = gh.to_str().unwrap();
            super::read(gh, "o/r", "main", &Cache::default(), &mut Vec::new())
                .await
                .unwrap()
        };
        let got = read(&[(5, "failure", "lost")]).await;
        assert_eq!((got[0].run, got[0].what), (5, What::Untested));
        // A lost night does not end an older red one; a later pass of the same job does.
        let got = read(&[(5, "failure", "lost"), (4, "failure", "failure")]).await;
        assert_eq!((got[0].run, got[0].what), (4, What::Failed));
        let later = [(6, "cancelled", "success"), (4, "failure", "failure")];
        assert!(read(&later).await.is_empty());
    }

    #[test]
    fn an_episode_is_told_once_and_the_next_one_again() {
        let mut s = crate::state::State::default();
        let id = "agent:h/s/root";
        let up = json!({"agent": id, "host": "host:h", "state": "idle"});
        let role = json!({"agent": id, "level": "root-coordinator"});
        for body in [
            crate::event::Known::AgentUp(serde_json::from_value(up).unwrap()),
            crate::event::Known::AgentRole(serde_json::from_value(role).unwrap()),
        ] {
            let by = crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: id.into(),
            };
            s.apply(&crate::event::Envelope::new(by, "p", body).into_event());
        }
        let night = |run, green| Night {
            workflow: "night".into(),
            workflow_id: 0,
            run,
            day: String::new(),
            first_run: run,
            sha: "abcdef0123".into(),
            green: Some(green),
            what: What::Failed,
        };
        let first = rings(&s, "o/r", "main", &[night(5, 3)], &[]);
        assert_eq!(first.len(), 1);
        assert!(
            first[0]
                .text
                .contains("scheduled night failed on main at abcdef01, run 5")
        );
        assert!(rings(&s, "o/r", "main", &[night(6, 3)], &first).is_empty());
        assert_eq!(rings(&s, "o/r", "main", &[night(9, 8)], &first).len(), 1);
    }

    /// How the jobs of one run answer.
    #[derive(Clone, Copy)]
    enum Jobs {
        /// The account's billing refused the one job, and the next was skipped.
        Refused,
        Failed,
        /// Stopped half way.
        Half,
        /// The read fails.
        Unread,
        /// The first jobs of more: one of them failed, or none.
        PartFailed,
        PartPassed,
        /// Read, and there is none.
        Empty,
    }
    use Jobs::*;

    const ROOT: &str = "agent:h/s/root";
    const LEAD: &str = "agent:h/s/lead";

    /// A fleet over one workflow, and what its coordinator and its lead were told so far.
    struct Fleet {
        s: crate::state::State,
        heard: Vec<MsgSent>,
        unread: Vec<String>,
    }

    impl Fleet {
        fn new() -> Self {
            let mut s = crate::state::State::default();
            for (id, level) in [(ROOT, "root-coordinator"), (LEAD, "implementation-lead")] {
                let up = json!({"agent": id, "host": "host:h", "state": "idle"});
                let role = json!({"agent": id, "level": level});
                by(
                    &mut s,
                    id,
                    crate::event::Known::AgentUp(serde_json::from_value(up).unwrap()),
                );
                let role = serde_json::from_value(role).unwrap();
                by(&mut s, id, crate::event::Known::AgentRole(role));
            }
            Fleet {
                s,
                heard: Vec::new(),
                unread: Vec::new(),
            }
        }

        fn dismiss(&mut self, run: u64) {
            let data = crate::event::RedDismissed {
                repo: "o/r".into(),
                workflow: "night".into(),
                run,
                reason: "billing stays off".into(),
            };
            by(&mut self.s, ROOT, crate::event::Known::RedDismissed(data));
        }

        /// One tick over the scheduled `runs`, newest first: its tells as `<who>: <text>`, each
        /// text only up to its run and day.
        async fn tick(&mut self, runs: &[(u64, &str, Jobs)]) -> Vec<String> {
            let dir = tempfile::tempdir().unwrap();
            let list = Value::from_iter(runs.iter().map(|(id, conclusion, _)| {
                json!({"workflowName": "night", "conclusion": conclusion, "databaseId": id,
                       "headSha": "abcdef0123", "attempt": 1, "status": "completed",
                       "createdAt": format!("2026-12-{:02}T01:00:00Z", id % 30 + 1)})
            }));
            let job = |name: &str, conclusion: &str, ran: bool| {
                let steps = if ran {
                    json!([{"name": "x"}])
                } else {
                    json!([])
                };
                json!({"name": name, "conclusion": conclusion, "steps": steps,
                       "runner_name": if ran { "m" } else { "" }})
            };
            let mut cases = String::new();
            for (id, _, jobs) in runs {
                let (total, jobs) = match jobs {
                    Refused => (
                        2,
                        vec![
                            job("test", "failure", false),
                            job("report", "skipped", false),
                        ],
                    ),
                    Failed => (1, vec![job("test", "failure", true)]),
                    Half => (1, vec![job("test", "cancelled", true)]),
                    PartFailed => (9, vec![job("test", "failure", true)]),
                    PartPassed => (9, vec![job("lint", "success", true)]),
                    Empty => (0, vec![]),
                    Unread => continue,
                };
                let jobs = json!({"total_count": total, "jobs": jobs});
                cases += &format!("*runs/{id}/jobs*) echo '{jobs}' ;;\n");
            }
            let gh = dir.path().join("gh");
            crate::write_script(
                &gh,
                &format!(
                    "#!/bin/sh\ncase \"$*\" in\n*'--event schedule'*) echo '{list}' ;;\n\
                     *'--event workflow_dispatch'*) echo '[]' ;;\n{cases}*) exit 1 ;;\nesac\n"
                ),
            );
            let gh = gh.to_str().unwrap();
            let mut ci = super::super::Ci::default();
            ci.nights = read(gh, "o/r", "main", &Cache::default(), &mut ci.unread)
                .await
                .unwrap();
            super::super::gone::dismiss(&self.s, "o/r", &mut ci);
            let mut said = rings(&self.s, "o/r", "main", &ci.nights, &self.heard);
            let gone = super::super::gone::rings;
            said.extend(gone(&self.s, "o/r", "main", &ci.gone, &self.heard));
            self.unread = ci.unread;
            let short = |m: &MsgSent| {
                let who = m.to.rsplit('/').next().unwrap();
                let text = m.text.split(';').next().unwrap();
                format!("{who}: {}", text.replace(" on main at abcdef01,", ""))
            };
            let texts = said.iter().map(short).collect();
            self.heard.extend(said);
            texts
        }
    }

    fn by(s: &mut crate::state::State, id: &str, body: crate::event::Known) {
        let by = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: id.into(),
        };
        s.apply(&crate::event::Envelope::new(by, "p", body).into_event());
    }

    /// The runs `ids`, all failed and all with these jobs.
    fn row(ids: std::ops::RangeInclusive<u64>, jobs: Jobs) -> Vec<(u64, &'static str, Jobs)> {
        ids.rev().map(|id| (id, "failure", jobs)).collect()
    }

    const NONE: [&str; 0] = [];

    /// #3275: run 1 really failed and was dismissed; every night since was refused for billing.
    #[tokio::test]
    async fn after_a_dismissal_no_refused_night_rings_when_the_jobs_of_one_are_not_read() {
        let mut f = Fleet::new();
        f.dismiss(1);
        let with = |unread: u64| {
            let mut runs = row(2..=5, Refused);
            runs.extend(row(1..=1, Failed));
            for r in &mut runs {
                if r.0 == unread {
                    r.2 = Unread;
                }
            }
            runs
        };
        // The read of run 4 fails, and at the next tick that of the older run 2.
        assert_eq!(f.tick(&with(4)).await, NONE);
        assert!(f.unread[0].contains("the jobs of run 4 were not read whole"));
        assert_eq!(f.tick(&with(2)).await, NONE);
        // All read: only that it does not start, to the coordinator alone, and once.
        assert_eq!(
            f.tick(&with(0)).await,
            ["root: scheduled night does not start run 5 of 2026-12-06"]
        );
        assert!(f.heard[0].text.ends_with(
            "If it is to stay so: `agent-fleet dismiss-red o/r night 5 --reason <why>`"
        ));
        assert_eq!(f.tick(&with(0)).await, NONE);
    }

    /// #3275: the same without a dismissal, and without any run that really failed.
    #[tokio::test]
    async fn a_run_whose_jobs_are_not_read_is_no_red_night_and_ends_the_look() {
        let mut f = Fleet::new();
        let refused = [
            (4, "failure", Refused),
            (3, "failure", Unread),
            (2, "success", Unread),
        ];
        assert_eq!(f.tick(&refused).await, NONE);
        // Nor does an older failure ring in its place: a cancelled run may have passed that job.
        for conclusion in ["failure", "cancelled"] {
            let runs = [(3, conclusion, Unread), (2, "failure", Failed)];
            assert_eq!(f.tick(&runs).await, NONE, "{conclusion}");
            assert_eq!(f.unread.len(), 1, "{conclusion}");
        }
        // Read again: now it is known.
        assert_eq!(f.tick(&row(2..=3, Failed)).await.len(), 2);
    }

    #[tokio::test]
    async fn a_list_that_is_not_whole_counts_for_the_failure_it_shows_and_no_more() {
        let mut f = Fleet::new();
        assert_eq!(f.tick(&row(3..=3, PartPassed)).await, NONE);
        assert_eq!(f.unread.len(), 1);
        let said = f.tick(&row(3..=3, PartFailed)).await;
        assert_eq!(said[0], "lead: scheduled night failed run 3 of 2026-12-04");
        // No jobs at all, and the list was read: the workflow file is broken.
        let mut f = Fleet::new();
        assert_eq!(f.tick(&[(3, "startup_failure", Empty)]).await.len(), 2);
        assert_eq!(f.tick(&[(4, "startup_failure", Unread)]).await, NONE);
    }

    #[tokio::test]
    async fn a_failure_and_the_silence_after_it_are_both_said() {
        let mut f = Fleet::new();
        let mut runs = row(2..=4, Refused);
        runs.extend(row(1..=1, Failed));
        // Two refused runs do not hide the failure, and are no row.
        let failed = "scheduled night failed run 1 of 2026-12-02";
        assert_eq!(
            f.tick(&runs[1..]).await,
            [format!("lead: {failed}"), format!("root: {failed}")]
        );
        let silent = ["root: scheduled night does not start run 4 of 2026-12-05"];
        assert_eq!(f.tick(&runs).await, silent);
        // Dismissed at the row's run: the failure below it is dropped too, and who heard is told.
        f.dismiss(4);
        let dropped = "main: notice of night (run 1) is dropped: dismissed by agent:h/s/root: billing stays off";
        assert_eq!(
            f.tick(&runs).await,
            [format!("lead: {dropped}"), format!("root: {dropped}")]
        );
        // The row goes on, and its tells have left the mail: quiet.
        f.heard.clear();
        runs.insert(0, (5, "failure", Refused));
        assert_eq!(f.tick(&runs).await, NONE);
        // A run that started ends the row; three after it are a new one.
        runs.insert(0, (6, "cancelled", Half));
        runs.splice(0..0, row(7..=8, Refused));
        assert_eq!(f.tick(&runs).await, NONE);
        runs.insert(0, (9, "failure", Refused));
        let again = ["root: scheduled night does not start run 9 of 2026-12-10"];
        assert_eq!(f.tick(&runs).await, again);
    }

    #[tokio::test]
    async fn a_row_longer_than_the_list_is_no_new_one() {
        let mut f = Fleet::new();
        let full = super::super::LISTED as u64;
        assert_eq!(f.tick(&row(1..=full, Refused)).await.len(), 1);
        assert_eq!(f.tick(&row(99..=98 + full, Refused)).await, NONE);
        // Dismissed, its tells gone from the mail, and the dismissed run gone from the list.
        f.dismiss(full);
        f.heard.clear();
        assert_eq!(f.tick(&row(99..=98 + full, Refused)).await, NONE);
        // Its beginning may lie behind a run that is not read.
        let mut runs = row(99..=103, Refused);
        runs.push((98, "failure", Unread));
        assert_eq!(f.tick(&runs).await, NONE);
    }

    /// The last green run leaves the list in time, and the words of the tell change with it.
    #[tokio::test]
    async fn an_episode_is_not_told_again_when_its_green_run_leaves_the_list() {
        let mut f = Fleet::new();
        let mut runs = row(2..=3, Failed);
        runs.push((1, "success", Unread));
        assert_eq!(f.tick(&runs).await.len(), 2);
        runs.pop();
        assert_eq!(f.tick(&runs).await, NONE);
        // Nor does an older run once a newer one was told.
        assert_eq!(f.tick(&runs[1..]).await, NONE);
        // A failure after a dismissed one is said once, not by both notices.
        f.dismiss(3);
        f.tick(&runs).await;
        runs.insert(0, (4, "failure", Failed));
        let again = "main: night failed again after run 3 was dismissed: run 4 of 2026-12-05";
        assert_eq!(
            f.tick(&runs).await,
            [format!("lead: {again}"), format!("root: {again}")]
        );
        assert_eq!(f.tick(&runs).await, NONE);
    }
}
