//! The binaries CI publishes from a green `main` (`.github/workflows/rust.yml`, job `publish`): a
//! self-update installs one instead of compiling (#1370). A release is `build-<commit>`, with one
//! file per target.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::spawn::tail;
use crate::update::{GIT, PULL, binary_differs, git_in, limited};

/// The repository whose CI is trusted: this crate's own, never what a clone's remote says.
const REPO: &str = env!("CARGO_PKG_REPOSITORY");
/// The file for this machine, when CI builds one.
const ASSET: Option<&str> = if cfg!(test) {
    // The tests bring their own `gh`, on runners CI builds nothing for too.
    Some("agent-fleet-test")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("agent-fleet-aarch64-apple-darwin")
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("agent-fleet-x86_64-unknown-linux-gnu")
} else {
    None
};
/// How long a commit may wait for its binary before a host compiles it: CI takes about 20 min,
/// and a second push can wait for the run before it.
const COMPILE_AFTER: Duration = Duration::from_secs(60 * 60);
const DOWNLOAD: Duration = Duration::from_secs(5 * 60);

/// What a host that is behind `head` can do now.
#[derive(Debug, PartialEq)]
pub(crate) enum Next {
    /// CI published this commit, the newest one it did.
    Install(String),
    /// Compile `head`: no binary came in time, or none is ever published for this machine.
    Compile,
    /// CI is still at it.
    Wait,
}

fn repo() -> &'static str {
    REPO.trim_start_matches("https://github.com/")
}

/// The commits with a published build, from the tags of `origin`.
async fn tagged(clone: &Path) -> Result<HashSet<String>> {
    let refs = git_in(
        clone,
        &["ls-remote", "--tags", "origin", "refs/tags/build-*"],
        PULL,
    )
    .await?;
    Ok(refs
        .lines()
        .filter_map(|l| l.rsplit_once("refs/tags/build-"))
        .map(|(_, commit)| commit.to_string())
        .collect())
}

/// The commits of `main` after `running` up to `head`, newest first; without a commit to start
/// from, the last 50.
async fn since(clone: &Path, running: Option<&str>, head: &str) -> Result<Vec<String>> {
    let range = running.map_or(head.to_string(), |r| format!("{r}..{head}"));
    let args = ["rev-list", "--first-parent", "-n", "50", &range];
    Ok(git_in(clone, &args, GIT)
        .await?
        .lines()
        .map(String::from)
        .collect())
}

/// The next step for a host at `running` when `main` is at `head`.
pub(crate) async fn next(clone: &Path, running: Option<&str>, head: &str) -> Result<Next> {
    let tags = tagged(clone).await?;
    // A fork, or a machine CI builds nothing for: as before there were published builds.
    if ASSET.is_none() || tags.is_empty() {
        return Ok(Next::Compile);
    }
    let after = since(clone, running, head).await?;
    if let Some(commit) = after.into_iter().find(|c| tags.contains(c)) {
        // One that differs in its docs only is no reason to restart.
        let changes = match running {
            Some(r) => binary_differs(clone, r, &commit).await?,
            None => true,
        };
        if changes {
            return Ok(Next::Install(commit));
        }
    }
    let made = git_in(clone, &["log", "-1", "--format=%ct", head], GIT).await?;
    let made: i64 = made.parse().context("the commit's time")?;
    let age = chrono::Utc::now().timestamp() - made;
    Ok(if age >= COMPILE_AFTER.as_secs() as i64 {
        Next::Compile
    } else {
        Next::Wait
    })
}

/// Downloads the build of `commit` to `to` and proves its origin: attested by this repository's
/// workflow, on a GitHub runner, from `main`, at `commit`. Nothing is left at `to` otherwise.
/// `gh` is taken from `beside` when there is one, as `cargo` is: a daemon's PATH may lack it.
pub(crate) async fn fetch(beside: &Path, commit: &str, to: &Path) -> Result<()> {
    let asset = ASSET.context("CI builds nothing for this machine")?;
    let dir = to.parent().context("no directory for the download")?;
    std::fs::create_dir_all(dir)?;
    let gh = Some(beside.join("gh"))
        .filter(|g| g.exists())
        .unwrap_or_else(|| {
            std::env::var_os("AGENT_FLEET_GH").map_or_else(|| "gh".into(), PathBuf::from)
        });
    let run = async |args: &[&str]| -> Result<()> {
        let mut c = tokio::process::Command::new(&gh);
        c.args(args);
        let what = args[..2].join(" ");
        let out = limited(c, DOWNLOAD)
            .await
            .with_context(|| format!("run gh {what}"))?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr);
            bail!("gh {what} ({}): {}", out.status, tail(said.trim()));
        }
        Ok(())
    };
    let (tag, part) = (format!("build-{commit}"), dir.join(asset));
    let file = part.to_str().context("the download path is not UTF-8")?;
    let signer = format!("{}/.github/workflows/rust.yml", repo());
    let done: Result<()> = async {
        run(&[
            "release",
            "download",
            &tag,
            "--repo",
            repo(),
            "--pattern",
            asset,
            "--output",
            file,
            "--clobber",
        ])
        .await?;
        run(&[
            "attestation",
            "verify",
            file,
            "--repo",
            repo(),
            "--signer-workflow",
            &signer,
            "--source-ref",
            "refs/heads/main",
            "--source-digest",
            commit,
            "--deny-self-hosted-runners",
        ])
        .await?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))?;
        std::fs::rename(&part, to)?;
        Ok(())
    }
    .await;
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names here and in the workflow that publishes must stay the same.
    #[test]
    fn ci_publishes_under_the_names_a_host_asks_for() {
        let yml = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/rust.yml"),
        )
        .unwrap();
        for part in [
            "target: x86_64-unknown-linux-gnu\n",
            "target: aarch64-apple-darwin\n",
            "path: agent-fleet-${{ matrix.target }}\n",
            "gh release create \"build-$GITHUB_SHA\" agent-fleet-*",
        ] {
            assert!(yml.contains(part), "rust.yml lacks {part:?}");
        }
        assert_eq!(repo(), "kirmalyshev/agent-fleet");
    }
}
