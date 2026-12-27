//! The merge of a pull request on OneDev: the server's preview commit, checked and pushed to the
//! base as a fast-forward, so what was built and gated is what lands.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use super::{
    Ask, BaseConfig, Config, Detach, Merged, NotOpen, approved, brake, config_of, head_matches,
    post_skip_review, review_config_of, review_gate, run_gate, sha8, worker_repo_of,
};
use crate::forge::Check;
use crate::forge::onedev::Server;
use crate::forge::onedev::pulls::Landing;
use crate::git::{answer as git, scrub_git_env};

/// How long the one push may take.
const PUSH_LIMIT: Duration = Duration::from_secs(120);

/// Fetches the base into its remote-tracking ref, and the pull request's refs.
async fn fetch(co: &Path, base: &str, n: u64) -> Result<()> {
    let base = format!("+refs/heads/{base}:refs/remotes/origin/{base}");
    let head = format!("refs/pulls/{n}/head");
    let merge = format!("refs/pulls/{n}/merge");
    let args = ["fetch", "-q", "origin", &base, &head, &merge];
    crate::update::retry_fetch(|| git(co, &args))
        .await
        .map(drop)
        .map_err(|e| anyhow!("git fetch in {}: {e}", co.display()))
}

/// The base branch's fleet.toml at `tip`, read from the checkout; the machine's where it has
/// none, or one that only adds to the machine's.
async fn base_config(co: &Path, repo: &str, tip: &str, machine: &Config) -> Result<BaseConfig> {
    let path = ".agent-fleet/fleet.toml";
    let listed = git(co, &["ls-tree", "--name-only", tip, "--", path])
        .await
        .map_err(|e| anyhow!("git ls-tree {tip}: {e}"))?;
    let src = match listed.trim().is_empty() {
        true => None,
        false => Some(
            git(co, &["show", &format!("{tip}:{path}")])
                .await
                .map_err(|e| anyhow!("git show {tip}:{path}: {e}"))?,
        ),
    };
    let Some(src) = src.filter(|s| !crate::fleet_config::is_addition(s)) else {
        return Ok(BaseConfig {
            merge: machine.clone(),
            ..BaseConfig::default()
        });
    };
    let at = || format!("{repo}'s {path} on the base branch");
    Ok(BaseConfig {
        merge: config_of(&src).with_context(at)?,
        review: review_config_of(&src).with_context(at)?,
    })
}

/// The jobs a merge of `repo` wants green, or the refusal that says where to name them.
pub(crate) fn required(repo: &str, pr: u64) -> Result<Vec<String>> {
    let required = crate::forge::required_jobs(repo)?;
    if required.is_empty() {
        bail!(
            "#{pr}: no required job is named, so nothing is merged: write `required_jobs = [\"<job name>\"]` under [forge.\"{repo}\"] in {}",
            crate::forge::settings_file()
        );
    }
    Ok(required)
}

/// The `[merge]` of `repo`'s base branch: where `agent-fleet merge` decides which host runs.
pub(crate) async fn plan(
    server: &Server,
    repo: &str,
    pr: u64,
    co: &Path,
    machine: &Config,
) -> Result<Config> {
    required(repo, pr)?;
    let found = server.landing(pr).await?;
    fetch(co, &found.base, pr).await?;
    let tip = server.tip(found.project, &found.base).await?;
    Ok(base_config(co, repo, &tip, machine).await?.merge)
}

/// The server's preview of the merge: a commit of exactly the base's tip and the reviewed head.
/// It follows a push by a moment, so a stale one is read again before it refuses.
async fn preview(a: &Ask<'_>, co: &Path, found: &Landing, tip: &str) -> Result<String> {
    let (base, head) = (found.base.as_str(), found.head.as_str());
    let n = a.pr;
    let merge = format!("refs/pulls/{n}/merge");
    let mut seen = String::from("none");
    for _ in 0..5 {
        fetch(co, base, n).await?;
        let listed = git(co, &["ls-remote", "origin", &merge])
            .await
            .map_err(|e| anyhow!("git ls-remote origin {merge}: {e}"))?;
        if let Some(sha) = listed.split_whitespace().next() {
            let parents = git(co, &["rev-list", "--parents", "-n", "1", sha])
                .await
                .map_err(|e| anyhow!("git rev-list {sha}: {e}"))?;
            let parents: Vec<&str> = parents.split_whitespace().skip(1).collect();
            if parents == [tip, head] {
                return Ok(sha.to_string());
            }
            // A squash, a rebase or a fast-forward: no wait changes that.
            if let [_] = parents[..] {
                bail!(
                    "#{n}: the server's preview of the merge is one commit with one parent: the pull request's merge strategy is {}, and on OneDev the fleet merges only with a merge commit. Set the strategy to Create Merge Commit (for new pull requests: the project's settings, Pull Request, Default Merge Strategy), or a person merges it at {}",
                    found.strategy,
                    crate::forge::pr_url(a.repo, n)
                );
            }
            seen = parents
                .iter()
                .map(|p| sha8(p))
                .collect::<Vec<_>>()
                .join(" ");
        }
        tokio::time::sleep(a.tick * 3).await;
    }
    bail!(
        "#{n}: the server's preview of the merge is not of {base} at {} and the head {} (its parents: {seen}): the base or the head moved, or the two conflict. Look at the pull request and run it again",
        sha8(tip),
        sha8(head)
    )
}

/// What of the builds of the preview refuses the merge. Every job named, and every other build
/// of the commit, has to have succeeded.
fn judge(required: &[String], builds: &[Check], commit: &str) -> Result<(), String> {
    let at = sha8(commit);
    if builds.is_empty() {
        return Err(format!("nothing has run: there is no build of {at}"));
    }
    let name = |c: &Check| c.name.clone().unwrap_or_default();
    for job in required {
        if !builds.iter().any(|c| name(c) == *job) {
            return Err(format!("the required job {job} has no build of {at}"));
        }
    }
    for c in builds {
        let how = match c.conclusion.as_deref() {
            Some("SUCCESS") => continue,
            Some(how) => how.to_ascii_lowercase(),
            None => "not finished".into(),
        };
        return Err(format!("a build of the job {} of {at} is {how}", name(c)));
    }
    Ok(())
}

/// The refspec of the one push: a full commit to a full branch, never forced.
fn refspec(commit: &str, branch: &str) -> Result<String> {
    if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("{commit:?} is not a full commit sha, so nothing is pushed");
    }
    let odd = |c: char| c.is_whitespace() || c.is_control() || ":+*^~?[\\".contains(c);
    if branch.is_empty() || branch.starts_with('-') || branch.contains(odd) {
        bail!("{branch:?} is no branch name, so nothing is pushed");
    }
    Ok(format!("{commit}:refs/heads/{branch}"))
}

/// The settings that map `url` to itself.
fn unrewritten(url: &str) -> [String; 2] {
    ["insteadOf", "pushInsteadOf"].map(|key| format!("url.{url}.{key}={url}"))
}

/// Refuses when git would still push `url` somewhere else: a rewrite of exactly this address is
/// as long as the fleet's own, and the one read first wins. A shorter one loses to the fleet's.
async fn goes_where_said(co: &Path, url: &str) -> Result<()> {
    let settings = git(co, &["config", "-z", "--list"])
        .await
        .map_err(|e| anyhow!("git config: {e}"))?;
    let other = settings.split('\0').find_map(|entry| {
        let (key, value) = entry.split_once('\n')?;
        let rest = key.strip_prefix("url.")?;
        let base = rest
            .strip_suffix(".insteadof")
            .or_else(|| rest.strip_suffix(".pushinsteadof"))?;
        (value == url && base != url).then_some(base)
    });
    if let Some(base) = other {
        bail!(
            "git's settings rewrite {} to {} (url.<x>.insteadOf or pushInsteadOf), so nothing is pushed",
            crate::cmdline::without_userinfo(url),
            crate::cmdline::without_userinfo(base)
        );
    }
    Ok(())
}

/// `git push` of that one refspec. It runs in a person's checkout, with the token in its
/// environment, so what the checkout's and the person's git settings would add is turned off:
/// hooks, tags and submodules pushed along, and another account's credentials.
fn push_command(co: &Path, url: &str, refspec: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    scrub_git_env(&mut cmd);
    cmd.arg("-C").arg(co);
    // `url.<x>.insteadOf` and `pushInsteadOf` of the person's would send the push elsewhere, over
    // SSH on their own key. The longest match wins, and nothing is longer than the whole address.
    for set in unrewritten(url) {
        cmd.args(["-c", &set]);
    }
    for set in [
        "core.hooksPath=/dev/null",
        "credential.helper=",
        "http.followRedirects=false",
        "push.gpgSign=false",
    ] {
        cmd.args(["-c", set]);
    }
    cmd.args(["push", "--porcelain", "--no-verify", "--no-follow-tags"])
        .args(["--recurse-submodules=no", url, refspec])
        .env("GIT_TERMINAL_PROMPT", "0")
        // Set and empty: no askpass program of anyone's is run.
        .env("GIT_ASKPASS", "");
    cmd
}

/// The one push, with the token in git's environment. An `Err` carries the server's words.
async fn push(co: &Path, server: &Server, refspec: &str) -> Result<()> {
    goes_where_said(co, &server.git_url()).await?;
    let mut cmd = push_command(co, &server.git_url(), refspec);
    cmd.envs(server.git_auth()?);
    let out = crate::kill::limited(cmd, PUSH_LIMIT).await?;
    if !out.status.success() {
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        bail!(
            "the push was refused:\n{}",
            crate::cmdline::without_userinfo(said.trim())
        );
    }
    Ok(())
}

/// Every check, then the push. Err is the refusal, as `agent-fleet merge` prints it.
pub(super) async fn run(
    a: &Ask<'_>,
    server: &Server,
    detach: Option<&Detach<'_>>,
    say: &(dyn Fn(String) + Sync),
) -> Result<Merged> {
    let n = a.pr;
    let found = server.landing(n).await?;
    if found.state == "MERGED" && head_matches(&found.head, a.sha).is_ok() {
        return Ok(Merged {
            head: found.head,
            commit: None,
            already: true,
        });
    }
    if found.state != "OPEN" {
        return Err(NotOpen {
            pr: n,
            state: found.state.into(),
        }
        .into());
    }
    head_matches(&found.head, a.sha).map_err(|e| anyhow!("#{n}: {e}"))?;
    brake(a, a.hub)?;
    let required = required(a.repo, n)?;
    let co = (a.checkout)()?;
    fetch(&co, &found.base, n).await?;
    let tip = server.tip(found.project, &found.base).await?;
    let merge = preview(a, &co, &found, &tip).await?;
    let (head, base) = (found.head, found.base);
    let mut cfg = base_config(&co, a.repo, &tip, a.machine).await?;
    if !cfg.merge.label_checks.is_empty() {
        bail!("#{n}: [merge] label_checks is not checked on OneDev, so nothing is merged");
    }
    // A worker of another repository has its profiles there: not read here, so its review
    // cannot be judged.
    if let Some(open) = a.hub.and_then(|s| s.open_pr(a.repo, n))
        && let Some(ready) = &open.ready
        && let Some(wr) = a.hub.map(|s| worker_repo_of(s, a.repo, ready))
        && !wr.eq_ignore_ascii_case(a.repo)
    {
        cfg.review
            .unreadable
            .insert(wr, "not read for a OneDev repository".into());
    }
    let mut proven = Default::default();
    let approved_sha = approved(a, a.hub, &base, &head, &mut proven, say).await?;
    review_gate(a, &approved_sha, a.hub, &cfg.review, say).await?;
    pins(a, &co, &tip, &merge, say).await?;
    let builds = server.builds(&merge).await?;
    judge(&required, &builds, &merge).map_err(|e| anyhow!("#{n}: {e}"))?;
    if let Some(gate) = &cfg.merge.gate {
        match detach {
            Some(d) => d.run_gate(a, gate, &base, &merge, say).await?,
            None => {
                run_gate(a, gate, &base, &merge, None, say, &|_| {}).await?;
            }
        }
    }
    // Again right before the push: the gate takes minutes.
    let now = server.landing(n).await?;
    if now.state != "OPEN" || now.head != head || now.base != base {
        bail!("#{n}: the head, the base or the state moved during the merge: run it again");
    }
    let tip_now = server.tip(found.project, &base).await?;
    if tip_now != tip {
        bail!(
            "#{n}: {base} moved from {} to {} during the merge: run it again",
            sha8(&tip),
            sha8(&tip_now)
        );
    }
    let fresh = match &a.hub_now {
        Some(f) => f().await,
        None => a.hub.cloned(),
    };
    brake(a, fresh.as_ref())?;
    let approved_sha = approved(a, fresh.as_ref(), &base, &head, &mut proven, say).await?;
    review_gate(a, &approved_sha, fresh.as_ref(), &cfg.review, say).await?;
    let builds = server.builds(&merge).await?;
    judge(&required, &builds, &merge).map_err(|e| anyhow!("#{n}: {e}"))?;
    let pushed = push(&co, server, &refspec(&merge, &base)?).await;
    // The server is asked whether it landed: an answer can be lost. Nothing is pushed again.
    if let Err(e) = pushed
        && server.tip(found.project, &base).await.ok().as_deref() != Some(merge.as_str())
    {
        return Err(anyhow!("#{n}: {e:#}"));
    }
    if let Some(reason) = a.skip_review
        && let Err(e) = post_skip_review(a, &approved_sha, reason).await
    {
        say(format!(
            "#{n}: merged, but the skip-review reason was not posted: {e:#}"
        ));
    }
    Ok(Merged {
        head,
        commit: Some(merge),
        already: false,
    })
}

/// A submodule pin the merge moves is refused unless a reason allows it: the fleet does not
/// prove on OneDev that it moves forward.
async fn pins(
    a: &Ask<'_>,
    co: &Path,
    tip: &str,
    merge: &str,
    say: &(dyn Fn(String) + Sync),
) -> Result<()> {
    let changed = git(co, &["diff", "--raw", "--no-renames", tip, merge])
        .await
        .map_err(|e| anyhow!("git diff {tip} {merge}: {e}"))?;
    // `:<old mode> <new mode> <old> <new> <how>\t<path>`; 160000 is a submodule.
    for line in changed.lines() {
        let Some((entry, path)) = line.split_once('\t') else {
            continue;
        };
        let mut modes = entry.trim_start_matches(':').split(' ');
        if modes.next() != Some("160000") || modes.next() != Some("160000") {
            continue;
        }
        match a.allow_pin_rewind {
            Some(reason) => say(format!("#{}: ALLOWED pin change: {path} — {reason}", a.pr)),
            None => bail!(
                "#{}: refused: the submodule pin {path} moves, and on OneDev the fleet cannot tell whether forward; a deliberate one: --allow-pin-rewind=<reason>",
                a.pr
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
