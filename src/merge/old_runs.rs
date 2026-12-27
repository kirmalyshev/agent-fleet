//! Each merge of a lot starts the base's push runs, and the gate has passed the lot's tip: the
//! batch cancels the runs of a merge of its own once it has merged over it (#2696), of the
//! workflows `[merge] ends_older_runs` names alone. The first and the newest merge keep theirs. Nothing here fails a batch: what cannot be done is said, and the run
//! goes on.

use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::forge::{cancel_run, push_runs, run_jobs};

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

/// Cancels the unfinished push runs of `old` whose workflow `newer` runs too: one that only `old`
/// started (a workflow with a `paths` filter) is the one check of that change on the base.
async fn try_end(
    gh: &str,
    repo: &str,
    (old, newer): (&str, &str),
    (named, keep_mac): (&[String], bool),
    wait: Duration,
    say: &(dyn Fn(String) + Sync),
) -> Result<()> {
    let mut after = push_runs(gh, repo, newer).await?;
    if after.is_empty() {
        // GitHub lists a push's run a moment after the push.
        tokio::time::sleep(wait).await;
        after = push_runs(gh, repo, newer).await?;
    }
    let before = push_runs(gh, repo, old).await?;
    for (commit, listed) in [(newer, &after), (old, &before)] {
        if listed.is_empty() {
            say(format!(
                "batch: no run of {commit} is listed: {old}'s runs go on"
            ));
            return Ok(());
        }
    }
    let ends = |r: &&Value| named.iter().any(|n| r["name"] == n.as_str());
    for run in before
        .iter()
        .filter(|r| r["status"] != "completed")
        .filter(ends)
    {
        let workflow = &run["workflow_id"];
        if !after.iter().any(|r| r["workflow_id"] == *workflow) {
            continue;
        }
        let id = run["id"].as_u64().context("a run without an id")?;
        match cancel(gh, repo, id, keep_mac).await {
            Ok(true) => say(format!("batch: run {id} of {old} cancelled")),
            Ok(false) => say(format!(
                "batch: run {id} of {old} goes on: a job failed, a Mac job may prove a mend, or not \
                 all are listed"
            )),
            Err(e) => say(format!("batch: run {id} of {old} goes on: {e:#}")),
        }
    }
    Ok(())
}

pub(super) async fn end(
    gh: &str,
    repo: &str,
    commits: (&str, &str),
    named: &[String],
    keep_mac: bool,
    wait: Duration,
    say: &(dyn Fn(String) + Sync),
) {
    if named.is_empty() {
        return;
    }
    if let Err(e) = try_end(gh, repo, commits, (named, keep_mac), wait, say).await {
        say(format!("batch: {}'s runs go on: {e:#}", commits.0));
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
