//! How the fleet starts `gh` where the caller has no time limit of its own: never without one
//! (#1724). What an answer, or none, means is the caller's.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::Path;
use std::process::Output;
use std::time::Duration;

mod answer;
pub(super) mod orphans;
pub(super) mod reads;
pub(super) mod states;
pub(super) mod writes;
use answer::answer;

/// The `gh` to run: what `AGENT_FLEET_GH` names, else `gh` from the PATH.
pub fn bin() -> String {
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

/// `gh api repos/<repo>/commits/<sha>/pulls`, counting the closed PRs headed at `sha`.
pub(super) async fn closed_prs_headed(
    gh: &str,
    repo: &str,
    sha: &str,
    limit: Duration,
) -> Result<u32, String> {
    let jq = format!(r#"[.[] | select(.head.sha == "{sha}" and .state == "closed")] | length"#);
    let path = format!("repos/{repo}/commits/{sha}/pulls");
    let args = ["api", &path, "--jq", &jq];
    let c = tokio::process::Command::from(command(gh, &args).map_err(|e| format!("{e:#}"))?);
    let out = crate::kill::limited(c, limit)
        .await
        .map_err(|e| format!("gh: {e:#}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("gh: {}", err.lines().next().unwrap_or("failed")));
    }
    let count = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u32>()
        .map_err(|_| "gh: no count")?;
    Ok(count)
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
    c.args(["--json", "number,headRefName,isCrossRepository"]);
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
    let fields = "state,headRefOid,baseRefName,statusCheckRollup";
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
        },
        pr: seen,
    }))
}

/// Whether `e` is a `gh` that gave no answer in time: a write it was asked for may have happened.
pub fn timed_out(e: &anyhow::Error) -> bool {
    e.downcast_ref::<crate::kill::TimedOut>().is_some()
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
}
