//! GitHub's answers to [`crate::forge`]'s reads of a merge.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

use super::answer;
use crate::forge::{CheckRun, HeadBranch, MergeView, NotFound, Via, enc};

async fn ask(via: Via<'_>, args: &[&str]) -> Result<String> {
    answer(via.program, args, &[], via.limit).await
}

pub(in crate::forge) async fn merge_view(via: Via<'_>, repo: &str, pr: u64) -> Result<MergeView> {
    let n = pr.to_string();
    let fields = "state,headRefOid,baseRefName,mergeable,mergeCommit,title";
    let out = ask(via, &["pr", "view", &n, "-R", repo, "--json", fields]).await?;
    let v: Value = serde_json::from_str(&out).context("gh pr view: bad JSON")?;
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let view = MergeView {
        state: s("state"),
        head: s("headRefOid"),
        base: s("baseRefName"),
        mergeable: s("mergeable"),
        commit: v["mergeCommit"]["oid"].as_str().map(str::to_string),
        title: crate::event::ForgeTitle::said(&s("title")),
    };
    if view.head.is_empty() || view.base.is_empty() {
        bail!("gh pr view {n} -R {repo}: no head or base branch in {out}");
    }
    Ok(view)
}

pub(in crate::forge) async fn base_branch(via: Via<'_>, repo: &str, pr: u64) -> Result<String> {
    let n = pr.to_string();
    let args = ["pr", "view", &n, "-R", repo, "--json", "baseRefName"];
    let out = ask(via, &args).await?;
    let v: Value = serde_json::from_str(&out).context("gh pr view: bad JSON")?;
    let Some(base) = v["baseRefName"].as_str().filter(|b| !b.is_empty()) else {
        bail!("gh pr view {n} -R {repo}: no base branch in {out}");
    };
    Ok(base.to_string())
}

pub(in crate::forge) async fn head_sha(via: Via<'_>, repo: &str, pr: u64) -> Result<String> {
    let n = pr.to_string();
    let args = [
        "pr",
        "view",
        &n,
        "-R",
        repo,
        "--json",
        "headRefOid",
        "-q",
        ".headRefOid",
    ];
    ask(via, &args).await
}

pub(in crate::forge) async fn head_branch(via: Via<'_>, repo: &str, pr: u64) -> Result<HeadBranch> {
    let n = pr.to_string();
    let fields = "headRefName,isCrossRepository";
    let out = ask(via, &["pr", "view", &n, "-R", repo, "--json", fields]).await?;
    let v: Value = serde_json::from_str(&out).context("gh pr view: bad JSON")?;
    Ok(HeadBranch {
        name: v["headRefName"].as_str().map(str::to_string),
        elsewhere: v["isCrossRepository"].as_bool(),
    })
}

/// The raw contents of the file at `url`; `None` for a 404.
async fn raw(via: Via<'_>, url: &str) -> Result<Option<String>> {
    let accept = "Accept: application/vnd.github.raw+json";
    match ask(via, &["api", "-H", accept, url]).await {
        Ok(src) => Ok(Some(src)),
        Err(e) if e.downcast_ref::<NotFound>().is_some() => Ok(None),
        Err(e) => Err(e),
    }
}

pub(in crate::forge) async fn file(
    via: Via<'_>,
    repo: &str,
    path: &str,
    at: &str,
) -> Result<Option<String>> {
    let url = if at.is_empty() {
        format!("repos/{repo}/contents/{path}")
    } else {
        format!("repos/{repo}/contents/{path}?ref={}", enc(at))
    };
    raw(via, &url).await
}

/// The contents API URL of `path` at `base`: the path percent-encoded (keeping `/`), so a `?`,
/// `#`, `%` or `&` in it cannot corrupt the query or the `ref` that pins the lookup.
fn contents_url(repo: &str, path: &str, base: &str) -> String {
    format!("repos/{repo}/contents/{}?ref={}", enc(path), enc(base))
}

pub(in crate::forge) async fn entry_at(
    via: Via<'_>,
    repo: &str,
    path: &str,
    at: &str,
) -> Result<(String, String, String)> {
    let url = contents_url(repo, path, at);
    let jq = "[.type, .sha, (.submodule_git_url // \"\")] | @json";
    let out = ask(via, &["api", &url, "--jq", jq]).await?;
    serde_json::from_str(out.trim()).context("gh api contents: bad JSON")
}

pub(in crate::forge) async fn submodule_patches(
    via: Via<'_>,
    repo: &str,
    pr: u64,
) -> Result<Vec<(String, String)>> {
    let files = format!("repos/{repo}/pulls/{pr}/files");
    let jq = ".[] | select((.patch // \"\") | startswith(\"@@ -1 +1 @@\\n-Subproject commit \")) | [.filename, .patch] | @json";
    let out = ask(via, &["api", "--paginate", &files, "--jq", jq]).await?;
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| serde_json::from_str(line).context("gh api pulls/files: bad JSON"))
        .collect()
}

pub(in crate::forge) async fn changed_paths(
    via: Via<'_>,
    repo: &str,
    pr: u64,
) -> Result<Vec<String>> {
    let files = format!("repos/{repo}/pulls/{pr}/files");
    let jq = ".[] | .filename, (.previous_filename // empty)";
    let out = ask(via, &["api", "--paginate", &files, "--jq", jq]).await?;
    Ok(out.lines().map(String::from).collect())
}

pub(in crate::forge) async fn compare(
    via: Via<'_>,
    repo: &str,
    from: &str,
    to: &str,
) -> Result<String> {
    let url = format!("repos/{repo}/compare/{from}...{to}");
    ask(via, &["api", &url, "--jq", ".status"]).await
}

pub(in crate::forge) async fn pr_body(via: Via<'_>, repo: &str, pr: u64) -> Result<String> {
    let n = pr.to_string();
    let args = [
        "pr", "view", &n, "-R", repo, "--json", "body", "--jq", ".body",
    ];
    ask(via, &args).await
}

pub(in crate::forge) async fn pr_body_in_json(via: Via<'_>, repo: &str, pr: u64) -> Result<String> {
    let n = pr.to_string();
    let args = ["pr", "view", &n, "-R", repo, "--json", "body"];
    let v: Value = serde_json::from_str(&ask(via, &args).await?)?;
    Ok(v["body"].as_str().unwrap_or_default().to_string())
}

pub(in crate::forge) async fn is_draft(via: Via<'_>, repo: &str, pr: u64) -> Result<bool> {
    let n = pr.to_string();
    let args = ["pr", "view", &n, "-R", repo, "--json", "isDraft"];
    let v: Value = serde_json::from_str(&ask(via, &args).await?)?;
    Ok(v["isDraft"].as_bool() == Some(true))
}

pub(in crate::forge) async fn pr_labels(via: Via<'_>, repo: &str, pr: u64) -> Result<Vec<String>> {
    let n = pr.to_string();
    let args = [
        "pr",
        "view",
        &n,
        "-R",
        repo,
        "--json",
        "labels",
        "--jq",
        ".labels[].name",
    ];
    Ok(ask(via, &args).await?.lines().map(String::from).collect())
}

pub(in crate::forge) async fn required_checks(via: Via<'_>, repo: &str, pr: u64) -> Result<String> {
    let n = pr.to_string();
    let args = [
        "pr",
        "checks",
        &n,
        "-R",
        repo,
        "--required",
        "--json",
        "name,bucket,link",
    ];
    answer(via.program, &args, &[1, 8], via.limit).await
}

#[derive(Deserialize)]
struct Runs {
    check_runs: Vec<CheckRun>,
}

pub(in crate::forge) async fn check_runs(
    via: Via<'_>,
    repo: &str,
    sha: &str,
    name: &str,
) -> Result<Vec<CheckRun>> {
    let url = format!(
        "repos/{repo}/commits/{sha}/check-runs?per_page=100&check_name={}",
        enc(name)
    );
    let runs: Runs = serde_json::from_str(&ask(via, &["api", &url]).await?)?;
    Ok(runs.check_runs)
}

pub(in crate::forge) async fn in_merge_queue(
    via: Via<'_>,
    repo: &str,
    pr: u64,
) -> Result<Option<(bool, String)>> {
    let Some((owner, name)) = repo.split_once('/') else {
        return Ok(None);
    };
    let args = [
        "api",
        "graphql",
        "-f",
        "query=query($o:String!,$r:String!,$n:Int!){repository(owner:$o,name:$r){pullRequest(number:$n){isInMergeQueue headRefOid}}}",
        "-f",
        &format!("o={owner}"),
        "-f",
        &format!("r={name}"),
        "-F",
        &format!("n={pr}"),
    ];
    let v: Value = serde_json::from_str(&ask(via, &args).await?)?;
    let pr = &v["data"]["repository"]["pullRequest"];
    let queued = pr["isInMergeQueue"].as_bool();
    let head = pr["headRefOid"].as_str().map(str::to_string);
    Ok(queued.zip(head))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_contents_url_encodes_a_path_with_query_significant_characters() {
        assert_eq!(
            contents_url("o/r", "vendor/a?b#c%d&ref=x", "main"),
            "repos/o/r/contents/vendor/a%3Fb%23c%25d%26ref%3Dx?ref=main"
        );
    }
}
