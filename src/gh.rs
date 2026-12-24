//! How the fleet starts `gh` where the caller has no time limit of its own: never without one
//! (#1724). What an answer, or none, means is the caller's.

use anyhow::{Context, Result, bail};
use std::process::Output;
use std::time::Duration;

/// The `gh` to run: what `AGENT_FLEET_GH` names, else `gh` from the PATH.
pub fn bin() -> String {
    std::env::var("AGENT_FLEET_GH").unwrap_or_else(|_| "gh".into())
}

/// How long one `gh` may run.
pub const LIMIT: Duration = Duration::from_secs(60);

/// `gh args` run to its end, whatever its exit code; Err when it did not start or did not end
/// within `limit` (`timed_out`), its whole process group killed.
pub async fn output(bin: &str, args: &[&str], limit: Duration) -> Result<Output> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args);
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

/// Whether `e` is a `gh` that gave no answer in time: a write it was asked for may have happened.
pub fn timed_out(e: &anyhow::Error) -> bool {
    e.downcast_ref::<crate::kill::TimedOut>().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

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
