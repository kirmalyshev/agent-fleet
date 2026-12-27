//! A red night (#2254): the scheduled runs of a gated repository's default branch. The leads are
//! told; nothing here holds a merge, for `agent-fleet merge` reads push runs only.

use super::{Cache, checks, failed, id_of, listed, name_of, no_job_failed, short, told};
use crate::event::MsgSent;
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeSet;

/// Runs in a row without a green or a red answer that are said once.
const DARK: usize = 3;

/// A scheduled workflow with something to say since its last green run.
#[derive(Debug, PartialEq)]
pub struct Night {
    pub workflow: String,
    /// GitHub's id of the workflow of `run`; 0 when the list did not say.
    pub workflow_id: u64,
    /// The newest failed run, or the newest without an answer.
    pub run: u64,
    /// The oldest run since the last green one.
    pub first_run: u64,
    pub sha: String,
    /// The last green run, scheduled or started by hand; `None` when none is listed.
    pub green: Option<u64>,
    /// False: no job failed, the last runs answered nothing.
    pub failed: bool,
}

pub(super) async fn read(bin: &str, repo: &str, branch: &str, cache: &Cache) -> Result<Vec<Night>> {
    let fields = "workflowName,workflowDatabaseId,conclusion,status,attempt,headSha,databaseId";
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
        for r in since {
            let jobs = cache.jobs(bin, repo, r).await;
            let ran_and_failed = jobs.as_ref().and_then(listed).is_some_and(|jobs| {
                jobs.iter()
                    .any(|j| failed(j) && !crate::merge::never_ran(j))
            });
            // A failed run whose jobs cannot say otherwise failed.
            if ran_and_failed || failed(r) && !jobs.as_ref().is_some_and(no_job_failed) {
                red = Some(*r);
                break;
            }
        }
        let dark = since.first().filter(|_| since.len() >= DARK);
        let Some(r) = red.or(dark.copied()) else {
            continue;
        };
        out.push(Night {
            workflow: workflow.to_string(),
            workflow_id: r["workflowDatabaseId"].as_u64().unwrap_or_default(),
            run: id_of(r),
            first_run: since.last().map_or_else(|| id_of(r), |r| id_of(r)),
            sha: r["headSha"].as_str().unwrap_or_default().to_string(),
            green: green.map(|at| id_of(runs[at])),
            failed: red.is_some(),
        });
    }
    Ok(out)
}

/// One tell to the root and the repository's up leads for each episode: since one green run, a
/// failure is said once, and so is a silence.
pub fn rings(
    s: &crate::state::State,
    repo: &str,
    branch: &str,
    nights: &[Night],
    spooled: &[MsgSent],
) -> Vec<MsgSent> {
    let reference = format!("{repo}@{branch}");
    let to = super::recipients(s, repo);
    let mut out = Vec::new();
    for n in nights {
        let since = match n.green {
            Some(run) => format!("green last: run {run};"),
            None => "no green run listed;".into(),
        };
        let what = if n.failed {
            format!("scheduled {} failed on", n.workflow)
        } else {
            format!("scheduled {}: no green and no red answer on", n.workflow)
        };
        let text = format!(
            "{what} {branch} at {}, run {}; {since} no merge is held: a green run, scheduled or by hand on {branch}, ends this",
            short(&n.sha),
            n.run
        );
        for to in &to {
            if !told(s, spooled, to, &reference, &[&what, &since]) {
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
        read(gh.to_str().unwrap(), "o/r", "main", &Cache::default())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_red_night_stands_until_a_green_run_scheduled_or_by_hand() {
        let red = ("failure", true);
        let got = nights(&[(5, "failure"), (3, "success")], &[], red).await;
        assert_eq!(
            (got[0].run, got[0].green, got[0].failed),
            (5, Some(3), true)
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
        assert_eq!((got[0].run, got[0].failed), (6, false));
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
            first_run: run,
            sha: "abcdef0123".into(),
            green: Some(green),
            failed: true,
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
}
