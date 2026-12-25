//! The record a worktree gets at birth (#1830). Spawn writes it for the tree it makes; the
//! PostToolUse hook for a tree an agent made itself, with `git worktree add` or
//! `herdr worktree create`.
//!
//! Two files in the tree's git admin dir: `scan::SPAWN_MARK` names the agent (the proof retire
//! and the sweep trust, its format unchanged so an older host reads it), and `BIRTH` says how
//! the tree came to be.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::Paths;

/// The file beside the mark.
const BIRTH: &str = "agent-fleet-birth";

/// How old a tree may be when the command that made it ends: Claude Code's longest shell call
/// is 10 minutes. An older tree the command only names is not this command's.
const FRESH: Duration = Duration::from_secs(15 * 60);

/// One hub read for the issue number; the record is written without it when it takes longer.
const HUB_BUDGET: Duration = Duration::from_secs(2);

#[derive(Debug, Serialize, Deserialize)]
pub struct Birth {
    pub path: String,
    pub agent: String,
    /// The harness session that made it, to find its transcript.
    #[serde(default)]
    pub session: Option<String>,
    /// The task the agent was spawned for, as `owner/repo#issue`.
    #[serde(default)]
    pub task: Option<String>,
    pub at: DateTime<Utc>,
    /// The shell command that made it; `None` for the tree a spawn made.
    #[serde(default)]
    pub command: Option<String>,
}

/// Marks `birth.path` for `birth.agent`, unless the tree already has a mark: the first record
/// stands. `false` when nothing was written.
pub fn record(birth: &Birth) -> bool {
    let Some(gd) = crate::scan::worktree_gitdir(&birth.path) else {
        return false;
    };
    let mark = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(gd.join(crate::scan::SPAWN_MARK));
    let Ok(mut mark) = mark else {
        return false;
    };
    if std::io::Write::write_all(&mut mark, birth.agent.as_bytes()).is_err() {
        return false;
    }
    if let Ok(json) = serde_json::to_vec(birth) {
        let _ = std::fs::write(gd.join(BIRTH), json);
    }
    true
}

/// The record of the tree at `path`.
pub fn read(path: &str) -> Option<Birth> {
    let gd = crate::scan::worktree_gitdir(path)?;
    serde_json::from_slice(&std::fs::read(gd.join(BIRTH)).ok()?).ok()
}

/// Whether an agent made the tree with its own command, so it is not the tree of its spawn.
pub fn by_command(path: &str) -> bool {
    read(path).is_some_and(|b| b.command.is_some())
}

/// The words of a shell command or of a tool's output, quotes and punctuation off.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || "\"'`;&|(),<>=:{}[]".contains(c))
        .filter(|w| !w.is_empty())
}

/// Whether `command` can make a worktree: `git [-C dir] worktree add`, `herdr worktree create`.
fn makes_a_tree(command: &str) -> bool {
    let w: Vec<&str> = words(command).collect();
    w.windows(2)
        .any(|p| p[0] == "worktree" && matches!(p[1], "add" | "create"))
}

/// The directories whose repository `command` may have added a tree to: `cwd`, and what
/// follows `cd`, `-C` or `--cwd`.
fn dirs(command: &str, cwd: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let w: Vec<&str> = words(command).collect();
    let mut out = vec![cwd.to_path_buf()];
    for p in w.windows(2) {
        if matches!(p[0], "cd" | "-C" | "--cwd") {
            let dir = match (p[1].strip_prefix("~/"), home) {
                (Some(rest), Some(home)) => home.join(rest),
                _ => cwd.join(p[1]),
            };
            if dir.is_dir() && !out.contains(&dir) {
                out.push(dir);
            }
        }
    }
    out
}

/// The unmarked trees `command` made: listed by a repository it worked in, born within `FRESH`
/// of `now`, and named by the command or its output.
fn made_by(
    command: &str,
    output: &str,
    cwd: &Path,
    home: Option<&Path>,
    now: SystemTime,
) -> Vec<String> {
    let named: Vec<&str> = words(command)
        .chain(words(output))
        .filter_map(|w| w.trim_end_matches(['/', '.']).rsplit('/').next())
        .collect();
    let mut out = Vec::new();
    for dir in dirs(command, cwd, home) {
        let Some(list) = crate::worktree::git(&dir, &["worktree", "list", "--porcelain"]) else {
            continue;
        };
        for (path, ..) in crate::scan::parse_worktrees(&list) {
            let path = crate::scan::real(&path);
            let name = Path::new(&path).file_name().and_then(|n| n.to_str());
            let fresh = crate::sweep::made_at(&path)
                .and_then(|made| now.duration_since(made).ok())
                .is_some_and(|age| age <= FRESH);
            if name.is_some_and(|n| named.contains(&n))
                && fresh
                && crate::scan::marked_agent(&path).is_none()
                && !out.contains(&path)
            {
                out.push(path);
            }
        }
    }
    out
}

/// The shell command of a PostToolUse input that can make a worktree, and its output.
fn tree_command(input: &Value) -> Option<(&str, String)> {
    let command = input["tool_input"]["command"].as_str()?;
    if !makes_a_tree(command) {
        return None;
    }
    let response = &input["tool_response"];
    let output = match response["stdout"].as_str() {
        Some(out) => out.to_string(),
        None => response.to_string(),
    };
    Some((command, output))
}

/// The PostToolUse step: marks each tree the agent's command just made. Silent on every
/// failure; a tree it misses has no record, as before.
pub async fn hook(
    paths: &Paths,
    hub: Option<&str>,
    token_file: Option<&Path>,
    host: &str,
    input: &str,
) {
    let input: Value = serde_json::from_str(input).unwrap_or_default();
    let Some((command, output)) = tree_command(&input) else {
        return;
    };
    let Some(cwd) = input["cwd"].as_str() else {
        return;
    };
    let home = crate::tmpdir::home();
    let trees = made_by(
        command,
        &output,
        Path::new(cwd),
        home.as_deref(),
        SystemTime::now(),
    );
    if trees.is_empty() {
        return;
    }
    let Some((agent, _)) = crate::signal::who(host).await else {
        return;
    };
    let task = task_of(paths, hub, token_file, &agent).await;
    for path in trees {
        record(&Birth {
            path,
            agent: agent.clone(),
            session: input["session_id"].as_str().map(str::to_string),
            task: task.clone(),
            at: Utc::now(),
            command: Some(command.to_string()),
        });
    }
}

async fn task_of(
    paths: &Paths,
    hub: Option<&str>,
    token_file: Option<&Path>,
    agent: &str,
) -> Option<String> {
    let token =
        crate::client::read_token(&token_file.map_or_else(|| paths.token(), Path::to_path_buf))
            .ok()?;
    let hub = hub.map_or_else(|| paths.hub_url(), str::to_string);
    let client = crate::client::Client::new(&hub, token, paths.spool());
    let state = tokio::time::timeout(HUB_BUDGET, client.state())
        .await
        .ok()?
        .ok()?;
    let request = &crate::state::find_spawn(&state, agent)?.request;
    Some(format!("{}#{}", request.repo, request.issue?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A repo at `repo` with one commit, and an extra tree at `trees/extra`.
    fn fixture() -> (tempfile::TempDir, PathBuf, String) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(
            &repo,
            &["worktree", "add", "-q", "--detach", "../trees/extra"],
        );
        let tree = crate::scan::real(&tmp.path().join("trees/extra").to_string_lossy());
        (tmp, repo, tree)
    }

    fn birth(path: &str, agent: &str) -> Birth {
        Birth {
            path: path.into(),
            agent: agent.into(),
            session: Some("sid".into()),
            task: Some("o/r#7".into()),
            at: Utc::now(),
            command: Some("git worktree add ../trees/extra".into()),
        }
    }

    #[test]
    fn a_tree_its_command_named_is_found_however_the_command_reached_the_repo() {
        let (tmp, repo, tree) = fixture();
        let now = SystemTime::now();
        let found = |command: &str, output: &str, cwd: &Path| {
            made_by(command, output, cwd, Some(tmp.path()), now)
        };
        let add = "git worktree add --detach ../trees/extra";
        assert_eq!(found(add, "", &repo), std::slice::from_ref(&tree));
        for command in [
            "cd ~/repo && git worktree add ../trees/extra",
            "git -C repo worktree add \"$DIR/extra\"",
        ] {
            assert_eq!(
                found(command, "", tmp.path()),
                std::slice::from_ref(&tree),
                "{command}"
            );
        }
        // herdr names the path only in its answer.
        let answer = format!("{{\"worktree\":{{\"path\":\"{tree}\"}}}}");
        assert_eq!(
            found("herdr worktree create --branch b", &answer, &repo),
            [tree]
        );
    }

    #[test]
    fn a_tree_the_command_did_not_make_is_left_alone() {
        let (tmp, repo, tree) = fixture();
        let now = SystemTime::now();
        let add = "git worktree add ../trees/other";
        assert_eq!(
            made_by(add, "", &repo, None, now),
            Vec::<String>::new(),
            "another tree's name"
        );
        let add = "git worktree add ../trees/extra";
        assert_eq!(
            made_by(add, "", &repo, None, now + FRESH + FRESH),
            Vec::<String>::new(),
            "older than any call"
        );
        assert!(record(&birth(&tree, "agent:h/s/first")));
        assert_eq!(
            made_by(add, "", &repo, None, now),
            Vec::<String>::new(),
            "already marked"
        );
        assert_eq!(
            made_by(add, "", tmp.path(), None, now),
            Vec::<String>::new(),
            "no repo there"
        );
    }

    #[test]
    fn only_a_command_that_makes_a_tree_is_read() {
        for command in [
            "git worktree add ../x",
            "git -C /r worktree add -b b ../x main",
            "herdr worktree create --branch b",
        ] {
            assert!(makes_a_tree(command), "{command}");
        }
        for command in [
            "git worktree list",
            "git worktree remove ../x",
            "git add worktree",
        ] {
            assert!(!makes_a_tree(command), "{command}");
        }
    }

    #[test]
    fn the_record_is_the_mark_and_how_the_tree_came_to_be_and_the_first_one_stands() {
        let (_tmp, _repo, tree) = fixture();
        assert!(record(&birth(&tree, "agent:h/s/first")));
        assert!(!record(&birth(&tree, "agent:h/s/second")));
        assert_eq!(
            crate::scan::marked_agent(&tree).as_deref(),
            Some("agent:h/s/first")
        );
        let read = read(&tree).unwrap();
        assert_eq!(read.task.as_deref(), Some("o/r#7"));
        assert!(by_command(&tree));
    }
}
