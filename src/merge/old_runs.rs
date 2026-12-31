//! Each merge of a lot starts the base's push runs, and the gate has passed the lot's tip: the
//! batch cancels the runs of its own merges that a newer one of them has overtaken (#2696), of the
//! workflows `[merge] ends_older_runs` names alone. Of each workflow the newest commit of the lot
//! that started it keeps its run. Nothing here fails a batch: what cannot be done is said, and the
//! run goes on.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::forge::{cancel_run, run_jobs, runs_on};

/// How often the last look asks for the newest merge's run, a second apart: GitHub makes a push's
/// run some seconds after the push.
const LAST_LOOKS: usize = 20;

/// Cancels one run, unless a job of it has failed (that red must stay readable), or `keep_mac`
/// and a Mac job of it has started (it may prove a mend, #2775). `false`: left.
async fn cancel(gh: &str, repo: &str, run: u64, keep_mac: bool) -> Result<bool> {
    let said = run_jobs(gh, repo, run).await?;
    let jobs = said["jobs"].as_array().context("no list of jobs")?;
    let all = said["total_count"].as_u64() == Some(jobs.len() as u64);
    let proving = |j: &Value| j["status"] == "in_progress" && crate::red_main::mend::on_mac(j);
    if !all || jobs.iter().any(crate::red_main::failed) || keep_mac && jobs.iter().any(proving) {
        return Ok(false);
    }
    cancel_run(gh, repo, run).await?;
    Ok(true)
}

/// The runs a batch may end, and what it did with them, so that no look does or says it again.
#[derive(Default)]
pub(super) struct OldRuns {
    ended: BTreeSet<u64>,
    said: BTreeSet<String>,
}

pub(super) struct Look<'a> {
    pub gh: &'a str,
    pub repo: &'a str,
    pub base: &'a str,
    /// The commits of the batch's merges, oldest first.
    pub commits: &'a [String],
    /// `[merge] ends_older_runs`.
    pub named: &'a [String],
    pub keep_mac: bool,
    /// The batch is over: the newest merge's run is waited for, this long between two looks, and
    /// without it nothing is ended.
    pub last: Option<Duration>,
    pub say: &'a (dyn Fn(String) + Sync),
}

impl OldRuns {
    pub(super) async fn end(&mut self, l: &Look<'_>) {
        // The runs of a lone merge are the newest.
        if l.named.is_empty() || l.commits.len() < 2 {
            return;
        }
        if let Err(e) = self.try_end(l).await {
            self.say(l, format!("batch: the older runs go on: {e:#}"));
        }
    }

    fn say(&mut self, l: &Look<'_>, line: String) {
        if self.said.insert(line.clone()) {
            (l.say)(line);
        }
    }

    async fn try_end(&mut self, l: &Look<'_>) -> Result<()> {
        let listed = |runs: &[Value], c: &String| runs.iter().any(|r| r["head_sha"] == c.as_str());
        let mut runs = runs_on(l.gh, l.repo, l.base).await?;
        if let (Some(wait), Some(newest)) = (l.last, l.commits.last()) {
            for _ in 1..LAST_LOOKS {
                if listed(&runs, newest) {
                    break;
                }
                tokio::time::sleep(wait).await;
                runs = runs_on(l.gh, l.repo, l.base).await?;
            }
            for commit in l.commits.iter().filter(|c| !listed(&runs, c)) {
                self.say(l, format!("batch: no run of {commit} is listed"));
            }
            if !listed(&runs, newest) {
                self.say(l, "batch: the older runs still going go on".into());
                return Ok(());
            }
        }
        runs.retain(|r| r["event"] == "push" && l.named.iter().any(|n| r["name"] == n.as_str()));
        let of = |commit: &String| {
            let own = |r: &&Value| r["head_sha"] == commit.as_str();
            runs.iter().filter(own).collect::<Vec<_>>()
        };
        for (n, commit) in l.commits.iter().enumerate() {
            let newer: Vec<&Value> = l.commits[n + 1..].iter().flat_map(of).collect();
            for run in of(commit) {
                // One that no newer commit started (a `paths` filter) is the one check of its change.
                let overtaken = newer.iter().any(|r| r["workflow_id"] == run["workflow_id"]);
                let id = run["id"].as_u64().context("a run without an id")?;
                if run["status"] == "completed" || !overtaken || self.ended.contains(&id) {
                    continue;
                }
                let line = match cancel(l.gh, l.repo, id, l.keep_mac).await {
                    Ok(true) => {
                        self.ended.insert(id);
                        format!("batch: run {id} of {commit} cancelled")
                    }
                    Ok(false) => format!(
                        "batch: run {id} of {commit} goes on: a job failed, a Mac job may prove a \
                         mend, or not all are listed"
                    ),
                    Err(e) => format!("batch: run {id} of {commit} goes on: {e:#}"),
                };
                self.say(l, line);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::cancel;

    /// #2775: while the base is red on a Mac, a run whose Mac job started may prove the mend.
    #[tokio::test]
    async fn a_started_mac_job_keeps_its_run_while_the_base_is_red_on_a_mac() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        let at = dir.path().display().to_string();
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\ncd '{at}'\ncase \"$*\" in\n*/cancel*) echo \"$*\" >>cancelled ;;\n*) cat jobs ;;\nesac\n"
            ),
        );
        let gh = gh.display().to_string();
        let jobs = |status: &str, label: &str| {
            let job = serde_json::json!({"status": status, "labels": [label], "conclusion": null});
            let said = serde_json::json!({"total_count": 1, "jobs": [job]});
            std::fs::write(dir.path().join("jobs"), said.to_string()).unwrap();
        };
        for (status, label, keep_mac, ended) in [
            ("in_progress", "macos-26", true, false),
            ("in_progress", "macos-26", false, true),
            // A waiting one is replaced by the workflow itself.
            ("queued", "macos-26", true, true),
            ("in_progress", "ubuntu-latest", true, true),
        ] {
            jobs(status, label);
            let got = cancel(&gh, "o/r", 1, keep_mac).await.unwrap();
            assert_eq!(got, ended, "{status} {label} {keep_mac}");
        }
    }
}
