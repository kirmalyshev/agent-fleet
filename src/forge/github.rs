//! How the fleet starts `gh` where the caller has no time limit of its own: never without one
//! (#1724). What an answer, or none, means is the caller's.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::process::Output;
use std::time::Duration;

/// The `gh` to run: what `AGENT_FLEET_GH` names, else `gh` from the PATH.
pub fn bin() -> String {
    std::env::var("AGENT_FLEET_GH").unwrap_or_else(|_| "gh".into())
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
