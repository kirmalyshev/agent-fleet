//! What `doctor`'s orphan-PR check asks of `gh`, and its one write: closing a PR.

use anyhow::{Context, Result};
use serde_json::Value;

use super::text;

pub(super) async fn json(bin: &str, args: &[&str]) -> Result<Value> {
    let out = text(bin, args).await?;
    serde_json::from_str(&out).with_context(|| format!("gh {}: bad JSON", args.join(" ")))
}

/// The first 100 open PRs of `repo`, only the `gh` account's when `mine`.
pub async fn orphan_open_prs(bin: &str, repo: &str, mine: bool) -> Result<Value> {
    let mut args = vec![
        "pr",
        "list",
        "-R",
        repo,
        "--state",
        "open",
        "--limit",
        "100",
        "--json",
        "number,headRefName,headRefOid,isDraft,updatedAt,closingIssuesReferences,files",
    ];
    if mine {
        args.extend(["--author", "@me"]);
    }
    json(bin, &args).await
}

/// The last 100 merged PRs of `repo`, with the issues each closed.
pub async fn orphan_merged_prs(bin: &str, repo: &str) -> Result<Value> {
    let args = [
        "pr",
        "list",
        "-R",
        repo,
        "--state",
        "merged",
        "--limit",
        "100",
        "--json",
        "number,closingIssuesReferences",
    ];
    json(bin, &args).await
}

/// The last 300 issues of `repo`, with each one's state.
pub async fn orphan_issues(bin: &str, repo: &str) -> Result<Value> {
    let args = [
        "issue",
        "list",
        "-R",
        repo,
        "--state",
        "all",
        "--limit",
        "300",
        "--json",
        "number,state",
    ];
    json(bin, &args).await
}

/// The PR `n` as it is now: its head commit, head branch and state.
pub async fn orphan_pr_now(bin: &str, repo: &str, n: u64) -> Result<Value> {
    let n = n.to_string();
    let args = [
        "pr",
        "view",
        &n,
        "-R",
        repo,
        "--json",
        "headRefOid,headRefName,state",
    ];
    json(bin, &args).await
}

/// Closes the PR `n` with `comment`. Its branch stays.
pub async fn close_orphan_pr(bin: &str, repo: &str, n: u64, comment: &str) -> Result<()> {
    let n = n.to_string();
    let args = ["pr", "close", &n, "-R", repo, "--comment", comment];
    text(bin, &args).await?;
    Ok(())
}

/// The open PRs of `repo` whose head is `branch`.
pub async fn open_prs_of_branch(bin: &str, repo: &str, branch: &str) -> Result<Value> {
    let args = [
        "pr", "list", "-R", repo, "--head", branch, "--state", "open", "--json", "number",
    ];
    json(bin, &args).await
}
