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

/// The simple commands of a shell line, each as its words, quotes taken off. Enough to find
/// the path an `add` was given; what a variable or `$(…)` holds is not known here.
fn commands(line: &str) -> Vec<Vec<String>> {
    let (mut all, mut words, mut word) = (vec![], Vec::<String>::new(), None::<String>);
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => word.get_or_insert_default().push(c),
            (_, '\\') => match chars.next() {
                Some('\n') | None => {}
                Some(next) => word.get_or_insert_default().push(next),
            },
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, ' ' | '\t') => words.extend(word.take()),
            (None, ';' | '&' | '|' | '\n' | '(' | ')') => {
                words.extend(word.take());
                if !words.is_empty() {
                    all.push(std::mem::take(&mut words));
                }
            }
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    if !words.is_empty() {
        all.push(words);
    }
    all
}

/// `path` as a word of a command names it from `dir`.
fn resolve(path: &str, dir: &Path, home: Option<&Path>) -> PathBuf {
    let in_home = path
        .strip_prefix("~/")
        .or_else(|| path.strip_prefix("$HOME/"));
    match (in_home, home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => dir.join(path),
    }
}

/// The path `git worktree add` was given: its first argument that is no option.
fn added_path(args: &[String]) -> Option<&str> {
    let mut args = args.iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "-b" | "-B" | "--reason" => {
                args.next();
            }
            "--" => return args.next().map(String::as_str),
            a if a.starts_with('-') => {}
            a => return Some(a),
        }
    }
    None
}

/// The path herdr's answer to `worktree create` names.
fn answered_path(output: &str) -> Option<String> {
    let whole = std::iter::once(output).chain(output.lines());
    whole
        .filter_map(|text| serde_json::from_str::<Value>(text.trim()).ok())
        .find_map(|answer| {
            let res = answer.get("result").unwrap_or(&answer);
            res["worktree"]["path"]
                .as_str()
                .or_else(|| res["workspace"]["worktree"]["checkout_path"].as_str())
                .map(str::to_string)
        })
}

/// `resolve`, unless what the word names is not in the text: a variable or `$(…)`, or a
/// relative path from a directory nobody knows.
fn readable(path: &str, dir: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    let rest = path.strip_prefix("$HOME/").unwrap_or(path);
    if rest.contains(['$', '`']) {
        return None;
    }
    let fixed = path.starts_with('/')
        || (home.is_some() && (path.starts_with("~/") || path.starts_with("$HOME/")));
    match dir {
        Some(dir) => Some(resolve(path, dir, home)),
        None => fixed.then(|| resolve(path, Path::new("/"), home)),
    }
}

/// The paths `command` asked for a worktree at, run from `cwd`: what each
/// `git [-C dir] worktree add` was given, and what `herdr worktree create` was given or
/// answered. `None` for one the text does not tell.
fn asked_paths(
    command: &str,
    output: &str,
    cwd: &Path,
    home: Option<&Path>,
) -> Vec<Option<PathBuf>> {
    let mut at = Some(cwd.to_path_buf());
    let mut out = Vec::new();
    for words in commands(command) {
        let program = words
            .iter()
            .position(|w| matches!(w.rsplit('/').next(), Some("cd" | "git" | "herdr")));
        let Some(program) = program else {
            continue;
        };
        let args = &words[program + 1..];
        match words[program].rsplit('/').next() {
            Some("cd") => {
                at = args
                    .first()
                    .and_then(|d| readable(d, at.as_deref(), home))
                    .filter(|to| to.is_dir());
            }
            Some("git") => {
                let mut dir = at.clone();
                let mut args = args;
                while let Some(first) = args.first().filter(|a| a.starts_with('-')) {
                    let takes = if first == "-C" || first == "-c" { 2 } else { 1 };
                    if first == "-C"
                        && let Some(to) = args.get(1)
                    {
                        dir = readable(to, dir.as_deref(), home);
                    }
                    args = args.get(takes..).unwrap_or_default();
                }
                if let [worktree, add, rest @ ..] = args
                    && worktree == "worktree"
                    && add == "add"
                {
                    out.push(added_path(rest).and_then(|p| readable(p, dir.as_deref(), home)));
                }
            }
            _ => {
                if !matches!(args, [w, c, ..] if w == "worktree" && c == "create") {
                    continue;
                }
                let given = args
                    .windows(2)
                    .find(|p| p[0] == "--path")
                    .map(|p| p[1].clone());
                let path = given.or_else(|| answered_path(output));
                out.push(path.and_then(|p| readable(&p, at.as_deref(), home)));
            }
        }
    }
    out
}

/// The trees a PostToolUse input's shell command just made: at a path it asked for, born
/// within `FRESH` of `now`, and unmarked.
fn made_by(input: &Value, home: Option<&Path>, now: SystemTime) -> Vec<String> {
    let (Some(command), Some(cwd)) = (
        input["tool_input"]["command"].as_str(),
        input["cwd"].as_str(),
    ) else {
        return vec![];
    };
    let response = &input["tool_response"];
    let output = match response["stdout"].as_str() {
        Some(out) => out.to_string(),
        None => response.as_str().unwrap_or_default().to_string(),
    };
    let mut out = Vec::new();
    for path in asked_paths(command, &output, Path::new(cwd), home)
        .into_iter()
        .flatten()
    {
        let path = crate::scan::real(&path.to_string_lossy());
        let fresh = crate::sweep::made_at(&path)
            .and_then(|made| now.duration_since(made).ok())
            .is_some_and(|age| age <= FRESH);
        if fresh && crate::scan::marked_agent(&path).is_none() && !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

/// The record of the tree at `path`, made by the command of `input`.
fn birth_of(input: &Value, path: String, agent: &str, task: Option<&str>) -> Birth {
    Birth {
        path,
        agent: agent.to_string(),
        session: input["session_id"].as_str().map(str::to_string),
        task: task.map(str::to_string),
        at: Utc::now(),
        command: input["tool_input"]["command"].as_str().map(str::to_string),
    }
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
    let home = crate::tmpdir::home();
    let trees = made_by(&input, home.as_deref(), SystemTime::now());
    if trees.is_empty() {
        return;
    }
    let Some((agent, _)) = crate::signal::who(host).await else {
        return;
    };
    let task = task_of(paths, hub, token_file, &agent).await;
    for path in trees {
        record(&birth_of(&input, path, &agent, task.as_deref()));
    }
}

/// How long after a command began its tree may appear, when the command does not name it in
/// words this can read (a path in a variable, herdr choosing it).
const UNNAMED: Duration = Duration::from_secs(60);

/// Whether a simple command of `line` adds or creates a worktree.
fn makes_a_tree(line: &str) -> bool {
    commands(line).iter().any(|words| {
        words
            .iter()
            .any(|w| matches!(w.rsplit('/').next(), Some("git" | "herdr")))
            && words
                .windows(2)
                .any(|p| p[0] == "worktree" && matches!(p[1].as_str(), "add" | "create"))
    })
}

/// The shell command of a Claude Code `transcript` that made the tree at `tree`, born at
/// `made`: one that adds or creates a worktree, run just before — and either naming this path,
/// or naming one the text does not tell and run within `UNNAMED` of the birth.
fn proof(transcript: &str, tree: &str, made: SystemTime, home: Option<&Path>) -> Option<String> {
    let made = DateTime::<Utc>::from(made);
    // The tree's time is coarser than the transcript's clock.
    let early = chrono::Duration::seconds(5);
    transcript.lines().find_map(|line| {
        let line: Value = serde_json::from_str(line).ok()?;
        let at = DateTime::parse_from_rfc3339(line["timestamp"].as_str()?)
            .ok()?
            .with_timezone(&Utc);
        let after = (made - at + early).to_std().ok()?;
        let cwd = Path::new(line["cwd"].as_str()?);
        line["message"]["content"].as_array()?.iter().find_map(|c| {
            let command = c["input"]["command"].as_str()?;
            if c["type"] != "tool_use" || !makes_a_tree(command) {
                return None;
            }
            let asked = asked_paths(command, "", cwd, home);
            let named = asked
                .iter()
                .flatten()
                .any(|p| crate::scan::real(&p.to_string_lossy()) == tree);
            // Every path read and none this tree: the command made another one.
            let unread = asked.is_empty() || asked.iter().any(Option::is_none);
            if !named && !unread {
                return None;
            }
            let limit = if named { FRESH } else { UNNAMED };
            (after <= limit + Duration::from_secs(5)).then(|| command.to_string())
        })
    })
}

/// The transcript of the Claude session `session` under the config dir `config`.
fn transcript_of(config: &Path, session: &str) -> Option<String> {
    std::fs::read_dir(config.join("projects"))
        .ok()?
        .flatten()
        .find_map(|dir| std::fs::read_to_string(dir.path().join(format!("{session}.jsonl"))).ok())
}

/// `worktree claim <path>`: marks a tree with no owner for the agent that asks, once its own
/// transcript shows the command that made it. The answer is checked, never taken on trust.
pub async fn claim(
    paths: &Paths,
    hub: Option<&str>,
    token_file: Option<&Path>,
    host: &str,
    path: &str,
) -> anyhow::Result<String> {
    use anyhow::{Context, bail};
    let tree = crate::scan::real(path);
    if crate::scan::worktree_gitdir(&tree).is_none() {
        bail!("{tree} is no linked worktree");
    }
    if let Some(owner) = crate::scan::marked_agent(&tree) {
        bail!("{tree} already has an owner: {owner}");
    }
    let (agent, _) = crate::signal::who(host)
        .await
        .context("run this in your agent's herdr pane")?;
    let session = std::env::var("CLAUDE_CODE_SESSION_ID")
        .context("only a Claude Code session can be checked: CLAUDE_CODE_SESSION_ID is not set")?;
    let home = crate::tmpdir::home();
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".claude")))
        .context("no Claude config dir")?;
    let transcript = transcript_of(&config, &session)
        .with_context(|| format!("no transcript of session {session}"))?;
    let made = crate::sweep::made_at(&tree).context("when the tree was made cannot be read")?;
    let Some(command) = proof(&transcript, &tree, made, home.as_deref()) else {
        bail!(
            "your session's transcript has no `git worktree add` or `herdr worktree create` \
             that made {tree}; nothing recorded"
        );
    };
    let task = task_of(paths, hub, token_file, &agent).await;
    let birth = Birth {
        path: tree.clone(),
        agent: agent.clone(),
        session: Some(session),
        task,
        at: DateTime::<Utc>::from(made),
        command: Some(command),
    };
    if !record(&birth) {
        bail!("{tree} could not be marked");
    }
    Ok(format!("{tree} is recorded as made by {agent}"))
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
        git(&repo, &["config", "maintenance.auto", "false"]);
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

    /// A PostToolUse input of Claude Code, as it comes for a shell command.
    fn input(command: &str, stdout: &str, cwd: &Path) -> Value {
        serde_json::json!({
            "hook_event_name": "PostToolUse",
            "session_id": "sid",
            "cwd": cwd,
            "tool_name": "Bash",
            "tool_input": { "command": command },
            "tool_response": { "stdout": stdout, "stderr": "" },
        })
    }

    fn found(tmp: &Path, command: &str, stdout: &str, cwd: &Path) -> Vec<String> {
        made_by(&input(command, stdout, cwd), Some(tmp), SystemTime::now())
    }

    #[test]
    fn a_tree_at_the_path_the_command_asked_for_is_found() {
        let (tmp, repo, tree) = fixture();
        let t = tmp.path();
        for (command, cwd) in [
            ("git worktree add --detach ../trees/extra", repo.as_path()),
            (
                "cd ~/repo && git worktree add -b b '../trees/extra' main 2>&1",
                t,
            ),
            ("git -C repo worktree add --detach \"$HOME/trees/extra\"", t),
            ("herdr worktree create --branch b --path trees/extra", t),
        ] {
            assert_eq!(
                found(t, command, "", cwd),
                std::slice::from_ref(&tree),
                "{command}"
            );
        }
        // herdr names the path only in its answer.
        let answer = format!("{{\"result\":{{\"worktree\":{{\"path\":\"{tree}\"}}}}}}");
        let create = "herdr worktree create --branch b";
        assert_eq!(found(t, create, &answer, &repo), [tree]);
    }

    #[test]
    fn a_tree_the_command_only_names_or_lists_is_left_alone() {
        let (tmp, repo, extra) = fixture();
        let t = tmp.path();
        git(
            &repo,
            &["worktree", "add", "-q", "--detach", "../trees/mine"],
        );
        let mine = crate::scan::real(&t.join("trees/mine").to_string_lossy());
        let listed = format!("{extra} abc (detached HEAD)\n{mine} abc (detached HEAD)\n");
        let add = "git worktree add --detach ../trees/mine && git worktree list";
        assert_eq!(found(t, add, &listed, &repo), [mine]);
        for command in [
            "git worktree add ../other/extra",
            "git worktree add -b extra ../trees/new",
            "git worktree list # worktree add ../trees/extra",
            "echo 'git worktree add ../trees/extra'",
        ] {
            assert_eq!(
                found(t, command, &listed, &repo),
                Vec::<String>::new(),
                "{command}"
            );
        }
        let add = input("git worktree add ../trees/extra", "", &repo);
        let later = SystemTime::now() + FRESH + FRESH;
        assert_eq!(made_by(&add, None, later), Vec::<String>::new(), "too old");
        assert!(record(&birth(&extra, "agent:h/s/first")));
        assert_eq!(
            made_by(&add, None, SystemTime::now()),
            Vec::<String>::new(),
            "already marked"
        );
    }

    #[test]
    fn the_record_of_a_hooked_tree_carries_the_session_and_the_command() {
        let add = input("git worktree add ../x", "", Path::new("/r"));
        let birth = birth_of(&add, "/x".into(), "agent:h/s/a", Some("o/r#7"));
        assert_eq!(birth.session.as_deref(), Some("sid"));
        assert_eq!(birth.command.as_deref(), Some("git worktree add ../x"));
        assert_eq!(birth.task.as_deref(), Some("o/r#7"));
    }

    #[test]
    fn a_claim_holds_only_for_the_command_that_made_the_tree() {
        let (tmp, repo, tree) = fixture();
        let made = crate::sweep::made_at(&tree).unwrap();
        let line = |command: &str, before: i64| {
            let at = DateTime::<Utc>::from(made) - chrono::Duration::seconds(before);
            serde_json::json!({
                "type": "assistant",
                "timestamp": at.to_rfc3339(),
                "cwd": repo,
                "message": { "content": [
                    { "type": "tool_use", "name": "Bash", "input": { "command": command } },
                ] },
            })
            .to_string()
        };
        let holds = |command: &str, before: i64| {
            proof(&line(command, before), &tree, made, Some(tmp.path())).is_some()
        };
        let named = "git worktree add ../trees/extra";
        assert!(
            holds(named, 300),
            "it names the tree, then built for a while"
        );
        let unread = "git worktree add \"$DIR/x\"";
        assert!(holds(unread, 2), "born as it ran");
        assert!(holds("herdr worktree create --branch b", 2));
        assert!(!holds(unread, 300), "another tree's time");
        assert!(!holds("git worktree add ../trees/other", 2), "another tree");
        assert!(!holds("git -C . worktree add ../trees/other -b x", 2));
        assert!(holds("cd \"$D\" && git worktree add rel", 2), "from where?");
        assert!(!holds(named, -60), "the tree was there before the command");
        assert!(!holds("git worktree list", 2), "makes nothing");
        assert!(!holds("echo worktree add", 2), "no program that makes one");
        assert!(proof("not json\n", &tree, made, None).is_none());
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
