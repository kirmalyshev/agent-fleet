//! What the next release is (#2003): the commit of `main`, its number and its notes.
//! `.github/workflows/release.yml` asks it; it changes nothing.

use crate::{forge::github, git, update, version};
use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::Path;

type Number = (u64, u64, u64);

/// The runs of `main`'s pushes read for green commits, and the merged PRs for the notes.
const SEEN: &str = "200";
const MERGED: &str = "500";

/// Names the one commit a person approved, as a whole sha; lines of `#` are comments. Until a
/// release holds that commit, no other is taken.
const APPROVED: &str = ".agent-fleet/release-commit";

#[derive(Debug)]
pub(crate) struct Release {
    pub commit: String,
    pub version: String,
    pub notes: String,
}

/// The release to make from `dir`, a whole clone with `origin/main` and the tags; `Err` of the
/// inner result says why there is none.
pub(crate) async fn plan(dir: &Path, gh: &str) -> Result<std::result::Result<Release, String>> {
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
    let passed = green(gh).await?;
    let mut named = approved(dir).await?;
    if let (Some(n), Some((_, tag))) = (&named, last)
        && holds(dir, &["merge-base", "--is-ancestor", n, tag]).await
    {
        named = None;
    }
    let commit = match named {
        Some(n) => {
            let why = if !newest_first.lines().any(|c| c == n) {
                Some("it is no commit of main after the last release")
            } else {
                unfit(dir, &n, last, &passed).await
            };
            if let Some(why) = why {
                return Ok(Err(format!(
                    "{APPROVED} names {n}, and {why}; no other commit is taken"
                )));
            }
            n
        }
        None => {
            let mut chosen = None;
            for c in newest_first.lines() {
                if unfit(dir, c, last, &passed).await.is_none() {
                    chosen = Some(c.to_string());
                    break;
                }
            }
            let Some(commit) = chosen else {
                return Ok(Err(
                    "no commit of main after the last release has all its checks passed with \
                     main's workflow files"
                        .into(),
                ));
            };
            commit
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

/// Why the commit `c` of `main` cannot be released; `None` when it can.
async fn unfit(
    dir: &Path,
    c: &str,
    last: Option<&(Number, String)>,
    passed: &HashSet<String>,
) -> Option<&'static str> {
    if !passed.contains(c) {
        return Some("its checks have not all passed");
    }
    if let Some((_, tag)) = last
        && !holds(dir, &["merge-base", "--is-ancestor", tag, c]).await
    {
        return Some("the last release is not before it");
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
    if !holds(dir, &same).await {
        return Some("its workflow files differ from main's");
    }
    None
}

/// What `origin/main`'s [`APPROVED`] names; `None` when there is no such file or it names nothing.
async fn approved(dir: &Path) -> Result<Option<String>> {
    if git::text(dir, &["ls-tree", "origin/main", "--", APPROVED])
        .await?
        .trim()
        .is_empty()
    {
        return Ok(None);
    }
    let text = git::text(dir, &["show", &format!("origin/main:{APPROVED}")]).await?;
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    match (lines.next(), lines.next()) {
        (None, _) => Ok(None),
        (Some(sha), None) if sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) => {
            Ok(Some(sha.to_ascii_lowercase()))
        }
        _ => bail!("{APPROVED} must name one commit by its whole sha"),
    }
}

async fn holds(dir: &Path, args: &[&str]) -> bool {
    git::answer(dir, args).await.is_ok()
}

async fn json(gh: &str, args: &[&str]) -> Result<Vec<serde_json::Value>> {
    serde_json::from_str(&github::text(gh, args).await?)
        .with_context(|| format!("gh {}: not a list", args.join(" ")))
}

/// The commits of `main` whose push runs all passed: `Rust`, and `Desktop app` where it ran. A
/// run a newer push replaced ended `cancelled`, so its commit is not one.
async fn green(gh: &str) -> Result<HashSet<String>> {
    let mut passed: HashMap<&str, HashMap<String, bool>> = HashMap::new();
    for workflow in ["rust.yml", "desktop.yml"] {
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
            "headSha,conclusion",
        ];
        for run in json(gh, &args).await? {
            let Some(sha) = run["headSha"].as_str() else {
                bail!("gh run list: a run without headSha")
            };
            let ok = run["conclusion"] == "success";
            *passed
                .entry(workflow)
                .or_default()
                .entry(sha.to_string())
                .or_insert(true) &= ok;
        }
    }
    let desktop = passed.remove("desktop.yml").unwrap_or_default();
    Ok(passed
        .remove("rust.yml")
        .unwrap_or_default()
        .into_iter()
        .filter(|(sha, ok)| *ok && desktop.get(sha) != Some(&false))
        .map(|(sha, _)| sha)
        .collect())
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
