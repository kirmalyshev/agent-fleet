//! GitHub's side of [`crate::forge`]'s writes of a merge.

use anyhow::{Context, Result};
use serde_json::Value;

use super::answer;
use crate::forge::Via;

async fn ask(via: Via<'_>, args: &[&str]) -> Result<String> {
    answer(via.program, args, &[], via.limit).await
}

pub(in crate::forge) async fn squash_merge(
    via: Via<'_>,
    repo: &str,
    pr: u64,
    head: &str,
) -> Result<()> {
    let n = pr.to_string();
    let args = [
        "pr",
        "merge",
        &n,
        "-R",
        repo,
        "--squash",
        "--match-head-commit",
        head,
    ];
    ask(via, &args).await.map(drop)
}

/// Whether a comment of `<repo>#<pr>` reads `body`.
async fn holds(via: Via<'_>, repo: &str, pr: u64, body: &str) -> Result<bool> {
    any_comment(via, repo, pr, |b| b == body).await
}

pub(in crate::forge) async fn any_comment(
    via: Via<'_>,
    repo: &str,
    pr: u64,
    is: impl Fn(&str) -> bool,
) -> Result<bool> {
    let path = format!("repos/{repo}/issues/{pr}/comments");
    let out = ask(
        via,
        &["api", "--paginate", &path, "--jq", ".[].body | @json"],
    )
    .await?;
    Ok(out
        .lines()
        .any(|l| serde_json::from_str::<String>(l).is_ok_and(|b| is(&b))))
}

pub(in crate::forge) async fn post_comment(
    via: Via<'_>,
    repo: &str,
    pr: u64,
    body: &str,
) -> Result<()> {
    let path = format!("repos/{repo}/issues/{pr}/comments");
    let field = format!("body={body}");
    let Err(e) = ask(via, &["api", "-X", "POST", &path, "-f", &field]).await else {
        return Ok(());
    };
    match holds(via, repo, pr, body).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(e),
        Err(unread) => Err(e.context(format!(
            "whether the comment is there could not be read ({unread:#})"
        ))),
    }
}

pub(in crate::forge) async fn job(via: Via<'_>, repo: &str, job: &str) -> Result<String> {
    ask(via, &["api", &format!("repos/{repo}/actions/jobs/{job}")]).await
}

/// Whether the job `job` was taken up again: its run's latest attempt is newer, and its job of
/// that name is not the old one carried over (another job's re-run carries it over unchanged).
async fn rerun_seen(via: Via<'_>, repo: &str, job_id: &str) -> Result<bool> {
    let old: Value = serde_json::from_str(&job(via, repo, job_id).await?)?;
    let run = old["run_id"].as_u64().context("the job names no run")?;
    let path = format!("repos/{repo}/actions/runs/{run}/jobs?filter=latest&per_page=100");
    let latest: Value = serde_json::from_str(&ask(via, &["api", &path]).await?)?;
    let attempt = |j: &Value| j["run_attempt"].as_u64();
    Ok(latest["jobs"].as_array().into_iter().flatten().any(|new| {
        new["name"] == old["name"]
            && attempt(new) > attempt(&old)
            && (new["status"] != "completed" || new["started_at"] != old["started_at"])
    }))
}

pub(in crate::forge) async fn rerun_job(via: Via<'_>, repo: &str, job_id: &str) -> Result<()> {
    let path = format!("repos/{repo}/actions/jobs/{job_id}/rerun");
    let Err(e) = ask(via, &["api", "-X", "POST", &path]).await else {
        return Ok(());
    };
    match rerun_seen(via, repo, job_id).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(e),
        Err(unread) => Err(e.context(format!(
            "whether the job runs again could not be read ({unread:#})"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A fake `gh` whose every POST fails; `reads` answers what is read after it.
    fn failing(dir: &std::path::Path, reads: &str) -> String {
        let gh = dir.join("gh");
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n*'-X POST'*) echo 'gh: HTTP 502' >&2; exit 1;;\n{reads}\n*) exit 3;;\nesac\n"
            ),
        );
        gh.display().to_string()
    }

    fn via(program: &str) -> Via<'_> {
        Via {
            program,
            limit: Duration::from_secs(10),
        }
    }

    #[tokio::test]
    async fn a_failed_comment_counts_only_when_the_pr_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let body = "by x\n\nVERDICT: READY abc";
        let there = r#"*comments*) printf '%s\n' '"old"' '"by x\n\nVERDICT: READY abc"';;"#;
        for (reads, posted) in [
            (there, true),
            (r#"*comments*) echo '"by x"';;"#, false),
            ("*comments*) exit 1;;", false),
        ] {
            let gh = failing(dir.path(), reads);
            let got = post_comment(via(&gh), "o/r", 7, body).await;
            assert_eq!(got.is_ok(), posted, "{reads}: {got:?}");
            if let Err(e) = got {
                assert!(format!("{e:#}").contains("HTTP 502"), "{e:#}");
            }
        }
    }

    #[tokio::test]
    async fn a_failed_rerun_counts_only_when_that_job_runs_again() {
        let dir = tempfile::tempdir().unwrap();
        let old = r#"*actions/jobs/5) echo '{"run_id":9,"run_attempt":1,"name":"build","started_at":"t0"}';;"#;
        let latest = |attempt: u32, status: &str, at: &str| {
            format!(
                "{old}\n*actions/runs/9/jobs*) echo '{{\"jobs\":[{{\"run_attempt\":{attempt},\"name\":\"build\",\"status\":\"{status}\",\"started_at\":\"{at}\"}}]}}';;"
            )
        };
        for (reads, runs) in [
            (latest(2, "queued", "t0"), true),
            (latest(2, "completed", "t1"), true),
            // Carried over by another job's re-run.
            (latest(2, "completed", "t0"), false),
            (latest(1, "queued", "t1"), false),
            (format!("{old}\n*actions/runs/9/jobs*) exit 1;;"), false),
        ] {
            let gh = failing(dir.path(), &reads);
            let got = rerun_job(via(&gh), "o/r", "5").await;
            assert_eq!(got.is_ok(), runs, "{reads}: {got:?}");
        }
    }
}
