//! The merge of a pull request on a server of the settings, OneDev or GitLab: the server's preview
//! commit, checked and pushed to the base as a fast-forward, so what was built and gated is what
//! lands.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use super::{
    Ask, BaseConfig, Config, Detach, Merged, NotOpen, approved, brake, head_matches, last_state,
    mode, post_skip_review, review_config_of, review_gate, run_gate, sha8, worker_repo_of,
};
use crate::forge::{Check, Landing, Remote as Server};
use crate::git::{answer as git, scrub_git_env};

/// How long the one push may take.
const PUSH_LIMIT: Duration = Duration::from_secs(120);

/// Fetches the base into its remote-tracking ref, and `other` refs of the pull request.
async fn fetch(co: &Path, base: &str, other: &[&str]) -> Result<()> {
    let base = format!("+refs/heads/{base}:refs/remotes/origin/{base}");
    let mut args = vec!["fetch", "-q", "origin", &base];
    args.extend_from_slice(other);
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
        merge: super::of_base(&src, machine).with_context(at)?,
        review: review_config_of(&src).with_context(at)?,
    })
}

/// The head's own `.agent-fleet/fleet.toml`, from the checkout; `None` where it has none, or one
/// that only adds to the machine's.
pub(super) async fn head_file(co: &Path, head: &str) -> Result<Option<String>> {
    let path = ".agent-fleet/fleet.toml";
    let listed = git(co, &["ls-tree", "--name-only", head, "--", path])
        .await
        .map_err(|e| anyhow!("git ls-tree {head}: {e}"))?;
    if listed.trim().is_empty() {
        return Ok(None);
    }
    let src = git(co, &["show", &format!("{head}:{path}")])
        .await
        .map_err(|e| anyhow!("git show {head}:{path}: {e}"))?;
    Ok(Some(src).filter(|s| !crate::fleet_config::is_addition(s)))
}

/// The paths `head` changes since it left `tip`, a rename's old name too.
pub(super) async fn head_paths(co: &Path, tip: &str, head: &str) -> Result<Vec<String>> {
    let range = format!("{tip}...{head}");
    let listed = git(co, &["diff", "--name-only", "--no-renames", "-z", &range])
        .await
        .map_err(|e| anyhow!("git diff {range}: {e}"))?;
    Ok(listed
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect())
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
    fetch(co, &found.base, &[&server.pr_ref(pr)]).await?;
    let tip = server.tip(found.project, &found.base).await?;
    Ok(base_config(co, repo, &tip, machine).await?.merge)
}

/// The server's preview of the merge: a commit of exactly the base's tip and the reviewed head.
/// It follows a push by a moment, so a stale one is read again before it refuses.
async fn preview(
    a: &Ask<'_>,
    server: &Server,
    co: &Path,
    found: &Landing,
    tip: &str,
) -> Result<String> {
    let (base, head) = (found.base.as_str(), found.head.as_str());
    let n = a.pr;
    let merge = server.merge_ref(n);
    let mut seen = String::from("none");
    for _ in 0..5 {
        server.make_preview(n).await?;
        let listed = git(co, &["ls-remote", "origin", &merge])
            .await
            .map_err(|e| anyhow!("git ls-remote origin {merge}: {e}"))?;
        if let Some(sha) = listed.split_whitespace().next() {
            fetch(co, base, &[&server.pr_ref(n), &merge]).await?;
            let parents = git(co, &["rev-list", "--parents", "-n", "1", sha])
                .await
                .map_err(|e| anyhow!("git rev-list {sha}: {e}"))?;
            let parents: Vec<&str> = parents.split_whitespace().skip(1).collect();
            if parents == [tip, head] {
                return Ok(sha.to_string());
            }
            // A squash, a rebase or a fast-forward: no wait changes that.
            if let [_] = parents[..] {
                let set = match server {
                    Server::OneDev(_) => {
                        " Set the strategy to Create Merge Commit (for new pull requests: the project's settings, Pull Request, Default Merge Strategy), or"
                    }
                    Server::GitLab(_) => " Or",
                };
                bail!(
                    "#{n}: the server's preview of the merge is one commit with one parent: its merge strategy is {}, and on {} the fleet merges only with a merge commit.{set} a person merges it at {}",
                    found.strategy,
                    server.forge(),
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
        if !builds.iter().any(|c| of_job(&name(c), job)) {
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

/// Whether the build `name` is one of the job `job`: GitLab names each of a matrix
/// `job: [..]` and each of a parallel one `job 1/3`.
fn of_job(name: &str, job: &str) -> bool {
    let Some(rest) = name.strip_prefix(job) else {
        return false;
    };
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    rest.is_empty()
        || rest.starts_with(": [")
        || rest
            .strip_prefix(' ')
            .and_then(|r| r.split_once('/'))
            .is_some_and(|(i, n)| number(i) && number(n))
}

/// The server's own word against the merge, which a push would not ask; it is not said at once.
async fn server_agrees(a: &Ask<'_>, server: &Server) -> Result<()> {
    let mut said = None;
    for _ in 0..5 {
        said = server.says_no(a.pr).await?;
        match said.as_deref() {
            None => return Ok(()),
            Some("checking" | "unchecked" | "preparing" | "approvals_syncing") => {
                tokio::time::sleep(a.tick * 3).await;
            }
            Some(_) => break,
        }
    }
    bail!(
        "#{}: {} says it cannot be merged: {}",
        a.pr,
        server.forge(),
        said.unwrap_or_default()
    )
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

/// Whether `head` holds the commit `base`. Git says no with exit code 1; anything else is a
/// failure, said in its words.
async fn holds(co: &Path, base: &str, head: &str) -> Result<bool> {
    let mut cmd = tokio::process::Command::new("git");
    scrub_git_env(&mut cmd);
    cmd.arg("-C")
        .arg(co)
        .args(["merge-base", "--is-ancestor", base, head]);
    let out = cmd.output().await.context("git merge-base")?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "git merge-base in {}: {}",
            co.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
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

/// Git's environment that signs the push to `url` in with `header` and no other: the key is the
/// whole address, the most specific there is, and the empty value first drops whatever headers
/// the checkout or the person set there, which GitLab answers with a 400 when two arrive.
fn signed_in(url: &str, header: String) -> [(&'static str, String); 5] {
    let key = format!("http.{url}.extraHeader");
    [
        ("GIT_CONFIG_COUNT", "2".into()),
        ("GIT_CONFIG_KEY_0", key.clone()),
        ("GIT_CONFIG_VALUE_0", String::new()),
        ("GIT_CONFIG_KEY_1", key),
        ("GIT_CONFIG_VALUE_1", header),
    ]
}

/// The one push, with the token in git's environment. An `Err` carries the server's words.
async fn push(co: &Path, server: &Server, refspec: &str) -> Result<()> {
    goes_where_said(co, &server.git_url()).await?;
    let mut cmd = push_command(co, &server.git_url(), refspec);
    cmd.envs(signed_in(&server.git_url(), server.git_header()?));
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
            title: None,
        });
    }
    if found.state != "OPEN" {
        let merged = (found.state == "MERGED").then_some(Merged {
            head: found.head,
            commit: None,
            already: true,
            title: None,
        });
        return Err(NotOpen {
            pr: n,
            state: found.state.into(),
            merged,
        }
        .into());
    }
    head_matches(&found.head, a.sha).map_err(|e| anyhow!("#{n}: {e}"))?;
    brake(a, a.hub)?;
    let required = required(a.repo, n)?;
    if let Some(why) = &found.refused {
        bail!("#{n}: {why}; a person merges it at {}", server.pr_url(n));
    }
    let co = (a.checkout)()?;
    fetch(&co, &found.base, &[&server.pr_ref(n)]).await?;
    let tip = server.tip(found.project, &found.base).await?;
    // Where only the head is built, it has to hold the base: then its tree is what lands.
    if !server.builds_the_preview() && !holds(&co, &tip, &found.head).await? {
        bail!(
            "#{n}: the branch is behind {}: its pipeline did not build what would land. Bring the base into the branch and run it again",
            found.base
        );
    }
    let merge = preview(a, server, &co, &found, &tip).await?;
    // The head's builds stand for what lands only if the server's merge has the head's tree.
    if !server.builds_the_preview() {
        let tree = async |commit: &str| {
            git(&co, &["rev-parse", &format!("{commit}^{{tree}}")])
                .await
                .map_err(|e| anyhow!("git rev-parse {commit}: {e}"))
        };
        if tree(&merge).await? != tree(&found.head).await? {
            bail!(
                "#{n}: the tree of the server's merge is not the head's, so its pipeline did not build what would land"
            );
        }
    }
    let (head, base, source) = (found.head, found.base, found.source);
    let built = match server.builds_the_preview() {
        true => merge.clone(),
        false => head.clone(),
    };
    let mut cfg = base_config(&co, a.repo, &tip, a.machine).await?;
    if !cfg.merge.label_checks.is_empty() {
        bail!(
            "#{n}: [merge] label_checks is not checked on {}, so nothing is merged",
            server.forge()
        );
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
            .insert(wr, "not read for a repository on a server".into());
    }
    cfg.merge.on_server = Some((co.clone(), tip.clone()));
    let mut proven = Default::default();
    let approved_sha = approved(a, a.hub, &base, &head, &mut proven, say).await?;
    mode::hold(a, &cfg.merge, a.hub, &base, &head, &mut proven, say).await?;
    review_gate(a, &approved_sha, &head, a.hub, &cfg.review, say).await?;
    pins(a, &co, &tip, &merge, say).await?;
    let builds = server.builds(&built).await?;
    judge(&required, &builds, &built).map_err(|e| anyhow!("#{n}: {e}"))?;
    server_agrees(a, server).await?;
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
    if now.state != "OPEN" || now.head != head || now.base != base || now.refused.is_some() {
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
    let fresh = last_state(a).await?;
    brake(a, fresh.as_ref())?;
    let approved_sha = approved(a, fresh.as_ref(), &base, &head, &mut proven, say).await?;
    // `cfg` is the base's at the tip just proven unmoved; the yes is as the hub has it now.
    mode::hold(
        a,
        &cfg.merge,
        fresh.as_ref(),
        &base,
        &head,
        &mut proven,
        say,
    )
    .await?;
    review_gate(a, &approved_sha, &head, fresh.as_ref(), &cfg.review, say)
        .await
        .map_err(super::after_gate)?;
    let builds = server.builds(&built).await?;
    judge(&required, &builds, &built).map_err(|e| anyhow!("#{n}: {e}"))?;
    server_agrees(a, server).await?;
    let pushed = push(&co, server, &refspec(&merge, &base)?).await;
    // The server is asked whether it landed: an answer can be lost. Nothing is pushed again.
    if let Err(e) = pushed
        && server.tip(found.project, &base).await.ok().as_deref() != Some(merge.as_str())
    {
        return Err(anyhow!("#{n}: {e:#}"));
    }
    // A push of the branch after the look above did not get in, and nobody else would say so.
    if let Some((project, branch)) = source
        && let Ok(newer) = server.tip(project, &branch).await
        && newer != head
    {
        say(format!(
            "#{n}: {branch} has newer commits (it is at {}) which did not land",
            sha8(&newer)
        ));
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
        title: None,
    })
}

/// A submodule pin the merge moves is refused unless a reason allows it: the fleet does not
/// prove on a server that it moves forward.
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
                "#{}: refused: the submodule pin {path} moves, and on a server the fleet cannot tell whether forward; a deliberate one: --allow-pin-rewind=<reason>",
                a.pr
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
