//! What the next release is (#2003): the commit of `main`, its number and its notes.
//! `.github/workflows/release.yml` asks it; it changes nothing.

use crate::{forge::github, git, update, version};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::fmt::Write;
use std::path::Path;

type Number = (u64, u64, u64);

/// The runs of `main`'s pushes read for a releasable commit, and the merged PRs for the notes.
const SEEN: &str = "200";
const MERGED: &str = "500";
/// The jobs of rust.yml that must have passed, and the Mac ones that must not have failed. A test
/// reads the file, so that a new job is put here or said to be unjudged.
const LINUX: [&str; 9] = [
    "clippy",
    "test",
    "test-files",
    "web-shard",
    "web",
    "web-webkit",
    "host-install",
    "setup-e2e",
    "binary",
];
pub(crate) const MAC: [&str; 1] = ["build-macos"];
/// The jobs `build-macos` sums (#2916): judged through it.
pub(crate) const MAC_PARTS: [&str; 2] = ["mac-unit", "mac-rest"];

#[derive(Debug)]
pub(crate) struct Release {
    pub commit: String,
    pub version: String,
    pub notes: String,
}

/// The release to make from `dir`, a whole clone with `origin/main` and the tags: of the commit
/// `named` (#2785), else of the newest that will do. `Err` of the inner result says why there is
/// none.
pub(crate) async fn plan(
    dir: &Path,
    gh: &str,
    named: Option<&str>,
) -> Result<std::result::Result<Release, String>> {
    let tags: Vec<(Number, String)> = git::text(dir, &["tag", "--list"])
        .await?
        .lines()
        .filter_map(|t| Some((version::triple(t)?, t.to_string())))
        .collect();
    let last = tags.iter().max();
    let range = match last {
        Some((_, tag)) => format!("{tag}..origin/main"),
        None => "origin/main".into(),
    };
    let newest_first = git::text(dir, &["rev-list", "--first-parent", &range]).await?;
    let asked = Asked {
        dir,
        gh,
        tag: last.map(|(_, tag)| &**tag),
        rust: runs(gh, "rust.yml").await?,
        desktop: runs(gh, "desktop.yml").await?,
    };
    let commit = match named {
        Some(name) => {
            let c = name.to_ascii_lowercase();
            if c.len() != 40 || !c.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Ok(Err(format!("{name} is not a commit of 40 hex characters")));
            }
            let main = git::text(dir, &["rev-list", "--first-parent", "origin/main"]).await?;
            let why = if !main.lines().any(|x| x == c) {
                Some("it is not a commit of main".into())
            } else if !newest_first.lines().any(|x| x == c) {
                Some("it is not after the last release".into())
            } else {
                asked.why_not(&c, true).await?
            };
            if let Some(why) = why {
                return Ok(Err(format!("{c} is not released: {why}")));
            }
            c
        }
        None => {
            let mut chosen = None;
            for c in newest_first.lines() {
                if asked.why_not(c, false).await?.is_none() {
                    chosen = Some(c.to_string());
                    break;
                }
            }
            let Some(chosen) = chosen else {
                return Ok(Err(
                    "no commit of main after the last release has its Linux checks passed, no \
                     Mac check failed and main's workflow files"
                        .into(),
                ));
            };
            chosen
        }
    };
    if let Some((_, tag)) = last {
        let diff = git::text(dir, &["diff", "--name-only", "-z", tag, &commit]).await?;
        if !diff
            .split('\0')
            .any(|p| !p.is_empty() && update::affects_binary(p))
        {
            return Ok(Err(format!(
                "nothing the program is built from changed between {tag} and {commit}"
            )));
        }
    }
    let manifest = git::text(dir, &["show", &format!("{commit}:Cargo.toml")]).await?;
    let numbers: Vec<Number> = tags.iter().map(|(n, _)| *n).collect();
    let version = next(&manifest, &numbers)?;
    let since = match last {
        Some((_, tag)) => format!("{tag}..{commit}"),
        None => commit.clone(),
    };
    let commits = git::text(dir, &["rev-list", &since]).await?;
    let notes = notes(&merged(gh).await?, &commits.lines().collect());
    Ok(Ok(Release {
        commit,
        version,
        notes,
    }))
}

async fn holds(dir: &Path, args: &[&str]) -> bool {
    git::answer(dir, args).await.is_ok()
}

async fn json<T: serde::de::DeserializeOwned>(gh: &str, args: &[&str]) -> Result<T> {
    serde_json::from_str(&github::text(gh, args).await?)
        .with_context(|| format!("gh {}: not the JSON asked for", args.join(" ")))
}

/// A push run of `main`.
struct Run {
    commit: String,
    id: String,
    passed: bool,
}

async fn runs(gh: &str, workflow: &str) -> Result<Vec<Run>> {
    let args = [
        "run",
        "list",
        "--workflow",
        workflow,
        "--branch",
        "main",
        "--event",
        "push",
        "--limit",
        SEEN,
        "--json",
        "headSha,conclusion,databaseId",
    ];
    json::<Vec<serde_json::Value>>(gh, &args)
        .await?
        .iter()
        .map(|run| {
            let (Some(commit), Some(id)) = (run["headSha"].as_str(), run["databaseId"].as_u64())
            else {
                bail!("gh run list: a run without headSha or databaseId")
            };
            Ok(Run {
                commit: commit.to_string(),
                id: id.to_string(),
                passed: run["conclusion"] == "success",
            })
        })
        .collect()
}

/// What the answer about one commit is read from.
struct Asked<'a> {
    dir: &'a Path,
    gh: &'a str,
    /// The last release.
    tag: Option<&'a str>,
    rust: Vec<Run>,
    desktop: Vec<Run>,
}

impl Asked<'_> {
    /// Why `c` cannot be released; with `mac`, its Mac jobs must have passed too.
    async fn why_not(&self, c: &str, mac: bool) -> Result<Option<String>> {
        let ran: Vec<&str> = (self.rust.iter())
            .filter(|r| r.commit == c)
            .map(|r| &*r.id)
            .collect();
        if ran.is_empty() {
            return Ok(Some(format!(
                "no run of rust.yml for it is among the last {SEEN} pushes of main"
            )));
        }
        if self.desktop.iter().any(|r| r.commit == c && !r.passed) {
            return Ok(Some("its desktop run has not passed".into()));
        }
        if let Some(tag) = self.tag
            && !holds(self.dir, &["merge-base", "--is-ancestor", tag, c]).await
        {
            return Ok(Some(format!("it does not hold the last release {tag}")));
        }
        // GitHub lets the workflow's token tag no commit whose workflows differ from `main`'s.
        let same = [
            "diff",
            "--quiet",
            c,
            "origin/main",
            "--",
            ".github/workflows",
        ];
        if !holds(self.dir, &same).await {
            return Ok(Some(
                "its .github/workflows differ from main's, and GitHub lets the workflow's token \
                 tag no such commit: the merge that changed them has to wait for this release"
                    .into(),
            ));
        }
        let lacking = lacking(self.gh, &ran, mac).await?;
        Ok(
            (!lacking.is_empty())
                .then(|| format!("not passed in rust.yml: {}", lacking.join(", "))),
        )
    }
}

/// The jobs of the `rust.yml` runs `ids` that keep their commit from a release: a Linux job that
/// did not pass, and a Mac job that failed. A Mac job that was cancelled, waits or runs says
/// nothing, for the release tests the Mac itself (`release-build.yml`), but with `mac` it must
/// have passed.
async fn lacking(gh: &str, ids: &[&str], mac: bool) -> Result<Vec<&'static str>> {
    let mut out = Vec::new();
    for id in ids {
        let run: serde_json::Value = json(gh, &["run", "view", id, "--json", "jobs"]).await?;
        let Some(jobs) = run["jobs"].as_array() else {
            bail!("gh run view {id}: no jobs")
        };
        let passed = |name: &str| {
            let ended = ended(jobs, name);
            !ended.is_empty() && ended.iter().all(|c| *c == "success")
        };
        let mac_failed = |name: &str| {
            let ended = ended(jobs, name);
            ended.iter().any(|c| *c == "failure" || *c == "timed_out")
        };
        out.extend(LINUX.iter().filter(|name| !passed(name)));
        out.extend(
            MAC.iter()
                .filter(|name| if mac { !passed(name) } else { mac_failed(name) }),
        );
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// How the jobs `name` of a run ended; a job of a matrix is `name (value)`.
fn ended<'a>(jobs: &'a [serde_json::Value], name: &str) -> Vec<&'a str> {
    jobs.iter()
        .filter(|j| {
            j["name"]
                .as_str()
                .is_some_and(|n| n.split(" (").next() == Some(name))
        })
        .map(|j| j["conclusion"].as_str().unwrap_or_default())
        .collect()
}

/// The number after the releases `tags`: major and minor of `manifest` (`Cargo.toml`), and the
/// patch one above the highest release of that minor, else the manifest's own.
fn next(manifest: &str, tags: &[Number]) -> Result<String> {
    let manifest: toml::Table = toml::from_str(manifest).context("Cargo.toml")?;
    let cargo = manifest
        .get("package")
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str())
        .and_then(version::triple)
        .context("Cargo.toml has no package version")?;
    let patch = tags
        .iter()
        .filter(|t| (t.0, t.1) == (cargo.0, cargo.1))
        .map(|t| t.2 + 1)
        .max()
        .unwrap_or(cargo.2);
    let new = (cargo.0, cargo.1, patch);
    if let Some(high) = tags.iter().max().filter(|h| **h >= new) {
        bail!(
            "Cargo.toml says {}.{}, below the release {}.{}.{}",
            cargo.0,
            cargo.1,
            high.0,
            high.1,
            high.2
        );
    }
    Ok(format!("{}.{}.{}", new.0, new.1, new.2))
}

async fn merged(gh: &str) -> Result<Vec<serde_json::Value>> {
    let args = [
        "pr",
        "list",
        "--state",
        "merged",
        "--base",
        "main",
        "--limit",
        MERGED,
        "--json",
        "number,title,body,url,mergeCommit",
    ];
    json(gh, &args).await
}

/// The notes of the release that holds `commits`: what must be done by hand first (the `By hand:`
/// lines of the PR texts), then each PR's title with its link.
fn notes(prs: &[serde_json::Value], commits: &HashSet<&str>) -> String {
    let (mut by_hand, mut changes) = (String::new(), String::new());
    let mut ours: Vec<_> = prs
        .iter()
        .filter(|p| {
            p["mergeCommit"]["oid"]
                .as_str()
                .is_some_and(|c| commits.contains(c))
        })
        .collect();
    ours.sort_by_key(|p| p["number"].as_u64());
    for p in ours {
        let link = format!(
            "[#{}]({})",
            p["number"],
            p["url"].as_str().unwrap_or_default()
        );
        for line in p["body"].as_str().unwrap_or_default().lines() {
            let line = line.trim().trim_start_matches(['-', '*', ' ']);
            if let Some(what) = line.strip_prefix("By hand:") {
                let what = what.trim_matches(['*', ' ']);
                let _ = writeln!(by_hand, "- {what} ({link})");
            }
        }
        let title = p["title"].as_str().unwrap_or_default();
        let _ = writeln!(changes, "- {title} ({link})");
    }
    if !by_hand.is_empty() {
        by_hand = format!("## By hand\n\n{by_hand}\n");
    }
    format!("{by_hand}## Changes\n\n{changes}")
}

#[cfg(test)]
mod tests;
