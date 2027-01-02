//! How the fleet starts `gh` where the caller has no time limit of its own: never without one
//! (#1724). What an answer, or none, means is the caller's.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::Path;
use std::process::Output;
use std::time::Duration;

use super::Headed;

mod answer;
pub(super) mod changes;
pub(super) mod issues;
pub(super) mod orphans;
pub(super) mod reads;
pub(super) mod states;
pub(super) mod writes;
use answer::answer;

#[cfg(test)]
thread_local! {
    /// This test names a repository of GitHub, and must not ask GitHub about it.
    pub(crate) static NO_GH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The program this test has in the place of `gh`.
    pub(crate) static GH_HERE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// The `gh` to run: what `AGENT_FLEET_GH` names, else `gh` from the PATH.
pub fn bin() -> String {
    #[cfg(test)]
    if NO_GH.get() {
        return "/no/gh/in/this/test".into();
    }
    #[cfg(test)]
    if let Some(gh) = GH_HERE.with_borrow(Clone::clone) {
        return gh;
    }
    std::env::var("AGENT_FLEET_GH").unwrap_or_else(|_| "gh".into())
}

/// What to say of `gh`'s sign-in; `None` when it is signed in. `gh auth status` fails alike for a
/// refused token and for no network, so "not signed in" is said only on proof: no account at
/// all, or GitHub's own refusal. Nothing `gh` printed is repeated: it names accounts.
pub(super) fn sign_in(gh: &Path, limit: std::time::Duration) -> Option<String> {
    let unchecked = "could not check that `gh` is signed in: run `gh auth status`";
    let Ok(c) = command(&gh.to_string_lossy(), &["auth", "status"]) else {
        return Some(unchecked.into());
    };
    let Ok(out) = crate::kill::limited_sync(c, limit) else {
        return Some(unchecked.into());
    };
    if out.status.success() {
        return None;
    }
    let said = [out.stdout, out.stderr].concat();
    let said = String::from_utf8_lossy(&said);
    // Another account that works leaves open which of them `gh` uses.
    let refused = said.contains("not logged into any")
        || (said.contains("Bad credentials") && !said.contains("Logged in to"));
    Some(if refused {
        "`gh` is not signed in: run `gh auth login`".into()
    } else {
        unchecked.into()
    })
}

/// `gh pr list` of every pull request whose source is `branch` of `repo` itself, closed and
/// merged too. `--head` matches the name alone, so a fork's are left out: anybody opens one.
pub(super) fn pulls_of_branch(
    bin: &str,
    repo: &str,
    branch: &str,
    limit: Duration,
) -> Result<Vec<super::BranchPull>> {
    let fields = "number,url,headRefOid,state,isCrossRepository";
    let args = [
        "pr", "list", "-R", repo, "--head", branch, "--state", "all", "--json", fields,
    ];
    let said = ran(command(bin, &args)?, limit)?;
    let found: Vec<Value> = serde_json::from_str(&said).context("gh pr list: bad JSON")?;
    found
        .iter()
        .filter(|p| p["isCrossRepository"] == false)
        .map(|p| {
            Ok(super::BranchPull {
                number: p["number"].as_u64().context("gh listed no number")?,
                url: p["url"].as_str().context("gh listed no url")?.to_string(),
                head: p["headRefOid"].as_str().map(String::from),
                open: p["state"] == "OPEN",
            })
        })
        .collect()
}

/// `gh pr create`, the body from a file.
pub(super) fn create_pull(
    bin: &str,
    repo: &str,
    branch: &str,
    base: &str,
    title: &str,
    body: &str,
    limit: Duration,
) -> Result<super::BranchPull> {
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), body)?;
    let path = file.path().to_str().context("a temporary path")?;
    let args = [
        "pr",
        "create",
        "-R",
        repo,
        "--head",
        branch,
        "--base",
        base,
        "--title",
        title,
        "--body-file",
        path,
    ];
    let said = ran(command(bin, &args)?, limit)?;
    let url = said.split_whitespace().last().unwrap_or_default();
    let number = url.rsplit('/').next().and_then(|n| n.parse().ok());
    Ok(super::BranchPull {
        number: number.with_context(|| format!("gh pr create named no pull request: {said}"))?,
        url: url.to_string(),
        head: None,
        open: true,
    })
}

/// `cmd`'s stdout within `limit`; Err carries what it said.
fn ran(cmd: std::process::Command, limit: Duration) -> Result<String> {
    let out = crate::kill::limited_sync(cmd, limit).context("run gh")?;
    if !out.status.success() {
        bail!("gh: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `gh api repos/<repo>/commits/<sha>/pulls`, counting the closed PRs headed at `sha`.
pub(super) async fn closed_prs_headed(
    gh: &str,
    repo: &str,
    sha: &str,
    limit: Duration,
) -> Result<u32, String> {
    let jq = format!(r#"[.[] | select(.head.sha == "{sha}" and .state == "closed")] | length"#);
    pulls_of(gh, repo, sha, &jq, limit)
        .await?
        .parse::<u32>()
        .map_err(|_| "gh: no count".into())
}

/// The same question, with whether one of them is merged.
pub(super) async fn headed(
    gh: &str,
    repo: &str,
    sha: &str,
    limit: Duration,
) -> Result<Headed, String> {
    let jq = format!(
        r#"[.[] | select(.head.sha == "{sha}" and .state == "closed")] | if any(.merged_at != null) then "merged" elif length > 0 then "closed" else "none" end"#
    );
    match pulls_of(gh, repo, sha, &jq, limit).await?.as_str() {
        "merged" => Ok(Headed::Merged),
        "closed" => Ok(Headed::Closed),
        "none" => Ok(Headed::No),
        _ => Err("gh: no answer".into()),
    }
}

/// What `jq` makes of the pull requests GitHub has for the commit `sha`.
async fn pulls_of(
    gh: &str,
    repo: &str,
    sha: &str,
    jq: &str,
    limit: Duration,
) -> Result<String, String> {
    let path = format!("repos/{repo}/commits/{sha}/pulls");
    let args = ["api", &path, "--jq", jq];
    let c = tokio::process::Command::from(command(gh, &args).map_err(|e| format!("{e:#}"))?);
    let out = crate::kill::limited(c, limit)
        .await
        .map_err(|e| format!("gh: {e:#}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("gh: {}", err.lines().next().unwrap_or("failed")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `bin args`, the only way a `gh` command is made (`tests/forge_gate.rs`): refused when the
/// arguments name a repository that is not on GitHub. This gate is not a proof; what proves
/// work safe to delete asks `forge::for_proof` first.
pub fn command(bin: &str, args: &[&str]) -> Result<std::process::Command> {
    if let Some(repo) = about(args) {
        crate::forge::require_github(&repo)?;
    }
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args);
    Ok(cmd)
}

/// The repository `args` ask about; `None` for a call about none (`auth`, `--version`).
fn about(args: &[&str]) -> Option<String> {
    let after = |flags: &[&str]| {
        let i = args.iter().position(|a| flags.contains(a))?;
        args.get(i + 1).map(|r| r.to_string())
    };
    let field = |name: &str| args.iter().find_map(|a| a.strip_prefix(name));
    after(&["-R", "--repo"])
        .or_else(|| {
            let path = args.iter().find_map(|a| a.strip_prefix("repos/"))?;
            let mut parts = path.split(['/', '?']);
            Some(format!("{}/{}", parts.next()?, parts.next()?))
        })
        .or_else(|| Some(format!("{}/{}", field("owner=")?, field("name=")?)))
}

/// How long one `gh` may run.
pub const LIMIT: Duration = Duration::from_secs(60);

/// `gh args` run to its end, whatever its exit code; Err when it did not start or did not end
/// within `limit` (`timed_out`), its whole process group killed.
pub async fn output(bin: &str, args: &[&str], limit: Duration) -> Result<Output> {
    let cmd = tokio::process::Command::from(command(bin, args)?);
    crate::kill::limited(cmd, limit)
        .await
        .with_context(|| format!("run gh {}", args.join(" ")))
}

/// `gh args`' stdout; Err carries its stderr.
pub async fn text(bin: &str, args: &[&str]) -> Result<String> {
    let out = output(bin, args, LIMIT).await?;
    if !out.status.success() {
        bail!(
            "gh {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub(super) async fn runs_started_by(
    bin: &str,
    repo: &str,
    branch: &str,
    event: &str,
    fields: &str,
    limit: usize,
) -> Result<Vec<serde_json::Value>> {
    let limit = limit.to_string();
    let args = [
        "run", "list", "-R", repo, "--limit", &limit, "--event", event, "--branch", branch,
        "--json", fields,
    ];
    serde_json::from_str(&text(bin, &args).await?).context("gh run list: bad JSON")
}

pub(super) async fn clock_and_calls(
    bin: &str,
    repo: &str,
) -> Result<(chrono::DateTime<chrono::Utc>, u64)> {
    let out = text(bin, &["api", "-i", &format!("repos/{repo}")]).await?;
    let header = |name: &str| {
        let mut head = out.lines().take_while(|l| !l.trim().is_empty());
        head.find_map(|l| {
            let (key, value) = l.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    };
    let date = header("date").context("GitHub gave no date")?;
    let date = chrono::DateTime::parse_from_rfc2822(date)?;
    let left = header("x-ratelimit-remaining").context("no count of calls")?;
    Ok((date.with_timezone(&chrono::Utc), left.parse()?))
}

pub(super) async fn runs_that_are(bin: &str, repo: &str, status: &str) -> Result<Vec<Value>> {
    runs(bin, repo, &format!("status={status}")).await
}

pub(super) async fn runs_on(bin: &str, repo: &str, branch: &str) -> Result<Vec<Value>> {
    let branch = super::enc(branch).replace('/', "%2F");
    runs(bin, repo, &format!("branch={branch}")).await
}

pub(super) async fn run_now(bin: &str, repo: &str, run: u64) -> Result<Value> {
    let path = format!("repos/{repo}/actions/runs/{run}");
    serde_json::from_str(&text(bin, &["api", &path]).await?).context("gh api: bad JSON")
}

async fn runs(bin: &str, repo: &str, of: &str) -> Result<Vec<Value>> {
    let path = format!("repos/{repo}/actions/runs?{of}&per_page=100");
    let said: Value = serde_json::from_str(&text(bin, &["api", &path]).await?)?;
    let runs = said["workflow_runs"].as_array();
    Ok(runs.context("no list of runs")?.clone())
}

pub(super) async fn run_jobs(bin: &str, repo: &str, run: u64) -> Result<Value> {
    let path = format!("repos/{repo}/actions/runs/{run}/jobs?per_page=100");
    serde_json::from_str(&text(bin, &["api", &path]).await?).context("gh api: bad JSON")
}

pub(super) async fn cancel_run(bin: &str, repo: &str, run: u64) -> Result<()> {
    let path = format!("repos/{repo}/actions/runs/{run}/cancel");
    text(bin, &["api", "-X", "POST", &path]).await?;
    Ok(())
}

pub(super) async fn workflow(bin: &str, repo: &str, id: u64) -> Result<(String, String)> {
    let at = format!("repos/{repo}/actions/workflows/{id}");
    let out = answer::answer(bin, &["api", &at], &[], LIMIT).await?;
    let v: Value = serde_json::from_str(&out).context("gh api: bad JSON")?;
    let state = v["state"].as_str().context("the workflow has no state")?;
    let path = v["path"].as_str().unwrap_or_default();
    Ok((state.to_string(), path.to_string()))
}

pub(super) async fn closed_prs(bin: &str, repo: &str, base: &str, n: usize) -> Result<Value> {
    let path = format!(
        "repos/{repo}/pulls?state=closed&base={base}&sort=updated&direction=desc&per_page={n}"
    );
    serde_json::from_str(&text(bin, &["api", &path]).await?).context("gh api: bad JSON")
}

pub(super) async fn annotations(bin: &str, repo: &str, job: u64) -> Result<Value> {
    let path = format!("repos/{repo}/check-runs/{job}/annotations?per_page=100");
    serde_json::from_str(&text(bin, &["api", &path]).await?).context("gh api: bad JSON")
}

pub(super) async fn run_of(bin: &str, repo: &str, id: u64) -> Result<Value> {
    let id = id.to_string();
    let fields = "workflowName,conclusion,event,headBranch";
    let args = ["run", "view", &id, "-R", repo, "--json", fields];
    serde_json::from_str(&text(bin, &args).await?).context("gh run view: bad JSON")
}

pub(super) async fn default_branch(bin: &str, repo: &str) -> Result<String> {
    let path = format!("repos/{repo}");
    let branch = text(bin, &["api", &path, "--jq", ".default_branch"]).await?;
    Ok(branch.trim().to_string())
}

pub(super) async fn answers_for(bin: &str, repo: &str) -> Result<()> {
    text(bin, &["api", &format!("repos/{repo}"), "--jq", ".id"]).await?;
    Ok(())
}

pub(super) async fn names_in(
    bin: &str,
    repo: &str,
    branch: &str,
    dir: &str,
) -> Result<Vec<String>> {
    let dir = match dir {
        "" => String::new(),
        dir => format!("/{}", super::enc(dir)),
    };
    let at = format!("repos/{repo}/contents{dir}?ref={}", super::enc(branch));
    let out = answer::answer(bin, &["api", &at, "--jq", ".[].name"], &[], LIMIT).await?;
    Ok(out.lines().map(String::from).collect())
}

pub(super) async fn last_commit_of(
    bin: &str,
    repo: &str,
    branch: &str,
    path: &str,
) -> Result<Option<String>> {
    let (path, branch) = (super::enc(path), super::enc(branch));
    let at = format!("repos/{repo}/commits?path={path}&sha={branch}&per_page=1");
    let out = text(bin, &["api", &at, "--jq", ".[0].sha // empty"]).await?;
    Ok(Some(out.trim().to_string()).filter(|s| !s.is_empty()))
}

pub(super) async fn compare_status(
    bin: &str,
    repo: &str,
    base: &str,
    head: &str,
) -> Result<String> {
    let at = format!("repos/{repo}/compare/{base}...{head}");
    let out = text(bin, &["api", &at, "--jq", ".status"]).await?;
    Ok(out.trim().to_string())
}

/// `gh issue view`, as [`crate::forge::issue`] answers it.
pub(super) async fn issue(bin: &str, repo: &str, n: u64) -> Result<super::Issue> {
    let n = n.to_string();
    let args = [
        "issue",
        "view",
        &n,
        "-R",
        repo,
        "--json",
        "title,body,labels",
    ];
    let out = text(bin, &args).await?;
    let v: Value = serde_json::from_str(&out).context("gh issue view: bad JSON")?;
    Ok(super::Issue {
        title: v["title"].as_str().unwrap_or_default().to_string(),
        body: v["body"].as_str().unwrap_or_default().to_string(),
        labels: v["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["name"].as_str().map(str::to_string))
            .collect(),
    })
}

/// Whether `gh issue view --json state` says the issue is closed; `None` when it says nothing
/// usable.
fn closed_in(json: &[u8]) -> Option<bool> {
    let v: Value = serde_json::from_slice(json).ok()?;
    Some(v["state"].as_str()?.eq_ignore_ascii_case("closed"))
}

/// As [`crate::forge::issue_closed`] answers it.
pub(super) async fn issue_closed(bin: &str, repo: &str, n: &str) -> Option<bool> {
    let args = ["issue", "view", n, "-R", repo, "--json", "state"];
    let c = tokio::process::Command::from(command(bin, &args).ok()?);
    let limit = Duration::from_secs(20);
    let out = crate::kill::limited(c, limit).await.ok()?;
    out.status.success().then(|| closed_in(&out.stdout))?
}

/// Whether `gh`'s error says the number is no pull request: an issue, or nothing.
fn no_such_pr(stderr: &str) -> bool {
    stderr.contains("Could not resolve to a PullRequest")
}

/// Whether `gh`'s error says there is no such repository, or none this account may see.
pub(super) fn no_such_repo(stderr: &str) -> bool {
    stderr.contains("Could not resolve to a Repository")
}

/// As [`crate::forge::not_a_pr`] answers it.
pub(super) async fn not_a_pr(bin: &str, repo: &str, n: u64) -> Option<super::NotAPr> {
    let n = n.to_string();
    let args = ["pr", "view", &n, "-R", repo, "--json", "state"];
    let cmd = tokio::process::Command::from(command(bin, &args).ok()?);
    let out = crate::kill::limited(cmd, Duration::from_secs(15))
        .await
        .ok()
        .filter(|out| !out.status.success())?;
    let said = String::from_utf8_lossy(&out.stderr);
    if no_such_pr(&said) {
        Some(super::NotAPr::Number)
    } else {
        no_such_repo(&said).then_some(super::NotAPr::Repository)
    }
}

/// As [`crate::forge::pr_open`] answers it.
pub(super) async fn pr_open(bin: &str, repo: &str, pr: u64) -> Result<bool> {
    let n = pr.to_string();
    let args = ["pr", "view", &n, "-R", repo, "--json", "state"];
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::from(command(bin, &args)?)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .with_context(|| format!("gh pr view {n} -R {repo}: timed out"))?
    .with_context(|| format!("run gh pr view {n} -R {repo}"))?;
    if !out.status.success() {
        bail!(
            "gh pr view {n} -R {repo}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let v: Value = serde_json::from_slice(&out.stdout).context("gh pr view: bad JSON")?;
    Ok(v["state"].as_str() == Some("OPEN"))
}

/// As [`crate::forge::pr_commits`] answers it.
pub(super) async fn pr_commits(bin: &str, repo: &str, pr: u64) -> Result<super::PrCommits> {
    let n = pr.to_string();
    let args = ["pr", "view", &n, "-R", repo, "--json", "headRefOid,commits"];
    let cmd = tokio::process::Command::from(command(bin, &args)?);
    let out = crate::kill::limited(cmd, Duration::from_secs(10)).await?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let v: Value = serde_json::from_slice(&out.stdout).context("gh pr view: bad JSON")?;
    let head = v["headRefOid"].as_str().unwrap_or_default().to_string();
    let listed = v["commits"].as_array().map_or(&[][..], Vec::as_slice);
    if head.is_empty() || listed.is_empty() {
        bail!("gh answered no head or no commits");
    }
    Ok(super::PrCommits {
        head,
        commits: listed
            .iter()
            .filter_map(|c| c["oid"].as_str().map(str::to_string))
            .collect(),
        // GitHub lists the first 100 commits.
        cut: listed.len() >= 100,
    })
}

/// The fields of one open PR the tick reads.
const PR_FIELDS: &str = "number,title,headRefName,headRefOid,isDraft,url,mergeable,statusCheckRollup,reviewDecision,\
     baseRefName";

/// One `gh pr` call of the tick. `gh` is a network call; an unbounded one would make the cheap
/// script the hang it exists to prevent.
async fn pr_json<T: serde::de::DeserializeOwned>(bin: &str, args: &[&str]) -> Result<T> {
    let args: Vec<&str> = ["pr"].iter().chain(args).copied().collect();
    let cmd = tokio::process::Command::from(command(bin, &args)?);
    let out = crate::kill::limited(cmd, Duration::from_secs(15)).await?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// As [`crate::forge::open_prs`] answers it.
pub(super) async fn open_prs(bin: &str, repo: &str, mine: bool) -> Result<Vec<super::OpenPr>> {
    let limit = super::OPEN_PRS_LIMIT.to_string();
    let mut args = vec![
        "list", "-R", repo, "--state", "open", "--limit", &limit, "--json", PR_FIELDS,
    ];
    if mine {
        args.extend(["--author", "@me"]);
    }
    pr_json(bin, &args).await
}

/// As [`crate::forge::open_prs_now`] answers it.
pub(super) fn open_prs_now(bin: &str, repo: &str, mine: bool) -> Result<Vec<super::OpenPr>> {
    let limit = super::OPEN_PRS_LIMIT.to_string();
    let args = [
        "pr", "list", "-R", repo, "--state", "open", "--limit", &limit,
    ];
    let mut c = command(bin, &args)?;
    c.args([
        "--json",
        "number,title,headRefName,isDraft,url,mergeable,statusCheckRollup",
    ]);
    if mine {
        c.args(["--author", "@me"]);
    }
    let out = crate::kill::limited_sync(c, LIMIT).context("run gh pr list")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// As [`crate::forge::open_pr`] answers it.
pub(super) async fn open_pr(bin: &str, repo: &str, n: u64) -> Result<super::OpenPr> {
    let n = n.to_string();
    pr_json(bin, &["view", &n, "-R", repo, "--json", PR_FIELDS]).await
}

/// As [`crate::forge::open_heads`] answers it.
pub(super) async fn open_heads(bin: &str, repo: &str, limit: usize) -> Result<Vec<super::Head>> {
    let limit = limit.to_string();
    let fields = "number,headRefName,isCrossRepository";
    let args = [
        "list", "-R", repo, "--state", "open", "--limit", &limit, "--json", fields,
    ];
    pr_json(bin, &args).await
}

/// The stdout of `gh pr list` run to its end within `limit`.
fn listed(c: std::process::Command, limit: Duration) -> Result<Vec<u8>> {
    let out = crate::kill::limited_sync(c, limit).context("gh pr list")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

/// As [`crate::forge::own_prs`] answers it.
pub(super) fn own_prs(bin: &str, repo: &str, limit: Duration) -> Result<Vec<super::Pr>> {
    let args = [
        "pr", "list", "-R", repo, "--state", "all", "--author", "@me",
    ];
    let mut c = command(bin, &args)?;
    c.args([
        "--limit",
        "1000",
        "--json",
        "headRefName,state,headRefOid,number",
    ]);
    Ok(serde_json::from_slice(&listed(c, limit)?)?)
}

/// As [`crate::forge::merged_prs_of`] answers it.
pub(super) fn merged_prs_of(
    bin: &str,
    repo: &str,
    branch: &str,
    limit: Duration,
) -> Result<Vec<super::Pr>> {
    let args = [
        "pr", "list", "-R", repo, "--head", branch, "--state", "merged",
    ];
    let mut c = command(bin, &args)?;
    c.args(["--json", "headRefName,state,headRefOid,number"]);
    serde_json::from_slice(&listed(c, limit)?).context("gh pr list: bad JSON")
}

/// As [`crate::forge::open_heads_now`] answers it.
pub(super) fn open_heads_now(
    bin: &str,
    repo: &str,
    max: usize,
    limit: Duration,
) -> Result<Vec<super::Head>> {
    let max = max.to_string();
    let args = ["pr", "list", "-R", repo, "--state", "open", "--limit", &max];
    let mut c = command(bin, &args)?;
    let fields = "number,headRefName,isCrossRepository,headRefOid,reviewDecision";
    c.args(["--json", fields]);
    let out = crate::kill::limited_sync(c, limit).context("gh pr list")?;
    if !out.status.success() {
        bail!(
            "gh pr list: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    serde_json::from_slice(&out.stdout).context("gh pr list: bad JSON")
}

/// As [`crate::forge::ended_pr`] answers it.
pub(super) async fn ended_pr(bin: &str, repo: &str, pr: u64) -> Result<Option<super::Ended>> {
    use crate::event::PrPhase;
    let n = pr.to_string();
    let fields = "state,headRefOid,baseRefName,statusCheckRollup,title";
    let args = ["pr", "view", &n, "-R", repo, "--json", fields];
    let cmd = tokio::process::Command::from(command(bin, &args)?);
    let out = crate::kill::limited(cmd, Duration::from_secs(15)).await?;
    let v: serde_json::Value = if out.status.success() {
        serde_json::from_slice(&out.stdout)?
    } else if no_such_pr(&String::from_utf8_lossy(&out.stderr)) {
        serde_json::json!({ "state": "CLOSED" })
    } else {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    };
    let state = match v["state"].as_str() {
        Some("MERGED") => PrPhase::Merged,
        Some("CLOSED") => PrPhase::Closed,
        _ => return Ok(None),
    };
    let head = v["headRefOid"].as_str().map(str::to_string);
    let seen = super::OpenPr {
        number: pr,
        title: String::new(),
        branch: String::new(),
        draft: false,
        url: String::new(),
        mergeable: String::new(),
        checks: serde_json::from_value(v["statusCheckRollup"].clone()).unwrap_or_default(),
        head: head.clone().unwrap_or_default(),
        review: String::new(),
        base: v["baseRefName"].as_str().unwrap_or_default().to_string(),
    };
    Ok(Some(super::Ended {
        state: crate::event::PrState {
            repo: repo.to_string(),
            pr,
            state,
            head,
            checks: None,
            review: None,
            mergeable: None,
            ci: None,
            title: v["title"].as_str().and_then(crate::event::ForgeTitle::said),
        },
        pr: seen,
    }))
}

/// Whether `e` is a `gh` that gave no answer in time: a write it was asked for may have happened.
pub fn timed_out(e: &anyhow::Error) -> bool {
    e.downcast_ref::<crate::kill::TimedOut>().is_some()
}

/// Maps a `github.com` URL to its REST API endpoint for `gh api`, when the path is a known
/// repository resource (#2351). Non-repository paths return `None` so callers treat them as
/// unknown rather than dead.
pub(super) fn link_api_path(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    if !host.eq_ignore_ascii_case("github.com") && !host.eq_ignore_ascii_case("www.github.com") {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    let [owner, repo, rest @ ..] = segs.as_slice() else {
        return None;
    };
    const NON_REPOS: [&str; 9] = [
        "settings",
        "orgs",
        "organizations",
        "users",
        "login",
        "notifications",
        "marketplace",
        "sponsors",
        "enterprise",
    ];
    if NON_REPOS.iter().any(|n| owner.eq_ignore_ascii_case(n)) {
        return None;
    }
    match rest {
        [] => Some(format!("repos/{owner}/{repo}")),
        ["issues", n, ..] if n.chars().all(|c| c.is_ascii_digit()) => {
            Some(format!("repos/{owner}/{repo}/issues/{n}"))
        }
        ["pull", n, ..] if n.chars().all(|c| c.is_ascii_digit()) => {
            Some(format!("repos/{owner}/{repo}/pulls/{n}"))
        }
        ["commit", sha] if !sha.is_empty() => Some(format!("repos/{owner}/{repo}/commits/{sha}")),
        ["actions", "runs", id, ..] if id.chars().all(|c| c.is_ascii_digit()) => {
            Some(format!("repos/{owner}/{repo}/actions/runs/{id}"))
        }
        ["releases", "tag", tag] if !tag.is_empty() => {
            Some(format!("repos/{owner}/{repo}/releases/tags/{tag}"))
        }
        _ => None,
    }
}

/// As [`crate::forge::check_github_link`] answers it, through `github::command`.
pub(super) async fn check_link(bin: &str, url: &str, limit: Duration) -> super::LinkCheck {
    let Some(endpoint) = link_api_path(url) else {
        return super::LinkCheck::Unknown;
    };
    let out = match output(bin, &["api", "--silent", &endpoint], limit).await {
        Ok(out) => out,
        Err(err) if timed_out(&err) => return super::LinkCheck::Offline,
        Err(_) => return super::LinkCheck::Unknown,
    };
    if out.status.success() {
        return super::LinkCheck::Exists;
    }
    let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    if stderr.contains("not logged into")
        || stderr.contains("gh auth login")
        || stderr.contains("http 401")
        || stderr.contains("http 403")
        || stderr.contains("401 unauthorized")
        || stderr.contains("403 forbidden")
        || stderr.contains("authentication")
        || stderr.contains("saml")
    {
        return super::LinkCheck::Unknown;
    }
    if stderr.contains("http 404") || stderr.contains("not found") {
        return super::LinkCheck::Missing("HTTP 404 Not Found".into());
    }
    if stderr.contains("dial tcp")
        || stderr.contains("no such host")
        || stderr.contains("network is unreachable")
        || stderr.contains("no route to host")
        || stderr.contains("temporary failure")
        || stderr.contains("i/o timeout")
    {
        return super::LinkCheck::Offline;
    }
    super::LinkCheck::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_issue_is_read_from_gh_state_and_unknown_is_not_closed() {
        assert_eq!(closed_in(br#"{"state":"CLOSED"}"#), Some(true));
        assert_eq!(closed_in(br#"{"state":"OPEN"}"#), Some(false));
        assert_eq!(closed_in(b"{}"), None);
        assert_eq!(closed_in(b"not json"), None);
    }

    #[test]
    fn the_repository_is_read_from_every_form_gh_is_asked_in() {
        for (args, want) in [
            (&["pr", "view", "1", "-R", "o/r"][..], Some("o/r")),
            (&["issue", "view", "1", "--repo", "o/r"], Some("o/r")),
            (
                &["api", "-H", "A: b", "repos/o/r/contents/x?ref=y"],
                Some("o/r"),
            ),
            (&["api", "repos/o/r"], Some("o/r")),
            (
                &["api", "graphql", "-f", "owner=o", "-f", "name=r"],
                Some("o/r"),
            ),
            (&["auth", "status"], None),
        ] {
            assert_eq!(about(args).as_deref(), want, "{args:?}");
        }
    }

    #[tokio::test]
    async fn only_a_gh_without_an_answer_is_timed_out() {
        let t = tempfile::tempdir().unwrap();
        let gh = t.path().join("gh");
        crate::write_script(
            &gh,
            "#!/bin/sh\n[ $1 = hang ] && sleep 600\necho no >&2; exit 1\n",
        );
        let gh = gh.to_str().unwrap();
        let e = output(gh, &["hang"], Duration::from_millis(200)).await;
        assert!(timed_out(&e.unwrap_err().context("more")));
        let e = text(gh, &["fail"]).await.unwrap_err();
        assert_eq!(format!("{e:#}"), "gh fail: no");
        assert!(!timed_out(&e));
        assert!(!timed_out(&text("/no/such/gh", &[]).await.unwrap_err()));
    }

    #[test]
    fn github_link_api_paths_match_known_repo_resources() {
        assert_eq!(
            link_api_path("https://github.com/o/r").as_deref(),
            Some("repos/o/r")
        );
        assert_eq!(
            link_api_path("https://github.com/o/r/pull/42/files").as_deref(),
            Some("repos/o/r/pulls/42")
        );
        assert_eq!(
            link_api_path("https://github.com/o/r/issues/7#issuecomment-1").as_deref(),
            Some("repos/o/r/issues/7")
        );
        assert_eq!(
            link_api_path("https://github.com/o/r/commit/abc123").as_deref(),
            Some("repos/o/r/commits/abc123")
        );
        assert_eq!(
            link_api_path("https://github.com/o/r/actions/runs/99/job/1").as_deref(),
            Some("repos/o/r/actions/runs/99")
        );
        assert_eq!(
            link_api_path("https://github.com/o/r/releases/tag/v1.0").as_deref(),
            Some("repos/o/r/releases/tags/v1.0")
        );
        assert_eq!(link_api_path("https://github.com/o/r/blob/main/a.rs"), None);
        assert_eq!(link_api_path("https://github.com/settings/tokens"), None);
        assert_eq!(link_api_path("https://example.com/o/r/pull/1"), None);
    }

    #[tokio::test]
    async fn github_check_link_distinguishes_exists_missing_auth_and_offline() {
        let t = tempfile::tempdir().unwrap();
        let gh = t.path().join("gh");
        crate::write_script(
            &gh,
            "#!/bin/sh\n\
             case \"$3\" in\n\
               repos/o/r/pulls/1) exit 0 ;;\n\
               repos/o/r/pulls/404) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;\n\
               repos/o/r/pulls/401) echo 'To get started with GitHub CLI, please run: gh auth login' >&2; exit 1 ;;\n\
               repos/o/r/pulls/403) echo 'gh: Resource not accessible (HTTP 403)' >&2; exit 1 ;;\n\
               repos/o/r/pulls/502) echo 'Get https://api.github.com: dial tcp: no such host' >&2; exit 1 ;;\n\
               repos/o/r/pulls/504) sleep 60 ;;\n\
             esac\n",
        );
        let gh = gh.to_str().unwrap();
        // Starting a script can take long on a loaded machine: only the one that hangs may run
        // out of time.
        let limit = Duration::from_secs(30);
        assert_eq!(
            check_link(gh, "https://github.com/o/r/pull/1", limit).await,
            super::super::LinkCheck::Exists
        );
        assert_eq!(
            check_link(gh, "https://github.com/o/r/pull/404", limit).await,
            super::super::LinkCheck::Missing("HTTP 404 Not Found".into())
        );
        assert_eq!(
            check_link(gh, "https://github.com/o/r/pull/401", limit).await,
            super::super::LinkCheck::Unknown
        );
        assert_eq!(
            check_link(gh, "https://github.com/o/r/pull/403", limit).await,
            super::super::LinkCheck::Unknown
        );
        assert_eq!(
            check_link(gh, "https://github.com/o/r/pull/502", limit).await,
            super::super::LinkCheck::Offline
        );
        assert_eq!(
            check_link(
                gh,
                "https://github.com/o/r/pull/504",
                Duration::from_millis(300)
            )
            .await,
            super::super::LinkCheck::Offline
        );
        assert_eq!(
            check_link(gh, "https://github.com/o/r/blob/main/a.rs", limit).await,
            super::super::LinkCheck::Unknown
        );
    }
}
