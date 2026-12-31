//! The scripts a repository hands the fleet by their place (#1902): what `repo check` says of
//! each, and the samples to start from. Whether one may run is `git::repo_script`'s to say, as
//! it says it to the host; nothing here runs a script.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use chrono::{DateTime, Utc};

use crate::state::State;

use anyhow::{Context, Result};

use crate::fleet_config::FleetConfig;

/// The brief of the agent that sets a repository up for the fleet (#2895).
pub const BRIEF: &str = include_str!("samples/brief.md");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    Ready,
    Retire,
    Clean,
    Left,
}

impl Script {
    pub const ALL: [Script; 4] = [Self::Ready, Self::Retire, Self::Clean, Self::Left];

    pub fn path(self) -> &'static str {
        match self {
            Self::Ready => crate::spawn::REPO_READY,
            Self::Retire => crate::retire::REPO_RETIRE,
            Self::Clean => crate::sweep::REPO_CLEAN_SH,
            Self::Left => crate::sweep::REPO_LEFT_SH,
        }
    }

    pub fn sample(self) -> &'static str {
        match self {
            Self::Ready => include_str!("samples/ready.sh"),
            Self::Retire => include_str!("samples/retire.sh"),
            Self::Clean => include_str!("samples/clean.sh"),
            Self::Left => include_str!("samples/left.sh"),
        }
    }

    /// What it is for, in a person's words.
    fn job(self) -> &'static str {
        match self {
            Self::Ready => "prepare a new worktree",
            Self::Retire => "clean up after a worktree",
            Self::Clean => "clean leftovers",
            Self::Left => "list what is left",
        }
    }

    /// What the fleet does with no command for it.
    fn without(self) -> &'static str {
        match self {
            Self::Ready => "A new worktree gets only what git holds: no dependencies, no env files",
            Self::Retire => "The fleet deletes the folder; a database or containers, if any, stay",
            Self::Clean => "What the repository's own programs leave behind, if anything, stays",
            Self::Left => "The fleet cannot say what stayed behind",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    /// The command the fleet runs: a key of `fleet.toml`, else the script's path.
    Uses(String),
    Unusable(String),
    Sample,
    /// The repository's `./dev clean`, seen (`dev_cleans`) and not used by the fleet.
    DevClean,
    /// The fleet has no command for it. Whether the repository has one is not known.
    Unknown,
}

/// What the fleet would make of `script` in `checkout`. `cfg`: the fleet.toml that applies
/// there, the checkout's or the machine's; None: there is none.
pub async fn check(checkout: &Path, cfg: Option<&FleetConfig>, script: Script) -> Found {
    let rel = script.path();
    let key = match script {
        Script::Ready => cfg.and_then(|c| c.ready.as_deref()),
        Script::Retire => cfg.and_then(FleetConfig::retire_script),
        Script::Clean | Script::Left => None,
    };
    if let Some(command) = key {
        return runnable(
            &crate::fleet_config::command_in(checkout, command).0,
            command,
        );
    }
    let committed = match script {
        Script::Clean => crate::sweep::repo_clean(checkout).await,
        Script::Left => crate::sweep::repo_left(checkout).await,
        Script::Ready | Script::Retire => Ok(None),
    };
    match committed {
        Ok(Some(argv)) if argv != [rel] => {
            return runnable(&checkout.join(&argv[0]), &argv.join(" "));
        }
        Err(why) => {
            let why = why.to_string();
            return Found::Unusable(why.strip_prefix("skipped: ").unwrap_or(&why).to_string());
        }
        Ok(_) => {}
    }
    match crate::git::repo_script(checkout, rel) {
        Err(why) => Found::Unusable(why),
        Ok(true) => runnable(&checkout.join(rel), rel),
        Ok(false) if checkout.join(rel).exists() => Found::Sample,
        Ok(false) => Found::Unknown,
    }
}

/// `command`, whose program is `file`, as far as looking at the file tells.
fn runnable(file: &Path, command: &str) -> Found {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(file).map(|m| (m.is_file(), m.permissions().mode()));
    let at = file.display();
    match mode {
        Ok((true, mode)) if mode & 0o111 != 0 => {}
        Ok((true, _)) => return Found::Unusable(format!("`{command}`: {at} is not executable")),
        _ => return Found::Unusable(format!("`{command}`: there is no file {at}")),
    }
    match missing_program(file, std::env::var_os("PATH")) {
        Some(p) => Found::Unusable(format!(
            "`{command}` starts with {p}, which is not on this PATH"
        )),
        None => Found::Uses(command.to_string()),
    }
}

/// The program `script`'s first line names that is not there, where that line tells.
fn missing_program(script: &Path, path: Option<std::ffi::OsString>) -> Option<String> {
    let text = std::fs::read_to_string(script).ok()?;
    let mut words = text.lines().next()?.strip_prefix("#!")?.split_whitespace();
    let mut program = words.next()?;
    if Path::new(program).file_name()? == "env" {
        program = words.find(|w| !w.starts_with('-') && !w.contains('='))?;
    }
    let found = if program.contains('/') {
        Path::new(program).exists()
    } else {
        std::env::split_paths(&path?).any(|d| d.join(program).is_file())
    };
    (!found).then(|| program.to_string())
}

/// The word for a script that is there and cannot be used.
pub const BROKEN: &str = "scripts: broken";

/// What `repo ls` and `dev ls` say of a repository with neither `retire` nor `clean` (#1891).
pub const NO_CLEANUP: &str = "no cleanup the fleet uses: only the folder goes \
     (https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md#a-repositorys-own-scripts)";

/// One word for a repository, for `repo ls`.
pub fn word(found: &[(Script, Found)]) -> &'static str {
    let there = |s| {
        found
            .iter()
            .any(|(k, f)| *k == s && matches!(f, Found::Uses(_)))
    };
    if found.iter().any(|(_, f)| matches!(f, Found::Unusable(_))) {
        BROKEN
    } else if !there(Script::Retire) && !there(Script::Clean) {
        NO_CLEANUP
    } else if Script::ALL.into_iter().all(there) {
        "scripts: all"
    } else {
        "scripts: some"
    }
}

pub async fn check_all(checkout: &Path, machine: Option<&Path>) -> Vec<(Script, Found)> {
    // No fleet.toml anywhere is one thing; one that is there and cannot be read is another, and
    // the host refuses where its keys would say what runs.
    let there = checkout.join(".agent-fleet/fleet.toml").exists()
        || machine.is_some_and(|m| m.join("fleet.toml").exists());
    let cfg = there.then(|| crate::fleet_config::load_in(checkout, machine));
    let mut found = Vec::new();
    for s in Script::ALL {
        let f = match &cfg {
            Some(Err(why)) if matches!(s, Script::Ready | Script::Retire) => {
                Found::Unusable(format!("fleet.toml cannot be read: {why:#}"))
            }
            Some(Ok((c, _))) => check(checkout, Some(c), s).await,
            _ => check(checkout, None, s).await,
        };
        let is_open = matches!(f, Found::Sample | Found::Unknown);
        let f = match s {
            Script::Clean if is_open && dev_cleans(checkout) => Found::DevClean,
            _ => f,
        };
        found.push((s, f));
    }
    found
}

/// `why` in one line: a TOML error draws the place in the file (`1 | …`), which its first line names.
fn one_line(why: &str) -> String {
    let drawn = |l: &&str| {
        l.split_once('|')
            .is_some_and(|(n, _)| n.trim().chars().all(|c| c.is_ascii_digit()))
    };
    let said: Vec<&str> = why.lines().filter(|l| !drawn(l)).map(str::trim).collect();
    said.join(": ")
}

/// The lines of `repo check` for `repo`. They claim no more than is known (#2895): the fleet
/// sees its own scripts and keys, not a Makefile that does the same job.
pub fn report(repo: &str, found: &[(Script, Found)]) -> String {
    let mut out = String::new();
    for (s, f) in found {
        let says = match f {
            Found::Uses(command) => format!("uses {command}"),
            Found::Unusable(why) => format!("! cannot be used: {}", one_line(why)),
            Found::Sample => "still the unedited sample, not used".to_string(),
            Found::DevClean => {
                "not used by the fleet: `./dev clean` seems to be there, not tried".to_string()
            }
            Found::Unknown => format!("not known. {}", s.without()),
        };
        out += &format!("  {:<29} {says}\n", s.job());
    }
    let is_open = |f: &Found| matches!(f, Found::Sample | Found::Unknown);
    if found.iter().any(|(_, f)| is_open(f)) {
        let which = match found.iter().all(|(_, f)| is_open(f)) {
            true => "these",
            false => "the rest",
        };
        out += &format!("The fleet does not know whether {repo} has commands for {which}. ");
    }
    if found
        .iter()
        .any(|(_, f)| is_open(f) || *f == Found::DevClean)
    {
        out += &format!("One of your agents can look: agent-fleet repo sample {repo}\n");
    }
    out
}

/// A script longer than this, beside a `dev` that cleans, may repeat that tool (#2027).
const LONG_SCRIPT_LINES: usize = 30;

/// Whether the text of a script has a `clean` subcommand, as far as its lines tell: a case arm,
/// a quoted name or a function.
fn has_clean(script: &str) -> bool {
    script.lines().map(str::trim).any(|l| {
        // `ls | clean)` is `ls|clean)`.
        let l = l.split('|').map(str::trim).collect::<Vec<_>>().join("|");
        !l.starts_with('#')
            && (l.starts_with("clean)")
                || l.starts_with("clean|")
                || [
                    "in clean)",
                    "in clean|",
                    "|clean)",
                    "|clean|",
                    "\"clean\"",
                    "'clean'",
                    "clean()",
                    "cmd_clean",
                    "def clean",
                ]
                .iter()
                .any(|p| l.contains(p)))
    })
}

/// Whether `./dev` of `checkout`, or a script of the checkout it hands over to with `exec`, has
/// `clean`. It only reads them.
fn dev_cleans(checkout: &Path) -> bool {
    let Ok(dev) = std::fs::read_to_string(checkout.join("dev")) else {
        return false;
    };
    let Ok(root) = checkout.canonicalize() else {
        return false;
    };
    has_clean(&dev)
        || dev
            .lines()
            .filter_map(|l| l.trim().strip_prefix("exec "))
            .flat_map(|l| l.split([' ', '\t', '"', '\'', ')']))
            // `$(dirname "$0")/x` and `$ROOT/x` are `x` of the checkout.
            .map(|w| match w.strip_prefix('$') {
                Some(var) => var.split_once('/').map_or("", |(_, rest)| rest),
                None => w.trim_start_matches('/'),
            })
            .filter(|w| !w.is_empty())
            .filter_map(|w| root.join(w).canonicalize().ok())
            .filter(|p| p.starts_with(&root))
            .any(|p| std::fs::read_to_string(p).is_ok_and(|s| has_clean(&s)))
}

/// The warnings of `repo check`: each `.agent-fleet/*.sh` of `checkout` that is long while its
/// `./dev` has `clean`, and that carries no `ACCEPTED`.
pub fn long_scripts(checkout: &Path) -> String {
    if !dev_cleans(checkout) {
        return String::new();
    }
    let mut long: Vec<(String, usize)> = std::fs::read_dir(checkout.join(".agent-fleet"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let text = std::fs::read_to_string(e.path()).ok()?;
            let lines = text.lines().count();
            // One its owner accepted is theirs to judge, however long.
            let is_accepted = text.lines().any(|l| l.starts_with(ACCEPTED));
            (name.ends_with(".sh") && lines > LONG_SCRIPT_LINES && !is_accepted)
                .then_some((name, lines))
        })
        .collect();
    long.sort();
    long.iter()
        .map(|(name, lines)| {
            format!(
                "  warning: .agent-fleet/{name} is {lines} lines, and this repository has a `./dev`: \
                 where the script repeats it, call `./dev` instead, and add there what it lacks\n"
            )
        })
        .collect()
}

/// The line by which a new script says where its owner accepted it (#2027).
const ACCEPTED: &str = "# agent-fleet:accepted ";

/// The warnings of `repo check`: each `.agent-fleet/*.sh` of `checkout` that the default branch
/// lacks and that carries neither `ACCEPTED` nor the sample's line. None while `origin/HEAD` is
/// not known.
pub fn new_scripts(checkout: &Path) -> String {
    let git = |args: &[&str]| {
        crate::git::command(checkout, args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !git(&["rev-parse", "--verify", "-q", "origin/HEAD"]) {
        return String::new();
    }
    let mut new: Vec<String> = std::fs::read_dir(checkout.join(".agent-fleet"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.ends_with(".sh"))
        .filter(|name| {
            !git(&[
                "cat-file",
                "-e",
                &format!("origin/HEAD:.agent-fleet/{name}"),
            ])
        })
        .filter(|name| {
            std::fs::read_to_string(checkout.join(".agent-fleet").join(name)).is_ok_and(|text| {
                !text.contains("agent-fleet:sample")
                    && !text.lines().any(|l| l.starts_with(ACCEPTED))
            })
        })
        .collect();
    new.sort();
    new.iter()
        .map(|name| {
            format!(
                "  warning: .agent-fleet/{name} is a new file nobody accepted: the owner says \
                 yes to exactly this file, then it carries `{ACCEPTED}<where>`\n"
            )
        })
        .collect()
}

/// The repositories `repo check` looks at: the connected ones, and `here`, the slug and top of
/// the checkout one stands in, when the file does not name it. With `one`, that one alone.
pub fn to_check(
    mut connected: BTreeMap<String, PathBuf>,
    here: Option<(String, PathBuf)>,
    one: Option<&str>,
) -> BTreeMap<String, PathBuf> {
    if let Some((slug, top)) = here {
        connected.entry(slug).or_insert(top);
    }
    connected.retain(|r, _| one.is_none_or(|o| o == r));
    connected
}

/// The name of the agent that writes a repository's scripts.
pub fn sample_name(repo: &str) -> String {
    let words = repo.replace('/', " ");
    format!("scripts-{}", crate::brief::title_slug(&words, 24))
}

/// How long one fetch may take.
const FETCH_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a checkout whose fetch failed is left alone: where the remote needs a person (a key's
/// passphrase or touch, a keychain window), every try may ask them again.
const FETCH_AGAIN: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// When each checkout's fetch last failed.
pub type FailedFetches = BTreeMap<PathBuf, Instant>;

/// The connected repositories whose default branch has both cleanup scripts, so the board offers
/// to write none (#1902). One that lacks them is fetched first, so a merge is seen.
pub fn with_cleanup(
    checkouts: &BTreeMap<String, PathBuf>,
    failed: &mut FailedFetches,
    now: Instant,
) -> Vec<String> {
    let has = |at: &Path| {
        [Script::Clean, Script::Left]
            .iter()
            .all(|s| crate::git::on_default_branch(at, s.path()))
    };
    let mut fetched = |at: &Path| {
        if failed
            .get(at)
            .is_some_and(|&then| now.duration_since(then) < FETCH_AGAIN)
        {
            return has(at);
        }
        let mut fetch = crate::git::untrusted(at, &["fetch", "--quiet", "origin"]);
        fetch.env("GIT_TERMINAL_PROMPT", "0");
        // A fetch that fails leaves what was fetched before to say it.
        match crate::kill::limited_sync(fetch, FETCH_LIMIT) {
            Ok(out) if out.status.success() => failed.remove(at),
            _ => failed.insert(at.to_path_buf(), now),
        };
        has(at)
    };
    checkouts
        .iter()
        .filter(|(_, at)| has(at) || fetched(at))
        .map(|(repo, _)| repo.clone())
        .collect()
}

/// The agent already at `repo`'s scripts, up or being started: there is one at a time. By the
/// repository of its spawn, so two names cut to the same words are not taken for one. The
/// command and the board both ask here.
pub fn sample_open(state: &State, repo: &str, now: DateTime<Utc>) -> Option<String> {
    let suffix = format!("/{}", sample_name(repo));
    state
        .spawns
        .values()
        .filter(|s| s.request.repo == repo && s.request.agent.ends_with(&suffix))
        .find(|s| state.agents.contains_key(&s.request.agent) || state.spawn_pending(s, now))
        .map(|s| s.request.agent.clone())
}

/// What a person reads before the yes to such an agent, in the command and on the leftovers card.
/// The board's question has the same words (`setupSays`, `web/src/cleanup.ts`).
pub fn setup_says(repo: &str) -> String {
    format!(
        "An agent can now set up {repo} for the fleet: it finds how you prepare, test and clean \
         the project, and has the fleet use your own commands. It uses your AI plan.\n\
         You get one pull request to look at. Nothing in the project changes before it is merged."
    )
}

/// Whether the board's task `text` asks for `repo`'s scripts: its first words, as
/// `web/src/cleanup.ts` writes them, or wrote them before #2895: such a task may still be open.
pub fn asks_for_scripts(text: &str, repo: &str) -> bool {
    [
        ("Set up ", " for the fleet on "),
        ("Set up cleanup for ", " on "),
    ]
    .iter()
    .any(|(before, after)| {
        text.strip_prefix(before)
            .and_then(|rest| rest.strip_prefix(repo))
            .is_some_and(|rest| rest.starts_with(after))
    })
}

/// Puts the samples of the scripts that are not there into `checkout`, and names them. It
/// overwrites, commits and pushes nothing.
pub fn write(checkout: &Path) -> Result<Vec<&'static str>> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut written = Vec::new();
    for s in Script::ALL {
        let path = checkout.join(s.path());
        if path.symlink_metadata().is_ok() {
            continue;
        }
        let dir = path.parent().context("a script path has a folder")?;
        std::fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&path)
            .and_then(|mut f| f.write_all(s.sample().as_bytes()))
            .with_context(|| format!("write {}", path.display()))?;
        written.push(s.path());
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, Known, SpawnRequested};
    use serde_json::json;

    fn git(dir: &Path, args: &[&str]) {
        let all = [&["-c", "user.name=t", "-c", "user.email=t@t"][..], args].concat();
        let out = crate::git::command(dir, &all).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    /// Everything committed and `origin/HEAD` on it.
    fn commit(dir: &Path) {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-qm", "c", "--allow-empty"]);
        git(dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let head = ["refs/remotes/origin/HEAD", "refs/remotes/origin/main"];
        git(dir, &["symbolic-ref", head[0], head[1]]);
    }

    fn repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q", "-b", "main"]);
        git(d.path(), &["config", "maintenance.auto", "false"]);
        commit(d.path());
        d
    }

    #[tokio::test]
    async fn every_state_of_the_check_comes_from_the_checkout() {
        let d = repo();
        let at = |s| check(d.path(), None, s);
        for s in Script::ALL {
            assert_eq!(at(s).await, Found::Unknown, "{s:?}");
        }
        assert_eq!(write(d.path()).unwrap().len(), 4);
        for s in Script::ALL {
            assert_eq!(at(s).await, Found::Sample, "written, not committed: {s:?}");
        }
        commit(d.path());
        for s in Script::ALL {
            assert_eq!(at(s).await, Found::Sample, "committed unedited: {s:?}");
        }
        let script = d.path().join(Script::Retire.path());
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        commit(d.path());
        assert_eq!(
            at(Script::Retire).await,
            Found::Uses(Script::Retire.path().into())
        );
        std::fs::write(&script, "#!/usr/bin/env agent-fleet-no-such\n").unwrap();
        let Found::Unusable(why) = at(Script::Retire).await else {
            panic!("an edit is not usable")
        };
        assert!(why.contains("differs"), "{why}");
        commit(d.path());
        let Found::Unusable(why) = at(Script::Retire).await else {
            panic!("a missing program is not usable")
        };
        assert!(why.contains("agent-fleet-no-such"), "{why}");
        let toml = "brief = \"b.md\"\nretire = \"x.sh\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n";
        let cfg = FleetConfig::parse(toml).unwrap();
        let got = check(d.path(), Some(&cfg), Script::Retire).await;
        assert!(matches!(got, Found::Unusable(_)), "no such file: {got:?}");
        crate::write_script(&d.path().join("x.sh"), "#!/bin/sh\n");
        let got = check(d.path(), Some(&cfg), Script::Retire).await;
        assert_eq!(got, Found::Uses("x.sh".into()));
    }

    #[test]
    fn a_merge_of_the_cleanup_scripts_is_seen_by_the_next_look() {
        let origin = repo();
        let clone = tempfile::tempdir().unwrap();
        let from = origin.path().to_str().unwrap();
        git(clone.path(), &["clone", "-q", from, "."]);
        let checkouts = BTreeMap::from([("o/shop".to_string(), clone.path().to_path_buf())]);
        let mut failed = FailedFetches::new();
        let mut look = || with_cleanup(&checkouts, &mut failed, Instant::now());
        assert!(look().is_empty());
        write(origin.path()).unwrap();
        commit(origin.path());
        assert!(look().is_empty(), "the samples are no scripts");
        for s in [Script::Clean, Script::Left] {
            std::fs::write(origin.path().join(s.path()), "#!/bin/sh\n").unwrap();
        }
        commit(origin.path());
        // The clone's own files are still those of the day it was made.
        assert_eq!(look(), ["o/shop"]);
        assert!(!clone.path().join(Script::Clean.path()).exists());
    }

    #[test]
    fn a_failed_fetch_is_not_tried_again_for_an_hour() {
        let origin = repo();
        let clone = tempfile::tempdir().unwrap();
        let from = origin.path().to_str().unwrap();
        git(clone.path(), &["clone", "-q", from, "."]);
        let checkouts = BTreeMap::from([("o/shop".to_string(), clone.path().to_path_buf())]);
        std::fs::create_dir_all(origin.path().join(".agent-fleet")).unwrap();
        for s in [Script::Clean, Script::Left] {
            std::fs::write(origin.path().join(s.path()), "#!/bin/sh\n").unwrap();
        }
        commit(origin.path());
        let url = |to: &str| git(clone.path(), &["remote", "set-url", "origin", to]);
        url("/no/such/remote");
        let (mut failed, t0) = (FailedFetches::new(), Instant::now());
        assert!(with_cleanup(&checkouts, &mut failed, t0).is_empty());
        // The remote answers again, and the next look does not ask it.
        url(from);
        let soon = t0 + FETCH_AGAIN / 12;
        assert!(with_cleanup(&checkouts, &mut failed, soon).is_empty());
        // What something else fetches is seen all the same.
        git(clone.path(), &["fetch", "-q", "origin"]);
        assert_eq!(with_cleanup(&checkouts, &mut failed, soon), ["o/shop"]);
    }

    #[test]
    fn a_failed_fetch_is_tried_again_after_the_hour() {
        let origin = repo();
        let clone = tempfile::tempdir().unwrap();
        let from = origin.path().to_str().unwrap();
        git(clone.path(), &["clone", "-q", from, "."]);
        let checkouts = BTreeMap::from([("o/shop".to_string(), clone.path().to_path_buf())]);
        std::fs::create_dir_all(origin.path().join(".agent-fleet")).unwrap();
        for s in [Script::Clean, Script::Left] {
            std::fs::write(origin.path().join(s.path()), "#!/bin/sh\n").unwrap();
        }
        commit(origin.path());
        let t0 = Instant::now();
        let mut failed = FailedFetches::from([(clone.path().to_path_buf(), t0)]);
        let later = with_cleanup(&checkouts, &mut failed, t0 + FETCH_AGAIN);
        assert_eq!(later, ["o/shop"]);
        assert!(failed.is_empty());
    }

    #[tokio::test]
    async fn a_fleet_toml_that_cannot_be_read_is_said() {
        let d = repo();
        let machine = tempfile::tempdir().unwrap();
        std::fs::write(machine.path().join("fleet.toml"), "no toml [").unwrap();
        let found = check_all(d.path(), Some(machine.path())).await;
        let said = report("o/r", &found);
        assert!(said.contains("fleet.toml cannot be read"), "{said}");
        assert_eq!(said.lines().count(), 5, "one line for each job: {said}");
        assert!(!said.contains(" | "), "the drawing of the place: {said}");
        assert_eq!(word(&found), "scripts: broken");
    }

    #[test]
    fn a_repository_has_one_scripts_agent_name_a_spawn_takes() {
        for repo in [
            "o/demo",
            "o/A.Very_long repository-name that goes on and on",
        ] {
            let name = sample_name(repo);
            assert_eq!(crate::state::name_problem(&name), None, "{name}");
        }
        assert_ne!(sample_name("o1/app"), sample_name("o2/app"));
    }

    #[test]
    fn a_pending_spawn_of_that_repository_is_the_open_one() {
        let name = sample_name("o/demo");
        let agent = format!("agent:h/s/{name}");
        let request: SpawnRequested = serde_json::from_value(json!({
            "host": "h", "repo": "o/demo", "issue": null,
            "agent": agent, "name": name, "session": "s", "branch": name, "profile": "p",
            "brief": "b", "why": "",
        }))
        .unwrap();
        let actor = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/root".into(),
        };
        let e = Envelope::new(actor, "demo", Known::SpawnRequested(Box::new(request))).into_event();
        let state = State::fold(std::slice::from_ref(&e));
        let now = Utc::now();
        assert_eq!(sample_open(&state, "o/demo", now), Some(agent));
        assert_eq!(sample_open(&state, "o/other", now), None);
    }

    #[test]
    fn the_board_asks_in_the_same_words() {
        let web =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/web/src/cleanup.ts"));
        let web = web.unwrap().replace("${repo}", "o/demo");
        let says = setup_says("o/demo");
        assert_eq!(says.lines().count(), 2);
        for line in says.lines() {
            assert!(web.contains(line), "the board says it otherwise: {line}");
        }
    }

    #[test]
    fn a_board_task_names_its_repository_and_no_other() {
        for text in [
            "Set up o/shop for the fleet on studio: start one agent",
            // As the board wrote it before #2895.
            "Set up cleanup for o/shop on studio: start one agent",
        ] {
            assert!(asks_for_scripts(text, "o/shop"), "{text}");
            assert!(!asks_for_scripts(text, "o/sho"), "{text}");
            assert!(!asks_for_scripts(text, "o/shop-old"), "{text}");
        }
        for text in [
            "Set up o/shop-old for the fleet on h",
            "Set up cleanup for o/shop-old on h",
        ] {
            assert!(!asks_for_scripts(text, "o/shop"), "{text}");
        }
        let web =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/web/src/cleanup.ts"));
        assert!(
            web.unwrap()
                .contains("`Set up ${repo} for the fleet on ${host}:")
        );
    }

    #[test]
    fn the_checkout_one_stands_in_is_checked_and_the_file_wins_over_it() {
        let file = BTreeMap::from([("o/a".to_string(), PathBuf::from("/a"))]);
        let here = |slug: &str| Some((slug.to_string(), PathBuf::from("/here")));
        let all = to_check(file.clone(), here("o/b"), None);
        assert_eq!(all.keys().collect::<Vec<_>>(), ["o/a", "o/b"]);
        assert_eq!(to_check(file.clone(), here("o/b"), Some("o/b")).len(), 1);
        let a = to_check(file.clone(), here("o/a"), Some("o/a"));
        assert_eq!(a["o/a"], PathBuf::from("/a"));
        assert!(to_check(file, here("o/b"), Some("o/c")).is_empty());
    }

    #[test]
    fn a_long_script_beside_a_dev_that_cleans_is_warned_of() {
        let d = tempfile::tempdir().unwrap();
        let at = |rel: &str| d.path().join(rel);
        std::fs::create_dir(at(".agent-fleet")).unwrap();
        std::fs::write(at(".agent-fleet/lib.sh"), "x\n".repeat(31)).unwrap();
        std::fs::write(at(".agent-fleet/retire.sh"), "x\n".repeat(30)).unwrap();
        std::fs::write(at(".agent-fleet/brief.md"), "x\n".repeat(99)).unwrap();
        assert_eq!(long_scripts(d.path()), "", "no dev");
        std::fs::write(at("dev"), "# clean) is not here\ncargo clean\n").unwrap();
        assert_eq!(long_scripts(d.path()), "", "a dev with no clean");
        std::fs::write(at("dev"), "case $1 in\n  clean) rm -r out ;;\nesac\n").unwrap();
        let said = long_scripts(d.path());
        assert_eq!(said.lines().count(), 1, "{said}");
        assert!(said.contains(".agent-fleet/lib.sh is 31 lines"), "{said}");
    }

    #[test]
    fn a_clean_is_told_from_a_spaced_arm_and_from_the_script_dev_execs() {
        let d = tempfile::tempdir().unwrap();
        let at = |rel: &str| d.path().join(rel);
        std::fs::create_dir(at(".agent-fleet")).unwrap();
        std::fs::write(at(".agent-fleet/retire.sh"), "x\n".repeat(31)).unwrap();
        for dev in [
            "case $1 in ls | clean)\n;;\nesac\n",
            "case $1 in clean | ls)\n;;\nesac\n",
        ] {
            std::fs::write(at("dev"), dev).unwrap();
            assert_ne!(long_scripts(d.path()), "", "{dev}");
        }
        std::fs::create_dir(at("scripts")).unwrap();
        std::fs::write(at("scripts/dev.sh"), "case $1 in\n  clean) ;;\nesac\n").unwrap();
        for dev in [
            "exec sh \"$(dirname \"$0\")/scripts/dev.sh\" \"$@\"\n",
            "exec \"${ROOT}/scripts/dev.sh\" \"$@\"\n",
            "exec ./scripts/dev.sh\n",
        ] {
            std::fs::write(at("dev"), dev).unwrap();
            assert_ne!(long_scripts(d.path()), "", "{dev}");
        }
        // A script outside the checkout is not read.
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(outside.path(), "clean)\n").unwrap();
        std::os::unix::fs::symlink(outside.path(), at("scripts/out.sh")).unwrap();
        std::fs::write(at("dev"), "exec sh scripts/out.sh\n").unwrap();
        assert_eq!(long_scripts(d.path()), "");
    }

    #[test]
    fn a_new_script_nobody_accepted_is_warned_of() {
        let d = repo();
        let at = |rel: &str| d.path().join(".agent-fleet").join(rel);
        std::fs::create_dir(d.path().join(".agent-fleet")).unwrap();
        std::fs::write(at("old.sh"), "x\n").unwrap();
        commit(d.path());
        std::fs::write(at("new.sh"), "x\n").unwrap();
        std::fs::write(at("yes.sh"), "# agent-fleet:accepted ask 1\n").unwrap();
        std::fs::write(at("sample.sh"), Script::Left.sample()).unwrap();
        let said = new_scripts(d.path());
        assert_eq!(said.lines().count(), 1, "{said}");
        assert!(said.contains(".agent-fleet/new.sh"), "{said}");
    }

    #[test]
    fn write_keeps_a_file_that_is_there() {
        let d = tempfile::tempdir().unwrap();
        let mine = d.path().join(Script::Clean.path());
        std::fs::create_dir_all(mine.parent().unwrap()).unwrap();
        std::fs::write(&mine, "mine\n").unwrap();
        let written = write(d.path()).unwrap();
        assert_eq!(written.len(), 3, "{written:?}");
        assert_eq!(std::fs::read_to_string(mine).unwrap(), "mine\n");
    }

    #[test]
    fn every_sample_parses_and_unedited_deletes_nothing() {
        let d = repo();
        write(d.path()).unwrap();
        let wt = d.path().join("wt");
        git(
            d.path(),
            &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "f"],
        );
        std::fs::write(wt.join("work"), "unsaved\n").unwrap();
        for s in Script::ALL {
            let script = d.path().join(s.path());
            for args in [&["-n"][..], &[]] {
                let st = std::process::Command::new("sh")
                    .args(args)
                    .arg(&script)
                    .arg(&wt)
                    .current_dir(d.path())
                    .status()
                    .unwrap();
                assert!(st.success(), "{s:?} {args:?}");
            }
            assert_eq!(
                std::fs::read_to_string(wt.join("work")).unwrap(),
                "unsaved\n"
            );
        }
    }
}
