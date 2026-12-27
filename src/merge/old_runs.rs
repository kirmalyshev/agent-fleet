//! Each merge of a lot starts the base's push runs, and the gate has passed the lot's tip: the
//! batch cancels the runs of a merge of its own once it has merged over it (#2696). The first and
//! the newest keep theirs. Nothing here fails a batch: what cannot be done is said, and the run
//! goes on.

use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::forge::github::text;

/// The push runs GitHub lists for `commit`.
async fn runs(gh: &str, repo: &str, commit: &str) -> Result<Vec<Value>> {
    let path = format!("repos/{repo}/actions/runs?head_sha={commit}&event=push&per_page=100");
    let said: Value = serde_json::from_str(&text(gh, &["api", &path]).await?)?;
    let runs = said["workflow_runs"].as_array();
    Ok(runs.context("no list of runs")?.clone())
}

/// Cancels one run, unless a job of it has failed: that red must stay readable. `false`: left.
async fn cancel(gh: &str, repo: &str, run: u64) -> Result<bool> {
    let of = format!("repos/{repo}/actions/runs/{run}");
    let path = format!("{of}/jobs?per_page=100");
    let said: Value = serde_json::from_str(&text(gh, &["api", &path]).await?)?;
    let jobs = said["jobs"].as_array().context("no list of jobs")?;
    let all = said["total_count"].as_u64() == Some(jobs.len() as u64);
    if !all || jobs.iter().any(crate::red_main::failed) {
        return Ok(false);
    }
    text(gh, &["api", "-X", "POST", &format!("{of}/cancel")]).await?;
    Ok(true)
}

/// Cancels the unfinished push runs of `old` whose workflow `newer` runs too: one that only `old`
/// started (a workflow with a `paths` filter) is the one check of that change on the base.
async fn try_end(
    gh: &str,
    repo: &str,
    (old, newer): (&str, &str),
    wait: Duration,
    say: &(dyn Fn(String) + Sync),
) -> Result<()> {
    let mut after = runs(gh, repo, newer).await?;
    if after.is_empty() {
        // GitHub lists a push's run a moment after the push.
        tokio::time::sleep(wait).await;
        after = runs(gh, repo, newer).await?;
    }
    let before = runs(gh, repo, old).await?;
    for (commit, listed) in [(newer, &after), (old, &before)] {
        if listed.is_empty() {
            say(format!(
                "batch: no run of {commit} is listed: {old}'s runs go on"
            ));
            return Ok(());
        }
    }
    for run in before.iter().filter(|r| r["status"] != "completed") {
        let workflow = &run["workflow_id"];
        if !after.iter().any(|r| r["workflow_id"] == *workflow) {
            continue;
        }
        let id = run["id"].as_u64().context("a run without an id")?;
        match cancel(gh, repo, id).await {
            Ok(true) => say(format!("batch: run {id} of {old} cancelled")),
            Ok(false) => say(format!(
                "batch: run {id} of {old} goes on: a job failed, or not all are listed"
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
    wait: Duration,
    say: &(dyn Fn(String) + Sync),
) {
    if let Err(e) = try_end(gh, repo, commits, wait, say).await {
        say(format!("batch: {}'s runs go on: {e:#}", commits.0));
    }
}
