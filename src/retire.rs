//! Retiring a worktree: the guarded path `agent-fleet retire`, a closed pane and a failed spawn
//! take (the TUI `x`, `dev clean` and the pre-spawn sweep do not yet: #120).
//!
//! Real uncommitted changes STOP a retire and are shown — each path and where its content
//! already lives — until someone decides `delete`, `keep` or `stash`; stash writes a patch first.
//! Two locks are held across the whole retire, always in this order: (A) this worktree's, so two
//! fleet retires of one tree never overlap, then (B) the repository's
//! `<git-common-dir>/agent-fleet-retire.lock`, the one a repo's own retire script may take too.
//! B's open file is handed to the `retire` hook (`AGENT_FLEET_RETIRE_LOCK_FD`), so a script that
//! takes B can prove it already holds it and re-enter instead of waiting on its own parent.
//!
//! The host's side, which runs a `retire.requested` and answers `trees.requested`, is in
//! `retire/serve.rs`.

use crate::cleared::Cleared;
use crate::freed::{MEASURED, UNSHARED};
use crate::mux::Mux;
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::event::RetireOutcome;
use crate::lock::Held;
use crate::sweep::{Keep, Phrase};

pub(crate) mod bare;
pub(crate) mod containers;
use bare::{BarePane, Proof, close_bare, open_window};
mod kept;
pub(crate) mod mux_left;
mod open_pr;
pub(crate) mod reviewed;
mod serve;
#[cfg(test)]
pub(crate) use serve::{stale, unproven_here};

pub(crate) use kept::DIR as KEPT_DIR;

pub(crate) use serve::retire_in;
#[cfg(test)]
pub(crate) use serve::run_retire;
pub use serve::{Served, serve, serve_sweeps, wait_result, wait_sweeps};

/// The repository-wide lock file, in the git common dir. A repo's own retire may take it too.
pub const REPO_LOCK: &str = "agent-fleet-retire.lock";
/// The variable naming the fd of B the hook inherits.
pub const LOCK_FD_ENV: &str = "AGENT_FLEET_RETIRE_LOCK_FD";
/// How long a retire waits for another to finish with the same tree or repository.
pub const WAIT: Duration = Duration::from_secs(90);
/// How long the host's own close-retire waits: past the 5 min a hook may run, so a retire
/// `agent-fleet retire` is running when it closes the pane is waited out, not reported.
pub const HOST_WAIT: Duration = Duration::from_secs(6 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decide {
    Delete,
    Keep,
    Stash,
    /// Nobody decided (#2567): as `Stash`, but a secret or a note the patch may not hold keeps
    /// the tree for a lead. No word of `--decide`.
    Save,
    /// The sweep's, over an ended agent's tree: as `Save`, but what git ignores keeps nothing and
    /// is only named. No word of `--decide` either.
    Sweep,
}

impl std::str::FromStr for Decide {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, String> {
        match s {
            "delete" => Ok(Decide::Delete),
            "keep" => Ok(Decide::Keep),
            "stash" => Ok(Decide::Stash),
            _ => Err(format!("unknown decision {s:?}: delete, keep or stash")),
        }
    }
}

impl std::fmt::Display for Decide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Decide::Delete => "delete",
            Decide::Keep => "keep",
            Decide::Stash => "stash",
            Decide::Save => "save",
            Decide::Sweep => "sweep",
        })
    }
}

/// One uncommitted change and where its content already lives: `in main` (the base ref holds
/// the same bytes at that path, or both lack it), `in its PR` (the same against
/// `origin/<branch>`), else `work`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub status: String,
    pub path: String,
    pub kind: String,
}

/// What a guarded retire did.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Retired,
    /// Retired after the uncommitted changes were saved as this patch.
    Stashed(Saved),
    /// `keep`: nothing removed.
    Kept,
    /// The tree was already gone when the locks were held (another retire removed it).
    Gone,
    /// Stopped before the hook ran; it says why and what to decide.
    Refused(Keep),
}

/// The worktree is the retiring agent's: its config runs nothing while a retire reads.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = crate::git::untrusted(dir, args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `git` with `input` on its stdin. It fetches nothing a partial clone lacks.
fn git_fed(dir: &Path, args: &[&str], input: &str) -> Option<String> {
    use std::io::Write;
    let mut child = crate::git::untrusted(dir, args)
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    // On a thread: git may answer before it has read everything, and block on a full pipe.
    let out = std::thread::scope(|s| {
        let fed = s.spawn(move || stdin.write_all(input.as_bytes()));
        let out = child.wait_with_output();
        fed.join().ok()?.ok()?;
        out.ok()
    })?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_bytes(dir: &Path, args: &[&str], index: Option<&Path>) -> Option<Vec<u8>> {
    let mut c = crate::git::untrusted(dir, args);
    if let Some(i) = index {
        c.env("GIT_INDEX_FILE", i);
    }
    let out = c.output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// git's answer about the files of `wt`, those git was told not to look at among them (#2960).
fn git_seeing(wt: &Path, args: &[&str]) -> Option<Vec<u8>> {
    match crate::hidden::copy(wt).ok()? {
        Some(copy) => copy.git(wt, args).ok(),
        None => git_bytes(wt, args, None),
    }
}

/// `git status` pinned so config cannot hide work: untracked files shown, submodules not ignored,
/// and no mark on a file (`hidden`).
fn status(wt: &Path) -> Option<String> {
    let shown = ["-c", "status.showUntrackedFiles=normal"];
    let args = ["status", "--porcelain", "--ignore-submodules=none"];
    let out = git_seeing(wt, &[&shown[..], &args].concat())?;
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn is_gitlink(wt: &Path, p: &str) -> bool {
    git(wt, &["ls-files", "-s", "--", p]).is_some_and(|o| o.starts_with("160000"))
}

/// A moved submodule pointer alone is not work: ` M <gitlink>` whose submodule is clean and has
/// every commit on a remote. Anything else — another path, a dirty or unpushed submodule — is.
fn clean_pointer(wt: &Path, line: &str, reviewer: bool) -> bool {
    let Some(sub) = line.strip_prefix(" M ") else {
        return false;
    };
    is_gitlink(wt, sub) && pushed_clean(&wt.join(sub), reviewer)
}

/// A submodule checkout with nothing that lives only there: clean, every commit on a remote.
/// For a `reviewer` a HEAD its remote advertises counts as on it too: a PR head fetched from
/// `pull/<n>/head` sits under no `refs/remotes`. The remote is asked only when that decides it.
fn pushed_clean(inner: &Path, reviewer: bool) -> bool {
    // `--reflog`: a commit only a reflog holds is lost with the checkout too (#519, #520).
    const AHEAD: [&str; 6] = [
        "rev-list",
        "--count",
        "--all",
        "--reflog",
        "--not",
        "--remotes",
    ];
    let none = |a: &[&str]| git(inner, a).is_some_and(|n| n.trim() == "0");
    status(inner).is_some_and(|s| s.trim().is_empty())
        && (none(&AHEAD)
            || reviewer && head_advertised(inner) && none(&[&AHEAD[..], &["HEAD"]].concat()))
}

/// Whether one of `inner`'s remotes advertises its HEAD commit under some ref (`git ls-remote`).
/// No prompt waits: no terminal credential ask, and ssh in batch mode with a connect timeout
/// unless the operator set an ssh command. A remote that cannot be asked is logged, and is no.
fn head_advertised(inner: &Path) -> bool {
    git(inner, &["rev-parse", "HEAD"]).and_then(|h| own_remotes_list(inner, h.trim())) == Some(true)
}

/// Whether a remote of `inner` lists `head`; `None`: none did, and one did not answer.
fn own_remotes_list(inner: &Path, head: &str) -> Option<bool> {
    let mut all = Some(false);
    for remote in git(inner, &["remote"])?.lines() {
        match advertises(inner, remote, head) {
            Some(true) => return Some(true),
            Some(false) => {}
            None => all = None,
        }
    }
    all
}

/// How long one `git ls-remote` may run before it is killed: a remote that stalls proves nothing
/// and must hold nobody (#2830). A test's remotes are folders.
const LS_REMOTE_LIMIT: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 5 } else { 20 });

/// Whether `remote` lists `head` under any ref. `None`: it did not answer.
fn advertises(inner: &Path, remote: &str, head: &str) -> Option<bool> {
    Some(
        listed(inner, remote, &[], LS_REMOTE_LIMIT)?
            .iter()
            .any(|(sha, _)| sha == head),
    )
}

/// No question of git or ssh waits for somebody to answer it.
fn never_prompt(inner: &Path, c: &mut std::process::Command) {
    c.env("GIT_TERMINAL_PROMPT", "0");
    let own_ssh = std::env::var_os("GIT_SSH_COMMAND").is_some()
        || git(inner, &["config", "core.sshCommand"]).is_some();
    if !own_ssh {
        c.env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=15",
        );
    }
}

/// What `remote` lists under `refs`, or under any ref when `refs` is empty, as commit and name.
/// `None`: it did not answer.
fn listed(
    inner: &Path,
    remote: &str,
    refs: &[&str],
    limit: std::time::Duration,
) -> Option<Vec<(String, String)>> {
    let mut c = crate::git::untrusted(inner, &["ls-remote", "--", remote]);
    c.args(refs);
    never_prompt(inner, &mut c);
    match crate::kill::limited_sync(c, limit) {
        Ok(o) if o.status.success() => Some(
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter_map(|l| l.split_once('\t'))
                .map(|(sha, name)| (sha.to_string(), name.to_string()))
                .collect(),
        ),
        Ok(o) => {
            eprintln!(
                "agent-fleet: retire: {} could not ask its remote {remote}: {}",
                inner.display(),
                crate::cmdline::without_userinfo(String::from_utf8_lossy(&o.stderr).trim())
            );
            None
        }
        Err(e) => {
            let e = crate::cmdline::without_userinfo(&format!("{e:#}"));
            eprintln!("agent-fleet: retire: git ls-remote {remote}: {e}");
            None
        }
    }
}

/// Whose detached tree [`detached_tree`] proves, which says what its HEAD reflog may hold.
#[derive(Clone, Copy)]
enum Holder<'a> {
    /// It changes nothing: every commit of the reflog is on a remote or under HEAD (#2830).
    Reviewer,
    /// It worked on branches of its own, which may be squash-merged and deleted since: the
    /// reflog is read as `repos_pushed` reads it ([`own_only`]), with the merged PRs' heads
    /// and what a noted bundle holds (#2838).
    Implementer(MergedHeads<'a>),
}

/// #2830, #2838: what a detached tree of an agent's own proves to hold nothing of its own. `Err`
/// names the part that is missing; no answer from git or from the remote is a missing part.
/// `elsewhere` asks the repository of a reviewed PR ([`reviewed::saved`]), after the tree's own
/// remote.
fn detached_tree(
    tree: &Path,
    elsewhere: &dyn Fn(&str) -> Option<bool>,
    merged: &MergedHead<'_>,
    holder: Holder<'_>,
) -> Result<(), String> {
    if git(tree, &["rev-parse", "--abbrev-ref", "HEAD"]).is_none_or(|s| s.trim() != "HEAD") {
        return Err("its HEAD is not proved detached".into());
    }
    let reviewer = matches!(holder, Holder::Reviewer);
    match changes(tree, "origin/main", "", reviewer) {
        Ok(found) => {
            if let Some(c) = found.first() {
                return Err(format!("it has uncommitted or untracked work: {}", c.path));
            }
        }
        Err(e) => return Err(format!("its changes cannot be read: {e:#}")),
    }
    let head = git(tree, &["rev-parse", "HEAD"]).ok_or("git could not read its HEAD")?;
    let head = head.trim();
    let ahead = git(tree, &["rev-list", "--count", head, "--not", "--remotes"]);
    if ahead.is_none_or(|n| n.trim() != "0") {
        let own = own_remotes_list(tree, head);
        let other = if own == Some(true) {
            own
        } else {
            elsewhere(head)
        };
        if other != Some(true) && !merged(tree, head) {
            let sha = crate::pr_lifecycle::short_sha(head);
            return Err(if own.is_none() || other.is_none() {
                format!(
                    "its commit {sha} is on no tracked ref, and a remote asked for it did not answer"
                )
            } else {
                format!(
                    "its commit {sha} is on no remote and heads no pull request the remote or GitHub names"
                )
            });
        }
    }
    if let Holder::Implementer(heads) = holder {
        return implementers_reflog(tree, heads);
    }
    let unread = "its HEAD reflog cannot be read";
    let (_, log) = head_log(tree).ok_or(unread)?;
    log.map_err(|_| unread)?;
    let entries = git(tree, &["reflog", "show", "--format=%H", "HEAD"]).ok_or(unread)?;
    let kept = git(
        tree,
        &["for-each-ref", "--format=%(objectname)", "refs/worktree"],
    )
    .ok_or("its own refs cannot be read")?;
    // What HEAD reaches was proved with HEAD.
    // No empty line: it would end what `--stdin` reads.
    let mut input: String = (entries.lines().chain(kept.lines()))
        .filter(|l| !l.is_empty())
        .map(|sha| format!("{sha}\n"))
        .collect();
    input += &format!("^{head}\n");
    let lost = git_fed(tree, &["rev-list", "--stdin", "--not", "--remotes"], &input)
        .ok_or("git could not look through its HEAD reflog")?;
    match lost.lines().next() {
        None => Ok(()),
        Some(one) => Err(format!(
            "only its HEAD reflog or refs/worktree holds commit {}",
            crate::pr_lifecycle::short_sha(one)
        )),
    }
}

/// The reflog part of [`detached_tree`] for an implementer. A commit no bundle holds is named.
fn implementers_reflog(tree: &Path, heads: MergedHeads<'_>) -> Result<(), String> {
    let Some(own) = own_only(tree, heads).map_err(|why| why.to_string())? else {
        return Ok(());
    };
    let one = git_fed(
        tree,
        &[
            "rev-list",
            "--missing=allow-any",
            "--stdin",
            "--format=%h %s",
            "-1",
        ],
        &own.input,
    )
    .ok_or("git could not name what only its HEAD reflog holds")?;
    let one = one.lines().find(|l| !l.starts_with("commit "));
    let silent = match own.asked {
        Ok(()) => String::new(),
        Err(e) => format!("; GitHub did not say whether a merged PR has it: {e}"),
    };
    Err(format!(
        "only its HEAD reflog or refs/worktree holds commit {}{silent}; if it is needed, put it \
         on a branch and push that",
        one.unwrap_or("?")
    ))
}

/// `wt`'s initialized submodules, None when it has none, else whether each is `pushed_clean`:
/// `git worktree remove` refuses a tree with any unless forced, and forcing deletes their
/// commits with the tree.
// ponytail: top-level submodules only; nested ones are read through their parent's status.
pub(crate) fn submodules_pushed(wt: &Path, reviewer: bool) -> Option<bool> {
    let subs: Vec<PathBuf> = git(wt, &["ls-files", "-s"])
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("160000"))
        .filter_map(|l| l.split_once('\t').map(|(_, p)| wt.join(p)))
        .filter(|p| p.join(".git").exists())
        .collect();
    (!subs.is_empty()).then(|| subs.iter().all(|s| pushed_clean(s, reviewer)))
}

/// Every repository `git worktree remove --force` would delete with `tree` (#519, #520),
/// however it is laid out: the git dirs under the tree's own `modules/` (submodules, nested and
/// deinited ones too), and every `.git` at any depth below the tree's root — an embedded `.git/`
/// directory, or a gitfile and the git dir it names. Each must hold no commit that is not on a
/// remote (stash and reflogs included), and each checked-out one a clean status with untracked
/// files shown. For a `reviewer`, a checkout's HEAD its remote advertises counts as on it, as in
/// `pushed_clean`. `Err` says what keeps it and the way out; anything unreadable keeps it.
pub(crate) fn repos_pushed(tree: &Path, reviewer: bool) -> Result<(), Keep> {
    repos_pushed_by(tree, reviewer, &|t| merged_heads(t, ONE_RETIRE))
}

/// `repos_pushed` for a pass over many trees: one question to GitHub per repository, not one
/// per refused tree.
pub(crate) fn repos_pushed_in_pass(tree: &Path) -> Result<(), Keep> {
    repos_pushed_by(tree, false, &|t| merged_heads(t, ONE_PASS))
}

/// `merged_heads` for one tree of a pass.
pub(crate) fn merged_pr_heads(tree: &Path) -> Result<Vec<String>, String> {
    merged_heads(tree, ONE_PASS)
}

/// The merged PR heads of a tree's repository, or why they are unknown.
type MergedHeads<'a> = &'a dyn Fn(&Path) -> Result<Vec<String>, String>;

// "unreadable" marks what the sweep's ask keys on (#456), and the owner's uid
// names who can remove it — a container's dir is often another uid's.
fn unproven_at(p: &Path, e: std::io::Error) -> Keep {
    if e.kind() == std::io::ErrorKind::NotFound {
        return Keep::unproven(format!("{}: {e}", p.display()));
    }
    let owner = std::fs::metadata(p)
        .map(|m| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                format!(" (owner uid {})", m.uid())
            }
            #[cfg(not(unix))]
            {
                String::new()
            }
        })
        .unwrap_or_else(|_| " (owner unproven)".to_string());
    Keep::unreadable(&format!("{}{owner}: {e}", p.display()))
}

/// What only a tree's own HEAD reflog and `refs/worktree` hold.
struct OwnOnly {
    left: u64,
    /// The `rev-list --stdin` question that finds those commits.
    input: String,
    entries: Vec<String>,
    own_refs: Vec<String>,
    log: String,
    asked: Result<(), String>,
}

fn own_only(tree: &Path, merged: MergedHeads) -> Result<Option<OwnOnly>, Keep> {
    // The tree's own per-worktree data goes with it: its HEAD reflog and `refs/worktree/*`.
    // A commit there that no remote, branch, tag, stash, branch reflog or current HEAD (its
    // caller vets that) holds is lost by every removal (#525). A branch reflog holds what an
    // amend or rebase left behind, which is garbage; a detached HEAD's commits are in none.
    let lines = |a: &[&str]| {
        git(tree, a)
            .map(|o| o.lines().map(str::to_string).collect::<Vec<_>>())
            .ok_or_else(|| Keep::unproven("git could not read the tree's own HEAD reflog or refs"))
    };
    // `git reflog show` exits 0 on a log it cannot read: read it first.
    let (log, read) =
        head_log(tree).ok_or_else(|| Keep::unproven("git could not name its HEAD reflog"))?;
    if let Err(e) = read {
        return Err(unproven_at(&log, e));
    }
    let entries = lines(&["reflog", "show", "--format=%H", "HEAD"])?;
    let own_refs = lines(&[
        "for-each-ref",
        "--format=%(refname) %(objectname) %(*objectname)",
        "refs/worktree",
    ])?;
    let own: Vec<&str> = entries
        .iter()
        .map(String::as_str)
        .chain(own_refs.iter().filter_map(|r| r.split(' ').nth(1)))
        .collect();
    if !own.is_empty() {
        let mut input: String = own.iter().map(|sha| format!("{sha}\n")).collect();
        let safe = lines(&[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/remotes",
            "refs/heads",
            "refs/tags",
            "refs/stash",
        ])?
        .into_iter()
        .chain(lines(&["log", "-g", "--branches", "--format=%H"])?)
        .chain(lines(&["rev-parse", "HEAD"])?)
        .chain(kept::held(tree));
        for sha in safe {
            input += &format!("^{sha}\n");
        }
        let lost = |input: &str| {
            git_fed(
                tree,
                &["rev-list", "--count", "--missing=allow-any", "--stdin"],
                input,
            )
            .and_then(|n| n.trim().parse::<u64>().ok())
            .ok_or_else(|| Keep::unproven("git could not count the tree's own HEAD reflog"))
        };
        let mut left = lost(&input)?;
        // The head of a merged PR and what is under it are on GitHub for good, whatever became
        // of the branch (#1530). Only GitHub's own answer says so, asked only when it decides.
        let mut asked = Ok(());
        if left > 0 {
            match merged(tree).and_then(|heads| here(tree, &heads)) {
                Ok(heads) => {
                    for sha in heads {
                        input += &format!("^{sha}\n");
                    }
                    left = lost(&input)?;
                }
                Err(e) => asked = Err(e),
            }
        }
        if left > 0 {
            return Ok(Some(OwnOnly {
                left,
                input,
                entries,
                own_refs,
                log: read.unwrap_or_default(),
                asked,
            }));
        }
    }
    Ok(None)
}

/// The files under `dir`, none when it is not there.
fn walkdir_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(at) = dirs.pop() {
        for e in std::fs::read_dir(at).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(e.path()),
                Ok(t) if t.is_file() => out.push(e.path()),
                _ => {}
            }
        }
    }
    out
}

/// The reason that keeps the repository at `dir` when all its logs hold beyond its remotes are
/// commits a remote had before it was rewritten: no work of this machine, but maybe nowhere else
/// any more (#2882). `None`: a log of its own holds some, or git cannot say.
pub(crate) fn rewritten_on_remote(dir: &Path) -> Option<Keep> {
    // Both sides of an entry: `git log -g` shows the new one alone, and what a rewrite dropped
    // is the old one.
    let common = git(dir, &["rev-parse", "--git-common-dir"])?;
    let common = dir.join(common.trim());
    let mut own = Vec::new();
    let mut theirs = Vec::new();
    for log in walkdir_files(&common.join("logs")) {
        let to = match log.strip_prefix(common.join("logs/refs/remotes")) {
            Ok(name) => Some(name.display().to_string()),
            Err(_) => None,
        };
        let text = std::fs::read_to_string(&log).ok()?;
        for sha in text.lines().flat_map(|l| l.split(' ').take(2)) {
            match &to {
                Some(name) => theirs.push((sha.to_string(), name.clone())),
                None => own.push(sha.to_string()),
            }
        }
    }
    for log in walkdir_files(&common.join("worktrees")) {
        if log.components().any(|c| c.as_os_str() == "logs") {
            let text = std::fs::read_to_string(&log).ok()?;
            let shas = text.lines().flat_map(|l| l.split(' ').take(2));
            own.extend(shas.map(String::from));
        }
    }
    let beyond = |shas: &[String]| {
        let input: String = here(dir, shas)
            .ok()?
            .iter()
            .map(|s| format!("{s}\n"))
            .collect();
        // Nothing asked is nothing found: with no commit named `rev-list` would fail.
        match input.is_empty() {
            true => Some(String::new()),
            false => git_fed(dir, &["rev-list", "--stdin", "--not", "--remotes"], &input),
        }
    };
    let refs = git(dir, &["rev-list", "--all", "--not", "--remotes"])?;
    if !refs.trim().is_empty() || !beyond(&own)?.trim().is_empty() {
        return None;
    }
    let shas: Vec<String> = theirs.iter().map(|(sha, _)| sha.clone()).collect();
    let lost = beyond(&shas)?;
    let lost: std::collections::HashSet<&str> = lost.lines().collect();
    let all = git(
        dir,
        &[
            "rev-list",
            "--count",
            "--all",
            "--reflog",
            "--not",
            "--remotes",
        ],
    )?;
    let (_, of) = theirs.iter().find(|(sha, _)| lost.contains(sha.as_str()))?;
    // Something else holds the rest.
    (all.trim() == lost.len().to_string()).then(|| {
        let s = if lost.len() == 1 { "" } else { "s" };
        Keep::work(format!(
            "{} commit{s} only the log of {of} holds: the remote had them and was rewritten",
            lost.len()
        ))
        .stable("only the log of a remote branch holds commits")
    })
}

fn repos_pushed_by(tree: &Path, reviewer: bool, merged: MergedHeads) -> Result<(), Keep> {
    let at = [
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "modules",
    ];
    let modules =
        git(tree, &at).ok_or_else(|| Keep::unproven("git could not name its modules dir"))?;
    // Git dir → the checkout it belongs to, when one is found.
    let mut gitdirs: std::collections::BTreeMap<PathBuf, Option<PathBuf>> = Default::default();
    let mut dirs = vec![PathBuf::from(modules.trim())];
    // Every checkout below the root: a directory holding a `.git`, file or directory. Symlinks
    // are not followed; a found `.git/` directory is not entered.
    let mut walk = vec![tree.to_path_buf()];
    while let Some(d) = walk.pop() {
        for e in std::fs::read_dir(&d).map_err(|e| unproven_at(&d, e))? {
            let e = e.map_err(|e| unproven_at(&d, e))?;
            let p = e.path();
            let ft = e.file_type().map_err(|err| unproven_at(&p, err))?;
            // A bare repository (`HEAD` + `objects/` + `refs/`, any name) is a repo too (#525).
            if ft.is_dir()
                && !e.file_name().eq_ignore_ascii_case(".git")
                && p.join("HEAD").is_file()
                && p.join("objects").is_dir()
                && p.join("refs").is_dir()
            {
                // Walked into too: a dir git does not take as a repo may hold real checkouts.
                walk.push(p.clone());
                let g = std::fs::canonicalize(&p).unwrap_or(p);
                gitdirs.insert(g, None);
            } else if e.file_name().eq_ignore_ascii_case(".git") {
                if d == tree {
                    continue; // the tree's own pointer: its caller vets its HEAD
                }
                let g = if ft.is_dir() {
                    // Its deinited submodules live only here (#1516).
                    dirs.push(p.join("modules"));
                    p
                } else {
                    crate::scan::worktree_gitdir(&d.to_string_lossy()).ok_or_else(|| {
                        Keep::unproven(format!("{} is no git pointer", p.display()))
                    })?
                };
                let g = std::fs::canonicalize(&g).unwrap_or(g);
                if status(&d)
                    .ok_or_else(|| Keep::unproven(format!("status of {}", d.display())))?
                    .trim()
                    .is_empty()
                {
                    gitdirs.insert(g, Some(d.clone()));
                } else {
                    return Err(Keep::work(format!(
                        "{} has uncommitted or untracked work: commit and push it",
                        d.display()
                    )));
                }
            } else if ft.is_dir() {
                walk.push(p);
            }
        }
    }
    // The git dirs under each `modules/`, the tree's own and every embedded checkout's.
    while let Some(d) = dirs.pop() {
        let rd = match std::fs::read_dir(&d) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            r => r.map_err(|e| unproven_at(&d, e))?,
        };
        if d.join("HEAD").is_file() && d.join("objects").is_dir() {
            gitdirs.entry(d.clone()).or_insert(None);
            // Its own submodules' git dirs nest under its `modules/`.
            dirs.push(d.join("modules"));
            continue;
        }
        // A submodule name with `/` nests plain directories.
        for e in rd {
            let e = e.map_err(|e| unproven_at(&d, e))?;
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(e.path());
            }
        }
    }
    if let Some(own) = own_only(tree, merged)? {
        return Err(lost_commits(
            tree,
            own.left,
            &own.input,
            &own.entries,
            &own.own_refs,
            &own.log,
            own.asked,
        ));
    }
    let count = |g: &Path, args: &[&str]| {
        git(g, args)
            .and_then(|n| n.trim().parse::<u64>().ok())
            .ok_or_else(|| {
                let what = format!("git could not count the commits of {}", g.display());
                Keep::unproven(what)
            })
    };
    for (g, checkout) in &gitdirs {
        let all = count(
            g,
            &[
                "rev-list",
                "--count",
                "--all",
                "--reflog",
                "--not",
                "--remotes",
            ],
        )?;
        if all == 0
            || reviewer
                && checkout.as_deref().is_some_and(head_advertised)
                && count(
                    g,
                    &[
                        "rev-list",
                        "--count",
                        "--all",
                        "--reflog",
                        "--not",
                        "--remotes",
                        "HEAD",
                    ],
                )? == 0
        {
            continue;
        }
        let on_refs = count(g, &["rev-list", "--count", "--all", "--not", "--remotes"])?;
        // A few of them by sha and subject, so the reader can check what would be lost.
        let shown = git(
            g,
            &[
                "log",
                "-3",
                "--format=%h %s",
                "--all",
                "--reflog",
                "--not",
                "--remotes",
            ],
        )
        .map(|l| l.lines().collect::<Vec<_>>().join("; "))
        .unwrap_or_default();
        let s = |n: u64| if n == 1 { "" } else { "s" };
        if let Some(why) = rewritten_on_remote(g) {
            return Err(why.within(&format!("{}: ", g.display())).then(&format!(
                " ({shown}); put what is needed on a branch and push it; the rest may exist \
                 nowhere else, so what becomes of it is the lead's question"
            )));
        }
        return Err(Keep::work(if on_refs == 0 {
            format!(
                "{all} commit{} of {} {} (made on a detached HEAD, or reset \
                 away): {shown}; check them (`git -C {} show <sha>`), put what you need on a \
                 branch and push it, then drop the rest with `git -C {} reflog expire \
                 --expire-unreachable=now --all`",
                s(all),
                g.display(),
                crate::sweep::Phrase::Reflog,
                g.display(),
                g.display()
            )
        } else {
            format!(
                "{on_refs} commit{} of {} {}: {shown} (all: `git -C {} log --all \
                 --reflog --not --remotes`); push {}",
                s(on_refs),
                g.display(),
                crate::sweep::Phrase::NoRemote,
                g.display(),
                if on_refs == 1 { "it" } else { "them" }
            )
        }));
    }
    Ok(())
}

/// How old an answer of `merged_heads` may be: one retire checks its tree more than once, a
/// sweep checks many trees. A merged PR stays merged, so an old answer only refuses too much.
const ONE_RETIRE: std::time::Duration = std::time::Duration::from_secs(30);
const ONE_PASS: std::time::Duration = std::time::Duration::from_secs(600);

/// The heads of your merged PRs in the repository `tree`'s own `origin` names, as GitHub gives
/// them, asked again once the last answer is older than `age`. A failure is an answer too: a
/// `gh` that hangs is not waited for once per tree.
fn merged_heads(tree: &Path, age: std::time::Duration) -> Result<Vec<String>, String> {
    let slug = git(tree, &["remote", "get-url", "origin"])
        .and_then(|url| crate::fleet_config::slug_from_url(&url))
        .ok_or("its origin names no GitHub repository")?;
    if crate::forge::for_proof(&slug, tree) != crate::forge::Forge::GitHub {
        return Err("fleet.toml says it is not on GitHub".into());
    }
    static ANSWERS: std::sync::Mutex<Answers> = std::sync::Mutex::new(Answers::new());
    let mut answers = ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
    asked_within(&mut answers, &slug, age, &|slug| {
        merged_tips(crate::worktree::prs(slug))
    })
}

fn merged_tips(prs: Result<Vec<crate::worktree::Pr>>) -> Result<Vec<String>, String> {
    let merged = prs.map_err(|e| format!("{e:#}"))?.into_iter();
    Ok(merged
        .filter(|p| p.state == "MERGED")
        .map(|p| p.tip)
        .collect())
}

/// What GitHub last said per repository, in lower case, and when.
type Answers =
    std::collections::BTreeMap<String, (std::time::Instant, Result<Vec<String>, String>)>;

fn asked_within(
    answers: &mut Answers,
    slug: &str,
    age: std::time::Duration,
    ask: &dyn Fn(&str) -> Result<Vec<String>, String>,
) -> Result<Vec<String>, String> {
    let key = slug.to_ascii_lowercase();
    if let Some((at, said)) = answers.get(&key)
        && at.elapsed() < age
    {
        return said.clone();
    }
    let said = ask(slug);
    answers.insert(key, (std::time::Instant::now(), said.clone()));
    said
}

/// Those of `heads` whose commit is in `tree`'s repository.
fn here(tree: &Path, heads: &[String]) -> Result<Vec<String>, String> {
    let hex = |h: &String| {
        matches!(h.len(), 40 | 64)
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    if !heads.iter().all(hex) {
        return Err("a PR head that is no commit id".into());
    }
    let input: String = heads.iter().map(|h| format!("{h}\n")).collect();
    let said = git_fed(tree, &["cat-file", "--batch-check"], &input)
        .ok_or("git could not look the PR heads up")?;
    Ok(said
        .lines()
        .filter_map(|l| {
            let mut words = l.split(' ');
            let sha = words.next()?;
            (words.next() == Some("commit")).then(|| sha.to_string())
        })
        .collect())
}

/// What a tree's own reflog and refs alone hold: the first commits by sha and subject, and only
/// then the command that drops them. `input` is the `rev-list` question that found them.
/// An entry reaches one of them only when it is one itself: what a safe commit reaches is safe.
/// The count is evidence too: without GitHub's answer the merged PRs' commits are in it.
fn lost_commits(
    tree: &Path,
    left: u64,
    input: &str,
    entries: &[String],
    own_refs: &[String],
    log: &str,
    asked: Result<(), String>,
) -> Keep {
    let t = tree.display();
    let listed = |args: &[&str]| {
        let all = [&["rev-list", "--missing=allow-any", "--stdin"], args].concat();
        git_fed(tree, &all, input).unwrap_or_default()
    };
    let shown = listed(&["-3", "--format=%h %s"])
        .lines()
        .filter(|l| !l.starts_with("commit "))
        .collect::<Vec<_>>()
        .join("; ");
    let all = listed(&[]);
    let lost: std::collections::HashSet<&str> = all.lines().collect();
    // The numbers git's own delete counts by: the lines of the log, newest first. Highest number
    // first, for each delete renumbers the later ones.
    let counted: Vec<&str> = log
        .lines()
        .rev()
        .filter_map(|l| l.split(' ').nth(1))
        .collect();
    let numbers: Vec<String> = (0..entries.len())
        .rev()
        .filter(|&i| lost.contains(entries[i].as_str()))
        .map(|i| format!("HEAD@{{{i}}}"))
        .collect();
    // Past this many a notice would be a page of numbers.
    let exact = counted == entries && numbers.len() <= 20;
    let mut drop = Vec::new();
    if !numbers.is_empty() && exact {
        drop.push(format!("`git -C {t} reflog delete {}`", numbers.join(" ")));
    } else if !numbers.is_empty() {
        drop.push(format!(
            "`git -C {t} reflog delete HEAD@{{<n>}}` for each entry of `git -C {t} reflog show \
             HEAD` with a listed commit, highest number first"
        ));
    }
    drop.extend(own_refs.iter().filter_map(|r| {
        let mut words = r.split(' ');
        let name = words.next()?;
        words
            .any(|sha| lost.contains(sha))
            .then(|| format!("`git -C {t} update-ref -d {name}`"))
    }));
    let pr = match asked {
        Ok(()) => "none of them in a merged PR of yours".to_string(),
        Err(e) => format!("and GitHub did not say whether a merged PR has them: {e}"),
    };
    // Every commit the command drops, and a merged PR's among them where one is.
    let listing = if left > 3 || !exact {
        format!(
            ", and all of them, with those of merged PRs, are listed by `git -C {t} reflog show \
             --format=%H HEAD | git -C {t} log --oneline --glob=refs/worktree --stdin --not \
             --branches --remotes --tags HEAD`"
        )
    } else {
        String::new()
    };
    Keep::plain(format!(
        "commits only the HEAD reflog or refs/worktree of {t} holds (made on a detached \
         HEAD, or on a branch since deleted)"
    ))
    .seen_now(&format!(
        "{left} commit{}: {shown}{listing}; {pr}. Put what you need on a \
         branch and push it; the rest is dropped for good, with no way back, by {}",
        if left == 1 { "" } else { "s" },
        drop.join(" and ")
    ))
}

/// `tree`'s own HEAD reflog: its path and its text. Only a missing one is empty. `None` when
/// git cannot name it.
fn head_log(tree: &Path) -> Option<(PathBuf, std::io::Result<String>)> {
    let at = git(
        tree,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "logs/HEAD",
        ],
    )?;
    let log = PathBuf::from(at.lines().next().unwrap_or_default());
    let read = match std::fs::read(&log) {
        Ok(b) => Ok(String::from_utf8_lossy(&b).into_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    };
    Some((log, read))
}

/// Every branch a HEAD reflog's text names: the two ends of each checkout, a finished rebase's
/// and both names of a rename. A commit id among them is harmless: no branch is called it.
fn logged_branches(log: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for msg in log.lines().filter_map(|l| l.split_once('\t').map(|x| x.1)) {
        if let Some((from, to)) = msg
            .strip_prefix("checkout: moving from ")
            .and_then(|m| m.split_once(" to "))
        {
            out.insert(from.to_string());
            out.insert(to.to_string());
        } else {
            out.extend(
                msg.split_whitespace()
                    .filter_map(|w| w.strip_prefix("refs/heads/"))
                    .map(str::to_string),
            );
        }
    }
    out
}

/// Whether `tree` is proved detached, not merely of a branch that could not be read, on a commit
/// the remote's default branch holds, as last fetched.
fn detached_in_default(tree: &Path) -> bool {
    git(tree, &["rev-parse", "--abbrev-ref", "HEAD"]).is_some_and(|s| s.trim() == "HEAD")
        && git(
            tree,
            &[
                "merge-base",
                "--is-ancestor",
                "HEAD",
                "refs/remotes/origin/HEAD",
            ],
        )
        .is_some()
}

/// Whether a word of [`logged_branches`] can be a branch of ours: not a commit id, `HEAD`, a
/// remote's ref or a step from one.
fn is_own_branch(name: &str) -> bool {
    let id = name.len() >= 7 && name.bytes().all(|b| b.is_ascii_hexdigit());
    !(id || name == "HEAD"
        || name.starts_with("origin/")
        || name.starts_with("refs/")
        || name.contains(['~', '^', '@']))
}

/// Lists the merged PRs of a repository with a head branch, anyone's.
pub(crate) type MergedPrs = dyn Fn(&str, &str) -> Result<Vec<crate::forge::Pr>> + Send + Sync;

/// `MergedPrs` as the forge says it.
pub(crate) fn merged_prs(repo: &str, branch: &str) -> Result<Vec<crate::forge::Pr>> {
    crate::forge::merged_prs_of(
        &crate::forge::program(),
        repo,
        branch,
        Duration::from_secs(15),
    )
}

/// Why `agent`, let go for its own merged pull request alone (#2797), must stay: GitHub does not
/// show that one merged from its branch at the head its tree has now, or cannot be read; or
/// nothing ended its work any more. `None` for one let go for anything else that still stands.
pub(crate) fn merged_pr_keeps(
    state: &crate::state::State,
    agent: &str,
    by_lead: bool,
    merged: &MergedPrs,
) -> Option<String> {
    // One that is down has no pane to keep, and what the state knew of its life is gone.
    if !state.agents.contains_key(agent) || crate::idle::stood(state, agent, chrono::Utc::now()) {
        return None;
    }
    let own = match crate::work_ended::ended(state, agent, by_lead) {
        Ok(crate::work_ended::Ended::Merged(own)) => own,
        Ok(_) => return None,
        // What let it go no longer stands: GitHub has nothing left to prove.
        Err(why) => return Some(why),
    };
    let (repo, pr) = (&own.repo, own.pr);
    let tree = Path::new(&own.tree);
    let keeps = |why: String| Some(format!("it has no task, and {why}"));
    if crate::forge::for_proof(repo, tree) != crate::forge::Forge::GitHub {
        return keeps(format!("{repo} is not on GitHub to show that #{pr} merged"));
    }
    match git(tree, &["rev-parse", "HEAD"]) {
        Some(head) if head.trim() == own.sha => {}
        Some(_) => {
            return keeps(format!(
                "its tree has moved on from the head of {repo}#{pr}"
            ));
        }
        None => return keeps("the head of its tree cannot be read".into()),
    }
    match merged(repo, &own.branch) {
        Ok(prs) if prs.iter().any(|p| p.number == pr && p.tip == own.sha) => None,
        Ok(_) => keeps(format!(
            "GitHub shows no {repo}#{pr} merged from {} at the head of its tree",
            own.branch
        )),
        Err(e) => keeps(format!(
            "GitHub did not say whether {repo}#{pr} merged: {e:#}"
        )),
    }
}

/// Why a rule may not retire `agent`: an open or draft PR in the repository of its spawn has a
/// head branch the agent worked on (its tree's current one, or one its HEAD reflog names), or
/// that cannot be told (#1444). The hub's `State.prs` binds an implementer only on `READY`, so
/// GitHub is asked: `open` is `worktree::open_heads`. `None`: no PR keeps it, or the one there is
/// waits for others alone (`open_pr`, #3185).
pub(crate) fn open_pr_keeps(
    state: &crate::state::State,
    agent: &str,
    open: &dyn Fn(&str) -> Result<Vec<crate::worktree::OpenHead>>,
) -> Option<String> {
    // Its retire closes the pane alone: the tree and its PR are the successor's (#2698).
    if state.superseded(agent).is_some() {
        return None;
    }
    let Some(sp) = crate::state::find_spawn(state, agent) else {
        return Some(format!(
            "{agent} has no spawn record to name its repository"
        ));
    };
    let record = state
        .agents
        .get(agent)
        .and_then(|a| crate::state::worktree_of(state, a))
        .map(|(_, w)| &w.state);
    let result = sp.result();
    let tree = record
        .map(|w| w.path.clone())
        .or_else(|| result.and_then(|r| r.worktree.clone()))
        .or_else(|| sp.request.worktree.clone())
        .or_else(|| state.first_cwd.get(agent).cloned())
        .map(PathBuf::from)
        .filter(|t| t.exists());
    let mut branches = BTreeSet::new();
    let current = match &tree {
        Some(t) => Some(branch_of(t)),
        // The tree is gone: the branch its record names.
        None => record
            .and_then(|w| w.branch.clone())
            .or_else(|| result.and_then(|r| r.branch.clone()))
            .or_else(|| Some(sp.request.branch.clone())),
    };
    let unnamed = || Some("the branch of its worktree cannot be named".to_string());
    let current = current.filter(|b| !b.is_empty());
    // #2768: a tree detached on merged work is judged by the branches its reflog names.
    let own_tree = !sp.request.in_place && !crate::state::borrowed(state, sp);
    let own_reviewer = own_tree && state.reviewer_record(sp);
    if current.is_none() && !own_tree && !tree.as_deref().is_some_and(detached_in_default) {
        return unnamed();
    }
    let detached = current.is_none();
    // #2830, #2838: a detached tree of the agent's own that proves it holds nothing needs no
    // commit in the default branch, as after a squash merge. A reviewer's then names no branch,
    // and the pull request it reviewed does not keep it.
    let mut proved = false;
    if detached
        && own_tree
        && let Some(t) = &tree
        && (own_reviewer || !detached_in_default(t))
    {
        let repo = &sp.request.repo;
        let merged = |t: &Path, sha: &str| merged_head(t, repo, sha);
        let elsewhere = |sha: &str| reviewed::saved(state, Some(agent), repo, t, sha);
        let heads = |t: &Path| merged_heads(t, ONE_RETIRE);
        let (holder, whose) = match own_reviewer {
            true => (Holder::Reviewer, "a reviewer's"),
            false => (Holder::Implementer(&heads), "its own detached"),
        };
        match detached_tree(t, &elsewhere, &merged, holder) {
            Ok(()) => proved = true,
            Err(why) if !detached_in_default(t) => {
                return Some(format!(
                    "the branch of its worktree cannot be named, and as {whose} tree {why}"
                ));
            }
            Err(_) => {}
        }
    }
    let reviewed = proved && own_reviewer;
    branches.extend(current);
    // A shared checkout's reflog (in place, or a reviewer in its author's tree) is not this
    // agent's history.
    if let Some(t) = &tree
        && !sp.request.in_place
        && !crate::state::borrowed(state, sp)
    {
        match head_log(t) {
            Some((_, Ok(log))) => branches.extend(logged_branches(&log)),
            _ => return Some(format!("the HEAD reflog of {} cannot be read", t.display())),
        }
    }
    if detached && !reviewed {
        // With no branch of its own to judge, no open pull request can be ruled out.
        let judged = proved || tree.as_deref().is_some_and(detached_in_default);
        if !judged || !branches.iter().any(|b| is_own_branch(b)) {
            return unnamed();
        }
    }
    let repo = &sp.request.repo;
    let listed = match open(repo) {
        Err(e) => return Some(format!("the open PRs of {repo} cannot be read: {e:#}")),
        Ok(prs) => prs,
    };
    let found = listed
        .iter()
        // A fork's `main` is no branch of ours, and every tree has been on ours.
        .filter(|p| !(p.fork && matches!(p.branch.as_str(), "main" | "master")))
        .filter(|p| {
            !(reviewed
                && state.reviewer_of(repo, p.number, agent).is_some()
                && state.implementer_of(repo, p.number) != Some(agent))
        })
        .filter(|p| branches.contains(&p.branch))
        .collect::<Vec<_>>();
    let first = found.first()?;
    let why = open_pr::keeps(state, agent, tree.as_deref(), &found)?;
    Some(format!(
        "{repo}#{} is open on its branch {}, and to leave it open: {why}",
        first.number, first.branch
    ))
}

/// Every uncommitted change in `wt` that is work, labelled against `base` and `origin/<branch>`.
/// Err when git cannot answer — which is never a clean tree. `reviewer`: see `pushed_clean`.
pub fn changes(wt: &Path, base: &str, branch: &str, reviewer: bool) -> Result<Vec<Change>> {
    let out =
        status(wt).with_context(|| format!("git status of {} could not be read", wt.display()))?;
    let pr = format!("origin/{branch}");
    let has = |r: &str| git(wt, &["rev-parse", "-q", "--verify", r]).is_some();
    let (base_ok, pr_ok) = (has(base), !branch.is_empty() && has(&pr));
    let here = |p: &str| git(wt, &["hash-object", "--", p]).map(|o| o.trim().to_string());
    let at = |r: &str, p: &str| {
        git(wt, &["rev-parse", "-q", "--verify", &format!("{r}:{p}")]).map(|o| o.trim().to_string())
    };
    Ok(out
        .split('\n')
        .filter(|l| !l.is_empty() && !clean_pointer(wt, l, reviewer))
        .map(|l| {
            let status = l.get(..2).unwrap_or("").to_string();
            let rest = l.get(3..).unwrap_or("");
            let p = rest
                .rsplit(" -> ")
                .next()
                .unwrap_or(rest)
                .trim_matches('"')
                .to_string();
            let mine = here(&p);
            // "Absent here" is a fact only for a deletion; a directory or anything git cannot
            // hash is absent to hash-object too and must not match a ref that lacks the path.
            let known = mine.is_some() || status.contains('D');
            let same = |r: &str| known && !p.ends_with('/') && at(r, &p) == mine;
            let kind = if base_ok && same(base) {
                "in main"
            } else if pr_ok && same(&pr) {
                "in its PR"
            } else {
                "work"
            };
            Change {
                status,
                path: p,
                kind: kind.into(),
            }
        })
        .collect())
}

/// What a refused retire says: each change, the diff stat, and the command that decides.
pub fn report(wt: &Path, changes: &[Change], decide_cmd: &str) -> String {
    let mut s = format!(
        "{} has {} {}{}; nothing removed.\n",
        wt.display(),
        changes.len(),
        crate::sweep::Phrase::Uncommitted,
        if changes.len() == 1 { "" } else { "s" }
    );
    let hidden = crate::hidden::changed(wt).unwrap_or_default();
    for c in changes {
        let hidden = match hidden.contains(&c.path) {
            true => ", which `git status` does not show",
            false => "",
        };
        s += &format!("  {} {} — {}{hidden}\n", c.status, c.path, c.kind);
    }
    let stat = git_seeing(wt, &["diff", "--no-ext-diff", "HEAD", "--stat"]).unwrap_or_default();
    for l in String::from_utf8_lossy(&stat).lines() {
        s += &format!("  {l}\n");
    }
    // By name, an agent's retire needs the person's card too (#2674).
    let card = match decide_cmd.contains("--worktree") {
        true => "",
        false => "; an agent adds --card <id>",
    };
    s += &format!(
        "decide: {decide_cmd} --decide=stash|keep (stash loses nothing{card})\n\
         deleting it is a person's own command, outside every agent: {decide_cmd} --decide=delete"
    );
    s
}

/// `stash`: every uncommitted change — tracked edits against HEAD and each untracked file — as
/// ONE binary patch in `dir`, written before anything is removed and proved (`write_proved`). What
/// was staged one way and changed again on disk is a second patch, HEAD to the index.
/// The bytes are git's own (no text decoding), and colour, prefixes, external diffs and
/// textconv are pinned so no config changes them. Err, and nothing left written, for what a patch
/// cannot carry (`cannot_carry`) or that does not give the files back. A stash that leaves work
/// out is a delete.
pub fn save_patch(wt: &Path, dir: &Path, name: &str, changes: &[Change]) -> Result<Saved> {
    save_patch_at(wt, dir, name, changes, chrono::Local::now)
}

/// The patches one save wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub file: PathBuf,
    /// What was staged, where the disk has it otherwise.
    pub staged: Option<PathBuf>,
}

impl std::fmt::Display for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.file.display())?;
        match &self.staged {
            Some(staged) => write!(f, " and, as they were staged, {}", staged.display()),
            None => Ok(()),
        }
    }
}

/// The paths of a `-z` list of git's.
fn paths(out: &[u8]) -> BTreeSet<Vec<u8>> {
    out.split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(<[u8]>::to_vec)
        .collect()
}

fn path_of(path: &[u8]) -> &Path {
    use std::os::unix::ffi::OsStrExt;
    Path::new(std::ffi::OsStr::from_bytes(path))
}

/// The paths `wt` differs from HEAD in, on disk or (`cached`) in its index; `only`: of those, what
/// this `--diff-filter` names.
fn differs_from_head(wt: &Path, cached: bool, only: Option<&str>) -> Result<BTreeSet<Vec<u8>>> {
    let mut args = vec!["diff", "--name-only", "--no-renames", "-z"];
    args.push("--ignore-submodules=none");
    args.extend(only);
    let out = match cached {
        true => git_bytes(wt, &[&args[..], &["--cached", "HEAD"]].concat(), None),
        false => git_seeing(wt, &[&args[..], &["HEAD"]].concat()),
    };
    Ok(paths(&out.context("git diff HEAD failed")?))
}

/// The files staged or announced that HEAD does not have.
const ADDED: &str = "--diff-filter=A";
/// Those that hold anything HEAD does not: all but the deleted.
const HOLDING: &str = "--diff-filter=d";

/// `differs_from_head` on disk and in the index together.
fn differs_anywhere(wt: &Path, only: &str) -> Result<BTreeSet<Vec<u8>>> {
    let mut files = differs_from_head(wt, false, Some(only))?;
    files.extend(differs_from_head(wt, true, Some(only))?);
    Ok(files)
}

fn untracked(wt: &Path) -> Result<BTreeSet<Vec<u8>>> {
    let args = ["ls-files", "--others", "--exclude-standard", "-z"];
    Ok(paths(
        &git_bytes(wt, &args, None).context("git ls-files failed")?,
    ))
}

/// Names for a sentence, some of them; never what is in the files.
fn some_names<'a>(files: impl IntoIterator<Item = &'a Vec<u8>>) -> String {
    let all: Vec<String> = files
        .into_iter()
        .map(|f| format!("{:?}", String::from_utf8_lossy(f)))
        .collect();
    let more = match all.len().saturating_sub(5) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!("{}{more}", all[..all.len().min(5)].join(", "))
}

/// `Err`: what of `wt` no patch may or can hold, whoever asks for one (#2567).
fn cannot_carry(wt: &Path, changes: &[Change]) -> Result<()> {
    let keep = |what: String| -> Result<()> {
        Err(Keep::work(format!("{what}, which a {}", Phrase::CannotPatch)).into())
    };
    if let Some(c) = changes.iter().find(|c| is_gitlink(wt, &c.path)) {
        return keep(format!("{} holds work inside the submodule", c.path));
    }
    let nested: Vec<_> = untracked(wt)?.into_iter().collect();
    if let Some(f) = nested.iter().find(|f| f.ends_with(b"/")) {
        let f = String::from_utf8_lossy(f);
        return keep(format!("{f} is a repository of its own"));
    }
    let args = ["diff", "--name-only", "--diff-filter=U", "-z"];
    let torn = paths(&git_bytes(wt, &args, None).context("git diff failed")?);
    if !torn.is_empty() {
        return keep(format!("{} in a conflict", some_names(&torn)));
    }
    let args = ["ls-files", "-c", "-i", "--exclude-standard", "-z"];
    let ignored = paths(&git_bytes(wt, &args, None).context("git ls-files failed")?);
    if !ignored.is_empty() {
        let new = differs_anywhere(wt, ADDED)?;
        let forced: Vec<_> = ignored.intersection(&new).collect();
        if !forced.is_empty() {
            return keep(format!(
                "{} staged though git ignores it",
                some_names(forced)
            ));
        }
    }
    Ok(())
}

/// What a saved patch of `wt` would hold for ever, where no lead has said so (#2567): a new or
/// changed secret, tracked or not, on disk or in the index alone. A deleted one holds nothing new.
/// Names only.
fn patch_holds_secret(wt: &Path) -> Result<Option<String>> {
    let mut secrets = untracked(wt)?;
    secrets.extend(differs_anywhere(wt, HOLDING)?);
    secrets.retain(|f| crate::sweep::proof::is_secret_name(&String::from_utf8_lossy(f)));
    Ok((!secrets.is_empty()).then(|| {
        format!(
            "a saved patch would hold what is in {}",
            some_names(&secrets)
        )
    }))
}

/// `patch_holds_secret` as the sweep says it: why `tree` stays and how that ends. The same text at
/// every look and pass, so its lead is told once.
pub(crate) fn kept_for_secret(tree: &Path) -> std::result::Result<Option<Keep>, Keep> {
    let held = patch_holds_secret(tree).map_err(|e| Keep::of_error(&e))?;
    Ok(held.map(|why| {
        Keep::work(format!(
            "{why}. Commit or undo it there, or its lead decides: agent-fleet retire --worktree {} \
             --decide=stash|keep",
            crate::cmdline::sh_quote(&tree.to_string_lossy())
        ))
    }))
}

/// Where nobody decided, why a tree with unsaved changes stays: `patch_holds_secret`, or a secret
/// or a note git ignores that `checkout` does not have as it is there. Names only.
fn for_a_lead(wt: &Path, checkout: &Path) -> Result<Option<String>> {
    if let Some(why) = patch_holds_secret(wt)? {
        return Ok(Some(why));
    }
    let unlike = crate::sweep::proof::unlike_ignored(wt, checkout)
        .map_err(|why| Keep::unproven(format!("its ignored files are not known: {why}")))?;
    let keeps: Vec<_> = unlike.into_iter().filter(|u| !u.is_picture()).collect();
    Ok((!keeps.is_empty()).then(|| {
        format!(
            "no patch holds the ignored files unlike the checkout's: {}",
            crate::sweep::proof::name_unlike(&keeps)
        )
    }))
}

/// `save_patch` with the clock that names the file: a test gives two saves one second (#2875).
fn save_patch_at(
    wt: &Path,
    dir: &Path,
    name: &str,
    changes: &[Change],
    now: impl FnOnce() -> chrono::DateTime<chrono::Local>,
) -> Result<Saved> {
    cannot_carry(wt, changes)?;
    let mut args = vec!["diff", "--ignore-submodules=none"];
    args.extend(PIN);
    args.push("HEAD");
    let mut patch = git_seeing(wt, &args).context("git diff HEAD failed")?;
    let mut files = differs_from_head(wt, false, None)?;
    for f in untracked(wt)? {
        let named = String::from_utf8_lossy(&f).into_owned();
        // `--no-index` exits 1 when the two differ, which against /dev/null is always.
        let of = ["--no-index", "--", "/dev/null", named.as_str()];
        let o = crate::git::untrusted(wt, &[&["diff"], &PIN[..], &of].concat())
            .output()
            .with_context(|| format!("diff {named}"))?;
        if o.status.code() != Some(1) || o.stdout.is_empty() {
            bail!("could not diff the untracked {named}");
        }
        patch.extend_from_slice(&o.stdout);
        files.insert(f);
    }
    let mut staged = None;
    let in_index = differs_from_head(wt, true, None)?;
    if !in_index.is_empty() {
        let args = ["diff", "--name-only", "--no-renames", "-z"];
        let again = paths(&git_seeing(wt, &args).context("git diff failed")?);
        if !in_index.is_disjoint(&again) {
            let args = [
                &["diff", "--cached", "--ignore-submodules=none"],
                &PIN[..],
                &["HEAD"],
            ];
            let patch = git_bytes(wt, &args.concat(), None).context("git diff --cached failed")?;
            staged = Some((patch, in_index));
        }
    }
    write_proved(wt, dir, name, (patch, files), staged, now)
}

/// How a diff that is to be applied again is asked for: no config changes its bytes.
const PIN: [&str; 7] = [
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--binary",
    "--submodule=short",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

/// Before a person's `delete` (#2960): what `git status` did not show them, as a patch of its own,
/// and those files. `None`: it showed all there is. The rest goes, as they decided.
fn save_hidden(wt: &Path, dir: &Path, name: &str) -> Result<Option<(PathBuf, Vec<String>)>> {
    if !wt.join(".git").exists() {
        return Ok(None);
    }
    let unread = |why| Keep::unproven(format!("what git was told not to look at: {why}"));
    let files = crate::hidden::changed(wt).map_err(unread)?;
    if files.is_empty() {
        return Ok(None);
    }
    if let Some(f) = files.iter().find(|f| is_gitlink(wt, f)) {
        let what = format!("{f} holds work inside the submodule");
        return Err(Keep::work(format!("{what}, which a {}", Phrase::CannotPatch)).into());
    }
    let mut args = vec!["--literal-pathspecs", "diff"];
    args.extend(PIN);
    args.extend(["HEAD", "--"]);
    args.extend(files.iter().map(String::as_str));
    let patch = git_seeing(wt, &args).context("git diff HEAD failed")?;
    let held = files.iter().map(|f| f.clone().into_bytes()).collect();
    let saved = write_proved(wt, dir, name, (patch, held), None, chrono::Local::now)?;
    Ok(Some((saved.file, files)))
}

/// Writes a diff of `wt` against HEAD to a file in `dir`, and proves it: the file as it is read
/// back, applied to HEAD, gives each of the paths named with it as it is on disk. `staged` is the
/// same of the index, a file of its own. Neither gets its name before both are proved.
fn write_proved(
    wt: &Path,
    dir: &Path,
    name: &str,
    (patch, files): (Vec<u8>, BTreeSet<Vec<u8>>),
    staged: Option<(Vec<u8>, BTreeSet<Vec<u8>>)>,
    now: impl FnOnce() -> chrono::DateTime<chrono::Local>,
) -> Result<Saved> {
    let empty = patch.iter().all(u8::is_ascii_whitespace);
    if empty && staged.is_none() {
        bail!("the patch came out empty");
    }
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let stem = format!(
        "{}-{}",
        name.replace('/', "-"),
        now().format("%Y%m%d-%H%M%S")
    );
    let line = tree_line(&crate::scan::real(&wt.to_string_lossy())).unwrap_or_default();
    let whole = |patch: Vec<u8>| [line.as_bytes(), &patch].concat();
    // Staged, and set back on disk: the index alone holds anything.
    if empty && let Some((patch, in_index)) = staged {
        if !files.is_empty() {
            bail!("the patch came out empty");
        }
        let body = whole(patch);
        let file = write_unnamed(dir, &body, std::io::Write::write_all)?;
        gives_the_index(wt, file.path(), &in_index)?;
        let (file, _) = name_beside(file, dir, &format!("{stem}-staged"), &body)?;
        return Ok(Saved { file, staged: None });
    }
    let body = whole(patch);
    let file = write_unnamed(dir, &body, std::io::Write::write_all)?;
    gives_the_disk(wt, file.path(), &files)?;
    let staged = match staged {
        None => None,
        Some((patch, files)) => {
            let body = whole(patch);
            let file = write_unnamed(dir, &body, std::io::Write::write_all)?;
            gives_the_index(wt, file.path(), &files)?;
            Some((file, body))
        }
    };
    let (file, made) = name_beside(file, dir, &stem, &body)?;
    let staged = match staged {
        None => None,
        Some((second, body)) => match name_beside(second, dir, &format!("{stem}-staged"), &body) {
            Ok((second, _)) => Some(second),
            Err(e) => {
                if made {
                    let _ = std::fs::remove_file(&file);
                }
                return Err(e);
            }
        },
    };
    Ok(Saved { file, staged })
}

/// The index of HEAD with `patch` applied, in the folder `at`: never `wt`'s own.
fn applied(wt: &Path, patch: &Path, at: &Path) -> Result<PathBuf> {
    let index = at.join("index");
    let patch = patch.to_string_lossy();
    let apply = ["apply", "--cached", "--whitespace=nowarn", &patch];
    if git_bytes(wt, &["read-tree", "HEAD"], Some(&index)).is_none()
        || git_bytes(wt, &apply, Some(&index)).is_none()
    {
        bail!("the patch does not apply back to HEAD");
    }
    Ok(index)
}

/// The entries of an index by path: mode, object and stage.
fn entries(wt: &Path, index: Option<&Path>) -> Result<BTreeMap<Vec<u8>, String>> {
    let out = git_bytes(wt, &["ls-files", "-s", "-z"], index).context("git ls-files failed")?;
    out.split(|b| *b == 0)
        .filter(|e| !e.is_empty())
        .map(|e| {
            let tab = e.iter().position(|b| *b == b'\t');
            let (meta, path) = e.split_at(tab.context("an unreadable index entry")?);
            let meta = String::from_utf8_lossy(meta).into_owned();
            Ok((path[1..].to_vec(), meta))
        })
        .collect()
}

/// `patch` on a clean checkout of HEAD gives `files` as `wt` has them on disk: bytes, executable
/// bit, where a link points, and that one is gone. Asked of files git itself writes out.
fn gives_the_disk(wt: &Path, patch: &Path, files: &BTreeSet<Vec<u8>>) -> Result<()> {
    let at = crate::hidden::scratch().context("a folder to check the patch in")?;
    let index = applied(wt, patch, at.path())?;
    let held = entries(wt, Some(&index))?;
    let out = at.path().join("out");
    std::fs::create_dir(&out).context("a folder to check the patch in")?;
    let mut list = Vec::new();
    let gitlink = |f: &Vec<u8>| held.get(f).is_none_or(|meta| meta.starts_with("160000 "));
    for f in files.iter().filter(|f| !gitlink(f)) {
        list.extend_from_slice(f);
        list.push(0);
    }
    let prefix = format!("--prefix={}/", out.display());
    let mut cmd = crate::git::untrusted(wt, &["checkout-index", "-z", "--stdin", &prefix]);
    cmd.env("GIT_INDEX_FILE", &index);
    if !fed(cmd, &list) {
        bail!("git could not write out what the patch holds");
    }
    for f in files {
        let (ours, theirs) = (wt.join(path_of(f)), out.join(path_of(f)));
        let same = match held.get(f) {
            None => match std::fs::symlink_metadata(&ours) {
                Ok(m) => m.is_dir(),
                Err(e) => matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ),
            },
            // A submodule that only moved (`clean_pointer`).
            Some(meta) if meta.starts_with("160000 ") => git(&ours, &["rev-parse", "HEAD"])
                .is_some_and(|head| meta.split(' ').nth(1) == Some(head.trim())),
            Some(_) => {
                same_file(&ours, &theirs).with_context(|| format!("compare {}", ours.display()))?
            }
        };
        if !same {
            bail!(
                "the patch does not hold {} as it is on disk",
                some_names([f])
            );
        }
    }
    Ok(())
}

/// As `gives_the_disk`, of the index of `wt`.
fn gives_the_index(wt: &Path, patch: &Path, files: &BTreeSet<Vec<u8>>) -> Result<()> {
    let at = crate::hidden::scratch().context("a folder to check the patch in")?;
    let index = applied(wt, patch, at.path())?;
    let (ours, theirs) = (entries(wt, None)?, entries(wt, Some(&index))?);
    match files.iter().find(|f| ours.get(*f) != theirs.get(*f)) {
        Some(f) => bail!(
            "the patch does not hold {} as it is staged",
            some_names([f])
        ),
        None => Ok(()),
    }
}

/// Runs `cmd` with `input` on its stdin; whether it took it and succeeded.
fn fed(mut cmd: std::process::Command, input: &[u8]) -> bool {
    use std::io::Write;
    use std::process::Stdio;
    let child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return false;
    };
    let wrote = child
        .stdin
        .take()
        .is_some_and(|mut i| i.write_all(input).is_ok());
    child.wait().is_ok_and(|s| s.success()) && wrote
}

/// Whether two files are one to git: a link by where it points, a file by its bytes and its
/// executable bit.
fn same_file(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt;
    let (x, y) = (std::fs::symlink_metadata(a)?, std::fs::symlink_metadata(b)?);
    if x.is_symlink() || y.is_symlink() {
        return Ok(x.is_symlink()
            && y.is_symlink()
            && std::fs::read_link(a)? == std::fs::read_link(b)?);
    }
    let runs = |m: &std::fs::Metadata| m.permissions().mode() & 0o100 != 0;
    if !x.is_file() || !y.is_file() || x.len() != y.len() || runs(&x) != runs(&y) {
        return Ok(false);
    }
    let open = |p| std::fs::File::open(p).map(BufReader::new);
    let (mut p, mut q) = (open(a)?, open(b)?);
    loop {
        let (left, right) = (p.fill_buf()?, q.fill_buf()?);
        let n = left.len().min(right.len());
        if n == 0 {
            return Ok(left.len() == right.len());
        }
        if left[..n] != right[..n] {
            return Ok(false);
        }
        p.consume(n);
        q.consume(n);
    }
}

/// `body` in `dir` under no name yet: its owner's alone, on disk, and read back whole. Dropped, it
/// is gone. `write` is how it is written: a test cuts it short.
fn write_unnamed(
    dir: &Path,
    body: &[u8],
    write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<tempfile::NamedTempFile> {
    // Made with mode 0600.
    let mut file = tempfile::Builder::new()
        .prefix(".saving-")
        .tempfile_in(dir)
        .with_context(|| format!("write in {}", dir.display()))?;
    write(file.as_file_mut(), body)
        .and_then(|()| file.as_file().sync_all())
        .with_context(|| format!("write {}", file.path().display()))?;
    let back = std::fs::read(file.path())
        .with_context(|| format!("read back {}", file.path().display()))?;
    if back != body {
        bail!("{} does not read back as written", file.path().display());
    }
    Ok(file)
}

/// Gives `file`, which holds `body`, the name `<dir>/<stem>.patch`, else `<stem>-2.patch` and on:
/// a file that holds anything else is never written over (#2851). Whether this call made the one
/// it names.
fn name_beside(
    mut file: tempfile::NamedTempFile,
    dir: &Path,
    stem: &str,
    body: &[u8],
) -> Result<(PathBuf, bool)> {
    use std::os::unix::fs::PermissionsExt;
    for n in 1u32.. {
        let to = match n {
            1 => dir.join(format!("{stem}.patch")),
            _ => dir.join(format!("{stem}-{n}.patch")),
        };
        match file.persist_noclobber(&to) {
            Ok(_) => {
                // The name too has to outlive a power cut.
                let synced = std::fs::File::open(dir).and_then(|d| d.sync_all());
                if let Err(e) = synced {
                    let _ = std::fs::remove_file(&to);
                    return Err(e).with_context(|| format!("sync {}", dir.display()));
                }
                return Ok((to, true));
            }
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::read(&to).is_ok_and(|held| held == body) {
                    // An older binary wrote it for all to read.
                    std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o600))
                        .with_context(|| format!("close {} to others", to.display()))?;
                    return Ok((to, false));
                }
                file = e.file;
            }
            Err(e) => return Err(e.error).with_context(|| format!("write {}", to.display())),
        }
    }
    bail!("no free name for {stem}.patch in {}", dir.display())
}

/// The first line of a saved patch, naming the tree it was saved from: `git apply` skips what
/// stands before the first `diff --git`. `None` for a path one line cannot hold.
fn tree_line(tree: &str) -> Option<String> {
    (!tree.contains(['\n', '\r'])).then(|| format!("agent-fleet-tree: {tree}\n"))
}

/// What an answer for a gone tree `wt` says of the work saved from it (#2714): the patches under
/// `dir` whose first line names it, and a commits patch under one of `names`, those written since
/// `since`. A retire cut after the removal told nobody. Never an error: what could not be looked
/// at is said.
fn saved_work(
    dir: Result<PathBuf>,
    wt: &str,
    since: Option<chrono::DateTime<chrono::Utc>>,
    names: &[&str],
) -> String {
    // As `save_patch` resolved it, with the tree itself gone.
    let path = Path::new(wt);
    let tree = match (path.parent(), path.file_name()) {
        (Some(up), Some(name)) => Path::new(&crate::scan::real(&up.to_string_lossy()))
            .join(name)
            .to_string_lossy()
            .into_owned(),
        _ => wt.to_string(),
    };
    let mut unread = None;
    let found = dir.and_then(|d| patches_of(&d, &tree, since, names, &mut unread));
    let (changes, commits) = match found {
        Ok(found) => found,
        Err(e) => {
            unread = Some(format!("{e:#}"));
            Default::default()
        }
    };
    let list = |files: &[PathBuf]| {
        let files: Vec<_> = files.iter().map(|f| f.display().to_string()).collect();
        files.join(", ")
    };
    let mut out = String::new();
    if !changes.is_empty() {
        let files = list(&changes);
        out += &format!("\nuncommitted changes saved from it: {files} (on this host)");
    }
    if !commits.is_empty() {
        let files = list(&commits);
        out += &format!("\ncommits saved under its name: {files} (on this host)");
    }
    if let Some(why) = unread {
        out += &format!("\nsaved work not looked for: {why}");
    }
    out
}

/// `saved_work`'s two lists. Only regular `*.patch` files (no link is followed), and of one only
/// as much of its first line as would name `tree`. A file that cannot be read is told in
/// `unread`, the others still looked at.
fn patches_of(
    dir: &Path,
    tree: &str,
    since: Option<chrono::DateTime<chrono::Utc>>,
    names: &[&str],
    unread: &mut Option<String>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    use std::io::Read;
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(e).with_context(|| format!("list {}", dir.display())),
    };
    // Room for a clock that runs ahead of the one that wrote the spawn: a patch left out is
    // worse than an older one named, whose time is in its name.
    let since = since.map(|t| std::time::SystemTime::from(t - chrono::Duration::minutes(10)));
    let line = tree_line(tree);
    let commits_stems: Vec<String> = names
        .iter()
        .map(|n| format!("{}-commits", n.replace('/', "-")))
        .collect();
    // `<stem>.patch`, or numbered beside one with other commits.
    let is_commits = |file: &Path| {
        let stem = file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        commits_stems.iter().any(|c| {
            stem.strip_prefix(c.as_str()).is_some_and(|rest| {
                rest.is_empty()
                    || rest
                        .strip_prefix('-')
                        .is_some_and(|n| n.parse::<u32>().is_ok())
            })
        })
    };
    let (mut changes, mut commits) = (Vec::new(), Vec::new());
    for entry in entries {
        let entry = entry.with_context(|| format!("list {}", dir.display()))?;
        let file = entry.path();
        if file.extension().is_none_or(|x| x != "patch") {
            continue;
        }
        // Neither look follows a link.
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(e) => {
                *unread = Some(format!("{}: {e}", file.display()));
                continue;
            }
        };
        if !meta.is_file() || since.is_some_and(|s| meta.modified().is_ok_and(|m| m < s)) {
            continue;
        }
        if is_commits(&file) {
            commits.push(file);
        } else if let Some(line) = &line {
            let mut head = Vec::new();
            let read = std::fs::File::open(&file)
                .and_then(|f| f.take(line.len() as u64).read_to_end(&mut head));
            match read {
                Ok(_) if head == line.as_bytes() => changes.push(file),
                Ok(_) => {}
                Err(e) => *unread = Some(format!("{}: {e}", file.display())),
            }
        }
    }
    changes.sort();
    commits.sort();
    Ok((changes, commits))
}

/// The `ahead` commits `rev-list HEAD --not --remotes` counts, as one `git am` patch under
/// `dir` — a kept extra tree's unpushed work is never the only copy (#442). A fixed name:
/// each scan rewrites it rather than piling patches up.
pub(crate) fn stash_commits(wt: &Path, ahead: u64, dir: &Path, name: &str) -> Result<PathBuf> {
    let patch = git(wt, &["format-patch", "--stdout", &format!("-{ahead}")])
        .context("git format-patch failed")?;
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let stem = format!("{}-commits", name.replace('/', "-"));
    let body = patch.as_bytes();
    let file = write_unnamed(dir, body, std::io::Write::write_all)?;
    Ok(name_beside(file, dir, &stem, body)?.0)
}

/// (A) this worktree's lock, then (B) the repository's, both in the WORKTREE's git common dir —
/// the same files whichever checkout or clone the caller stands in (the checkout's for a
/// directory that is no worktree). Never the other order, and
/// nothing takes A while holding B, so no two retires can wait on each other.
pub async fn locks(checkout: &Path, wt: &Path, wait: Duration) -> Result<(Held, Held)> {
    // The checkout's only for a directory that is no git worktree at all (it holds no git work).
    let common = git(
        wt,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .or_else(|| {
        git(
            checkout,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
    })
    .with_context(|| {
        format!(
            "git could not name {}'s common dir, where the retire locks live",
            wt.display()
        )
    })?;
    let common = PathBuf::from(common.trim());
    let tree = wt
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Two worktrees of one repo can share a basename — the canonicalized path's hash keeps
    // their locks apart.
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&crate::scan::real(&wt.to_string_lossy()), &mut h);
    let a = crate::lock::lock_file(
        &common.join(format!(
            "agent-fleet-retire-{tree}-{:x}.lock",
            std::hash::Hasher::finish(&h)
        )),
        wait,
        "another fleet retire of this worktree",
    )
    .await?;
    let b = crate::lock::lock_file(
        &common.join(REPO_LOCK),
        wait,
        "another retire in this repository",
    )
    .await?;
    Ok((a, b))
}

/// `Err`: `tree` has a change `git status` does not show, or that cannot be read.
fn hidden_refuses(tree: &Path) -> std::result::Result<(), Keep> {
    match crate::hidden::changed(tree) {
        Ok(files) if files.is_empty() => Ok(()),
        Ok(files) => Err(Keep::work(format!(
            "{}: {}",
            tree.display(),
            crate::hidden::sentence(&files)
        ))),
        Err(why) => Err(Keep::unproven(format!("{}: {why}", tree.display()))),
    }
}

/// The `retire` hook with the worktree as $1 and B's open file inherited by THIS child only:
/// close-on-exec is cleared between fork and exec, so no other process the caller starts holds
/// the lock. Err carries the script's own words. No hook: `git worktree remove`, run inside the
/// tree (so a tree another clone added resolves), which takes ignored build output (`target/`)
/// with it (ignored `.env` files too) and refuses a locked tree. `--force` only when `finish`'s
/// re-read found changes that were accepted (`--decide=delete|stash`; a file written after that
/// re-read goes too), or for initialized submodules, and only when each is clean and pushed.
pub async fn run_hook(
    checkout: &Path,
    wt: &str,
    script: Option<&str>,
    extra: &[&str],
    held: &Held,
    reviewer: bool,
    leave: &[u32],
) -> Result<()> {
    let (mut cmd, what) = match script {
        Some(script) => {
            script_may_run(checkout, wt, script, reviewer)?;
            let why = match table_or_why(crate::scan::table_wait().await) {
                Ok(mut procs) => {
                    procs.0.retain(|pid, _| !leave.contains(pid));
                    stands_in(&procs, wt, &BTreeSet::new())
                }
                Err(why) => Some(why),
            };
            if let Some(why) = why {
                return Err(Keep::plain(format!("{why}; nothing removed")).into());
            }
            let (path, args) = crate::fleet_config::command_in(checkout, script);
            let mut cmd = tokio::process::Command::new(&path);
            cmd.args(args).arg(wt).args(extra);
            (cmd, format!("retire script {script}"))
        }
        None => {
            let mut cmd = tokio::process::Command::from(crate::git::untrusted(
                Path::new(wt),
                &["worktree", "remove"],
            ));
            // Every removal, forced or not, deletes the repositories inside the tree: a plain
            // `git worktree remove` takes ignored files, and a repo in an ignored dir with them.
            if let Err(why) = repos_pushed(Path::new(wt), reviewer) {
                let step = format!("`git worktree remove` would delete work in {wt}: ");
                return Err(why.within(&step).then("; nothing removed").into());
            }
            let accepted = extra.contains(&"--decide=delete");
            let force = match submodules_pushed(Path::new(wt), reviewer) {
                Some(true) => true,
                None => accepted,
                Some(false) => {
                    return Err(Keep::work(format!(
                        "{wt} has a submodule with uncommitted or {} work, which `git worktree remove --force` would delete; commit and push it; nothing removed",
                        Phrase::Unpushed
                    ))
                    .into());
                }
            };
            if force {
                cmd.arg("--force");
            }
            cmd.arg(wt);
            (cmd, "`git worktree remove` (no `retire` hook)".to_string())
        }
    };
    // The last look (#2960): git's own refusal does not see these, and nor may the script. With a
    // decision `finish` has saved them.
    if !extra.contains(&"--decide=delete") && Path::new(wt).join(".git").exists() {
        hidden_refuses(Path::new(wt)).map_err(|why| why.then("; nothing removed"))?;
    }
    // The retire's proofs have run: the fleet's own lock is no refusal (#1544).
    let _lock = crate::treelock::lift(Path::new(wt));
    let fd = held.as_raw_fd();
    cmd.current_dir(checkout).env(LOCK_FD_ENV, fd.to_string());
    // SAFETY: only fcntl runs between fork and exec, which is async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            let b = rustix::fd::BorrowedFd::borrow_raw(fd);
            rustix::io::fcntl_setfd(b, rustix::io::FdFlags::empty())?;
            Ok(())
        });
    }
    let out = crate::kill::limited_in_group(cmd, script_limit())
        .await
        .with_context(|| format!("{what} did not start or finish; nothing removed"))?;
    if !out.status.success() {
        let said = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
        let (err, o) = (said(&out.stderr), said(&out.stdout));
        let tail = crate::cmdline::tail(if err.is_empty() { &o } else { &err });
        // A shell's and `env`'s own codes: a program the script needs is not on the host's PATH,
        // or may not run.
        if script.is_some() && matches!(out.status.code(), Some(126 | 127)) {
            return Err(Keep::problem(format!(
                "{what} could not start a command for {wt} ({}): {tail}; nothing removed",
                out.status
            ))
            .into());
        }
        let why = format!("{what} refused {wt} ({}): {tail}", out.status);
        return Err(match script {
            Some(_) => Keep::hook_said(why),
            None => Keep::plain(why),
        }
        .into());
    }
    Ok(())
}

/// A repository's own retire script, used when no `retire` key applies (#1897).
pub const REPO_RETIRE: &str = ".agent-fleet/retire.sh";
/// The `hook` of a checkout as `caller_script` runs it, when there is no retire script.
const CALLER_HOOK: &str = ".agent-fleet/hook retire";

/// How long a repository's script may run before it, and what it started, are ended.
const SCRIPT_LIMIT: Duration = Duration::from_secs(5 * 60);

#[cfg(test)]
thread_local! {
    /// A test's own limit, so that one that hangs a script does not take five minutes.
    pub(crate) static SCRIPT_LIMIT_HERE: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

fn script_limit() -> Duration {
    #[cfg(test)]
    if let Some(limit) = SCRIPT_LIMIT_HERE.get() {
        return limit;
    }
    SCRIPT_LIMIT
}

/// What of the repository's own removes a tree for a caller's own removal (`dev clean`, the
/// idle sweep, the TUI `x`): the script `agent-fleet retire` picks (`script_of`), else an
/// executable `.agent-fleet/hook`, run as `hook retire`. `None`: the caller removes the tree.
/// Err: a fleet.toml that cannot be read, so the tree is kept.
pub fn caller_script(
    checkout: &Path,
    machine: Option<&Path>,
) -> std::result::Result<Option<String>, String> {
    use std::os::unix::fs::PermissionsExt;
    // Only a file that names a script, or cannot be read, is loaded: the machine's may list
    // repositories and settings and nothing else.
    let names = |t: toml::Table| match t.get("retire") {
        Some(toml::Value::String(_)) => true,
        Some(toml::Value::Table(t)) => t.contains_key("script"),
        Some(_) => true,
        None => false,
    };
    let may_name = |dir: &Path| match std::fs::read_to_string(dir.join("fleet.toml")) {
        Ok(src) => src.parse::<toml::Table>().map_or(true, names),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    };
    let configured = may_name(&checkout.join(".agent-fleet")) || machine.is_some_and(may_name);
    let cfg = configured
        .then(|| crate::fleet_config::load_in(checkout, machine))
        .transpose()
        .map_err(|e| format!("{e:#}; nothing removed"))?;
    let hooked = || {
        std::fs::metadata(checkout.join(".agent-fleet/hook"))
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    Ok(script_of(cfg.as_ref().map(|c| &c.0), checkout)
        .map(str::to_string)
        .or_else(|| hooked().then(|| CALLER_HOOK.to_string())))
}

/// Why a removal that stays its caller's own left the tree there.
#[derive(Debug)]
pub struct NotRemoved {
    pub why: Keep,
    /// A script ran past its limit: the repository's other trees wait for the next pass.
    pub ran_past: bool,
}

impl From<Keep> for NotRemoved {
    fn from(why: Keep) -> Self {
        NotRemoved {
            why,
            ran_past: false,
        }
    }
}

impl std::fmt::Display for NotRemoved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.why.fmt(f)
    }
}

/// What `run_hook` asks before it starts `script`, readable before a caller stops anything.
pub fn script_may_run(
    checkout: &Path,
    wt: &str,
    script: &str,
    reviewer: bool,
) -> std::result::Result<(), Keep> {
    if let Some(why) = script_refuses(checkout, Some(script)) {
        return Err(Keep::problem(format!("{why}; nothing removed")));
    }
    // Again after `assess`: written since, it would go with the script's removal. A script
    // found by its place also gets no locked tree, whichever path came here.
    let refused = if script == REPO_RETIRE {
        removal_refuses(wt, reviewer)
    } else {
        work_refuses(Path::new(wt), reviewer)
    };
    if let Some(why) = refused {
        return Err(Keep::work(format!("{why}; nothing removed")));
    }
    if !crate::fleet_config::command_in(checkout, script)
        .0
        .is_file()
    {
        return Err(Keep::plain(format!(
            "retire script {script:?} is not in {}",
            checkout.display()
        )));
    }
    Ok(())
}

/// Runs `script` (`caller_script`) on `wt` as `agent-fleet retire` does, under the retire locks
/// `held`. Ok only once the tree is gone; then its dev slot is freed, and the line says what
/// could not be. The fleet removes nothing here itself.
pub async fn run_caller_script(
    checkout: &Path,
    wt: &str,
    script: &str,
    held: &(Held, Held),
) -> std::result::Result<Option<String>, NotRemoved> {
    // A gone tree no longer resolves to the path its dev slot is claimed by.
    let real = crate::scan::real(wt);
    run_hook(checkout, wt, Some(script), &[], &held.1, false, &[])
        .await
        .map_err(|e| NotRemoved {
            ran_past: e.downcast_ref::<crate::kill::TimedOut>().is_some(),
            why: Keep::of_error(&e),
        })?;
    if Path::new(wt).try_exists().ok() != Some(false) {
        return Err(Keep::plain(format!("tree still on disk after its removal: {wt}")).into());
    }
    Ok(crate::dev::release(Path::new(&real))
        .err()
        .map(|e| format!("dev slot not freed yet: {e:#}")))
}

/// The script that retires a tree of `checkout`: the `retire` key that applies, else the
/// checkout's own `REPO_RETIRE` as soon as one is in sight. `run_hook` proves that one before it
/// runs, and one it cannot prove refuses the retire: a repository that has a cleanup never gets
/// the plain removal in its place.
pub fn script_of<'a>(
    cfg: Option<&'a crate::fleet_config::FleetConfig>,
    checkout: &Path,
) -> Option<&'a str> {
    cfg.and_then(crate::fleet_config::FleetConfig::retire_script)
        .or_else(|| {
            (crate::git::repo_script(checkout, REPO_RETIRE) != Ok(false)).then_some(REPO_RETIRE)
        })
}

/// Who judges `tree`, in a checkout of `repo`: its `script`, or the look that stands in for it,
/// when the tree is proved another repository's (`reviewed::foreign`, #2882). That repository's
/// hook knows nothing of this one's pull requests.
pub(crate) async fn judged_by<'a>(
    script: Option<&'a str>,
    looks: &'a containers::Looks,
    state: &crate::state::State,
    agent: Option<&str>,
    repo: &str,
    tree: &Path,
) -> (Option<&'a str>, Option<&'a containers::Looks>) {
    if script.is_some() && reviewed::foreign(state, agent, repo, tree).await {
        return (None, Some(looks));
    }
    (script, None)
}

/// Why `REPO_RETIRE` may not run; None for any other script.
fn script_refuses(checkout: &Path, script: Option<&str>) -> Option<String> {
    if script != Some(REPO_RETIRE) {
        return None;
    }
    match crate::git::repo_script(checkout, REPO_RETIRE) {
        Ok(true) => None,
        Ok(false) => Some(format!("{REPO_RETIRE} is gone or still the sample")),
        Err(why) => Some(why),
    }
}

/// The checkout whose `retire` hook and locks a retire of `repo` uses: the connected one
/// (`agent-fleet repo add`), else the checkout `here` only if its `origin` IS `repo` — another
/// repository's hook run on this agent's tree, and locks taken where the host's retire does not
/// look, would guard nothing.
pub fn checkout_for(
    repo: &str,
    registered: Option<PathBuf>,
    here: Option<PathBuf>,
) -> Result<PathBuf> {
    if let Some(c) = registered {
        return Ok(c);
    }
    match here {
        Some(h) if crate::fleet_config::slug_of(&h).as_deref() == Some(repo) => Ok(h),
        Some(h) => bail!(
            "{} is not a checkout of {repo}, and {repo} is not connected (`agent-fleet repo add`)",
            h.display()
        ),
        None => bail!(
            "not in a checkout of {repo}, and {repo} is not connected (`agent-fleet repo add`)"
        ),
    }
}

/// What happens to the agent's pane before its tree is removed: nothing if the agent is not up;
/// closed if it is and herdr and the pane are both at hand; otherwise the retire must not go on —
/// removing a tree under a live agent is what this refuses. Err is the reason.
pub fn pane_step<'a>(
    up: bool,
    pane: Option<&'a str>,
    sock: Option<&'a Mux>,
) -> std::result::Result<Option<(&'a str, &'a Mux)>, String> {
    if !up {
        return Ok(None);
    }
    match (pane, sock) {
        (Some(p), Some(s)) => Ok(Some((p, s))),
        (None, _) => Err("the agent is up and its spawn records no pane".into()),
        (_, None) => {
            Err("the agent is up and there is no herdr here (HERDR_SOCKET_PATH unset)".into())
        }
    }
}

/// Where `stash` writes: fleet.toml's `retire_patches` (absolute, or `~/…` under `home`), else
/// `retired-patches` in the instance's data dir.
pub fn patches_dir(configured: Option<&str>, home: Option<&Path>, data: &Path) -> Result<PathBuf> {
    match configured {
        None => Ok(data.join("retired-patches")),
        Some(p) => match p.strip_prefix("~/") {
            Some(rest) => Ok(home
                .context("retire_patches starts with ~/ and there is no home dir")?
                .join(rest)),
            None if Path::new(p).is_absolute() => Ok(PathBuf::from(p)),
            None => bail!("retire_patches must be absolute or start with ~/: {p:?}"),
        },
    }
}

/// What a retire needs besides the tree: the checkout whose `retire` hook runs, the hook, the
/// base ref, where stash writes, the agent caches to take, and the command a refusal tells its
/// reader to run.
pub struct Plan<'a> {
    pub checkout: &'a Path,
    /// fleet.toml's `retire` hook; None: `git worktree remove` (`run_hook`).
    pub script: Option<&'a str>,
    /// The tree is another repository's (`judged_by`): its hook was set aside, so the containers
    /// it might have judged are looked at.
    pub unhooked: Option<&'a containers::Looks>,
    pub base: &'a str,
    pub patches: &'a Path,
    pub decide_cmd: &'a str,
    /// The agent's cache dirs to take with the tree: only those it alone is proven to own
    /// (`cache::owned_by`), each removed only when no process has it open.
    pub cache: &'a [PathBuf],
    /// The agent's own extra linked worktrees (`extras`), taken after the tree with the same
    /// guards: dirt stops the retire in `assess`; a holder or unpushed commits keep that one.
    pub extra: &'a [PathBuf],
    /// `Extras::kept`: named in the answer beside the extra trees that stayed.
    pub unproven: &'a [String],
    /// Whether the HEAD of a tree is in a merged PR (`merged_head`): commits on no remote keep
    /// an extra tree unless it is.
    pub merged: &'a MergedHead<'a>,
    /// The tree is a reviewer's (`State::reviewer_record`): it changes nothing, so a submodule whose HEAD
    /// its remote advertises (a PR head under `refs/pull/`) holds no work.
    pub reviewer: bool,
    /// The tree is the retiring agent's own, neither run in place nor borrowed: detached on a
    /// head that is pushed or merged, it may go (`detached_tree`).
    pub own: bool,
    /// `[retire] transcripts = "delete"` leftovers of a claude agent (`transcripts::for_agent`):
    /// the exact `<root>/<enc>` folders — the projects dir's transcript folder and the
    /// per-uid scratch dir — each removed after the tree is gone, and only while no path the
    /// name could encode still exists.
    pub transcripts: &'a [PathBuf],
    /// The agent's own Devin sessions (`devin::sessions_for`), deleted once it retired.
    pub devin: &'a [String],
    /// Keeps or other outside proof a process stop must honor. `None` disables the stop:
    /// use it only where no stop may happen.
    pub protect: Option<Box<crate::scan::Protect<'a>>>,
    /// The agent being retired: a test daemon whose data dir is in its fleet scratch
    /// (`kill::scratch_grounds`) is its own leak, as one in the tree is (#891).
    pub agent: Option<&'a str>,
}

/// `merged_head` as a retire asks it: of a tree and its HEAD.
pub type MergedHead<'m> = dyn Fn(&Path, &str) -> bool + Sync + 'm;

/// No PR is known merged: unpushed commits keep an extra tree.
pub fn none_merged(_: &Path, _: &str) -> bool {
    false
}

/// A retire's stop-time protection read. When an agent itself retires, its own keeps end with
/// the retire, so only another agent's proof vetoes a signal; a tree cleanup that retires no
/// agent passes `None`, and every keep vetoes.
pub(crate) fn protect_for<'a>(
    state: &'a crate::state::State,
    host: &'a str,
    retiring: Option<&'a str>,
) -> Box<crate::scan::Protect<'a>> {
    let retiring = retiring.unwrap_or("");
    Box::new(move |table, pid| {
        crate::scan::keep_protected_except(state, table, host, pid, chrono::Utc::now(), retiring)
    })
}

/// What `extras` found under an agent's name.
#[derive(Debug, Default)]
pub struct Extras {
    /// Proven the fleet's: each goes under `take_extra`'s guards.
    pub take: Vec<PathBuf>,
    /// Unproven: each stays, as `<path> (<why>)` for the answer.
    pub kept: Vec<String>,
}

/// The agent's own extra linked worktrees, beside the tree its spawn made (`own`): each linked
/// worktree of any of `clones` (every clone of the repository the host knows, `clones`) whose
/// directory name `cache::tree_owner` gives to `agent` (`<name>-check`, `<cache>/<name>-gates`,
/// `<repo>-check-<name>`, `/tmp/<compact name>-check-<sha>`), that no spawn records as an agent's
/// tree and that is proven the fleet's (`sweep::fleet_made`): the name alone is not. In a
/// repository nobody connected only the record of its making is (`Ground::keeps`, #3065).
/// Nothing while a respawn under the id is in flight.
pub fn extras(s: &crate::state::State, clones: &[PathBuf], own: &str, agent: &str) -> Extras {
    let mut out = Extras::default();
    if crate::cache::name_of(agent).is_none() || crate::cache::respawning(s, agent) {
        return out;
    }
    let own = crate::scan::real(own);
    let recorded: std::collections::HashSet<String> = s
        .spawns
        .values()
        .filter_map(|sp| sp.result()?.worktree.as_deref())
        .map(crate::scan::real)
        .collect();
    let mains: Vec<String> = clones
        .iter()
        .map(|c| crate::scan::real(&c.to_string_lossy()))
        .collect();
    let now = chrono::Utc::now();
    let mut seen = std::collections::HashSet::new();
    let ground = std::cell::OnceCell::new();
    for c in clones {
        let Some(list) = git(c, &["worktree", "list", "--porcelain"]) else {
            continue;
        };
        for (p, _, _) in crate::scan::parse_worktrees(&list) {
            let r = crate::scan::real(&p);
            if r == own || mains.contains(&r) || recorded.contains(&r) {
                continue;
            }
            let mine = Path::new(&p)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|d| crate::cache::tree_owner(s, d).as_deref() == Some(agent));
            // Another agent's marked tree is that agent's to name, and a gone one is nothing.
            if !mine
                || crate::scan::marked_agent(&p).is_some_and(|m| m != agent)
                || !Path::new(&r).exists()
                || !seen.insert(r.clone())
            {
                continue;
            }
            if !crate::sweep::fleet_made(s, agent, &r, now) {
                let why = crate::sweep::unproven_why(Path::new(&r));
                out.kept.push(format!("{p} ({why})"));
            } else if let Some(why) = ground.get_or_init(crate::connected::Ground::here).keeps(&r) {
                out.kept.push(format!("{p} ({})", why.reason()));
            } else {
                out.take.push(PathBuf::from(p));
            }
        }
    }
    out
}

/// Every clone of `checkout`'s repository this host knows: the checkout itself, then each main
/// checkout the host's worktree reports name on `host` (a second clone a gate ran in) whose
/// `origin` is the same repository.
pub fn clones(s: &crate::state::State, host: &str, checkout: &Path) -> Vec<PathBuf> {
    let slug = crate::fleet_config::slug_of(checkout);
    let mut out = vec![checkout.to_path_buf()];
    let known: std::collections::BTreeSet<&str> = s
        .worktrees
        .values()
        .filter(|w| w.state.host == host)
        .map(|w| w.state.repo.as_str())
        .collect();
    for repo in known {
        let p = PathBuf::from(repo);
        if crate::scan::real(repo) != crate::scan::real(&checkout.to_string_lossy())
            && p.exists()
            && slug.is_some()
            && crate::fleet_config::slug_of(&p) == slug
        {
            out.push(p);
        }
    }
    out
}

/// A `trees.requested` on this host: take `agent`'s trees in `clones` (`extras`) with
/// `take_extra`'s guards, deciding no dirt, and say what went and what stayed (a tree in use
/// names its pids; nothing is killed).
pub async fn sweep(
    s: &crate::state::State,
    clones: &[PathBuf],
    agent: &str,
    merged: &MergedHead<'_>,
) -> (bool, String) {
    let Some(first) = clones.first() else {
        return (false, "no clone of the repository here".into());
    };
    // A clone git cannot list proves nothing gone: say so, never "none here".
    let blind: Vec<String> = clones
        .iter()
        .filter(|c| git(c, &["worktree", "list", "--porcelain"]).is_none())
        .map(|c| format!("{} (git could not list its worktrees)", c.display()))
        .collect();
    let found = extras(s, clones, "", agent);
    let ok = blind.is_empty();
    let unread = if ok {
        String::new()
    } else {
        format!("; not looked at: {}", blind.join(", "))
    };
    if found.take.is_empty() && found.kept.is_empty() {
        return (ok, format!("none of its trees here{unread}"));
    }
    let patches = PathBuf::new(); // unused: no decision is made here
    let plan = Plan {
        checkout: first,
        base: "origin/main",
        script: None,
        unhooked: None,
        patches: &patches,
        decide_cmd: "",
        cache: &[],
        extra: &found.take,
        unproven: &found.kept,
        merged,
        reviewer: false,
        own: false,
        transcripts: &[],
        devin: &[],
        protect: None,
        agent: Some(agent),
    };
    let mut clean = Clean::default();
    for x in &found.take {
        match take_extra(&plan, x, None, false).await {
            Ok((size, repo, _)) => {
                if clean.on_disk(x, size.disk) {
                    clean.extra_freed += size.disk;
                    clean.extra_measured += size.measured();
                    clean.cleared.tree_freed(repo.as_deref(), &size);
                }
                clean.extra_taken.push(x.display().to_string());
            }
            Err(left) => (clean.extra_left).push(format!("{} ({})", x.display(), left.why)),
        }
    }
    clean.extra_left.extend(found.kept.iter().cloned());
    (ok, format!("{}{unread}", clean.text()))
}

/// The main checkout of the repository a linked worktree belongs to.
pub(crate) fn main_of(tree: &Path) -> Option<PathBuf> {
    let common = git(
        tree,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common = PathBuf::from(common.trim());
    (common.file_name()? == ".git").then(|| common.parent().map(Path::to_path_buf))?
}

/// The repository `tree` is a linked worktree of, by its main checkout's directory name, as
/// `disk.freed` names it; None for a clone of its own or a directory git does not read.
pub(crate) fn repo_name(tree: &Path) -> Option<String> {
    let main = main_of(tree)?;
    if main.canonicalize().ok()? == tree.canonicalize().ok()? {
        return None;
    }
    Some(main.file_name()?.to_str()?.to_string())
}

/// Why an extra tree stays, and whether the agent's lead has to hear it: unsaved work that no
/// patch holds (#2567).
#[derive(Debug)]
struct Left {
    why: String,
    lead: bool,
}

impl Left {
    fn work(why: impl std::fmt::Display) -> Self {
        Left {
            why: why.to_string(),
            lead: true,
        }
    }
}

impl From<String> for Left {
    fn from(why: String) -> Self {
        Left { why, lead: false }
    }
}

impl From<&str> for Left {
    fn from(why: &str) -> Self {
        why.to_string().into()
    }
}

/// The last look at an extra tree before it goes by force: what was written since it was saved
/// (`first`) is saved too, and in one that held nothing (`clean`) a change keeps it.
fn last_look(
    plan: &Plan<'_>,
    x: &Path,
    name: &str,
    first: Option<&Saved>,
    clean: bool,
    decide: Option<Decide>,
) -> std::result::Result<Option<Saved>, Left> {
    let now = changes(x, plan.base, &branch_of(x), plan.reviewer).map_err(|e| format!("{e:#}"))?;
    if clean {
        if !now.is_empty() {
            return Err(Left::work(format!(
                "{}s written while it was looked at",
                crate::sweep::Phrase::Uncommitted
            )));
        }
        hidden_refuses(x).map_err(|why| why.to_string())?;
    }
    match first {
        Some(first) => {
            saved_since(plan, x, name, first, decide, now).map_err(|e| Left::work(format!("{e:#}")))
        }
        None => Ok(None),
    }
}

/// Take one extra tree: Ok(what it freed, its repository, what was saved of it), Err(why it stays). A process inside, commits on no
/// remote (unless HEAD is in a merged PR), dirt written since `assess` without a decision, or
/// a submodule with work keep it. `git worktree remove --force` takes its record too: never a bare delete.
async fn take_extra(
    plan: &Plan<'_>,
    x: &Path,
    decide: Option<Decide>,
    name_ignored: bool,
) -> std::result::Result<(crate::tmpdir::Sizes, Option<String>, Option<String>), Left> {
    if !x.exists() {
        return Ok((Default::default(), None, None));
    }
    let probe = crate::scan::open_in(x).await?;
    if !probe.holders.is_empty() {
        let pids: Vec<String> = probe.holders.iter().map(u32::to_string).collect();
        return Err(format!("in use by pid {}", pids.join(" ")).into());
    }
    let head = git(x, &["rev-parse", "HEAD"]).ok_or("git could not read its HEAD")?;
    let ahead = git(x, &["rev-list", "--count", "HEAD", "--not", "--remotes"])
        .ok_or("git could not count its unpushed commits")?;
    let ahead = ahead.trim();
    if ahead != "0" && !(plan.merged)(x, head.trim()) {
        let s = if ahead == "1" { "" } else { "s" };
        return Err(format!("{ahead} commit{s} {}", crate::sweep::Phrase::NoRemote).into());
    }
    let found =
        changes(x, plan.base, &branch_of(x), plan.reviewer).map_err(|e| format!("{e:#}"))?;
    let mut saved = None;
    let mut first = None;
    let name = x.file_name().unwrap_or_default().to_string_lossy();
    if !found.is_empty() {
        match decide {
            None | Some(Decide::Keep) => {
                return Err(format!("{}s", crate::sweep::Phrase::Uncommitted).into());
            }
            Some(Decide::Stash | Decide::Save | Decide::Sweep) => {
                savable(plan, x, &found, decide).map_err(Left::work)?;
                let patch = save_patch(x, plan.patches, &name, &found)
                    .map_err(|e| Left::work(format!("{e:#}")))?;
                saved = Some(format!("changes stashed in {patch}"));
                first = Some(patch);
            }
            Some(Decide::Delete) => {
                saved = save_hidden(x, plan.patches, &name)
                    .map_err(|e| format!("{e:#}"))?
                    .map(|(patch, files)| crate::hidden::saved(&files, &patch));
            }
        }
    }
    if submodules_pushed(x, plan.reviewer) == Some(false) {
        return Err(format!(
            "a submodule with uncommitted or {} work",
            crate::sweep::Phrase::Unpushed
        )
        .into());
    }
    // `--force` below deletes every repository inside the tree, however laid out (#520).
    repos_pushed(x, plan.reviewer).map_err(|why| why.to_string())?;
    let size = crate::tmpdir::sizes(x);
    let repo = repo_name(x);
    let p = x.to_string_lossy();
    // Its own repository's: the tree may be a second clone's.
    let main = main_of(x).unwrap_or_else(|| plan.checkout.to_path_buf());
    if let Some(why) = crate::sweep::before_fleet(&p) {
        return Err(why.to_string().into());
    }
    if name_ignored && let Some(line) = crate::sweep::proof::ignored_going(x, &main) {
        saved = Some(saved.map_or(line.clone(), |s| format!("{s}; {line}")));
    }
    // After all that takes time: what follows goes by force.
    if let Some(later) = last_look(plan, x, &name, first.as_ref(), found.is_empty(), decide)? {
        let later = format!("written after the stash, saved in {later}");
        saved = Some(saved.map_or(later.clone(), |s| format!("{s}; {later}")));
    }
    let _lock = crate::treelock::lift(x);
    git(&main, &["worktree", "remove", "--force", &p])
        .ok_or("`git worktree remove --force` refused it")?;
    Ok((size, repo, saved))
}

/// Writes what only `tree`'s own reflog holds to a bundle, before the retire judges it. Where
/// that fails, the judging refuses as before.
fn keep_reflog(tree: &Path, data_dir: &Path, agent: &str) {
    match kept::keep(tree, data_dir, agent) {
        Ok(Some(to)) => eprintln!(
            "agent-fleet: retire: the commits only the reflog of {} held are in {}",
            tree.display(),
            to.display()
        ),
        Ok(None) => {}
        Err(why) => eprintln!(
            "agent-fleet: retire: the reflog commits of {} are not kept: {why}",
            tree.display()
        ),
    }
}

/// Under the locks, before anything irreversible: may this retire go on?
#[derive(Debug, PartialEq, Eq)]
pub enum Ready {
    Go,
    Gone,
    Kept,
    Refused(Keep),
}

pub(crate) fn branch_of(tree: &Path) -> String {
    git(tree, &["symbolic-ref", "-q", "--short", "HEAD"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// The tree's real changes. A tree with its own `.git` is a worktree and is read, and one git
/// cannot read is an Err; a directory without one holds no git work, and the hook alone decides it.
fn read(plan: &Plan<'_>, tree: &Path) -> Result<Vec<Change>> {
    if tree.join(".git").exists() {
        // A `retire` key's hook judges its own trees; `git worktree remove` keeps only what a
        // branch holds, and so does a script found by its place.
        // So does the `hook` of the TUI `x` and `dev clean` (#2027).
        if plan
            .script
            .is_none_or(|s| s == REPO_RETIRE || s == CALLER_HOOK)
            && git(
                tree,
                &[
                    "rev-list",
                    "--count",
                    "HEAD",
                    "--not",
                    "--branches",
                    "--remotes",
                ],
            )
            .is_some_and(|n| n.trim() != "0")
            // #2830, #2838: but not a proved one of the agent's own, whose commits are its
            // pull request's.
            && !proved_detached(plan, tree)
        {
            // #2882: a saved HEAD is not what a person has to decide about: its files are.
            let head = git(tree, &["rev-parse", "HEAD"]).unwrap_or_default();
            let own = changes(tree, plan.base, "", plan.reviewer)?;
            if !own.is_empty() && (plan.merged)(tree, head.trim()) {
                let n = own.len();
                let s = if n == 1 { "" } else { "s" };
                let files: Vec<&str> = own.iter().take(5).map(|c| c.path.as_str()).collect();
                let more = if n > 5 { ", ..." } else { "" };
                return Err(Keep::work(format!(
                    "{} has {n} uncommitted change{s}: {}{more}; commit and push what you need, \
                     and discard the rest",
                    tree.display(),
                    files.join(", ")
                ))
                .into());
            }
            return Err(Keep::work(format!(
                "{} has commits {} (a detached HEAD or a rebase in progress), which `git worktree remove` would lose; {}",
                tree.display(),
                Phrase::NoBranch,
                way_out(tree)
            ))
            .into());
        }
        changes(tree, plan.base, &branch_of(tree), plan.reviewer)
    } else {
        Ok(vec![])
    }
}

/// What ends a refusal over commits on no branch for every way a retire is asked (#2882): a local
/// branch alone would be refused next as on no remote.
fn way_out(tree: &Path) -> &'static str {
    match git(tree, &["remote"]) {
        Some(remotes) if remotes.trim().is_empty() => {
            "merge them into the branch of the main checkout"
        }
        _ => "put them on a branch and push it",
    }
}

/// [`detached_tree`] for `read`, of a reviewer's tree or the retiring agent's own.
fn proved_detached(plan: &Plan<'_>, tree: &Path) -> bool {
    let heads = |t: &Path| merged_heads(t, ONE_RETIRE);
    let holder = match (plan.reviewer, plan.own) {
        (true, _) => Holder::Reviewer,
        (false, true) => Holder::Implementer(&heads),
        (false, false) => return false,
    };
    detached_tree(tree, &|_| Some(false), plan.merged, holder).is_ok()
}

/// The panes a retire closes, as `clear_to_close` reads them.
struct Closing<'a> {
    state: &'a crate::state::State,
    host: &'a str,
    /// The retiring agent, and any replaced one whose pane goes with it.
    agents: Vec<&'a str>,
    panes: Vec<&'a str>,
    sock: Option<&'a Mux>,
    /// A rule asked: a bare idle shell pane beside the agent's goes with it.
    rule: bool,
}

fn table_or_why(
    procs: Option<crate::scan::Procs>,
) -> std::result::Result<crate::scan::Procs, String> {
    procs
        .filter(|p| p.0.contains_key(&std::process::id()))
        .ok_or_else(|| "the process table cannot be read; nothing closed or removed".into())
}

/// The `dev up` services of `wt` that this retire stops with the tree (#2014): proven by the
/// tree's own dev state (`dev::provable`), with no member somebody keeps and none this
/// process runs under. With no `protect` rule a retire stops nothing.
pub(crate) fn own_services(
    protect: Option<&crate::scan::Protect<'_>>,
    wt: &str,
) -> Vec<crate::dev::Provable> {
    let Some(protect) = protect else {
        return Vec::new();
    };
    let procs = crate::scan::Procs::read();
    let me = crate::scan::lineage(&procs, std::process::id());
    let mut out = crate::dev::provable(Path::new(wt), &procs);
    out.retain(|s| !s.pids.iter().any(|p| me.contains(p) || protect(&procs, *p)));
    out
}

/// Stops `services` and says which in `clean`.
async fn stop_services(wt: &str, services: &[crate::dev::Provable], clean: &mut Clean) {
    if services.is_empty() {
        return;
    }
    let names = services.iter().map(|s| s.name.clone()).collect();
    let line = match crate::dev::stop_services(Path::new(wt), names).await {
        Ok(s) if s.is_empty() => return,
        Ok(s) => format!("stopped dev services: {}", s.join(", ")),
        Err(e) => format!("dev services not stopped: {e:#}"),
    };
    if !clean.stopped.is_empty() {
        clean.stopped += "; ";
    }
    clean.stopped += &line;
}

/// What a refusal over processes adds for a tree with `dev up` services on record.
fn dev_hint(wt: &str) -> &'static str {
    if crate::dev::has_services(Path::new(wt)) {
        "; `./dev down --release` there stops its dev services"
    } else {
        ""
    }
}

/// The processes in `wt` that `finish` may not stop and no `stop_detached` ends: all that a
/// pane's close must take with it, or the tree stays busy.
fn unstoppable_in(
    procs: &crate::scan::Procs,
    plan: &Plan<'_>,
    wt: &str,
    c: &Closing<'_>,
) -> BTreeSet<u32> {
    let dir = crate::scan::real(wt);
    let own = std::process::id();
    let mut left: BTreeSet<u32> = procs
        .0
        .iter()
        .filter(|(pid, p)| {
            **pid != own
                && !p.zombie
                && !p.deleted
                && p.cwd
                    .as_deref()
                    .is_some_and(|c| crate::scan::inside(c, &dir))
        })
        .map(|(&pid, _)| pid)
        .collect();
    let me = crate::scan::lineage(procs, own);
    if let Some(protect) = plan.protect.as_deref() {
        let (theirs, _) = crate::scan::occupants(procs, wt, &me);
        for l in theirs
            .into_iter()
            .chain(test_daemons(procs, wt, &me, plan.agent))
        {
            if !protect(procs, l.pid) {
                left.remove(&l.pid);
            }
        }
    }
    for agent in &c.agents {
        let attrib =
            crate::scan::Attrib::of(c.state, c.host, procs, Vec::new(), crate::scan::env_mark);
        let groups: BTreeSet<u32> = c
            .state
            .detached
            .values()
            .filter(|d| d.owns() && d.host == c.host && d.agent == *agent)
            .filter(|d| {
                crate::scan::env_mark(d.pid)
                    .and_then(|m| m.agent)
                    .as_deref()
                    == Some(*agent)
            })
            .map(|d| d.pid)
            .collect();
        let marked = crate::scan::attributed(procs, &attrib, agent, &me);
        let grouped = procs
            .0
            .iter()
            .filter(|(_, p)| p.pgid.is_some_and(|g| groups.contains(&g)))
            .map(|(&pid, _)| pid);
        for pid in marked.iter().map(|l| l.pid).chain(grouped) {
            let at = chrono::Utc::now();
            if !crate::scan::keep_protected_except(c.state, procs, c.host, pid, at, agent) {
                left.remove(&pid);
            }
        }
    }
    // A test stand-in proven the agent's own (#1801): `stop_detached` ends it.
    if !left.is_empty()
        && let Ok(names) = crate::kill::names()
    {
        let named = |p: u32| crate::kill::is_agent_program(&names, p);
        for agent in &c.agents {
            let base = crate::tmpdir::base();
            let owner = crate::standin::Owner::of(c.state, c.host, agent, base.as_deref());
            for tree in crate::standin::all(procs, &owner, &named) {
                for m in tree.members {
                    left.remove(&m.pid);
                }
            }
        }
    }
    left
}

/// A mux's panes: `pane.list` names every one, `agent.list` only where the mux has no
/// `pane.list`.
pub(crate) async fn pane_rows(mux: &Mux) -> Option<Vec<serde_json::Value>> {
    let (list, key) = match crate::mux::herdr_call(mux, "pane.list", serde_json::json!({})).await {
        Ok(l) => (l, "panes"),
        Err(_) => (
            crate::mux::herdr_call(mux, "agent.list", serde_json::json!({}))
                .await
                .ok()?,
            "agents",
        ),
    };
    list[key].as_array().cloned()
}

pub(crate) async fn shell_of(mux: &Mux, pane: &str) -> Option<u32> {
    let target = serde_json::json!({ "pane_id": pane });
    let info = crate::mux::herdr_call(mux, "pane.process_info", target)
        .await
        .ok()?;
    info["process_info"]["shell_pid"].as_u64().map(|p| p as u32)
}

/// Whether the pane's last line is a shell prompt with nothing after it. A prompt that ends
/// otherwise reads as typed text, and the pane stays.
async fn at_empty_prompt(mux: &Mux, pane: &str) -> bool {
    let params = serde_json::json!({ "pane_id": pane, "source": "visible" });
    let Ok(got) = crate::mux::herdr_call(mux, "pane.read", params).await else {
        return false;
    };
    got["read"]["text"].as_str().is_some_and(|text| {
        crate::program::screen::plain(text)
            .lines()
            .map(str::trim_end)
            .rfind(|l| !l.is_empty())
            .is_some_and(|l| l.ends_with(['$', '%', '#', '❯']))
    })
}

/// How long after a `worktree.create` went unanswered the mux may still make its tree.
pub(crate) const LATE_CREATE: chrono::Duration = chrono::Duration::minutes(10);

/// When the dead `agent` ended, as far as the log tells: its down, or the last its spawn
/// records say where that is later — an agent that never came up has no down, and the create
/// of a lost tree on `branch` may land `LATE_CREATE` after its answer (#1390). With neither,
/// the log has forgotten it, so it went down over `AWAY_KEPT` ago: that is the bound, never
/// the tree's birth.
pub(crate) fn ended_at(
    state: &crate::state::State,
    agent: &str,
    branch: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> chrono::DateTime<chrono::Utc> {
    let spawns = state
        .spawns
        .values()
        .filter(|s| s.request.agent == agent)
        .map(|s| {
            let last = s
                .answered()
                .or_else(|| s.start().map(|x| x.at))
                .unwrap_or(s.since);
            match branch.is_some_and(|b| s.lost_tree(b)) {
                true => last + LATE_CREATE,
                false => last,
            }
        });
    spawns
        .chain(state.agents.away_since(agent))
        .max()
        .unwrap_or(now - crate::presence::AWAY_KEPT)
}

/// Why the tree at `wt` is not the one its recorded `owners` had (#2795): it was made after the
/// last end of each and after its last spawn's answer, by `LATE_CREATE`'s grace. For an owner
/// with no end on record the path's `orphaned` is a bound too. `None`: it may be theirs, one of
/// them is up or due back, or the log has no bound at all. A birth that cannot be read is a why.
/// The tree's own marker is no record of a path: it lies in the git admin dir of the very tree
/// that stands there, and each of its writers marks only a tree born while the agent was up.
pub(crate) fn not_theirs(
    state: &crate::state::State,
    owners: &[String],
    wt: &str,
    orphaned: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<&'static str> {
    if owners
        .iter()
        .any(|o| state.agents.contains_key(o) || state.agents.returning(o))
        || crate::scan::marked_agent(wt).is_some_and(|a| owners.contains(&a))
    {
        return None;
    }
    let mut unended = owners.is_empty();
    let mut bound = None;
    for o in owners {
        let answered = state
            .spawns
            .values()
            .filter(|s| s.request.agent == *o)
            .map(|s| {
                let last = s.answered().or_else(|| s.start().map(|x| x.at));
                last.unwrap_or(s.since) + LATE_CREATE
            });
        let ended = state.agents.away_since(o);
        unended |= ended.is_none();
        bound = bound.max(answered.chain(ended).max());
    }
    if unended {
        bound = bound.max(orphaned);
    }
    let bound = bound?;
    match crate::sweep::made_at(wt) {
        None => Some("when it was made cannot be read"),
        Some(at) => (chrono::DateTime::<chrono::Utc>::from(at) > bound)
            .then_some("made after its recorded owner had ended"),
    }
}

/// The bare shells a down agent left standing in its own tree — herdr brings a pane back as one
/// after a restart — on the sweep's proof (#1955): no agent in the pane, the window the tree is
/// open in named for the owner or the tree, the shell idle, and nothing typed into it since the
/// agent ended (a time that cannot be told keeps it). Nothing for an agent that is up or due
/// back, or while anything cannot be read.
async fn dead_owner_panes(
    mux: &Mux,
    procs: &crate::scan::Procs,
    plan: &Plan<'_>,
    wt: &str,
    state: &crate::state::State,
    agent: &str,
) -> Vec<BarePane> {
    if state.agents.contains_key(agent) || state.agents.returning(agent) {
        return Vec::new();
    }
    let tree = crate::scan::real(wt);
    let stands = |p: &crate::platform::Proc| {
        p.cwd
            .as_deref()
            .is_some_and(|c| crate::scan::inside(c, &tree))
    };
    // No mux is asked unless a shell stands in the tree.
    if !procs
        .0
        .values()
        .any(|p| !p.zombie && crate::sweep::bare_shell(p) && stands(p))
    {
        return Vec::new();
    }
    let owners = vec![crate::agent_id::short(agent).to_string()];
    let Some((window, true)) = open_window(mux, plan.checkout, Path::new(wt), &owners).await else {
        return Vec::new();
    };
    let branch = branch_of(Path::new(wt));
    let branch = (!branch.is_empty()).then_some(branch.as_str());
    let ended = ended_at(state, agent, branch, chrono::Utc::now());
    let mut out = Vec::new();
    for r in pane_rows(mux).await.into_iter().flatten() {
        let bare = r["agent"].is_null() && r["workspace_id"].as_str() == Some(&window);
        let Some(pane) = r["pane_id"].as_str().filter(|_| bare) else {
            continue;
        };
        let Some(pid) = shell_of(mux, pane).await else {
            continue;
        };
        // Only a shell that stands in the tree holds it: a second pane may be elsewhere.
        if procs.0.get(&pid).is_some_and(&stands)
            && crate::sweep::idle_shell(procs, pid, &BTreeSet::from([pid]))
            && crate::sweep::untyped_since(crate::platform::terminal_input(pid), ended)
        {
            out.push(BarePane {
                pane: pane.to_string(),
                workspace: window.clone(),
                shell: pid,
                proof: Proof::Owned {
                    since: ended,
                    checkout: plan.checkout.to_path_buf(),
                    owners: owners.clone(),
                },
            });
        }
    }
    out
}

/// The bare panes that hold every process of `left`: each a pane no agent runs in, in the
/// workspace of a pane this retire closes, its shell idle (`sweep::idle_shell`, the sweep's
/// proof) and at an empty prompt. `None` when one process is anything else.
async fn bare_holders(
    mux: &Mux,
    procs: &crate::scan::Procs,
    left: &BTreeSet<u32>,
    closing: &[&str],
) -> Option<Vec<BarePane>> {
    let rows = pane_rows(mux).await?;
    let workspaces: BTreeSet<&str> = rows
        .iter()
        .filter(|r| r["pane_id"].as_str().is_some_and(|p| closing.contains(&p)))
        .filter_map(|r| r["workspace_id"].as_str())
        .filter(|w| !w.is_empty())
        .collect();
    let mut shells = std::collections::HashMap::new();
    for r in &rows {
        let tied = r["agent"].is_null()
            && r["workspace_id"]
                .as_str()
                .is_some_and(|w| workspaces.contains(w));
        let Some(pane) = r["pane_id"]
            .as_str()
            .filter(|p| tied && !closing.contains(p))
        else {
            continue;
        };
        if let Some(pid) = shell_of(mux, pane).await {
            let workspace = r["workspace_id"].as_str().unwrap_or_default();
            shells.insert(pid, (pane.to_string(), workspace.to_string()));
        }
    }
    let pids: BTreeSet<u32> = shells.keys().copied().collect();
    let mut out = Vec::new();
    for &pid in left {
        let (pane, workspace) = shells.get(&pid)?;
        if !crate::sweep::idle_shell(procs, pid, &pids) || !at_empty_prompt(mux, pane).await {
            return None;
        }
        out.push(BarePane {
            pane: pane.clone(),
            workspace: workspace.clone(),
            shell: pid,
            proof: Proof::EmptyPrompt,
        });
    }
    Some(out)
}

/// Before a give-up by path (#1830): closes the herdr panes whose idle shells run in `wt`, on
/// the sweep's proof (`sweep::idle_shell`, and nothing typed for `AWAY_KEPT`, or nothing ever
/// since the shell started). Such a shell
/// outside every pane, a tab of another terminal app, is not the fleet's to stop: it stays, and
/// is returned. Anything else in the tree closes nothing.
pub async fn close_idle_shells(
    mux: Option<&Mux>,
    wt: &str,
) -> std::result::Result<Vec<u32>, String> {
    let left = crate::scan::wait_free(Path::new(wt), Duration::ZERO).await;
    if left.is_empty() {
        return Ok(Vec::new());
    }
    let mux = mux.ok_or_else(|| format!("{wt} has processes in it: run this in a herdr pane"))?;
    let procs = table_or_why(crate::scan::table_wait().await)?;
    let rows = pane_rows(mux)
        .await
        .ok_or_else(|| "herdr did not list its panes".to_string())?;
    let (mut bare, mut taken) = (std::collections::HashMap::new(), BTreeSet::new());
    for r in &rows {
        let Some(pane) = r["pane_id"].as_str() else {
            continue;
        };
        if let Some(pid) = shell_of(mux, pane).await {
            if r["agent"].is_null() {
                let workspace = r["workspace_id"].as_str().unwrap_or_default();
                bare.insert(pid, (pane.to_string(), workspace.to_string()));
            } else {
                taken.insert(pid);
            }
        }
    }
    let untouched = chrono::Utc::now() - crate::presence::AWAY_KEPT;
    let fleet = crate::scan::fleet_pids(&procs);
    let (mut panes, mut outside) = (Vec::new(), Vec::new());
    for pid in left {
        let lineage = crate::scan::lineage(&procs, pid);
        let in_agents = lineage.iter().any(|a| taken.contains(a));
        let alone = BTreeSet::from([pid]);
        if in_agents || !crate::sweep::idle_shell(&procs, pid, &alone) {
            return Err(format!(
                "{wt} has a process in it that is no idle shell (pid {pid})"
            ));
        }
        let typed = crate::platform::terminal_input(pid);
        let started = procs.0.get(&pid).and_then(|p| p.started);
        if !crate::sweep::untyped_since(typed, untouched)
            && !started.is_some_and(|at| crate::sweep::untyped_since(typed, at))
        {
            return Err(format!(
                "{wt} has a shell in it that something was typed into within a day (pid {pid})"
            ));
        }
        match bare.get(&pid) {
            // Both tests above as one time: nothing typed since the later of the two.
            Some((pane, workspace)) => panes.push(BarePane {
                pane: pane.clone(),
                workspace: workspace.clone(),
                shell: pid,
                proof: Proof::Untyped(started.map_or(untouched, |at| at.max(untouched))),
            }),
            // Under a multiplexer or a pane's shell, it is in a pane after all.
            None if lineage
                .iter()
                .any(|a| fleet.contains(a) || bare.contains_key(a)) =>
            {
                return Err(format!(
                    "{wt} has a shell in it in a pane this herdr does not list (pid {pid})"
                ));
            }
            None => outside.push(pid),
        }
    }
    close_bare(&panes, Some(mux), wt, None)
        .await
        .map_err(|e| format!("{e:#}"))?;
    Ok(outside)
}

/// What `run_hook`'s `git worktree remove` would refuse on, as far as it can be read while the
/// agent is still up.
fn removal_refuses(wt: &str, reviewer: bool) -> Option<String> {
    let tree = Path::new(wt);
    if !tree.join(".git").exists() {
        return None;
    }
    let locked = git(
        tree,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "locked",
        ],
    );
    if locked.is_some_and(|l| Path::new(l.trim()).exists()) && !crate::treelock::ours(tree) {
        return Some(format!("{wt} is a locked worktree (`git worktree unlock`)"));
    }
    work_refuses(tree, reviewer)
}

/// The repositories inside `tree` that hold work removing it would delete, whoever removes it: a
/// `retire` script is not asked about them.
fn work_refuses(tree: &Path, reviewer: bool) -> Option<String> {
    if !tree.join(".git").exists() {
        return None;
    }
    let wt = tree.display();
    if let Err(why) = repos_pushed(tree, reviewer) {
        return Some(format!("removing {wt} would delete work in it: {why}"));
    }
    (submodules_pushed(tree, reviewer) == Some(false))
        .then(|| format!("{wt} has a submodule with work removing it would delete"))
}

/// Who stands in `wt`, for a `retire` script (#1929, #2027): an agent, or a shell somebody
/// sits in. Not the tree's own services, which the script is there to stop; not this process's
/// line, nor what is under `closing`, the shells of the panes this retire closes.
fn stands_in(procs: &crate::scan::Procs, wt: &str, closing: &BTreeSet<u32>) -> Option<String> {
    let dir = crate::scan::real(wt);
    let me = crate::scan::lineage(procs, std::process::id());
    let goes: BTreeSet<u32> = closing.iter().flat_map(|&s| procs.tree(s)).collect();
    procs.0.iter().find_map(|(pid, p)| {
        let inside = !p.zombie
            && !p.deleted
            && p.cwd
                .as_deref()
                .is_some_and(|c| crate::scan::inside(c, &dir));
        if !inside || me.contains(pid) || goes.contains(pid) {
            return None;
        }
        let who = match crate::program::Program::of_process(&p.name) {
            Some(_) => "another agent",
            None if crate::sweep::bare_shell(p) => "a shell",
            None => return None,
        };
        Some(format!("{who} stands in {wt}: {} (pid {pid})", p.name))
    })
}

/// Reads who is in the tree before any pane closes (#1444). Ok: the bare panes to close with
/// the agent's, usually none. Err: someone stays in the tree after the close, so nothing
/// closes. A tree with a `retire` hook is the hook's to judge.
async fn clear_to_close(
    plan: &Plan<'_>,
    wt: &str,
    c: &Closing<'_>,
) -> std::result::Result<Vec<BarePane>, String> {
    if let Some(looks) = plan.unhooked
        && let Err(why) = looks.look(Path::new(wt)).await
    {
        return Err(format!("{why}; nothing closed or removed"));
    }
    let refused = match plan.script {
        Some(REPO_RETIRE) => script_refuses(plan.checkout, plan.script)
            .or_else(|| removal_refuses(wt, plan.reviewer)),
        Some(_) => work_refuses(Path::new(wt), plan.reviewer),
        None => removal_refuses(wt, plan.reviewer),
    };
    if plan.script.is_some() && refused.is_none() {
        let procs = table_or_why(crate::scan::table_wait().await)?;
        let mut closing = BTreeSet::new();
        if let Some(mux) = c.sock {
            for pane in &c.panes {
                closing.extend(shell_of(mux, pane).await);
            }
        }
        if let Some(why) = stands_in(&procs, wt, &closing) {
            return Err(format!("{why}; nothing closed or removed"));
        }
    }
    if plan.script.is_some() {
        return match refused {
            Some(why) => Err(format!("{why}; nothing closed or removed")),
            None => Ok(Vec::new()),
        };
    }
    if let Some(why) = refused {
        return Err(format!("{why}; nothing closed or removed"));
    }
    let end = tokio::time::Instant::now() + linger();
    loop {
        let procs = table_or_why(crate::scan::table_wait().await)?;
        let mut left = unstoppable_in(&procs, plan, wt, c);
        let dead = match (c.sock, c.agents.first()) {
            (Some(mux), Some(agent)) => {
                dead_owner_panes(mux, &procs, plan, wt, c.state, agent).await
            }
            _ => Vec::new(),
        };
        for p in &dead {
            left.remove(&p.shell);
        }
        // `finish` stops these, after every check (#2014).
        for s in own_services(plan.protect.as_deref(), wt) {
            left.retain(|p| !s.pids.contains(p));
        }
        if let Some(mux) = c.sock
            && !left.is_empty()
        {
            for pane in &c.panes {
                if let Some(shell) = shell_of(mux, pane).await {
                    for pid in procs.tree(shell) {
                        left.remove(&pid);
                    }
                }
            }
            if c.rule
                && !left.is_empty()
                && let Some(mut panes) = bare_holders(mux, &procs, &left, &c.panes).await
            {
                panes.extend(dead);
                return Ok(panes);
            }
        }
        if left.is_empty() {
            return Ok(dead);
        }
        // A short-lived one (a status line, a scan's `git`) is gone by the next look.
        if tokio::time::Instant::now() >= end {
            let who: Vec<String> = left
                .iter()
                .filter_map(|p| Some(format!("{} (pid {p})", procs.0.get(p)?.name)))
                .collect();
            return Err(format!(
                "{wt} has processes in it that closing the agent's pane does not end: {}; no `retire` hook judges them; nothing closed or removed{}",
                who.join(", "),
                dev_hint(wt)
            ));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Why changes were not saved by `step`. The sweep's word on work that stays is the same whichever
/// look met it: another text would be told again.
fn not_stashed(e: &anyhow::Error, decide: Option<Decide>, step: &str) -> Keep {
    let why = Keep::of_error(e);
    if decide == Some(Decide::Sweep) && why.class() == crate::sweep::Class::Work {
        return why;
    }
    why.within(step).then("; nothing removed")
}

/// Whether what `tree` holds may be saved as a patch, before one is written: asked before a pane
/// closes, and again at every save. `Err` is the whole refusal, by names alone.
fn savable(
    plan: &Plan<'_>,
    tree: &Path,
    found: &[Change],
    decide: Option<Decide>,
) -> std::result::Result<(), Keep> {
    if found.is_empty() || !matches!(decide, Some(Decide::Stash | Decide::Save | Decide::Sweep)) {
        return Ok(());
    }
    let n = found.len();
    let stays = format!(
        "{} stays with {n} {}{}: ",
        tree.display(),
        Phrase::Uncommitted,
        if n == 1 { "" } else { "s" }
    );
    if let Err(e) = cannot_carry(tree, found) {
        return Err(Keep::of_error(&e).within(&stays).then(&format!(
            "; nothing removed. Commit or undo it in the tree, or {} --decide=keep",
            plan.decide_cmd
        )));
    }
    match decide {
        Some(Decide::Stash) => return Ok(()),
        Some(Decide::Sweep) => return kept_for_secret(tree)?.map_or(Ok(()), Err),
        _ => {}
    }
    let main = main_of(tree).unwrap_or_else(|| plan.checkout.to_path_buf());
    let why = match for_a_lead(tree, &main) {
        Ok(None) => return Ok(()),
        Ok(Some(why)) => Keep::work(why),
        Err(e) => Keep::of_error(&e),
    };
    Err(why.within(&stays).then(&format!(
        "; nothing removed. The lead decides: {} --decide=stash|keep",
        plan.decide_cmd
    )))
}

/// Whether a retire of `wt` with `decide` goes on: real changes and no decision stop it here,
/// before a pane closes or a file moves.
pub fn assess(plan: &Plan<'_>, wt: &str, decide: Option<Decide>) -> Ready {
    let tree = Path::new(wt);
    if !tree.exists() {
        return Ready::Gone;
    }
    if decide == Some(Decide::Keep) {
        return Ready::Kept;
    }
    let found = match read(plan, tree) {
        Err(e) => return Ready::Refused(Keep::of_error(&e).then("; nothing removed")),
        Ok(f) => f,
    };
    if decide.is_some() {
        // A tree of its own beside it is judged alone, and stays alone (`take_extra`).
        return match savable(plan, tree, &found, decide) {
            Ok(()) => Ready::Go,
            Err(why) => Ready::Refused(why),
        };
    }
    // Every tree's dirt in one refusal, the extra trees' too: a `--decide` then covers only
    // what its reader was shown.
    let mut dirt = Vec::new();
    if !found.is_empty() {
        dirt.push(report(tree, &found, plan.decide_cmd));
    }
    for x in plan.extra.iter().filter(|x| x.exists()) {
        match changes(x, plan.base, &branch_of(x), plan.reviewer) {
            Err(e) => return Ready::Refused(Keep::of_error(&e).then("; nothing removed")),
            Ok(f) if !f.is_empty() => dirt.push(report(x, &f, plan.decide_cmd)),
            Ok(_) => {}
        }
    }
    if dirt.is_empty() {
        Ready::Go
    } else {
        Ready::Refused(Keep::work(dirt.join("\n")))
    }
}

/// What a retire did besides its outcome: the retiring agent's own leftovers it stopped and
/// the disk the tree freed. A kept or refused tree, or one already gone, reports neither.
#[derive(Debug, Default)]
pub struct Clean {
    /// `stop`'s line, e.g. "stopped 12 TERM, 34 KILL"; empty when nothing was stopped.
    pub stopped: String,
    /// The patch of what was written in the tree after its stash.
    pub stashed_later: Option<Saved>,
    /// The ignored files that went with the tree (`ignored_going`), by name.
    pub ignored: Option<String>,
    /// The patch of what `git status` did not show whoever said `delete`, and its files (#2960).
    pub hidden: Option<(PathBuf, Vec<String>)>,
    /// What a tree whose hook was set aside may leave (`containers::Looks::look`).
    pub unhooked: Option<String>,
    /// Bytes removing the tree freed: measured before, reported only once it is gone.
    pub freed: Option<u64>,
    /// Of `freed`, `cache_freed`, `extra_freed` and `transcripts_freed`, what was measured.
    pub measured: u64,
    pub cache_measured: u64,
    pub extra_measured: u64,
    pub transcripts_measured: u64,
    /// The tree that is still there after its removal answered success, and what it holds.
    pub left: Option<(String, Option<u64>)>,
    /// Bytes in agent-named cache dirs removed with the tree.
    pub cache_freed: u64,
    /// The removed tree's dev slot, when it could not be freed: a service still runs on it.
    pub slot: Option<String>,
    /// Cache dirs left behind and why (`in use`, or the removal error).
    pub cache_notes: Vec<String>,
    /// The agent's extra worktrees removed, and the bytes they held.
    pub extra_taken: Vec<String>,
    pub extra_freed: u64,
    /// Extra worktrees left, each `<path> (<why>)`.
    pub extra_left: Vec<String>,
    /// Those of `extra_left` that unsaved work keeps: the agent's lead is told.
    pub for_lead: Vec<(PathBuf, String)>,
    /// Bytes the agent's claude leftovers (`plan.transcripts`) held.
    pub transcripts_freed: u64,
    /// The bytes of the trees and caches above by repository and kind.
    pub cleared: Cleared,
    /// What went from folders that lie in memory (#2631): no disk came free with it, so none
    /// of it is in the freed sizes above, their measured ones or `cleared`.
    pub memory: u64,
}

/// One size of a retire's answer, as `freed` reads it back.
fn freed_said(bytes: u64, measured: u64) -> String {
    let size = crate::scan::bytes(bytes);
    format!("freed {size} {UNSHARED} {MEASURED}{measured}")
}

impl Clean {
    /// What the lead is told of a retire that took its tree and left another over unsaved work.
    fn lead_hears(&self) -> Option<String> {
        let left = self.for_lead.iter();
        let left: Vec<_> = left
            .map(|(x, why)| format!("{} ({why})", x.display()))
            .collect();
        (!left.is_empty()).then(|| format!("worktrees left: {}", left.join(", ")))
    }

    /// Whether removing `bytes` at `path` freed disk; else they are counted as memory.
    fn on_disk(&mut self, path: &Path, bytes: u64) -> bool {
        let disk = !crate::sweep::lies_in_memory(path);
        if !disk {
            self.memory += bytes;
        }
        disk
    }

    /// The one-line account, e.g. "stopped 12 TERM; freed 3.6 GB"; empty when it did neither.
    pub fn text(&self) -> String {
        let mut out = self.stopped.clone();
        if let Some(f) = &self.stashed_later {
            if !out.is_empty() {
                out += "; ";
            }
            out += &format!("written after the stash, saved in {f} (on this host)");
        }
        if let Some(line) = &self.ignored {
            if !out.is_empty() {
                out += "; ";
            }
            out += line;
        }
        if let Some((patch, files)) = &self.hidden {
            if !out.is_empty() {
                out += "; ";
            }
            out += &crate::hidden::saved(files, patch);
        }
        if let Some(b) = self.freed {
            if !out.is_empty() {
                out += "; ";
            }
            out += &freed_said(b, self.measured);
        }
        if let Some((path, held)) = &self.left {
            if !out.is_empty() {
                out += "; ";
            }
            out += &format!("tree still on disk after its removal: {path}");
            if let Some(b) = held {
                out += &format!(" ({})", crate::scan::bytes(*b));
            }
        }
        if let Some(line) = &self.slot {
            if !out.is_empty() {
                out += "; ";
            }
            out += line;
        }
        if let Some(line) = &self.unhooked {
            if !out.is_empty() {
                out += "; ";
            }
            out += line;
        }
        if self.cache_freed > 0 {
            if !out.is_empty() {
                out += "; ";
            }
            out += "cache ";
            out += &freed_said(self.cache_freed, self.cache_measured);
        }
        if !self.cache_notes.is_empty() {
            if !out.is_empty() {
                out += "; ";
            }
            out += &format!("cache left: {}", self.cache_notes.join(", "));
        }
        if !self.extra_taken.is_empty() {
            if !out.is_empty() {
                out += "; ";
            }
            out += &format!(
                "worktrees taken: {} ({})",
                self.extra_taken.join(", "),
                freed_said(self.extra_freed, self.extra_measured)
            );
        }
        if !self.extra_left.is_empty() {
            if !out.is_empty() {
                out += "; ";
            }
            out += &format!("worktrees left: {}", self.extra_left.join(", "));
        }
        if self.transcripts_freed > 0 {
            if !out.is_empty() {
                out += "; ";
            }
            out += "transcripts ";
            out += &freed_said(self.transcripts_freed, self.transcripts_measured);
        }
        if self.memory > 0 {
            if !out.is_empty() {
                out += "; ";
            }
            out += &format!("took {} of memory", crate::scan::bytes(self.memory));
        }
        out
    }
    /// Everything `text` says was freed, by repository and kind.
    pub fn all_cleared(&self) -> Cleared {
        let mut all = self.cleared.clone();
        all.add(None, crate::cleared::TRANSCRIPTS, self.transcripts_freed);
        all
    }
    /// Nothing stopped, measured, or left a note.
    pub fn empty(&self) -> bool {
        self.stopped.is_empty()
            && self.stashed_later.is_none()
            && self.ignored.is_none()
            && self.hidden.is_none()
            && self.freed.is_none()
            && self.left.is_none()
            && self.slot.is_none()
            && self.cache_freed == 0
            && self.cache_notes.is_empty()
            && self.extra_taken.is_empty()
            && self.extra_left.is_empty()
            && self.transcripts_freed == 0
            && self.memory == 0
    }
}

/// The sweep's retire of a dead agent's tree (#438): as `guarded`, but the proved shell
/// `panes` (bare restored shells — never a pane an agent runs in) are closed once the read
/// says Go, so the shells they held leave before `finish` looks. A refusal or a pane that
/// will not close leaves everything alone.
pub async fn guarded_panes(
    plan: &Plan<'_>,
    wt: &str,
    decide: Option<Decide>,
    wait: Duration,
    panes: &[BarePane],
    sock: &Mux,
    names: bare::PaneNames<'_>,
) -> Result<(Outcome, Clean)> {
    let tree = Path::new(wt);
    if !tree.exists() {
        return Ok((Outcome::Gone, Clean::default()));
    }
    let (_a, b) = locks(plan.checkout, tree, wait).await?;
    match assess(plan, wt, decide) {
        Ready::Gone => Ok((Outcome::Gone, Clean::default())),
        Ready::Kept => Ok((Outcome::Kept, Clean::default())),
        Ready::Refused(why) => Ok((Outcome::Refused(why), Clean::default())),
        Ready::Go => {
            if let Some(looks) = plan.unhooked
                && let Err(why) = looks.look(tree).await
            {
                return Ok((Outcome::Refused(why), Clean::default()));
            }
            close_bare(panes, Some(sock), wt, Some(names)).await?;
            finish_leaving(plan, wt, decide, &b, &[], true).await.with_context(|| {
                format!("the panes are closed but {wt} was not removed; retry with `agent-fleet retire --worktree {wt}`")
            })
        }
    }
}

/// After `assess` said Go (and the caller did what it does first, e.g. close the pane): reads
/// the tree again — the agent may have written since — stashes if told to, and runs the hook,
/// with `--decide=delete` when changes were accepted (the dirt, nothing else: the hook's own
/// guards still stand). `b` is the held repository lock the hook inherits.
pub async fn finish(
    plan: &Plan<'_>,
    wt: &str,
    decide: Option<Decide>,
    b: &Held,
) -> Result<(Outcome, Clean)> {
    finish_leaving(plan, wt, decide, b, &[], true).await
}

/// `finish`, with the pids in `leave` left alone. `name_ignored`: the answer names the ignored
/// files that went with a tree.
async fn finish_leaving(
    plan: &Plan<'_>,
    wt: &str,
    decide: Option<Decide>,
    b: &Held,
    leave: &[u32],
    name_ignored: bool,
) -> Result<(Outcome, Clean)> {
    let tree = Path::new(wt);
    if !tree.exists() {
        return Ok((Outcome::Gone, Clean::default()));
    }
    let found = match read(plan, tree) {
        Ok(f) => f,
        Err(e) => {
            return Ok((
                Outcome::Refused(Keep::of_error(&e).then("; nothing removed")),
                Clean::default(),
            ));
        }
    };
    // Before anything is stopped, and again after the look that let a pane close.
    let unhooked = match plan.unhooked {
        None => None,
        Some(looks) => match looks.look(tree).await {
            Ok(line) => Some(line),
            Err(why) => {
                return Ok((
                    Outcome::Refused(why.then("; nothing removed")),
                    Clean::default(),
                ));
            }
        },
    };
    let mut extra: Vec<&str> = vec![];
    let mut stashed = None;
    let name = match branch_of(tree) {
        b if b.is_empty() => {
            let dir = tree.file_name().unwrap_or_default();
            dir.to_string_lossy().into_owned()
        }
        b => b,
    };
    if !found.is_empty() {
        match decide {
            None => {
                return Ok((
                    Outcome::Refused(Keep::work(report(tree, &found, plan.decide_cmd))),
                    Clean::default(),
                ));
            }
            Some(Decide::Keep) => return Ok((Outcome::Kept, Clean::default())),
            Some(Decide::Stash | Decide::Save | Decide::Sweep) => {
                match savable(plan, tree, &found, decide)
                    .map_err(anyhow::Error::from)
                    .and_then(|()| save_patch(tree, plan.patches, &name, &found))
                {
                    Ok(saved) => stashed = Some(saved),
                    Err(e) => {
                        let why = not_stashed(&e, decide, &format!("could not stash {wt}: "));
                        return Ok((Outcome::Refused(why), Clean::default()));
                    }
                }
            }
            Some(Decide::Delete) => {}
        }
        extra.push("--decide=delete");
    }
    let mut clean = Clean::default();
    // A pane that just closed leaves its own hooks (a statusline script) running a second or
    // so; the repository's hook refuses a tree with processes in it. What stays past this wait
    // AND is proved the retiring agent's — reparented (its launcher gone) or parented into one
    // that is — is stopped now, TERM then KILL after a grace. Anything else stays: a cwd in
    // the tree alone never proves ownership (an ssh shell, an editor), and with no `retire`
    // hook to judge it, a refusal.
    // The tree's own dev services stay out of the leftover stop: they go through `dev`'s own
    // stop, once nothing else refuses (#2014). A `retire` script judges its tree first.
    let services = match plan.script {
        None => own_services(plan.protect.as_deref(), wt),
        Some(_) => Vec::new(),
    };
    let served: BTreeSet<u32> = services.iter().flat_map(|s| s.pids.clone()).collect();
    let mut left = crate::scan::wait_free(tree, linger()).await;
    left.retain(|pid| !leave.contains(pid));
    if !left.is_empty() {
        let mut stop_err = String::new();
        if let Some(protect) = plan.protect.as_deref()
            && let Some(procs) = crate::scan::table_wait().await
        {
            let me = crate::scan::lineage(&procs, std::process::id());
            let (own, _) = crate::scan::occupants(&procs, wt, &me);
            // A provable test daemon rooted in the tree — an `agent-fleet hub`/`host` on an
            // instance and data dir no registered instance owns — is the retiring tree's own
            // leak and is stopped with the leftovers; a registered instance's daemon stays
            // foreign and still refuses the retire (#840).
            let them: Vec<crate::scan::Leftover> = own
                .into_iter()
                .chain(test_daemons(&procs, wt, &me, plan.agent))
                .filter(|l| !leave.contains(&l.pid) && !served.contains(&l.pid))
                .collect();
            if !them.is_empty() {
                match crate::scan::stop_guarded(&them, wt, crate::scan::GRACE, protect).await {
                    Ok(line) => clean.stopped = line,
                    Err(e) => stop_err = e,
                }
            }
        }
        let mut left = crate::scan::wait_free(tree, linger()).await;
        left.retain(|pid| !leave.contains(pid) && !served.contains(pid));
        if plan.script.is_none() && !left.is_empty() {
            let mut note = match clean.text() {
                t if t.is_empty() => String::new(),
                t => format!("; {t} first"),
            };
            if !stop_err.is_empty() {
                note = format!("{note}; {stop_err}");
            }
            return Ok((
                Outcome::Refused(Keep::plain(format!(
                    "{wt} still has processes in it ({left:?}), and no `retire` hook judges them{note}; nothing removed{}",
                    dev_hint(wt)
                ))),
                clean,
            ));
        }
    }
    if !services.is_empty() {
        // What `git worktree remove` would refuse on, read before anything is stopped.
        if let Some(why) = removal_refuses(wt, plan.reviewer) {
            let why = Keep::work(format!("{why}; nothing removed"));
            return Ok((Outcome::Refused(why), clean));
        }
        stop_services(wt, &services, &mut clean).await;
        let mut left = crate::scan::wait_free(tree, linger()).await;
        left.retain(|pid| !leave.contains(pid));
        if !left.is_empty() {
            let why = format!(
                "{wt} still has processes in it ({left:?}) after its dev services; {}; nothing removed{}",
                clean.stopped,
                dev_hint(wt)
            );
            return Ok((Outcome::Refused(Keep::plain(why)), clean));
        }
    }
    // Before the last look: reading the files may take a while.
    let ignored = (name_ignored && tree.join(".git").exists())
        .then(|| main_of(tree).unwrap_or_else(|| plan.checkout.to_path_buf()))
        .and_then(|main| crate::sweep::proof::ignored_going(tree, &main));
    // Read again now the last process ended: one may have written after the stash, and the
    // hook is told to delete what is uncommitted (#2851).
    if let Some(first) = &stashed {
        match read(plan, tree).and_then(|now| saved_since(plan, tree, &name, first, decide, now)) {
            Ok(later) => clean.stashed_later = later,
            Err(e) => {
                let step = format!(
                    "could not stash what {wt} holds since {} was written: ",
                    first.file.display()
                );
                return Ok((Outcome::Refused(not_stashed(&e, decide, &step)), clean));
            }
        }
    }
    if !found.is_empty() && decide == Some(Decide::Delete) {
        match save_hidden(tree, plan.patches, &name) {
            Ok(saved) => clean.hidden = saved,
            Err(e) => {
                let step = format!("could not save what `git status` does not show in {wt}: ");
                let why = Keep::of_error(&e).within(&step);
                return Ok((Outcome::Refused(why.then("; nothing removed")), clean));
            }
        }
    }
    let before = crate::scan::freeable_wait(tree).await;
    let repo = repo_name(tree);
    // The dev claim is keyed by the real path, which a gone tree no longer resolves to.
    let real = crate::scan::real(wt);
    run_hook(
        plan.checkout,
        wt,
        plan.script,
        &extra,
        b,
        plan.reviewer,
        leave,
    )
    .await?;
    // A `retire` hook can answer success and leave the tree (#1343): only a tree that is gone
    // freed anything.
    match tree.try_exists() {
        Ok(false) => {
            clean.unhooked = unhooked;
            clean.ignored = ignored;
            let disk = before.filter(|s| clean.on_disk(tree, s.disk));
            clean.freed = disk.map(|s| s.disk);
            clean.measured = disk.map_or(0, |s| s.measured());
            // A script's tree: what it left running is stopped once the tree is gone.
            let after = own_services(plan.protect.as_deref(), &real);
            stop_services(&real, &after, &mut clean).await;
            match crate::dev::forget_gone(&real) {
                Ok(Some(crate::dev::Gone::Kept(line))) => clean.slot = Some(line),
                Ok(_) => {}
                // The host's sweep prunes it later.
                Err(e) => clean.slot = Some(format!("dev slot not freed yet: {e:#}")),
            }
            if let Some(s) = disk {
                clean.cleared.tree_freed(repo.as_deref(), &s);
            }
        }
        _ => clean.left = Some((wt.to_string(), before.map(|s| s.disk))),
    }
    // Resolved before the extra trees go: a gone path no longer canonicalizes.
    let extra_real: Vec<String> = plan
        .extra
        .iter()
        .map(|x| crate::scan::real(&x.to_string_lossy()))
        .collect();
    for x in plan.extra {
        match take_extra(plan, x, decide, name_ignored).await {
            Ok((size, repo, saved)) => {
                if clean.on_disk(x, size.disk) {
                    clean.extra_freed += size.disk;
                    clean.extra_measured += size.measured();
                    clean.cleared.tree_freed(repo.as_deref(), &size);
                }
                clean.extra_taken.push(match saved {
                    Some(saved) => format!("{} ({saved})", x.display()),
                    None => x.display().to_string(),
                });
            }
            Err(left) => {
                clean
                    .extra_left
                    .push(format!("{} ({})", x.display(), left.why));
                if left.lead {
                    clean.for_lead.push((x.clone(), left.why));
                }
            }
        }
    }
    clean.extra_left.extend_from_slice(plan.unproven);
    // A cache dir that is one of the extra trees went (or stayed) with them, never bare.
    for dir in plan
        .cache
        .iter()
        .filter(|d| !extra_real.contains(&crate::scan::real(&d.to_string_lossy())))
    {
        match crate::cache::remove_unused(dir).await {
            Ok(Some(f)) => {
                if clean.on_disk(dir, f.bytes) {
                    clean.cache_freed += f.bytes;
                    clean.cache_measured += f.measured;
                    clean
                        .cleared
                        .add(None, crate::sweep::cache_kind(dir), f.bytes);
                }
                clean.cache_notes.extend(f.note(dir));
            }
            Ok(None) => clean.cache_notes.push(format!("{} in use", dir.display())),
            Err(e) => clean.cache_notes.push(e),
        }
    }
    crate::devin::remove_sessions(plan.devin);
    // Last, the claude leftovers named by the plan: the tree is gone, and a folder whose name
    // also encodes a live path stays (`remove_dead` proves the negative itself).
    for dir in plan.transcripts {
        if let Some(b) = crate::transcripts::remove_dead(dir)
            && clean.on_disk(dir, b.disk)
        {
            clean.transcripts_freed += b.disk;
            clean.transcripts_measured += b.measured();
        }
    }
    let outcome = stashed.map_or(Outcome::Retired, Outcome::Stashed);
    Ok((outcome, clean))
}

/// What `tree`, whose changes now are `found`, holds that `first`, its stash, does not, saved as a patch of its own. `None`:
/// the tree is as saved.
fn saved_since(
    plan: &Plan<'_>,
    tree: &Path,
    name: &str,
    first: &Saved,
    decide: Option<Decide>,
    found: Vec<Change>,
) -> Result<Option<Saved>> {
    if found.is_empty() {
        return Ok(None);
    }
    savable(plan, tree, &found, decide)?;
    let again = save_patch(tree, plan.patches, name, &found)?;
    if again == *first {
        return Ok(None);
    }
    let read = |f: &Path| std::fs::read(f).with_context(|| format!("read {}", f.display()));
    let same = |a: &Option<PathBuf>, b: &Option<PathBuf>| match (a, b) {
        (None, None) => Ok(true),
        (Some(a), Some(b)) => anyhow::Ok(a == b || read(a)? == read(b)?),
        _ => Ok(false),
    };
    let held = |s: &Saved| Some(s.file.clone());
    if !same(&held(&again), &held(first))? || !same(&again.staged, &first.staged)? {
        return Ok(Some(again));
    }
    let kept = [Some(&first.file), first.staged.as_ref()];
    for f in [Some(&again.file), again.staged.as_ref()] {
        if let Some(f) = f
            && !kept.contains(&Some(f))
        {
            std::fs::remove_file(f).with_context(|| format!("remove {}", f.display()))?;
        }
    }
    Ok(None)
}

/// The provable test daemons rooted in `dir` (`kill::test_daemon`): `agent-fleet` hub/host
/// processes whose instance and data dir no `agent-fleet instances` entry owns, with the
/// positive evidence of a throwaway — a data dir under a temp root, inside the retired tree
/// itself or in the retired agent's fleet scratch; a daemon of the default instance name
/// only in the tree or the scratch, never under a bare temp root (#891). They are the tree's own leak — a caller's stray test hub must never need a
/// person — while a registered instance's daemon stays foreign and keeps refusing the
/// retire. `me` (the caller's lineage) is never one, and an unreadable registry proves none.
fn test_daemons(
    procs: &crate::scan::Procs,
    dir: &str,
    me: &std::collections::HashSet<u32>,
    agent: Option<&str>,
) -> Vec<crate::scan::Leftover> {
    let Some(registered) = crate::client::Paths::instance_dirs() else {
        return Vec::new();
    };
    // The tree and the agent's scratch are per-agent grounds (`kill::test_daemon`'s `own`).
    let mut own = vec![crate::scan::real(dir)];
    // `cache_base`, not `base`: the agent's real scratch, also under `cfg(test)`.
    own.extend(crate::kill::scratch_grounds(
        crate::tmpdir::cache_base().as_deref(),
        agent,
    ));
    test_daemons_in(
        procs,
        dir,
        me,
        &registered,
        &crate::kill::temp_roots(),
        &own,
        &crate::scan::env_value,
        agent,
        &crate::scan::env_mark,
    )
}

/// When the processes of an agent's scratch are looked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scratch {
    /// The fleet is about to delete the folder, or retires its agent: a cwd, program file or
    /// `AGENT_FLEET_HOME` in it counts.
    Deleting,
    /// An earlier retire deleted it: only a cwd or program file the kernel marks deleted.
    Deleted,
}

/// What `agent` left running from its own scratch `dir` (`kill::ScratchDir`, #1440):
/// the reparented processes there and what runs under them, an `agent-fleet` one only as a
/// proven test daemon or the agent's own CLI call. Never a kept one, one marked as another
/// `live` agent's, or the caller's lineage. A folder or environment that cannot be read
/// proves nothing.
pub(crate) fn scratch_leaks(
    procs: &crate::scan::Procs,
    dir: &crate::kill::ScratchDir,
    agent: &str,
    live: &std::collections::HashSet<String>,
    when: Scratch,
    kept: &dyn Fn(u32) -> bool,
) -> Vec<crate::scan::Leftover> {
    let inside = |p: &str| crate::scan::inside(p, &dir.real);
    // For what a process spelled itself; the kernel gives the cwd and program file resolved.
    let spelled = |p: &str| dir.resolve(p);
    let rooted = |pid: u32, p: &crate::scan::Proc| {
        let cwd = p.cwd.as_deref().is_some_and(inside);
        let exe = crate::scan::exe_of(pid);
        let here = match when {
            Scratch::Deleting => {
                cwd || exe.is_some_and(|(x, _)| inside(&x))
                    || crate::scan::env_value(pid, "AGENT_FLEET_HOME")
                        .is_some_and(|h| dir.place(&h).is_some())
            }
            Scratch::Deleted => {
                (cwd && p.deleted) || exe.is_some_and(|(x, deleted)| deleted && inside(&x))
            }
        };
        here && !kept(pid)
            && !crate::scan::env_mark(pid)
                .and_then(|m| m.agent)
                .is_some_and(|a| a != agent && live.contains(&a))
    };
    let registered = crate::client::Paths::instance_dirs();
    let grounds = crate::kill::temp_roots();
    let own = [dir.real.clone()];
    let test = |pid: u32| {
        procs.0.get(&pid).is_some_and(|p| {
            let call = p
                .args
                .as_deref()
                .and_then(crate::kill::fleet_subcommand)
                .is_some_and(|c| !matches!(c, "hub" | "host"))
                && crate::scan::env_mark(pid).and_then(|m| m.agent).as_deref() == Some(agent);
            p.name == "agent-fleet"
                && p.service.is_none()
                && (call
                    || registered.as_deref().is_some_and(|reg| {
                        crate::kill::test_daemon_by(
                            &p.name,
                            p.args.as_deref(),
                            reg,
                            &|k| crate::scan::env_value(pid, k),
                            &grounds,
                            &own,
                            &spelled,
                        )
                    }))
        })
    };
    let me = crate::scan::lineage(procs, std::process::id());
    leaks_in(procs, &me, &rooted, &test, true)
}

/// TERM, then KILL, to what `scratch_leaks` found; the line to log, `None` for nothing.
pub(crate) async fn stop_scratch(
    them: &[crate::scan::Leftover],
    protect: &crate::scan::Protect<'_>,
) -> Option<String> {
    if them.is_empty() {
        return None;
    }
    let proven = them.iter().map(|l| l.pid).collect();
    let how = crate::scan::stop_identified_proven(them, crate::scan::GRACE, protect, &proven).await;
    Some(format!("in its scratch: {}", how.unwrap_or_else(|e| e)))
}

/// `test_daemons` over an instance registry, the throwaway grounds (temp roots, and the
/// per-agent `own`) and an environment read given to it.
#[allow(clippy::too_many_arguments)] // one proof input per argument; a struct would only rename them
fn test_daemons_in(
    procs: &crate::scan::Procs,
    dir: &str,
    me: &std::collections::HashSet<u32>,
    registered: &[(String, String)],
    grounds: &[String],
    own: &[String],
    env: &dyn Fn(u32, &str) -> Option<String>,
    agent: Option<&str>,
    mark: &dyn Fn(u32) -> Option<crate::scan::Marks>,
) -> Vec<crate::scan::Leftover> {
    let dir = &crate::scan::real(dir);
    let in_dir = |_: u32, p: &crate::scan::Proc| {
        p.cwd
            .as_deref()
            .is_some_and(|c| crate::scan::inside(c, dir))
    };
    // #1106: the retired agent's own CLI call (`read`, `ps`, `tell`) — its job mark names it,
    // and it is no `hub`/`host` — is its leftover too. An unreadable mark proves nothing.
    let call = |pid: u32, p: &crate::scan::Proc| {
        p.name == "agent-fleet"
            && p.args
                .as_deref()
                .and_then(crate::kill::fleet_subcommand)
                .is_some_and(|c| !matches!(c, "hub" | "host"))
            && agent.is_some()
            && mark(pid).and_then(|m| m.agent).as_deref() == agent
    };
    let test = |pid: u32| {
        procs.0.get(&pid).is_some_and(|p| {
            p.service.is_none()
                && (call(pid, p)
                    || crate::kill::test_daemon(
                        &p.name,
                        p.args.as_deref(),
                        registered,
                        &|k| env(pid, k),
                        grounds,
                        own,
                    ))
        })
    };
    leaks_in(procs, me, &in_dir, &test, false)
}

/// The leak rooted where `rooted` says: what is `reparented`, or under such a root, and no
/// fleet daemon, agent, mux, pane or service that `test` does not prove a throwaway. With
/// `every` all of it is taken; without, only the `test` daemons and what runs under them, the
/// rest being `occupants`' to judge. A login shell is never one with `every`.
fn leaks_in(
    procs: &crate::scan::Procs,
    me: &std::collections::HashSet<u32>,
    rooted: &dyn Fn(u32, &crate::scan::Proc) -> bool,
    test: &dyn Fn(u32) -> bool,
    every: bool,
) -> Vec<crate::scan::Leftover> {
    let in_dir = |pid: u32| {
        procs
            .0
            .get(&pid)
            .is_some_and(|p| !p.zombie && rooted(pid, p))
    };
    // The floor `occupants` keeps — the fleet's real daemons, its agents, panes and muxes,
    // and every service manager's own — minus only the daemons `test` proves: a still
    // guarded process can never root a leak. And a test daemon counts only inside a leak
    // `occupants` itself would own (reparented, or under a reparented root): one a live
    // session, a live daemon or a service manager still parents is foreign, never stopped.
    let mut guarded = if every {
        crate::scan::nosignal_pids(procs)
    } else {
        crate::scan::fleet_pids(procs)
    };
    guarded.extend(
        procs
            .0
            .iter()
            .filter(|(_, p)| p.service.is_some())
            .map(|(&pid, _)| pid),
    );
    guarded.retain(|&pid| !test(pid));
    let roots: std::collections::HashSet<u32> = procs
        .0
        .keys()
        .filter(|&&pid| {
            in_dir(pid)
                && !me.contains(&pid)
                && !procs.under_any(pid, &guarded)
                && crate::scan::reparented(procs, pid)
        })
        .copied()
        .collect();
    let daemons: std::collections::HashSet<u32> = procs
        .0
        .keys()
        .filter(|&&pid| {
            in_dir(pid)
                && !me.contains(&pid)
                && (every || test(pid))
                && (roots.contains(&pid) || procs.under_any(pid, &roots))
        })
        .copied()
        .collect();
    // A daemon's own children are part of its leaked tree: `occupants` calls them foreign
    // under a still-guarded parent, so they are named here or the tree stays busy.
    let mut out: Vec<crate::scan::Leftover> = procs
        .0
        .iter()
        .filter(|&(pid, p)| {
            in_dir(*pid)
                && !me.contains(pid)
                && p.service.is_none()
                && procs.under_any(*pid, &daemons)
                && !procs.under_any(*pid, &guarded)
        })
        .map(|(&pid, p)| crate::scan::Leftover {
            pid,
            started: p.started,
            command: p.args.clone().unwrap_or_else(|| p.name.clone()),
        })
        .collect();
    out.sort_by_key(|l| l.pid);
    out
}

/// Whether `sha`, the HEAD of `tree`, is the head of one of your merged PRs in `repo`
/// (`gh pr list`), or behind the head of one of its branch's (`worktree::in_merged_pr`); false
/// when gh cannot answer.
pub fn merged_head(tree: &Path, repo: &str, sha: &str) -> bool {
    let fetch = |tree: &Path, pr: u64| {
        crate::worktree::fetch_pr_head(tree, pr, crate::worktree::GIT_LIMIT);
    };
    merged_head_by(tree, repo, sha, crate::worktree::prs, &fetch)
}

/// `merged_head` with the PR list to ask. It is not asked of a tree that is not on GitHub.
fn merged_head_by(
    tree: &Path,
    repo: &str,
    sha: &str,
    ask: impl Fn(&str) -> Result<Vec<crate::worktree::Pr>>,
    fetch: &dyn Fn(&Path, u64),
) -> bool {
    if crate::forge::for_proof(repo, tree) != crate::forge::Forge::GitHub {
        return false;
    }
    ask(repo).is_ok_and(|prs| {
        prs.iter().any(|p| p.state == "MERGED" && p.tip == sha)
            || crate::worktree::in_merged_pr_by(tree, &branch_of(tree), sha, &prs, fetch)
                == Ok(true)
    })
}

/// What `doctor` names as skipped when the questions of [`count_saved_here`] had no time.
pub const MERGED_HEADS: &str = "whether unpushed commits are merged";

/// How much of `doctor`'s time they may take together: its own checks come after them.
const SAVED_SHARE: std::time::Duration = std::time::Duration::from_secs(20);

/// `doctor::count_saved` with what a retire by name asks: a merged pull request, else the
/// repository it reviewed. The list of merged pull requests is asked for once for each repository,
/// and one that gave no answer to either question is asked nothing more.
pub fn count_saved_here(
    s: &mut crate::state::State,
    host: &str,
    now: chrono::DateTime<chrono::Utc>,
    time: &mut crate::doctor::Budget,
) {
    count_saved_within(s, host, now, time, SAVED_SHARE);
}

fn count_saved_within(
    s: &mut crate::state::State,
    host: &str,
    now: chrono::DateTime<chrono::Utc>,
    time: &mut crate::doctor::Budget,
    share: std::time::Duration,
) {
    use crate::worktree::{GH_LIST_LIMIT, GIT_LIMIT};
    let round = reviewed::Round::until(time.share(share));
    let lists = std::cell::RefCell::new(std::collections::BTreeMap::new());
    let prs = |repo: &str| -> Result<Vec<crate::worktree::Pr>> {
        let ask = || {
            let limit = round.within(repo, GH_LIST_LIMIT)?;
            let got = crate::worktree::prs_with(&crate::forge::program(), repo, limit).ok();
            if got.is_none() {
                round.no_answer(repo);
            }
            got
        };
        (lists.borrow_mut().entry(repo.to_string()))
            .or_insert_with(ask)
            .clone()
            .ok_or_else(|| anyhow::anyhow!("GitHub did not answer"))
    };
    crate::doctor::count_saved(s, host, now, &|s, id, repo, tree, sha| {
        let fetch = |tree: &Path, pr: u64| {
            let limit = round.within(repo, GIT_LIMIT);
            if limit.is_some_and(|limit| !crate::worktree::fetch_pr_head(tree, pr, limit)) {
                round.no_answer(repo);
            }
        };
        merged_head_by(tree, repo, sha, prs, &fetch)
            || reviewed::saved_in(&round, s, Some(id), repo, tree, sha) == Some(true)
    });
    if round.was_cut() {
        time.left_out(MERGED_HEADS);
    }
}

/// The retiring agent's attributed leftovers beyond the tree — its detached jobs (#449):
/// every `run --detach` group it owns, TERM then KILL by pgid, and its other marked strays
/// (an env marker or a marked ancestor) by identity. For an in-place agent these are its
/// only stops: marked processes only, never an unmarked main-checkout one.
async fn stop_detached(state: &crate::state::State, host: &str, agent: &str) -> Vec<String> {
    let mut notes = stop_detached_in(state, host, agent, &crate::scan::env_mark).await;
    notes.extend(end_standins(state, host, agent).await);
    notes
}

/// Ends the test stand-ins proven `agent`'s own (`standin`, #1801), with everything they hold.
async fn end_standins(state: &crate::state::State, host: &str, agent: &str) -> Vec<String> {
    let Ok(names) = crate::kill::names() else {
        return Vec::new();
    };
    let named = |p: u32| crate::kill::is_agent_program(&names, p);
    let base = crate::tmpdir::base();
    let owner = crate::standin::Owner::of(state, host, agent, base.as_deref());
    let mut notes = Vec::new();
    for tree in crate::standin::all(&crate::scan::Procs::read(), &owner, &named) {
        notes.extend(crate::standin::end(&tree, &owner, &named, Duration::from_secs(5)).await);
    }
    notes
}

async fn stop_detached_in(
    state: &crate::state::State,
    host: &str,
    agent: &str,
    env: &(dyn Fn(u32) -> Option<crate::scan::Marks> + Send + Sync),
) -> Vec<String> {
    let mut notes = Vec::new();
    let mut stopped: std::collections::HashSet<u32> = std::collections::HashSet::new();
    // The retiring agent's own keeps end with the retire, so they are no veto here. Another
    // agent's cover is.
    let protect = |table: &crate::scan::Procs, pid: u32| {
        let at = chrono::Utc::now();
        crate::scan::keep_protected_except(state, table, host, pid, at, agent)
    };
    for d in state
        .detached
        .values()
        .filter(|d| d.owns() && d.host == host && d.agent == agent)
    {
        // The record is honored only while the leader still reads `AGENT_FLEET_JOB` of
        // this agent — an unreadable environment honors nothing.
        if env(d.pid).as_ref().and_then(|m| m.agent.as_deref()) != Some(agent) {
            notes.push(format!(
                "group {}: its leader no longer reads the job mark",
                d.pid
            ));
            continue;
        }
        match crate::scan::stop_group_guarded(d.pid, d.started, crate::scan::GRACE, &protect).await
        {
            Ok(how) => {
                stopped.insert(d.pid);
                notes.push(how);
            }
            Err(e) => notes.push(e),
        }
    }
    let Some(procs) = crate::scan::table_wait().await else {
        return notes;
    };
    let attrib = crate::scan::Attrib::of(state, host, &procs, Vec::new(), env);
    let me = crate::scan::lineage(&procs, std::process::id());
    let rest: Vec<crate::scan::Leftover> = crate::scan::attributed(&procs, &attrib, agent, &me)
        .into_iter()
        .filter(|l| {
            procs
                .0
                .get(&l.pid)
                .and_then(|p| p.pgid)
                .is_none_or(|g| !stopped.contains(&g))
        })
        .collect();
    if !rest.is_empty() {
        match crate::scan::stop_identified_guarded(&rest, crate::scan::GRACE, &protect).await {
            Ok(line) => notes.push(line),
            Err(e) => notes.push(e),
        }
    }
    // A held scratch outlives this pane close: its processes stay with it until the folder is
    // deleted (#1444).
    if !crate::tmpdir::dir(agent).is_some_and(|d| crate::tmpdir::held(&d)) {
        notes.extend(stop_in_scratch(state, host, agent, &protect).await);
    }
    notes
}

/// What `agent` left in its scratch (#1440), which no mark need name. A respawn under the name
/// uses the same folder: then it is the new agent's.
async fn stop_in_scratch(
    state: &crate::state::State,
    host: &str,
    agent: &str,
    protect: &crate::scan::Protect<'_>,
) -> Option<String> {
    if crate::cache::respawning(state, agent) {
        return None;
    }
    let dir = crate::tmpdir::base().and_then(|b| crate::kill::ScratchDir::of(&b, agent))?;
    let procs = crate::scan::table_wait().await?;
    let live = crate::scan::Fleet::of(state, host, "", &[]).live;
    let kept = |pid: u32| protect(&procs, pid);
    let them = scratch_leaks(&procs, &dir, agent, &live, Scratch::Deleting, &kept);
    stop_scratch(&them, protect).await
}

/// `tmpdir::hold` on every dir `agent`'s scratch can be in (`State::scratch_names`), the names
/// read again where `now` can.
fn hold_scratch(
    now: Option<Names<'_>>,
    state: &crate::state::State,
    agent: &str,
    tree: &str,
) -> std::result::Result<(), String> {
    let names = match now {
        Some(read) => {
            read(agent).map_err(|e| format!("the scratch names cannot be read again: {e}"))?
        }
        None => state.scratch_names(agent).map(str::to_string).collect(),
    };
    names
        .iter()
        .try_for_each(|name| crate::tmpdir::hold(name, tree))
}

/// The retire that held `agent`'s scratch removed `tree`: what runs from the scratch is
/// stopped, then the folder goes.
pub(crate) async fn delete_held_scratch(
    state: &crate::state::State,
    host: &str,
    agent: &str,
    tree: &str,
) -> Option<String> {
    let protect = protect_for(state, host, Some(agent));
    let mut notes = Vec::new();
    for name in state.scratch_names(agent) {
        if !crate::tmpdir::holds(name, tree) {
            continue;
        }
        notes.extend(stop_in_scratch(state, host, name, &*protect).await);
        crate::tmpdir::retired_tree(name, tree);
    }
    (!notes.is_empty()).then(|| notes.join("; "))
}

/// How long a retire waits for a closed pane's processes to leave the tree.
const LINGER: Duration = Duration::from_secs(5);
// A test that sits this wait out shortens it, for its own thread only: every other test waits
// as the product does, so a slow machine misses no answer (#1563).
#[cfg(test)]
thread_local!(pub(crate) static SHORT_LINGER: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) });
fn linger() -> Duration {
    #[cfg(test)]
    if let Some(short) = SHORT_LINGER.get() {
        return short;
    }
    LINGER
}

/// The guarded retire in one call, for a caller with nothing to do between the read and the
/// removal (the host's close-retire, a failed spawn): locks up to `wait`, `assess`, `finish`.
pub async fn guarded(
    plan: &Plan<'_>,
    wt: &str,
    decide: Option<Decide>,
    wait: Duration,
) -> Result<(Outcome, Clean)> {
    guarded_leaving(plan, wt, decide, wait, &[], None, false).await
}

/// `guarded`, with the pids in `leave` neither stopped nor a reason to keep the tree (#1830).
async fn guarded_leaving(
    plan: &Plan<'_>,
    wt: &str,
    decide: Option<Decide>,
    wait: Duration,
    leave: &[u32],
    before: Option<Before<'_>>,
    name_ignored: bool,
) -> Result<(Outcome, Clean)> {
    let tree = Path::new(wt);
    if !tree.exists() {
        return Ok((Outcome::Gone, Clean::default()));
    }
    let (_a, b) = locks(plan.checkout, tree, wait).await?;
    if let Some(first) = before
        && let Err(why) = first()
    {
        return Ok((Outcome::Refused(Keep::work(why)), Clean::default()));
    }
    match assess(plan, wt, decide) {
        Ready::Gone => Ok((Outcome::Gone, Clean::default())),
        Ready::Kept => Ok((Outcome::Kept, Clean::default())),
        Ready::Refused(why) => Ok((Outcome::Refused(why), Clean::default())),
        Ready::Go => finish_leaving(plan, wt, decide, &b, leave, name_ignored).await,
    }
}

/// For a removal that stays its caller's own (the TUI `x`, `dev clean`, the pre-spawn stale
/// sweep): the retire locks, held while the caller removes `wt`, once `assess` finds no real
/// uncommitted change. `Ok(None)`: the tree is already gone. `script` (`caller_script`) judges
/// the tree as it does for `read`. Err is the line to show (#120).
pub async fn hold(
    checkout: &Path,
    wt: &str,
    base: &str,
    script: Option<&str>,
    wait: Duration,
) -> std::result::Result<Option<(Held, Held)>, String> {
    let tree = Path::new(wt);
    if !tree.exists() {
        return Ok(None);
    }
    let patches = PathBuf::new(); // unused: no decision is made here
    let plan = Plan {
        checkout,
        script,
        unhooked: None,
        base,
        patches: &patches,
        decide_cmd: "agent-fleet retire --worktree <path>",
        cache: &[],
        extra: &[],
        unproven: &[],
        merged: &none_merged,
        reviewer: false,
        own: false,
        transcripts: &[],
        devin: &[],
        protect: None,
        agent: None,
    };
    let held = locks(checkout, tree, wait)
        .await
        .map_err(|e| format!("{e:#}; nothing removed"))?;
    match assess(&plan, wt, None) {
        Ready::Go => Ok(Some(held)),
        Ready::Gone | Ready::Kept => Ok(None),
        Ready::Refused(why) => Err(why.to_string()),
    }
}

// ---------- `agent-fleet retire`, on the agent's host ----------

/// What a retire on this host needs: the CLI fills it from its own process, the host from its
/// config (its herdr socket, not an environment variable a request cannot carry).
pub struct Here<'a> {
    pub state: &'a crate::state::State,
    pub sp: &'a crate::state::Spawn,
    pub host: &'a str,
    pub decide: Option<Decide>,
    /// `--replace-lead <reason>`: the logged override that may retire a standing lead.
    pub replace_lead: Option<&'a str>,
    pub machine: Option<PathBuf>,
    /// The checkout to use when the repo is not registered: the CLI's own, if it is in one.
    pub cwd_checkout: Option<PathBuf>,
    pub data_dir: &'a Path,
    pub sock: Option<Mux>,
    /// Asked again once the locks are held, which can take minutes: why not to go on.
    pub recheck: Option<Recheck<'a>>,
    /// A rule asked (`retire.requested.rule`), not a person: an up pane closes only over a
    /// tree left behind proven clean and pushed (#903).
    pub rule: bool,
    /// The agent's scratch names as they are now, asked directly before the hold (#1627):
    /// `state` is minutes old by then, and a spawn under an old name since made that dir its
    /// own. An error refuses the retire. `None`: `state` is current.
    pub names: Option<Names<'a>>,
}

/// `State::scratch_names` of an agent, read again.
pub type Names<'a> = &'a (dyn Fn(&str) -> std::result::Result<Vec<String>, String> + Send + Sync);

pub type Recheck<'a> = &'a (dyn Asks + 'a);

/// The answer of a [`Recheck`]: why the pane must not close, if anything.
pub type Rechecked<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>>;

/// The last question before a pane closes. A plain closure answers at once; one that has to
/// wait (`retire::serve`) waits off the runtime's thread.
pub trait Asks: Send + Sync {
    fn ask(&self) -> Rechecked<'_>;
}

impl<F: Fn() -> Option<String> + Send + Sync> Asks for F {
    fn ask(&self) -> Rechecked<'_> {
        let answer = self();
        Box::pin(async move { answer })
    }
}

/// The up agents on `host` in `wt` whose latest spawn a successful handoff replaced (#652):
/// writers the replacement's close could not reach. The tree is their replacement's, so its
/// retire closes the panes the handoffs could not — before the tree goes, never a removal
/// under a live agent. `but` keeps the retiring agent out of its own list. Each entry is
/// (agent id, pane): the live pane, else the one its last ok spawn result named (#640).
fn superseded_up_in<'a>(
    state: &'a crate::state::State,
    host: &str,
    wt: &str,
    but: &str,
) -> Vec<(&'a str, Option<&'a str>)> {
    let wt = crate::scan::real(wt);
    let in_tree = |p: &str| {
        let p = crate::scan::real(p);
        p == wt || crate::scan::inside(&p, &wt)
    };
    let home = |id: &str| {
        state
            .spawns
            .values()
            .filter(|s| s.request.host == host && s.request.agent == id)
            .filter(|s| s.result().is_some_and(|r| r.ok))
            .max_by_key(|s| s.since)
    };
    state
        .agents
        .iter()
        .filter(|(id, a)| {
            a.host == host
                && id.as_str() != but
                && state.superseded(id).is_some()
                && (a
                    .usage
                    .as_ref()
                    .and_then(|u| u.cwd.as_deref())
                    .is_some_and(in_tree)
                    || state.first_cwd.get(id.as_str()).is_some_and(|c| in_tree(c))
                    || home(id)
                        .and_then(|s| s.result().and_then(|r| r.worktree.as_deref()))
                        .is_some_and(in_tree))
        })
        .map(|(id, a)| {
            let pane = a
                .pane
                .as_deref()
                .or_else(|| home(id).and_then(|s| s.result().and_then(|r| r.pane.as_deref())));
            (id.as_str(), pane)
        })
        .collect()
}

/// The pane close of one still-up `agent`: the error a caller reports as its refusal,
/// phrased for its own context.
async fn close_pane(
    state: &crate::state::State,
    agent: &str,
    pane: Option<&str>,
    sock: Option<&Mux>,
) -> Result<()> {
    let step = pane_step(true, pane, sock).map_err(|e| anyhow::anyhow!("{agent}: {e}"))?;
    if let Some((p, s)) = step {
        // Again, right before the close: a person may have typed since `no_drafts`.
        no_draft(state, agent, pane, sock).await?;
        // #3075: the workspace of an agent somebody started by hand is theirs.
        close_leftover(state, agent, p, s, !state.adopted(agent))
            .await
            .map_err(|e| anyhow::anyhow!("{agent}: pane {p} did not close: {e:#}"))?;
    }
    Ok(())
}

/// The pane of one still-up `agent` and nothing else (#566): the workspace stays, as a release
/// keeps the tree. `Ok` only when the pane is closed or already gone; every other answer
/// (`close_leftover` says "left open" for a pane another agent holds) is the error.
pub(crate) async fn close_pane_only(
    state: &crate::state::State,
    agent: &str,
    pane: Option<&str>,
    sock: Option<&Mux>,
) -> Result<()> {
    let Some((p, s)) = pane_step(true, pane, sock).map_err(|e| anyhow::anyhow!("{agent}: {e}"))?
    else {
        return Ok(());
    };
    let said = close_leftover(state, agent, p, s, false)
        .await
        .map_err(|e| anyhow::anyhow!("{agent}: pane {p} did not close: {e:#}"))?;
    if said == "pane closed" || said.starts_with("no pane to close") {
        Ok(())
    } else {
        Err(anyhow::anyhow!("{agent}: {said}"))
    }
}

/// The pane to ask about for `agent`: the one its presence names while it is up, else the
/// `recorded` one. A spawn's answer keeps naming the first pane after the agent came back in
/// another (#2851).
fn pane_of(state: &crate::state::State, agent: &str, recorded: Option<&str>) -> Option<String> {
    let up = state.agents.get(agent).and_then(|a| a.pane.as_deref());
    up.or(recorded).map(str::to_string)
}

/// Closes the pane of an agent that is up, only when the multiplexer names that very agent in
/// it. A pane id is given out again after the multiplexer restarted: it may be another agent's
/// or a person's by now (#2851). A pane that is gone is no proof either.
async fn close_up(state: &crate::state::State, agent: &str, pane: &str, sock: &Mux) -> Result<()> {
    match close_leftover(state, agent, pane, sock, false).await? {
        said if said == "pane closed" => Ok(()),
        said => bail!("{said}"),
    }
}

/// The left-over of a terminal's answer in the input box of `pane`, for the log (#2822).
async fn stray_in(
    state: &crate::state::State,
    agent: &str,
    pane: &str,
    sock: &Mux,
) -> Option<String> {
    let kind = state.agents.get(agent)?.kind.as_deref()?;
    let params = serde_json::json!({ "target": pane, "source": "visible", "format": "ansi",
        "strip_ansi": false });
    let got = crate::mux::herdr_call(sock, "agent.read", params).await;
    crate::program::screen::stray_answer(kind, got.ok()?["read"]["text"].as_str()?)
}

/// `agent` is down but its spawn result recorded `pane`, which may still be open at a shell —
/// the leftover a handoff could not close (#699). herdr reuses pane ids, so only a pane
/// `agent.get` still names for `agent` is closed: a pane another agent took, a holder it
/// cannot name, and one answered `agent_not_found` are left open and said so; a pane already
/// gone answers `*_not_found`, which is the goal met. `own_workspace`: the workspace was the
/// fleet's for this agent, so it closes after the pane. The text for the retire's answer.
async fn close_leftover(
    state: &crate::state::State,
    agent: &str,
    pane: &str,
    sock: &Mux,
    own_workspace: bool,
) -> Result<String> {
    let workspace;
    match crate::mux::herdr_call(sock, "agent.get", serde_json::json!({ "target": pane })).await {
        Ok(info) => match info["agent"]["name"].as_str() {
            Some(n) if state.retire_takes(agent, pane, n) => {
                workspace = info["agent"]["workspace_id"].as_str().map(str::to_string);
            }
            Some(other) => return Ok(format!("pane {pane} holds {other} now, left open")),
            None => return Ok(format!("pane {pane} names no agent, left open")),
        },
        // The pane itself is gone — the goal met, whether or not a holder was named.
        Err(e) if crate::mux::mux_gone(&e, &["pane_not_found", "terminal_not_found"]) => {
            return Ok(format!("no pane to close: {pane} is gone"));
        }
        // `agent_not_found` names no holder: the id may be a reused pane's shell, so nothing
        // here proves it is still the agent's to close.
        Err(e) if crate::mux::mux_gone(&e, &["agent_not_found"]) => {
            return Ok(format!("pane {pane} is not an agent's, left open"));
        }
        Err(e) => return Err(e),
    }
    let stray = stray_in(state, agent, pane, sock).await;
    match crate::mux::herdr_call(sock, "pane.close", serde_json::json!({ "pane_id": pane })).await {
        Ok(_) => {
            if let Some(stray) = stray {
                eprintln!(
                    "agent-fleet: {agent}: pane {pane} closed with `{stray}`, the left-over of a terminal's answer, in its input box"
                );
            }
        }
        Err(e) if crate::mux::mux_gone(&e, &["pane_not_found", "terminal_not_found"]) => {
            return Ok(format!("no pane to close: {pane} is gone"));
        }
        Err(e) => return Err(e),
    }
    // A workspace left registered keeps a cwd into the tree a retire removes (#652, #691) —
    // closed only where the fleet made it: elsewhere it may hold a person's other panes.
    if let Some(ws) = workspace.filter(|_| own_workspace) {
        match crate::mux::herdr_call(
            sock,
            "workspace.close",
            serde_json::json!({ "workspace_id": ws }),
        )
        .await
        {
            Ok(_) => {}
            Err(e) if crate::mux::mux_gone(&e, &["workspace_not_found"]) => {}
            Err(e) => return Err(e),
        }
    }
    Ok("pane closed".into())
}

async fn refused_by(recheck: Option<Recheck<'_>>) -> Option<Done> {
    recheck?
        .ask()
        .await
        .map(|why| done(RetireOutcome::Refused, format!("not retired: {why}")))
}

/// What `run_here` did: the text to print (stdout when `ok`, stderr when not), and the BLOCKED
/// message for the agent's lead when the retire was refused over uncommitted changes.
pub struct Done {
    /// `outcome.ok()`.
    pub ok: bool,
    pub outcome: RetireOutcome,
    pub text: String,
    pub blocked: Option<crate::event::MsgSent>,
    /// What `text` says was freed, by repository and kind.
    pub cleared: Cleared,
}

fn done(outcome: RetireOutcome, text: impl Into<String>) -> Done {
    Done {
        ok: outcome.ok(),
        outcome,
        text: text.into(),
        blocked: None,
        cleared: Cleared::default(),
    }
}

/// The guarded retire of `h.sp`'s agent, here: only a tree the fleet made on THIS host, locked,
/// read, the pane closed, the hook (or `git worktree remove`) run. Never an error: whatever went wrong is the
/// text of a not-ok `Done`.
pub async fn run_here(h: &Here<'_>) -> Done {
    match try_here(h).await {
        Ok(mut d) => {
            // #884: trees the agent claimed on other hosts are named, never removed on a claim.
            let there = h
                .state
                .claimed_elsewhere(&h.sp.request.agent, h.host, chrono::Utc::now());
            if d.ok && !there.is_empty() {
                d.text.push_str(&format!(
                    "; trees it claims on other hosts: {}",
                    there.join(", ")
                ));
            }
            d
        }
        Err(e) => done(RetireOutcome::Refused, format!("{e:#}")),
    }
}

/// Whether retiring `holder` would refuse by pointing back at `agent`. That loop means no
/// retire can be the first step while both agents are up in one fleet-made tree.
fn retire_points_back(
    state: &crate::state::State,
    agent: &str,
    holder: &crate::state::TreeHolder,
) -> bool {
    if !matches!(holder, crate::state::TreeHolder::UpInTree(_))
        || !state.agents.contains_key(agent)
        || state.superseded(agent).is_some()
    {
        return false;
    }
    let Some(sp) = crate::state::find_spawn(state, holder.agent()) else {
        return false;
    };
    if sp.request.in_place
        || crate::state::borrowed(state, sp)
        || state.superseded(&sp.request.agent).is_some()
    {
        return false;
    }
    matches!(
        state.retire_block(&sp.request.agent, &sp.request.host),
        Some(crate::state::RetireBlock::Held(back)) if back.agent() == agent
    )
}

/// #2437: the pane of a borrowed reviewer that is older than its failed request. The newest
/// earlier spawn of its id that was answered ok names it, nothing ended that incarnation since,
/// no other agent reports that pane, and the multiplexer shows it there now, in the author's
/// tree. `None`: not proved. `Err`: proved, but the pane is not one to close now.
async fn earlier_pane(
    h: &Here<'_>,
    sp: &crate::state::Spawn,
    mux: &Mux,
) -> Option<std::result::Result<String, &'static str>> {
    let id = &sp.request.agent;
    let up = h.state.agents.get(id)?;
    let pane = up.pane.as_deref()?;
    let tree = sp.request.worktree.as_deref()?;
    let was = h
        .state
        .spawns
        .values()
        .filter(|s| s.request.agent == *id && s.since < sp.since)
        .filter(|s| s.result().is_some_and(|r| r.ok))
        .max_by_key(|s| s.since)?;
    let ended = !matches!(was.handoff, crate::handoff::Handoff::None)
        || h.state.retires_of(id).any(|r| {
            r.since >= was.since && r.closed().is_some_and(|(outcome, _)| outcome.removed())
        });
    let shared = h
        .state
        .agents
        .iter()
        .any(|(a, x)| a != id && x.host == h.host && x.pane.as_deref() == Some(pane));
    if was.request.host != h.host
        || was.result()?.pane.as_deref() != Some(pane)
        || was.request.worktree.as_deref() != Some(tree)
        || ended
        || shared
    {
        return None;
    }
    let seen = Some((up.life.as_str(), Some(pane)));
    crate::mux::proven_pane(mux, &sp.request.name, Some(tree), was.since, seen)
        .await
        .ok()?;
    Some(pane_quiet(mux, up, pane).await.map(|()| pane.to_string()))
}

/// Why a handoff leaves the pane of a session that is in a turn (#1390).
pub(crate) const IN_TURN: &str = "it is still working";

/// Why `pane`, in which a program of `kind` runs, is not to be closed for what may stand in its
/// prompt line (#3075). Only the multiplexer's own word that it is gone means there is no draft.
async fn unsent_in(mux: &Mux, kind: Option<&str>, pane: &str) -> Option<&'static str> {
    held_by_screen(mux, kind, pane)
        .await
        .filter(|why| *why != IN_TURN)
}

/// As `unsent_in`, and `IN_TURN` where nothing is typed and the screen shows a turn.
pub(crate) async fn held_by_screen(
    mux: &Mux,
    kind: Option<&str>,
    pane: &str,
) -> Option<&'static str> {
    const GONE: &[&str] = &["pane_not_found", "terminal_not_found", "agent_not_found"];
    let params = serde_json::json!({ "target": pane, "source": "visible", "format": "ansi",
        "strip_ansi": false });
    let got = crate::mux::herdr_call(mux, "agent.read", params).await;
    if got.as_ref().is_err_and(|e| crate::mux::mux_gone(e, GONE)) {
        return None;
    }
    let kind = kind.unwrap_or_default();
    let screen = got.ok();
    let screen = screen.as_ref().and_then(|v| v["read"]["text"].as_str());
    let typed = screen.and_then(|s| crate::program::screen::typed(kind, s));
    let in_turn = || {
        let plain = crate::program::screen::plain(screen.unwrap_or_default());
        crate::program::screen::state_on_screen(kind, &plain)
            == Some(crate::event::AgentState::Working)
    };
    match typed {
        Some(false) => in_turn().then_some(IN_TURN),
        Some(true) => Some("its prompt line holds text that was not sent"),
        None => Some("whether its prompt line holds unsent text could not be read"),
    }
}

/// Refuses to close the pane an agent somebody started by hand was left in over a draft (#3075).
/// A pane that is another agent's by now is not closed anyway.
/// ponytail: a person's own pane only; every other replaced agent's is #3169.
async fn no_draft(
    state: &crate::state::State,
    agent: &str,
    pane: Option<&str>,
    sock: Option<&Mux>,
) -> Result<()> {
    let (Some(p), Some(s), true) = (pane, sock, state.adopted(agent)) else {
        return Ok(());
    };
    let asked = serde_json::json!({ "target": p });
    if let Ok(info) = crate::mux::herdr_call(s, "agent.get", asked).await
        && !(info["agent"]["name"].as_str()).is_some_and(|n| state.retire_takes(agent, p, n))
    {
        return Ok(());
    }
    let kind = state.agents.get(agent).and_then(|a| a.kind.as_deref());
    match unsent_in(s, kind, p).await {
        None => Ok(()),
        Some(why) => bail!(
            "{agent} was started by hand and is still open in pane {p}: {why}. Once nothing in it \
             is wanted, `agent-fleet retire {agent} --pane-only` closes it"
        ),
    }
}

/// `no_draft` of every pane a retire would close beside its own, before it closes the first.
async fn no_drafts(
    state: &crate::state::State,
    superseded: &[(&str, Option<&str>)],
    sock: Option<&Mux>,
) -> Result<()> {
    for (id, pane) in superseded {
        no_draft(state, id, *pane, sock).await?;
    }
    Ok(())
}

/// Restart's checks before it types into a pane, here before one is closed: nothing typed and
/// unsent, nothing running, and a screen that can be read.
pub(crate) async fn pane_quiet(
    mux: &Mux,
    up: &crate::state::Agent,
    pane: &str,
) -> std::result::Result<(), &'static str> {
    if up.state == crate::event::AgentState::Working {
        return Err("it is working");
    }
    let params = serde_json::json!({ "target": pane, "source": "visible", "format": "ansi",
        "strip_ansi": false });
    let got = crate::mux::herdr_call(mux, "agent.read", params).await;
    let Ok(Some(ansi)) = got.map(|v| v["read"]["text"].as_str().map(str::to_string)) else {
        return Err("its screen cannot be read");
    };
    let kind = up.kind.as_deref().unwrap_or_default();
    match crate::program::screen::typed(kind, &ansi) {
        Some(false) => {}
        Some(true) => return Err("its prompt line holds an unsent draft"),
        None => return Err("its prompt line is not on the screen (a dialog?)"),
    }
    let plain = crate::program::screen::plain(&ansi);
    if crate::program::screen::session_list(Some(kind), &plain) {
        return Err("its pane shows the program's list of sessions");
    }
    if crate::stuck::background_shell(&plain) {
        return Err("a background shell of it still runs");
    }
    Ok(())
}

/// A refusal says too that the repository of a reviewed pull request did not answer (#2882).
fn with_silence(got: Result<Done>, silent: &AtomicBool) -> Result<Done> {
    let why = reviewed::SILENT;
    match got {
        got if !silent.load(Ordering::Relaxed) => got,
        Ok(mut d) => {
            if d.outcome == RetireOutcome::Refused {
                d.text.push_str(&format!("; {why}"));
            }
            Ok(d)
        }
        Err(e) => Ok(done(RetireOutcome::Refused, format!("{e:#}; {why}"))),
    }
}

async fn try_here(h: &Here<'_>) -> Result<Done> {
    let silent = AtomicBool::new(false);
    with_silence(try_here_asking(h, &silent).await, &silent)
}

/// `silent`: set once a reviewed repository did not answer.
async fn try_here_asking(h: &Here<'_>, silent: &AtomicBool) -> Result<Done> {
    let sp = h.sp;
    let agent = crate::agent_id::short(&sp.request.agent);
    // A replaced incarnation owns no tree and no role: the handoff moved both to the
    // replacement. Its retire is the pane close the handoff could not land (#652, #699) —
    // also of a lead, which needs no --replace-lead for a close of what is no longer its own.
    let replaced = h.state.superseded(&sp.request.agent);
    let standing = standing_lead(h.state, &sp.request.agent);
    let idle_lead =
        h.rule && crate::idle::lead_may_go(h.state, &sp.request.agent, chrono::Utc::now());
    if standing && h.replace_lead.is_none() && !idle_lead {
        return Ok(done(
            RetireOutcome::Refused,
            "standing lead; leads are not retired",
        ));
    }
    // In place: no tree was made; retire is the pane close and nothing else — plus the
    // agent's own marked processes wherever they detached (#449: never an unmarked one).
    // A READY reviewer in its author's tree (#569) retires the same way: the tree is the author's.
    let borrowed = crate::state::borrowed(h.state, sp);
    if borrowed && sp.result().is_none() && sp.request.host == h.host {
        return Ok(done(
            RetireOutcome::Refused,
            format!("{agent}: its spawn is not answered yet; nothing closed, retire it once it is"),
        ));
    }
    // An adopted agent's tree is whoever started it's (#1382): the pane closes, the tree stays.
    if (sp.request.in_place || sp.adopted || borrowed || replaced.is_some())
        && sp.request.host == h.host
    {
        let up = h.state.agents.contains_key(&sp.request.agent);
        let pane = sp.result().and_then(|r| r.pane.clone());
        // A borrowed reviewer answered failed that is up all the same names no pane: close
        // only the one proved to be this request's (#2437). The tree is its author's.
        let pane = match pane {
            None if borrowed && up && replaced.is_none() => {
                let since = sp.start().map_or(sp.since, |s| s.at);
                let up = h.state.agents.get(&sp.request.agent);
                let up = up.map(|a| (a.life.as_str(), a.pane.as_deref()));
                let (name, tree) = (&sp.request.name, sp.request.worktree.as_deref());
                let proof = match h.sock.as_ref() {
                    Some(s) => crate::mux::proven_pane(s, name, tree, since, up).await,
                    None => Err("there is no multiplexer here"),
                };
                match proof {
                    Ok(p) => Some(p),
                    Err(missing) => {
                        let earlier = match h.sock.as_ref() {
                            Some(s) => earlier_pane(h, sp, s).await,
                            None => None,
                        };
                        let why = match earlier {
                            Some(Ok(p)) => Ok(p),
                            Some(Err(busy)) => Err(format!("its pane is proved, and {busy}")),
                            None => Err(format!("its spawn has no pane on record, and {missing}")),
                        };
                        match why {
                            Ok(p) => Some(p),
                            Err(why) => {
                                return Ok(done(
                                    RetireOutcome::Refused,
                                    format!(
                                        "{agent}: {why}; nothing closed. A person looks at its pane \
                                         and, with no half-written text and no running command \
                                         in it, closes it; the cleanup does the rest"
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
            pane => pane,
        };
        let pane = pane_of(h.state, &sp.request.agent, pane.as_deref());
        let step = pane_step(up, pane.as_deref(), h.sock.as_ref())
            .map_err(|e| anyhow::anyhow!("{agent}: {e}; nothing closed"))?;
        let mut stopped = Vec::new();
        let mut closed = "no pane to close".to_string();
        if h.decide != Some(Decide::Keep) {
            // #903: a rule closes no pane over work it cannot prove finished — an in-place
            // agent's checkout holds it. A person's ask still closes the pane; a borrowed
            // reviewer's tree is its author's (the author answers for its work, and a dirty
            // author tree mid-fix must not keep the reviewer's pane up), and a replaced
            // incarnation's tree is its replacement's — neither is a proof here.
            if h.rule && up && replaced.is_none() && !borrowed {
                let tree = sp
                    .result()
                    .and_then(|r| r.worktree.clone())
                    .or_else(|| sp.request.worktree.clone())
                    .or_else(|| {
                        h.state.first_cwd.get(&sp.request.agent).and_then(|cwd| {
                            git(Path::new(cwd), &["rev-parse", "--show-toplevel"])
                                .map(|t| t.trim().to_string())
                                .filter(|t| !t.is_empty())
                        })
                    });
                let merged = |t: &Path, sha: &str| merged_head(t, &sp.request.repo, sha);
                let why = match tree.as_deref() {
                    Some(t) => live_work(Path::new(t), &merged),
                    None => Some("no recorded tree it leaves can be read".to_string()),
                };
                if let Some(why) = why {
                    return Ok(done(
                        RetireOutcome::Refused,
                        format!(
                            "{agent}: its checkout is left; and {why}, so the rule leaves the pane up"
                        ),
                    ));
                }
            }
            if let Some(d) = refused_by(h.recheck).await {
                return Ok(d);
            }
            if let Some((p, s)) = step {
                close_up(h.state, &sp.request.agent, p, s)
                    .await
                    .with_context(|| format!("{agent}: pane {p} did not close"))?;
                closed = "pane closed".into();
            } else if !up
                // A `returning` (left its pane, due back) non-replaced agent's pane is not
                // closed under a restart; a replaced one can never come back.
                && (replaced.is_some() || !h.state.agents.returning(&sp.request.agent))
                && let (Some(p), Some(s)) = (pane.as_deref(), h.sock.as_ref())
            {
                // #699: a downed agent's recorded pane may still be open at a shell — the
                // same leftover a handoff could not close.
                closed = close_leftover(
                    h.state,
                    &sp.request.agent,
                    p,
                    s,
                    !sp.request.in_place && !sp.adopted,
                )
                .await
                .with_context(|| format!("{agent}: pane {p} did not close"))?;
            }
            stopped = stop_detached(h.state, h.host, &sp.request.agent).await;
        }
        let tail = match stopped.join("; ") {
            t if t.is_empty() => String::new(),
            t => format!("; {t}"),
        };
        // The tree's owner is the end of the handoff chain: a middle link's replacement
        // may itself be replaced.
        let chain_end = replaced.map(|first| {
            let mut last = first;
            let mut seen = std::collections::HashSet::from([sp.request.agent.as_str()]);
            while seen.insert(last) {
                match h.state.superseded(last) {
                    Some(next) => last = next,
                    None => break,
                }
            }
            last
        });
        return Ok(if h.decide == Some(Decide::Keep) {
            done(
                RetireOutcome::Kept,
                format!("kept {agent}: decided keep; it runs in place, pane untouched"),
            )
        } else if borrowed {
            done(
                RetireOutcome::Retired,
                format!(
                    "{agent} reviewed in its author's tree: {closed}, the tree left alone{tail}"
                ),
            )
        } else if let Some(last) = chain_end {
            done(
                RetireOutcome::Retired,
                format!(
                    "{agent} was replaced by {last}: {closed}, its worktree left to {last}{tail}"
                ),
            )
        } else {
            done(
                RetireOutcome::Retired,
                format!("{agent} runs in place: {closed}, the checkout left alone{tail}"),
            )
        });
    }
    // The host's own rule: only a tree the fleet made, on THIS host, that no newer spawn handed
    // to another agent — never a main checkout, never another agent's tree.
    let Some((repo, wt, issue)) = h.state.retire_target(&sp.request.agent, h.host) else {
        let block = h.state.retire_block(&sp.request.agent, h.host);
        // A recorded holder still refuses the whole retire — pane included: the tree is
        // proven the agent's and another agent lives in it, so the next step is that
        // agent's retire, not this one's pane close (#708).
        match &block {
            Some(crate::state::RetireBlock::Held(holder))
                if retire_points_back(h.state, &sp.request.agent, holder) =>
            {
                let holder = crate::agent_id::short(holder.agent());
                bail!(
                    "{agent}: {holder} is up in the same worktree, and its retire would point back at {agent}; both are up in the tree, so one pane must close first; nothing removed"
                );
            }
            Some(crate::state::RetireBlock::Held(holder)) => {
                let holder_agent = crate::agent_id::short(holder.agent());
                bail!(
                    "{agent}: {holder_agent} holds its worktree ({}); retire {holder_agent} first, then {agent}",
                    holder.why()
                );
            }
            // A record for another host names no pane this host can close.
            Some(crate::state::RetireBlock::NoWorktree) | None if sp.request.host != h.host => {
                bail!(
                    "{agent}: no worktree to retire on {}: its spawn is on {}",
                    h.host,
                    sp.request.host
                );
            }
            _ => {}
        }
        // The record that made the tree aged out, or never named one (#390, #903): an up
        // agent's first cwd names the tree, and `try_path` proves what it may remove. A pane
        // with no recorded tree still retires: pane closed, agent down, nothing left to name.
        if let Some(u) =
            unrecorded(h.state, &sp.request.agent, h.host).map_err(anyhow::Error::msg)?
        {
            let mut d = match u.tree.as_deref() {
                Some(wt) => {
                    let args = PathArgs {
                        state: h.state,
                        wt,
                        host: h.host,
                        decide: h.decide,
                        machine: h.machine.clone(),
                        data_dir: h.data_dir,
                        rule: h.rule,
                        given_up: None,
                        persons_yes: false,
                        prs: &gh_prs,
                    };
                    try_path(&args, Some((&u, h.sock.as_ref())), h.recheck, h.names, None).await?
                }
                None => {
                    close_then_leave(&Leave {
                        state: h.state,
                        host: h.host,
                        agent: &sp.request.agent,
                        pane: u.pane.as_deref(),
                        sock: h.sock.as_ref(),
                        decide: h.decide,
                        recheck: h.recheck,
                        rule: h.rule,
                        left_tree: None,
                        left: "no worktree is recorded for it".into(),
                    })
                    .await?
                }
            };
            // Only a refusal is a not-ok `Done` here: the lead hears of it as for a recorded tree.
            if !d.ok {
                d.blocked = Some(blocked(
                    h.state,
                    sp,
                    &sp.request.repo,
                    sp.request.issue,
                    &d.text,
                ));
            }
            return Ok(d);
        }
        // The pane a retire here closes when no tree follows: the spawn's recorded one, else
        // the live presence's.
        let pane = sp.result().and_then(|r| r.pane.clone()).or_else(|| {
            h.state
                .agents
                .get(&sp.request.agent)
                .and_then(|a| a.pane.clone())
        });
        let mut d = match block {
            Some(crate::state::RetireBlock::NotFleetMade(tree)) => {
                let merged = |t: &Path, sha: &str| merged_head(t, &sp.request.repo, sha);
                close_then_leave(&Leave {
                    state: h.state,
                    host: h.host,
                    agent: &sp.request.agent,
                    pane: pane.as_deref(),
                    sock: h.sock.as_ref(),
                    decide: h.decide,
                    recheck: h.recheck,
                    rule: h.rule,
                    left_tree: Some(LeftTree {
                        tree: tree.as_str(),
                        merged: &merged,
                    }),
                    left: format!("{tree}: no spawn record shows the fleet made it"),
                })
                .await?
            }
            Some(crate::state::RetireBlock::NoWorktree) | None => {
                close_then_leave(&Leave {
                    state: h.state,
                    host: h.host,
                    agent: &sp.request.agent,
                    pane: pane.as_deref(),
                    sock: h.sock.as_ref(),
                    decide: h.decide,
                    recheck: h.recheck,
                    rule: h.rule,
                    left_tree: None,
                    left: format!("no worktree is recorded for it on {}", h.host),
                })
                .await?
            }
            Some(crate::state::RetireBlock::Held(_)) => {
                unreachable!("a held tree refuses above")
            }
        };
        if !d.ok {
            d.blocked = Some(blocked(
                h.state,
                sp,
                &sp.request.repo,
                sp.request.issue,
                &d.text,
            ));
        }
        return Ok(d);
    };
    // keep = leave it: the pane too, so the host's own close-retire never starts.
    if h.decide == Some(Decide::Keep) {
        return Ok(done(
            RetireOutcome::Kept,
            format!("kept {wt}: decided keep; pane and tree untouched"),
        ));
    }
    if !Path::new(&wt).exists() {
        return gone(h, &wt).await;
    }
    // Another tree at the path its spawn names (#2795): the agent retires, the tree stays.
    let owner = [sp.request.agent.clone()];
    let key = crate::state::worktree_key(h.host, &wt);
    let orphaned = h.state.worktrees.get(&key).and_then(|w| w.orphaned);
    if let Some(why) = not_theirs(h.state, &owner, &wt, orphaned) {
        let pane = sp.result().and_then(|r| r.pane.clone());
        return close_then_leave(&Leave {
            state: h.state,
            host: h.host,
            agent: &sp.request.agent,
            pane: pane.as_deref(),
            sock: h.sock.as_ref(),
            decide: h.decide,
            recheck: h.recheck,
            rule: h.rule,
            left_tree: None,
            left: format!("{wt}: {why}"),
        })
        .await;
    }
    let registered = h
        .machine
        .as_deref()
        .map(crate::fleet_config::registered)
        .transpose()?
        .and_then(|mut r| r.remove(&repo));
    let checkout = checkout_for(&repo, registered, h.cwd_checkout.clone())?;
    let (cfg, _) = crate::fleet_config::load_in(&checkout, h.machine.as_deref())?;
    let home = crate::tmpdir::home();
    let patches = patches_dir(cfg.retire_patches.as_deref(), home.as_deref(), h.data_dir)?;
    let cache = crate::cache::root()
        .map(|root| crate::cache::owned_by(h.state, h.host, &root, &sp.request.agent, true))
        .unwrap_or_default();
    let extra = extras(
        h.state,
        &clones(h.state, h.host, &checkout),
        &wt,
        &sp.request.agent,
    );
    let merged = |t: &Path, sha: &str| {
        merged_head(t, &repo, sha)
            || heard(
                reviewed::saved(h.state, Some(&sp.request.agent), &repo, t, sha),
                silent,
            )
    };
    let looks = containers::Looks::default();
    let who = Some(sp.request.agent.as_str());
    let own = script_of(Some(&cfg), &checkout);
    let (script, unhooked) = judged_by(own, &looks, h.state, who, &repo, Path::new(&wt)).await;
    let cmd = format!("agent-fleet retire {agent}");
    let transcripts =
        crate::transcripts::for_agent_here(&cfg, Some(sp.request.profile.as_str()), &wt);
    let devin = crate::devin::sessions_of(&cfg, Some(sp), &wt);
    let decide = h.decide.or(Some(Decide::Save));
    let plan = Plan {
        checkout: &checkout,
        script,
        unhooked,
        base: &cfg.base,
        patches: &patches,
        decide_cmd: &cmd,
        cache: &cache,
        extra: &extra.take,
        unproven: &extra.kept,
        merged: &merged,
        reviewer: h.state.reviewer_record(sp) || unhooked.is_some(),
        own: !sp.request.in_place && !crate::state::borrowed(h.state, sp),
        transcripts: &transcripts,
        devin: &devin,
        protect: Some(protect_for(h.state, h.host, Some(&sp.request.agent))),
        agent: Some(&sp.request.agent),
    };
    // Locked, then read, all BEFORE the pane closes: a refusal leaves the agent up and starts no
    // host retire; the host's retire of the close that does follow waits on these locks and finds
    // the tree gone.
    let (_a, b) = locks(&checkout, Path::new(&wt), WAIT).await?;
    keep_reflog(Path::new(&wt), h.data_dir, &sp.request.agent);
    let (outcome, clean) = match assess(&plan, &wt, decide) {
        Ready::Gone => return gone(h, &wt).await,
        Ready::Kept => (Outcome::Kept, Clean::default()),
        Ready::Refused(why) => (Outcome::Refused(why), Clean::default()),
        Ready::Go => {
            if h.rule
                && let Some(why) = rule_refuses(Path::new(&wt), &merged, plan.reviewer)
            {
                let why = rule_leaves(&wt, &why);
                return Ok(Done {
                    ok: false,
                    outcome: RetireOutcome::Refused,
                    blocked: Some(blocked(h.state, sp, &repo, issue, &why)),
                    text: why,
                    cleared: Cleared::default(),
                });
            }
            let recorded = sp.result().and_then(|r| r.pane.as_deref());
            let pane = pane_of(h.state, &sp.request.agent, recorded);
            let up = h.state.agents.contains_key(&sp.request.agent);
            let step = pane_step(up, pane.as_deref(), h.sock.as_ref())
                .map_err(|e| anyhow::anyhow!("refusing to retire {wt}: {e}; nothing removed"))?;
            // A handoff that could not close the replaced pane left a writer in this tree
            // (#652): it goes first — a refusal must leave every pane up.
            let superseded = superseded_up_in(h.state, h.host, &wt, &sp.request.agent);
            let closing = Closing {
                state: h.state,
                host: h.host,
                agents: std::iter::once(sp.request.agent.as_str())
                    .chain(superseded.iter().map(|(id, _)| *id))
                    .collect(),
                panes: pane
                    .as_deref()
                    .into_iter()
                    .chain(superseded.iter().filter_map(|(_, p)| *p))
                    .collect(),
                sock: h.sock.as_ref(),
                rule: h.rule,
            };
            let bare = match clear_to_close(&plan, &wt, &closing).await {
                Ok(bare) => bare,
                Err(why) => {
                    return Ok(Done {
                        ok: false,
                        outcome: RetireOutcome::Refused,
                        blocked: Some(blocked(h.state, sp, &repo, issue, &why)),
                        text: why,
                        cleared: Cleared::default(),
                    });
                }
            };
            // Last thing before the panes: the locks and the assessment take minutes.
            if let Some(d) = refused_by(h.recheck).await {
                return Ok(d);
            }
            no_drafts(h.state, &superseded, h.sock.as_ref())
                .await
                .map_err(|e| anyhow::anyhow!("refusing to retire {wt}: {e:#}; nothing removed"))?;
            // Held before any pane closes: a close takes a scratch nothing holds (#1482).
            if let Err(e) = hold_scratch(h.names, h.state, &sp.request.agent, &wt) {
                let why = format!("refusing to retire {wt}: {e}; nothing removed");
                return Ok(Done {
                    ok: false,
                    outcome: RetireOutcome::Refused,
                    blocked: Some(blocked(h.state, sp, &repo, issue, &why)),
                    text: why,
                    cleared: Cleared::default(),
                });
            }
            close_bare(&bare, h.sock.as_ref(), &wt, None).await?;
            for (id, pane) in &superseded {
                close_pane(h.state, id, *pane, h.sock.as_ref())
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!("refusing to retire {wt}: {e:#}; nothing removed")
                    })?;
            }
            if let Some((p, s)) = step
                && let Err(e) = close_up(h.state, &sp.request.agent, p, s).await
            {
                bail!(
                    "refusing to retire {wt}: {agent} is up and its pane {p} did not close ({e:#}); nothing removed"
                );
            }
            // The retiring agent's detached jobs go before the tree (#449).
            let mut notes = stop_detached(h.state, h.host, &sp.request.agent).await;
            for (id, _) in &superseded {
                notes.extend(stop_detached(h.state, h.host, id).await);
            }
            let (o, mut clean) = finish(&plan, &wt, decide, &b).await?;
            if !notes.is_empty() {
                clean.stopped = match (notes.join("; "), clean.stopped) {
                    (n, s) if s.is_empty() => n,
                    (n, s) => format!("{n}; {s}"),
                };
            }
            (o, clean)
        }
    };
    if matches!(
        outcome,
        Outcome::Retired | Outcome::Stashed(_) | Outcome::Gone
    ) {
        delete_held_scratch(h.state, h.host, &sp.request.agent, &wt).await;
    }
    let tail = match clean.text() {
        t if t.is_empty() => String::new(),
        t => format!(" ({t})"),
    };
    let cleared = clean.all_cleared();
    let freed = |d: Done| Done {
        cleared: cleared.clone(),
        ..d
    };
    let hears = clean.lead_hears();
    let mut d = match outcome {
        Outcome::Retired => freed(done(RetireOutcome::Retired, format!("retired {wt}{tail}"))),
        Outcome::Stashed(f) => freed(done(
            RetireOutcome::Stashed,
            format!("stashed {wt}'s uncommitted changes in {f} (on this host)\nretired {wt}{tail}"),
        )),
        Outcome::Kept => done(
            RetireOutcome::Kept,
            format!("kept {wt}: decided keep, nothing removed"),
        ),
        Outcome::Gone => gone_done(
            &wt,
            &clean.stopped,
            &saved_work(
                Ok(patches.clone()),
                &wt,
                Some(sp.since),
                &names_of(&wt, Some(sp)),
            ),
        ),
        Outcome::Refused(why) => Done {
            ok: false,
            outcome: RetireOutcome::Refused,
            blocked: Some(blocked(h.state, sp, &repo, issue, &why.to_string())),
            text: why.to_string(),
            cleared: Cleared::default(),
        },
    };
    if let Some(why) = hears
        && d.blocked.is_none()
    {
        d.blocked = Some(blocked(h.state, sp, &repo, issue, &why));
    }
    Ok(d)
}

/// The recorded tree is already gone: a pane still up is closed before the agent counts as
/// retired — a replaced incarnation left up in it (#652) is closed the same way.
async fn gone(h: &Here<'_>, wt: &str) -> Result<Done> {
    let agent = &h.sp.request.agent;
    let superseded = superseded_up_in(h.state, h.host, wt, agent);
    let recorded = h.sp.result().and_then(|r| r.pane.as_deref());
    let pane = pane_of(h.state, agent, recorded);
    let step = pane_step(
        h.state.agents.contains_key(agent),
        pane.as_deref(),
        h.sock.as_ref(),
    )
    .map_err(|e| anyhow::anyhow!("{agent}: {e}; nothing closed"))?;
    if let Some(d) = refused_by(h.recheck).await {
        return Ok(d);
    }
    no_drafts(h.state, &superseded, h.sock.as_ref())
        .await
        .map_err(|e| anyhow::anyhow!("{e:#}; nothing closed"))?;
    for (id, pane) in &superseded {
        close_pane(h.state, id, *pane, h.sock.as_ref())
            .await
            .map_err(|e| anyhow::anyhow!("{e:#}; nothing closed"))?;
    }
    if let Some((p, s)) = step {
        close_up(h.state, agent, p, s)
            .await
            .with_context(|| format!("{agent}: pane {p} did not close"))?;
    }
    let mut notes = stop_detached(h.state, h.host, agent).await;
    for (id, _) in &superseded {
        notes.extend(stop_detached(h.state, h.host, id).await);
    }
    let saved = saved_work(
        patches_of_spawn(h),
        wt,
        Some(h.sp.since),
        &names_of(wt, Some(h.sp)),
    );
    Ok(gone_done(wt, &notes.join("; "), &saved))
}

/// Where this retire's `stash` writes, for an answer that stashes nothing.
fn patches_of_spawn(h: &Here<'_>) -> Result<PathBuf> {
    let repo = &h.sp.request.repo;
    let registered = h
        .machine
        .as_deref()
        .map(crate::fleet_config::registered)
        .transpose()?
        .and_then(|mut r| r.remove(repo));
    let checkout = checkout_for(repo, registered, h.cwd_checkout.clone())?;
    // None at all is no error here: `--worktree` stashes without one too.
    let named = |d: &Path| d.join("fleet.toml").exists();
    let cfg = if named(&checkout.join(".agent-fleet")) || h.machine.as_deref().is_some_and(named) {
        Some(crate::fleet_config::load_in(&checkout, h.machine.as_deref())?.0)
    } else {
        None
    };
    let home = crate::tmpdir::home();
    let patches = cfg.as_ref().and_then(|c| c.retire_patches.as_deref());
    patches_dir(patches, home.as_deref(), h.data_dir)
}

/// The names a sweep may have saved `wt`'s commits under: its directory's and its branch's.
fn names_of<'a>(wt: &'a str, sp: Option<&'a crate::state::Spawn>) -> Vec<&'a str> {
    let dir = Path::new(wt).file_name().and_then(|n| n.to_str());
    let branch = sp.map(|s| {
        let answered = s.result().and_then(|r| r.branch.as_deref());
        answered.unwrap_or(&s.request.branch)
    });
    dir.into_iter()
        .chain(branch.filter(|b| !b.is_empty()))
        .collect()
}

/// The tree was already gone. `notes` says what stopping the agent's jobs came to: the fold
/// drops its keeps on this answer, so a process left running must be named here.
fn gone_done(wt: &str, notes: &str, saved: &str) -> Done {
    let tail = match notes {
        "" => String::new(),
        n => format!(" ({n})"),
    };
    done(
        RetireOutcome::Gone,
        format!("{wt} was already retired{tail}{saved}"),
    )
}

/// The BLOCKED message a refused retire sends the agent's lead.
fn blocked(
    state: &crate::state::State,
    sp: &crate::state::Spawn,
    repo: &str,
    issue: Option<u64>,
    why: &str,
) -> crate::event::MsgSent {
    crate::event::MsgSent {
        to: crate::state::lead_now(state, sp),
        kind: "BLOCKED".into(),
        reference: issue.map_or_else(|| repo.to_string(), |n| format!("{repo}#{n}")),
        text: why.to_string(),
        closes: Vec::new(),
        group: None,
        answer_by: None,
    }
}

/// Whether `s` made the tree at `real` on `host`: a path is one place on one host, so another
/// host's spawn proves nothing here.
pub(crate) fn made_here(s: &crate::state::Spawn, host: &str, real: &str) -> bool {
    s.request.host == host && s.fleet_made().is_some_and(|w| crate::scan::real(w) == real)
}

/// Why the worktree at `wt` on `host` goes only on a person's yes, whatever agent asks (#2968): it is from
/// before the fleet, and no spawn's answer names it as the fleet's.
pub(crate) fn needs_yes(state: &crate::state::State, host: &str, wt: &str) -> Option<String> {
    let why = old_here(state, host, wt)?;
    Some(format!(
        "{wt} is {}: no agent removes it. It goes only on a person's yes: \"Delete\" on the one \
         card about such worktrees, which the host carries out itself, or their own `git worktree \
         remove`",
        why.reason()
    ))
}

/// The worktree at `wt` on `host` is from before the fleet, and no spawn's answer names it as the
/// fleet's: why it stays.
pub(crate) fn old_here(
    state: &crate::state::State,
    host: &str,
    wt: &str,
) -> Option<crate::sweep::Keep> {
    let real = crate::scan::real(wt);
    let spawned = (state.spawns.values()).any(|s| made_here(s, host, &real));
    crate::sweep::before_fleet(wt).filter(|_| !spawned)
}

/// The spawn whose record names the tree at `wt` on `host`, else the one its marker names: it is
/// the reviewer's answer and the profile `[retire] transcripts` is read from.
fn maker_of<'a>(
    state: &'a crate::state::State,
    host: &str,
    wt: &str,
    marked: Option<&str>,
) -> Option<&'a crate::state::Spawn> {
    (state.spawns.values())
        .filter(|s| {
            s.request.host == host
                && !crate::state::borrowed(state, s)
                && s.result()
                    .and_then(|r| r.worktree.as_deref())
                    .is_some_and(|w| crate::scan::real(w) == wt)
        })
        .max_by_key(|s| s.since)
        .or_else(|| marked.and_then(|a| crate::state::find_spawn(state, a)))
}

/// The two events of a spawn on `host` whose answer names a tree it made at `wt`: a failed one,
/// which proves the making and claims nothing.
#[cfg(test)]
pub(crate) fn spawned_at(host: &str, wt: &str) -> [crate::event::Event; 2] {
    use crate::event::{Actor, ActorKind, Envelope, Known};
    let agent = format!("agent:{host}/s/maker");
    let by = || Actor {
        kind: ActorKind::Host,
        id: format!("host:{host}"),
    };
    let ask = serde_json::from_value(serde_json::json!({
        "name": "maker", "agent": agent, "host": host, "session": "s", "repo": "o/r",
        "branch": "feat", "profile": "p", "brief": "x", "why": "t",
    }));
    let ask = Envelope::new(by(), "p", Known::SpawnRequested(Box::new(ask.unwrap())));
    let answer = Known::SpawnResult(crate::event::SpawnResult {
        branch: None,
        agent,
        ok: false,
        pane: None,
        worktree: Some(wt.into()),
        error: Some("its agent did not start".into()),
        model: None,
    });
    let answer = Envelope::new(by(), "p", answer).re(&ask.id);
    [ask.into_event(), answer.into_event()]
}

/// `agent-fleet retire --worktree <path>`: the retire for the agent the fleet never spawned —
/// a pane started by hand leaves no record `retire <agent>` can follow. Same machinery
/// (locks, assess, `guarded` with its wait, leftover stops and freed report), minus the pane
/// step nothing recorded; the safety gates are that the path is a real linked worktree (its
/// own checkout answers `worktree list`), not a main checkout, and nobody up claims it.
pub async fn run_path(h: &PathArgs<'_>) -> Done {
    run_path_after(h, None).await
}

/// What a removal writes first, past the refusals and under the retire's locks.
pub type Before<'a> = &'a (dyn Fn() -> Result<(), String> + Sync);

/// `run_path` with `before` run between the two.
pub async fn run_path_after(h: &PathArgs<'_>, before: Option<Before<'_>>) -> Done {
    match try_path(h, None, None, None, before).await {
        Ok(d) => d,
        Err(e) => done(RetireOutcome::Refused, format!("{e:#}")),
    }
}

/// What `run_path` needs: the caller's view of fleet state, where the machine's registered
/// checkouts live and the instance's data dir (stash patches land there when fleet.toml does
/// not name `retire_patches`).
pub struct PathArgs<'a> {
    pub state: &'a crate::state::State,
    pub wt: &'a str,
    pub host: &'a str,
    pub decide: Option<Decide>,
    pub machine: Option<PathBuf>,
    pub data_dir: &'a Path,
    /// A rule asked (`retire.requested.rule`), not a person: an up pane closes only over a
    /// tree left behind proven clean and pushed (#903).
    pub rule: bool,
    /// The host's record gives the tree up (`leftovers::may_give_up`): it stands in for the
    /// proof that the fleet made it (#1830). The pids are the idle shells outside every pane
    /// (`close_idle_shells`) the removal leaves running.
    pub given_up: Option<&'a [u32]>,
    /// A person said yes to this tree: their own command at a terminal, or the operator's give
    /// up on the card. Without it one from before the fleet stays (`needs_yes`).
    pub persons_yes: bool,
    /// The repo's PRs `attributed`'s record proof checks the head branch on: `gh pr list`
    /// in the binary (empty when it cannot answer), a stub in tests (#903).
    pub prs: &'a (dyn Fn(&str) -> Vec<crate::worktree::Pr> + Sync),
}

/// An up agent on this host whose spawn record no longer proves a tree (it aged out, or is not
/// the one that made the tree), and the tree its first cwd is in when it has one (#390, #903).
#[derive(Debug)]
pub struct Unrecorded {
    pub agent: String,
    pub pane: Option<String>,
    /// The toplevel of the pane's first cwd; `None` when the host wrote none — a pane with no
    /// recorded tree still retires: the pane closes and the agent is down, the tree (if any)
    /// is left and named (#903).
    pub tree: Option<String>,
}

/// The `Unrecorded` that `name` (full id or short name) on `host` proves; `Ok(None)` when no
/// agent by that name is up here, and `Err` when a short name names more than one.
/// `tree` is whatever the pane's first cwd resolves to — the fleet-made proof is `try_path`'s,
/// not this lookup's.
pub fn unrecorded(
    state: &crate::state::State,
    name: &str,
    host: &str,
) -> std::result::Result<Option<Unrecorded>, String> {
    let found: Vec<_> = state
        .agents
        .iter()
        .filter(|(id, a)| {
            a.host == host && (id.as_str() == name || crate::agent_id::short(id) == name)
        })
        .collect();
    let (id, a) = match found[..] {
        [] => return Ok(None),
        [one] => one,
        _ => {
            let ids: Vec<&str> = found.iter().map(|(id, _)| id.as_str()).collect();
            return Err(format!(
                "{name} names {} agents ({}): use the full id",
                ids.len(),
                ids.join(", ")
            ));
        }
    };
    // The first cwd may sit inside the tree: the tree is its toplevel.
    let tree = state.first_cwd.get(id).map(|cwd| {
        git(Path::new(cwd), &["rev-parse", "--show-toplevel"])
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| cwd.clone())
    });
    Ok(Some(Unrecorded {
        agent: id.clone(),
        pane: a.pane.clone(),
        tree,
    }))
}

/// The flags `retire <name>` carries into the request it writes, bundled so the signature
/// stays small.
#[derive(Debug, Clone, Copy, Default)]
pub struct How<'a> {
    /// `--decide`: the human's answer to dirt the retire would otherwise refuse on.
    pub decide: Option<Decide>,
    /// `--replace-lead`: the standing lead goes because a handoff moved its role (#699).
    pub replace_lead: Option<&'a str>,
    /// `--pane-only`: close only the pane of an agent a handoff replaced (#699).
    pub pane_only: bool,
}

/// The `retire.requested` `agent-fleet retire <name>` writes. Every retire by agent name goes
/// through the hub, also on the agent's own host: the hub's fold pins the life the request is
/// about, and only that host may answer it. `fallback_project` is the CLI's project for an
/// unrecorded agent, whose spawn record (and its project) is gone; `by` is the asker's
/// resolved agent id — an agent with no spawn record and no fleet role only its lead or a
/// root coordinator may retire (#903).
pub fn request(
    state: &crate::state::State,
    name: &str,
    here: &str,
    how: How<'_>,
    fallback_project: &str,
    by: &str,
) -> Result<(String, crate::event::RetireRequested)> {
    let How {
        decide,
        replace_lead,
        pane_only,
    } = how;
    let decide = decide.map(|d| d.to_string());
    let replace_lead = replace_lead.map(str::to_string);
    if let Some(sp) = crate::state::find_spawn(state, name) {
        // A short name is reused across hosts: never retire an agent by a name that also names
        // another one.
        let mut same: Vec<&str> = state
            .spawns
            .values()
            .filter(|o| crate::agent_id::short(&o.request.agent) == name)
            .map(|o| o.request.agent.as_str())
            .collect();
        same.sort();
        same.dedup();
        if same.len() > 1 {
            bail!(
                "{name} names {} agents ({}): use the full id",
                same.len(),
                same.join(", ")
            );
        }
        // `--pane-only` is the close a handoff could not land (#699): only an agent a handoff
        // replaced may take it — its worktree is the replacement's, nothing else may go.
        if pane_only && state.superseded(&sp.request.agent).is_none() {
            bail!(
                "{name}: --pane-only is for an agent a handoff replaced; a plain `agent-fleet retire {name}` retires its worktree too"
            );
        }
        return Ok((
            sp.project.clone(),
            crate::event::RetireRequested {
                agent: sp.request.agent.clone(),
                host: sp.request.host.clone(),
                decide,
                rule: None,
                replace_lead,
            },
        ));
    }
    // `--pane-only` needs the spawn record that proves a handoff replaced the agent (#699);
    // with it gone nothing shows the worktree is a replacement's.
    if pane_only {
        bail!(
            "{name} has no spawn record that shows a handoff replaced it; nothing retires --pane-only"
        );
    }
    // The record aged out (#390), or never named a tree: an agent up here still retires by
    // name — the pane closes and the agent is marked down, and whatever tree it left is named
    // in the answer (#903). The host proves what it may remove when it serves the request.
    let Some(u) = unrecorded(state, name, here).map_err(anyhow::Error::msg)? else {
        bail!(
            "{name} has no spawn record and is not up on this host; `agent-fleet retire --worktree <path>` retires a tree by path"
        );
    };
    // An agent the fleet has no record of — no spawn, no role — only the fleet's own may ask
    // to retire: the agent itself, or a lead it answers to, or a root coordinator. Any other
    // agent's unrecorded pane is not a person's to close by another agent's ask (#903).
    if !state.roles.contains_key(&u.agent) && by != u.agent {
        let lead = state.chain(&u.agent).contains(&by)
            || crate::doctor::escalate(state, &u.agent) == Some(by);
        let root = matches!(
            state.roles.get(by).map(|r| r.level),
            Some(crate::event::Level::RootCoordinator)
        );
        if !lead && !root {
            bail!(
                "{name} has no spawn record or fleet role, and {by} is neither its lead nor a root coordinator: they may retire it, not this ask"
            );
        }
    }
    Ok((
        fallback_project.to_string(),
        crate::event::RetireRequested {
            agent: u.agent,
            host: here.to_string(),
            decide,
            rule: None,
            replace_lead,
        },
    ))
}

/// Whether `agent` is the standing lead a retire refuses without `--replace-lead`: a
/// handoff-replaced incarnation is not it — the role moved with the work (#699). The CLI's
/// early answer and the host's `try_here` both ask this.
pub fn standing_lead(state: &crate::state::State, agent: &str) -> bool {
    state.standing_lead(agent)
}

/// Why `retire <name>` must not ask `host` now: only its host agent can answer, and it has sent
/// no health lately. `agent` is the full id, which names the herdr session to restart it for.
pub fn unheard(
    state: &crate::state::State,
    agent: &str,
    host: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    if state
        .hosts
        .get(host)
        .is_some_and(|h| now - h.ts <= chrono::Duration::minutes(3))
    {
        return None;
    }
    let session = agent.split('/').nth(1).unwrap_or("<session>");
    Some(format!(
        "no health from {host} in 3 min, so nothing was asked. Restart its host agent on {host} (its service, or `agent-fleet host --herdr-socket <socket> --session {session}`), then run this again"
    ))
}

/// `retire <name>` for an `Unrecorded` agent: the `--worktree` retire of its tree, with the
/// agent's own claim on it allowed and its pane closed once the tree is read and found ready —
/// a refusal leaves the agent up, as for a recorded spawn. A standing lead is always refused.
#[cfg(test)]
pub async fn run_unrecorded(u: &Unrecorded, h: &PathArgs<'_>, sock: Option<&Mux>) -> Done {
    run_unrecorded_rechecked(u, h, sock, None, None).await
}

/// `run_unrecorded` with the host's stale-request check once its locks are held. With no
/// recorded tree at all the retire is the pane close, and the answer says so (#903).
async fn run_unrecorded_rechecked(
    u: &Unrecorded,
    h: &PathArgs<'_>,
    sock: Option<&Mux>,
    recheck: Option<Recheck<'_>>,
    names: Option<Names<'_>>,
) -> Done {
    if matches!(
        h.state.roles.get(&u.agent).map(|r| r.level),
        Some(crate::event::Level::DomainLead | crate::event::Level::RootCoordinator)
    ) {
        return done(
            RetireOutcome::Refused,
            "standing lead; leads are not retired (its spawn record aged out, so not by name even with --replace-lead)",
        );
    }
    if u.tree.is_none() {
        return match close_then_leave(&Leave {
            state: h.state,
            host: h.host,
            agent: &u.agent,
            pane: u.pane.as_deref(),
            sock,
            decide: h.decide,
            recheck,
            rule: h.rule,
            left_tree: None,
            left: "no worktree is recorded for it".into(),
        })
        .await
        {
            Ok(d) => d,
            Err(e) => done(RetireOutcome::Refused, format!("{e:#}")),
        };
    }
    match try_path(h, Some((u, sock)), recheck, names, None).await {
        Ok(d) => d,
        Err(e) => done(RetireOutcome::Refused, format!("{e:#}")),
    }
}

/// Closes the pane of an `Unrecorded` agent, or says why nothing is removed.
async fn close_unrecorded(
    state: &crate::state::State,
    u: &Unrecorded,
    sock: Option<&Mux>,
    wt: &str,
) -> Result<()> {
    let (p, s) = match (u.pane.as_deref(), sock) {
        (Some(p), Some(s)) => (p, s),
        (None, _) => bail!(
            "refusing to retire {wt}: {} is up and its presence names no pane; nothing removed",
            u.agent
        ),
        (_, None) => bail!(
            "refusing to retire {wt}: {} is up and there is no herdr here (HERDR_SOCKET_PATH unset); nothing removed",
            u.agent
        ),
    };
    close_up(state, &u.agent, p, s).await.with_context(|| {
        format!(
            "refusing to retire {wt}: {} is up and its pane {p} did not close; nothing removed",
            u.agent
        )
    })?;
    Ok(())
}

/// Why a rule may not take the agent's own `tree` for what its HEAD holds, and what ends it.
/// A repository that names no remote can push nothing, so there the checkout's branch is the
/// proof; a local branch alone is none.
fn rule_refuses(tree: &Path, merged: &MergedHead<'_>, reviewer: bool) -> Option<String> {
    match git(tree, &["remote"]) {
        Some(remotes) if remotes.trim().is_empty() => not_in_checkout(tree),
        Some(_) => unpushed(tree, merged, reviewer)
            .map(|why| format!("{why}: push them, or merge their pull request")),
        None => Some("remotes git could not read".into()),
    }
}

/// Why `tree`'s HEAD is not in the branch its main checkout is on, by ancestry or by content (a
/// squash), and what ends it. `None` also for a tree with no commit of its own.
fn not_in_checkout(tree: &Path) -> Option<String> {
    let base = main_of(tree).and_then(|main| git(&main, &["symbolic-ref", "-q", "HEAD"]));
    let Some(base) = base else {
        return Some("no remote, and a checkout whose branch cannot be told".into());
    };
    let base = base.trim();
    let name = base.strip_prefix("refs/heads/").unwrap_or(base);
    // On that very branch (forced), the tree would be its own proof.
    if git(tree, &["symbolic-ref", "-q", "HEAD"]).is_some_and(|own| own.trim() == base) {
        return Some(format!(
            "no remote, and it is on `{name}` itself, which proves nothing of its commits"
        ));
    }
    let ahead = git(tree, &["rev-list", "--count", "HEAD", "--not", base]);
    let diff = |range: &[&str]| {
        git(
            tree,
            // A submodule's pointer is work too, whatever the config hides.
            &[
                &[
                    "diff",
                    "--name-only",
                    "--no-renames",
                    "--ignore-submodules=none",
                ],
                range,
            ]
            .concat(),
        )
    };
    let n = match ahead.as_deref().map(str::trim) {
        Some("0") => return None,
        Some(n) => n,
        None => return Some("commits git could not read".into()),
    };
    let since = format!("{base}...HEAD");
    match (diff(&[&since]), diff(&[base, "HEAD"])) {
        (Some(changed), Some(differs))
            if crate::scan::own_changes(&changed, &differs)
                .next()
                .is_none() =>
        {
            None
        }
        _ => Some(format!(
            "{n} commit{} not in `{name}`, and no remote: merge the branch into `{name}`",
            if n == "1" { "" } else { "s" }
        )),
    }
}

/// What a rule's retire says when `rule_refuses` stops it.
fn rule_leaves(wt: &str, why: &str) -> String {
    format!("{wt} is left, and its pane: the rule takes no tree with {why}")
}

/// The tree a retire leaves behind, and the merged-PR-head test its unpushed commits are
/// judged by. A rule-driven retire (`retire.requested.rule`) may close the pane over it only
/// once `live_work` proves it clean and pushed; a person's `retire <agent>` may still close
/// (#903).
struct LeftTree<'a> {
    tree: &'a str,
    merged: &'a MergedHead<'a>,
}

/// Why `tree` still holds work a rule-driven retire may not leave behind: git cannot prove it
/// clean, commits sit on no remote and no merged PR holds its HEAD, or changes are uncommitted.
/// `None` — clean and pushed — lets the pane close (#903).
fn live_work(tree: &Path, merged: &MergedHead<'_>) -> Option<String> {
    if !tree.join(".git").exists() {
        return Some("it is no git worktree".into());
    }
    if let Some(why) = unpushed(tree, merged, false) {
        return Some(why);
    }
    match changes(tree, "origin/main", &branch_of(tree), false) {
        Ok(found) if found.is_empty() => None,
        Ok(found) => Some(format!(
            "{} {}{}",
            found.len(),
            crate::sweep::Phrase::Uncommitted,
            if found.len() == 1 { "" } else { "s" }
        )),
        Err(e) => Some(format!("{e:#}")),
    }
}

/// Why `tree`'s HEAD is work only this machine has: commits on no remote and in no merged PR,
/// or git cannot say. A local branch is no proof here: `git worktree remove` keeps the commit,
/// but nobody was asked to leave it unpushed (#2215). For a `reviewer`, a HEAD its remote
/// advertises (a fork's PR head) counts as on it, as in `pushed_clean`.
fn unpushed(tree: &Path, merged: &MergedHead<'_>, reviewer: bool) -> Option<String> {
    let head = git(tree, &["rev-parse", "HEAD"]);
    let ahead = git(tree, &["rev-list", "--count", "HEAD", "--not", "--remotes"]);
    match (&head, &ahead) {
        (Some(h), Some(n))
            if n.trim() != "0"
                && !(reviewer && head_advertised(tree))
                && !merged(tree, h.trim()) =>
        {
            let n = n.trim();
            Some(format!(
                "{n} commit{} {}",
                if n == "1" { "" } else { "s" },
                crate::sweep::Phrase::NoRemote
            ))
        }
        (Some(_), Some(_)) => None,
        _ => Some("git could not read its commits".into()),
    }
}

/// The pane close of a retire that takes no tree — the agent's tree is nothing this retire may
/// remove (#903): the agent still answers retired and `left` says what stayed and why.
/// `decide: keep` keeps the pane too. On a down agent a leftover pane is closed only when no
/// `returning` marks it due back (#699); an up agent whose pane or socket cannot be named
/// refuses, as `pane_step` always has. A rule-driven request closes an up pane only over a
/// tree proven clean and pushed; a person's ask still closes it.
struct Leave<'a> {
    state: &'a crate::state::State,
    host: &'a str,
    agent: &'a str,
    pane: Option<&'a str>,
    sock: Option<&'a Mux>,
    decide: Option<Decide>,
    recheck: Option<Recheck<'a>>,
    /// A rule asked (`retire.requested.rule`), not a person: live work in the tree left
    /// behind keeps the pane.
    rule: bool,
    /// The tree left and its merged-head test; `None` when nothing names one — a rule then
    /// cannot prove the work it would abandon and refuses.
    left_tree: Option<LeftTree<'a>>,
    /// `left` in the answer: what stayed and why.
    left: String,
}

async fn close_then_leave(l: &Leave<'_>) -> Result<Done> {
    let short = crate::agent_id::short(l.agent);
    if l.decide == Some(Decide::Keep) {
        return Ok(done(
            RetireOutcome::Kept,
            format!("kept {short}: decided keep; pane untouched, and {}", l.left),
        ));
    }
    let up = l.state.agents.contains_key(l.agent);
    // #903: a rule closes no pane over work it cannot prove finished — uncommitted or
    // unpushed, or a tree nothing lets it read. A person's `retire <agent>` may still close.
    if l.rule && up {
        let why = match &l.left_tree {
            Some(lt) => live_work(Path::new(lt.tree), lt.merged),
            None => Some("no recorded tree it leaves can be read".into()),
        };
        if let Some(why) = why {
            return Ok(done(
                RetireOutcome::Refused,
                format!(
                    "{short}: {}; and {why}, so the rule leaves the pane up",
                    l.left
                ),
            ));
        }
    }
    let pane = pane_of(l.state, l.agent, l.pane);
    let step = pane_step(up, pane.as_deref(), l.sock)
        .map_err(|e| anyhow::anyhow!("{short}: {e}; nothing closed"))?;
    if let Some(d) = refused_by(l.recheck).await {
        return Ok(d);
    }
    let mut closed = "no pane to close".to_string();
    if let Some((p, s)) = step {
        close_up(l.state, l.agent, p, s)
            .await
            .with_context(|| format!("{short}: pane {p} did not close"))?;
        closed = "pane closed".into();
    } else if !up
        && !l.state.agents.returning(l.agent)
        && let (Some(p), Some(s)) = (l.pane, l.sock)
    {
        closed = close_leftover(l.state, l.agent, p, s, false)
            .await
            .with_context(|| format!("{short}: pane {p} did not close"))?;
    }
    let notes = stop_detached(l.state, l.host, l.agent).await;
    let tail = match notes.join("; ") {
        n if n.is_empty() => String::new(),
        n => format!(" ({n})"),
    };
    Ok(done(
        RetireOutcome::Retired,
        format!("{short}: {closed}; left {}{tail}", l.left),
    ))
}

/// `slug`'s PRs as `gh pr list` knows them — empty when `gh` cannot answer, which proves
/// nothing (#903).
pub(crate) fn gh_prs(slug: &str) -> Vec<crate::worktree::Pr> {
    crate::worktree::prs(slug).unwrap_or_default()
}

/// What the fleet's own records say about `wt` on `host`, past spawn records and the marker
/// (#903): `holders` — up agents whose recorded cwd (a pane's first cwd, or its live usage)
/// sits inside the tree (a pane in an enclosing directory holds nothing) — and `record` —
/// the scan's `worktree.state` for it when the records prove the fleet made it: under
/// herdr's worktree dir, not the main checkout, on the head a fleet PR ended on
/// (`PrEnded`'s own sha — never its merge commit) and on the PR's own head branch as `gh`
/// names it — a detached tree's empty branch, or `gh` not answering, proves nothing — and
/// only when no spawn was GIVEN the tree (`spawn --worktree` borrows it). It carries the
/// agentless-since clock a dead tree is retired on.
pub(crate) struct Attributed {
    pub(crate) holders: Vec<String>,
    pub(crate) record: Option<crate::state::Worktree>,
    /// #242: doctor's "remove it" proof — a herdr tree, not the main checkout, not borrowed,
    /// nothing unsaved, every commit in the default branch. It loses nothing, but it names
    /// no fleet maker, so only the explicit `retire --worktree` reads it; the host's
    /// automatic sweep reads `record` alone (a person's or another instance's clean tree
    /// looks the same).
    pub(crate) clean_in_main: bool,
}

pub(crate) fn attributed(
    s: &crate::state::State,
    host: &str,
    wt: &str,
    prs: &dyn Fn(&str) -> Vec<crate::worktree::Pr>,
) -> Attributed {
    let inside = |dir: &str| crate::scan::inside(&crate::scan::real(dir), wt);
    let mut holders: Vec<String> = s
        .agents
        .iter()
        .filter(|(_, a)| a.host == host)
        .filter(|(id, a)| {
            s.first_cwd.get(*id).map(String::as_str).is_some_and(inside)
                || a.usage
                    .as_ref()
                    .and_then(|u| u.cwd.as_deref())
                    .is_some_and(inside)
        })
        .map(|(id, _)| id.clone())
        .collect();
    holders.sort();
    // A spawn the operator handed a tree to (`--worktree`) borrowed it: whatever the scan
    // wrote later, the fleet never made it and may never remove it. `State.given` keeps the
    // set past the spawn record's day (#903); the record itself is read too, for logs folded
    // before the set existed.
    let given = s
        .given
        .iter()
        .any(|(h, w)| h == host && crate::scan::real(w) == wt)
        || s.spawns.values().any(|s| {
            s.request.host == host
                && s.request
                    .worktree
                    .as_deref()
                    .is_some_and(|w| crate::scan::real(w) == wt)
        });
    let clean_in_main = !given
        && s.worktrees.values().any(|w| {
            w.state.host == host
                && crate::scan::real(&w.state.path) == wt
                && w.state.herdr
                && crate::scan::real(&w.state.repo) != wt
                && w.state.in_main
                && w.state.unpushed == 0
                && w.state.dirty == 0
        });
    let record = s
        .worktrees
        .values()
        .find(|w| {
            w.state.host == host
                && crate::scan::real(&w.state.path) == wt
                && w.state.herdr
                && crate::scan::real(&w.state.repo) != wt
                && !given
                && crate::fleet_config::slug_of(Path::new(&w.state.repo)).is_some_and(|slug| {
                    if crate::forge::for_proof(&slug, Path::new(&w.state.repo))
                        != crate::forge::Forge::GitHub
                    {
                        return false;
                    }
                    let prefix = format!("{}#", slug.to_ascii_lowercase());
                    // `gh` must name the very PR the log ended on this head — its number,
                    // branch and tip. A tree with none, a detached HEAD's missing branch,
                    // another PR's matching branch, or `gh` not answering proves
                    // nothing (#903).
                    let ended = s.prs.iter().find_map(|(k, p)| match p {
                        crate::pr_lifecycle::PrLifecycle::Ended(e)
                            if !e.closed && k.starts_with(&prefix) && e.sha == w.state.head =>
                        {
                            k[prefix.len()..].parse::<u64>().ok()
                        }
                        _ => None,
                    });
                    match (ended, w.state.branch.as_deref()) {
                        (Some(n), Some(b)) if !b.is_empty() => prs(&slug)
                            .iter()
                            .any(|pr| pr.number == n && pr.branch == b && pr.tip == w.state.head),
                        _ => false,
                    }
                })
        })
        .cloned();
    Attributed {
        holders,
        record,
        clean_in_main,
    }
}

async fn try_path(
    h: &PathArgs<'_>,
    up: Option<(&Unrecorded, Option<&Mux>)>,
    recheck: Option<Recheck<'_>>,
    names: Option<Names<'_>>,
    before: Option<Before<'_>>,
) -> Result<Done> {
    let silent = AtomicBool::new(false);
    let got = try_path_asking(h, up, recheck, names, before, &silent).await;
    with_silence(got, &silent)
}

/// Whether a reviewed repository showed the commit; no answer is noted in `silent`.
fn heard(answer: Option<bool>, silent: &AtomicBool) -> bool {
    silent.fetch_or(answer.is_none(), Ordering::Relaxed);
    answer == Some(true)
}

async fn try_path_asking(
    h: &PathArgs<'_>,
    up: Option<(&Unrecorded, Option<&Mux>)>,
    recheck: Option<Recheck<'_>>,
    names: Option<Names<'_>>,
    before: Option<Before<'_>>,
    silent: &AtomicBool,
) -> Result<Done> {
    let me = up.map(|(u, _)| u.agent.as_str());
    if h.wt.trim().is_empty() {
        bail!("--worktree needs a path");
    }
    let tree = Path::new(h.wt);
    if !tree.exists() {
        // The tree went since `unrecorded` read its marker: the agent's pane is still up.
        let mut notes = Vec::new();
        if let Some((u, sock)) = up {
            if let Some(d) = refused_by(recheck).await {
                return Ok(d);
            }
            close_unrecorded(h.state, u, sock, h.wt).await?;
            notes = stop_detached(h.state, h.host, &u.agent).await;
        }
        // No repository to ask where its `stash` writes: the default place is looked in.
        let patches = patches_dir(None, None, h.data_dir);
        let saved = saved_work(patches, h.wt, None, &names_of(h.wt, None));
        return Ok(gone_done(h.wt, &notes.join("; "), &saved));
    }
    // A refusal with an `up` agent still retires the agent — the pane closes and the answer
    // names the tree it left and why (#903); `--worktree` keeps the plain refusal. A
    // rule-driven request may close the pane only over a tree proven clean and pushed —
    // a leave reason a transient git failure also produces is no proof.
    macro_rules! left {
        ($repo:expr, $($arg:tt)*) => {
            match up {
                Some((u, sock)) => {
                    let repo: Option<&Path> = $repo;
                    let merged = |t: &Path, sha: &str| {
                        repo.and_then(crate::fleet_config::slug_of)
                            .is_some_and(|s| merged_head(t, &s, sha))
                    };
                    return close_then_leave(&Leave {
                        state: h.state,
                        host: h.host,
                        agent: &u.agent,
                        pane: u.pane.as_deref(),
                        sock,
                        decide: h.decide,
                        recheck,
                        rule: h.rule,
                        left_tree: Some(LeftTree {
                            tree: h.wt,
                            merged: &merged,
                        }),
                        left: format!($($arg)*),
                    })
                    .await;
                }
                None => anyhow::bail!($($arg)*),
            }
        };
    }
    // The tree's own checkout answers for it: `git-common-dir` of a linked worktree is the
    // main checkout's `.git`; of a plain checkout it is the path's own `.git` — never retired.
    let common = match git(
        tree,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ) {
        Some(c) => c,
        None => left!(None, "{} is not a git worktree", h.wt),
    };
    let Some(repo) = Path::new(common.trim()).parent().map(Path::to_path_buf) else {
        left!(None, "{} is not a git worktree", h.wt);
    };
    if crate::scan::real(&repo.to_string_lossy()) == crate::scan::real(h.wt) {
        left!(
            Some(&repo),
            "{} is a main checkout: a retire only removes a linked worktree",
            h.wt
        );
    }
    let listed = git(&repo, &["worktree", "list", "--porcelain"])
        .map(|s| crate::scan::parse_worktrees(&s))
        .unwrap_or_default();
    if !listed
        .iter()
        .any(|(p, _, _)| crate::scan::real(p) == crate::scan::real(h.wt))
    {
        left!(Some(&repo), "{} is no worktree of {}", h.wt, repo.display());
    }
    let wt = crate::scan::real(h.wt);
    // What the records add past spawn results and the marker (#903): up holders by their
    // recorded cwds, and the scan's own `worktree.state` when a fleet PR ended on its head.
    let att = attributed(h.state, h.host, &wt, h.prs);
    // An incarnation a later one replaced (#640) is no holder, only a leftover pane closed
    // before the tree goes (#691): `superseded` is a positive handoff proof, so the live
    // current incarnation still refuses.
    let superseded = superseded_up_in(h.state, h.host, &wt, me.unwrap_or_default());
    let stale = |id: &str| superseded.iter().any(|(s, _)| *s == id);
    // Nobody up may claim it: not an agent's assigned worktree (its first cwd may sit inside
    // the tree), and no agent's usage puts it inside either — a live agent's tree is refused,
    // whoever made it.
    if let Some((who, _)) = h
        .state
        .assigned_worktrees(h.host)
        .into_iter()
        .filter(|(who, _)| Some(who.as_str()) != me && !stale(who))
        .find(|(_, t)| {
            t.as_deref().is_some_and(|a| {
                let a = crate::scan::real(a);
                crate::scan::inside(&wt, &a) || crate::scan::inside(&a, &wt)
            })
        })
    {
        left!(
            Some(&repo),
            "{wt} is {who}'s worktree, and {who} is up; retire {who} first, then this worktree; nothing removed"
        );
    }
    if let Some(who) = h.state.agents.iter().find_map(|(id, a)| {
        if Some(id.as_str()) == me || stale(id) {
            return None;
        }
        a.usage
            .as_ref()
            .and_then(|u| u.cwd.as_deref())
            .is_some_and(|c| crate::scan::inside(&crate::scan::real(c), &wt))
            .then_some(id)
    }) {
        left!(
            Some(&repo),
            "{wt} is {who}'s worktree, and {who} is up; retire {who} first, then this worktree; nothing removed"
        );
    }
    // A first cwd the fleet wrote names a holder the same way (#903): a pane that came up in
    // the tree, or in a checkout that holds it. `me` is the retiring agent's own claim — the
    // fleet-made proof below, not a refusal.
    if let Some(who) = att
        .holders
        .iter()
        .find(|id| Some(id.as_str()) != me && !stale(id))
    {
        left!(
            Some(&repo),
            "{wt} is {who}'s worktree, and {who} is up; retire {who} first, then this worktree; nothing removed"
        );
    }
    // A spawn in flight keeps its claim too: a handoff's request names the tree; a fresh
    // spawn's marker names the agent while its path is still unrecorded; and an answered
    // spawn whose agent is not up yet has a tree still being landed in. An agent `State::life`
    // reads dead since that record lands no more: its stale claim blocks nothing (#438,
    // #534). One that was down BEFORE the spawn is still claimed: a respawn was asked for.
    let marked = crate::scan::marked_agent(&wt);
    let now = chrono::Utc::now();
    let dead = |s: &crate::state::Spawn| {
        use crate::presence::Life;
        match h.state.life(&s.request.agent, now) {
            // Dead since this record, not an earlier life.
            Life::Down { since } | Life::Gone { since } => since >= s.answered().unwrap_or(s.since),
            Life::Retired => true,
            Life::Unknown | Life::Requested { .. } | Life::Up | Life::Retiring => false,
        }
    };
    if let Some(s) = h.state.spawns.values().find(|s| match s.result() {
        None => {
            !dead(s)
                && (s
                    .request
                    .worktree
                    .as_deref()
                    .is_some_and(|w| crate::scan::real(w) == wt)
                    || marked.as_deref() == Some(s.request.agent.as_str()))
        }
        Some(r) if r.ok => {
            !h.state.agents.contains_key(&s.request.agent)
                && !dead(s)
                && (marked.as_deref() == Some(s.request.agent.as_str())
                    || r.worktree
                        .as_deref()
                        .is_some_and(|w| crate::scan::real(w) == wt))
        }
        Some(_) => false,
    }) {
        left!(
            Some(&repo),
            "a spawn in flight ({}) already claims {wt}; nothing removed",
            s.request.agent
        );
    }
    // Only a tree the fleet made is retired by path — a spawn that was GIVEN no worktree
    // answered ok in it, the marker a spawn left in its git admin dir is there (the proof
    // `dead_worktrees` trusts), or the scan's `worktree.state` names a head a fleet PR ended
    // on (#903). A spawn INTO an existing directory is no making proof: its result names the
    // user's own tree the same way, and neither is the retiring agent's first cwd there — a
    // pane can start anywhere, while the rule is that the fleet cannot remove a tree it
    // cannot prove it made. On a worktree nobody spawned — the user's own — a retire would
    // still stop his reparented dev servers: refuse before any check that could clear the way.
    let spawned = h.state.spawns.values().any(|s| made_here(s, h.host, &wt));
    if !spawned
        && h.given_up.is_none()
        && !crate::scan::fleet_marked(&wt, Some(&repo.to_string_lossy()))
        && att.record.is_none()
        && !att.clean_in_main
    {
        left!(
            Some(&repo),
            "{wt} is no worktree the fleet made: no spawn record, marker or fleet record names it"
        );
    }
    // A record names a path, not the tree that stands there now (#2795).
    if h.given_up.is_none() {
        let mut owners: Vec<String> = h
            .state
            .spawns
            .values()
            .filter(|s| made_here(s, h.host, &wt))
            .map(|s| s.request.agent.clone())
            .chain(marked.clone())
            .chain(me.map(str::to_string))
            .collect();
        owners.sort();
        owners.dedup();
        let orphaned = att.record.as_ref().and_then(|w| w.orphaned);
        if let Some(why) = not_theirs(h.state, &owners, &wt, orphaned) {
            left!(Some(&repo), "{wt}: {why}; nothing removed");
        }
    }
    if !h.persons_yes
        && let Some(why) = needs_yes(h.state, h.host, &wt)
    {
        left!(Some(&repo), "{why}; nothing removed");
    }
    // A worktree of a plain repo (no fleet.toml anywhere) retires with the defaults:
    // `git worktree remove`, base origin/main, patches in the instance's data dir. A fleet.toml
    // that exists but does not parse is still an error, not silently skipped.
    let cfg = if repo.join(".agent-fleet/fleet.toml").exists()
        || h.machine
            .as_deref()
            .is_some_and(|m| m.join("fleet.toml").exists())
    {
        Some(crate::fleet_config::load_in(&repo, h.machine.as_deref())?.0)
    } else {
        None
    };
    let base = cfg
        .as_ref()
        .map_or_else(|| "origin/main".to_string(), |c| c.base.clone());
    let home = crate::tmpdir::home();
    let patches = patches_dir(
        cfg.as_ref().and_then(|c| c.retire_patches.as_deref()),
        home.as_deref(),
        h.data_dir,
    )?;
    // The agent being retired, else the marker's: a handoff chain's marker names its first.
    let owner = me.or(marked.as_deref());
    let cache = match (crate::cache::root(), owner) {
        (Some(root), Some(agent)) => crate::cache::owned_by(h.state, h.host, &root, agent, false),
        _ => Vec::new(),
    };
    let extra = owner
        .map(|agent| extras(h.state, &clones(h.state, h.host, &repo), &wt, agent))
        .unwrap_or_default();
    let slug = crate::fleet_config::slug_of(&repo);
    let cmd = format!("agent-fleet retire --worktree {}", h.wt);
    let maker = maker_of(h.state, h.host, &wt, marked.as_deref());
    let reviewer = maker.is_some_and(|m| h.state.reviewer_record(m));
    let who = owner.or(maker.map(|m| m.request.agent.as_str()));
    let in_reviewed = |t: &Path, sha: &str| {
        let of = slug.as_deref().unwrap_or_default();
        heard(reviewed::saved(h.state, who, of, t, sha), silent)
    };
    // The record of a reviewer ends a day after it; the proof of its HEAD does not.
    let reviewer = reviewer || reviewed::stands_on(Path::new(&wt), &in_reviewed);
    let merged = |t: &Path, sha: &str| {
        slug.as_deref().is_some_and(|r| merged_head(t, r, sha)) || in_reviewed(t, sha)
    };
    let transcripts = cfg
        .as_ref()
        .map(|c| {
            crate::transcripts::for_agent_here(c, maker.map(|s| s.request.profile.as_str()), &wt)
        })
        .unwrap_or_default();
    let looks = containers::Looks::default();
    let own = script_of(cfg.as_ref(), &repo);
    let of = slug.as_deref().unwrap_or_default();
    let (script, unhooked) = judged_by(own, &looks, h.state, who, of, Path::new(&wt)).await;
    let reviewer = reviewer || unhooked.is_some();
    // A give-up is of a clean tree: it saves nothing.
    let decide = match h.given_up {
        Some(_) => h.decide,
        None => h.decide.or(Some(Decide::Save)),
    };
    let retiring = me;
    if h.rule
        && up.is_some()
        && let Some(why) = rule_refuses(Path::new(&wt), &merged, reviewer)
    {
        return Ok(done(RetireOutcome::Refused, rule_leaves(&wt, &why)));
    }
    if !superseded.is_empty() {
        // Every pane this retire closes is read at once, before the first one goes.
        let closing = Closing {
            state: h.state,
            host: h.host,
            agents: me
                .into_iter()
                .chain(superseded.iter().map(|(id, _)| *id))
                .collect(),
            panes: up
                .and_then(|(u, _)| u.pane.as_deref())
                .into_iter()
                .chain(superseded.iter().filter_map(|(_, p)| *p))
                .collect(),
            sock: up.and_then(|(_, s)| s),
            rule: false,
        };
        let plan = Plan {
            checkout: &repo,
            script,
            unhooked,
            base: &base,
            patches: &patches,
            decide_cmd: &cmd,
            cache: &cache,
            extra: &extra.take,
            unproven: &extra.kept,
            merged: &merged,
            reviewer,
            own: false,
            transcripts: &transcripts,
            protect: Some(protect_for(h.state, h.host, retiring)),
            agent: retiring,
            devin: &[],
        };
        keep_reflog(Path::new(&wt), h.data_dir, retiring.unwrap_or("unknown"));
        if assess(&plan, &wt, decide) == Ready::Go
            && let Err(why) = clear_to_close(&plan, &wt, &closing).await
        {
            anyhow::bail!(why);
        }
        if let Some(d) = refused_by(recheck).await {
            return Ok(d);
        }
        let sock = up.and_then(|(_, s)| s);
        no_drafts(h.state, &superseded, sock)
            .await
            .map_err(|e| anyhow::anyhow!("refusing to retire {wt}: {e:#}; nothing removed"))?;
        for (id, pane) in &superseded {
            close_pane(h.state, id, *pane, sock)
                .await
                .map_err(|e| anyhow::anyhow!("refusing to retire {wt}: {e:#}; nothing removed"))?;
        }
    }
    let devin = cfg
        .as_ref()
        .map_or_else(Vec::new, |c| crate::devin::sessions_of(c, maker, &wt));
    let plan = Plan {
        checkout: &repo,
        script,
        unhooked,
        base: &base,
        patches: &patches,
        decide_cmd: &cmd,
        cache: &cache,
        extra: &extra.take,
        unproven: &extra.kept,
        merged: &merged,
        reviewer,
        own: false,
        transcripts: &transcripts,
        devin: &devin,
        protect: Some(protect_for(h.state, h.host, retiring)),
        agent: retiring,
    };
    keep_reflog(Path::new(&wt), h.data_dir, retiring.unwrap_or("unknown"));
    let (outcome, clean) = match up {
        None => {
            let leave = h.given_up.unwrap_or_default();
            guarded_leaving(&plan, &wt, decide, WAIT, leave, before, true).await?
        }
        // As `try_here`: locked and read before the pane closes, so a refusal leaves it up.
        Some((u, sock)) => {
            let (_a, b) = locks(&repo, Path::new(&wt), WAIT).await?;
            match assess(&plan, &wt, decide) {
                Ready::Gone => {
                    if let Some(d) = refused_by(recheck).await {
                        return Ok(d);
                    }
                    close_unrecorded(h.state, u, sock, &wt).await?;
                    let clean = Clean {
                        stopped: stop_detached(h.state, h.host, &u.agent).await.join("; "),
                        ..Clean::default()
                    };
                    (Outcome::Gone, clean)
                }
                Ready::Kept => (Outcome::Kept, Clean::default()),
                Ready::Refused(why) => (Outcome::Refused(why), Clean::default()),
                Ready::Go => {
                    let closing = Closing {
                        state: h.state,
                        host: h.host,
                        agents: vec![u.agent.as_str()],
                        panes: u.pane.as_deref().into_iter().collect(),
                        sock,
                        rule: h.rule,
                    };
                    let bare = match clear_to_close(&plan, &wt, &closing).await {
                        Ok(bare) => bare,
                        Err(why) => return Ok(done(RetireOutcome::Refused, why)),
                    };
                    if let Some(d) = refused_by(recheck).await {
                        return Ok(d);
                    }
                    if let Err(e) = hold_scratch(names, h.state, &u.agent, &wt) {
                        let why = format!("refusing to retire {wt}: {e}; nothing removed");
                        return Ok(done(RetireOutcome::Refused, why));
                    }
                    close_bare(&bare, sock, &wt, None).await?;
                    close_unrecorded(h.state, u, sock, &wt).await?;
                    // The retiring agent's detached jobs go before the tree (#449).
                    let notes = stop_detached(h.state, h.host, &u.agent).await;
                    // No record is left for the host's close-retire to try again.
                    let (o, mut clean) = finish(&plan, &wt, decide, &b)
                        .await
                        .with_context(|| {
                            format!(
                                "{}'s pane is closed but {wt} was not removed; retry with `agent-fleet retire --worktree {wt}`",
                                u.agent
                            )
                        })?;
                    if !notes.is_empty() {
                        clean.stopped = match (notes.join("; "), clean.stopped) {
                            (n, s) if s.is_empty() => n,
                            (n, s) => format!("{n}; {s}"),
                        };
                    }
                    (o, clean)
                }
            }
        }
    };
    if matches!(
        outcome,
        Outcome::Retired | Outcome::Stashed(_) | Outcome::Gone
    ) && let Some(agent) = owner
    {
        delete_held_scratch(h.state, h.host, agent, &wt).await;
    }
    let tail = match clean.text() {
        t if t.is_empty() => String::new(),
        t => format!(" ({t})"),
    };
    let cleared = clean.all_cleared();
    let freed = |d: Done| Done {
        cleared: cleared.clone(),
        ..d
    };
    let hears = clean.lead_hears();
    let mut d = match outcome {
        Outcome::Retired => freed(done(RetireOutcome::Retired, format!("retired {wt}{tail}"))),
        Outcome::Stashed(f) => freed(done(
            RetireOutcome::Stashed,
            format!("stashed {wt}'s uncommitted changes in {f} (on this host)\nretired {wt}{tail}"),
        )),
        Outcome::Kept => done(
            RetireOutcome::Kept,
            format!("kept {wt}: decided keep, nothing removed"),
        ),
        Outcome::Gone => {
            let saved = saved_work(Ok(patches.clone()), &wt, None, &names_of(&wt, None));
            gone_done(&wt, &clean.stopped, &saved)
        }
        Outcome::Refused(why) => {
            let mut d = done(RetireOutcome::Refused, why.to_string());
            // By path no host tells the lead: whoever ran it does (`--worktree`).
            if up.is_none() && h.given_up.is_none() {
                d.blocked = maker
                    .map(|sp| blocked(h.state, sp, &sp.request.repo, sp.request.issue, &d.text));
            }
            d
        }
    };
    if let Some(why) = hears
        && d.blocked.is_none()
    {
        d.blocked = maker.map(|sp| blocked(h.state, sp, &sp.request.repo, sp.request.issue, &why));
    }
    Ok(d)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    #[tokio::test]
    async fn retire_of_an_in_place_agent_succeeds_and_touches_no_tree() {
        use crate::state::State;
        let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "r-1", "agent": "agent:h/s/r-1", "host": "h", "session": "s", "repo": "o/r",
            "branch": "r-1", "profile": "p", "brief": "x", "why": "t", "in_place": true
        }))
        .unwrap();
        let sp = crate::state::Spawn::requested(
            request,
            "agent:h/s/me".into(),
            "p".into(),
            chrono::Utc::now(),
        );
        let state = State::default(); // agent not up: nothing to close
        let data = std::env::temp_dir();
        let here = Here {
            state: &state,
            sp: &sp,
            host: "h",
            decide: None,
            replace_lead: None,
            machine: None,
            cwd_checkout: None,
            data_dir: &data,
            sock: None,
            recheck: None,
            names: None,
            rule: false,
        };
        let d = run_here(&here).await;
        assert!(d.ok, "{}", d.text);
        assert!(d.text.contains("left alone"));
    }

    /// #1382: an adopted agent's tree is not the fleet's: retired by name, it leaves the tree.
    #[tokio::test]
    async fn retire_of_an_adopted_agent_keeps_its_tree() {
        let tree = tempfile::tempdir().unwrap();
        let wt = tree.path().to_string_lossy().into_owned();
        let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-7", "agent": "agent:h/s/dv-7", "host": "h", "session": "s",
            "repo": "o/r", "branch": "fix", "profile": "p", "brief": "", "worktree": wt, "why": "t"
        }))
        .unwrap();
        let mut sp = crate::state::Spawn::requested(
            request,
            "agent:h/s/lead".into(),
            "p".into(),
            chrono::Utc::now(),
        )
        .with_answer_for_test(
            Some(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-7".into(),
                ok: true,
                pane: None,
                worktree: Some(wt.clone()),
                error: None,
                model: None,
            }),
            None,
        );
        sp.adopted = true;
        let state = crate::state::State::default();
        let data = std::env::temp_dir();
        let d = run_here(&Here {
            state: &state,
            sp: &sp,
            host: "h",
            decide: Some(Decide::Delete),
            replace_lead: None,
            machine: None,
            cwd_checkout: None,
            data_dir: &data,
            sock: None,
            recheck: None,
            names: None,
            rule: false,
        })
        .await;
        assert!(d.ok, "{}", d.text);
        assert!(d.text.contains("left alone"), "{}", d.text);
        assert!(tree.path().exists());
    }

    /// #569: a READY reviewer in its author's tree closes its pane and leaves the tree, even
    /// with the author down, where the tree would otherwise look like the reviewer's own.
    #[tokio::test]
    async fn retire_of_a_reviewer_in_its_author_s_tree_closes_the_pane_and_keeps_the_tree() {
        use crate::state::State;
        let tree = tempfile::tempdir().unwrap();
        let wt = tree.path().to_string_lossy().into_owned();
        let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "s-rv12-01234567", "agent": "agent:h/s/s-rv12-01234567", "host": "h",
            "session": "s", "repo": "o/r", "branch": "dv-7", "profile": "sonnet", "brief": "x",
            "worktree": wt,
            "why": "agent:h/s/dv-7 READY o/r#12 at 01234567; profile devin has review = \"sonnet\""
        }))
        .unwrap();
        let sp = crate::state::Spawn::requested(
            request,
            "host:h".into(),
            "r".into(),
            chrono::Utc::now(),
        )
        .with_answer_for_test(
            Some(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/s-rv12-01234567".into(),
                ok: true,
                pane: None,
                worktree: Some(wt.clone()),
                error: None,
                model: None,
            }),
            None,
        );
        assert!(crate::state::borrowed(&crate::state::State::default(), &sp));
        let state = State::default(); // author and reviewer down
        let data = std::env::temp_dir();
        let here = Here {
            state: &state,
            sp: &sp,
            host: "h",
            decide: None,
            replace_lead: None,
            machine: None,
            cwd_checkout: None,
            data_dir: &data,
            sock: None,
            recheck: None,
            names: None,
            rule: false,
        };
        let d = run_here(&here).await;
        assert!(d.ok, "{}", d.text);
        assert!(d.text.contains("its author's tree"), "{}", d.text);
        assert!(
            d.text.contains("no pane to close"),
            "nothing was up: {}",
            d.text
        );
        assert!(tree.path().exists(), "the author's tree stays");
        // Not answered yet: its pane may still come up, so it is not called retired.
        let mut flight = sp.clone();
        flight.set_result_for_test(None);
        let d = run_here(&Here {
            sp: &flight,
            ..here
        })
        .await;
        assert!(!d.ok, "{}", d.text);
        assert!(d.text.contains("not answered yet"), "{}", d.text);
    }

    fn standing_in_place(level: crate::event::Level) -> (crate::state::Spawn, crate::state::State) {
        use crate::state::{Role, State};
        let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "lead", "agent": "agent:h/s/lead", "host": "h", "session": "s", "repo": "o/r",
            "branch": "lead", "profile": "p", "brief": "x", "why": "t", "in_place": true
        }))
        .unwrap();
        let sp = crate::state::Spawn::requested(
            request,
            "agent:h/s/me".into(),
            "p".into(),
            chrono::Utc::now(),
        );
        let mut state = State::default();
        state.roles.insert(
            sp.request.agent.clone(),
            Role {
                level,
                lead: None,
                domain: None,
                by: "agent:h/s/me".into(),
                since: chrono::Utc::now(),
            },
        );
        (sp, state)
    }

    fn lead_here<'a>(
        state: &'a crate::state::State,
        sp: &'a crate::state::Spawn,
        replace_lead: Option<&'a str>,
        data: &'a Path,
    ) -> Here<'a> {
        Here {
            state,
            sp,
            host: "h",
            decide: None,
            replace_lead,
            machine: None,
            cwd_checkout: None,
            data_dir: data,
            sock: None,
            recheck: None,
            names: None,
            rule: false,
        }
    }

    #[tokio::test]
    async fn a_standing_lead_refuses_retire_without_replace_lead() {
        for level in [
            crate::event::Level::DomainLead,
            crate::event::Level::RootCoordinator,
        ] {
            let (sp, state) = standing_in_place(level);
            let data = std::env::temp_dir();
            let d = run_here(&lead_here(&state, &sp, None, &data)).await;
            assert!(!d.ok, "{level:?}");
            assert_eq!(d.text, "standing lead; leads are not retired", "{level:?}");
        }
    }

    #[tokio::test]
    async fn replace_lead_lets_a_standing_lead_retire() {
        for level in [
            crate::event::Level::DomainLead,
            crate::event::Level::RootCoordinator,
        ] {
            let (sp, state) = standing_in_place(level);
            let data = std::env::temp_dir();
            let d = run_here(&lead_here(&state, &sp, Some("broken pane"), &data)).await;
            assert!(d.ok, "{level:?}: {}", d.text);
        }
    }

    /// #2891: a domain lead that leads nobody, long at a prompt: a rule's retire takes it over
    /// a clean tree, and leaves a changed file and a commit that is nowhere else.
    #[tokio::test]
    async fn a_lead_long_at_a_prompt_goes_by_rule_only_over_a_clean_tree() {
        for work in ["", "a changed file", "a commit"] {
            let f = fx();
            let origin = f.co.parent().unwrap().join("origin.git");
            let origin = origin.to_str().unwrap();
            sh(&f.co, &["init", "-q", "--bare", origin]);
            sh(&f.co, &["remote", "add", "origin", origin]);
            sh(&f.co, &["push", "-q", "origin", "main"]);
            let (mut sp, mut state) = standing_in_place(crate::event::Level::DomainLead);
            sp.request.worktree = Some(f.wt().into());
            let id = sp.request.agent.clone();
            let mut up = up_in(&id, f.wt()).agents.get(&id).unwrap().clone();
            up.state = crate::event::AgentState::Blocked;
            up.since = chrono::Utc::now() - chrono::Duration::minutes(20);
            up.pane = Some("p1".into());
            state.agents.insert(id.clone(), up);
            state.spawns.insert("sp".into(), sp.clone());
            match work {
                "a changed file" => f.dirty(),
                "a commit" => sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "here only"]),
                _ => {}
            }
            let (sock, _calls) = herdr_holders(f.co.parent().unwrap(), &[("p1", "lead")]);
            let data = f.co.parent().unwrap().to_path_buf();
            let mut here = lead_here(&state, &sp, None, &data);
            here.rule = true;
            here.sock = Some(sock);
            let d = run_here(&here).await;
            assert_eq!(d.ok, work.is_empty(), "{work}: {}", d.text);
        }
    }

    #[tokio::test]
    async fn the_callers_hook_keeps_commits_on_no_branch() {
        let f = fx();
        sh(&f.wt, &["checkout", "-q", "--detach"]);
        sh(
            &f.wt,
            &["commit", "-q", "--allow-empty", "-m", "on no branch"],
        );
        let wt = f.wt.to_str().unwrap();
        let wait = std::time::Duration::from_secs(5);
        let why = hold(&f.co, wt, "origin/main", Some(CALLER_HOOK), wait)
            .await
            .err()
            .unwrap();
        assert!(why.contains("commits on no branch"), "{why}");
    }

    /// #2034: a machine file that names no script needs to be no whole config; one that cannot
    /// be read keeps the trees.
    #[test]
    fn a_callers_script_is_asked_only_of_a_file_that_names_one() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, machine) = (dir.path().join("repo"), dir.path().join("machine"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&machine).unwrap();
        let file = machine.join("fleet.toml");
        for src in [
            "[repos]\n",
            "[repos]\n[retire]\nby_agents = true\n",
            "[retire]\ntranscripts = \"delete\"\n",
        ] {
            std::fs::write(&file, src).unwrap();
            assert_eq!(caller_script(&repo, Some(&machine)), Ok(None), "{src}");
        }
        // A folder under the name: no file to read.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(caller_script(&repo, Some(&machine)).is_err());
    }

    /// #2631: what a retire takes from memory is no freed disk, to this hub or an older one,
    /// which both add up every `freed <size>` of the answer.
    #[test]
    fn what_a_retire_takes_from_memory_is_no_freed_disk() {
        crate::sweep::MEMORY.set(Some("/mem".into()));
        let mut clean = Clean::default();
        assert!(!clean.on_disk(Path::new("/mem/tree"), 3_600_000_000));
        assert!(!clean.empty());
        let said = clean.text();
        assert!(
            said.starts_with("took ") && said.ends_with(" of memory"),
            "{said}"
        );
        assert_eq!(crate::freed::said_by_answer(&said), None);
        // Beside a tree on disk, the reader takes that one alone.
        assert!(clean.on_disk(Path::new("/disk/tree"), 1_000_000_000));
        clean.freed = Some(1_000_000_000);
        assert_eq!(
            crate::freed::said_by_answer(&clean.text()),
            crate::freed::said_by_answer(&freed_said(1_000_000_000, 0))
        );
        crate::sweep::MEMORY.set(None);
    }

    #[test]
    fn an_agent_or_a_shell_stands_in_a_tree_and_its_own_services_do_not() {
        let proc = |name: &str, args: &str, cwd: &str| crate::platform::Proc {
            name: name.into(),
            args: Some(args.into()),
            cwd: Some(cwd.into()),
            ..Default::default()
        };
        let table = |p| crate::scan::Procs([(900_001, p)].into());
        let none = BTreeSet::new();
        let who = |p| stands_in(&table(p), "/nowhere/t", &none);
        assert!(who(proc("claude", "claude", "/nowhere/t")).is_some());
        assert!(who(proc("zsh", "-zsh", "/nowhere/t/src")).is_some());
        assert!(who(proc("bash", "bash", "/nowhere/t")).is_some());
        assert_eq!(who(proc("bash", "bash serve.sh", "/nowhere/t")), None);
        assert_eq!(who(proc("node", "node server.js", "/nowhere/t")), None);
        assert_eq!(who(proc("zsh", "-zsh", "/nowhere/other")), None);
        let pane = BTreeSet::from([900_001]);
        let shell = table(proc("zsh", "-zsh", "/nowhere/t"));
        assert_eq!(stands_in(&shell, "/nowhere/t", &pane), None, "it closes");
    }

    #[test]
    fn the_replace_lead_reason_is_in_the_retire_request_event() {
        let body = crate::event::RetireRequested {
            agent: "agent:h/s/lead".into(),
            host: "h".into(),
            decide: None,
            rule: None,
            replace_lead: Some("broken pane".into()),
        };
        let json = serde_json::to_value(body).unwrap();
        assert_eq!(json["replace_lead"], "broken pane");
    }

    use super::*;
    use crate::event::{Envelope, RetireResult};
    use crate::retire_state::Retire;

    /// #456: a path the sweep cannot read is marked unreadable and carries its owner's
    /// uid, the two facts its one ask names.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_path_in_repos_pushed_names_the_path_and_owner() {
        let d = tempfile::tempdir().unwrap();
        sh(d.path(), &["init", "-q", "-b", "main"]);
        sh(d.path(), &["config", "maintenance.auto", "false"]);
        std::fs::write(d.path().join("a"), "a").unwrap();
        sh(d.path(), &["add", "a"]);
        sh(d.path(), &["commit", "-q", "-m", "a"]);
        // A regular file where a directory must be read is unreadable as that directory,
        // independent of the test user's privileges.
        std::fs::write(d.path().join(".git/modules"), "not a directory").unwrap();
        let err = repos_pushed(d.path(), false).unwrap_err();
        assert!(err.contains("unproven: unreadable "), "{err}");
        assert!(err.contains(".git/modules"), "{err}");
        assert!(err.contains("(owner uid "), "{err}");
    }

    pub(super) fn sh(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A checkout `co` on `main` with `a.txt`, a worktree `wt` on `feat`, and a hook `x.sh` that
    /// records its arguments and whether it inherited the lock fd, then removes the tree.
    pub(super) struct Fx {
        _d: tempfile::TempDir,
        pub(super) co: PathBuf,
        pub(super) wt: PathBuf,
        patches: PathBuf,
    }
    pub(super) fn fx() -> Fx {
        fx_hook("")
    }
    /// `fx` with `extra` shell run by the hook before it removes the tree.
    fn fx_hook(extra: &str) -> Fx {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let (co, wt) = (root.join("co"), root.join("wt"));
        std::fs::create_dir(&co).unwrap();
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["config", "maintenance.auto", "false"]);
        std::fs::write(co.join("a.txt"), "a\n").unwrap();
        sh(&co, &["add", "a.txt"]);
        sh(&co, &["commit", "-qm", "init"]);
        sh(
            &co,
            &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "feat"],
        );
        crate::sweep::made_long_ago(&wt);
        let hook = co.join("x.sh");
        crate::write_script(
            &hook,
            &format!(
                "#!/bin/sh\necho \"$@\" >> {log}/hook-args\n[ -n \"${LOCK_FD_ENV}\" ] && [ -e \"/dev/fd/${LOCK_FD_ENV}\" ] && echo inherited >> {log}/hook-fd\n{extra}\ngit worktree remove --force \"$1\"\n",
                log = root.display(),
                extra = extra
            ),
        );
        let patches = root.join("patches");
        Fx {
            _d: d,
            co,
            wt,
            patches,
        }
    }
    impl Fx {
        pub(super) fn plan(&self) -> Plan<'_> {
            Plan {
                checkout: &self.co,
                script: Some("x.sh"),
                unhooked: None,
                base: "main",
                patches: &self.patches,
                decide_cmd: "agent-fleet retire dv-1",
                cache: &[],
                extra: &[],
                unproven: &[],
                merged: &none_merged,
                reviewer: false,
                own: false,
                transcripts: &[],
                devin: &[],
                protect: Some(Box::new(|_: &crate::scan::Procs, _: u32| false)),
                agent: None,
            }
        }
        pub(super) fn wt(&self) -> &str {
            self.wt.to_str().unwrap()
        }
        fn read(&self, f: &str) -> String {
            std::fs::read_to_string(self.co.parent().unwrap().join(f)).unwrap_or_default()
        }
        fn dirty(&self) {
            std::fs::write(self.wt.join("a.txt"), "edited, nowhere else\n").unwrap();
            std::fs::write(self.wt.join("new.txt"), "untracked\n").unwrap();
        }
        /// The marker a spawn would have left — the tree's "the fleet made me" proof.
        pub(super) fn mark(&self, agent: &str) {
            let gd = crate::scan::worktree_gitdir(self.wt()).unwrap();
            std::fs::write(gd.join(crate::scan::SPAWN_MARK), agent).unwrap();
        }
    }

    #[tokio::test]
    async fn the_last_agent_of_a_handoff_chain_retires_the_tree_an_earlier_name_made() {
        // #507: the record that made the tree aged out, and the marker names that first agent.
        let f = fx();
        let id = "agent:h/s/t-4";
        f.mark("agent:h/s/t-1");
        let mut s = up_in(id, f.wt());
        let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "t-4", "agent": id, "host": "h", "session": "s", "repo": "o/r",
            "branch": "feat", "profile": "p", "brief": "x", "why": "t", "worktree": f.wt(),
            "replaces": "agent:h/s/t-3"
        }))
        .unwrap();
        let sp = crate::state::Spawn::requested(
            request,
            "agent:h/s/me".into(),
            "p".into(),
            chrono::Utc::now(),
        )
        .with_answer_for_test(
            Some(crate::event::SpawnResult {
                branch: None,
                agent: id.into(),
                ok: true,
                pane: Some("p1".into()),
                worktree: Some(f.wt().into()),
                error: None,
                model: None,
            }),
            None,
        );
        let mut replaced = sp.clone();
        replaced.request.name = "t-3".into();
        replaced.request.agent = "agent:h/s/t-3".into();
        replaced.request.replaces = None;
        replaced.handoff = crate::handoff::Handoff::Replaced {
            by: id.into(),
            old_closed: true,
            name: Default::default(),
        };
        s.spawns.insert("target".into(), replaced);
        s.agents
            .insert_away("agent:h/s/t-3".into(), chrono::Utc::now());
        s.spawns.insert("e1".into(), sp);
        let u = unrecorded(&s, id, "h")
            .unwrap()
            .expect("the first cwd names it");
        assert_eq!(u.agent, id);
        let (sock, _calls) = herdr_holders(f.co.parent().unwrap(), &[("p1", "t-4")]);
        // The lookup always finds the up agent: what a pending or landed handoff holds is
        // `try_path`'s call now — the pane still closes and the claim is left, named.
        let mut next = s.spawns["e1"].clone();
        next.request.agent = "agent:h/s/t-5".into();
        next.since += chrono::Duration::seconds(1);
        next.result_mut_for_test().unwrap().ok = false;
        s.spawns.insert("e2".into(), next);
        assert_eq!(
            unrecorded(&s, id, "h").unwrap().unwrap().tree.as_deref(),
            Some(f.wt())
        );
        s.spawns.get_mut("e2").unwrap().set_result_for_test(None);
        let done = retire_unrecorded(&f, &s, id, &sock).await;
        assert_eq!(done.outcome, RetireOutcome::Retired, "{}", done.text);
        assert!(
            done.text.contains("a spawn in flight (agent:h/s/t-5)"),
            "{}",
            done.text
        );
        assert!(f.wt.exists(), "a pending handoff keeps its claim");
        // One that succeeded took the tree with it: still a claim the retire leaves alone.
        let ok = s.spawns["e1"].result().cloned();
        s.spawns.get_mut("e2").unwrap().set_result_for_test(ok);
        let done = retire_unrecorded(&f, &s, id, &sock).await;
        assert_eq!(done.outcome, RetireOutcome::Retired, "{}", done.text);
        assert!(
            done.text.contains("a spawn in flight (agent:h/s/t-5)"),
            "{}",
            done.text
        );
        assert!(f.wt.exists());
        s.spawns.remove("e2");
        // No handoff, another tree's record, an in-place spawn — the first cwd's tree is
        // named the same; the fleet-made proof is `try_path`'s, never this lookup's.
        let mut plain = s.clone();
        plain.spawns.get_mut("e1").unwrap().request.replaces = None;
        assert_eq!(
            unrecorded(&plain, id, "h")
                .unwrap()
                .unwrap()
                .tree
                .as_deref(),
            Some(f.wt())
        );
        let mut other = s.clone();
        let r = other
            .spawns
            .get_mut("e1")
            .unwrap()
            .result_mut_for_test()
            .unwrap();
        r.worktree = Some(f.co.to_string_lossy().into_owned());
        assert_eq!(
            unrecorded(&other, id, "h")
                .unwrap()
                .unwrap()
                .tree
                .as_deref(),
            Some(f.wt())
        );
        let mut here = s.clone();
        here.spawns.get_mut("e1").unwrap().request.in_place = true;
        assert_eq!(
            unrecorded(&here, id, "h").unwrap().unwrap().tree.as_deref(),
            Some(f.wt())
        );
        // With no marker and only hand-off-shaped records left nothing proves the fleet
        // made the tree: the pane closes, the tree is left and named.
        let gitdir = crate::scan::worktree_gitdir(f.wt()).unwrap();
        std::fs::remove_file(gitdir.join(crate::scan::SPAWN_MARK)).unwrap();
        let done = retire_unrecorded(&f, &s, id, &sock).await;
        assert_eq!(done.outcome, RetireOutcome::Retired, "{}", done.text);
        assert!(
            done.text.contains("no worktree the fleet made"),
            "{}",
            done.text
        );
        assert!(f.wt.exists());
        f.mark("agent:h/s/t-1");
        // A reviewer that borrowed the tree (#569) and went down hands nothing on: while its
        // claim stands the tree is left, once down the retire takes it.
        let mut rv = s.spawns["e1"].clone();
        rv.request.agent = "agent:h/s/s-rv1-01234567".into();
        rv.request.replaces = None;
        rv.request.why = format!("{id} READY o/r#1 at 01234567; profile p has review = \"sonnet\"");
        rv.by = "host:h".into();
        rv.since += chrono::Duration::seconds(5);
        rv.set_answered_for_test(Some(rv.since));
        assert!(crate::state::borrowed(&s, &rv));
        s.spawns.insert("rv".into(), rv);
        let done = retire_unrecorded(&f, &s, id, &sock).await;
        assert_eq!(done.outcome, RetireOutcome::Retired, "{}", done.text);
        assert!(
            done.text
                .contains("a spawn in flight (agent:h/s/s-rv1-01234567)"),
            "not down yet: {}",
            done.text
        );
        assert!(f.wt.exists());
        s.agents.insert_away(
            "agent:h/s/s-rv1-01234567".into(),
            chrono::Utc::now() + chrono::Duration::seconds(10),
        );
        // The retire itself, with an earlier name's record still there and that agent down.
        let mut first = s.spawns["e1"].clone();
        first.request.agent = "agent:h/s/t-1".into();
        first.request.replaces = None;
        first.since -= chrono::Duration::hours(1);
        first.set_answered_for_test(Some(first.since));
        s.spawns.insert("e0".into(), first);
        s.agents
            .insert_away("agent:h/s/t-1".into(), chrono::Utc::now());
        let done = retire_unrecorded(&f, &s, id, &sock).await;
        assert_eq!(done.outcome, RetireOutcome::Retired, "{}", done.text);
        assert!(!f.wt.exists());
    }

    /// A handoff spawn: `agent` answered ok in `f`'s tree, `replaces` naming the old one.
    fn handed_in(f: &Fx, agent: &str, replaces: &str, pane: &str) -> crate::state::Spawn {
        let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": agent.rsplit('/').next().unwrap(), "agent": agent, "host": "h",
            "session": "s", "repo": "o/r", "branch": "feat", "profile": "p", "brief": "x",
            "why": "t", "worktree": f.wt(), "replaces": replaces
        }))
        .unwrap();
        crate::state::Spawn::requested(
            request,
            "agent:h/s/me".into(),
            "p".into(),
            chrono::Utc::now(),
        )
        .with_answer_for_test(
            Some(crate::event::SpawnResult {
                branch: None,
                agent: agent.into(),
                ok: true,
                pane: Some(pane.into()),
                worktree: Some(f.wt().into()),
                error: None,
                model: None,
            }),
            None,
        )
    }

    #[tokio::test]
    async fn retire_of_a_replaced_agent_closes_its_pane_and_leaves_the_tree() {
        // #652: the handoff left the old incarnation up in the tree it handed on. Its
        // retire is the pane close the handoff could not land; the tree is the
        // replacement's to retire, so nothing here touches it.
        let f = fx();
        let id = "agent:h/s/dv";
        f.mark(id);
        let (mut s, dv) = spawned_in(&f, id);
        s.spawns
            .insert("e2".into(), handed_in(&f, "agent:h/s/s-1", id, "p2"));
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/s-1".into(),
            old_closed: false,
            name: Default::default(),
        };
        add_up(&mut s, "agent:h/s/s-1", f.wt());
        // `agent.get` names the pane's holder for the down-agent verify: a `dv` pane is his.
        let (sock, calls) = herdr_replying(
            f.co.parent().unwrap(),
            r#"{"id":"fleet","result":{"agent":{"name":"dv","pane_id":"p1","workspace_id":"w9"}}}"#,
        );
        let d = run_here(&here_with(&f, &s, &dv, sock.clone(), &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(d.text.contains("replaced"), "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
        assert!(f.wt.exists(), "the tree is the replacement's");
        // A down predecessor's recorded pane is verified, then closed the same way: its
        // spawn result's pane may still sit at a shell (#699).
        let mut down = s.clone();
        down.agents.remove(id);
        down.agents.insert_away(id.into(), chrono::Utc::now());
        calls.lock().unwrap().clear();
        let d = run_here(&here_with(&f, &down, &dv, sock.clone(), &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(d.text.contains("pane closed"), "{}", d.text);
        assert_eq!(
            *calls.lock().unwrap(),
            ["agent.get", "pane.close", "workspace.close"],
            "a spawned agent's workspace is the fleet's"
        );
        // `returning` exempts no replaced agent's pane: it can never come back (#699).
        let mut left = s.clone();
        left_pane(&mut left, id);
        calls.lock().unwrap().clear();
        let d = run_here(&here_with(&f, &left, &dv, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(d.text.contains("pane closed"), "{}", d.text);
        assert_eq!(
            *calls.lock().unwrap(),
            ["agent.get", "pane.close", "workspace.close"]
        );
    }

    #[tokio::test]
    async fn retire_of_a_gone_agent_leaves_a_tree_made_after_it_ended() {
        let f = fx();
        let id = "agent:h/s/dv";
        configure(&f);
        let (mut s, dv) = spawned_in(&f, id);
        s.agents.remove(id);
        s.agents
            .insert_away(id.into(), chrono::Utc::now() - chrono::Duration::hours(8));
        let long_ago = chrono::Utc::now() - chrono::Duration::hours(9);
        let result = dv.result().cloned();
        let mut dv = dv.with_answer_for_test(result, Some(long_ago));
        dv.since = long_ago;
        s.spawns.insert("e1".into(), dv.clone());
        // The fixture's mark of an old birth is taken back: this tree is of now.
        let gd = crate::scan::worktree_gitdir(f.wt()).unwrap();
        std::fs::remove_file(gd.join("made-long-ago")).unwrap();
        std::fs::write(f.wt.join("work.rs"), "fn main() {}\n").unwrap();
        let (sock, _calls) = herdr(f.co.parent().unwrap());
        let d = run_here(&here_with(&f, &s, &dv, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(
            d.text.contains("made after its recorded owner"),
            "{}",
            d.text
        );
        assert!(f.wt.join("work.rs").exists(), "the tree is not dv's");
    }

    #[tokio::test]
    async fn retire_of_a_downed_replaced_agent_leaves_a_pane_another_agent_took() {
        // #699: herdr reuses pane ids — a pane `agent.get` names for another agent is not
        // the replaced agent's to close.
        let f = fx();
        let id = "agent:h/s/dv";
        f.mark(id);
        let (mut s, dv) = spawned_in(&f, id);
        s.spawns
            .insert("e2".into(), handed_in(&f, "agent:h/s/s-1", id, "p2"));
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/s-1".into(),
            old_closed: false,
            name: Default::default(),
        };
        s.agents.remove(id);
        s.agents.insert_away(id.into(), chrono::Utc::now());
        let (sock, calls) = herdr_replying(
            f.co.parent().unwrap(),
            r#"{"id":"fleet","result":{"agent":{"name":"other","pane_id":"p1"}}}"#,
        );
        let d = run_here(&here_with(&f, &s, &dv, sock.clone(), &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(d.text.contains("holds other"), "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get"]);
    }

    #[tokio::test]
    async fn retire_of_a_downed_replaced_agent_whose_pane_is_gone_touches_nothing() {
        // #699: the leftover the coordinator asks after may already be gone — `agent.get`
        // answering the pane's `*_not_found` is the goal met, not a failure.
        let f = fx();
        let id = "agent:h/s/dv";
        f.mark(id);
        let (mut s, dv) = spawned_in(&f, id);
        s.spawns
            .insert("e2".into(), handed_in(&f, "agent:h/s/s-1", id, "p2"));
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/s-1".into(),
            old_closed: false,
            name: Default::default(),
        };
        s.agents.remove(id);
        s.agents.insert_away(id.into(), chrono::Utc::now());
        let (sock, calls) = herdr_replying(
            f.co.parent().unwrap(),
            r#"{"id":"fleet","error":{"code":"pane_not_found","message":"x"}}"#,
        );
        let d = run_here(&here_with(&f, &s, &dv, sock.clone(), &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(d.text.contains("no pane to close"), "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get"]);
    }

    /// `s` with `id` away having left its pane (`agent.down` "agent left the pane"): a
    /// `returning` agent a restart may bring back into the pane.
    fn left_pane(s: &mut crate::state::State, id: &str) {
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Host,
            id: "host:h".into(),
        };
        s.apply(
            &Envelope::new(
                actor,
                "p",
                crate::event::Known::AgentDown(crate::event::AgentDown {
                    agent: id.into(),
                    reason: Some("agent left the pane".into()),
                    session: None,
                }),
            )
            .into_event(),
        );
    }

    #[tokio::test]
    async fn a_downed_in_place_agent_due_back_keeps_its_pane() {
        // #699: a non-replaced agent that left its pane may re-enter it on restart — its
        // retire closes nothing.
        let f = fx();
        let id = "agent:h/s/t-1";
        let (mut s, mut sp) = spawned_in(&f, id);
        sp.request.in_place = true;
        s.spawns.insert("e1".into(), sp.clone());
        left_pane(&mut s, id);
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(
            d.text.contains("runs in place: no pane to close"),
            "{}",
            d.text
        );
        assert_eq!(*calls.lock().unwrap(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_downed_in_place_agents_leftover_pane_is_verified_and_closed() {
        // #699: down and not due back, an in-place agent's recorded pane may sit at a shell:
        // verified by name, then closed.
        let f = fx();
        let id = "agent:h/s/t-1";
        let (mut s, mut sp) = spawned_in(&f, id);
        sp.request.in_place = true;
        s.spawns.insert("e1".into(), sp.clone());
        s.agents.remove(id);
        s.agents.insert_away(id.into(), chrono::Utc::now());
        let (sock, calls) = herdr_replying(
            f.co.parent().unwrap(),
            r#"{"id":"fleet","result":{"agent":{"name":"t-1","pane_id":"p1","workspace_id":"w9"}}}"#,
        );
        let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(d.text.contains("runs in place: pane closed"), "{}", d.text);
        // #691: an in-place agent's workspace may be a person's: pane only, never workspace.close.
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
    }

    /// #2864: the one name rule of a retire's pane close, a row per kind of name and of what
    /// the fold says. A `-prev` pane is closed only for the succession cut off after its rename.
    #[tokio::test]
    async fn a_retire_takes_a_prev_pane_only_where_its_own_agent_is_up_in_it() {
        const OWN: &[(&str, &str)] = &[("p1", "t-1")];
        const PREV: &[(&str, &str)] = &[("p1", "t-1-prev")];
        const PREV_2: &[(&str, &str)] = &[("p1", "t-1-prev-2")];
        const NEXT: &[(&str, &str)] = &[("p1", "t-1-next")];
        const OTHER: &[(&str, &str)] = &[("p1", "x-9")];
        let id = "agent:h/s/t-1";
        let prev = "agent:h/s/t-1-prev";
        // The pane the agent asked about is up in, and the pane its predecessor is up in under
        // a folded succession.
        for (case, holders, up, earlier, closes) in [
            ("its own name", OWN, None, None, true),
            ("another agent", OTHER, Some("p1"), None, false),
            ("a successor's name", NEXT, Some("p1"), None, false),
            ("cut off", PREV, Some("p1"), None, true),
            ("cut off, a later -prev", PREV_2, Some("p1"), None, true),
            (
                "folded, predecessor up",
                PREV,
                Some("p2"),
                Some("p1"),
                false,
            ),
            (
                "folded, both in the pane",
                PREV,
                Some("p1"),
                Some("p1"),
                false,
            ),
            (
                "predecessor down, up elsewhere",
                PREV,
                Some("p2"),
                None,
                false,
            ),
            ("down, its spawn's pane", PREV, None, None, false),
        ] {
            let f = fx();
            let mut s = crate::state::State::default();
            for (agent, pane) in [(id, up), (prev, earlier)] {
                if let Some(pane) = pane {
                    add_up(&mut s, agent, f.wt());
                    let mut a = s.agents.get(agent).unwrap().clone();
                    a.pane = Some(pane.into());
                    s.agents.insert(agent.into(), a);
                }
            }
            if earlier.is_some() {
                s.successors.insert(prev.into(), id.into());
            }
            let (sock, calls) = herdr_holders(f.co.parent().unwrap(), holders);
            let got = close_pane_only(&s, id, Some("p1"), Some(&sock)).await;
            assert_eq!(got.is_ok(), closes, "{case}: {got:?}");
            let closed = calls.lock().unwrap().iter().any(|c| c == "pane.close p1");
            assert_eq!(closed, closes, "{case}");
        }
        // The other way round: a predecessor's retire never takes its successor's pane.
        let dir = tempfile::tempdir().unwrap();
        let (sock, _) = herdr_holders(dir.path(), OWN);
        let got = close_pane_only(&Default::default(), prev, Some("p1"), Some(&sock)).await;
        assert!(got.is_err(), "{got:?}");
    }

    /// #3075: the retire of a successor closes the pane its predecessor was left in. Where somebody
    /// started that one by hand, not over a draft, and never the workspace around it.
    #[tokio::test]
    async fn a_taken_in_agents_kept_pane_goes_without_its_workspace_and_not_over_a_draft() {
        let rule = "─".repeat(20);
        let screen = |typed: &str| Some(format!("{rule}\n❯ {typed}\n{rule}\n"));
        let draft = || screen("half a sentence");
        for tree_gone in [false, true] {
            for (adopted, shows, why) in [
                (true, draft(), Some("text that was not sent")),
                (true, None, Some("could not be read")),
                (true, screen(""), None),
                (false, draft(), None),
            ] {
                let f = fx();
                configure(&f);
                let (old, new) = ("agent:h/s/dv-prev", "agent:h/s/dv");
                f.mark(old);
                let (mut s, _) = spawned_in(&f, old);
                let first = s.spawns.get_mut("e1").unwrap();
                first.adopted = adopted;
                first.handoff = crate::handoff::Handoff::Replaced {
                    by: new.into(),
                    old_closed: false,
                    name: Default::default(),
                };
                add_up(&mut s, old, f.wt());
                let sp = handed_in(&f, new, old, "p2");
                s.spawns.insert("e2".into(), sp.clone());
                add_up(&mut s, new, f.wt());
                for (id, pane) in [(old, "p1"), (new, "p2")] {
                    let mut a = s.agents.get(id).unwrap().clone();
                    a.pane = Some(pane.into());
                    a.kind = Some("claude".into());
                    s.agents.insert(id.into(), a);
                }
                assert_eq!(s.adopted(old), adopted);
                if tree_gone {
                    std::fs::remove_dir_all(&f.wt).unwrap();
                }
                let (sock, calls) = herdr_showing(
                    f.co.parent().unwrap(),
                    &[("p1", "dv-prev"), ("p2", "dv")],
                    shows,
                );
                let got = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
                let calls = calls.lock().unwrap().clone();
                let closed = |c: &str| calls.iter().any(|x| x == c);
                let case = format!("adopted {adopted}, {why:?}, gone {tree_gone}: {calls:?}");
                let text = &got.text;
                assert_eq!(got.ok, why.is_none(), "{case}: {text}");
                assert_eq!(closed("pane.close p1"), why.is_none(), "{case}: {text}");
                assert_eq!(closed("pane.close p2"), why.is_none(), "{case}: {text}");
                assert_eq!(closed("workspace.close"), !adopted, "{case}");
                assert_eq!(f.wt.exists(), why.is_some() && !tree_gone, "{case}");
                if let Some(why) = why {
                    let way = format!("agent-fleet retire {old} --pane-only");
                    assert!(text.contains(why) && text.contains(&way), "{text}");
                }
            }
        }
    }

    /// #566: a release closes the pane and leaves the workspace; a pane another agent holds is
    /// left open and is a refusal, never a release.
    #[tokio::test]
    async fn close_pane_only_leaves_the_workspace_and_refuses_a_pane_another_agent_took() {
        let f = fx();
        let agent = "agent:h/s/t-1";
        let (sock, calls) = herdr_replying(
            f.co.parent().unwrap(),
            r#"{"id":"fleet","result":{"agent":{"name":"t-1","pane_id":"p1","workspace_id":"w9"}}}"#,
        );
        close_pane_only(&Default::default(), agent, Some("p1"), Some(&sock))
            .await
            .unwrap();
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
        let dir2 = tempfile::tempdir().unwrap();
        let (other, calls) = herdr_replying(
            dir2.path(),
            r#"{"id":"fleet","result":{"agent":{"name":"x-9","pane_id":"p1","workspace_id":"w9"}}}"#,
        );
        let e = close_pane_only(&Default::default(), agent, Some("p1"), Some(&other))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("left open"), "{e}");
        assert_eq!(*calls.lock().unwrap(), ["agent.get"], "nothing closed");
    }

    #[tokio::test]
    async fn a_downed_borrowed_reviewers_leftover_pane_is_verified_and_closed() {
        // #699: a downed reviewer that borrowed its author's tree retires the same way —
        // leftover pane closed, the tree left alone.
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let (mut s, _) = spawned_in(&f, id);
        let mut rv = s.spawns["e1"].clone();
        rv.request.agent = "agent:h/s/s-rv1-01234567".into();
        rv.request.replaces = None;
        rv.request.worktree = Some(f.wt().into());
        rv.request.why = format!("{id} READY o/r#1 at 01234567; profile p has review = \"sonnet\"");
        rv.by = "host:h".into();
        rv.since += chrono::Duration::seconds(5);
        rv.set_answered_for_test(Some(rv.since));
        assert!(crate::state::borrowed(&s, &rv));
        s.spawns.insert("rv".into(), rv.clone());
        s.agents
            .insert_away("agent:h/s/s-rv1-01234567".into(), chrono::Utc::now());
        let (sock, calls) = herdr_replying(
            f.co.parent().unwrap(),
            r#"{"id":"fleet","result":{"agent":{"name":"s-rv1-01234567","pane_id":"p1"}}}"#,
        );
        let d = run_here(&here_with(&f, &s, &rv, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(
            d.text
                .contains("reviewed in its author's tree: pane closed"),
            "{}",
            d.text
        );
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
        assert!(f.wt.exists(), "the tree is the author's");
    }

    /// #2437: a borrowed reviewer answered failed that is up names no pane. Its pane is closed
    /// only when proved to be that request's; the tree is the author's.
    #[tokio::test]
    async fn a_borrowed_reviewer_answered_failed_and_up_is_closed_only_when_proved() {
        for proved in [true, false] {
            let f = fx();
            let id = "agent:h/s/t-1";
            f.mark(id);
            let (mut s, _) = spawned_in(&f, id);
            let name = "agent:h/s/s-rv1-01234567";
            let mut request = s.spawns["e1"].request.clone();
            request.agent = name.into();
            request.name = "s-rv1-01234567".into();
            request.worktree = Some(f.wt().into());
            request.why =
                format!("{id} READY o/r#1 at 01234567; profile p has review = \"sonnet\"");
            let since = chrono::Utc::now() - chrono::Duration::minutes(30);
            let rv = crate::state::Spawn::requested(request, "host:h".into(), "p".into(), since)
                .with_answer_for_test(
                    Some(crate::event::SpawnResult {
                        branch: None,
                        agent: name.into(),
                        ok: false,
                        pane: None,
                        worktree: None,
                        error: Some("host restarted".into()),
                        model: None,
                    }),
                    Some(since),
                );
            assert!(rv.result().is_some_and(|r| !r.ok && r.pane.is_none()));
            assert!(crate::state::borrowed(&s, &rv));
            s.spawns.insert("rv".into(), rv.clone());
            let mut up = crate::spawn::tests::live_agent();
            up.life = ulid::Ulid::new().to_string();
            up.pane = Some("p1".into());
            s.agents.insert(name.into(), up);
            let cwd = if proved { f.wt() } else { "/" };
            let reply = format!(
                r#"{{"id":"fleet","result":{{"agent":{{"agent":"x","name":"s-rv1-01234567","pane_id":"p1","cwd":"{cwd}"}}}}}}"#
            );
            let (sock, calls) = herdr_replying(f.co.parent().unwrap(), reply.leak());
            assert!(s.retire_target(id, "h").is_none(), "the reviewer holds it");
            let d = run_here(&here_with(&f, &s, &rv, sock, &|| None)).await;
            if proved {
                assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
                assert_eq!(
                    *calls.lock().unwrap(),
                    ["agent.get", "agent.get", "pane.close"]
                );
                s.agents.remove(name);
                s.agents.insert_away(name.into(), chrono::Utc::now());
                assert!(s.retire_target(id, "h").is_some(), "the author retires now");
            } else {
                assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
                assert!(d.text.contains("not in the tree"), "{}", d.text);
                assert_eq!(*calls.lock().unwrap(), ["agent.get"]);
            }
            assert!(f.wt.exists(), "the tree is the author's");
        }
    }

    /// #2437, the whole road of a spawn that was never answered: refused while it is open; the
    /// host's own answer `failed`, a recorded review and a merged PR let the cleanup ask, and
    /// the retire closes the reviewer's pane and leaves the author's tree.
    #[tokio::test]
    async fn a_never_answered_reviewer_goes_once_answered_failed_reviewed_and_merged() {
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let (mut s, _) = spawned_in(&f, id);
        let name = "agent:h/s/s-rv1-01234567";
        let mut request = s.spawns["e1"].request.clone();
        request.agent = name.into();
        request.name = "s-rv1-01234567".into();
        request.worktree = Some(f.wt().into());
        request.why = format!("{id} READY o/r#1 at 01234567; profile p has review = \"sonnet\"");
        let since = chrono::Utc::now() - chrono::Duration::minutes(30);
        let rv = crate::state::Spawn::requested(request, "host:h".into(), "p".into(), since);
        s.spawns.insert("rv".into(), rv.clone());
        let mut up = crate::spawn::tests::live_agent();
        up.life = ulid::Ulid::new().to_string();
        up.pane = Some("p1".into());
        s.agents.insert(name.into(), up);
        let reply = format!(
            r#"{{"id":"fleet","result":{{"agent":{{"agent":"x","name":"s-rv1-01234567","pane_id":"p1","cwd":"{}"}}}}}}"#,
            f.wt()
        );
        let (sock, calls) = herdr_replying(f.co.parent().unwrap(), reply.leak());
        let due = |s: &crate::state::State| {
            crate::idle::due(s, "h", chrono::Utc::now(), &|_| Default::default(), &|_| {
                false
            })
            .contains(&(name.to_string(), crate::idle::Act::RetireReviewed))
        };

        let d = run_here(&here_with(&f, &s, &rv, sock.clone(), &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        assert!(d.text.contains("not answered yet"), "{}", d.text);

        let failed = crate::event::SpawnResult {
            branch: None,
            agent: name.into(),
            ok: false,
            pane: None,
            worktree: None,
            error: Some("no host recorded a start of this request".into()),
            model: None,
        };
        let rv = rv.with_answer_for_test(Some(failed), Some(since));
        s.spawns.insert("rv".into(), rv.clone());
        let post = crate::pr_lifecycle::ReviewPost {
            sha: "01234567".into(),
            findings: 0,
            by: name.into(),
            at: chrono::Utc::now(),
        };
        let ended = crate::pr_lifecycle::PrEnded {
            sha: "01234567".into(),
            commit: Some("01234567".into()),
            skip_review: None,
            recorded_reviews: vec![post],
            closed: false,
            at: chrono::Utc::now(),
            ready_by: None,
            lead: None,
            merged_by: None,
            late: Vec::new(),
        };
        let pr = crate::pr_lifecycle::PrLifecycle::Ended(ended);
        s.prs.insert("o/r#1".into(), pr);
        assert!(due(&s), "the cleanup asks");

        let mut here = here_with(&f, &s, &rv, sock, &|| None);
        here.rule = true;
        let d = run_here(&here).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert_eq!(
            *calls.lock().unwrap(),
            ["agent.get", "agent.get", "pane.close"]
        );
        assert!(f.wt.exists(), "the tree is the author's");
    }

    const REVIEWER: &str = "agent:h/s/s-rv1-01234567";
    const IDLE_BOX: &str = "────────────────────\n❯ \n────────────────────\n";

    /// The state of #2437: a borrowed reviewer whose first spawn was answered ok in pane `p9`,
    /// up since then, and a later request for it that was answered failed.
    fn older_reviewer(f: &Fx) -> (crate::state::State, crate::state::Spawn) {
        let author = "agent:h/s/t-1";
        f.mark(author);
        let (mut s, _) = spawned_in(f, author);
        let mut request = s.spawns["e1"].request.clone();
        request.agent = REVIEWER.into();
        request.name = "s-rv1-01234567".into();
        request.worktree = Some(f.wt().into());
        request.why = format!("{author} READY o/r#1 at 01234567; profile p has review = \"s\"");
        let now = chrono::Utc::now();
        let answered = |minutes: i64, ok: bool| {
            let at = now - chrono::Duration::minutes(minutes);
            let result = crate::event::SpawnResult {
                branch: None,
                agent: REVIEWER.into(),
                ok,
                pane: ok.then(|| "p9".into()),
                worktree: ok.then(|| f.wt().into()),
                error: (!ok).then(|| "no host recorded a start of this request".into()),
                model: None,
            };
            crate::state::Spawn::requested(request.clone(), "host:h".into(), "p".into(), at)
                .with_answer_for_test(Some(result), Some(at))
        };
        s.spawns.insert("rv0".into(), answered(120, true));
        let failed = answered(30, false);
        s.spawns.insert("rv1".into(), failed.clone());
        let mut up = crate::spawn::tests::live_agent();
        let born = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 60);
        up.life = ulid::Ulid::from_datetime(born).to_string();
        up.kind = Some("claude".into());
        up.pane = Some("p9".into());
        s.agents.insert(REVIEWER.into(), up);
        (s, failed)
    }

    /// A multiplexer that shows the reviewer in pane `p9`, in `cwd`, with `screen`.
    fn reviewer_herdr(dir: &Path, cwd: &str, screen: &str) -> (Mux, Calls) {
        let got = serde_json::json!({ "id": "fleet", "result": { "agent": {
            "agent": "claude", "name": "s-rv1-01234567", "pane_id": "p9", "cwd": cwd } } });
        let read = serde_json::json!({ "id": "fleet", "result": { "read": { "text": screen } } });
        herdr_script(
            dir,
            &[
                ("agent.get", got.to_string().leak()),
                ("agent.read", read.to_string().leak()),
            ],
        )
    }

    #[tokio::test]
    async fn an_older_reviewer_is_closed_on_its_earlier_answer_and_its_author_retires_next() {
        let f = fx();
        let (mut s, rv) = older_reviewer(&f);
        let author = s.spawns["e1"].clone();
        let url = "https://github.com/o/r.git";
        sh(&f.co, &["remote", "add", "origin", url]);
        // As pushed: the author's tree holds nothing no remote has.
        sh(&f.co, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        crate::spawn::tests::fleet_toml(&f.co);
        let (sock, calls) = reviewer_herdr(f.co.parent().unwrap(), f.wt(), IDLE_BOX);
        let d = run_here(&here_with(&f, &s, &rv, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert_eq!(
            *calls.lock().unwrap(),
            [
                "agent.get",
                "agent.read",
                "agent.get",
                "agent.read",
                "pane.close"
            ]
        );
        assert!(f.wt.exists(), "the tree is the author's");

        s.agents.remove(REVIEWER);
        s.agents.insert_away(REVIEWER.into(), chrono::Utc::now());
        let dir = tempfile::tempdir().unwrap();
        let (sock, _) = herdr(dir.path());
        let d = run_here(&here_with(&f, &s, &author, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(!f.wt.exists(), "{}", d.text);
    }

    #[tokio::test]
    async fn an_older_reviewer_stays_without_the_proof_or_with_something_in_its_pane() {
        type Change = fn(&mut crate::state::State);
        let as_it_is: Change = |_| {};
        let cases: [(&str, Change, bool, &str); 10] = [
            (
                "no earlier answer",
                |s| {
                    s.spawns.remove("rv0");
                },
                true,
                IDLE_BOX,
            ),
            (
                "the newest answer names another pane",
                |s| {
                    let mut newer = s.spawns["rv0"].clone();
                    newer.since += chrono::Duration::minutes(5);
                    let mut result = newer.result().unwrap().clone();
                    result.pane = Some("p7".into());
                    let newer = newer.with_answer_for_test(Some(result), None);
                    s.spawns.insert("rv05".into(), newer);
                },
                true,
                IDLE_BOX,
            ),
            (
                "ended by a handoff",
                |s| {
                    s.spawns.get_mut("rv0").unwrap().handoff = crate::handoff::Handoff::Replaced {
                        by: "agent:h/s/s-9".into(),
                        old_closed: false,
                        name: Default::default(),
                    };
                },
                true,
                IDLE_BOX,
            ),
            (
                "the author reports the same pane",
                |s| {
                    s.agents.get_mut("agent:h/s/t-1").unwrap().pane = Some("p9".into());
                },
                true,
                IDLE_BOX,
            ),
            (
                "ended by a retire",
                |s| {
                    let ended = serde_json::json!({
                        "request": { "agent": REVIEWER, "host": "h" }, "by": "human:p",
                        "project": "p", "since": chrono::Utc::now(),
                        "result": { "agent": REVIEWER, "ok": true, "outcome": "retired",
                            "text": "t" } });
                    s.retires
                        .insert("r1".into(), serde_json::from_value(ended).unwrap());
                },
                true,
                IDLE_BOX,
            ),
            (
                "it is working",
                |s| {
                    s.agents.get_mut(REVIEWER).unwrap().state = crate::event::AgentState::Working;
                },
                true,
                IDLE_BOX,
            ),
            ("the pane is elsewhere", as_it_is, false, IDLE_BOX),
            (
                "typed text",
                as_it_is,
                true,
                "────────────────────\n❯ half a thought\n────────────────────\n",
            ),
            ("no prompt line", as_it_is, true, "a dialog"),
            (
                "a background shell",
                as_it_is,
                true,
                "────────────────────\n❯ \n────────────────────\n  ⏵⏵ auto mode on · 1 shell still running\n",
            ),
        ];
        for (name, change, inside, screen) in cases {
            let why = match name {
                "it is working" => "it is working",
                "typed text" => "unsent draft",
                "no prompt line" => "not on the screen",
                "a background shell" => "background shell",
                _ => "no pane on record",
            };
            let f = fx();
            let (mut s, rv) = older_reviewer(&f);
            change(&mut s);
            let cwd = if inside { f.wt() } else { "/" };
            let (sock, calls) = reviewer_herdr(f.co.parent().unwrap(), cwd, screen);
            let d = run_here(&here_with(&f, &s, &rv, sock, &|| None)).await;
            assert_eq!(d.outcome, RetireOutcome::Refused, "{name}: {}", d.text);
            assert!(d.text.contains(why), "{name}: {}", d.text);
            assert!(d.text.contains("A person looks"), "{name}: {}", d.text);
            assert!(
                !calls.lock().unwrap().iter().any(|c| c == "pane.close"),
                "{name}"
            );
            assert!(f.wt.exists(), "{name}");
        }
    }

    /// `e1` of `spawned_in(f, id)` marked `Replaced` by `by` — a handoff-replaced spawn.
    fn marked_replaced(s: &mut crate::state::State, by: &str) {
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: by.into(),
            old_closed: false,
            name: Default::default(),
        };
    }

    #[tokio::test]
    async fn a_leftover_pane_that_is_no_agents_is_left_open() {
        // #700: only a pane `agent.get` still names for the agent is closed — `agent_not_found`
        // names no holder (a reused id's shell), so the pane is left open and said so.
        let f = fx();
        let id = "agent:h/s/dv";
        f.mark(id);
        let (mut s, dv) = spawned_in(&f, id);
        s.spawns
            .insert("e2".into(), handed_in(&f, "agent:h/s/s-1", id, "p2"));
        marked_replaced(&mut s, "agent:h/s/s-1");
        s.agents.remove(id);
        s.agents.insert_away(id.into(), chrono::Utc::now());
        let (sock, calls) = herdr_replying(
            f.co.parent().unwrap(),
            r#"{"id":"fleet","error":{"code":"agent_not_found","message":"x"}}"#,
        );
        let d = run_here(&here_with(&f, &s, &dv, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(d.text.contains("left open"), "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get"]);
    }

    #[tokio::test]
    async fn a_leftover_pane_naming_nobody_is_left_open() {
        // #700: an unnamed holder cannot be shown to be the agent's — left open, said so.
        let f = fx();
        let id = "agent:h/s/dv";
        f.mark(id);
        let (mut s, dv) = spawned_in(&f, id);
        s.spawns
            .insert("e2".into(), handed_in(&f, "agent:h/s/s-1", id, "p2"));
        marked_replaced(&mut s, "agent:h/s/s-1");
        s.agents.remove(id);
        s.agents.insert_away(id.into(), chrono::Utc::now());
        let (sock, calls) = herdr_replying(
            f.co.parent().unwrap(),
            r#"{"id":"fleet","result":{"agent":{"pane_id":"p1"}}}"#,
        );
        let d = run_here(&here_with(&f, &s, &dv, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(d.text.contains("left open"), "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get"]);
    }

    #[tokio::test]
    async fn a_leftover_pane_that_cannot_be_verified_refuses_the_retire() {
        // #700: an `agent.get` failure that is no `*_not_found` answers nothing — refuse.
        let f = fx();
        let id = "agent:h/s/dv";
        f.mark(id);
        let (mut s, dv) = spawned_in(&f, id);
        s.spawns
            .insert("e2".into(), handed_in(&f, "agent:h/s/s-1", id, "p2"));
        marked_replaced(&mut s, "agent:h/s/s-1");
        s.agents.remove(id);
        s.agents.insert_away(id.into(), chrono::Utc::now());
        let (sock, calls) = herdr_replying(
            f.co.parent().unwrap(),
            r#"{"id":"fleet","error":{"code":"mux_wedged","message":"x"}}"#,
        );
        let d = run_here(&here_with(&f, &s, &dv, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get"]);
    }

    #[tokio::test]
    async fn a_leftover_pane_that_refuses_its_close_refuses_the_retire() {
        // #700: verified ours, then a `pane.close` failure that is not the gone code is a
        // real error — refuse, not "left open".
        let f = fx();
        let id = "agent:h/s/dv";
        f.mark(id);
        let (mut s, dv) = spawned_in(&f, id);
        s.spawns
            .insert("e2".into(), handed_in(&f, "agent:h/s/s-1", id, "p2"));
        marked_replaced(&mut s, "agent:h/s/s-1");
        s.agents.remove(id);
        s.agents.insert_away(id.into(), chrono::Utc::now());
        let (sock, calls) = herdr_script(
            f.co.parent().unwrap(),
            &[
                (
                    "agent.get",
                    r#"{"id":"fleet","result":{"agent":{"name":"dv","pane_id":"p1"}}}"#,
                ),
                (
                    "pane.close",
                    r#"{"id":"fleet","error":{"code":"pane_wedged","message":"x"}}"#,
                ),
            ],
        );
        let d = run_here(&here_with(&f, &s, &dv, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
    }

    #[tokio::test]
    async fn a_replaced_leads_pane_close_needs_no_replace_lead() {
        // #699: a handoff-replaced lead is not the standing lead — the role and the tree
        // moved to the replacement. Its pane close asks no reason.
        let f = fx();
        let id = "agent:h/s/lead";
        f.mark(id);
        let (mut s, sp) = spawned_in(&f, id);
        s.roles.insert(
            id.into(),
            crate::state::Role {
                level: crate::event::Level::DomainLead,
                lead: None,
                domain: None,
                by: "agent:h/s/me".into(),
                since: chrono::Utc::now(),
            },
        );
        s.spawns
            .insert("e2".into(), handed_in(&f, "agent:h/s/lead-2", id, "p2"));
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/lead-2".into(),
            old_closed: false,
            name: Default::default(),
        };
        let (sock, calls) = herdr_holders(f.co.parent().unwrap(), &[("p1", "lead")]);
        let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get p1", "pane.close p1"]);
    }

    #[test]
    fn a_handoff_replaced_lead_is_not_the_standing_lead() {
        // #699: the check the CLI and the host share — a replaced incarnation of a lead is
        // retired without `--replace-lead`, a standing one never is.
        let f = fx();
        let id = "agent:h/s/lead";
        let (mut s, _) = spawned_in(&f, id);
        s.roles.insert(
            id.into(),
            crate::state::Role {
                level: crate::event::Level::DomainLead,
                lead: None,
                domain: None,
                by: "agent:h/s/me".into(),
                since: chrono::Utc::now(),
            },
        );
        assert!(standing_lead(&s, id));
        s.spawns
            .insert("e2".into(), handed_in(&f, "agent:h/s/lead-2", id, "p2"));
        marked_replaced(&mut s, "agent:h/s/lead-2");
        assert!(!standing_lead(&s, id));
    }

    #[test]
    fn pane_only_is_only_for_an_agent_a_handoff_replaced() {
        // #699: `retire --pane-only` is the close the handoff could not land — the worktree
        // is the replacement's, so an agent no handoff replaced is refused before it is asked.
        let f = fx();
        let id = "agent:h/s/dv";
        let (mut s, _) = spawned_in(&f, id);
        s.spawns
            .insert("e2".into(), handed_in(&f, "agent:h/s/dv-2", id, "p2"));
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/dv-2".into(),
            old_closed: false,
            name: Default::default(),
        };
        let (_, req) = request(
            &s,
            "dv",
            "h",
            How {
                pane_only: true,
                ..How::default()
            },
            "fallback",
            "agent:h/s/me",
        )
        .unwrap();
        assert_eq!(req.agent, id);
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::None;
        let e = request(
            &s,
            "dv",
            "h",
            How {
                pane_only: true,
                ..How::default()
            },
            "fallback",
            "agent:h/s/me",
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("replaced"), "{e:#}");
        // No spawn record at all: nothing proves the tree belongs to a replacement.
        let e = request(
            &crate::state::State::default(),
            "dv",
            "h",
            How {
                pane_only: true,
                ..How::default()
            },
            "fallback",
            "agent:h/s/me",
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("replaced"), "{e:#}");
    }

    #[tokio::test]
    async fn the_last_chain_agent_s_retire_closes_the_replaced_panes_then_the_tree() {
        // #652: two handoffs left both predecessors up in the one tree. The last
        // agent's retire closes what the handoffs could not, then removes it.
        let f = fx();
        configure(&f);
        f.mark("agent:h/s/dv");
        let (mut s, _) = spawned_in(&f, "agent:h/s/dv");
        s.spawns.insert(
            "e2".into(),
            handed_in(&f, "agent:h/s/dv-2", "agent:h/s/dv", "p2"),
        );
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/dv-2".into(),
            old_closed: false,
            name: Default::default(),
        };
        s.spawns.get_mut("e2").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/s-1".into(),
            old_closed: false,
            name: Default::default(),
        };
        add_up(&mut s, "agent:h/s/dv-2", f.wt());
        s.agents.get_mut("agent:h/s/dv-2").unwrap().pane = Some("p2".into());
        let s1 = handed_in(&f, "agent:h/s/s-1", "agent:h/s/dv-2", "p3");
        s.spawns.insert("e3".into(), s1.clone());
        add_up(&mut s, "agent:h/s/s-1", f.wt());
        s.agents.get_mut("agent:h/s/s-1").unwrap().pane = Some("p3".into());
        // #691: the replaced pane is verified as `dv-2`'s, closed, and its workspace too.
        let (sock, calls) = herdr_holders(f.co.parent().unwrap(), &[("p2", "dv-2"), ("p3", "s-1")]);
        let d = run_here(&here_with(&f, &s, &s1, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert_eq!(
            *calls.lock().unwrap(),
            [
                "agent.get p1",
                "agent.get p2",
                "pane.close p2",
                "workspace.close",
                "agent.get p3",
                "pane.close p3"
            ],
            "the replaced pane and workspace close with the owner's pane"
        );
        assert!(!f.wt.exists());
    }

    #[tokio::test]
    async fn a_replaced_pane_another_agent_took_is_left_open_and_the_retire_goes_on() {
        // #691: herdr reuses pane ids; `agent.get` names another agent, so no close lands on it.
        let f = fx();
        configure(&f);
        f.mark("agent:h/s/dv");
        let (mut s, _) = spawned_in(&f, "agent:h/s/dv");
        s.spawns.insert(
            "e2".into(),
            handed_in(&f, "agent:h/s/dv-2", "agent:h/s/dv", "p2"),
        );
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/dv-2".into(),
            old_closed: false,
            name: Default::default(),
        };
        add_up(&mut s, "agent:h/s/dv", f.wt());
        s.agents.get_mut("agent:h/s/dv").unwrap().pane = Some("p1".into());
        add_up(&mut s, "agent:h/s/dv-2", f.wt());
        s.agents.get_mut("agent:h/s/dv-2").unwrap().pane = Some("p2".into());
        let sp = s.spawns["e2"].clone();
        let (sock, calls) = herdr_holders(
            f.co.parent().unwrap(),
            &[("p1", "stranger"), ("p2", "dv-2")],
        );
        let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        let calls = calls.lock().unwrap();
        assert_eq!(
            *calls,
            ["agent.get p1", "agent.get p2", "pane.close p2"],
            "only the owner's own pane closes"
        );
    }

    #[tokio::test]
    async fn a_chain_end_retire_names_the_borrowing_reviewer_then_retires_once_it_is_down() {
        // #708: the reviewer is only borrowing the tree, but while it is up it is the holder
        // the operator has to retire first. Once it is down the chain end owns the retire.
        let f = fx();
        configure(&f);
        let first = "agent:h/s/dv";
        let end = "agent:h/s/dv-2";
        let (mut s, _) = spawned_in(&f, first);
        s.spawns
            .insert("e2".into(), handed_in(&f, end, first, "p2"));
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: end.into(),
            old_closed: true,
            name: Default::default(),
        };
        add_up(&mut s, end, f.wt());
        s.agents.get_mut(end).unwrap().pane = Some("p2".into());
        let end_sp = s.spawns["e2"].clone();

        let rv = "agent:h/s/v-rv12-01234567";
        let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "v-rv12-01234567", "agent": rv, "host": "h", "session": "s", "repo": "o/r",
            "branch": "feat", "profile": "sonnet", "brief": "x", "worktree": f.wt(),
            "why": format!("{end} READY o/r#12 at 01234567; profile devin has review = \"sonnet\"")
        }))
        .unwrap();
        let at = chrono::Utc::now() - chrono::Duration::minutes(1);
        let reviewer = crate::state::Spawn::requested(request, "host:h".into(), "r".into(), at)
            .with_answer_for_test(
                Some(crate::event::SpawnResult {
                    branch: None,
                    agent: rv.into(),
                    ok: true,
                    pane: Some("pr".into()),
                    worktree: Some(f.wt().into()),
                    error: None,
                    model: None,
                }),
                Some(at),
            );
        assert!(crate::state::borrowed(&s, &reviewer));
        s.spawns.insert("rv".into(), reviewer.clone());
        add_up(&mut s, rv, f.wt());
        s.agents.get_mut(rv).unwrap().pane = Some("pr".into());

        let (sock, calls) = herdr_holders(
            f.co.parent().unwrap(),
            &[("p2", "dv-2"), ("pr", "v-rv12-01234567")],
        );
        let d = run_here(&here_with(&f, &s, &end_sp, sock.clone(), &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        let rv_short = crate::agent_id::short(rv);
        assert!(d.text.contains(rv_short), "the holder is named: {}", d.text);
        assert!(
            d.text.contains("a borrowing reviewer"),
            "why it holds the tree: {}",
            d.text
        );
        assert!(
            d.text.contains(&format!("retire {rv_short} first")),
            "the order is the next step: {}",
            d.text
        );
        assert!(f.wt.exists());
        assert!(calls.lock().unwrap().is_empty(), "nothing closes");

        let d = run_here(&here_with(&f, &s, &reviewer, sock.clone(), &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(
            d.text.contains("reviewed in its author's tree"),
            "the borrowing retire is only the pane close: {}",
            d.text
        );
        assert!(f.wt.exists(), "the author's tree stays");

        s.agents.remove(rv);
        s.agents.insert_away(rv.into(), chrono::Utc::now());
        let d = run_here(&here_with(&f, &s, &end_sp, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(!f.wt.exists());
    }

    #[tokio::test]
    async fn a_retire_refusal_names_a_newer_handoff_and_a_not_fleet_made_tree_is_left_named() {
        // #708: a holder names the holder and the order — the whole retire refuses, pane
        // included. #903: a spawn into an existing directory retires the pane and the agent
        // and leaves the tree, named — nothing proves the fleet made it.
        let f = fx();
        let id = "agent:h/s/dv";
        let (mut s, sp) = spawned_in(&f, id);
        let x = "agent:h/s/x-1";
        let mut handed = handed_in(&f, x, id, "px");
        handed.since += chrono::Duration::seconds(1);
        handed.set_answered_for_test(Some(handed.since));
        s.spawns.insert("e2".into(), handed);
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let d = run_here(&here_with(&f, &s, &sp, sock.clone(), &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        let x_short = crate::agent_id::short(x);
        assert!(d.text.contains(x_short), "the holder is named: {}", d.text);
        assert!(
            d.text.contains("a newer handoff"),
            "why it holds the tree: {}",
            d.text
        );
        assert!(
            d.text.contains(&format!("retire {x_short} first")),
            "the order is the next step: {}",
            d.text
        );
        assert!(f.wt.exists());
        assert!(calls.lock().unwrap().is_empty());

        let f = fx();
        let (mut s, mut sp) = spawned_in(&f, id);
        sp.request.worktree = Some(f.wt().into());
        s.spawns.insert("e1".into(), sp.clone());
        let (sock, calls) = herdr_holders(f.co.parent().unwrap(), &[("p1", "dv")]);
        let d = run_here(&here_with(&f, &s, &sp, sock.clone(), &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(d.text.contains("pane closed"), "{}", d.text);
        assert!(
            d.text.contains("no worktree the fleet made"),
            "the tree left is named with why: {}",
            d.text
        );
        assert!(d.text.contains(f.wt()), "{}", d.text);
        assert!(f.wt.exists(), "a tree the fleet cannot prove it made stays");
        assert_eq!(*calls.lock().unwrap(), ["agent.get p1", "pane.close p1"]);

        let f = fx();
        let (mut s, mut sp) = spawned_in(&f, id);
        sp.request.host = "other".into();
        s.spawns.insert("e1".into(), sp.clone());
        let d = run_here(&here_with(&f, &s, &sp, sock.clone(), &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        assert!(
            d.text.contains("its spawn is on other"),
            "the host cause is the one that applies: {}",
            d.text
        );
    }

    #[tokio::test]
    async fn two_agents_up_in_one_fleet_made_tree_are_not_told_to_retire_each_other() {
        let f = fx();
        let a = "agent:h/s/a";
        let x = "agent:h/s/x";
        let (mut s, asp) = spawned_in(&f, a);
        add_up(&mut s, x, f.wt());
        let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "x", "agent": x, "host": "h", "session": "s", "repo": "o/r",
            "branch": "feat", "profile": "p", "brief": "x", "worktree": f.wt(), "why": "t"
        }))
        .unwrap();
        let xsp = crate::state::Spawn::requested(
            request,
            "agent:h/s/me".into(),
            "p".into(),
            chrono::Utc::now() + chrono::Duration::seconds(1),
        )
        .with_answer_for_test(
            Some(crate::event::SpawnResult {
                branch: None,
                agent: x.into(),
                ok: true,
                pane: Some("px".into()),
                worktree: Some(f.wt().into()),
                error: None,
                model: None,
            }),
            None,
        );
        s.spawns.insert("e2".into(), xsp.clone());

        let (sock, _calls) = herdr(f.co.parent().unwrap());
        for sp in [&asp, &xsp] {
            let d = run_here(&here_with(&f, &s, sp, sock.clone(), &|| None)).await;
            assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
            assert!(
                d.text.contains("both are up in the tree"),
                "the deadlock is named: {}",
                d.text
            );
            assert!(
                d.text.contains("one pane must close first"),
                "the possible next step is named: {}",
                d.text
            );
            assert!(
                !d.text.contains("first, then"),
                "neither retire can go first: {}",
                d.text
            );
        }
        assert!(f.wt.exists());
    }

    pub(super) fn spawned_in(f: &Fx, id: &str) -> (crate::state::State, crate::state::Spawn) {
        let s = up_in(id, f.wt());
        let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "t-1", "agent": id, "host": "h", "session": "s", "repo": "o/r",
            "branch": "feat", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let sp = crate::state::Spawn::requested(
            request,
            "agent:h/s/me".into(),
            "p".into(),
            chrono::Utc::now(),
        )
        .with_answer_for_test(
            Some(crate::event::SpawnResult {
                branch: None,
                agent: id.into(),
                ok: true,
                pane: Some("p1".into()),
                worktree: Some(f.wt().into()),
                error: None,
                model: None,
            }),
            None,
        );
        let mut s = s;
        s.spawns.insert("e1".into(), sp.clone());
        (s, sp)
    }

    #[tokio::test]
    async fn an_unrecorded_agent_whose_tree_is_gone_has_its_pane_closed_first() {
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let mut s = up_in(id, f.wt());
        unstoppable(&mut s, id);
        let u = unrecorded(&s, id, "h").unwrap().unwrap();
        sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let path = PathArgs {
            state: &s,
            wt: u.tree.as_deref().unwrap_or_default(),
            host: "h",
            decide: None,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: false,
            given_up: None,
            persons_yes: false,
            prs: &|_| vec![],
        };
        let d = run_unrecorded(&u, &path, Some(&sock)).await;
        assert_eq!(d.outcome, RetireOutcome::Gone, "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
        assert!(d.text.contains("group 4000000"), "{}", d.text);
    }

    /// A detached job no process has: its mark cannot be read, so it is reported, not signalled.
    fn unstoppable(s: &mut crate::state::State, agent: &str) {
        s.detached.insert(
            "h:4000000".into(),
            crate::state::Detached {
                host: "h".into(),
                pid: 4_000_000,
                agent: agent.into(),
                cmd: None,
                started: Default::default(),
                since: chrono::Utc::now(),
                confirmed: true,
                sid: None,
            },
        );
    }

    /// Every kind of change at once, in a repository of the test's own.
    fn many_changes() -> Fx {
        use std::os::unix::fs::PermissionsExt;
        let f = fx();
        let put = |p: &str, b: &[u8]| std::fs::write(f.wt.join(p), b).unwrap();
        for p in [
            "staged",
            "unstaged",
            "gone",
            "gone-staged",
            "tool",
            "was-file",
            "renamed",
        ] {
            put(p, format!("{p}\nold\n").as_bytes());
        }
        put("bin", &[0, 159, 1, 2]);
        std::os::unix::fs::symlink("staged", f.wt.join("link")).unwrap();
        sh(&f.wt, &["add", "."]);
        sh(&f.wt, &["commit", "-qm", "more"]);
        put("staged", b"staged\nnew\n");
        sh(&f.wt, &["add", "staged"]);
        sh(&f.wt, &["rm", "-q", "gone-staged"]);
        sh(&f.wt, &["mv", "renamed", "under another name"]);
        put("unstaged", b"no newline at the end");
        std::fs::remove_file(f.wt.join("gone")).unwrap();
        let runs = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(f.wt.join("tool"), runs).unwrap();
        put("bin", &[0, 1, 0, 255, 254]);
        put("new", b"new\n");
        put("new.bin", &[0, 200, 0]);
        put("empty", b"");
        put("caf\u{e9}", b"a name\n");
        std::fs::remove_file(f.wt.join("link")).unwrap();
        std::os::unix::fs::symlink("unstaged", f.wt.join("link")).unwrap();
        std::os::unix::fs::symlink("nowhere", f.wt.join("new-link")).unwrap();
        std::fs::remove_file(f.wt.join("was-file")).unwrap();
        std::fs::create_dir(f.wt.join("was-file")).unwrap();
        put("was-file/in", b"in\n");
        f
    }

    /// Path, executable bit, and the bytes or the target of every file under `dir`.
    fn files_in(dir: &Path) -> BTreeMap<PathBuf, (bool, Vec<u8>)> {
        use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
        let mut out = BTreeMap::new();
        let mut folders = vec![dir.to_path_buf()];
        let mut all = Vec::new();
        while let Some(at) = folders.pop() {
            for e in std::fs::read_dir(at).unwrap() {
                let e = e.unwrap();
                match e.file_type().unwrap().is_dir() {
                    true => folders.push(e.path()),
                    false => all.push(e.path()),
                }
            }
        }
        for f in all {
            let rel = f.strip_prefix(dir).unwrap().to_path_buf();
            if rel.starts_with(".git") {
                continue;
            }
            let meta = std::fs::symlink_metadata(&f).unwrap();
            let held = match meta.is_symlink() {
                true => std::fs::read_link(&f)
                    .unwrap()
                    .as_os_str()
                    .as_bytes()
                    .to_vec(),
                false => std::fs::read(&f).unwrap(),
            };
            let runs = !meta.is_symlink() && meta.permissions().mode() & 0o100 != 0;
            out.insert(rel, (runs, held));
        }
        out
    }

    fn found_in(f: &Fx) -> Vec<Change> {
        changes(&f.wt, "main", "feat", false).unwrap()
    }

    fn no_patch_in(dir: &Path) -> bool {
        std::fs::read_dir(dir).map_or(true, |mut d| d.next().is_none())
    }

    /// #2567: the patch on a clean checkout of the same commit gives the same files.
    #[test]
    fn the_patch_gives_back_every_kind_of_change() {
        use std::os::unix::fs::PermissionsExt;
        let f = many_changes();
        let was = files_in(&f.wt);
        assert!(was.len() > 12, "{was:?}");
        let saved = save_patch(&f.wt, &f.patches, "feat", &found_in(&f)).unwrap();
        assert_eq!(saved.staged, None);
        let mode = std::fs::metadata(&saved.file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "its owner's alone");
        let clean = f.co.parent().unwrap().join("clean");
        let to = clean.to_str().unwrap();
        sh(&f.co, &["worktree", "add", "-q", "--detach", to, "feat"]);
        sh(&clean, &["apply", saved.file.to_str().unwrap()]);
        assert_eq!(files_in(&clean), was);
    }

    /// #2567: nobody has to decide about a patch that holds everything.
    #[tokio::test]
    async fn a_retire_saves_unsaved_changes_and_removes_the_tree() {
        let f = many_changes();
        configure(&f);
        let (s, sp) = spawned_in(&f, "agent:h/s/t-1");
        let (sock, _) = herdr(f.co.parent().unwrap());
        let go_on = || None;
        let here = here_with(&f, &s, &sp, sock, &go_on);
        let dir = patches_of_spawn(&here).unwrap();
        let d = run_here(&here).await;
        assert_eq!(d.outcome, RetireOutcome::Stashed, "{}", d.text);
        assert!(!f.wt.exists() && d.blocked.is_none());
        let patch = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(d.text.contains(&patch.display().to_string()), "{}", d.text);
        sh(&f.co, &["checkout", "-q", "feat"]);
        sh(&f.co, &["apply", "--check", patch.to_str().unwrap()]);
    }

    #[test]
    fn a_file_staged_and_changed_again_is_saved_twice() {
        let f = fx();
        std::fs::write(f.wt.join("a.txt"), "staged\n").unwrap();
        sh(&f.wt, &["add", "a.txt"]);
        std::fs::write(f.wt.join("a.txt"), "on disk\n").unwrap();
        let saved = save_patch(&f.wt, &f.patches, "feat", &found_in(&f)).unwrap();
        let staged = saved.staged.clone().expect("a patch of its own");
        assert!(staged.to_string_lossy().ends_with("-staged.patch"));
        let text = |p: &Path| std::fs::read_to_string(p).unwrap();
        assert!(text(&saved.file).contains("+on disk") && !text(&saved.file).contains("+staged"));
        assert!(text(&staged).contains("+staged") && !text(&staged).contains("+on disk"));
        assert!(saved.to_string().contains(&staged.display().to_string()));
        // Neither is left where one cannot be proved.
        let other = tempfile::tempdir().unwrap();
        let (patch, list) = (std::fs::read(&saved.file).unwrap(), found_paths(&["a.txt"]));
        let wrong = Some((patch.clone(), list.clone()));
        let now = chrono::Local::now;
        let e = write_proved(&f.wt, other.path(), "feat", (patch, list), wrong, now).unwrap_err();
        assert!(format!("{e:#}").contains("as it is staged"), "{e:#}");
        assert!(no_patch_in(other.path()));
    }

    fn found_paths(of: &[&str]) -> BTreeSet<Vec<u8>> {
        of.iter().map(|p| p.as_bytes().to_vec()).collect()
    }

    /// Whoever asks, these stay, and nothing of them is in a patch.
    #[tokio::test]
    async fn what_no_patch_can_carry_keeps_the_tree() {
        let conflict = |f: &Fx| {
            std::fs::write(f.wt.join("a.txt"), "ours\n").unwrap();
            sh(&f.wt, &["commit", "-qam", "ours"]);
            std::fs::write(f.co.join("a.txt"), "theirs\n").unwrap();
            sh(&f.co, &["commit", "-qam", "theirs"]);
            // With a name: git merges nothing for nobody, and that is no conflict.
            let merge = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "merge", "main"])
                .current_dir(&f.wt)
                .output();
            assert!(!merge.unwrap().status.success());
            let torn = git(&f.wt, &["ls-files", "-u"]).unwrap();
            assert!(!torn.is_empty(), "a conflict");
        };
        let forced = |f: &Fx| {
            f.dirty();
            std::fs::write(f.wt.join(".gitignore"), "hid\n").unwrap();
            std::fs::write(f.wt.join("hid"), "TOKEN\n").unwrap();
            sh(&f.wt, &["add", "-f", "hid"]);
        };
        let nested = |f: &Fx| {
            f.dirty();
            std::fs::create_dir(f.wt.join("inner")).unwrap();
            sh(&f.wt.join("inner"), &["init", "-q"]);
        };
        type Case<'a> = (&'a dyn Fn(&Fx), &'a str);
        let cases: [Case; 3] = [
            (&conflict, "\"a.txt\" in a conflict"),
            (&forced, "\"hid\" staged though git ignores it"),
            (&nested, "inner/ is a repository of its own"),
        ];
        for (make, why) in cases {
            for decide in [Decide::Save, Decide::Stash] {
                let f = fx();
                make(&f);
                let (got, _) = guarded(&f.plan(), f.wt(), Some(decide), WAIT)
                    .await
                    .unwrap();
                let Outcome::Refused(said) = got else {
                    panic!("{why}: {got:?}");
                };
                let said = said.to_string();
                assert!(said.contains(why) && !said.contains("TOKEN"), "{said}");
                assert!(f.wt.exists() && no_patch_in(&f.patches));
            }
        }
    }

    /// The comparison is with the disk, not only that the patch applies.
    #[test]
    fn a_patch_that_differs_from_the_disk_is_not_kept() {
        let f = fx();
        f.dirty();
        let saved = save_patch(&f.wt, &f.patches, "feat", &found_in(&f)).unwrap();
        let patch = std::fs::read(&saved.file).unwrap();
        let other = tempfile::tempdir().unwrap();
        let prove = |list: &[&str]| {
            let of = (patch.clone(), found_paths(list));
            write_proved(&f.wt, other.path(), "feat", of, None, chrono::Local::now)
        };
        std::fs::write(f.wt.join("left-out"), "x").unwrap();
        for (file, text) in [
            ("a.txt", "edited since"),
            ("new.txt", ""),
            ("left-out", "x"),
        ] {
            let was = std::fs::read(f.wt.join(file)).unwrap();
            std::fs::write(f.wt.join(file), text).unwrap();
            let e = prove(&["a.txt", "new.txt", file]).unwrap_err();
            assert!(
                format!("{e:#}").contains("as it is on disk"),
                "{file}: {e:#}"
            );
            assert!(no_patch_in(other.path()), "{file}");
            std::fs::write(f.wt.join(file), was).unwrap();
        }
        prove(&["a.txt", "new.txt"]).unwrap();
    }

    /// A filter that gives other bytes back than the disk has.
    #[tokio::test]
    async fn a_filter_that_changes_the_bytes_keeps_the_tree() {
        let f = fx();
        std::fs::write(f.wt.join(".gitattributes"), "*.up filter=up\n").unwrap();
        sh(&f.co, &["config", "filter.up.clean", "tr a-z A-Z"]);
        std::fs::write(f.wt.join("x.up"), "small\n").unwrap();
        sh(&f.wt, &["add", "."]);
        sh(&f.wt, &["commit", "-qm", "up"]);
        std::fs::write(f.wt.join("x.up"), "smaller\n").unwrap();
        let (got, _) = guarded(&f.plan(), f.wt(), Some(Decide::Save), WAIT)
            .await
            .unwrap();
        assert!(
            matches!(&got, Outcome::Refused(w) if w.to_string().contains("x.up")),
            "{got:?}"
        );
        assert!(f.wt.exists() && no_patch_in(&f.patches));
    }

    /// A full disk, said or not, leaves no file under any name.
    #[tokio::test]
    async fn a_cut_write_leaves_no_patch_and_keeps_the_tree() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let full = |f: &mut std::fs::File, b: &[u8]| {
            f.write_all(&b[..b.len() / 2])?;
            Err(std::io::ErrorKind::StorageFull.into())
        };
        assert!(write_unnamed(dir.path(), b"a whole patch", full).is_err());
        let silent = |f: &mut std::fs::File, b: &[u8]| f.write_all(&b[..b.len() / 2]);
        let e = write_unnamed(dir.path(), b"a whole patch", silent).unwrap_err();
        assert!(format!("{e:#}").contains("does not read back"), "{e:#}");
        assert!(no_patch_in(dir.path()));

        let f = fx();
        f.dirty();
        std::fs::write(&f.patches, "no folder").unwrap();
        let (got, _) = guarded(&f.plan(), f.wt(), Some(Decide::Save), WAIT)
            .await
            .unwrap();
        assert!(matches!(got, Outcome::Refused(_)), "{got:?}");
        assert!(f.wt.join("new.txt").exists());
    }

    /// `fx` whose checkout ignores env files, notes and pictures.
    fn fx_ignoring() -> Fx {
        let f = fx();
        configure(&f);
        for at in [&f.co, &f.wt] {
            std::fs::write(at.join(".env"), "KEY=same").unwrap();
        }
        let exclude = f.co.join(".git/info/exclude");
        std::fs::write(exclude, ".env\n*.md\n*.png\n").unwrap();
        f
    }

    #[tokio::test]
    async fn a_dirty_tree_with_an_unlike_secret_or_note_stays_for_a_lead() {
        for (file, text, why) in [
            (".env", "KEY=mine", r#"".env" differs"#),
            ("told.md", "KEY", r#""told.md" only there"#),
        ] {
            let f = fx_ignoring();
            f.dirty();
            std::fs::write(f.wt.join(file), text).unwrap();
            let (s, sp) = spawned_in(&f, "agent:h/s/t-1");
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
            assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
            assert!(
                d.text.contains(why) && !d.text.contains("KEY"),
                "{}",
                d.text
            );
            assert_eq!(d.blocked.expect("the lead is told").text, d.text);
            assert!(f.wt.exists() && !calls.lock().unwrap().iter().any(|c| c.contains("close")));
            // The lead's word takes it, and the answer names the file.
            let plan = f.plan();
            let (_a, b) = locks(&f.co, &f.wt, WAIT).await.unwrap();
            let (got, clean) = finish(&plan, f.wt(), Some(Decide::Stash), &b)
                .await
                .unwrap();
            assert!(matches!(got, Outcome::Stashed(_)), "{got:?}");
            assert!(clean.text().contains(why), "{}", clean.text());
        }
    }

    /// A secret git does not ignore: in no patch without a lead's word.
    #[tokio::test]
    async fn a_new_secret_git_does_not_ignore_stays_for_a_lead() {
        for add in [false, true] {
            let f = fx();
            std::fs::write(f.wt.join("my.pem"), "TOKEN").unwrap();
            if add {
                sh(&f.wt, &["add", "my.pem"]);
            }
            let (got, _) = guarded(&f.plan(), f.wt(), Some(Decide::Save), WAIT)
                .await
                .unwrap();
            let Outcome::Refused(why) = got else {
                panic!("{got:?}");
            };
            let why = why.to_string();
            assert!(
                why.contains(r#""my.pem""#) && !why.contains("TOKEN"),
                "{why}"
            );
            assert!(no_patch_in(&f.patches));
            let (got, _) = guarded(&f.plan(), f.wt(), Some(Decide::Stash), WAIT)
                .await
                .unwrap();
            assert!(matches!(got, Outcome::Stashed(_)), "{got:?}");
        }
    }

    /// A committed secret that changed, on disk or in the index alone, is no patch's without a
    /// lead's word; a deleted one holds nothing new, and a changed note is ordinary work.
    #[tokio::test]
    async fn a_changed_secret_git_tracks_stays_for_a_lead() {
        type Make = fn(&Path);
        let edit = |wt: &Path| std::fs::write(wt.join(".env"), "KEY=mine\n").unwrap();
        let cases: [(&str, Make, bool); 6] = [
            ("edited", edit, true),
            (
                "staged",
                |wt| {
                    std::fs::write(wt.join(".env"), "KEY=mine\n").unwrap();
                    sh(wt, &["add", ".env"]);
                },
                true,
            ),
            (
                "staged and set back",
                |wt| {
                    std::fs::write(wt.join(".env"), "KEY=mine\n").unwrap();
                    sh(wt, &["add", ".env"]);
                    std::fs::write(wt.join(".env"), "KEY=old\n").unwrap();
                },
                true,
            ),
            (
                "staged and deleted",
                |wt| {
                    std::fs::write(wt.join(".env"), "KEY=mine\n").unwrap();
                    sh(wt, &["add", ".env"]);
                    std::fs::remove_file(wt.join(".env")).unwrap();
                },
                true,
            ),
            (
                "deleted",
                |wt| std::fs::remove_file(wt.join(".env")).unwrap(),
                false,
            ),
            (
                "a note",
                |wt| std::fs::write(wt.join("told.md"), "changed\n").unwrap(),
                false,
            ),
        ];
        for (what, make, stays) in cases {
            let f = fx();
            std::fs::write(f.wt.join(".env"), "KEY=old\n").unwrap();
            std::fs::write(f.wt.join("told.md"), "a note\n").unwrap();
            sh(&f.wt, &["add", "."]);
            sh(&f.wt, &["commit", "-qm", "secret"]);
            make(&f.wt);
            let (got, _) = guarded(&f.plan(), f.wt(), Some(Decide::Save), WAIT)
                .await
                .unwrap();
            if !stays {
                assert!(matches!(got, Outcome::Stashed(_)), "{what}: {got:?}");
                continue;
            }
            let Outcome::Refused(why) = got else {
                panic!("{what}: {got:?}");
            };
            let why = why.to_string();
            assert!(why.contains(r#"".env""#) && !why.contains("KEY"), "{why}");
            assert!(f.wt.exists() && no_patch_in(&f.patches), "{what}");
            let (got, _) = guarded(&f.plan(), f.wt(), Some(Decide::Stash), WAIT)
                .await
                .unwrap();
            let Outcome::Stashed(saved) = got else {
                panic!("{what}: {got:?}");
            };
            let held = [Some(&saved.file), saved.staged.as_ref()];
            let held = held.into_iter().flatten();
            let text: String = held.map(|p| std::fs::read_to_string(p).unwrap()).collect();
            assert!(
                text.contains("+KEY=mine") && !f.wt.exists(),
                "{what}: {text}"
            );
        }
    }

    #[tokio::test]
    async fn a_clean_tree_goes_and_its_unlike_ignored_files_are_named() {
        for dirty in [false, true] {
            let f = fx_ignoring();
            let want = match dirty {
                // A picture alone keeps nothing.
                true => {
                    f.dirty();
                    r#"ignored files unlike the checkout's went with it: "shot.png" only there"#
                }
                false => {
                    std::fs::write(f.wt.join(".env"), "KEY=mine").unwrap();
                    r#"went with it: ".env" differs, "shot.png" only there"#
                }
            };
            std::fs::write(f.wt.join("shot.png"), "a picture").unwrap();
            let (s, sp) = spawned_in(&f, "agent:h/s/t-1");
            let (sock, _) = herdr(f.co.parent().unwrap());
            let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
            assert!(d.ok && !f.wt.exists(), "{}", d.text);
            assert!(
                d.text.contains(want) && !d.text.contains("KEY"),
                "{}",
                d.text
            );
        }
    }

    /// Between the first save and the last process that leaves: a file is saved too, and a secret
    /// keeps the tree.
    #[tokio::test]
    async fn what_appears_after_the_first_save_is_judged_again() {
        for (file, goes) in [("late.txt", true), (".env", false)] {
            let f = fx();
            std::fs::write(f.co.join(".git/info/exclude"), ".env\n").unwrap();
            f.dirty();
            let plan = f.plan();
            let first = save_patch(&f.wt, &f.patches, "feat", &found_in(&f)).unwrap();
            std::fs::write(f.wt.join(file), "late\n").unwrap();
            let again = saved_since(
                &plan,
                &f.wt,
                "feat",
                &first,
                Some(Decide::Save),
                found_in(&f),
            );
            match goes {
                true => {
                    let again = again.unwrap().expect("a patch that holds it");
                    let text = std::fs::read_to_string(again.file).unwrap();
                    assert!(
                        text.contains("+late") && text.contains("+untracked"),
                        "{text}"
                    );
                }
                false => {
                    let why = format!("{:#}", again.unwrap_err());
                    assert!(why.contains(r#"".env" only there"#), "{why}");
                }
            }
        }
    }

    /// The sweep's retire looks twice too, and both say the same of a secret: its lead hears it once.
    #[tokio::test]
    async fn a_secret_that_appears_during_the_sweeps_retire_keeps_the_tree() {
        let f = fx();
        f.dirty();
        let (plan, sweep) = (f.plan(), Some(Decide::Sweep));
        assert_eq!(assess(&plan, f.wt(), sweep), Ready::Go);
        let first = save_patch(&f.wt, &f.patches, "feat", &found_in(&f)).unwrap();
        std::fs::write(f.wt.join("my.pem"), "TOKEN").unwrap();
        // As `finish_leaving` ends: the last look, then its refusal.
        let now = found_in(&f);
        let e = saved_since(&plan, &f.wt, "feat", &first, sweep, now).unwrap_err();
        let last = not_stashed(&e, sweep, "could not stash since X: ");
        // The pane is closed between `assess` and this read.
        let (got, _) = guarded(&plan, f.wt(), sweep, WAIT).await.unwrap();
        let Outcome::Refused(next) = got else {
            panic!("{got:?}");
        };
        assert_eq!(last.episode(), next.episode());
        assert!(
            next.contains(r#""my.pem""#) && !next.contains("TOKEN"),
            "{next}"
        );
        assert!(f.wt.join("my.pem").exists());
        let held = std::fs::read_to_string(first.file).unwrap();
        assert!(!held.contains("TOKEN"), "{held}");
    }

    #[tokio::test]
    async fn a_second_tree_is_judged_alone() {
        let f = fx();
        f.dirty();
        let root = f.co.parent().unwrap();
        let trees = [root.join("two"), root.join("three")];
        for (t, b) in trees.iter().zip(["two", "three"]) {
            sh(
                &f.co,
                &["worktree", "add", "-q", t.to_str().unwrap(), "-b", b],
            );
            crate::sweep::made_long_ago(t);
            sh(
                &f.co,
                &["update-ref", &format!("refs/remotes/origin/{b}"), b],
            );
            std::fs::write(t.join("a.txt"), "work\n").unwrap();
        }
        std::fs::write(trees[1].join("my.key"), "TOKEN").unwrap();
        let plan = Plan {
            extra: &trees,
            ..f.plan()
        };
        let (got, clean) = guarded(&plan, f.wt(), Some(Decide::Save), WAIT)
            .await
            .unwrap();
        assert!(matches!(got, Outcome::Stashed(_)), "{got:?}");
        assert!(!trees[0].exists() && trees[1].join("my.key").exists());
        assert!(
            clean.extra_taken[0].contains("changes stashed in"),
            "{clean:?}"
        );
        assert!(clean.extra_left[0].contains(r#""my.key""#), "{clean:?}");
    }

    /// The answer is ok, and still the lead hears of a second tree that unsaved work keeps; of one
    /// in use or not proved the agent's it hears nothing new.
    #[tokio::test]
    async fn a_second_tree_that_stays_over_unsaved_work_is_told_to_the_lead() {
        for secret in [true, false] {
            let f = fx();
            configure(&f);
            let id = "agent:h/s/t-1";
            let (mut s, sp) = spawned_in(&f, id);
            s.spawned.insert(id.into());
            let two = tree_of(&f.co, "tmp/t-1-two");
            mark(&two, id);
            let mut inside = None;
            match secret {
                true => std::fs::write(two.join("my.key"), "TOKEN").unwrap(),
                false => {
                    let sleep = Command::new("sleep").arg("30").current_dir(&two).spawn();
                    inside = Some(sleep.unwrap());
                }
            }
            let (sock, _) = herdr(f.co.parent().unwrap());
            let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
            if let Some(mut sleep) = inside {
                sleep.kill().unwrap();
                sleep.wait().unwrap();
            }
            assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
            assert!(!f.wt.exists() && two.exists(), "{}", d.text);
            assert!(d.text.contains("worktrees left: "), "{}", d.text);
            assert_eq!(d.blocked.is_some(), secret, "{}", d.text);
            if let Some(told) = d.blocked {
                let (to, kind) = (told.to.as_str(), told.kind.as_str());
                assert_eq!((to, kind), ("agent:h/s/me", "BLOCKED"));
                assert!(told.text.contains(r#""my.key""#), "{}", told.text);
                assert!(!told.text.contains("TOKEN"), "{}", told.text);
            }
        }
    }

    /// What is written in an extra tree after its first look is saved, or keeps the tree.
    #[test]
    fn the_last_look_at_an_extra_tree_loses_nothing() {
        let save = Some(Decide::Save);
        let f = fx();
        let plan = f.plan();
        assert_eq!(
            last_look(&plan, &f.wt, "feat", None, true, save).unwrap(),
            None
        );
        std::fs::write(f.wt.join("late.txt"), "late\n").unwrap();
        for decide in [save, Some(Decide::Delete), None] {
            let left = last_look(&plan, &f.wt, "feat", None, true, decide).unwrap_err();
            assert!(left.lead && left.why.contains("uncommitted"), "{left:?}");
        }
        let first = save_patch(&f.wt, &f.patches, "feat", &found_in(&f)).unwrap();
        let look = || last_look(&plan, &f.wt, "feat", Some(&first), false, save);
        assert_eq!(look().unwrap(), None, "as it was saved");
        std::fs::write(f.wt.join("later.txt"), "later\n").unwrap();
        let later = look().unwrap().expect("saved too");
        let text = std::fs::read_to_string(later.file).unwrap();
        assert!(
            text.contains("+later") && text.contains("+late\n"),
            "{text}"
        );
        std::fs::write(f.wt.join("my.key"), "TOKEN").unwrap();
        let left = look().unwrap_err();
        assert!(left.lead && left.why.contains("my.key"), "{left:?}");
    }

    /// By path no host tells the lead: the answer carries the message.
    #[tokio::test]
    async fn a_retire_by_path_that_stays_has_a_word_for_the_lead() {
        let f = fx();
        let mut s = crate::state::State::default();
        for e in super::spawned_at("h", f.wt()) {
            s.apply(&e);
        }
        std::fs::write(f.wt.join("my.key"), "TOKEN").unwrap();
        let args = |decide, given_up| PathArgs {
            state: &s,
            wt: f.wt(),
            host: "h",
            decide,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: false,
            given_up,
            persons_yes: true,
            prs: &|_: &str| Vec::new(),
        };
        let d = run_path(&args(None, None)).await;
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        assert!(d.text.contains(r#""my.key""#), "{}", d.text);
        let told = d.blocked.expect("for the lead");
        assert_eq!((told.kind.as_str(), &told.text), ("BLOCKED", &d.text));
        // A give-up saves nothing, and keep keeps.
        std::fs::remove_file(f.wt.join("my.key")).unwrap();
        f.dirty();
        let d = run_path(&args(None, Some(&[]))).await;
        assert!(!d.ok && f.wt.exists(), "{}", d.text);
        let d = run_path(&args(Some(Decide::Keep), None)).await;
        assert_eq!(d.outcome, RetireOutcome::Kept, "{}", d.text);
        let d = run_path(&args(None, None)).await;
        assert_eq!(d.outcome, RetireOutcome::Stashed, "{}", d.text);
    }

    /// #2851: two trees on one branch name stashed in the same second, and two kept trees'
    /// commits under one name: each patch stays.
    #[test]
    fn a_patch_never_replaces_one_with_other_content() {
        let (a, b) = (fx(), fx());
        let dir = tempfile::tempdir().unwrap();
        let at = chrono::Local::now();
        let stash = |f: &Fx, text: &str| {
            std::fs::write(f.wt.join("a.txt"), text).unwrap();
            let found = changes(&f.wt, "main", "feat", false).unwrap();
            save_patch_at(&f.wt, dir.path(), "feat", &found, || at)
                .unwrap()
                .file
        };
        let (one, two) = (stash(&a, "first\n"), stash(&b, "second\n"));
        assert!(two.to_string_lossy().ends_with("-2.patch"), "{two:?}");
        assert_ne!(one, two);
        assert!(std::fs::read_to_string(&one).unwrap().contains("+first"));
        assert!(std::fs::read_to_string(&two).unwrap().contains("+second"));

        let commit = |f: &Fx, text: &str| {
            std::fs::write(f.wt.join("a.txt"), text).unwrap();
            sh(&f.wt, &["commit", "-qam", text.trim()]);
            stash_commits(&f.wt, 1, dir.path(), "feat").unwrap()
        };
        let one = commit(&a, "third\n");
        let two = commit(&b, "fourth\n");
        assert_ne!(one, two);
        assert!(std::fs::read_to_string(&one).unwrap().contains("third"));
        // The same commits again are the file that is there.
        assert_eq!(stash_commits(&b.wt, 1, dir.path(), "feat").unwrap(), two);
        let mut unread = None;
        let (_, commits) = patches_of(dir.path(), "/x", None, &["feat"], &mut unread).unwrap();
        let mut both = [one, two];
        both.sort();
        assert_eq!(commits, both);
    }

    /// #2851: what a process writes after the stash, before it ends, is saved too.
    #[tokio::test]
    async fn what_is_written_after_the_stash_is_saved_too() {
        for late in [true, false] {
            let f = fx();
            std::fs::write(f.wt.join("a.txt"), "changed\n").unwrap();
            let ready = f.co.parent().unwrap().join("ready");
            let write = if late { "echo late > late.txt; " } else { "" };
            let mut leftover = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!(
                    "trap '{write}exit 0' TERM; : > {}; while :; do sleep 0.1; done",
                    ready.display()
                ))
                .current_dir(&f.wt)
                .spawn()
                .unwrap();
            while !ready.exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
            // It ends as the stop would end it, after the stash was written: the hook's first
            // step, which runs before the tree goes.
            let pid = leftover.id() as libc::pid_t;
            let patches = f.patches.clone();
            let ends = std::thread::spawn(move || {
                while std::fs::read_dir(&patches).map_or(true, |mut d| d.next().is_none()) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                // SAFETY: a signal to the child this test started.
                unsafe { libc::kill(pid, libc::SIGTERM) };
                leftover.wait().unwrap();
            });
            let (a, b) = locks(&f.co, &f.wt, WAIT).await.unwrap();
            let (outcome, clean) = finish(&f.plan(), f.wt(), Some(Decide::Stash), &b)
                .await
                .unwrap();
            drop(a);
            ends.join().unwrap();
            assert!(matches!(outcome, Outcome::Stashed(_)), "{outcome:?}");
            match late {
                true => {
                    let later = &clean.stashed_later.as_ref().expect("saved").file;
                    assert!(std::fs::read_to_string(later).unwrap().contains("late"));
                    assert!(clean.text().contains(&later.display().to_string()));
                }
                false => {
                    assert_eq!(clean.stashed_later, None);
                    assert_eq!(std::fs::read_dir(&f.patches).unwrap().count(), 1);
                }
            }
        }
    }

    #[tokio::test]
    async fn a_gone_tree_whose_pane_will_not_close_is_refused() {
        let f = fx();
        let (s, sp) = spawned_in(&f, "agent:h/s/t-1");
        sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
        let reply = r#"{"id":"fleet","error":{"message":"no"}}"#;
        let (sock, _) = herdr_replying(f.co.parent().unwrap(), reply);
        let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
    }

    /// #2714: a retire cut after the removal told nobody where the work went.
    #[tokio::test]
    async fn a_gone_answer_names_the_work_saved_from_that_tree() {
        let f = fx();
        let (s, sp) = spawned_in(&f, "agent:h/s/t-1");
        let origin = ["remote", "add", "origin", "git@github.com:o/r.git"];
        sh(&f.co, &origin);
        std::fs::write(f.wt.join("new.txt"), "new\n").unwrap();
        std::fs::write(f.wt.join("new.bin"), [0u8, 159, 1]).unwrap();
        let (sock, _) = herdr(f.co.parent().unwrap());
        let go_on = || None;
        let here = here_with(&f, &s, &sp, sock, &go_on);
        let dir = patches_of_spawn(&here).unwrap();
        let found = vec![];
        let saved = save_patch(&f.wt, &dir, "t-1", &found).unwrap().file;
        // A link and another tree's patch are not named.
        std::os::unix::fs::symlink(&saved, dir.join("link.patch")).unwrap();
        std::fs::write(dir.join("other.patch"), "agent-fleet-tree: /elsewhere\n").unwrap();
        // It still applies, the untracked file and the binary one with it.
        let patch = saved.to_string_lossy().into_owned();
        sh(&f.co, &["apply", "--check", &patch]);
        sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
        let d = run_here(&here).await;
        assert_eq!(d.outcome, RetireOutcome::Gone, "{}", d.text);
        let named = format!("saved from it: {patch} (on this host)");
        assert!(d.text.ends_with(&named), "{}", d.text);
    }

    #[test]
    fn a_patches_folder_that_cannot_be_listed_is_said_not_failed() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let said = saved_work(Ok(file.path().into()), "/w/t", None, &[]);
        assert!(
            said.starts_with("\nsaved work not looked for: list "),
            "{said}"
        );
        assert_eq!(saved_work(Ok("/w/none".into()), "/w/t", None, &[]), "");
        assert_eq!(tree_line("/w/a\nb"), None);
    }

    #[tokio::test]
    async fn a_gone_answer_says_which_processes_it_could_not_stop() {
        let f = fx();
        let id = "agent:h/s/t-1";
        let (mut s, sp) = spawned_in(&f, id);
        unstoppable(&mut s, id);
        sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
        let (sock, _) = herdr(f.co.parent().unwrap());
        let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Gone, "{}", d.text);
        assert!(d.text.contains("group 4000000"), "{}", d.text);
    }

    /// #1440 with real processes. Linux only: a copy of macOS's `/bin/sh` does not run.
    #[cfg(target_os = "linux")]
    mod bare_scratch_hub {
        use super::*;
        use std::os::unix::process::CommandExt;

        /// A test hub as #1440's trial started one: from `dir` (also its data root), with an empty
        /// environment, its launcher gone. It is `sh` under the name `agent-fleet` running the
        /// script `hub`, copied by another process so no fork here holds its write fd.
        fn bare_hub(dir: &Path) -> u32 {
            bare_hub_at(dir, dir)
        }

        /// `bare_hub` with its data dir in `home`, its program and cwd in `dir`.
        fn bare_hub_at(dir: &Path, home: &Path) -> u32 {
            std::fs::create_dir_all(home).unwrap();
            std::fs::create_dir_all(dir.join("bin")).unwrap();
            let bin = dir.join("bin/agent-fleet");
            let copy = std::process::Command::new("cp")
                .args(["/bin/sh".as_ref(), bin.as_os_str()])
                .status()
                .unwrap();
            assert!(copy.success());
            // Short: a hub a failed test leaves behind ends by itself.
            std::fs::write(dir.join("hub"), "sleep 30\n:\n").unwrap();
            let out = std::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    "bin/agent-fleet hub >/dev/null 2>&1 </dev/null & echo $!",
                ])
                .current_dir(dir)
                .env_clear()
                .env("AGENT_FLEET_HOME", home)
                .process_group(0)
                .output()
                .unwrap();
            let pid = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
            // Until it is the program and no longer the shell that starts it.
            for _ in 0..500 {
                let procs = crate::scan::Procs::read();
                if procs.0.get(&pid).is_some_and(|p| p.name == "agent-fleet") {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            pid
        }

        /// Whether `pid` still runs; a zombie its new parent has not reaped does not.
        fn runs(pid: u32) -> bool {
            crate::scan::Procs::read()
                .0
                .get(&pid)
                .is_some_and(|p| !p.zombie)
        }

        /// Stops a test's own `bare_hub`, by pid and start, as the fleet stops a proven daemon.
        async fn stop_bare_hub(pid: u32) {
            let procs = crate::scan::Procs::read();
            let Some(p) = procs.0.get(&pid).filter(|p| !p.zombie) else {
                return;
            };
            let it = [crate::scan::Leftover {
                pid,
                started: p.started,
                command: "bare_hub".into(),
            }];
            stop_scratch(&it, &|_, _| false).await;
        }

        /// #1440: a retire stops the test hub the agent left in its own scratch, though no mark
        /// names it and its cwd is in no tree.
        #[tokio::test]
        async fn a_retire_stops_the_bare_hub_in_the_agents_scratch() {
            let agent = "agent:h/s/me";
            let scratch = crate::tmpdir::dir(agent).unwrap();
            let mine = bare_hub(&scratch);
            let other_dir = crate::tmpdir::dir("agent:h/s/other").unwrap();
            let other = bare_hub(&other_dir);
            let state = crate::state::State::default();
            let notes = stop_detached_in(&state, "h", agent, &|_| None).await;
            let (mine_runs, other_runs) = (runs(mine), runs(other));
            stop_bare_hub(other).await;
            let _ = std::fs::remove_dir_all(crate::tmpdir::base().unwrap());
            assert!(!mine_runs, "{notes:?}");
            assert!(other_runs, "another agent's scratch is left alone");
        }

        /// #1440: what counts as left in a scratch, before the folder goes and after.
        #[tokio::test]
        async fn a_scratch_leak_needs_the_folder_or_its_deleted_mark() {
            // Plain, and with the root behind a link, as `~/.cache` may be (#2456).
            for linked in [false, true] {
                let t = tempfile::tempdir().unwrap();
                let base = root(t.path(), linked);
                let dir = base.join("s/me");
                let hub = bare_hub(&dir);
                let mine = crate::kill::ScratchDir::of(&base, "agent:h/s/me").unwrap();
                let other = crate::kill::ScratchDir::of(&base, "agent:h/s/m").unwrap();
                let got = (
                    found(hub, &mine, Scratch::Deleting, false),
                    found(hub, &mine, Scratch::Deleting, true),
                    found(hub, &other, Scratch::Deleting, false),
                    found(hub, &mine, Scratch::Deleted, false),
                );
                std::fs::remove_dir_all(&dir).unwrap();
                let after = found(hub, &mine, Scratch::Deleted, false);
                // Also when asked for after the folder is gone, as the later pass does.
                let later = crate::kill::ScratchDir::of(&base, "agent:h/s/me").unwrap();
                let later = found(hub, &later, Scratch::Deleted, false);
                stop_bare_hub(hub).await;
                assert_eq!(got, (true, false, false, false), "linked: {linked}");
                assert!(after && later, "linked: {linked}");
            }
        }

        /// #2456: a process whose only tie to a scratch is the data dir it names.
        #[tokio::test]
        async fn a_data_dir_in_a_scratch_counts_in_either_spelling_and_where_it_leads() {
            for linked in [false, true] {
                let t = tempfile::tempdir().unwrap();
                let base = root(t.path(), linked);
                let (me, theirs) = (base.join("s/me"), base.join("s/other"));
                std::fs::create_dir_all(&theirs).unwrap();
                std::fs::create_dir_all(&me).unwrap();
                std::os::unix::fs::symlink(&theirs, me.join("to-other")).unwrap();
                let mine = crate::kill::ScratchDir::of(&base, "agent:h/s/me").unwrap();
                let other = crate::kill::ScratchDir::of(&base, "agent:h/s/other").unwrap();
                let out = t.path().join("elsewhere");

                let hub = bare_hub_at(&out, &me.join("data"));
                let own = found(hub, &mine, Scratch::Deleting, false);
                stop_bare_hub(hub).await;
                assert!(own, "linked: {linked}");

                // Spelled in my scratch, led into theirs: proves nothing for either.
                let hub = bare_hub_at(&out, &me.join("to-other/data"));
                let got = (
                    found(hub, &mine, Scratch::Deleting, false),
                    found(hub, &other, Scratch::Deleting, false),
                );
                stop_bare_hub(hub).await;
                assert_eq!(got, (false, false), "linked: {linked}");

                // A neighbour whose name begins the same, and a person's own, stay.
                for home in [base.join("s/me-too/data"), t.path().join("person")] {
                    let hub = bare_hub_at(&out, &home);
                    let got = found(hub, &mine, Scratch::Deleting, false);
                    stop_bare_hub(hub).await;
                    assert!(!got, "linked: {linked}, {}", home.display());
                }
            }
        }

        /// A scratch root under `t`, behind a link when asked.
        fn root(t: &Path, linked: bool) -> PathBuf {
            let t = std::fs::canonicalize(t).unwrap();
            std::fs::create_dir(t.join("real")).unwrap();
            if !linked {
                return t.join("real");
            }
            std::os::unix::fs::symlink(t.join("real"), t.join("link")).unwrap();
            t.join("link")
        }

        fn found(pid: u32, dir: &crate::kill::ScratchDir, when: Scratch, kept: bool) -> bool {
            let procs = crate::scan::Procs::read();
            let live = std::collections::HashSet::new();
            scratch_leaks(&procs, dir, "agent:h/s/me", &live, when, &|_| kept)
                .iter()
                .any(|l| l.pid == pid)
        }
    }

    /// #840: a provable test daemon rooted in the tree is the retire's own to stop; a
    /// registered instance's daemon rooted there, a test daemon rooted elsewhere, and the
    /// caller's own lineage are not.
    #[test]
    fn a_test_daemon_in_the_tree_is_the_retires_own_stop() {
        let daemon = |pid: u32, ppid: u32, cwd: &str, args: &str| crate::scan::Proc {
            start: None,
            ppid,
            cpu_ms: 0,
            rss_kb: 0,
            name: "agent-fleet".into(),
            cwd: Some(cwd.into()),
            deleted: false,
            args: Some(args.into()),
            started: Some(chrono::Utc::now()),
            pgid: Some(pid),
            sid: None,
            zombie: false,
            service: None,
        };
        let bench = "agent-fleet --instance bench hub --listen 127.0.0.1:7715";
        let proc = |pid: u32, ppid: u32, name: &str, cwd: &str| crate::scan::Proc {
            name: name.into(),
            args: Some(name.into()),
            ..daemon(pid, ppid, cwd, name)
        };
        let mut managed = daemon(46, 1, "/wt", bench);
        managed.service = Some("systemd".into());
        let mut leaked = proc(60, 1, "bash", "/wt");
        leaked.pgid = Some(60);
        let procs = crate::scan::Procs(
            [
                (
                    40,
                    daemon(
                        40,
                        1,
                        "/wt",
                        "agent-fleet --instance bench hub --listen 127.0.0.1:7715",
                    ),
                ),
                (41, daemon(41, 1, "/wt", "agent-fleet hub")),
                (
                    42,
                    daemon(42, 1, "/else", "agent-fleet --instance bench hub"),
                ),
                // A live agent's still-parented test hub (43), one a real daemon still
                // parents (45), a service manager's own (46) and one whose data dir is no
                // throwaway (48) are foreign: a retire never signals them.
                (43, daemon(43, 70, "/wt", bench)),
                (45, daemon(45, 41, "/wt", bench)),
                (46, managed),
                (47, daemon(47, 60, "/wt", bench)),
                (48, daemon(48, 1, "/wt", "agent-fleet --instance bogus hub")),
                // A throwaway `AGENT_FLEET_HOME` data root is a test too: stopped.
                (49, daemon(49, 1, "/wt", "agent-fleet --instance zzz hub")),
                (50, daemon(50, 1, "/wt", "agent-fleet --instance bench hub")),
                // A child of the leaked test hub: part of its tree, stopped with it.
                (62, proc(62, 40, "worker", "/wt")),
                (60, leaked),
                (70, proc(70, 71, "bash", "/wt")),
                (71, proc(71, 1, "claude", "/wt")),
            ]
            .into(),
        );
        let registered = vec![
            ("default".to_string(), "/data/agent-fleet".to_string()),
            (
                "web".to_string(),
                "/data/agent-fleet/instances/web".to_string(),
            ),
        ];
        let env = |pid: u32, k: &str| match (pid, k) {
            // `HOME`, not `XDG_DATA_HOME`, puts the data root under /tmp on every
            // platform: the XDG spell is Linux-only.
            (40 | 42 | 43 | 45 | 46 | 47 | 50, "XDG_DATA_HOME") => Some("/tmp/t1".into()),
            (40 | 42 | 43 | 45 | 46 | 47 | 50, "HOME") => Some("/tmp/t1".into()),
            (48, "AGENT_FLEET_HOME") => Some("/srv/fleet".into()),
            (49, "AGENT_FLEET_HOME") => Some("/tmp/f9".into()),
            (_, "HOME") => Some("/u".into()),
            _ => None,
        };
        // 50 is the retire command's own lineage: never a leftover to signal. 47 is under a
        // reparented shell that leaked into the tree: part of the same leak, stopped too.
        let me = std::collections::HashSet::from([50, 99]);
        let (grounds, own) = (["/tmp".to_string()], ["/wt".to_string()]);
        let daemons = test_daemons_in(
            &procs,
            "/wt",
            &me,
            &registered,
            &grounds,
            &own,
            &env,
            None,
            &|_| None,
        );
        let pids: Vec<u32> = daemons.iter().map(|l| l.pid).collect();
        assert_eq!(pids, [40, 47, 49, 62]);
    }

    /// #891: a test hub whose data dir is in the retired agent's own fleet scratch is the
    /// retire's to stop; the same hub in another agent's scratch is not.
    #[test]
    fn a_test_hub_in_the_retired_agents_scratch_is_stopped_and_in_anothers_refused() {
        let hub = |pid: u32| crate::scan::Proc {
            start: None,
            ppid: 1,
            cpu_ms: 0,
            rss_kb: 0,
            name: "agent-fleet".into(),
            cwd: Some("/wt".into()),
            deleted: false,
            args: Some(
                "t-base/debug/agent-fleet --instance bench hub --listen 127.0.0.1:7715".into(),
            ),
            started: Some(chrono::Utc::now()),
            pgid: Some(pid),
            sid: None,
            zombie: false,
            service: None,
        };
        let procs = crate::scan::Procs([(40, hub(40)), (41, hub(41))].into());
        let base = "/cache/agent-fleet/tmp";
        let env = |pid: u32, k: &str| match (pid, k) {
            (40, "AGENT_FLEET_HOME" | "HOME") => Some(format!("{base}/s/me/h1")),
            (41, "AGENT_FLEET_HOME" | "HOME") => Some(format!("{base}/s/other/h1")),
            _ => None,
        };
        let registered = vec![("default".to_string(), "/data/agent-fleet".to_string())];
        let mut own = vec!["/wt".to_string()];
        own.extend(crate::kill::scratch_grounds(
            Some(Path::new(base)),
            Some("agent:h/s/me"),
        ));
        let me = std::collections::HashSet::new();
        let daemons = test_daemons_in(
            &procs,
            "/wt",
            &me,
            &registered,
            &[],
            &own,
            &env,
            None,
            &|_| None,
        );
        let pids: Vec<u32> = daemons.iter().map(|l| l.pid).collect();
        assert_eq!(pids, [40]);
        // With no agent named, its scratch is no ground: refused too.
        let daemons = test_daemons_in(
            &procs,
            "/wt",
            &me,
            &registered,
            &[],
            &["/wt".into()],
            &env,
            None,
            &|_| None,
        );
        assert!(daemons.is_empty());
    }

    /// #1106: the retired agent's own marked `agent-fleet read` left in the tree (under a
    /// reparented wait loop) is stopped; another agent's mark, an unreadable environment
    /// and a hub/host are not.
    #[test]
    fn the_retired_agents_marked_cli_call_is_its_leftover() {
        let mk = |pid: u32, ppid: u32, name: &str, args: &str| crate::scan::Proc {
            start: None,
            ppid,
            cpu_ms: 0,
            rss_kb: 0,
            name: name.into(),
            cwd: Some("/wt".into()),
            deleted: false,
            args: Some(args.into()),
            started: Some(chrono::Utc::now()),
            pgid: Some(pid),
            sid: None,
            zombie: false,
            service: None,
        };
        let procs = crate::scan::Procs(
            [
                (60, mk(60, 1, "bash", "bash")),
                (
                    61,
                    mk(61, 60, "agent-fleet", "agent-fleet read agent:h/s/me"),
                ),
                (62, mk(62, 60, "agent-fleet", "agent-fleet --as x ps")),
                (63, mk(63, 60, "agent-fleet", "agent-fleet tell a")),
                (64, mk(64, 60, "agent-fleet", "agent-fleet host")),
            ]
            .into(),
        );
        let mark = |pid: u32| {
            let a = match pid {
                61 | 64 => "agent:h/s/me",
                62 => "agent:h/s/other",
                _ => return None, // 63: unreadable
            };
            Some(crate::scan::Marks {
                agent: Some(a.into()),
                pane: None,
            })
        };
        let registered = vec![("default".to_string(), "/data".to_string())];
        let go = |agent| {
            test_daemons_in(
                &procs,
                "/wt",
                &Default::default(),
                &registered,
                &[],
                &[],
                &|_, _| None,
                agent,
                &mark,
            )
            .iter()
            .map(|l| l.pid)
            .collect::<Vec<_>>()
        };
        assert_eq!(go(Some("agent:h/s/me")), [61]);
        assert!(go(None).is_empty());
    }

    /// #891: a hub of the default instance name (no `--instance`, no `AGENT_FLEET_INSTANCE`)
    /// counts as a test daemon only in a per-agent ground: in the retired agent's scratch it
    /// is stopped; under a bare temp root, or on the registered default instance's own data
    /// dir, it is refused.
    #[test]
    fn a_default_named_test_hub_counts_only_in_a_per_agent_ground() {
        let hub = |pid: u32| crate::scan::Proc {
            start: None,
            ppid: 1,
            cpu_ms: 0,
            rss_kb: 0,
            name: "agent-fleet".into(),
            cwd: Some("/wt".into()),
            deleted: false,
            args: Some("t-base/debug/agent-fleet hub --listen 127.0.0.1:7715".into()),
            started: Some(chrono::Utc::now()),
            pgid: Some(pid),
            sid: None,
            zombie: false,
            service: None,
        };
        let procs = crate::scan::Procs([(40, hub(40)), (41, hub(41)), (42, hub(42))].into());
        let base = "/cache/agent-fleet/tmp";
        let env = |pid: u32, k: &str| match (pid, k) {
            (40, "AGENT_FLEET_HOME") => Some(format!("{base}/s/me/h1")),
            (41, "AGENT_FLEET_HOME") => Some("/tmp/h1".into()),
            (42, "AGENT_FLEET_HOME") => Some(format!("{base}/s/me/fleet")),
            (_, "HOME") => Some("/u".into()),
            _ => None,
        };
        // The registered default instance's data dir happens to sit in the agent's scratch.
        let registered = vec![("default".to_string(), format!("{base}/s/me/fleet"))];
        let mut own = vec!["/wt".to_string()];
        own.extend(crate::kill::scratch_grounds(
            Some(Path::new(base)),
            Some("agent:h/s/me"),
        ));
        let me = std::collections::HashSet::new();
        let grounds = ["/tmp".to_string()];
        let daemons = test_daemons_in(
            &procs,
            "/wt",
            &me,
            &registered,
            &grounds,
            &own,
            &env,
            None,
            &|_| None,
        );
        let pids: Vec<u32> = daemons.iter().map(|l| l.pid).collect();
        assert_eq!(pids, [40]);
    }

    const FLEET_TOML: &str = r#"
session = "s"
brief = "b.md"
base = "main"
[profiles.p]
kind = "claude"
prefix = "t-"
[[rules]]
profile = "p"
"#;

    pub(super) fn configure(f: &Fx) {
        std::fs::create_dir_all(f.co.join(".agent-fleet")).unwrap();
        std::fs::write(f.co.join(".agent-fleet/fleet.toml"), FLEET_TOML).unwrap();
        let url = "https://github.com/o/r.git";
        sh(&f.co, &["remote", "add", "origin", url]);
        // As pushed: a rule takes no tree whose commits no remote has.
        sh(&f.co, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    }

    /// Appends `body` as written `age_min` ago; returns the event id.
    pub(super) fn wrote(
        store: &crate::store::Store,
        body: crate::event::Known,
        age_min: i64,
    ) -> String {
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: "agent:h/s/me".into(),
        };
        let mut e = Envelope::new(actor, "p", body).into_event();
        e.ts = chrono::Utc::now() - chrono::Duration::minutes(age_min);
        store.append(&e).unwrap();
        e.id
    }

    pub(super) fn asked(decide: Option<&str>) -> crate::event::Known {
        crate::event::Known::RetireRequested(crate::event::RetireRequested {
            agent: "agent:h/s/t-1".into(),
            host: "h".into(),
            decide: decide.map(Into::into),
            rule: None,
            replace_lead: None,
        })
    }

    #[test]
    fn a_local_recorded_retire_is_a_host_request_not_a_local_run() {
        let f = fx();
        let (s, _) = spawned_in(&f, "agent:h/s/t-1");
        let (project, req) =
            request(&s, "t-1", "h", How::default(), "fallback", "agent:h/s/me").unwrap();
        assert_eq!(project, "p");
        assert_eq!(req.agent, "agent:h/s/t-1");
        assert_eq!(req.host, "h");
    }

    #[test]
    fn an_unrecorded_local_retire_is_a_host_request_too() {
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let s = up_in(id, f.wt());
        let (project, req) = request(&s, "t-1", "h", How::default(), "fallback", id).unwrap();
        assert_eq!(project, "fallback");
        assert_eq!(req.agent, id);
        assert_eq!(req.host, "h");
    }

    #[test]
    fn a_spawn_since_the_ask_spares_the_agent_unless_it_failed() {
        for (ok, removed) in [(None, false), (Some(true), false), (Some(false), true)] {
            let f = fx();
            let id = "agent:h/s/t-1";
            let (mut s, mut sp) = spawned_in(&f, id);
            let now = chrono::Utc::now();
            // The agent's own spawn is older than the request; the one under test is newer.
            s.spawns.get_mut("e1").unwrap().since = now - chrono::Duration::hours(1);
            let r = Retire::requested(
                crate::event::RetireRequested {
                    agent: id.into(),
                    host: "h".into(),
                    decide: None,
                    rule: None,
                    replace_lead: None,
                },
                "host:h".into(),
                "p".into(),
                now - chrono::Duration::minutes(5),
                None,
            );
            sp.since = now;
            match ok {
                Some(ok) => sp.result_mut_for_test().unwrap().ok = ok,
                None => sp.set_result_for_test(None),
            }
            s.spawns.insert("e2".into(), sp);
            s.retires.insert("r".into(), r);
            let actor = crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            };
            let answer = RetireResult::new(id.into(), RetireOutcome::Retired, String::new());
            let e = Envelope::new(actor, "p", crate::event::Known::RetireResult(answer)).re("r");
            s.apply(&e.into_event());
            assert_eq!(s.retires["r"].removed(), removed, "{ok:?}");
        }
    }

    #[test]
    fn a_re_up_in_the_same_pane_keeps_the_agents_life() {
        let mut s = crate::state::State::default();
        let up = || {
            let actor = crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            };
            let body = crate::event::Known::AgentUp(crate::event::AgentUp {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                kind: None,
                state: crate::event::AgentState::Idle,
                pane: Some("p1".into()),
            });
            Envelope::new(actor, "p", body).into_event()
        };
        let first = up();
        s.apply(&first);
        s.apply(&up());
        assert_eq!(s.agents["agent:h/s/a"].life, first.id);
    }

    #[tokio::test]
    async fn a_missing_tree_with_the_agent_up_closes_the_pane_before_saying_gone() {
        let f = fx();
        let id = "agent:h/s/t-1";
        let (s, sp) = spawned_in(&f, id);
        sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let d = run_here(&Here {
            state: &s,
            sp: &sp,
            host: "h",
            decide: None,
            replace_lead: None,
            machine: None,
            cwd_checkout: None,
            data_dir: f.co.parent().unwrap(),
            sock: Some(sock),
            recheck: None,
            names: None,
            rule: false,
        })
        .await;
        assert_eq!(d.outcome, RetireOutcome::Gone, "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
    }

    #[tokio::test]
    async fn work_that_arrives_during_the_lock_wait_stops_the_retire() {
        let f = fx();
        let id = "agent:h/s/t-1";
        // Proven by the marker, not a record: the path that needs no fleet.toml.
        f.mark(id);
        let (mut s, mut sp) = spawned_in(&f, id);
        sp.request.worktree = Some(f.wt().into());
        s.spawns.insert("e1".into(), sp.clone());
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let recheck = || Some("it has new work".to_string());
        let d = run_here(&Here {
            state: &s,
            sp: &sp,
            host: "h",
            decide: None,
            replace_lead: None,
            machine: None,
            cwd_checkout: Some(f.co.clone()),
            data_dir: f.co.parent().unwrap(),
            sock: Some(sock),
            recheck: Some(&recheck),
            names: None,
            rule: false,
        })
        .await;
        assert_eq!(d.text, "not retired: it has new work");
        assert!(f.wt.exists());
        assert!(calls.lock().unwrap().is_empty());
    }

    pub(super) fn here_with<'a>(
        f: &'a Fx,
        s: &'a crate::state::State,
        sp: &'a crate::state::Spawn,
        sock: Mux,
        recheck: Recheck<'a>,
    ) -> Here<'a> {
        Here {
            state: s,
            sp,
            host: "h",
            decide: None,
            replace_lead: None,
            machine: None,
            cwd_checkout: Some(f.co.clone()),
            data_dir: f.co.parent().unwrap(),
            sock: Some(sock),
            recheck: Some(recheck),
            names: None,
            rule: false,
        }
    }

    /// #2215: a commit that only a local branch holds is not finished work to a rule. The tree
    /// is on another branch than its spawn's, clean, as an agent leaves it for a second PR.
    #[tokio::test]
    async fn a_rules_retire_refuses_a_tree_with_commits_on_no_remote() {
        let retire = async |rule: bool, pushed: bool, gave: bool| {
            let f = fx();
            let (mut s, sp) = no_hook_spawn(&f);
            if gave {
                let back = crate::state::GivenBack {
                    by_lead: false,
                    at: chrono::Utc::now(),
                };
                let back = [("task:p/t".to_string(), back)].into();
                s.given_back.insert(sp.request.agent.clone(), back);
            }
            sh(&f.wt, &["checkout", "-qb", "late"]);
            std::fs::write(f.wt.join("new.txt"), "committed, pushed nowhere\n").unwrap();
            sh(&f.wt, &["add", "new.txt"]);
            sh(&f.wt, &["commit", "-qm", "work"]);
            if pushed {
                sh(&f.co, &["update-ref", "refs/remotes/origin/late", "late"]);
            }
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let nothing = || None;
            let mut here = here_with(&f, &s, &sp, sock, &nothing);
            here.rule = rule;
            let d = run_here(&here).await;
            let closed = calls.lock().unwrap().iter().any(|c| c == "pane.close");
            (d, closed, f.wt.exists())
        };
        // #3010: also of an agent that gave its task up, whose lead asks with no card.
        for gave in [false, true] {
            let (d, closed, there) = retire(true, false, gave).await;
            assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
            assert!(d.text.contains("on no remote"), "{}", d.text);
            assert!(d.blocked.is_some(), "the lead is told");
            assert!(!closed && there, "pane and tree stay: {}", d.text);
        }
        for (rule, pushed) in [(true, true), (false, false)] {
            let (d, closed, there) = retire(rule, pushed, false).await;
            assert_eq!(d.outcome, RetireOutcome::Retired, "{rule}: {}", d.text);
            assert!(closed && !there, "{rule}: {}", d.text);
        }
    }

    /// What still passes: a HEAD a merged PR holds (squashed, its branch deleted), and for a
    /// reviewer a fork's PR head, which the remote advertises under no branch. Git that cannot
    /// answer refuses.
    #[test]
    fn a_merged_head_or_a_reviewers_advertised_head_is_not_unpushed() {
        let f = fx();
        let bare = f.co.parent().unwrap().join("origin.git");
        sh(&f.co, &["init", "-q", "--bare", bare.to_str().unwrap()]);
        sh(&f.co, &["remote", "add", "origin", bare.to_str().unwrap()]);
        sh(&f.wt, &["checkout", "-q", "--detach"]);
        std::fs::write(f.wt.join("new.txt"), "a fork's work\n").unwrap();
        sh(&f.wt, &["add", "new.txt"]);
        sh(&f.wt, &["commit", "-qm", "work"]);
        let none: &MergedHead<'_> = &|_, _| false;
        assert!(unpushed(&f.wt, none, true).is_some(), "not on the remote");
        sh(&f.wt, &["push", "-q", "origin", "HEAD:refs/pull/1/head"]);
        assert_eq!(unpushed(&f.wt, none, true), None);
        assert!(
            unpushed(&f.wt, none, false).is_some(),
            "only for a reviewer"
        );
        assert_eq!(unpushed(&f.wt, &|_, _| true, false), None, "merged");
        let gone = f.co.parent().unwrap().join("nowhere");
        assert!(unpushed(&gone, &|_, _| true, true).is_some());
    }

    /// With no remote, the checkout's branch is the proof: by ancestry or by content.
    #[tokio::test]
    async fn a_rules_retire_with_no_remote_asks_the_checkouts_branch() {
        for (case, taken) in [
            ("no commit", true),
            ("merged", true),
            ("squashed", true),
            ("local", false),
            ("on the branch itself", false),
        ] {
            let f = fx();
            let (mut s, sp) = spawned_in(&f, "agent:h/s/t-1");
            unstoppable(&mut s, "agent:h/s/t-1");
            // Whatever its name is.
            sh(&f.co, &["branch", "-m", "trunk"]);
            // With no remote to name it, the repository is found as a connected one.
            let machine = tempfile::tempdir().unwrap();
            std::fs::write(
                machine.path().join("fleet.toml"),
                format!("{FLEET_TOML}[repos]\n\"o/r\" = \"{}\"\n", f.co.display()),
            )
            .unwrap();
            if case != "no commit" {
                std::fs::write(f.wt.join("new.txt"), "work\n").unwrap();
                sh(&f.wt, &["add", "new.txt"]);
                sh(&f.wt, &["commit", "-qm", "work"]);
            }
            if case == "merged" {
                sh(&f.co, &["merge", "-q", "--no-ff", "-m", "m", "feat"]);
            }
            if case == "squashed" {
                sh(&f.co, &["merge", "-q", "--squash", "feat"]);
                sh(&f.co, &["commit", "-qm", "squashed"]);
            }
            if case == "on the branch itself" {
                sh(
                    &f.wt,
                    &["checkout", "-q", "--ignore-other-worktrees", "trunk"],
                );
            }
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let nothing = || None;
            let mut here = here_with(&f, &s, &sp, sock, &nothing);
            here.rule = true;
            here.machine = Some(machine.path().to_path_buf());
            let d = run_here(&here).await;
            if taken {
                assert_eq!(d.outcome, RetireOutcome::Retired, "{case}: {}", d.text);
                continue;
            }
            assert_eq!(d.outcome, RetireOutcome::Refused, "{case}: {}", d.text);
            assert!(d.text.contains("`trunk`"), "{}", d.text);
            assert!(!calls.lock().unwrap().iter().any(|c| c == "pane.close"));
            assert!(f.wt.exists());
            assert!(git(&f.co, &["rev-parse", "--verify", "feat"]).is_some());
        }
    }

    /// The same for an agent with no spawn record, whose tree goes by its path.
    #[tokio::test]
    async fn a_rules_retire_by_path_refuses_a_tree_with_commits_on_no_remote() {
        let id = "agent:h/s/t-1";
        let f = fx();
        f.mark(id);
        // A remote, and no ref of it.
        sh(
            &f.co,
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
        let mut s = up_in(id, f.wt());
        unstoppable(&mut s, id);
        std::fs::write(f.wt.join("new.txt"), "committed, pushed nowhere\n").unwrap();
        sh(&f.wt, &["add", "new.txt"]);
        sh(&f.wt, &["commit", "-qm", "work"]);
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let u = unrecorded(&s, id, "h").unwrap().unwrap();
        let path = PathArgs {
            state: &s,
            wt: f.wt(),
            host: "h",
            decide: None,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: true,
            given_up: None,
            persons_yes: false,
            prs: &|_| vec![],
        };
        let d = run_unrecorded(&u, &path, Some(&sock)).await;
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        assert!(d.text.contains("on no remote"), "{}", d.text);
        assert!(calls.lock().unwrap().is_empty(), "the pane stayed up");
        assert!(f.wt.exists());
    }

    #[tokio::test]
    async fn a_tree_that_goes_during_the_lock_wait_still_closes_the_pane() {
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let (mut s, mut sp) = spawned_in(&f, id);
        sp.request.worktree = Some(f.wt().into());
        s.spawns.insert("e1".into(), sp.clone());
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let recheck = || {
            if f.wt.exists() {
                sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
            }
            None
        };
        let d = run_here(&here_with(&f, &s, &sp, sock, &recheck)).await;
        assert_eq!(d.outcome, RetireOutcome::Gone, "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
    }

    fn heads(
        branches: &'static [&'static str],
    ) -> impl Fn(&str) -> Result<Vec<crate::worktree::OpenHead>> {
        move |_| {
            Ok(branches
                .iter()
                .map(|b| crate::worktree::OpenHead {
                    number: 7,
                    branch: (*b).into(),
                    fork: false,
                    sha: None,
                    review: None,
                })
                .collect())
        }
    }

    /// The tree of `f` on `feat`, pushed whole to a remote of its own: the head, and the state in
    /// which its agent waits for a release alone.
    pub(super) fn released_later(f: &Fx) -> (String, crate::state::State, crate::state::Spawn) {
        let root = f.co.parent().unwrap();
        sh(root, &["init", "-q", "--bare", "remote.git"]);
        let url = root.join("remote.git");
        // `configure` may have named an origin already.
        for (key, value) in [
            ("url", url.to_str().unwrap()),
            ("fetch", "+refs/heads/*:refs/remotes/origin/*"),
        ] {
            sh(&f.co, &["config", &format!("remote.origin.{key}"), value]);
        }
        sh(&f.co, &["push", "-q", "origin", "main"]);
        sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "the work"]);
        sh(&f.wt, &["push", "-q", "origin", "feat"]);
        let head = git(&f.wt, &["rev-parse", "HEAD"]).unwrap();
        let head = head.trim().to_string();
        let (s, sp) = spawned_in(f, "agent:h/s/t-1");
        let log = crate::release_wait::tests::log(&head);
        (head, crate::release_wait::tests::fold(s, &log), sp)
    }

    fn open_at(sha: &str) -> crate::worktree::OpenHead {
        crate::worktree::OpenHead {
            number: 7,
            branch: "feat".into(),
            fork: false,
            sha: Some(sha.into()),
            review: Some(String::new()),
        }
    }

    /// #3185: one case for each thing the host must prove; GitHub's silence is no proof.
    #[test]
    fn a_pull_request_that_waits_alone_lets_its_agent_go_and_every_doubt_keeps_it() {
        use crate::worktree::OpenHead;
        let f = fx();
        let id = "agent:h/s/t-1";
        let (head, s, _) = released_later(&f);
        let ask = |prs: Vec<OpenHead>| open_pr_keeps(&s, id, &|_: &str| Ok(prs.clone()));
        let fine = || open_at(&head);
        assert_eq!(ask(vec![fine()]), None);
        let approved = OpenHead {
            review: Some("APPROVED".into()),
            ..fine()
        };
        assert_eq!(ask(vec![approved]), None);

        let base = git(&f.wt, &["rev-parse", "HEAD~1"]).unwrap();
        let other = OpenHead {
            number: 8,
            ..fine()
        };
        for (prs, says) in [
            (vec![open_at(base.trim())], "its READY was at"),
            (
                vec![OpenHead {
                    sha: None,
                    ..fine()
                }],
                "did not name the head",
            ),
            (
                vec![OpenHead {
                    review: None,
                    ..fine()
                }],
                "did not say what the reviews",
            ),
            (
                vec![OpenHead {
                    review: Some("CHANGES_REQUESTED".into()),
                    ..fine()
                }],
                "asks for changes",
            ),
            (
                vec![OpenHead {
                    fork: true,
                    ..fine()
                }],
                "not for this one",
            ),
            (vec![other.clone()], "not for this one"),
            (vec![fine(), other], "more than one"),
        ] {
            let why = ask(prs).expect("kept");
            assert!(why.contains(says), "{why}");
        }
        let silent = |_: &str| anyhow::bail!("gh is down");
        let why = open_pr_keeps(&s, id, &silent).expect("kept");
        assert!(why.contains("cannot be read"), "{why}");

        // Another branch of the remote has the commit, the pull request does not.
        sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "more"]);
        sh(&f.wt, &["push", "-q", "origin", "HEAD:refs/heads/aside"]);
        let why = ask(vec![fine()]).expect("kept");
        assert!(why.contains("its worktree is at"), "{why}");
        sh(&f.wt, &["reset", "-q", "--hard", &head]);
        assert_eq!(ask(vec![fine()]), None);

        std::fs::write(f.wt.join("new.txt"), "x").unwrap();
        let why = ask(vec![fine()]).expect("kept");
        assert!(why.contains("uncommitted"), "{why}");
        std::fs::remove_file(f.wt.join("new.txt")).unwrap();
        std::fs::write(f.wt.join("a.txt"), "changed").unwrap();
        sh(&f.wt, &["update-index", "--assume-unchanged", "a.txt"]);
        let why = ask(vec![fine()]).expect("kept");
        assert!(
            why.contains("uncommitted"),
            "git status shows nothing: {why}"
        );
        sh(&f.wt, &["update-index", "--no-assume-unchanged", "a.txt"]);
        sh(&f.wt, &["checkout", "-q", "a.txt"]);
        assert_eq!(ask(vec![fine()]), None);

        // The remote-tracking branch is gone, so git shows no remote that has the commit.
        sh(&f.wt, &["update-ref", "-d", "refs/remotes/origin/feat"]);
        sh(&f.wt, &["update-ref", "-d", "refs/remotes/origin/aside"]);
        let why = ask(vec![fine()]).expect("kept");
        assert!(why.contains("on no remote"), "{why}");
        // Git cannot answer at all.
        std::fs::write(f.wt.join(".git"), "gitdir: /nowhere\n").unwrap();
        assert!(ask(vec![fine()]).is_some());
    }

    /// #1444: every branch the tree's HEAD reflog names counts, not only the current one.
    #[test]
    fn an_open_pr_on_a_branch_the_tree_left_keeps_the_agent() {
        let f = fx();
        let id = "agent:h/s/t-1";
        let (s, _) = spawned_in(&f, id);
        sh(&f.wt, &["switch", "-qc", "side"]);
        sh(&f.wt, &["switch", "-q", "feat"]);
        for branch in [&["side"], &["feat"]] {
            let why = open_pr_keeps(&s, id, &heads(branch)).expect("kept");
            assert!(why.contains("o/r#7"), "{why}");
        }
        assert_eq!(open_pr_keeps(&s, id, &heads(&["elsewhere"])), None);
        sh(&f.wt, &["switch", "-q", "--detach"]);
        let why = open_pr_keeps(&s, id, &heads(&[])).expect("no branch to name");
        assert!(why.contains("cannot be named"), "{why}");
        // #2698: once replaced, its retire closes the pane alone, and no PR is its own.
        let mut s = s;
        for sp in s.spawns.values_mut() {
            sp.handoff = crate::handoff::Handoff::Replaced {
                by: "agent:h/s/t-2".into(),
                old_closed: false,
                name: Default::default(),
            };
        }
        assert_eq!(open_pr_keeps(&s, id, &heads(&["feat"])), None);
    }

    /// A host's reviewer of `o/r#7` whose tree stands detached on that PR's head, which the
    /// remote lists only as `refs/pull/7/head`. `of`: the repository the reviewed PR is in.
    fn reviewer_in(f: &Fx, of: &str) -> (crate::state::State, crate::state::Spawn, String) {
        let remote = f.co.parent().unwrap().join("remote.git");
        sh(
            f.co.parent().unwrap(),
            &["init", "-q", "--bare", "remote.git"],
        );
        let url = remote.to_str().unwrap();
        sh(&f.co, &["remote", "add", "origin", url]);
        sh(&f.co, &["push", "-q", "origin", "main"]);
        sh(&f.co, &["switch", "-qc", "pr"]);
        sh(&f.co, &["commit", "-q", "--allow-empty", "-m", "the PR"]);
        let head = git(&f.co, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        if of == "o/r" {
            sh(&f.co, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
        } else {
            let other = f.co.parent().unwrap().join("other.git");
            sh(
                f.co.parent().unwrap(),
                &["init", "-q", "--bare", "other.git"],
            );
            sh(
                &f.co,
                &[
                    "push",
                    "-q",
                    other.to_str().unwrap(),
                    "HEAD:refs/pull/7/head",
                ],
            );
            let key = format!("url.{}.insteadOf", other.display());
            let asked = format!("https://github.com/{of}.git");
            sh(&f.co, &["config", &key, &asked]);
        }
        sh(&f.co, &["switch", "-q", "main"]);
        sh(&f.co, &["branch", "-qD", "pr"]);
        sh(&f.wt, &["switch", "-q", "--detach", &head]);
        let (mut s, mut sp) = spawned_in(f, "agent:h/s/t-1");
        sp.by = "host:h".into();
        sp.request.why =
            format!("agent:h/s/w READY {of}#7 at {head}; profile x has review = \"y\"");
        s.spawns.insert("e1".into(), sp.clone());
        (s, sp, head)
    }

    /// #2830: a finished reviewer's detached tree with nothing of its own names no branch, and
    /// the PR it reviewed does not keep it; an agent that is no reviewer still stays.
    #[test]
    fn a_reviewers_clean_detached_tree_is_not_kept_by_the_pr_it_reviewed() {
        let id = "agent:h/s/t-1";
        for of in ["o/r", "other/lib"] {
            let f = fx();
            let (mut s, _, _) = reviewer_in(&f, of);
            let listed = open_pr_keeps(&s, id, &heads(&["feat"]));
            match of {
                "o/r" => assert_eq!(listed, None),
                // o/r#7 is another pull request than the reviewed other/lib#7: it keeps.
                _ => assert!(
                    listed.as_ref().is_some_and(|w| w.contains("o/r#7")),
                    "{listed:?}"
                ),
            }
            assert_eq!(open_pr_keeps(&s, id, &heads(&[])), None, "{of}");
            for sp in s.spawns.values_mut() {
                sp.by = "agent:h/s/me".into();
            }
            // #2838: an implementer's passes on its own remote's word; another repository's PR
            // head is a proof a reviewer alone has.
            let kept = open_pr_keeps(&s, id, &heads(&[]));
            match of {
                "o/r" => assert_eq!(kept, None),
                _ => assert!(
                    kept.as_ref()
                        .is_some_and(|w| w.contains("its own detached tree")),
                    "{kept:?}"
                ),
            }
        }
    }

    /// #2830: an open PR of the reviewer's own still keeps it.
    #[test]
    fn a_reviewers_own_open_pr_still_keeps_it() {
        let f = fx();
        let id = "agent:h/s/t-1";
        let (s, _, _) = reviewer_in(&f, "o/r");
        let eight = |_: &str| {
            Ok(vec![crate::worktree::OpenHead {
                number: 8,
                branch: "feat".into(),
                fork: false,
                sha: None,
                review: None,
            }])
        };
        let why = open_pr_keeps(&s, id, &eight).expect("kept");
        assert!(why.contains("o/r#8"), "{why}");
    }

    /// #2830: each missing part of the proof keeps the tree and is said.
    #[test]
    fn a_reviewers_detached_tree_with_something_of_its_own_stays_and_says_what() {
        type Spoil = fn(&Fx, &str);
        let cases: [(Spoil, &str); 5] = [
            (
                |f, _| sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "own"]),
                "on no remote",
            ),
            (
                |f, _| std::fs::write(f.wt.join("a.txt"), "changed\n").unwrap(),
                "uncommitted or untracked work: a.txt",
            ),
            (
                |f, _| std::fs::write(f.wt.join("new.txt"), "new\n").unwrap(),
                "uncommitted or untracked work: new.txt",
            ),
            (
                |f, head| {
                    sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "own"]);
                    sh(&f.wt, &["switch", "-q", "--detach", head]);
                },
                "holds commit",
            ),
            // The remote does not answer.
            (
                |f, _| sh(&f.co, &["remote", "set-url", "origin", "/nowhere/at/all"]),
                "did not answer",
            ),
        ];
        for (spoil, said) in cases {
            let f = fx();
            let (s, _, head) = reviewer_in(&f, "o/r");
            // Unanswering remote: nothing tracks the PR's head but the remote itself.
            spoil(&f, &head);
            let why = open_pr_keeps(&s, "agent:h/s/t-1", &heads(&[])).expect("kept");
            assert!(why.contains(said), "{said}: {why}");
        }
    }

    /// [`reviewer_in`]'s tree for an agent that is no reviewer: an implementer detached on a
    /// head the remote lists only under a pull request's ref, as after a squash merge.
    fn implementer_on(f: &Fx) -> (crate::state::State, crate::state::Spawn, String) {
        let (mut s, mut sp, head) = reviewer_in(f, "o/r");
        sp.by = "agent:h/s/me".into();
        sp.request.why = "t".into();
        s.spawns.insert("e1".into(), sp.clone());
        (s, sp, head)
    }

    /// A commit only the HEAD reflog of the tree holds, which stays detached on `head`.
    fn reflog_only(f: &Fx, head: &str) -> String {
        sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "wip"]);
        let sha = git(&f.wt, &["rev-parse", "HEAD"]).unwrap();
        sh(&f.wt, &["switch", "-q", "--detach", head]);
        sha.trim().to_string()
    }

    /// #2838: an implementer detached on a squash-merged head goes; an open PR on a branch its
    /// reflog names still keeps it.
    #[test]
    fn an_implementers_detached_tree_on_a_merged_head_is_judged_by_its_reflogs_branches() {
        let f = fx();
        let (s, _, _) = implementer_on(&f);
        let id = "agent:h/s/t-1";
        assert_eq!(open_pr_keeps(&s, id, &heads(&[])), None);
        assert_eq!(open_pr_keeps(&s, id, &heads(&["elsewhere"])), None);
        let why = open_pr_keeps(&s, id, &heads(&["feat"])).expect("open");
        assert!(why.contains("o/r#7 is open on its branch feat"), "{why}");
    }

    #[test]
    fn an_implementers_detached_tree_with_something_of_its_own_stays_and_says_what() {
        type Spoil = fn(&Fx, &str) -> String;
        let cases: [Spoil; 4] = [
            |f, _| {
                sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "own"]);
                "on no remote".into()
            },
            |f, _| {
                std::fs::write(f.wt.join("a.txt"), "changed\n").unwrap();
                "uncommitted or untracked work: a.txt".into()
            },
            // In no bundle: named, with its subject.
            |f, head| {
                let sha = reflog_only(f, head);
                format!("holds commit {} wip", &sha[..7])
            },
            // The remote does not answer.
            |f, _| {
                sh(&f.co, &["remote", "set-url", "origin", "/nowhere/at/all"]);
                "did not answer".into()
            },
        ];
        for spoil in cases {
            let f = fx();
            let (s, _, head) = implementer_on(&f);
            let said = spoil(&f, &head);
            let why = open_pr_keeps(&s, "agent:h/s/t-1", &heads(&[])).expect("kept");
            assert!(why.contains("its own detached tree"), "{why}");
            assert!(why.contains(&said), "{said}: {why}");
        }
    }

    /// With no branch in its reflog there is none to judge, so no open PR can be ruled out.
    #[test]
    fn an_implementers_proved_tree_with_no_branch_in_its_reflog_stays() {
        let f = fx();
        let (s, _, head) = implementer_on(&f);
        sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
        sh(&f.co, &["worktree", "add", "-q", "--detach", f.wt(), &head]);
        let why = open_pr_keeps(&s, "agent:h/s/t-1", &heads(&[])).expect("kept");
        assert_eq!(why, "the branch of its worktree cannot be named");
    }

    /// A commit in a noted, whole bundle is held (#1891); a bundle that is gone or of another
    /// size holds nothing.
    #[test]
    fn a_bundled_commit_is_held_only_while_its_bundle_is_whole() {
        let id = "agent:h/s/t-1";
        for spoil in ["none", "cut", "gone"] {
            let f = fx();
            let (s, _, head) = implementer_on(&f);
            reflog_only(&f, &head);
            let data = f.co.parent().unwrap().join("data");
            let bundle = kept::keep(&f.wt, &data, "t-1").unwrap().expect("bundled");
            match spoil {
                "cut" => std::fs::write(&bundle, "cut").unwrap(),
                "gone" => std::fs::remove_file(&bundle).unwrap(),
                _ => {}
            }
            let why = open_pr_keeps(&s, id, &heads(&[]));
            assert_eq!(why.is_none(), spoil == "none", "{spoil}: {why:?}");
        }
    }

    /// The reflog of an implementer is read with the merged PRs' heads: a branch squash-merged
    /// and deleted since holds nothing. GitHub silent, it does.
    #[test]
    fn an_implementers_reflog_counts_merged_heads_and_no_answer_keeps() {
        let f = fx();
        let (_, _, head) = implementer_on(&f);
        let merged_one = reflog_only(&f, &head);
        let prove = |heads: MergedHeads<'_>| {
            let merged = |_: &Path, _: &str| false;
            let holder = Holder::Implementer(heads);
            detached_tree(&f.wt, &|_| Some(false), &merged, holder)
        };
        assert_eq!(prove(&|_| Ok(vec![merged_one.clone()])), Ok(()));
        let why = prove(&|_| Err("gh is silent".into())).unwrap_err();
        assert!(why.contains("GitHub did not say"), "{why}");
        assert!(why.contains("gh is silent"), "{why}");
    }

    /// #2838: the retire by name too, also with the early commit only its reflog holds, which
    /// is in a bundle before the tree goes.
    #[tokio::test]
    async fn an_implementers_detached_tree_is_retired_by_name() {
        for early_commit in [false, true] {
            let f = fx();
            let (mut s, sp, head) = implementer_on(&f);
            if early_commit {
                reflog_only(&f, &head);
            }
            unstoppable(&mut s, "agent:h/s/t-1");
            crate::spawn::tests::fleet_toml(&f.co);
            let (sock, _) = herdr(f.co.parent().unwrap());
            let machine = f.co.parent().unwrap().join("machine");
            std::fs::create_dir(&machine).unwrap();
            let repos = format!("[repos]\n\"o/r\" = \"{}\"\n", f.co.display());
            std::fs::write(machine.join("fleet.toml"), repos).unwrap();
            let recheck = || None;
            let mut here = here_with(&f, &s, &sp, sock, &recheck);
            here.machine = Some(machine);
            let d = run_here(&here).await;
            assert_eq!(
                d.outcome,
                RetireOutcome::Retired,
                "{early_commit}: {}",
                d.text
            );
            assert!(!f.wt.exists(), "{early_commit}: {}", d.text);
            assert_eq!(bundles(&f).len(), usize::from(early_commit), "{}", d.text);
        }
    }

    /// #2830: another repository's PR head is proved by that repository alone, as the record
    /// names it, and it is not asked while the tree's own remote lists the commit.
    #[test]
    fn a_reviewers_head_of_another_repository_is_proved_by_the_recorded_pr_alone() {
        assert_eq!(
            crate::forge::pr_remote("git@github.com:o/r.git", "o/r", "O/R"),
            "origin"
        );
        assert_eq!(
            crate::forge::pr_remote("git@github.com:o/r.git\n", "o/r", "other/lib"),
            "git@github.com:other/lib.git"
        );
        let f = fx();
        let (s, _, head) = reviewer_in(&f, "other/lib");
        let me = Some("agent:h/s/t-1");
        let saved = |s: &crate::state::State| reviewed::saved(s, me, "o/r", &f.wt, &head);
        assert_eq!(saved(&s), Some(true));
        let recorded = |pr: &str| {
            let mut s = s.clone();
            for sp in s.spawns.values_mut() {
                sp.request.why = sp.request.why.replace("other/lib#7", pr);
            }
            s
        };
        for pr in ["other/lib#8", "third/lib#7"] {
            let answer = saved(&recorded(pr));
            assert_ne!(answer, Some(true), "{pr}");
        }
        // The tree's own remote lists it: the other repository is not the one to ask.
        sh(
            &f.co,
            &["push", "-q", "origin", &format!("{head}:refs/pull/1/head")],
        );
        let asked = |_: &str| panic!("the other repository was asked");
        assert_eq!(
            detached_tree(&f.wt, &asked, &none_merged, Holder::Reviewer),
            Ok(())
        );
        let id = "agent:h/s/t-1";
        let gone = |f: &Fx| {
            let other = f.co.parent().unwrap().join("other.git");
            std::fs::remove_dir_all(other).unwrap();
        };
        let f = fx();
        let (s, _, _) = reviewer_in(&f, "other/lib");
        gone(&f);
        let why = open_pr_keeps(&s, id, &heads(&[])).expect("no answer");
        assert!(why.contains("did not answer"), "{why}");
    }

    /// #2830: a reviewer's clean detached tree goes the whole way, by a host's spawn and by a
    /// `--reviews` one.
    #[tokio::test]
    async fn a_reviewers_detached_tree_is_retired() {
        let cases = [
            (false, "o/r"),
            (true, "o/r"),
            (false, "other/lib"),
            (true, "other/lib"),
        ];
        for ((by_hand, of), rule) in cases.into_iter().flat_map(|c| [(c, false), (c, true)]) {
            let f = fx();
            let (mut s, mut sp, head) = reviewer_in(&f, of);
            if by_hand {
                // #2882: its spawn names no pull request; the review it posted does.
                posted(&mut s, of, &head);
                sp.by = "agent:h/s/lead".into();
                sp.request.profile = "reviewer".into();
                sp.request.why = "asked".into();
                s.spawns.insert("e1".into(), sp.clone());
                s.roles.insert(
                    "agent:h/s/lead".into(),
                    crate::state::Role {
                        level: crate::event::Level::DomainLead,
                        lead: None,
                        domain: None,
                        by: "agent:h/s/root".into(),
                        since: chrono::Utc::now(),
                    },
                );
            }
            unstoppable(&mut s, "agent:h/s/t-1");
            crate::spawn::tests::fleet_toml(&f.co);
            let (sock, _) = herdr(f.co.parent().unwrap());
            // The remote is a folder, so the checkout is named as the connected one.
            let machine = f.co.parent().unwrap().join("machine");
            std::fs::create_dir(&machine).unwrap();
            let repos = format!("[repos]\n\"o/r\" = \"{}\"\n", f.co.display());
            std::fs::write(machine.join("fleet.toml"), repos).unwrap();
            let recheck = || None;
            let mut here = here_with(&f, &s, &sp, sock, &recheck);
            here.machine = Some(machine);
            here.rule = rule;
            let d = run_here(&here).await;
            assert_eq!(
                d.outcome,
                RetireOutcome::Retired,
                "{by_hand} {of} {rule}: {}",
                d.text
            );
            assert!(!f.wt.exists(), "{by_hand} {of} {rule}: {}", d.text);
        }
    }

    /// The merged `of`#7, with the review `agent:h/s/t-1` posted at `sha`.
    fn posted(s: &mut crate::state::State, of: &str, sha: &str) {
        use crate::pr_lifecycle::{PrEnded, PrLifecycle, ReviewPost};
        let at = chrono::Utc::now();
        let post = ReviewPost {
            sha: sha.into(),
            findings: 0,
            by: "agent:h/s/t-1".into(),
            at,
        };
        let ended = PrEnded {
            sha: sha.into(),
            commit: Some("m".into()),
            skip_review: None,
            recorded_reviews: vec![post],
            closed: false,
            at,
            ready_by: None,
            lead: None,
            merged_by: None,
            late: Vec::new(),
        };
        s.prs.insert(format!("{of}#7"), PrLifecycle::Ended(ended));
    }

    /// The retire a rule asks of `reviewer_in`'s agent, as its host serves it.
    async fn retired_by_rule(
        f: &Fx,
        s: &mut crate::state::State,
        sp: &crate::state::Spawn,
    ) -> Done {
        unstoppable(s, "agent:h/s/t-1");
        crate::spawn::tests::fleet_toml(&f.co);
        // One socket for each retire.
        let at = tempfile::tempdir_in(f.co.parent().unwrap()).unwrap();
        let (sock, _) = herdr(at.path());
        let machine = f.co.parent().unwrap().join("machine");
        std::fs::create_dir_all(&machine).unwrap();
        let repos = format!("[repos]\n\"o/r\" = \"{}\"\n", f.co.display());
        std::fs::write(machine.join("fleet.toml"), repos).unwrap();
        let recheck = || None;
        let mut here = here_with(f, s, sp, sock, &recheck);
        here.machine = Some(machine);
        here.rule = true;
        run_here(&here).await
    }

    /// #2882: what the reviewed repository holds is saved, and only that: each thing beside it
    /// keeps the tree, and so does a repository that has the commit no more or does not answer.
    #[tokio::test]
    async fn beside_a_reviewed_head_everything_else_still_keeps_the_tree() {
        type Spoil = fn(&Fx);
        let cases: [(&str, Spoil, &str); 9] = [
            ("nothing", |_| {}, ""),
            // #2882: the first refusal's own advice, followed.
            (
                "a local branch on it",
                |f| sh(&f.wt, &["switch", "-qc", "mine"]),
                "",
            ),
            (
                "a new file",
                |f| f.dirty(),
                "2 uncommitted changes: a.txt, new.txt",
            ),
            (
                "a changed file",
                |f| std::fs::write(f.wt.join("a.txt"), "mine").unwrap(),
                "a.txt",
            ),
            (
                "a hidden change",
                |f| {
                    sh(&f.wt, &["update-index", "--assume-unchanged", "a.txt"]);
                    std::fs::write(f.wt.join("a.txt"), "mine").unwrap();
                },
                "a.txt",
            ),
            (
                "a commit on top",
                |f| sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "mine"]),
                "put them on a branch and push it",
            ),
            (
                "the head rewritten since",
                |f| {
                    let other = f.co.parent().unwrap().join("other.git");
                    let to = other.to_str().unwrap();
                    sh(&f.co, &["push", "-qf", to, "main:refs/pull/7/head"]);
                    // A ref here of the same name proves nothing.
                    sh(&f.wt, &["update-ref", "refs/pull/7/head", "HEAD"]);
                },
                "put them on a branch and push it",
            ),
            (
                "no answer",
                |f| std::fs::remove_dir_all(f.co.parent().unwrap().join("other.git")).unwrap(),
                "did not answer",
            ),
            (
                "a person's lock",
                |f| sh(&f.co, &["worktree", "lock", "--reason", "mine", f.wt()]),
                "locked",
            ),
        ];
        for (what, spoil, says) in cases {
            let f = fx();
            std::fs::write(f.co.join("a.txt"), "a").unwrap();
            sh(&f.co, &["add", "a.txt"]);
            sh(&f.co, &["commit", "-qm", "a"]);
            let (mut s, sp, _) = reviewer_in(&f, "other/lib");
            spoil(&f);
            let d = retired_by_rule(&f, &mut s, &sp).await;
            let text = &d.text;
            assert_eq!(f.wt.exists(), !says.is_empty(), "{what}: {text}");
            assert!(text.contains(says), "{what}: {text}");
        }
    }

    #[tokio::test]
    async fn a_foreign_tree_is_retired_by_name_past_the_hook_of_its_clone() {
        past_the_hook(true).await;
    }

    #[tokio::test]
    async fn a_foreign_tree_is_retired_by_path_past_the_hook_of_its_clone() {
        past_the_hook(false).await;
    }

    /// #2882: a tree another repository holds goes past the hook of the clone it stands in. That
    /// hook judges every other tree, and what the fleet checks itself still keeps this one, with
    /// the agent's pane up.
    async fn past_the_hook(by_name: bool) {
        use containers::tests as docker;
        const OTHER: &str = "other/lib";
        // What is there, whose pull request it is, whether the hook is asked, what the answer says.
        let cases = [
            ("nothing else", OTHER, false, "may remain"),
            ("a compose label", OTHER, false, "container web of compose"),
            ("a stopped mount", OTHER, false, "container web (exited)"),
            ("the clone's own", "o/r", true, "no merged PR names"),
            ("no answer", OTHER, true, "no merged PR names"),
            ("not held there", OTHER, true, "no merged PR names"),
            ("a new file", OTHER, false, "uncommitted"),
            ("a process", OTHER, false, "has processes in it"),
            ("a running mount", OTHER, false, "docker stop web"),
            ("docker silent", OTHER, false, "docker did not answer"),
        ];
        for (case, of, asked, says) in cases {
            let f = fx();
            let (mut s, sp, _) = reviewer_in(&f, of);
            let root = f.co.parent().unwrap().to_path_buf();
            crate::spawn::tests::refusing_hook(&f.co, &root);
            docker::DOCKER.set(None);
            let mut process = None;
            match case {
                "a compose label" => {
                    docker::fake(&root, &[docker::container("web", "running", "", f.wt())])
                }
                "a stopped mount" => {
                    docker::fake(&root, &[docker::container("web", "exited", f.wt(), "")])
                }
                "a running mount" => {
                    docker::fake(&root, &[docker::container("web", "running", f.wt(), "")])
                }
                "docker silent" => docker::install(&root, "echo no daemon >&2; exit 1"),
                "no answer" => std::fs::remove_dir_all(root.join("other.git")).unwrap(),
                "not held there" => {
                    let to = root.join("other.git");
                    let to = to.to_str().unwrap();
                    sh(&f.co, &["push", "-qf", to, "main:refs/pull/7/head"]);
                }
                "a new file" => std::fs::write(f.wt.join("new.txt"), "mine").unwrap(),
                "a process" => {
                    // It never leaves, and the whole wait for it is not this test's.
                    SHORT_LINGER.set(Some(Duration::from_millis(200)));
                    process = Some(dev_service_tests::Service::start(&f.wt));
                }
                _ => {}
            }
            unstoppable(&mut s, "agent:h/s/t-1");
            let (sock, calls) = herdr(&root);
            let recheck = || None;
            let d = if by_name {
                let machine = root.join("machine");
                std::fs::create_dir(&machine).unwrap();
                let repos = format!("[repos]\n\"o/r\" = \"{}\"\n", f.co.display());
                std::fs::write(machine.join("fleet.toml"), repos).unwrap();
                let mut here = here_with(&f, &s, &sp, sock, &recheck);
                here.machine = Some(machine);
                run_here(&here).await
            } else {
                // By path the clone is named by its `origin`, and nobody may be up in the tree.
                reviewed::tests::named_o_r(&f.co);
                s.agents.clear();
                s.agents
                    .insert_away("agent:h/s/t-1".into(), chrono::Utc::now());
                run_path(&PathArgs {
                    state: &s,
                    wt: f.wt(),
                    host: "h",
                    decide: None,
                    machine: None,
                    data_dir: &root,
                    rule: false,
                    given_up: None,
                    persons_yes: false,
                    prs: &|_| vec![],
                })
                .await
            };
            let at = format!("{case}, by name {by_name}: {}", d.text);
            assert!(d.text.contains(says), "{at}");
            assert_eq!(root.join("hook-ran").exists(), asked, "{at}");
            let goes = ["nothing else", "a compose label", "a stopped mount"].contains(&case);
            assert_eq!(f.wt.exists(), !goes, "{at}");
            if !goes && !asked {
                let closed = calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|c| format!("{c:?}").contains("close"));
                assert!(!closed, "the pane stays up: {at}");
            }
            drop(process);
            SHORT_LINGER.set(None);
        }
    }

    /// #2882: an older head of the pull request is under the one it has now, which is fetched
    /// from there; a branch the repository lists proves as well.
    #[test]
    fn an_older_reviewed_head_is_saved_under_what_its_repository_lists_now() {
        let f = fx();
        let (_, _, head) = reviewer_in(&f, "other/lib");
        let dir = f.co.parent().unwrap();
        let (other, clone) = (dir.join("other.git"), dir.join("theirs"));
        let to = other.to_str().unwrap();
        sh(dir, &["clone", "-q", to, "theirs"]);
        sh(&clone, &["fetch", "-q", "origin", "refs/pull/7/head"]);
        sh(&clone, &["switch", "-q", "--detach", "FETCH_HEAD"]);
        sh(&clone, &["commit", "-q", "--allow-empty", "-m", "later"]);
        sh(&clone, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
        let refs = || git(&f.co, &["for-each-ref"]).unwrap();
        let before = refs();
        let saved =
            |pr: u64| reviewed::on_forge(&f.wt, "o/r", &vec![("other/lib".into(), pr)], &head);
        assert_eq!(saved(7), Some(true));
        assert_eq!(refs(), before, "no ref is written");
        assert!(git(&f.co, &["rev-parse", "-q", "--verify", "FETCH_HEAD"]).is_none());
        assert_eq!(saved(8), Some(false), "no such pull request");
        sh(
            &f.co,
            &["push", "-q", to, &format!("{head}:refs/heads/kept")],
        );
        assert_eq!(saved(8), Some(true), "a branch there");
    }

    /// #2882: a folder of this machine is no forge, whatever branch it has.
    #[test]
    fn an_origin_that_is_a_folder_proves_no_reviewed_head() {
        let f = fx();
        let (_, _, head) = reviewer_in(&f, "o/r");
        sh(
            &f.co,
            &["push", "-q", "origin", &format!("{head}:refs/heads/x")],
        );
        let own = vec![("o/r".to_string(), 7)];
        assert_eq!(reviewed::on_forge(&f.wt, "o/r", &own, &head), Some(false));
    }

    /// #2882: each way out a refusal names is taken as written, and the next retire, asked the
    /// same way, takes the tree.
    #[tokio::test]
    async fn what_a_refusal_tells_to_do_ends_it() {
        let me = "agent:h/s/t-1";
        for detached in [true, false] {
            let f = fx();
            let (s, sp, _) = implementer_on(&f);
            let mut s = s;
            if !detached {
                sh(&f.wt, &["switch", "-qc", "work"]);
            }
            sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "mine"]);
            let d = retired_by_rule(&f, &mut s, &sp).await;
            assert!(f.wt.exists(), "{}", d.text);
            let way = if detached {
                "on a branch and push it"
            } else {
                "push them, or merge"
            };
            assert!(d.text.contains(way), "{}", d.text);
            assert!(!d.text.contains("by name"), "{}", d.text);
            sh(&f.wt, &["push", "-q", "origin", "HEAD:refs/heads/saved"]);
            sh(&f.wt, &["fetch", "-q", "origin"]);
            let d = retired_by_rule(&f, &mut s, &sp).await;
            assert!(!f.wt.exists(), "{detached} {me}: {}", d.text);
        }
        // Commits on no branch, with no rule: a branch that is pushed ends it, and with no
        // remote the branch of the main checkout does.
        for remote in [true, false] {
            let f = fx();
            if remote {
                let dir = f.co.parent().unwrap();
                sh(dir, &["init", "-q", "--bare", "remote.git"]);
                let url = dir.join("remote.git");
                sh(&f.co, &["remote", "add", "origin", url.to_str().unwrap()]);
            }
            sh(&f.wt, &["switch", "-q", "--detach"]);
            sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "mine"]);
            let asked = async || guarded(&no_hook(&f), f.wt(), None, WAIT).await.unwrap().0;
            let Outcome::Refused(why) = asked().await else {
                panic!("not refused")
            };
            let head = git(&f.wt, &["rev-parse", "HEAD"]).unwrap();
            if remote {
                assert!(why.contains("put them on a branch and push it"), "{why}");
                sh(&f.wt, &["branch", "saved"]);
                sh(&f.wt, &["push", "-q", "origin", "saved"]);
            } else {
                assert!(why.contains("the branch of the main checkout"), "{why}");
                sh(&f.co, &["merge", "-q", "--ff-only", head.trim()]);
                assert_eq!(not_in_checkout(&f.wt), None, "nor does a rule refuse it");
            }
            assert_eq!(asked().await, Outcome::Retired, "{remote}");
        }
    }

    /// #2882: commits a remote had before its branch was rewritten are kept, and are not called
    /// work of this machine; with some of its own, those are said. The way out ends it.
    #[test]
    fn what_a_rewritten_remote_branch_had_is_said_as_that() {
        for push in [true, false] {
            let f = fx();
            let dir = f.co.parent().unwrap();
            sh(dir, &["init", "-q", "--bare", "up.git"]);
            let up = dir.join("up.git");
            sh(&f.co, &["push", "-q", up.to_str().unwrap(), "main"]);
            let old = ["commit", "-q", "--allow-empty", "-m", "old"];
            sh(&f.co, &["switch", "-qc", "f"]);
            sh(&f.co, &old);
            sh(&f.co, &["push", "-q", up.to_str().unwrap(), "f"]);
            let inner = f.wt.join("inner");
            sh(
                &f.wt,
                &["clone", "-q", "-b", "main", up.to_str().unwrap(), "inner"],
            );
            assert_eq!(rewritten_on_remote(&inner), None);
            sh(
                &f.co,
                &["commit", "-q", "--amend", "--allow-empty", "-m", "new"],
            );
            sh(&f.co, &["push", "-qf", up.to_str().unwrap(), "f"]);
            sh(&inner, &["fetch", "-q"]);
            let why = rewritten_on_remote(&inner).expect("said").to_string();
            assert!(why.starts_with("1 commit only the log of "), "{why}");
            assert!(why.contains("origin/f holds: the remote had them"), "{why}");
            let kept = repos_pushed(&f.wt, false).unwrap_err().to_string();
            assert!(
                kept.contains(&why) && !kept.contains("only a reflog"),
                "{kept}"
            );
            // Whether the rest may be lost is not the reader's to decide.
            assert!(!kept.contains("expire"), "{kept}");
            assert!(kept.contains("the lead's question"), "{kept}");
            if push {
                let old = git(&inner, &["rev-parse", "origin/f@{1}"]);
                let old = old.or_else(|| {
                    let log =
                        std::fs::read_to_string(inner.join(".git/logs/refs/remotes/origin/f"));
                    log.ok()?.split(' ').next().map(String::from)
                });
                sh(&inner, &["branch", "kept", old.unwrap().trim()]);
                sh(&inner, &["push", "-q", "origin", "kept"]);
                assert_eq!(repos_pushed(&f.wt, false), Ok(()));
                continue;
            }
            sh(&inner, &["switch", "-q", "--detach"]);
            sh(&inner, &["commit", "-q", "--allow-empty", "-m", "mine"]);
            sh(&inner, &["switch", "-q", "main"]);
            let kept = repos_pushed(&f.wt, false).unwrap_err().to_string();
            assert!(kept.contains("only a reflog holds"), "{kept}");
            let drop = ["reflog", "expire", "--expire-unreachable=now", "--all"];
            sh(&inner, &drop);
            assert_eq!(repos_pushed(&f.wt, false), Ok(()));
        }
    }

    /// #2830: a remote that never answers ends at the limit, and the tree stays.
    #[test]
    fn a_remote_that_never_answers_ends_at_the_limit_and_the_tree_stays() {
        let f = fx();
        let (s, _, _) = reviewer_in(&f, "o/r");
        sh(&f.co, &["config", "core.sshCommand", "sleep 60;:"]);
        sh(
            &f.co,
            &["remote", "set-url", "origin", "ssh://nowhere.invalid/o/r"],
        );
        let start = std::time::Instant::now();
        let why = open_pr_keeps(&s, "agent:h/s/t-1", &heads(&[])).expect("kept");
        assert!(why.contains("did not answer"), "{why}");
        assert!(
            start.elapsed() < LS_REMOTE_LIMIT * 3,
            "{:?}",
            start.elapsed()
        );
    }

    /// Makes `f`'s checkout's `main` the default branch of its remote.
    fn with_remote_main(f: &Fx) {
        sh(&f.co, &["update-ref", "refs/remotes/origin/main", "main"]);
        let head = [
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ];
        sh(&f.co, &head);
    }

    /// #2768: left detached on merged work, the reflog says which branches it worked on.
    #[test]
    fn a_tree_detached_on_merged_work_is_judged_by_the_branches_its_reflog_names() {
        let f = fx();
        let id = "agent:h/s/t-1";
        let (s, _) = spawned_in(&f, id);
        with_remote_main(&f);
        sh(&f.wt, &["switch", "-qc", "side"]);
        sh(&f.wt, &["switch", "-q", "--detach", "origin/main"]);
        assert_eq!(open_pr_keeps(&s, id, &heads(&["elsewhere"])), None);
        let why = open_pr_keeps(&s, id, &heads(&["side"])).expect("kept");
        assert!(why.contains("o/r#7"), "{why}");
        // On a commit of its own.
        sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "own"]);
        let why = open_pr_keeps(&s, id, &heads(&[])).expect("kept");
        assert!(why.contains("cannot be named"), "{why}");
    }

    /// #2768: a branch that cannot be read, and a reflog that names none, keep it as before.
    #[test]
    fn a_tree_whose_branch_cannot_be_read_or_named_keeps_the_agent() {
        let f = fx();
        let id = "agent:h/s/t-1";
        let (s, _) = spawned_in(&f, id);
        with_remote_main(&f);
        sh(&f.wt, &["switch", "-q", "--detach", "origin/main"]);
        let (log, _) = head_log(&f.wt).unwrap();
        // A reflog of commit ids and the remote's refs alone says nothing of its branches.
        let id_only = "0 1 t <t@t> 0 +0000\tcheckout: moving from 0123abc0123 to origin/main\n";
        std::fs::write(&log, id_only).unwrap();
        let why = open_pr_keeps(&s, id, &heads(&[])).expect("kept");
        assert!(why.contains("cannot be named"), "{why}");
        // git can no longer read the tree: no proof that it is detached.
        std::fs::write(f.wt.join(".git"), "gitdir: /nowhere\n").unwrap();
        let why = open_pr_keeps(&s, id, &heads(&[])).expect("kept");
        assert!(why.contains("cannot be named"), "{why}");
    }

    #[cfg(unix)]
    #[test]
    fn a_head_reflog_that_cannot_be_read_keeps_the_agent() {
        use std::os::unix::fs::PermissionsExt;
        let f = fx();
        let id = "agent:h/s/t-1";
        let (s, _) = spawned_in(&f, id);
        let (log, _) = head_log(&f.wt).unwrap();
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads it all the same: nothing to prove there.
        if std::fs::read(&log).is_ok() {
            return;
        }
        let why = open_pr_keeps(&s, id, &heads(&[])).expect("kept");
        assert!(why.contains("reflog"), "{why}");
    }

    /// A process with its cwd in `dir` that waits on its stdin: a child of this test, so
    /// nobody's leftover. `sh` with no argument is what a pane's shell looks like.
    fn standing_in(dir: &Path) -> std::process::Child {
        std::process::Command::new("sh")
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn end(mut c: std::process::Child) {
        drop(c.stdin.take());
        let _ = c.kill();
        let _ = c.wait();
    }

    type Shell = std::sync::Arc<std::sync::Mutex<Option<std::process::Child>>>;

    /// A herdr with the agent's pane `p1` (shell `agent`) and a bare pane `p2` in the same
    /// workspace (shell `bare`, showing `screen`). Closing `p2` ends its shell.
    fn herdr_two_panes(dir: &Path, agent: u32, bare: Shell, screen: &'static str) -> (Mux, Calls) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let sock = dir.join("herdr.sock");
        let l = tokio::net::UnixListener::bind(&sock).unwrap();
        let calls = Calls::default();
        let log = calls.clone();
        let second = bare.lock().unwrap().as_ref().map(std::process::Child::id);
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                let (rd, mut wr) = c.into_split();
                let mut lines = BufReader::new(rd).lines();
                let Ok(Some(line)) = lines.next_line().await else {
                    continue;
                };
                let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                let m = v["method"].as_str().unwrap().to_string();
                let pane = v["params"]["pane_id"].as_str().unwrap_or_default();
                log.lock()
                    .unwrap()
                    .push(format!("{m} {pane}").trim().to_string());
                let result = match m.as_str() {
                    "pane.list" => serde_json::json!({ "panes": [
                        { "pane_id": "p1", "workspace_id": "w1", "agent": "claude" },
                        { "pane_id": "p2", "workspace_id": "w1", "agent": null },
                    ]}),
                    "pane.process_info" => serde_json::json!({ "process_info": {
                        "shell_pid": if pane == "p1" { Some(agent) } else { second },
                    }}),
                    "pane.read" => serde_json::json!({ "read": { "text": screen } }),
                    "agent.get" => serde_json::json!({ "agent": { "name": "t-1" } }),
                    "pane.close" => {
                        if pane == "p2"
                            && let Some(c) = bare.lock().unwrap().take()
                        {
                            end(c);
                        }
                        serde_json::json!({})
                    }
                    _ => serde_json::json!({}),
                };
                let reply = serde_json::json!({ "id": "fleet", "result": result });
                let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
            }
        });
        (Mux::herdr(sock), calls)
    }

    /// A herdr after a restart: the down agent's tree open in window `w1`, labelled `label`,
    /// with a bare pane `p2` whose shell is `bare`'s and a bare pane `p3` whose shell is `aside`.
    fn herdr_restored(
        dir: &Path,
        wt: &Path,
        label: &'static str,
        bare: Shell,
        aside: u32,
    ) -> (Mux, Calls) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let sock = dir.join("restored.sock");
        let l = tokio::net::UnixListener::bind(&sock).unwrap();
        let calls = Calls::default();
        let log = calls.clone();
        let shell = bare.lock().unwrap().as_ref().map(std::process::Child::id);
        let wt = wt.to_path_buf();
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                let (rd, mut wr) = c.into_split();
                let mut lines = BufReader::new(rd).lines();
                let Ok(Some(line)) = lines.next_line().await else {
                    continue;
                };
                let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                let m = v["method"].as_str().unwrap().to_string();
                let pane = v["params"]["pane_id"].as_str().unwrap_or_default();
                log.lock()
                    .unwrap()
                    .push(format!("{m} {pane}").trim().to_string());
                let result = match m.as_str() {
                    "worktree.list" => serde_json::json!({ "worktrees": [
                        { "path": wt, "label": "repo", "open_workspace_id": "w1" },
                    ]}),
                    "workspace.list" => serde_json::json!({ "workspaces": [
                        { "workspace_id": "w1", "label": label },
                    ]}),
                    "pane.list" => serde_json::json!({ "panes": [
                        { "pane_id": "p2", "workspace_id": "w1", "agent": null },
                        { "pane_id": "p3", "workspace_id": "w1", "agent": null },
                    ]}),
                    "pane.process_info" if pane == "p2" || pane == "p3" => {
                        let pid = if pane == "p2" { shell } else { Some(aside) };
                        serde_json::json!({ "process_info": { "shell_pid": pid } })
                    }
                    "pane.close" => {
                        if pane == "p2"
                            && let Some(c) = bare.lock().unwrap().take()
                        {
                            end(c);
                        }
                        serde_json::json!({})
                    }
                    _ => serde_json::json!({}),
                };
                let reply = serde_json::json!({ "id": "fleet", "result": result });
                let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
            }
        });
        (Mux::herdr(sock), calls)
    }

    /// #1955: after a restart the down agent's pane is a bare shell in its tree. It goes on the
    /// sweep's proof alone: the agent's window, and nothing typed since the agent ended, which
    /// a shell with no terminal to ask cannot show.
    #[tokio::test]
    async fn a_down_agents_restored_shell_goes_only_on_the_sweeps_proof() {
        let hour = Duration::from_secs(3600);
        SHORT_LINGER.set(Some(Duration::from_millis(200)));
        for (label, read_at, goes) in [
            ("t-1", Some(std::time::SystemTime::UNIX_EPOCH + hour), true),
            ("t-1", Some(std::time::SystemTime::now() + hour), false),
            ("t-1", None, false),
            (
                "mine",
                Some(std::time::SystemTime::UNIX_EPOCH + hour),
                false,
            ),
        ] {
            let f = fx();
            let (mut s, sp) = no_hook_spawn(&f);
            s.apply(
                &crate::event::Envelope::new(
                    crate::event::Actor {
                        kind: crate::event::ActorKind::Host,
                        id: "host:h".into(),
                    },
                    "p",
                    crate::event::Known::AgentDown(crate::event::AgentDown {
                        agent: sp.request.agent.clone(),
                        reason: Some("herdr server restarted".into()),
                        session: None,
                    }),
                )
                .into_event(),
            );
            let on = |pty: &crate::platform::pty::Pty, dir: &Path, at| {
                let child = std::process::Command::new("sh")
                    .current_dir(dir)
                    .stdin(pty.side())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap();
                pty.read_at(at);
                child
            };
            let pty = crate::platform::pty::Pty::open();
            let child = match read_at {
                Some(at) => on(&pty, &f.wt, at),
                None => standing_in(&f.wt),
            };
            // Another shell of the window, never typed into, in a directory of its own.
            let elsewhere = tempfile::tempdir().unwrap();
            let other = crate::platform::pty::Pty::open();
            let long_ago = std::time::SystemTime::UNIX_EPOCH + hour;
            let aside = on(&other, elsewhere.path(), long_ago);
            let bare: Shell = std::sync::Arc::new(std::sync::Mutex::new(Some(child)));
            let dir = f.co.parent().unwrap();
            let (sock, calls) = herdr_restored(dir, &f.wt, label, bare.clone(), aside.id());
            let nothing = || None;
            let d = run_here(&here_with(&f, &s, &sp, sock, &nothing)).await;
            if let Some(c) = bare.lock().unwrap().take() {
                end(c);
            }
            end(aside);
            let closed = |pane| calls.lock().unwrap().iter().any(|c| c == pane);
            assert!(
                !closed("pane.close p3"),
                "{label}: a shell elsewhere is not the tree's"
            );
            let closed = closed("pane.close p2");
            assert_eq!(closed, goes, "{label} {read_at:?}: {}", d.text);
            assert_eq!(!f.wt.exists(), goes, "{label} {read_at:?}: {}", d.text);
        }
    }

    /// A tree with no `retire` hook, the checkout being `o/r`'s.
    fn no_hook_spawn(f: &Fx) -> (crate::state::State, crate::state::Spawn) {
        let (mut s, sp) = spawned_in(f, "agent:h/s/t-1");
        unstoppable(&mut s, "agent:h/s/t-1");
        let url = "https://github.com/o/r.git";
        sh(&f.co, &["remote", "add", "origin", url]);
        sh(&f.co, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        crate::spawn::tests::fleet_toml(&f.co);
        (s, sp)
    }

    /// The retire of `sp` over a second pane in the tree, by a rule or a person.
    async fn over_a_second_pane(
        second: impl FnOnce(&Path) -> std::process::Child,
        screen: &'static str,
        rule: bool,
    ) -> (Done, Vec<String>, u32) {
        let f = fx();
        let (s, sp) = no_hook_spawn(&f);
        let elsewhere = tempfile::tempdir().unwrap();
        let own = standing_in(elsewhere.path());
        let child = second(&f.wt);
        let pid = child.id();
        let bare: Shell = std::sync::Arc::new(std::sync::Mutex::new(Some(child)));
        let (sock, calls) = herdr_two_panes(f.co.parent().unwrap(), own.id(), bare.clone(), screen);
        let nothing = || None;
        let mut here = here_with(&f, &s, &sp, sock, &nothing);
        here.rule = rule;
        let d = run_here(&here).await;
        end(own);
        if let Some(c) = bare.lock().unwrap().take() {
            end(c);
        }
        let closed = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("pane.close"))
            .cloned()
            .collect();
        (d, closed, pid)
    }

    /// #1444: a second pane that is no idle bare shell at an empty prompt refuses BEFORE any
    /// pane closes: typed text, a shell that runs something, and a person's ask.
    #[tokio::test]
    async fn a_busy_second_pane_refuses_before_any_pane_closes() {
        let runs = |dir: &Path| {
            let mut c = standing_in(dir);
            use std::io::Write as _;
            c.stdin.as_mut().unwrap().write_all(b"sleep 8\n").unwrap();
            std::thread::sleep(Duration::from_millis(300));
            c
        };
        // Nothing here leaves the tree: the retire waits the whole bound, and no machine is too
        // slow for a shorter one.
        SHORT_LINGER.set(Some(Duration::from_millis(200)));
        for (d, closed, pid) in [
            over_a_second_pane(standing_in, "$ git push", true).await,
            over_a_second_pane(standing_in, "$ ", false).await,
            over_a_second_pane(runs, "$ ", true).await,
        ] {
            assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
            assert!(d.text.contains(&format!("pid {pid}")), "{}", d.text);
            assert!(closed.is_empty(), "every pane stays up: {closed:?}");
        }
    }

    /// #1444: a rule's retire closes an idle bare shell pane with the agent's.
    #[tokio::test]
    async fn a_rules_retire_closes_an_idle_bare_shell_pane_with_the_agents() {
        let (d, closed, _) = over_a_second_pane(standing_in, "host % \n\n", true).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert_eq!(closed, ["pane.close p2", "pane.close p1"]);
    }

    /// #2864: the pane gets a program while the retire's last question is answered, after it
    /// was listed: it stays, with the agent's own, and the tree with them.
    #[tokio::test]
    async fn a_pane_that_gets_a_program_during_the_last_question_refuses_the_retire() {
        let f = fx();
        let (s, sp) = no_hook_spawn(&f);
        let elsewhere = tempfile::tempdir().unwrap();
        let own = standing_in(elsewhere.path());
        let bare: Shell = std::sync::Arc::new(std::sync::Mutex::new(Some(standing_in(&f.wt))));
        let (sock, calls) = herdr_two_panes(f.co.parent().unwrap(), own.id(), bare.clone(), "$ ");
        let started = std::sync::Mutex::new(None);
        let last = || {
            use std::io::Write as _;
            let mut bare = bare.lock().unwrap();
            let shell = bare.as_mut().unwrap();
            let pid = shell.id();
            writeln!(shell.stdin.as_mut().unwrap(), "sleep 30").unwrap();
            while started.lock().unwrap().is_none() {
                let procs = crate::scan::Procs::read();
                *started.lock().unwrap() = procs.tree(pid).into_iter().find(|p| *p != pid);
                std::thread::sleep(Duration::from_millis(10));
            }
            None
        };
        let mut here = here_with(&f, &s, &sp, sock, &last);
        here.rule = true;
        let d = run_here(&here).await;
        let program = started.lock().unwrap().unwrap();
        // SAFETY: what this test made its own shell start.
        unsafe { libc::kill(program as i32, libc::SIGKILL) };
        end(own);
        if let Some(c) = bare.lock().unwrap().take() {
            end(c);
        }
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        assert!(
            d.text.contains("pane p2 stays: its shell is not idle"),
            "{}",
            d.text
        );
        let closed = calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.starts_with("pane.close"));
        assert!(!closed && f.wt.exists());
    }

    /// #1444: the retiring pane's own processes are no reason to refuse.
    #[tokio::test]
    async fn the_retiring_panes_own_processes_do_not_refuse_before_the_close() {
        let f = fx();
        let (s, sp) = no_hook_spawn(&f);
        let own = standing_in(&f.wt);
        let none: Shell = Default::default();
        let (sock, calls) = herdr_two_panes(f.co.parent().unwrap(), own.id(), none, "");
        // The fake closes no `p1` process: it leaves here, just before the close.
        let own = std::sync::Mutex::new(Some(own));
        let closing = || {
            if let Some(c) = own.lock().unwrap().take() {
                end(c);
            }
            None
        };
        let d = run_here(&here_with(&f, &s, &sp, sock, &closing)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(calls.lock().unwrap().iter().any(|c| c == "pane.close p1"));
    }

    /// #1444: what starts after the check is still caught after the close, as before.
    #[tokio::test]
    async fn a_process_that_starts_after_the_check_is_still_refused_after_the_close() {
        let f = fx();
        let (s, sp) = no_hook_spawn(&f);
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let late = std::sync::Mutex::new(None);
        let closing = || {
            *late.lock().unwrap() = Some(standing_in(&f.wt));
            None
        };
        // Nothing here leaves the tree: the retire waits the whole bound.
        SHORT_LINGER.set(Some(Duration::from_secs(2)));
        let d = run_here(&here_with(&f, &s, &sp, sock, &closing)).await;
        if let Some(c) = late.lock().unwrap().take() {
            end(c);
        }
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
        assert!(f.wt.exists());
    }

    /// #1444: a retire refused after the close keeps the agent's scratch, from the pane close
    /// and from the floor pass; one that removes the tree takes it.
    #[tokio::test]
    async fn the_scratch_goes_only_with_a_retire_that_removed_the_tree() {
        let id = "agent:h/s/t-1";
        for late in [true, false] {
            // With a late process the retire waits the whole bound; else it waits as the product.
            SHORT_LINGER.set(late.then(|| Duration::from_secs(2)));
            let f = fx();
            let (s, sp) = no_hook_spawn(&f);
            let scratch = crate::tmpdir::dir(id).unwrap();
            std::fs::create_dir_all(&scratch).unwrap();
            std::fs::write(scratch.join("data"), "measured\n").unwrap();
            // Reparented, cwd in the scratch: what a retire stops before it deletes one (#1440).
            let out = std::process::Command::new("sh")
                .args(["-c", "sleep 30 >/dev/null 2>&1 </dev/null & echo $!"])
                .current_dir(&scratch)
                .output()
                .unwrap();
            let left: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
            let runs = || {
                let table = crate::scan::Procs::read();
                table.0.get(&left).is_some_and(|p| !p.zombie)
            };
            let (sock, _) = herdr(f.co.parent().unwrap());
            let child = std::sync::Mutex::new(None);
            let closing = || {
                if late {
                    *child.lock().unwrap() = Some(standing_in(&f.wt));
                }
                None
            };
            let d = run_here(&here_with(&f, &s, &sp, sock, &closing)).await;
            if let Some(c) = child.lock().unwrap().take() {
                end(c);
            }
            if late {
                assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
                assert!(crate::tmpdir::held(&scratch), "the pane close keeps it");
                assert!(scratch.join("data").exists());
                assert!(runs(), "kept with the folder");
                let table = crate::scan::Procs::read();
                let them = [crate::scan::Leftover {
                    pid: left,
                    started: table.0.get(&left).and_then(|p| p.started),
                    command: "sleep".into(),
                }];
                crate::scan::stop_identified_guarded(&them, crate::scan::GRACE, &|_, _| false)
                    .await
                    .unwrap();
            } else {
                assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
                assert!(!scratch.exists());
                assert!(!runs(), "stopped with the folder");
            }
            crate::tmpdir::remove(&scratch).unwrap();
        }
    }

    /// #3235: a retire that removes the tree leaves a scratch folder with a `keep`.
    #[tokio::test]
    async fn a_retire_leaves_a_scratch_folder_with_a_keep() {
        let id = "agent:h/s/t-1";
        let f = fx();
        let (s, sp) = no_hook_spawn(&f);
        let scratch = crate::tmpdir::dir(id).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("data"), "measured\n").unwrap();
        std::fs::write(scratch.join("keep"), "").unwrap();
        let (sock, _) = herdr(f.co.parent().unwrap());
        let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(scratch.join("data").is_file(), "{}", d.text);
        crate::tmpdir::remove(&scratch).unwrap();
    }

    /// #1482: a scratch that cannot be held closes no pane, so nothing deletes it. A directory
    /// in the hold's place is the write that fails.
    #[tokio::test]
    async fn a_hold_that_cannot_be_written_keeps_the_pane_and_the_scratch() {
        let id = "agent:h/s/t-1";
        let f = fx();
        let (s, sp) = no_hook_spawn(&f);
        let scratch = crate::tmpdir::dir(id).unwrap();
        std::fs::create_dir_all(scratch.join(".retire-hold")).unwrap();
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        assert!(d.text.contains("not held"), "{}", d.text);
        assert!(d.blocked.is_some());
        assert!(
            !calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.contains("pane.close")),
            "{:?}",
            calls.lock().unwrap()
        );
        assert!(f.wt.exists() && scratch.exists());
        crate::tmpdir::remove(&scratch).unwrap();
    }

    /// #1627: a renamed agent's scratch keeps its spawn-time name (#711). A retire that does
    /// not finish holds that dir from the floor's pass; one that does takes it.
    #[tokio::test]
    async fn a_renamed_agents_scratch_is_held_and_goes_with_its_tree() {
        let (id, was) = ("agent:h/s/t-1", "agent:h/s/was");
        for late in [true, false] {
            SHORT_LINGER.set(late.then(|| Duration::from_secs(2)));
            let f = fx();
            let (mut s, sp) = no_hook_spawn(&f);
            s.renamed.insert(was.into(), id.into());
            let scratch = crate::tmpdir::dir(was).unwrap();
            std::fs::create_dir_all(&scratch).unwrap();
            let (sock, _) = herdr(f.co.parent().unwrap());
            let child = std::sync::Mutex::new(None);
            let closing = || {
                if late {
                    *child.lock().unwrap() = Some(standing_in(&f.wt));
                }
                None
            };
            let d = run_here(&here_with(&f, &s, &sp, sock, &closing)).await;
            if let Some(c) = child.lock().unwrap().take() {
                end(c);
            }
            if late {
                assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
                // Hours later, as the floor's pass reads it: the agent gone, its spawn answered.
                let gone = chrono::Utc::now() - chrono::Duration::hours(3);
                let mut s = crate::state::State::default();
                s.renamed.insert(was.into(), id.into());
                let spawn = crate::state::Spawn::requested(
                    sp.request.clone(),
                    "agent:h/s/me".into(),
                    "p".into(),
                    gone,
                )
                .with_answer_for_test(sp.result().cloned(), None);
                s.spawns.insert("e1".into(), spawn);
                s.agents.insert_away(id.into(), gone);
                assert!(crate::sweep::retired(&s, id), "the floor's pass judges it");
                let taken = crate::sweep::retired_tmp_dirs(&s, "h");
                assert!(!taken.contains(&scratch), "{taken:?}");
                crate::tmpdir::remove(&scratch).unwrap();
            } else {
                assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
                assert!(!scratch.exists(), "goes with its tree");
            }
        }
    }

    /// #1627: the retire's state is minutes old at the hold. An alias that ended since leaves
    /// the old dir to the new holder; names that cannot be read again refuse the retire.
    #[tokio::test]
    async fn the_hold_reads_the_scratch_names_again() {
        let (id, was) = ("agent:h/s/t-1", "agent:h/s/was");
        let f = fx();
        let (mut s, sp) = no_hook_spawn(&f);
        s.renamed.insert(was.into(), id.into());
        let scratch = crate::tmpdir::dir(was).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        let (sock, calls) = herdr(f.co.parent().unwrap());
        for unread in [true, false] {
            let now = |agent: &str| match unread {
                true => Err("no view".to_string()),
                false => Ok(vec![agent.to_string()]),
            };
            let mut here = here_with(&f, &s, &sp, sock.clone(), &|| None);
            here.names = Some(&now);
            let d = run_here(&here).await;
            if unread {
                assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
                assert!(d.text.contains("no view"), "{}", d.text);
                let calls = calls.lock().unwrap();
                assert!(!calls.iter().any(|c| c.contains("pane.close")), "{calls:?}");
                assert!(f.wt.exists());
            } else {
                assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
            }
            assert!(!scratch.join(".retire-hold").exists());
            assert!(scratch.exists(), "the new holder's");
        }
        crate::tmpdir::remove(&scratch).unwrap();
    }

    /// #1444: what `git worktree remove` would refuse on refuses before the close too.
    #[tokio::test]
    async fn a_tree_the_removal_would_refuse_keeps_the_pane_up() {
        let f = fx();
        let (s, sp) = no_hook_spawn(&f);
        sh(&f.co, &["worktree", "lock", f.wt()]);
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
        assert!(calls.lock().unwrap().is_empty(), "{calls:?}");
        assert!(f.wt.exists());
    }

    /// A commit on a detached HEAD, left for the branch again: only the reflog holds it.
    fn detached_commit(f: &Fx, message: &str) -> String {
        sh(&f.wt, &["switch", "-q", "--detach"]);
        sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", message]);
        let sha = git(&f.wt, &["rev-parse", "HEAD"]).unwrap();
        sh(&f.wt, &["switch", "-q", "feat"]);
        sha.trim().to_string()
    }

    fn bundles(f: &Fx) -> Vec<PathBuf> {
        let dir = f.co.parent().unwrap().join(KEPT_DIR);
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|d| d.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default();
        files.sort();
        files
    }

    /// #1891: the retire keeps them in a file that opens once the tree and its reflog are gone.
    #[tokio::test]
    async fn commits_only_the_reflog_holds_are_bundled_and_the_tree_goes() {
        use std::os::unix::fs::PermissionsExt;
        let f = fx();
        let (s, sp) = no_hook_spawn(&f);
        sh(&f.co, &["update-ref", "refs/remotes/origin/main", "main"]);
        let sha = detached_commit(&f, "only here");
        let (sock, _) = herdr(f.co.parent().unwrap());
        let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(!f.wt.exists());
        let kept = bundles(&f);
        assert_eq!(kept.len(), 1, "{kept:?}");
        let mode = std::fs::metadata(&kept[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        sh(&f.co, &["gc", "-q", "--prune=now"]);
        assert!(
            git(&f.co, &["cat-file", "-e", &sha]).is_none(),
            "really gone"
        );
        let file = kept[0].to_str().unwrap();
        sh(&f.co, &["fetch", "-q", file, "refs/kept/*:refs/back/*"]);
        assert!(git(&f.co, &["cat-file", "-e", &sha]).is_some());
    }

    /// #1891: a bundle holds what it lists, while the file is there, and no more.
    #[test]
    fn a_bundle_holds_only_what_it_lists() {
        let f = fx();
        let data = f.co.parent().unwrap();
        let first = detached_commit(&f, "one");
        assert!(repos_pushed(&f.wt, false).is_err());
        let one = kept::keep(&f.wt, data, "agent:h/s/t-1").unwrap().unwrap();
        assert_eq!(repos_pushed(&f.wt, false), Ok(()));
        assert_eq!(kept::keep(&f.wt, data, "agent:h/s/t-1").unwrap(), None);
        detached_commit(&f, "two");
        assert!(repos_pushed(&f.wt, false).is_err(), "made since");
        let two = kept::keep(&f.wt, data, "agent:h/s/t-1").unwrap().unwrap();
        assert_ne!(one, two, "the first is never replaced");
        assert_eq!(repos_pushed(&f.wt, false), Ok(()));
        // Cut short, its head still lists the commit: the noted size says it is not that file.
        let bytes = std::fs::read(&one).unwrap();
        std::fs::write(&one, &bytes[..bytes.len() - 30]).unwrap();
        assert!(repos_pushed(&f.wt, false).is_err(), "cut");
        std::fs::write(&one, &bytes).unwrap();
        assert_eq!(repos_pushed(&f.wt, false), Ok(()));
        std::fs::remove_file(&one).unwrap();
        let why = repos_pushed(&f.wt, false).unwrap_err().to_string();
        assert!(why.contains(&first[..7]), "{why}");
    }

    #[test]
    fn an_unreadable_process_table_refuses_before_the_close() {
        for table in [None, Some(crate::scan::Procs::default())] {
            let why = table_or_why(table).expect_err("refused");
            assert!(why.contains("cannot be read"), "{why}");
        }
    }

    #[tokio::test]
    async fn new_work_stops_the_pane_close_of_an_in_place_or_treeless_retire() {
        for in_place in [true, false] {
            let f = fx();
            let id = "agent:h/s/t-1";
            let (mut s, mut sp) = spawned_in(&f, id);
            sp.request.in_place = in_place;
            s.spawns.insert("e1".into(), sp.clone());
            if !in_place {
                sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
            }
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let recheck = || Some("it has new work".to_string());
            let d = run_here(&here_with(&f, &s, &sp, sock, &recheck)).await;
            assert_eq!(d.text, "not retired: it has new work", "{in_place}");
            assert!(calls.lock().unwrap().is_empty(), "{in_place}");
        }
    }

    #[test]
    fn changes_label_each_path_by_where_its_content_already_lives() {
        let f = fx();
        // main moves on with b.txt; the tree holds the same bytes uncommitted
        std::fs::write(f.co.join("b.txt"), "landed\n").unwrap();
        sh(&f.co, &["add", "b.txt"]);
        sh(&f.co, &["commit", "-qm", "b"]);
        std::fs::write(f.wt.join("b.txt"), "landed\n").unwrap();
        f.dirty();
        std::fs::create_dir(f.wt.join("dir")).unwrap();
        std::fs::write(f.wt.join("dir/x"), "x\n").unwrap();
        let mut got: Vec<(String, String)> = changes(&f.wt, "main", "feat", false)
            .unwrap()
            .into_iter()
            .map(|c| (c.path, c.kind))
            .collect();
        got.sort();
        let w = |p: &str, k: &str| (p.to_string(), k.to_string());
        assert_eq!(
            got,
            vec![
                w("a.txt", "work"),
                w("b.txt", "in main"),
                w("dir/", "work"),
                w("new.txt", "work")
            ]
        );
    }

    #[tokio::test]
    async fn a_clean_tree_is_retired_by_the_hook_with_no_decision_and_the_lock_fd() {
        let f = fx();
        assert_eq!(
            guarded(&f.plan(), f.wt(), None, WAIT).await.unwrap().0,
            Outcome::Retired
        );
        assert_eq!(f.read("hook-args").trim(), f.wt());
        assert_eq!(f.read("hook-fd").trim(), "inherited");
        assert!(!f.wt.exists());
    }

    #[tokio::test]
    async fn the_hook_runs_once_a_closed_panes_lingering_process_has_left_the_tree() {
        // The hook refuses while the lingering process lives, as a repository's hook refuses a
        // tree with processes in it.
        let f = fx_hook(
            "kill -0 $(cat \"$1/../linger.pid\") 2>/dev/null && { echo \"still has processes\" >&2; exit 1; }",
        );
        // Detached, so init reaps it the moment it ends: a pane's statusline hook outliving it.
        let ok = std::process::Command::new("sh")
            .args(["-c", "(sleep 2 & echo $! > ../linger.pid)"])
            .current_dir(&f.wt)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        assert_eq!(
            guarded(&f.plan(), f.wt(), None, WAIT).await.unwrap().0,
            Outcome::Retired
        );
    }

    #[tokio::test]
    async fn real_changes_stop_the_retire_before_the_hook_and_say_what_they_are() {
        let f = fx();
        f.dirty();
        let Outcome::Refused(why) = guarded(&f.plan(), f.wt(), None, WAIT).await.unwrap().0 else {
            panic!("not refused")
        };
        for want in [
            "a.txt — work",
            "new.txt — work",
            "1 file changed",
            "decide: agent-fleet retire dv-1 --decide=stash|keep",
            "an agent adds --card <id>",
            "a person's own command, outside every agent: agent-fleet retire dv-1 --decide=delete",
        ] {
            assert!(why.contains(want), "missing {want:?} in:\n{why}");
        }
        assert_eq!(f.read("hook-args"), "", "the hook ran");
        assert!(f.wt.join("new.txt").exists());
    }

    #[tokio::test]
    async fn no_retire_hook_removes_the_worktree_with_git_build_output_and_all() {
        let f = fx();
        // Build output git ignores goes with the tree: `target/` is what a cargo repo leaves.
        std::fs::write(f.wt.join(".gitignore"), "target/\n").unwrap();
        sh(&f.wt, &["add", ".gitignore"]);
        sh(&f.wt, &["commit", "-qm", "ignore"]);
        std::fs::create_dir(f.wt.join("target")).unwrap();
        std::fs::write(f.wt.join("target/bin"), "built\n").unwrap();
        let plan = no_hook(&f);
        assert_eq!(
            guarded(&plan, f.wt(), None, WAIT).await.unwrap().0,
            Outcome::Retired
        );
        assert!(!f.wt.exists());
        assert_eq!(f.read("hook-args"), "", "the configured hook ran");
    }

    /// The agent could write its tree's config: nothing it names runs, not in the removal either.
    #[tokio::test]
    async fn a_removal_runs_no_program_the_trees_config_names() {
        let f = fx();
        let root = f.co.parent().unwrap();
        let (monitor, ran) = (root.join("monitor"), root.join("ran"));
        let script = format!("#!/bin/sh\ntouch {}\n", ran.display());
        crate::write_script(&monitor, &script);
        let monitor = monitor.to_str().unwrap();
        sh(&f.wt, &["config", "core.fsmonitor", monitor]);
        let out = guarded(&no_hook(&f), f.wt(), None, WAIT).await.unwrap().0;
        assert_eq!(out, Outcome::Retired);
        assert!(!f.wt.exists());
        assert!(!ran.exists(), "the tree's fsmonitor ran");
    }

    #[tokio::test]
    async fn a_retire_removes_the_agents_named_cache_dirs_with_the_tree() {
        let f = fx();
        let cache_root = f.co.parent().unwrap().join("cache-root");
        for dir in ["dv-1-shots", "dv-1.old", "dv-10"] {
            std::fs::create_dir_all(cache_root.join(dir)).unwrap();
            std::fs::write(cache_root.join(dir).join("x"), vec![0u8; 11]).unwrap();
        }
        let dirs = [cache_root.join("dv-1-shots"), cache_root.join("dv-1.old")];
        let mut plan = f.plan();
        plan.cache = &dirs;
        let (outcome, clean) = guarded(&plan, f.wt(), None, WAIT).await.unwrap();
        assert_eq!(outcome, Outcome::Retired);
        assert!(!cache_root.join("dv-1-shots").exists());
        assert!(!cache_root.join("dv-1.old").exists());
        assert!(
            cache_root.join("dv-10").exists(),
            "another agent's cache stays"
        );
        assert!(clean.cache_freed >= 22, "{clean:?}");
        assert!(clean.text().contains("cache freed"), "{}", clean.text());
    }

    /// `f` with a bare `origin` holding `main`, so a tree off main has nothing unpushed.
    fn with_origin(f: &Fx) {
        let o = f.co.parent().unwrap().join("o.git");
        sh(f.co.parent().unwrap(), &["init", "-q", "--bare", "o.git"]);
        sh(&f.co, &["remote", "add", "origin", o.to_str().unwrap()]);
        sh(&f.co, &["push", "-q", "origin", "main"]);
    }
    /// A linked worktree of `f.co` at `rel` (under the temp root), detached at main.
    fn extra_tree(f: &Fx, rel: &str) -> PathBuf {
        let p = f.co.parent().unwrap().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        sh(
            &f.co,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                p.to_str().unwrap(),
                "main",
            ],
        );
        p
    }
    fn mark(tree: &Path, agent: &str) {
        crate::sweep::mark(tree.to_str().unwrap(), agent);
    }
    fn listed(f: &Fx, p: &Path) -> bool {
        git(&f.co, &["worktree", "list", "--porcelain"])
            .unwrap()
            .contains(&format!("worktree {}\n", p.display()))
    }

    #[test]
    fn extras_are_the_agents_named_linked_trees_and_not_another_up_agents() {
        let f = fx();
        let mine = ["dv-1-check", "cache/dv-1-gates", "co-check-dv-1"].map(|r| extra_tree(&f, r));
        // Every tree carries dv-1's marker, so only the name and the records decide here.
        for t in &mine {
            mark(t, "agent:h/s/dv-1");
        }
        for r in ["dv-10-check", "dv-1-x-check", "dv-1-x"] {
            mark(&extra_tree(&f, r), "agent:h/s/dv-1");
        }
        let mut s = crate::state::State::default();
        s.spawned.insert("agent:h/s/dv-1".into());
        // An up agent whose name also claims `dv-1-x-check`, and whose own tree is `dv-1-x`.
        s.agents.insert(
            "agent:h/s/dv-1-x".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: crate::event::AgentState::Idle,
                since: chrono::Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mut got = extras(&s, std::slice::from_ref(&f.co), f.wt(), "agent:h/s/dv-1").take;
        got.sort();
        let mut want = mine.to_vec();
        want.sort();
        assert_eq!(got, want);
    }

    #[tokio::test]
    async fn a_retire_takes_the_agents_extra_trees_and_keeps_held_and_unpushed_ones() {
        let f = fx();
        with_origin(&f);
        let [check, gates, held, unpushed, merged] = [
            "dv-1-check",
            "cache/dv-1-gates",
            "dv-1-held",
            "dv-1-ahead",
            "dv-1-merged",
        ]
        .map(|r| extra_tree(&f, r));
        // Ignored build output, as a gate checkout's `target/` is: not work.
        std::fs::write(f.co.join(".git/info/exclude"), "big\n").unwrap();
        std::fs::write(gates.join("big"), vec![0u8; 4096]).unwrap();
        for t in [&unpushed, &merged] {
            let msg = t.file_name().unwrap().to_str().unwrap();
            sh(t, &["commit", "-q", "--allow-empty", "-m", msg]);
        }
        let merged_head = git(&merged, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let mut sleeper = Command::new("sleep")
            .arg("30")
            .current_dir(&held)
            .spawn()
            .unwrap();
        let trees = [
            check.clone(),
            gates.clone(),
            held.clone(),
            unpushed.clone(),
            merged.clone(),
        ];
        let is_merged = |_: &Path, sha: &str| sha == merged_head;
        let mut plan = no_hook(&f);
        plan.extra = &trees;
        plan.merged = &is_merged;
        for line in crate::since::tests::sparing() {
            let _line = crate::since::tests::pretend(line);
            let why = take_extra(&plan, &check, None, false)
                .await
                .unwrap_err()
                .why;
            assert!(why.contains("before the fleet") && check.exists(), "{why}");
        }
        let begun = crate::treelock::unfinished_add(&f.co);
        let (outcome, clean) = guarded(&plan, f.wt(), None, WAIT).await.unwrap();
        let _ = sleeper.kill();
        let _ = sleeper.wait();
        assert_eq!(outcome, Outcome::Retired);
        for t in [&check, &gates, &merged] {
            assert!(!t.exists(), "{} taken", t.display());
            assert!(!listed(&f, t), "{} unregistered too", t.display());
        }
        assert!(begun.exists(), "another add under way");
        assert!(held.exists(), "{}", clean.text());
        assert!(unpushed.exists(), "{}", clean.text());
        let text = clean.text();
        assert!(clean.extra_freed >= 4096, "{clean:?}");
        assert!(
            text.contains(&format!("{} (in use", held.display())),
            "{text}"
        );
        assert!(
            text.contains(&format!("{} (1 commit on no remote", unpushed.display())),
            "{text}"
        );
    }

    #[tokio::test]
    async fn no_retire_hook_keeps_a_repository_an_ignored_dir_holds_with_unpushed_work() {
        let f = fx();
        // Plain `git worktree remove` takes ignored files with the tree, a repo among them.
        std::fs::write(f.co.join(".git/info/exclude"), "deps/\n").unwrap();
        let r = f.wt.join("deps/r");
        std::fs::create_dir_all(&r).unwrap();
        sh(&r, &["init", "-q", "-b", "main"]);
        sh(&r, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        assert_eq!(status(&f.wt).as_deref(), Some(""), "ignored: not a change");
        let e = guarded(&no_hook(&f), f.wt(), None, WAIT).await.unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains("on no remote") && e.contains("only here"), "{e}");
        assert!(r.join(".git").is_dir());
    }

    /// `f`'s checkout with `body` committed on its default branch as `REPO_RETIRE`.
    fn with_repo_retire(f: &Fx, body: &str) {
        std::fs::create_dir_all(f.co.join(".agent-fleet")).unwrap();
        crate::write_script(&f.co.join(REPO_RETIRE), body);
        sh(&f.co, &["add", REPO_RETIRE]);
        sh(&f.co, &["commit", "-qm", "retire.sh"]);
        sh(&f.co, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let head = [
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ];
        sh(&f.co, &head);
    }

    const REMOVES: &str = "#!/bin/sh\ngit worktree remove --force \"$1\"\n";

    fn by_place(f: &Fx) -> Plan<'_> {
        Plan {
            script: script_of(None, &f.co),
            ..f.plan()
        }
    }

    #[tokio::test]
    async fn a_retire_script_found_by_its_place_runs_only_when_no_key_applies() {
        let f = fx();
        assert_eq!(script_of(None, &f.co), None);
        with_repo_retire(&f, REMOVES);
        assert_eq!(script_of(None, &f.co), Some(REPO_RETIRE));
        let cfg =
            crate::fleet_config::FleetConfig::parse(&format!("retire = \"x.sh\"\n{FLEET_TOML}"))
                .unwrap();
        assert_eq!(script_of(Some(&cfg), &f.co), Some("x.sh"));
        let outcome = guarded(&by_place(&f), f.wt(), None, WAIT).await.unwrap().0;
        assert_eq!(outcome, Outcome::Retired);
        assert!(!f.wt.exists());
    }

    /// An edited script, and one that names a program the host does not find: the tree stays,
    /// with no plain removal in its place.
    #[tokio::test]
    async fn a_repo_retire_script_that_cannot_run_removes_nothing() {
        let f = fx();
        with_repo_retire(&f, "#!/bin/sh\nagent-fleet-no-such-program\n");
        let e = guarded(&by_place(&f), f.wt(), None, WAIT).await;
        let e = format!("{:#}", e.unwrap_err());
        assert!(e.contains("could not start"), "{e}");
        assert!(f.wt.exists());
        std::fs::write(f.co.join(REPO_RETIRE), REMOVES).unwrap();
        assert_eq!(script_of(None, &f.co), Some(REPO_RETIRE));
        let got = guarded(&by_place(&f), f.wt(), None, WAIT).await;
        let got = format!("{got:?}");
        assert!(got.contains("differs from origin/HEAD"), "{got}");
        assert!(f.wt.exists());
    }

    #[tokio::test]
    async fn a_retire_command_gets_its_own_arguments_then_the_worktree() {
        let f = fx();
        crate::write_script(
            &f.co.join("x.sh"),
            "#!/bin/sh\n[ \"$1 $2\" = \"retire --quick\" ] && git worktree remove --force \"$3\"\n",
        );
        let plan = Plan {
            script: Some("./x.sh retire --quick"),
            unhooked: None,
            ..f.plan()
        };
        let got = guarded(&plan, f.wt(), None, WAIT).await;
        assert!(got.is_ok() && !f.wt.exists(), "{got:?}");
    }

    #[tokio::test]
    async fn a_retire_key_script_is_given_no_tree_a_shell_stands_in() {
        let f = fx();
        crate::write_script(
            &f.co.join("x.sh"),
            "#!/bin/sh\ngit worktree remove --force \"$1\"\n",
        );
        let shell = standing_in(&f.wt);
        let got = format!("{:?}", guarded(&f.plan(), f.wt(), None, WAIT).await);
        end(shell);
        assert!(got.contains("a shell stands in"), "{got}");
        assert!(f.wt.exists());
    }

    #[tokio::test]
    async fn a_retire_script_found_by_its_place_is_given_no_locked_tree() {
        let f = fx();
        with_repo_retire(&f, REMOVES);
        sh(&f.co, &["worktree", "lock", f.wt()]);
        let got = format!("{:?}", guarded(&by_place(&f), f.wt(), None, WAIT).await);
        assert!(got.contains("locked worktree"), "{got}");
        assert!(f.wt.exists());
    }

    /// The script judges its tree; the work a removal would lose stays the fleet's to prove.
    #[tokio::test]
    async fn a_retire_script_is_never_given_a_tree_holding_unpushed_work() {
        let nested = |f: &Fx| {
            std::fs::write(f.co.join(".git/info/exclude"), "deps/\n").unwrap();
            let r = f.wt.join("deps/r");
            std::fs::create_dir_all(&r).unwrap();
            sh(&r, &["init", "-q", "-b", "main"]);
            sh(&r, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        };
        let detached = |f: &Fx| {
            sh(&f.wt, &["checkout", "-q", "--detach"]);
            sh(
                &f.wt,
                &["commit", "-q", "--allow-empty", "-m", "on no branch"],
            );
        };
        let key = fx();
        nested(&key);
        let placed = fx();
        with_repo_retire(&placed, REMOVES);
        nested(&placed);
        let lost = fx();
        with_repo_retire(&lost, REMOVES);
        detached(&lost);
        for (f, plan, why) in [
            (&key, key.plan(), "only here"),
            (&placed, by_place(&placed), "only here"),
            (&lost, by_place(&lost), "a detached HEAD"),
        ] {
            let got = format!("{:?}", guarded(&plan, f.wt(), None, WAIT).await);
            assert!(got.contains(why), "{got}");
            assert!(f.wt.exists());
        }
    }

    #[tokio::test]
    async fn no_retire_hook_never_forces_past_a_deinited_submodules_commit() {
        let f = fx();
        with_submodule(&f);
        let up = f.co.parent().unwrap().join("up-b");
        std::fs::create_dir(&up).unwrap();
        sh(&up, &["init", "-q", "-b", "main"]);
        sh(&up, &["commit", "-q", "--allow-empty", "-m", "up"]);
        let url = up.to_str().unwrap();
        let add = [
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            url,
            "b",
        ];
        sh(&f.wt, &add);
        sh(&f.wt, &["commit", "-qm", "b"]);
        let b = f.wt.join("b");
        sh(&b, &["checkout", "-q", "-b", "side"]);
        sh(&b, &["commit", "-q", "--allow-empty", "-m", "side"]);
        sh(&b, &["checkout", "-q", "-"]);
        sh(&f.wt, &["submodule", "deinit", "-q", "b"]);
        // Clean `s` alone is checked, and asks for `--force`, which deletes `b`'s git dir too.
        assert_eq!(submodules_pushed(&f.wt, false), Some(true));
        let e = guarded(&no_hook(&f), f.wt(), None, WAIT).await.unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains("on no remote"), "{e}");
        assert!(f.wt.exists());
    }

    #[tokio::test]
    async fn an_extra_tree_keeps_a_commit_only_a_deinited_submodule_holds() {
        let f = fx();
        with_origin(&f);
        let x = extra_tree(&f, "dv-1-check");
        let up = f.co.parent().unwrap().join("up-x");
        std::fs::create_dir(&up).unwrap();
        sh(&up, &["init", "-q", "-b", "main"]);
        sh(&up, &["commit", "-q", "--allow-empty", "-m", "up"]);
        let url = up.to_str().unwrap();
        let add = [
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            url,
            "s",
        ];
        sh(&x, &add);
        sh(&x, &["commit", "-qm", "sub"]);
        let s = x.join("s");
        sh(&s, &["checkout", "-q", "-b", "side"]);
        sh(&s, &["commit", "-q", "--allow-empty", "-m", "side"]);
        sh(&s, &["checkout", "-q", "-"]);
        sh(&x, &["submodule", "deinit", "-q", "s"]);
        // Deinited: the per-submodule check no longer sees it; `--force` would delete its git dir.
        assert_eq!(submodules_pushed(&x, false), None);
        let x_head = git(&x, &["rev-parse", "HEAD"]).unwrap().trim().to_string();
        let trees = [x.clone()];
        let is_merged = |_: &Path, sha: &str| sha == x_head;
        let mut plan = no_hook(&f);
        plan.extra = &trees;
        plan.merged = &is_merged;
        let (outcome, clean) = guarded(&plan, f.wt(), None, WAIT).await.unwrap();
        assert_eq!(outcome, Outcome::Retired);
        let text = clean.text();
        assert!(x.exists(), "{text}");
        assert!(
            text.contains("1 commit of") && text.contains("on no remote"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_dirty_extra_tree_stops_the_retire_and_says_what_it_holds() {
        let f = fx();
        with_origin(&f);
        let check = extra_tree(&f, "dv-1-check");
        std::fs::write(check.join("new.txt"), "work\n").unwrap();
        let trees = [check.clone()];
        let mut plan = no_hook(&f);
        plan.extra = &trees;
        let (outcome, _) = guarded(&plan, f.wt(), None, WAIT).await.unwrap();
        let Outcome::Refused(why) = outcome else {
            panic!("{outcome:?}")
        };
        assert!(
            why.contains("new.txt") && why.contains(&check.display().to_string()),
            "{why}"
        );
        assert!(f.wt.exists() && check.exists(), "nothing removed");
    }

    #[test]
    fn extras_never_claim_the_agents_own_tree_a_spawned_tree_or_during_a_respawn() {
        let f = fx();
        let check = extra_tree(&f, "dv-1-check");
        let other = extra_tree(&f, "x-dv-1");
        mark(&check, "agent:h/s/dv-1");
        mark(&other, "agent:h/s/dv-1");
        let mut s = crate::state::State::default();
        s.spawned.insert("agent:h/s/dv-1".into());
        let mut sp: crate::state::Spawn = serde_json::from_value(serde_json::json!({
            "request": {"name": "x-dv-1", "agent": "agent:h/s/x-dv-1", "host": "h",
                "session": "s", "repo": "o/r", "branch": "b", "profile": "p", "brief": "x",
                "why": "t"},
            "by": "x", "project": "p", "since": chrono::Utc::now(),
            "result": {"agent": "agent:h/s/x-dv-1", "ok": true,
                "worktree": other.to_str().unwrap()}
        }))
        .unwrap();
        s.spawns.insert("a".into(), sp.clone());
        assert_eq!(
            extras(&s, std::slice::from_ref(&f.co), f.wt(), "agent:h/s/dv-1").take,
            std::slice::from_ref(&check),
            "another agent's recorded tree is never an extra"
        );
        assert!(
            extras(
                &s,
                std::slice::from_ref(&f.co),
                check.to_str().unwrap(),
                "agent:h/s/dv-1"
            )
            .take
            .is_empty(),
            "the agent's own tree is not an extra of itself"
        );
        // A tree a spawn marker gives to another agent, and one a down agent's longer name
        // (`dv-1-shots`, known only by its compact spawn proof) claims too.
        let marked = extra_tree(&f, "dv-1-marked");
        mark(&marked, "agent:h/s/zz-9");
        mark(&extra_tree(&f, "dv-1-shots-check"), "agent:h/s/dv-1");
        s.spawned.insert("agent:h/s/dv-1-shots".into());
        assert_eq!(
            extras(&s, std::slice::from_ref(&f.co), f.wt(), "agent:h/s/dv-1").take,
            std::slice::from_ref(&check),
            "another agent's marked tree, or one a down agent's name claims too"
        );
        sp.request.agent = "agent:h/s/dv-1".into();
        sp.set_result_for_test(None);
        s.spawns.insert("b".into(), sp);
        assert!(
            extras(&s, std::slice::from_ref(&f.co), f.wt(), "agent:h/s/dv-1")
                .take
                .is_empty(),
            "a respawn in flight reuses them"
        );
    }

    /// #1210: a name is no proof. A hand-made `acme-dv-12` with no marker stays, with its
    /// ignored files; the marked one beside it goes.
    #[tokio::test]
    async fn a_name_alone_never_takes_an_extra_tree() {
        let f = fx();
        with_origin(&f);
        std::fs::write(f.co.join(".git/info/exclude"), ".env\n").unwrap();
        let hand = extra_tree(&f, "acme-dv-12");
        std::fs::write(hand.join(".env"), "k=v\n").unwrap();
        std::fs::write(hand.join("wip.txt"), "wip\n").unwrap();
        let marked = extra_tree(&f, "dv-12-check");
        mark(&marked, "agent:h/s/dv-12");
        let s = knows("agent:h/s/dv-12");
        let clones = std::slice::from_ref(&f.co);
        assert_eq!(
            extras(&s, clones, "", "agent:h/s/dv-12").take,
            std::slice::from_ref(&marked)
        );
        let (ok, text) = sweep(&s, clones, "agent:h/s/dv-12", &none_merged).await;
        assert!(ok, "{text}");
        assert!(!marked.exists(), "{text}");
        assert!(hand.join(".env").exists() && hand.join("wip.txt").exists());
        let named = format!("{} (unproven: unmarked", hand.display());
        assert!(text.contains(&named), "the kept one is named: {text}");
        // A retire of the agent's own tree names it too.
        let found = extras(&s, clones, f.wt(), "agent:h/s/dv-12");
        let mut plan = no_hook(&f);
        plan.extra = &found.take;
        plan.unproven = &found.kept;
        let (_, clean) = guarded(&plan, f.wt(), None, WAIT).await.unwrap();
        assert!(clean.text().contains(&named), "{}", clean.text());
    }

    /// The unmarked proof covers the agent's whole life, not its current state: a tree made
    /// while it worked goes though it is idle now; one from before its spawn stays.
    #[test]
    fn an_up_agents_unmarked_extra_is_proven_from_its_spawns_landing() {
        let f = fx();
        let agent = "agent:h/s/dv-1";
        let tick = || std::thread::sleep(Duration::from_millis(50));
        let before = extra_tree(&f, "dv-1-before");
        tick();
        let landed = chrono::Utc::now();
        tick();
        let during = extra_tree(&f, "dv-1-during");
        tick();
        let mut s = knows(agent);
        let sp: crate::state::Spawn = serde_json::from_value(serde_json::json!({
            "request": {"name": "dv-1", "agent": agent, "host": "h", "session": "s",
                "repo": "o/r", "branch": "b", "profile": "p", "brief": "x", "why": "t"},
            "by": "x", "project": "p", "since": landed,
            "result": {"agent": agent, "ok": true, "worktree": f.wt()}
        }))
        .unwrap();
        s.spawns.insert("a".into(), sp);
        s.agents.insert(
            agent.into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: crate::event::AgentState::Idle,
                since: chrono::Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let got = extras(&s, std::slice::from_ref(&f.co), f.wt(), agent);
        assert_eq!(got.take, std::slice::from_ref(&during), "{got:?}");
        assert!(
            got.kept.len() == 1 && got.kept[0].starts_with(before.to_str().unwrap()),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn a_decision_covers_a_dirty_extra_tree_it_was_shown() {
        for decide in [Decide::Delete, Decide::Stash, Decide::Keep] {
            let f = fx();
            with_origin(&f);
            f.dirty();
            let check = extra_tree(&f, "dv-1-check");
            std::fs::write(check.join("new.txt"), "work\n").unwrap();
            let trees = [check.clone()];
            let mut plan = no_hook(&f);
            plan.extra = &trees;
            let Outcome::Refused(why) = guarded(&plan, f.wt(), None, WAIT).await.unwrap().0 else {
                panic!("dirt stops it")
            };
            assert!(
                why.contains(f.wt()) && why.contains(&check.display().to_string()),
                "both trees' dirt in one refusal: {why}"
            );
            let (outcome, clean) = guarded(&plan, f.wt(), Some(decide), WAIT).await.unwrap();
            match decide {
                Decide::Keep => {
                    assert_eq!(outcome, Outcome::Kept);
                    assert!(check.join("new.txt").exists());
                }
                Decide::Delete => {
                    assert_eq!(outcome, Outcome::Retired);
                    assert!(!check.exists() && !listed(&f, &check), "{clean:?}");
                }
                Decide::Stash | Decide::Save | Decide::Sweep => {
                    assert!(matches!(outcome, Outcome::Stashed(_)), "{outcome:?}");
                    assert!(!check.exists(), "{clean:?}");
                    let patch = std::fs::read_dir(&f.patches)
                        .unwrap()
                        .flatten()
                        .find(|e| e.file_name().to_string_lossy().starts_with("dv-1-check"))
                        .expect("the extra tree's patch");
                    let text = std::fs::read_to_string(patch.path()).unwrap();
                    assert!(text.contains("new.txt"), "{text}");
                    assert!(
                        clean.text().contains(&format!(
                            "{} (changes stashed in {})",
                            check.display(),
                            patch.path().display()
                        )),
                        "{}",
                        clean.text()
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn an_extra_tree_that_is_also_a_cache_dir_goes_once_as_a_worktree() {
        let f = fx();
        with_origin(&f);
        let gates = extra_tree(&f, "cache/dv-1-gates");
        let trees = [gates.clone()];
        let mut plan = no_hook(&f);
        plan.extra = &trees;
        plan.cache = &trees;
        let (_, clean) = guarded(&plan, f.wt(), None, WAIT).await.unwrap();
        assert!(!gates.exists() && !listed(&f, &gates));
        assert!(clean.cache_notes.is_empty(), "{clean:?}");
        assert_eq!(clean.extra_taken, [gates.display().to_string()]);
    }

    #[tokio::test]
    async fn a_retire_reports_the_disk_the_tree_freed() {
        let f = fx();
        let (outcome, clean) = guarded(&no_hook(&f), f.wt(), None, WAIT).await.unwrap();
        assert_eq!(outcome, Outcome::Retired);
        assert!(clean.freed.is_some_and(|b| b > 0), "{clean:?}");
        assert_eq!(
            clean.text(),
            format!(
                "freed {} unshared measured={}",
                crate::scan::bytes(clean.freed.unwrap()),
                clean.measured
            )
        );
    }

    /// #1343: a `retire` hook that answers success and leaves the tree frees nothing.
    #[tokio::test]
    async fn a_tree_the_hook_leaves_is_named_and_not_counted_as_freed() {
        let f = fx_hook("exit 0");
        let (outcome, clean) = guarded(&f.plan(), f.wt(), None, WAIT).await.unwrap();
        assert_eq!(outcome, Outcome::Retired);
        assert!(f.wt.exists());
        assert_eq!(clean.freed, None, "{clean:?}");
        let want = format!("tree still on disk after its removal: {} (", f.wt());
        assert!(clean.text().starts_with(&want), "{}", clean.text());
        assert!(!clean.text().contains("freed"), "{}", clean.text());
    }

    /// #1563: the shipped wait for a closed pane's processes.
    #[test]
    fn a_retire_gives_a_closed_panes_processes_five_seconds() {
        assert_eq!(LINGER, Duration::from_secs(5));
    }

    #[tokio::test]
    async fn a_retire_stops_the_agents_own_leftover_process_and_reports_it() {
        let f = fx();
        // The leftover a timed-out tool call used to leave: a process rooted in the tree,
        // reparented to init — nobody's agent, nobody's pane, not the caller's tree. The
        // subshell's own stdio must close too: bash does not exec `a && b &`'s last command,
        // so an unwrapped job would hold this stdout open for the whole sleep.
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "(cd {} && exec sleep 60) </dev/null >/dev/null 2>&1 & echo $!",
                f.wt.display()
            ))
            .output()
            .unwrap();
        let stray: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        let t = std::time::Instant::now();
        let (outcome, clean) = guarded(&no_hook(&f), f.wt(), None, WAIT).await.unwrap();
        assert!(t.elapsed() >= LINGER, "stopped before the wait was over");
        assert_eq!(outcome, Outcome::Retired);
        assert!(!f.wt.exists());
        assert!(clean.stopped.contains(&stray.to_string()), "{clean:?}");
        crate::wait_gone(stray.try_into().unwrap());
    }

    /// The retire's stop honors the protection proof it is handed: another agent's live keep
    /// is no leftover the retiring agent may take, so the stop refuses before any signal.
    #[tokio::test]
    async fn a_retire_never_stops_a_leftover_another_agents_keep_covers() {
        // Nothing here leaves the tree: the retire waits the whole bound.
        SHORT_LINGER.set(Some(Duration::from_secs(2)));
        let f = fx();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "(cd {} && exec sleep 60) </dev/null >/dev/null 2>&1 & echo $!",
                f.wt.display()
            ))
            .output()
            .unwrap();
        let stray: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        let mut started = None;
        for _ in 0..50 {
            let procs = crate::scan::Procs::read();
            if procs
                .0
                .get(&stray)
                .is_some_and(|p| crate::scan::reparented(&procs, stray) && p.started.is_some())
            {
                started = procs.0.get(&stray).and_then(|p| p.started);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let started = started.expect("the leftover is reparented in the process table");
        let now = chrono::Utc::now();
        let mut state = crate::state::State::default();
        state.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: stray,
            agent: "agent:h/s/other".into(),
            by: "agent:h/s/other".into(),
            why: "review server".into(),
            until: Some(now + chrono::Duration::hours(1)),
            started,
            cwd: Some(f.wt().into()),
            since: started,
        });
        let mut plan = no_hook(&f);
        plan.protect = Some(protect_for(&state, "h", Some("agent:h/s/retiring")));
        let (outcome, clean) = guarded(&plan, f.wt(), None, WAIT).await.unwrap();
        assert!(
            matches!(outcome, Outcome::Refused(_)),
            "a covered process refuses the retire: {outcome:?}"
        );
        assert!(clean.stopped.is_empty(), "{clean:?}");
        assert!(
            crate::scan::alive(stray),
            "the other agent's covered process was never signalled"
        );
        // cleanup: the test's own leftover, no longer protected here.
        unsafe { libc::kill(stray as i32, libc::SIGKILL) };
    }

    #[tokio::test]
    async fn a_retire_by_worktree_path_removes_a_tree_no_spawn_record_knows() {
        let f = fx();
        f.mark("agent:h/s/t-1");
        let s = crate::state::State::default();
        let done = run_path(&PathArgs {
            state: &s,
            wt: f.wt(),
            host: "h",
            decide: None,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: false,
            given_up: None,
            persons_yes: false,
            prs: &|_| vec![],
        })
        .await;
        assert!(done.ok, "{}", done.text);
        assert!(done.text.contains("retired"), "{}", done.text);
        assert!(!f.wt.exists());
    }

    /// An up agent on host `h` with pane `p1` whose first cwd is `cwd`.
    pub(super) fn up_in(id: &str, cwd: &str) -> crate::state::State {
        let mut s = crate::state::State::default();
        add_up(&mut s, id, cwd);
        s.first_cwd.insert(id.into(), cwd.into());
        s
    }

    /// `id` up on host `h` in pane `p1`, its process reporting `cwd`.
    fn add_up(s: &mut crate::state::State, id: &str, cwd: &str) {
        s.agents.insert(
            id.into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: Some("p1".into()),
                state: crate::event::AgentState::Idle,
                since: chrono::Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: Some(crate::state::Usage {
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some(cwd.into()),
                    ts: chrono::Utc::now(),
                    behind: None,
                }),
            },
        );
    }

    type Calls = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    /// A herdr that answers every call with `reply` and records the methods.
    fn herdr_replying(dir: &Path, reply: &'static str) -> (Mux, Calls) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let sock = dir.join("herdr.sock");
        let l = tokio::net::UnixListener::bind(&sock).unwrap();
        let calls = Calls::default();
        let log = calls.clone();
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                let (rd, mut wr) = c.into_split();
                let mut lines = BufReader::new(rd).lines();
                if let Ok(Some(line)) = lines.next_line().await {
                    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                    log.lock()
                        .unwrap()
                        .push(v["method"].as_str().unwrap().to_string());
                    let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
                }
            }
        });
        (Mux::herdr(sock), calls)
    }

    /// An `agent.get` that names `t-1`, the agent these tests retire.
    pub(super) const NAMES_T1: &str =
        r#"{"id":"fleet","result":{"agent":{"name":"t-1","workspace_id":"w1"}}}"#;

    /// A herdr that answers every call ok, with `t-1` in whatever pane is asked about.
    pub(super) fn herdr(dir: &Path) -> (Mux, Calls) {
        herdr_script(dir, &[("agent.get", NAMES_T1)])
    }

    /// A herdr that names the agent of each pane by `holders`, in workspace `w9`, and logs each call with its
    /// pane.
    fn herdr_holders(dir: &Path, holders: &'static [(&str, &str)]) -> (Mux, Calls) {
        herdr_showing(dir, holders, None)
    }

    /// `herdr_holders` where every pane shows `screen`.
    fn herdr_showing(
        dir: &Path,
        holders: &'static [(&str, &str)],
        screen: Option<String>,
    ) -> (Mux, Calls) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let sock = dir.join("holders.sock");
        let _ = std::fs::remove_file(&sock);
        let l = tokio::net::UnixListener::bind(&sock).unwrap();
        let calls = Calls::default();
        let log = calls.clone();
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                let (rd, mut wr) = c.into_split();
                let mut lines = BufReader::new(rd).lines();
                let Ok(Some(line)) = lines.next_line().await else {
                    continue;
                };
                let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                let m = v["method"].as_str().unwrap().to_string();
                let params = &v["params"];
                let pane = (params["target"].as_str()).or(params["pane_id"].as_str());
                let mut result = serde_json::json!({});
                if m == "agent.get" {
                    let name = holders
                        .iter()
                        .find(|(p, _)| pane == Some(*p))
                        .map(|(_, n)| *n);
                    result = serde_json::json!({ "agent": {
                        "name": name, "pane_id": pane, "workspace_id": "w9" } });
                }
                if m == "agent.read" {
                    result = serde_json::json!({ "read": { "text": screen } });
                }
                let call = format!("{m} {}", pane.unwrap_or_default());
                log.lock().unwrap().push(call.trim().to_string());
                let reply = serde_json::json!({ "id": "fleet", "result": result });
                let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
            }
        });
        (Mux::herdr(sock), calls)
    }

    /// #2851: the multiplexer restarted, gave the pane id of `t-1`'s spawn answer to another
    /// agent, and `t-1` came back elsewhere.
    #[tokio::test]
    async fn a_retire_closes_an_up_agents_pane_only_when_the_multiplexer_names_it_there() {
        const TAKEN: &[(&str, &str)] = &[("p1", "x-9"), ("p2", "t-1")];
        let id = "agent:h/s/t-1";
        // Every road of `try_here`: its own tree, in place, and a tree already gone; a person's
        // ask and the host's own rule.
        for (in_place, gone, rule) in [
            (false, false, false),
            (false, false, true),
            (true, false, false),
            (true, false, true),
            (false, true, false),
            (false, true, true),
        ] {
            // Where presence says the agent is, and the pane that may be closed.
            for (seen, closed) in [
                (Some("p2"), Some("p2")),
                (Some("p1"), None),
                // Presence names no pane: the spawn's is asked, and holds another agent.
                (None, None),
            ] {
                let case = format!("in_place {in_place} gone {gone} rule {rule} seen {seen:?}");
                let f = fx();
                let (mut s, mut sp) = no_hook_spawn(&f);
                sp.request.in_place = in_place;
                s.spawns.insert("e1".into(), sp.clone());
                let mut up = s.agents.get(id).unwrap().clone();
                up.pane = seen.map(str::to_string);
                s.agents.insert(id.into(), up);
                if gone {
                    sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
                }
                let (sock, calls) = herdr_holders(f.co.parent().unwrap(), TAKEN);
                let nothing = || None;
                let mut here = here_with(&f, &s, &sp, sock, &nothing);
                here.rule = rule;
                let d = run_here(&here).await;
                let mut got = calls.lock().unwrap().clone();
                got.retain(|c| c.starts_with("pane.close"));
                let want = closed.map(|p| format!("pane.close {p}"));
                assert_eq!(got, Vec::from_iter(want), "{case}: {}", d.text);
                assert_eq!(d.ok, closed.is_some(), "{case}: {}", d.text);
                if closed.is_none() {
                    assert!(d.text.contains("holds x-9 now"), "{case}: {}", d.text);
                    assert_eq!(f.wt.exists(), !gone, "{case}: nothing removed");
                }
            }
        }
    }

    /// The other half: with no pane in presence, the spawn's is closed when it holds the agent.
    #[tokio::test]
    async fn a_retire_closes_the_spawns_pane_where_presence_has_none_and_it_holds_the_agent() {
        let f = fx();
        let (mut s, sp) = no_hook_spawn(&f);
        let mut up = s.agents.get("agent:h/s/t-1").unwrap().clone();
        up.pane = None;
        s.agents.insert("agent:h/s/t-1".into(), up);
        let (sock, calls) = herdr_holders(f.co.parent().unwrap(), &[("p1", "t-1")]);
        let d = run_here(&here_with(&f, &s, &sp, sock, &|| None)).await;
        assert!(d.ok, "{}", d.text);
        assert_eq!(*calls.lock().unwrap(), ["agent.get p1", "pane.close p1"]);
    }

    /// `herdr_replying` with a per-method script: each `replies` entry is the reply for one
    /// method; anything unlisted answers `{"id":"fleet","result":{}}`.
    fn herdr_script(dir: &Path, replies: &[(&'static str, &'static str)]) -> (Mux, Calls) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let sock = dir.join("herdr.sock");
        let l = tokio::net::UnixListener::bind(&sock).unwrap();
        let calls = Calls::default();
        let log = calls.clone();
        let replies: std::collections::HashMap<&'static str, &'static str> =
            replies.iter().copied().collect();
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                let (rd, mut wr) = c.into_split();
                let mut lines = BufReader::new(rd).lines();
                if let Ok(Some(line)) = lines.next_line().await {
                    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                    let m = v["method"].as_str().unwrap().to_string();
                    log.lock().unwrap().push(m.clone());
                    let reply = replies
                        .get(m.as_str())
                        .copied()
                        .unwrap_or(r#"{"id":"fleet","result":{}}"#);
                    let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
                }
            }
        });
        (Mux::herdr(sock), calls)
    }

    /// `run_unrecorded` of `name` in `s`, against `f`'s tree, with no `--replace-lead`.
    async fn retire_unrecorded(f: &Fx, s: &crate::state::State, name: &str, sock: &Mux) -> Done {
        let u = unrecorded(s, name, "h")
            .unwrap()
            .expect("the marked first cwd proves the tree");
        run_unrecorded(
            &u,
            &PathArgs {
                state: s,
                wt: u.tree.as_deref().unwrap_or_default(),
                host: "h",
                decide: None,
                machine: None,
                data_dir: f.co.parent().unwrap(),
                rule: false,
                given_up: None,
                persons_yes: false,
                prs: &|_| vec![],
            },
            Some(sock),
        )
        .await
    }

    #[tokio::test]
    async fn a_retire_by_name_whose_spawn_record_expired_closes_the_pane_and_retires_the_marked_first_cwd()
     {
        // #390: the record aged out, the pane is live, the first cwd is a tree the fleet made
        // and the agent's own process stands in it — its own claim does not refuse it.
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let s = up_in(id, f.wt());
        assert_eq!(unrecorded(&s, "t-1", "h").unwrap().unwrap().agent, id);
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let done = retire_unrecorded(&f, &s, "t-1", &sock).await;
        assert!(done.ok, "{}", done.text);
        assert!(done.text.contains("retired"), "{}", done.text);
        assert!(!f.wt.exists());
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
    }

    #[tokio::test]
    async fn an_unrecorded_retire_leaves_a_tree_another_up_agent_stands_in() {
        // #903: the pane closes and the agent is down — the holder's tree is left, named
        // with the order that removes it.
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let mut s = up_in(id, f.wt());
        add_up(&mut s, "agent:h/s/other", f.wt());
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let done = retire_unrecorded(&f, &s, "t-1", &sock).await;
        assert_eq!(done.outcome, RetireOutcome::Retired, "{}", done.text);
        assert!(done.text.contains("pane closed"), "{}", done.text);
        assert!(done.text.contains("agent:h/s/other"), "{}", done.text);
        assert!(
            done.text.contains("retire agent:h/s/other first"),
            "{}",
            done.text
        );
        assert!(f.wt.exists());
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
    }

    #[tokio::test]
    async fn an_unrecorded_agent_with_a_new_secret_keeps_its_pane_and_tree() {
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        std::fs::write(f.wt.join("my.key"), "x").unwrap();
        let s = up_in(id, f.wt());
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let done = retire_unrecorded(&f, &s, id, &sock).await;
        assert!(!done.ok, "{}", done.text);
        assert!(f.wt.exists());
        assert!(
            calls.lock().unwrap().is_empty(),
            "a refusal leaves the agent up"
        );
    }

    /// #903: an up agent whose presence records no tree at all still retires — the pane
    /// closes, the agent is down, and the answer says nothing was left but that.
    #[tokio::test]
    async fn an_unrecorded_agent_with_no_recorded_tree_retires_its_pane_only() {
        let f = fx();
        let id = "agent:h/s/t-1";
        let mut s = crate::state::State::default();
        add_up(&mut s, id, "/");
        let u = unrecorded(&s, id, "h").unwrap().unwrap();
        assert!(u.tree.is_none(), "{u:?}");
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let done = run_unrecorded(
            &u,
            &PathArgs {
                state: &s,
                wt: "",
                host: "h",
                decide: None,
                machine: None,
                data_dir: f.co.parent().unwrap(),
                rule: false,
                given_up: None,
                persons_yes: false,
                prs: &|_| vec![],
            },
            Some(&sock),
        )
        .await;
        assert_eq!(done.outcome, RetireOutcome::Retired, "{}", done.text);
        assert!(done.text.contains("pane closed"), "{}", done.text);
        assert!(
            done.text.contains("no worktree is recorded for it"),
            "{}",
            done.text
        );
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
    }

    /// #903: a tree the fleet cannot prove it made is left — but the pane still closes and
    /// the answer names what stayed.
    #[tokio::test]
    async fn an_unrecorded_retire_leaves_a_tree_the_fleet_cannot_prove_it_made() {
        let f = fx();
        let id = "agent:h/s/t-1";
        // No marker, no spawn record and no fleet record names the first cwd's tree.
        let s = up_in(id, f.wt());
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let done = retire_unrecorded(&f, &s, "t-1", &sock).await;
        assert_eq!(done.outcome, RetireOutcome::Retired, "{}", done.text);
        assert!(done.text.contains("pane closed"), "{}", done.text);
        assert!(
            done.text.contains("no worktree the fleet made"),
            "{}",
            done.text
        );
        assert!(f.wt.exists(), "the tree is left");
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
    }

    /// #903: the scan's `worktree.state` is fleet-made proof when its head is a sha a fleet
    /// PR ended on; a head no fleet PR ended on is none.
    #[tokio::test]
    async fn a_worktree_record_headed_at_a_fleet_prs_end_proves_the_fleet_made_it() {
        for (ended, ok) in [(true, true), (false, false)] {
            let f = fx();
            sh(
                &f.co,
                &["remote", "add", "origin", "https://github.com/o/r"],
            );
            let head = git(&f.wt, &["rev-parse", "HEAD"]).unwrap();
            let head = head.trim().to_string();
            let now = chrono::Utc::now();
            let mut s = crate::state::State::default();
            s.worktrees.insert(
                format!("h:{}", f.wt()),
                crate::state::Worktree {
                    state: crate::event::WorktreeState {
                        host: "h".into(),
                        path: f.wt().into(),
                        repo: f.co.to_string_lossy().into_owned(),
                        branch: Some("feat".into()),
                        head: head.clone(),
                        unpushed: 0,
                        dirty: 0,
                        dirty_submodules: 0,
                        files: Vec::new(),
                        last_commit: now,
                        in_main: false,
                        herdr: true,
                    },
                    since: now,
                    orphaned: None,
                },
            );
            s.prs.insert(
                "o/r#7".into(),
                crate::pr_lifecycle::PrLifecycle::Ended(crate::pr_lifecycle::PrEnded {
                    sha: if ended { head.clone() } else { "f".repeat(40) },
                    commit: None,
                    skip_review: None,
                    recorded_reviews: Vec::new(),
                    closed: false,
                    at: now,
                    ready_by: None,
                    lead: None,
                    merged_by: None,
                    late: Vec::new(),
                }),
            );
            assert_eq!(
                attributed(&s, "h", &crate::scan::real(f.wt()), &|_| {
                    vec![crate::worktree::Pr {
                        branch: "feat".into(),
                        state: "MERGED".into(),
                        tip: head.clone(),
                        number: 7,
                    }]
                })
                .record
                .is_some(),
                ended
            );
            let done = run_path(&PathArgs {
                state: &s,
                wt: f.wt(),
                host: "h",
                decide: None,
                machine: None,
                data_dir: f.co.parent().unwrap(),
                rule: false,
                given_up: None,
                persons_yes: false,
                prs: &|_| {
                    vec![crate::worktree::Pr {
                        branch: "feat".into(),
                        state: "MERGED".into(),
                        tip: head.clone(),
                        number: 7,
                    }]
                },
            })
            .await;
            assert_eq!(done.ok, ok, "{}", done.text);
            assert_eq!(f.wt.exists(), !ok);
        }
    }

    /// #903 review: the record proves a fleet-made tree only under herdr's worktree dir, off
    /// the main checkout, on the branch and head the ended PR was for — its merge commit
    /// matches nothing — and never for a tree a spawn was GIVEN (`--worktree` borrows it).
    #[test]
    fn a_worktree_record_proves_a_fleet_tree_only_on_the_prs_own_branch_and_head() {
        let f = fx();
        sh(
            &f.co,
            &["remote", "add", "origin", "https://github.com/o/r"],
        );
        let head = git(&f.wt, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let merge = "m".repeat(40);
        let now = chrono::Utc::now();
        let record = |path: &str, branch: &str, head: &str, herdr: bool| crate::state::Worktree {
            state: crate::event::WorktreeState {
                host: "h".into(),
                path: path.into(),
                repo: f.co.to_string_lossy().into_owned(),
                branch: Some(branch.into()),
                head: head.into(),
                unpushed: 0,
                dirty: 0,
                dirty_submodules: 0,
                files: Vec::new(),
                last_commit: now,
                in_main: false,
                herdr,
            },
            since: now,
            orphaned: None,
        };
        let ended = |sha: &str, commit: Option<&str>| {
            crate::pr_lifecycle::PrLifecycle::Ended(crate::pr_lifecycle::PrEnded {
                sha: sha.into(),
                commit: commit.map(Into::into),
                skip_review: None,
                recorded_reviews: Vec::new(),
                closed: false,
                at: now,
                ready_by: None,
                lead: None,
                merged_by: None,
                late: Vec::new(),
            })
        };
        let wt = crate::scan::real(f.wt());
        let key = |path: &str| format!("h:{path}");
        // `prs` answers the ended PR's own head branch `feat` at its head, as `gh` would —
        // `gh pr checkout` names the local branch after the PR's `headRefName` (#903).
        let gh = |_: &str| {
            vec![crate::worktree::Pr {
                branch: "feat".into(),
                state: "MERGED".into(),
                tip: head.clone(),
                number: 7,
            }]
        };
        let att = |s: &crate::state::State| attributed(s, "h", &wt, &gh).record.is_some();
        // A: the operator's own linked tree — not under herdr's dir — sitting at the tip a
        // fleet merge just landed on. The ended PR's merge commit is no proof.
        let mut s = crate::state::State::default();
        s.worktrees
            .insert(key(&wt), record(&wt, "main", &merge, false));
        s.prs.insert("o/r#7".into(), ended(&head, Some(&merge)));
        assert!(
            !att(&s),
            "a fleet merge's commit on a stranger's tree is no proof"
        );
        // B: a `gh pr checkout` tree — under herdr's dir, at the PR's head, and on the
        // branch gh named after the PR's `headRefName`. It reads exactly like the fleet's
        // own and is proven: the accepted residual, named in PROTOCOL (#903).
        let mut s = crate::state::State::default();
        s.worktrees
            .insert(key(&wt), record(&wt, "feat", &head, true));
        s.prs.insert("o/r#7".into(), ended(&head, None));
        assert!(
            att(&s),
            "a `gh pr checkout` tree on the PR's own branch is indistinguishable — the accepted residual"
        );
        // A checkout on any other branch — renamed, or a hand-picked name — is no proof.
        let mut s = crate::state::State::default();
        s.worktrees
            .insert(key(&wt), record(&wt, "pr-7", &head, true));
        s.prs.insert("o/r#7".into(), ended(&head, None));
        assert!(!att(&s), "another branch's name is no proof");
        // A detached HEAD has no branch to match — `gh` not answering proves nothing either.
        let mut s = crate::state::State::default();
        let mut detached = record(&wt, "feat", &head, true);
        detached.state.branch = None;
        s.worktrees.insert(key(&wt), detached);
        s.prs.insert("o/r#7".into(), ended(&head, None));
        assert!(!att(&s), "a detached tree carries no branch proof");
        let mut s = crate::state::State::default();
        s.worktrees
            .insert(key(&wt), record(&wt, "feat", &head, true));
        s.prs.insert("o/r#7".into(), ended(&head, None));
        assert!(
            !attributed(&s, "h", &wt, &|_| vec![]).record.is_some(),
            "gh not answering is no proof"
        );
        // The original hole as a single case: a detached tree with `gh` silent — two
        // non-proofs do not add up to one.
        let mut s = crate::state::State::default();
        let mut detached = record(&wt, "feat", &head, true);
        detached.state.branch = None;
        s.worktrees.insert(key(&wt), detached);
        s.prs.insert("o/r#7".into(), ended(&head, None));
        assert!(
            !attributed(&s, "h", &wt, &|_| vec![]).record.is_some(),
            "a detached tree with gh silent proves nothing"
        );
        // An empty branch string is no branch to match either.
        let mut s = crate::state::State::default();
        let mut empty = record(&wt, "feat", &head, true);
        empty.state.branch = Some(String::new());
        s.worktrees.insert(key(&wt), empty);
        s.prs.insert("o/r#7".into(), ended(&head, None));
        assert!(!att(&s), "an empty branch is no proof");
        // The main checkout itself: the repo's own path is never a tree it made.
        let co = crate::scan::real(&f.co.to_string_lossy());
        let mut s = crate::state::State::default();
        s.worktrees
            .insert(key(&co), record(&co, "feat", &head, true));
        s.prs.insert("o/r#7".into(), ended(&head, None));
        let att_co = attributed(&s, "h", &co, &gh);
        assert!(
            att_co.record.is_none(),
            "the main checkout is never fleet-made"
        );
        // The PR's own branch and head, under herdr's dir: proven.
        let mut s = crate::state::State::default();
        s.worktrees
            .insert(key(&wt), record(&wt, "feat", &head, true));
        s.prs.insert("o/r#7".into(), ended(&head, None));
        assert!(att(&s), "control: the fleet's own tree");
        // A spawn GIVEN the tree borrowed it — the records may say what they say.
        let req: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "t-9", "agent": "agent:h/s/t-9", "host": "h", "session": "s",
            "repo": "o/r", "branch": "feat", "profile": "p", "brief": "x", "why": "t",
            "worktree": wt,
        }))
        .unwrap();
        s.spawns.insert(
            "e9".into(),
            crate::state::Spawn::requested(req, "agent:h/s/me".into(), "p".into(), now),
        );
        assert!(!att(&s), "a tree handed to a spawn is borrowed, never made");
        // The spawn record pruned a day later: `State.given` still refuses the proof —
        // a borrowed tree never turns fleet-made (#903).
        s.given.insert(("h".into(), wt.clone()));
        s.spawns.clear();
        assert!(
            !att(&s),
            "the record gone, `given` still holds the tree borrowed"
        );
    }

    /// #242: a herdr tree that predates the marker, with nothing unsaved and every commit in
    /// the default branch, is doctor's "remove it": `clean_in_main` — read only by the
    /// explicit `retire --worktree`, never `record`, which the host's sweep trusts.
    #[test]
    fn a_clean_herdr_tree_all_in_main_is_clean_in_main_not_attributed() {
        let f = fx();
        let wt = crate::scan::real(f.wt());
        let now = chrono::Utc::now();
        let rec = |in_main: bool, unpushed: u32, dirty: u32, herdr: bool| crate::state::Worktree {
            state: crate::event::WorktreeState {
                host: "h".into(),
                path: wt.clone(),
                repo: f.co.to_string_lossy().into_owned(),
                branch: Some("old".into()),
                head: "a".repeat(40),
                unpushed,
                dirty,
                dirty_submodules: 0,
                files: Vec::new(),
                last_commit: now,
                in_main,
                herdr,
            },
            since: now,
            orphaned: None,
        };
        let att = |w| {
            let mut s = crate::state::State::default();
            s.worktrees.insert(format!("h:{wt}"), w);
            let a = attributed(&s, "h", &wt, &|_| vec![]);
            assert!(a.record.is_none(), "never a maker proof");
            a.clean_in_main
        };
        assert!(att(rec(true, 0, 0, true)));
        assert!(!att(rec(false, 0, 0, true)), "commits not in main");
        assert!(!att(rec(true, 1, 0, true)), "unpushed");
        assert!(!att(rec(true, 0, 1, true)), "dirty");
        assert!(!att(rec(true, 0, 0, false)), "not under herdr's dir");
    }

    /// #903 review: a pane counts as a holder only when its recorded cwd sits inside the
    /// tree — one in an enclosing directory would hold every tree on the host.
    #[test]
    fn a_pane_is_a_holder_only_inside_the_tree() {
        let f = fx();
        let wt = crate::scan::real(f.wt());
        let mut s = crate::state::State::default();
        let root = f.wt.parent().unwrap().to_string_lossy().into_owned();
        add_up(&mut s, "agent:h/s/outer", &root);
        s.first_cwd.insert("agent:h/s/outer".into(), root);
        let sub = f.wt.join("sub");
        std::fs::create_dir(&sub).unwrap();
        add_up(&mut s, "agent:h/s/inner", &sub.to_string_lossy());
        let att = attributed(&s, "h", &wt, &|_| vec![]);
        assert_eq!(att.holders, ["agent:h/s/inner"]);
    }

    /// #903 review: a rule's ask (`retire.requested.rule`, here `idle.task_ended`) closes a
    /// pane only over work proven finished — the tree it leaves must read as a worktree, be
    /// clean, and hold no commit no remote has. A person's `retire <agent>` still closes it.
    #[tokio::test]
    async fn a_rule_driven_retire_never_closes_a_pane_over_live_work() {
        let id = "agent:h/s/t-1";
        fn path<'a>(f: &'a Fx, s: &'a crate::state::State, rule: bool) -> PathArgs<'a> {
            PathArgs {
                state: s,
                wt: f.wt(),
                host: "h",
                decide: None,
                machine: None,
                data_dir: f.co.parent().unwrap(),
                rule,
                given_up: None,
                persons_yes: false,
                prs: &|_| vec![],
            }
        }
        // The tree is nobody's the fleet made: the leave reason is "no worktree the fleet
        // made" and the rule then judges the tree it leaves.
        // Dirty: refused — the pane stays and the tree stays.
        {
            let f = fx();
            let mut s = up_in(id, f.wt());
            unstoppable(&mut s, id);
            let head = git(&f.wt, &["rev-parse", "HEAD"]).unwrap();
            sh(
                &f.co,
                &["update-ref", "refs/remotes/origin/feat", head.trim()],
            );
            sh(
                &f.co,
                &["update-ref", "refs/remotes/origin/main", head.trim()],
            );
            f.dirty();
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let u = unrecorded(&s, id, "h").unwrap().unwrap();
            let d = run_unrecorded(&u, &path(&f, &s, true), Some(&sock)).await;
            assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
            assert!(d.text.contains("uncommitted"), "{}", d.text);
            assert!(calls.lock().unwrap().is_empty(), "the pane stayed up");
            assert!(f.wt.exists());
        }
        // Unpushed: HEAD sits on no remote — refused, the pane stays.
        {
            let f = fx();
            let mut s = up_in(id, f.wt());
            unstoppable(&mut s, id);
            std::fs::write(f.wt.join("new.txt"), "committed, pushed nowhere\n").unwrap();
            sh(&f.wt, &["add", "new.txt"]);
            sh(&f.wt, &["commit", "-qm", "work"]);
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let u = unrecorded(&s, id, "h").unwrap().unwrap();
            let d = run_unrecorded(&u, &path(&f, &s, true), Some(&sock)).await;
            assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
            assert!(d.text.contains("on no remote"), "{}", d.text);
            assert!(calls.lock().unwrap().is_empty(), "the pane stayed up");
            assert!(f.wt.exists());
        }
        // Clean and pushed — remote refs name the tree's head: the pane closes and the
        // foreign tree is left.
        {
            let f = fx();
            let mut s = up_in(id, f.wt());
            unstoppable(&mut s, id);
            let head = git(&f.wt, &["rev-parse", "HEAD"]).unwrap();
            let head = head.trim().to_string();
            sh(&f.co, &["update-ref", "refs/remotes/origin/feat", &head]);
            sh(&f.co, &["update-ref", "refs/remotes/origin/main", &head]);
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let u = unrecorded(&s, id, "h").unwrap().unwrap();
            let d = run_unrecorded(&u, &path(&f, &s, true), Some(&sock)).await;
            assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
            assert_eq!(
                *calls.lock().unwrap(),
                ["agent.get", "pane.close"],
                "{calls:?}"
            );
            assert!(f.wt.exists(), "the foreign tree is left, not removed");
        }
        // A person's ask over the same dirty tree still closes the pane.
        {
            let f = fx();
            let mut s = up_in(id, f.wt());
            unstoppable(&mut s, id);
            f.dirty();
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let u = unrecorded(&s, id, "h").unwrap().unwrap();
            let d = run_unrecorded(&u, &path(&f, &s, false), Some(&sock)).await;
            assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
            assert_eq!(
                *calls.lock().unwrap(),
                ["agent.get", "pane.close"],
                "{calls:?}"
            );
        }
    }

    /// #903 review: a tree handed to a spawn (`--worktree`) is the operator's, never the
    /// fleet's — a rule's retire leaves it and closes the pane over it only when it reads
    /// clean and pushed.
    #[tokio::test]
    async fn a_rule_driven_retire_leaves_a_given_tree_and_judges_its_work() {
        let id = "agent:h/s/t-1";
        let given = |f: &Fx| {
            let mut s = up_in(id, f.wt());
            unstoppable(&mut s, id);
            let req: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": "t-1", "agent": id, "host": "h", "session": "s", "repo": "o/r",
                "branch": "feat", "profile": "p", "brief": "x", "why": "t",
                "worktree": f.wt(),
            }))
            .unwrap();
            let sp = crate::state::Spawn::requested(
                req,
                "agent:h/s/me".into(),
                "p".into(),
                chrono::Utc::now(),
            )
            .with_answer_for_test(
                Some(crate::event::SpawnResult {
                    branch: None,
                    agent: id.into(),
                    ok: true,
                    pane: Some("p1".into()),
                    worktree: Some(f.wt().into()),
                    error: None,
                    model: None,
                }),
                None,
            );
            s.spawns.insert("e1".into(), sp.clone());
            (s, sp)
        };
        fn here<'a>(
            f: &'a Fx,
            s: &'a crate::state::State,
            sp: &'a crate::state::Spawn,
            sock: Mux,
            rule: bool,
        ) -> Here<'a> {
            Here {
                state: s,
                sp,
                host: "h",
                decide: None,
                rule,
                replace_lead: None,
                machine: None,
                cwd_checkout: None,
                data_dir: f.co.parent().unwrap(),
                sock: Some(sock),
                recheck: None,
                names: None,
            }
        }
        // Dirty: the rule refuses — the pane and the operator's tree stay.
        {
            let f = fx();
            let (s, sp) = given(&f);
            f.dirty();
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let d = run_here(&here(&f, &s, &sp, sock, true)).await;
            assert_eq!(d.outcome, RetireOutcome::Refused, "{}", d.text);
            assert!(calls.lock().unwrap().is_empty(), "the pane stayed up");
            assert!(f.wt.exists());
        }
        // Clean and pushed: the pane closes and the borrowed tree is left.
        {
            let f = fx();
            let (s, sp) = given(&f);
            let head = git(&f.wt, &["rev-parse", "HEAD"]).unwrap();
            let head = head.trim().to_string();
            sh(&f.co, &["update-ref", "refs/remotes/origin/feat", &head]);
            sh(&f.co, &["update-ref", "refs/remotes/origin/main", &head]);
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let d = run_here(&here(&f, &s, &sp, sock, true)).await;
            assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
            assert_eq!(
                *calls.lock().unwrap(),
                ["agent.get", "pane.close"],
                "{calls:?}"
            );
            assert!(f.wt.exists(), "the operator's tree is left");
        }
    }

    /// #903 review: a borrowed reviewer — one spawned into its author's tree — retires
    /// under a rule's ask with its pane closed even over the author's dirty tree: the
    /// tree is the author's to answer for, and a dirty author tree mid-fix must not keep
    /// the reviewer's pane up.
    #[tokio::test]
    async fn a_rule_driven_retire_closes_a_borrowed_reviewers_pane_over_a_dirty_author_tree() {
        let f = fx();
        let id = "agent:h/s/t-1-review";
        let mut s = up_in(id, f.wt());
        let req: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "t-1-review", "agent": id, "host": "h", "session": "s",
            "repo": "o/r", "branch": "feat", "profile": "p", "brief": "x",
            "why": "agent:h/s/t-1 READY o/r#1 at d34db33; has review = review",
            "worktree": f.wt(),
        }))
        .unwrap();
        let sp = crate::state::Spawn::requested(
            req,
            // `serve` writes a reviewer spawn as its host (#383): `borrowed` reads that.
            "host:h".into(),
            "p".into(),
            chrono::Utc::now(),
        )
        .with_answer_for_test(
            Some(crate::event::SpawnResult {
                branch: None,
                agent: id.into(),
                ok: true,
                pane: Some("p1".into()),
                worktree: Some(f.wt().into()),
                error: None,
                model: None,
            }),
            None,
        );
        assert!(
            crate::state::borrowed(&s, &sp),
            "the spawn reads borrowed for the test to mean anything"
        );
        s.spawns.insert("e1".into(), sp.clone());
        // The author's tree holds uncommitted work — mid-review fixes, say.
        f.dirty();
        let (sock, calls) = herdr_holders(f.co.parent().unwrap(), &[("p1", "t-1-review")]);
        let d = run_here(&Here {
            state: &s,
            sp: &sp,
            host: "h",
            decide: None,
            rule: true,
            replace_lead: None,
            machine: None,
            cwd_checkout: None,
            data_dir: f.co.parent().unwrap(),
            sock: Some(sock),
            recheck: None,
            names: None,
        })
        .await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(
            d.text.contains("reviewed in its author's tree"),
            "{}",
            d.text
        );
        assert_eq!(
            *calls.lock().unwrap(),
            ["agent.get p1", "pane.close p1"],
            "{calls:?}"
        );
        assert!(f.wt.exists(), "the author's tree is the author's");
    }

    /// #903 review: an agent with no spawn record and no fleet role only the fleet's own may
    /// ask to retire — the agent itself, its lead, or a root coordinator. A spawned agent's
    /// retire needs no such standing.
    #[test]
    fn an_unrecorded_agents_retire_needs_the_fleets_own_ask() {
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let s = up_in(id, f.wt());
        // A stranger's ask is refused at write time.
        let e = request(
            &s,
            "t-1",
            "h",
            How::default(),
            "fallback",
            "agent:h/s/other",
        )
        .unwrap_err();
        assert!(
            format!("{e:#}").contains("no spawn record or fleet role"),
            "{e:#}"
        );
        // The agent itself may ask, and so may a root coordinator.
        request(&s, "t-1", "h", How::default(), "fallback", id).unwrap();
        let mut s2 = s.clone();
        s2.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: crate::event::Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "agent:h/s/root".into(),
                since: chrono::Utc::now(),
            },
        );
        request(
            &s2,
            "t-1",
            "h",
            How::default(),
            "fallback",
            "agent:h/s/root",
        )
        .unwrap();
    }

    #[tokio::test]
    async fn an_unrecorded_pane_that_does_not_close_removes_nothing() {
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let s = up_in(id, f.wt());
        let (sock, calls) = herdr_replying(
            f.co.parent().unwrap(),
            r#"{"id":"fleet","error":"no such pane"}"#,
        );
        let done = retire_unrecorded(&f, &s, "t-1", &sock).await;
        assert!(!done.ok, "{}", done.text);
        assert!(
            done.text.contains("did not close; nothing removed"),
            "{}",
            done.text
        );
        assert!(f.wt.exists());
        assert_eq!(*calls.lock().unwrap(), ["agent.get"]);
        // No pane id at all: refused before any call.
        let mut s = s;
        s.agents.get_mut(id).unwrap().pane = None;
        std::fs::create_dir(f.co.join("other")).unwrap();
        let (sock, calls) = herdr(&f.co.join("other"));
        let done = retire_unrecorded(&f, &s, "t-1", &sock).await;
        assert!(done.text.contains("names no pane"), "{}", done.text);
        assert!(f.wt.exists());
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unrecorded_standing_lead_is_never_retired_by_name() {
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let mut s = up_in(id, f.wt());
        s.roles.insert(
            id.into(),
            crate::state::Role {
                level: crate::event::Level::DomainLead,
                lead: None,
                domain: None,
                by: id.into(),
                since: chrono::Utc::now(),
            },
        );
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let done = retire_unrecorded(&f, &s, "t-1", &sock).await;
        assert!(!done.ok);
        assert!(
            done.text
                .starts_with("standing lead; leads are not retired"),
            "{}",
            done.text
        );
        assert!(f.wt.exists());
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_retire_whose_record_proves_no_tree_falls_back_to_the_marked_first_cwd() {
        // The live answer in #390 was "no worktree to retire": the agent's record is a handoff
        // into the tree (`worktree` set), answered ok — it lists the tree as the agent's own,
        // but the spawn that made the tree aged out, so nothing proves the fleet made it.
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let mut s = up_in(id, f.wt());
        let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "t-1", "agent": id, "host": "h", "session": "s", "repo": "o/r",
            "branch": "feat", "profile": "p", "brief": "x", "why": "t", "worktree": f.wt()
        }))
        .unwrap();
        let sp = crate::state::Spawn::requested(
            request,
            "agent:h/s/me".into(),
            "p".into(),
            chrono::Utc::now(),
        )
        .with_answer_for_test(
            Some(crate::event::SpawnResult {
                branch: None,
                agent: id.into(),
                ok: true,
                pane: Some("p1".into()),
                worktree: Some(f.wt().into()),
                error: None,
                model: None,
            }),
            None,
        );
        s.spawns.insert("e1".into(), sp.clone());
        assert!(s.retire_target(id, "h").is_none());
        let here = |s, sock| Here {
            state: s,
            sp: &sp,
            host: "h",
            decide: None,
            replace_lead: None,
            machine: None,
            cwd_checkout: None,
            data_dir: f.co.parent().unwrap(),
            sock: Some(sock),
            recheck: None,
            names: None,
            rule: false,
        };
        // A new secret first: refused, the pane stays, and the lead gets the BLOCKED.
        std::fs::write(f.wt.join("my.key"), "x").unwrap();
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let d = run_here(&here(&s, sock.clone())).await;
        assert!(!d.ok, "{}", d.text);
        let b = d.blocked.expect("a refusal tells the lead");
        assert_eq!(
            (b.to.as_str(), b.kind.as_str()),
            ("agent:h/s/me", "BLOCKED")
        );
        assert!(calls.lock().unwrap().is_empty());
        std::fs::remove_file(f.wt.join("my.key")).unwrap();
        let d = run_here(&here(&s, sock)).await;
        assert!(d.ok, "{}", d.text);
        assert!(!f.wt.exists());
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
    }

    #[test]
    fn an_unrecorded_lookup_names_the_first_cwds_tree_and_proves_nothing() {
        // #903: the lookup only names the agent and the tree its first cwd sits in — marked
        // or not, another agent's marker or not; what the fleet may remove is `try_path`'s
        // proof, not this lookup's.
        let f = fx();
        let id = "agent:h/s/t-1";
        let tree = |s: &crate::state::State, host| {
            unrecorded(s, "t-1", host).unwrap().and_then(|u| u.tree)
        };
        // No marker: the tree is still the pane's.
        assert_eq!(tree(&up_in(id, f.wt()), "h").as_deref(), Some(f.wt()));
        // A marker for another agent changes nothing here.
        f.mark("agent:h/s/other");
        assert_eq!(tree(&up_in(id, f.wt()), "h").as_deref(), Some(f.wt()));
        // Another host's agent is not found here.
        f.mark(id);
        assert!(
            unrecorded(&up_in(id, f.wt()), "t-1", "elsewhere")
                .unwrap()
                .is_none()
        );
        // A first cwd inside the tree finds the tree's root.
        std::fs::create_dir(f.wt.join("sub")).unwrap();
        let u = unrecorded(&up_in(id, f.wt.join("sub").to_str().unwrap()), "t-1", "h")
            .unwrap()
            .unwrap();
        assert_eq!(u.tree.as_deref(), Some(f.wt()));
    }

    #[test]
    fn an_unrecorded_short_name_of_two_agents_wants_the_full_id() {
        let mut s = crate::state::State::default();
        add_up(&mut s, "agent:h/s1/t-1", "/nowhere");
        add_up(&mut s, "agent:h/s2/t-1", "/nowhere");
        let e = unrecorded(&s, "t-1", "h").unwrap_err();
        assert!(e.contains("use the full id"), "{e}");
        let u = unrecorded(&s, "agent:h/s1/t-1", "h").unwrap().unwrap();
        assert_eq!(u.agent, "agent:h/s1/t-1");
        assert_eq!(u.tree, None, "no first cwd names no tree");
    }

    /// #691: a retire by path counts no superseded incarnation as a holder — its leftover
    /// pane closes (identity-checked) before the tree goes — while the live current one
    /// still refuses.
    #[tokio::test]
    async fn a_retire_by_path_ignores_a_superseded_up_agent_but_not_the_current_one() {
        let f = fx();
        let (old, new) = ("agent:h/s/dv", "agent:h/s/t-1");
        f.mark(new);
        let (mut s, _) = spawned_in(&f, old);
        marked_replaced(&mut s, "agent:h/s/dv-2");
        add_up(&mut s, new, f.wt());
        s.agents.get_mut(new).unwrap().pane = Some("p2".into());
        s.first_cwd.insert(new.into(), f.wt().into());
        let (sock, calls) = herdr_holders(f.co.parent().unwrap(), &[("p1", "dv"), ("p2", "t-1")]);
        let d = retire_unrecorded(&f, &s, new, &sock).await;
        assert_eq!(d.outcome, RetireOutcome::Retired, "{}", d.text);
        assert!(!f.wt.exists(), "{}", d.text);
        assert!(
            calls.lock().unwrap().iter().any(|c| c == "pane.close p2"),
            "{calls:?}"
        );
        // Not superseded: the same agent, still the current incarnation, refuses.
        let f = fx();
        f.mark(new);
        let (mut s, _) = spawned_in(&f, old);
        add_up(&mut s, new, f.wt());
        s.first_cwd.insert(new.into(), f.wt().into());
        let (sock, _) = herdr(f.co.parent().unwrap());
        let d = retire_unrecorded(&f, &s, new, &sock).await;
        assert!(f.wt.exists(), "{}", d.text);
        assert!(d.text.contains("dv is up"), "{}", d.text);
    }

    /// #1830: a give-up stands in for the proof that the fleet made the tree.
    #[tokio::test]
    async fn a_retire_by_worktree_path_removes_a_given_up_tree() {
        let f = fx();
        let s = crate::state::State::default();
        for given_up in [false, true] {
            let proof: Option<&[u32]> = given_up.then_some(&[]);
            let done = run_path(&PathArgs {
                state: &s,
                wt: f.wt(),
                host: "h",
                decide: None,
                machine: None,
                data_dir: f.co.parent().unwrap(),
                rule: false,
                given_up: proof,
                persons_yes: false,
                prs: &|_| vec![],
            })
            .await;
            assert_eq!(done.ok, given_up, "{}", done.text);
            assert_eq!(f.wt.exists(), !given_up, "{}", done.text);
        }
    }

    /// #2968: a mark says only that an agent claimed the tree. By path one from before the fleet
    /// goes on a person's yes alone, a later one as before.
    #[tokio::test]
    async fn a_claimed_tree_from_before_the_fleet_goes_by_path_only_on_a_persons_yes() {
        use crate::since::tests::{pretend, sparing};
        let s = crate::state::State::default();
        let claimed = || {
            let f = fx();
            let gd = crate::scan::worktree_gitdir(f.wt()).unwrap();
            std::fs::write(gd.join(crate::scan::SPAWN_MARK), "agent:h/s/dv-9").unwrap();
            f
        };
        let retire = async |f: &Fx, persons_yes| {
            run_path(&PathArgs {
                state: &s,
                wt: f.wt(),
                host: "h",
                decide: None,
                machine: None,
                data_dir: f.co.parent().unwrap(),
                rule: false,
                given_up: None,
                persons_yes,
                prs: &|_| vec![],
            })
            .await
        };
        for line in sparing() {
            let _line = pretend(line);
            let f = claimed();
            let done = retire(&f, false).await;
            assert!(
                !done.ok && done.text.contains("person's yes"),
                "{}",
                done.text
            );
            assert!(f.wt.exists());
            let done = retire(&f, true).await;
            assert!(done.ok && !f.wt.exists(), "{}", done.text);
        }
        // `fx` makes its tree look long made.
        let time = chrono::DateTime::UNIX_EPOCH;
        let _line = pretend(crate::since::Line::Since { time });
        let f = claimed();
        let done = retire(&f, false).await;
        assert!(done.ok && !f.wt.exists(), "{}", done.text);
    }

    /// #2968: a path is one place on one host. Another host's spawn at the same path says nothing
    /// of the tree here, whoever marked it; this host's own does.
    #[tokio::test]
    async fn another_hosts_spawn_at_the_same_path_makes_no_tree_the_fleets() {
        use crate::since::tests::{pretend, sparing};
        let retire = async |f: &Fx, from: &str| {
            let mut s = crate::state::State::default();
            for e in super::spawned_at(from, f.wt()) {
                s.apply(&e);
            }
            let maker = super::maker_of(&s, "h", &crate::scan::real(f.wt()), None);
            assert_eq!(maker.is_some(), from == "h", "the maker, by {from}");
            run_path(&PathArgs {
                state: &s,
                wt: f.wt(),
                host: "h",
                decide: None,
                machine: None,
                data_dir: f.co.parent().unwrap(),
                rule: false,
                given_up: None,
                persons_yes: false,
                prs: &|_| vec![],
            })
            .await
        };
        for line in sparing() {
            let _line = pretend(line);
            let f = fx();
            let gd = crate::scan::worktree_gitdir(f.wt()).unwrap();
            std::fs::write(gd.join(crate::scan::SPAWN_MARK), "agent:h/s/dv-9").unwrap();
            let done = retire(&f, "other").await;
            assert!(!done.ok && f.wt.exists(), "{}", done.text);
            assert!(done.text.contains("person's yes"), "{}", done.text);
            let done = retire(&f, "h").await;
            assert!(done.ok && !f.wt.exists(), "{}", done.text);
        }
        // With no mark and no line there is nothing but the spawn to say the fleet made it.
        let f = fx();
        let done = retire(&f, "other").await;
        assert!(!done.ok && f.wt.exists(), "{}", done.text);
        assert!(
            done.text.contains("no worktree the fleet made"),
            "{}",
            done.text
        );
        let done = retire(&f, "h").await;
        assert!(done.ok && !f.wt.exists(), "{}", done.text);
    }

    /// #1830: before a give-up, only a pane whose idle shell nobody typed into for a day is
    /// closed, and nothing while anything else runs in the tree.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_give_up_closes_only_an_untouched_idle_shells_pane() {
        use std::os::unix::process::CommandExt;
        let now = std::time::SystemTime::now;
        let (day, minute) = (Duration::from_secs(24 * 3600), Duration::from_secs(60));
        // When the terminal was last read: long ago; as the shell started, so never typed into;
        // a minute after it started; long ago, with another process beside the shell.
        for (read, beside, closes) in [
            (now() - day * 2, false, true),
            (now(), false, true),
            (now() + minute, false, false),
            (now() - day * 2, true, false),
        ] {
            let f = fx();
            let pty = crate::platform::pty::Pty::open();
            // A login shell that reads the terminal; its stderr is none, so it reads no rc.
            let shell = std::process::Command::new("bash")
                .arg0("-bash")
                .args(["--noprofile", "--norc"])
                .current_dir(&f.wt)
                .stdin(pty.side())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            pty.read_at(read);
            let other = beside.then(|| standing_in(&f.wt));
            let bare = Shell::new(std::sync::Mutex::new(Some(shell)));
            let (sock, calls) =
                herdr_two_panes(f.co.parent().unwrap(), u32::MAX - 1, bare.clone(), "");
            let got = close_idle_shells(Some(&sock), f.wt()).await;
            let closed = calls.lock().unwrap().iter().any(|c| c == "pane.close p2");
            assert_eq!((got == Ok(Vec::new()), closed), (closes, closes), "{got:?}");
            if let Some(c) = bare.lock().unwrap().take() {
                end(c);
            }
            if let Some(c) = other {
                end(c);
            }
        }
    }

    /// #1830: an idle shell outside every pane is someone's app tab: it stays running, and the
    /// given-up tree goes. Typed into today, it keeps the tree.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_give_up_leaves_an_idle_shell_outside_every_pane_running() {
        // With the repository's own script, which refuses a shell that stands in the tree.
        for with_script in [false, true] {
            let f = fx();
            let ran = PathBuf::from(format!("{}.ran", f.wt()));
            if with_script {
                let notes =
                    "#!/bin/sh\necho ran > \"$1.ran\"\ngit worktree remove --force \"$1\"\n";
                with_repo_retire(&f, notes);
            }
            let pty = crate::platform::pty::Pty::open();
            // Reparented, so no pane's shell and nothing of the fleet's is above it: the shape the
            // removal would stop as a leftover, were it not left.
            let out = std::process::Command::new("bash")
                .args([
                    "-c",
                    "bash -c 'exec -a -bash bash --noprofile --norc <>\"$0\"' \"$0\" \
                 >/dev/null 2>&1 & echo -n $!",
                ])
                .arg(&pty.path)
                .current_dir(&f.wt)
                .output()
                .unwrap();
            let shell: u32 = String::from_utf8(out.stdout).unwrap().parse().unwrap();
            let elsewhere = standing_in(f.co.parent().unwrap());
            let bare = Shell::new(std::sync::Mutex::new(Some(elsewhere)));
            let (sock, calls) =
                herdr_two_panes(f.co.parent().unwrap(), u32::MAX - 1, bare.clone(), "");

            pty.read_at(std::time::SystemTime::now() + Duration::from_secs(60));
            let got = close_idle_shells(Some(&sock), f.wt()).await;
            assert!(got.unwrap_err().contains("typed into within a day"));

            pty.read_at(std::time::SystemTime::now() - Duration::from_secs(48 * 3600));
            let left = close_idle_shells(Some(&sock), f.wt()).await.unwrap();
            assert_eq!(left, [shell]);
            let s = crate::state::State::default();
            let done = run_path(&PathArgs {
                state: &s,
                wt: f.wt(),
                host: "h",
                decide: None,
                machine: None,
                data_dir: f.co.parent().unwrap(),
                rule: false,
                given_up: Some(&left),
                persons_yes: false,
                prs: &|_| vec![],
            })
            .await;
            assert!(done.ok, "{}", done.text);
            assert!(!f.wt.exists(), "{}", done.text);
            assert_eq!(ran.exists(), with_script, "{}", done.text);
            assert!(crate::scan::Procs::read().0.contains_key(&shell));
            assert!(
                !calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|c| c.starts_with("pane.close"))
            );
            // SAFETY: the shell this test started.
            unsafe { libc::kill(shell as i32, libc::SIGKILL) };
            if let Some(c) = bare.lock().unwrap().take() {
                end(c);
            }
        }
    }

    /// #1830: a shell under a pane's shell, or under a multiplexer, is in a pane, listed or
    /// not: nothing closes and the tree stays.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_give_up_takes_no_shell_under_a_panes_shell_for_an_outside_one() {
        use std::io::BufRead;
        let f = fx();
        let pty = crate::platform::pty::Pty::open();
        // The pane's shell stands outside the tree; the idle one it started is in it.
        let mut outer = std::process::Command::new("bash")
            .args([
                "-c",
                "(cd \"$1\" && exec -a -bash bash --noprofile --norc) <>\"$0\" >/dev/null 2>&1 & \
                 echo $!; wait",
            ])
            .arg(&pty.path)
            .arg(&f.wt)
            .current_dir(f.co.parent().unwrap())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(outer.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let shell: u32 = line.trim().parse().unwrap();
        pty.read_at(std::time::SystemTime::now() - Duration::from_secs(48 * 3600));
        let bare = Shell::new(std::sync::Mutex::new(Some(outer)));
        let (sock, calls) = herdr_two_panes(f.co.parent().unwrap(), u32::MAX - 1, bare.clone(), "");
        let got = close_idle_shells(Some(&sock), f.wt()).await;
        assert!(
            got.as_ref()
                .is_err_and(|why| why.contains("a pane this herdr does not list")),
            "{got:?}"
        );
        assert!(
            !calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.starts_with("pane.close"))
        );
        // SAFETY: the shell this test started.
        unsafe { libc::kill(shell as i32, libc::SIGKILL) };
        if let Some(c) = bare.lock().unwrap().take() {
            end(c);
        }
    }

    #[tokio::test]
    async fn a_retire_by_worktree_path_refuses_a_tree_the_fleet_never_made() {
        let f = fx();
        let mut s = crate::state::State::default();
        let done = run_path(&PathArgs {
            state: &s,
            wt: f.wt(),
            host: "h",
            decide: None,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: false,
            given_up: None,
            persons_yes: false,
            prs: &|_| vec![],
        })
        .await;
        assert!(!done.ok, "{}", done.text);
        assert!(
            done.text.contains("no worktree the fleet made"),
            "{}",
            done.text
        );
        assert!(f.wt.exists(), "a refused retire removes nothing");
        // A spawn's record proves the same without the marker — a failed spawn's here, whose
        // tree the claim check above rightly holds nothing for.
        let (agent, error) = ("agent:h/s/t-1".to_string(), Some("boom".to_string()));
        s.spawns.insert(
            "e1".into(),
            crate::state::Spawn::requested(
                crate::event::SpawnRequested {
                    class: None,
                    estimate: None,
                    role: None,
                    expect: None,
                    name: "t-1".into(),
                    agent: agent.clone(),
                    host: "h".into(),
                    session: "s".into(),
                    repo: "o/r".into(),
                    issue: None,
                    branch: "feat".into(),
                    profile: "p".into(),
                    brief: String::new(),
                    level: None,
                    lead: None,
                    worktree: None,
                    in_place: false,
                    replaces: None,
                    handoff: None,
                    takes_name: None,
                    mcp: Vec::new(),
                    needs: None,
                    why: String::new(),
                },
                "x".into(),
                "p".into(),
                chrono::Utc::now(),
            )
            .with_answer_for_test(
                Some(crate::event::SpawnResult {
                    branch: None,
                    agent,
                    ok: false,
                    pane: None,
                    worktree: Some(f.wt().to_string()),
                    error,
                    model: None,
                }),
                None,
            ),
        );
        let done = run_path(&PathArgs {
            state: &s,
            wt: f.wt(),
            host: "h",
            decide: None,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: false,
            given_up: None,
            persons_yes: false,
            prs: &|_| vec![],
        })
        .await;
        assert!(done.ok, "{}", done.text);
        assert!(!f.wt.exists());
    }

    #[tokio::test]
    async fn a_retire_by_worktree_path_reads_a_reviewer_from_its_spawn_record() {
        // (who wrote the spawn, its why, retired?)
        for (by, why, retired) in [
            (
                "host:h",
                "dv-7 READY o/s#7 at 01234567; profile p has review = \"rv\"",
                true,
            ),
            ("host:h", "a lead asked", false),
        ] {
            let f = fx();
            at_pr_head(&f);
            let mut s = crate::state::State::default();
            let agent = "agent:h/s/t-rv7-01234567".to_string();
            s.spawns.insert(
                "e1".into(),
                crate::state::Spawn::requested(
                    crate::event::SpawnRequested {
                        class: None,
                        estimate: None,
                        role: None,
                        expect: None,
                        name: "t-rv7-01234567".into(),
                        agent: agent.clone(),
                        host: "h".into(),
                        session: "s".into(),
                        repo: "o/r".into(),
                        issue: None,
                        branch: "feat".into(),
                        profile: "rv".into(),
                        brief: String::new(),
                        level: None,
                        lead: None,
                        worktree: None,
                        in_place: false,
                        replaces: None,
                        handoff: None,
                        takes_name: None,
                        mcp: Vec::new(),
                        needs: None,
                        why: why.into(),
                    },
                    by.into(),
                    "p".into(),
                    chrono::Utc::now(),
                )
                .with_answer_for_test(
                    Some(crate::event::SpawnResult {
                        branch: None,
                        agent,
                        ok: false,
                        pane: None,
                        worktree: Some(f.wt().to_string()),
                        error: Some("boom".into()),
                        model: None,
                    }),
                    None,
                ),
            );
            let done = run_path(&PathArgs {
                state: &s,
                wt: f.wt(),
                host: "h",
                decide: None,
                machine: None,
                data_dir: f.co.parent().unwrap(),
                rule: false,
                given_up: None,
                persons_yes: false,
                prs: &|_| vec![],
            })
            .await;
            assert_eq!(done.ok, retired, "{why}: {}", done.text);
            assert_eq!(f.wt.exists(), !retired, "{why}");
        }
    }

    /// #569: a reviewer that borrowed the tree is newer than its author's spawn, but the tree is
    /// the author's: a retire by path reads the author's spawn, not the reviewer's leniency.
    #[tokio::test]
    async fn a_retire_by_worktree_path_reads_the_author_not_a_borrowing_reviewer() {
        let f = fx();
        at_pr_head(&f);
        let mut s = crate::state::State::default();
        let spawn = |name: &str, by: &str, why: &str, worktree: Option<String>, secs: i64| {
            let agent = format!("agent:h/s/{name}");
            crate::state::Spawn::requested(
                crate::event::SpawnRequested {
                    class: None,
                    estimate: None,
                    role: None,
                    expect: None,
                    name: name.into(),
                    agent: agent.clone(),
                    host: "h".into(),
                    session: "s".into(),
                    repo: "o/r".into(),
                    issue: None,
                    branch: "feat".into(),
                    profile: "rv".into(),
                    brief: String::new(),
                    level: None,
                    lead: None,
                    worktree,
                    in_place: false,
                    replaces: None,
                    handoff: None,
                    takes_name: None,
                    mcp: Vec::new(),
                    needs: None,
                    why: why.into(),
                },
                by.into(),
                "p".into(),
                chrono::Utc::now() + chrono::Duration::seconds(secs),
            )
            .with_answer_for_test(
                Some(crate::event::SpawnResult {
                    branch: None,
                    agent,
                    ok: true,
                    pane: None,
                    worktree: Some(f.wt().to_string()),
                    error: None,
                    model: None,
                }),
                Some(chrono::Utc::now()),
            )
        };
        s.spawns.insert(
            "e1".into(),
            spawn("dv-7", "agent:h/s/lead", "routed", None, 0),
        );
        s.spawns.insert(
            "e2".into(),
            spawn(
                "t-rv7-01234567",
                "host:h",
                "dv-7 READY o/r#7 at 01234567; profile p has review = \"rv\"",
                Some(f.wt().to_string()),
                10,
            ),
        );
        // Both down since their answers: no spawn in flight claims the tree.
        for a in ["agent:h/s/dv-7", "agent:h/s/t-rv7-01234567"] {
            s.agents
                .insert_away(a.into(), chrono::Utc::now() + chrono::Duration::minutes(1));
        }
        let done = run_path(&PathArgs {
            state: &s,
            wt: f.wt(),
            host: "h",
            decide: None,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: false,
            given_up: None,
            persons_yes: false,
            prs: &|_| vec![],
        })
        .await;
        assert!(
            !done.ok,
            "the author's tree, read as the author's: {}",
            done.text
        );
        assert!(f.wt.exists());
    }

    #[tokio::test]
    async fn a_retire_by_worktree_path_names_the_up_agent_to_retire_first() {
        let f = fx();
        let id = "agent:h/s/dv-2";
        let (s, _) = spawned_in(&f, id);
        let done = run_path(&PathArgs {
            state: &s,
            wt: f.wt(),
            host: "h",
            decide: None,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: false,
            given_up: None,
            persons_yes: false,
            prs: &|_| vec![],
        })
        .await;
        assert!(!done.ok, "{}", done.text);
        assert!(
            done.text.contains(id),
            "the up agent is named: {}",
            done.text
        );
        assert!(
            done.text
                .contains(&format!("retire {id} first, then this worktree")),
            "the order is the next step: {}",
            done.text
        );
        assert!(f.wt.exists());
    }

    #[tokio::test]
    async fn a_retire_by_worktree_path_refuses_a_main_checkout_and_a_dirty_tree() {
        let f = fx();
        f.mark("agent:h/s/t-1");
        let s = crate::state::State::default();
        let done = run_path(&PathArgs {
            state: &s,
            wt: f.co.to_str().unwrap(),
            host: "h",
            decide: None,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: false,
            given_up: None,
            persons_yes: false,
            prs: &|_| vec![],
        })
        .await;
        assert!(!done.ok);
        assert!(done.text.contains("main checkout"), "{}", done.text);
        // Work nobody's word is needed for is saved; a new secret waits for a lead (#2567).
        std::fs::write(f.wt.join("my.key"), "x").unwrap();
        let done = run_path(&PathArgs {
            state: &s,
            wt: f.wt(),
            host: "h",
            decide: None,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: false,
            given_up: None,
            persons_yes: false,
            prs: &|_| vec![],
        })
        .await;
        assert!(!done.ok);
        assert!(f.wt.exists(), "a refused retire removes nothing");
    }

    #[tokio::test]
    async fn a_retire_by_worktree_path_refuses_a_spawn_still_landing() {
        let f = fx();
        let mut s = crate::state::State::default();
        let req = |wt: Option<String>| crate::event::SpawnRequested {
            class: None,
            estimate: None,
            role: None,
            expect: None,
            name: "dv-9".into(),
            agent: "agent:h/s/dv-9".into(),
            host: "h".into(),
            session: "s".into(),
            repo: "o/r".into(),
            issue: None,
            branch: "b".into(),
            profile: "p".into(),
            brief: String::new(),
            level: None,
            lead: None,
            worktree: wt,
            replaces: None,
            handoff: None,
            takes_name: None,
            in_place: false,
            mcp: Vec::new(),
            needs: None,
            why: String::new(),
        };
        let spawn = |request, result| {
            crate::state::Spawn::requested(request, "x".into(), "p".into(), chrono::Utc::now())
                .with_answer_for_test(result, None)
        };
        macro_rules! run {
            () => {
                run_path(&PathArgs {
                    state: &s,
                    wt: f.wt(),
                    host: "h",
                    decide: None,
                    machine: None,
                    data_dir: f.co.parent().unwrap(),
                    rule: false,
                    given_up: None,
                    persons_yes: false,
                    prs: &|_| vec![],
                })
                .await
            };
        }
        // An unanswered handoff names the tree it lands in.
        s.spawns
            .insert("e1".into(), spawn(req(Some(f.wt().to_string())), None));
        let done = run!();
        assert!(
            !done.ok && done.text.contains("spawn in flight"),
            "{}",
            done.text
        );
        // An unanswered fresh spawn's path is unrecorded — the marker names its agent.
        s.spawns.get_mut("e1").unwrap().request.worktree = None;
        let gd = crate::scan::worktree_gitdir(f.wt()).unwrap();
        std::fs::write(gd.join(crate::scan::SPAWN_MARK), "agent:h/s/dv-9").unwrap();
        let done = run!();
        assert!(
            !done.ok && done.text.contains("spawn in flight"),
            "{}",
            done.text
        );
        // Answered ok but the agent is not up yet: still landing.
        s.spawns
            .get_mut("e1")
            .unwrap()
            .set_result_for_test(Some(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-9".into(),
                ok: true,
                pane: Some("p".into()),
                worktree: Some(f.wt().to_string()),
                error: None,
                model: None,
            }));
        let done = run!();
        assert!(
            !done.ok && done.text.contains("spawn in flight"),
            "{}",
            done.text
        );
        // A failed spawn claims nothing: the tree is free to retire.
        s.spawns
            .get_mut("e1")
            .unwrap()
            .set_result_for_test(Some(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-9".into(),
                ok: false,
                pane: None,
                worktree: Some(f.wt().to_string()),
                error: Some("boom".into()),
                model: None,
            }));
        let done = run!();
        assert!(done.ok, "{}", done.text);
    }

    #[tokio::test]
    async fn a_retire_by_worktree_path_passes_a_gone_agents_stale_claim() {
        // #438: every claim shape — a handoff's path, a fresh spawn's marker, an answered
        // spawn not up — lapses once the claiming agent is down; it lands no more.
        for shape in ["handoff", "marker", "answered"] {
            let f = fx();
            f.mark("agent:h/s/dv-9");
            let mut s = crate::state::State::default();
            let (worktree, result) = match shape {
                "handoff" => (Some(f.wt().to_string()), None),
                "marker" => (None, None),
                _ => (
                    None,
                    Some(crate::event::SpawnResult {
                        branch: None,
                        agent: "agent:h/s/dv-9".into(),
                        ok: true,
                        pane: Some("p".into()),
                        worktree: Some(f.wt().to_string()),
                        error: None,
                        model: None,
                    }),
                ),
            };
            s.spawns.insert(
                "e1".into(),
                crate::state::Spawn::requested(
                    crate::event::SpawnRequested {
                        class: None,
                        estimate: None,
                        role: None,
                        expect: None,
                        name: "dv-9".into(),
                        agent: "agent:h/s/dv-9".into(),
                        host: "h".into(),
                        session: "s".into(),
                        repo: "o/r".into(),
                        issue: None,
                        branch: "b".into(),
                        profile: "p".into(),
                        brief: String::new(),
                        level: None,
                        lead: None,
                        worktree,
                        replaces: None,
                        handoff: None,
                        takes_name: None,
                        in_place: false,
                        mcp: Vec::new(),
                        needs: None,
                        why: String::new(),
                    },
                    "x".into(),
                    "p".into(),
                    chrono::Utc::now(),
                )
                .with_answer_for_test(result, None),
            );
            s.agents
                .insert_away("agent:h/s/dv-9".into(), chrono::Utc::now());
            let done = run_path(&PathArgs {
                state: &s,
                wt: f.wt(),
                host: "h",
                decide: None,
                machine: None,
                data_dir: f.co.parent().unwrap(),
                rule: false,
                given_up: None,
                persons_yes: false,
                prs: &|_| vec![],
            })
            .await;
            assert!(done.ok, "{shape}: {}", done.text);
            assert!(!f.wt.exists(), "{shape}");
        }
        // …but a spawn recorded after the down — a respawn asked for — still claims the
        // tree: its request is newer than the death, so it may yet come up.
        let f = fx();
        f.mark("agent:h/s/dv-9");
        let mut s = crate::state::State::default();
        s.spawns.insert(
            "e1".into(),
            crate::state::Spawn::requested(
                crate::event::SpawnRequested {
                    class: None,
                    estimate: None,
                    role: None,
                    expect: None,
                    name: "dv-9".into(),
                    agent: "agent:h/s/dv-9".into(),
                    host: "h".into(),
                    session: "s".into(),
                    repo: "o/r".into(),
                    issue: None,
                    branch: "b".into(),
                    profile: "p".into(),
                    brief: String::new(),
                    level: None,
                    lead: None,
                    worktree: Some(f.wt().to_string()),
                    replaces: None,
                    handoff: None,
                    takes_name: None,
                    in_place: false,
                    mcp: Vec::new(),
                    needs: None,
                    why: String::new(),
                },
                "x".into(),
                "p".into(),
                chrono::Utc::now(),
            ),
        );
        s.agents.insert_away(
            "agent:h/s/dv-9".into(),
            chrono::Utc::now() - chrono::Duration::hours(1),
        );
        let done = run_path(&PathArgs {
            state: &s,
            wt: f.wt(),
            host: "h",
            decide: None,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: false,
            given_up: None,
            persons_yes: false,
            prs: &|_| vec![],
        })
        .await;
        assert!(!done.ok, "{}", done.text);
        assert!(done.text.contains("a spawn in flight"), "{}", done.text);
        assert!(f.wt.exists());
        // Nobody answered for `DEAD_AFTER` and no down on record: the claim is dead, as
        // `tree::tree_of` reads it (#534), so the stale-claim sweep's retire can reach it.
        s.spawns.get_mut("e1").unwrap().since = chrono::Utc::now() - chrono::Duration::hours(3);
        s.agents = Default::default();
        let done = run_path(&PathArgs {
            state: &s,
            wt: f.wt(),
            host: "h",
            decide: None,
            machine: None,
            data_dir: f.co.parent().unwrap(),
            rule: false,
            given_up: None,
            persons_yes: false,
            prs: &|_| vec![],
        })
        .await;
        assert!(!done.text.contains("a spawn in flight"), "{}", done.text);
    }

    #[tokio::test]
    async fn the_sweeps_retire_closes_the_proved_shell_panes_then_stashes_and_removes() {
        use bare::tests::{Panes, held, mux, start_a_program};
        let none = || std::collections::HashMap::new();
        // Go: the pane is closed first, the dirt stashed, the tree removed. A refusal closes
        // nothing, and a pane that got a program since it was listed stays with the tree.
        for case in ["go", "no branch", "busy"] {
            let f = fx();
            match case {
                "no branch" => {
                    sh(&f.wt, &["checkout", "-q", "--detach"]);
                    sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "no branch"]);
                }
                _ => f.dirty(),
            }
            let h = held(&f.wt);
            let listed = BarePane {
                pane: "p9".into(),
                workspace: h.workspace.into(),
                shell: h.child.id(),
                proof: Proof::EmptyPrompt,
            };
            let panes = Panes::default();
            panes.lock().unwrap().insert("p9", h);
            let (sock, calls) = mux(f.co.parent().unwrap(), panes.clone());
            if case == "busy" {
                start_a_program(panes.lock().unwrap().get_mut("p9").unwrap());
            }
            let plan = match case {
                "no branch" => no_hook(&f),
                _ => f.plan(),
            };
            let got = guarded_panes(
                &plan,
                f.wt(),
                Some(Decide::Stash),
                WAIT,
                &[listed],
                &sock,
                &none,
            )
            .await;
            let closed = calls.lock().unwrap().iter().any(|c| c == "pane.close p9");
            assert_eq!(closed, case == "go", "{case}");
            assert_eq!(f.wt.exists(), case != "go", "{case}");
            match (case, got) {
                ("go", Ok((Outcome::Stashed(_), _))) => {}
                ("no branch", Ok((Outcome::Refused(_), _))) => {}
                ("busy", Err(e)) => {
                    let e = format!("{e:#}");
                    assert!(e.contains("pane p9 stays: its shell is not idle"), "{e}");
                }
                (_, got) => panic!("{case}: {:?}", got.map(|g| g.0)),
            }
        }
    }

    #[tokio::test]
    async fn no_retire_hook_still_stops_on_changes_and_forces_only_after_delete() {
        let f = fx();
        f.dirty();
        let plan = no_hook(&f);
        assert!(matches!(
            guarded(&plan, f.wt(), None, WAIT).await.unwrap().0,
            Outcome::Refused(_)
        ));
        assert!(f.wt.join("new.txt").exists());
        assert_eq!(
            guarded(&plan, f.wt(), Some(Decide::Delete), WAIT)
                .await
                .unwrap()
                .0,
            Outcome::Retired
        );
        assert!(!f.wt.exists());
    }

    /// `f`'s tree with a committed, initialized submodule `s` cloned from a sibling repository.
    fn with_submodule(f: &Fx) {
        let up = f.co.parent().unwrap().join("up");
        std::fs::create_dir(&up).unwrap();
        sh(&up, &["init", "-q", "-b", "main"]);
        sh(&up, &["commit", "-q", "--allow-empty", "-m", "up"]);
        let url = up.to_str().unwrap();
        sh(
            &f.wt,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                url,
                "s",
            ],
        );
        sh(&f.wt, &["commit", "-qm", "sub"]);
    }
    /// #2567: a submodule that only moved to another pushed commit is in the patch as its pointer.
    #[tokio::test]
    async fn a_moved_submodule_goes_into_the_patch_as_its_pointer() {
        let f = fx();
        with_submodule(&f);
        let up = f.co.parent().unwrap().join("up");
        sh(&up, &["commit", "-q", "--allow-empty", "-m", "next"]);
        let sub = f.wt.join("s");
        sh(&sub, &["fetch", "-q"]);
        sh(&sub, &["checkout", "-q", "origin/main"]);
        let head = git(&sub, &["rev-parse", "HEAD"]).unwrap();
        f.dirty();
        let (got, _) = guarded(&f.plan(), f.wt(), Some(Decide::Save), WAIT)
            .await
            .unwrap();
        let Outcome::Stashed(saved) = got else {
            panic!("{got:?}");
        };
        let patch = std::fs::read_to_string(saved.file).unwrap();
        assert!(
            patch.contains(&format!("+Subproject commit {head}")),
            "{patch}"
        );
    }

    /// A second clone of `f.co` (its `origin`) beside it, as a gate host's own clone is.
    fn second_clone(f: &Fx) -> PathBuf {
        let root = f.co.parent().unwrap();
        sh(root, &["clone", "-q", f.co.to_str().unwrap(), "co2"]);
        root.join("co2")
    }
    /// A linked worktree of `clone` at `rel` under the temp root, detached at its HEAD.
    fn tree_of(clone: &Path, rel: &str) -> PathBuf {
        let p = clone.parent().unwrap().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        sh(
            clone,
            &["worktree", "add", "-q", "--detach", p.to_str().unwrap()],
        );
        p
    }
    fn knows(agent: &str) -> crate::state::State {
        let mut s = crate::state::State::default();
        s.spawned.insert(agent.into());
        s
    }

    #[tokio::test]
    async fn a_sweep_takes_the_agents_tree_from_a_second_clone_and_keeps_a_held_one() {
        let f = fx();
        let co2 = second_clone(&f);
        // The live case: a compact-named gate tree under /tmp, a linked worktree of a second
        // clone; and one a process still works in.
        let gone = tree_of(&co2, "tmp/dv1050-check-1a2b3c4d");
        let held = tree_of(&co2, "tmp/dv-1050-held");
        let stranger = tree_of(&co2, "tmp/dv1051-check");
        for t in [&gone, &held, &stranger] {
            mark(t, "agent:a/s/dv-1050");
        }
        let mut sleeper = Command::new("sleep")
            .arg("30")
            .current_dir(&held)
            .spawn()
            .unwrap();
        let s = knows("agent:a/s/dv-1050");
        let clones = [f.co.clone(), co2.clone()];
        let (ok, text) = sweep(&s, &clones, "agent:a/s/dv-1050", &none_merged).await;
        assert!(ok, "{text}");
        let pid = sleeper.id();
        let _ = sleeper.kill();
        let _ = sleeper.wait();
        assert!(!gone.exists(), "{text}");
        assert!(held.exists() && stranger.exists(), "{text}");
        assert!(
            text.contains(&format!("worktrees taken: {}", gone.display())),
            "{text}"
        );
        assert!(
            text.contains(&format!("{} (in use by pid {pid}", held.display())),
            "{text}"
        );
        let list = git(&co2, &["worktree", "list", "--porcelain"]).unwrap();
        assert!(!list.contains("dv1050-check"), "pruned: {list}");
    }

    #[tokio::test]
    async fn a_sweep_takes_a_tree_with_a_clean_pushed_submodule_and_keeps_one_with_work() {
        let f = fx();
        let co2 = second_clone(&f);
        let up = f.co.parent().unwrap().join("up");
        std::fs::create_dir(&up).unwrap();
        sh(&up, &["init", "-q", "-b", "main"]);
        sh(&up, &["commit", "-q", "--allow-empty", "-m", "up"]);
        let [clean, work, dirty] = [
            "tmp/dv1050-check-a",
            "tmp/dv1050-check-b",
            "tmp/dv1050-check-c",
        ]
        .map(|r| {
            let t = tree_of(&co2, r);
            let url = up.to_str().unwrap();
            sh(
                &t,
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "submodule",
                    "add",
                    "-q",
                    url,
                    "s",
                ],
            );
            sh(&t, &["commit", "-qm", "sub"]);
            // Pushed: no commit of the tree's own is on no remote.
            let b = format!(
                "HEAD:refs/heads/{}",
                t.file_name().unwrap().to_str().unwrap()
            );
            sh(&t, &["push", "-q", "origin", &b]);
            mark(&t, "agent:a/s/dv-1050");
            t
        });
        let sub = work.join("s");
        sh(&sub, &["checkout", "-qb", "side"]);
        sh(&sub, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        sh(&sub, &["checkout", "-q", "-"]);
        // Uncommitted work inside the submodule.
        std::fs::write(dirty.join("s/wip.txt"), "wip\n").unwrap();
        let s = knows("agent:a/s/dv-1050");
        let (_, text) = sweep(
            &s,
            std::slice::from_ref(&co2),
            "agent:a/s/dv-1050",
            &none_merged,
        )
        .await;
        assert!(dirty.join("s/wip.txt").exists(), "{text}");
        assert!(
            text.contains(&format!("{} (", dirty.display())),
            "the dirty one is named with its reason: {text}"
        );
        assert!(!clean.exists(), "{text}");
        assert!(work.join("s").exists(), "{text}");
        assert!(
            text.contains(&format!(
                "{} (a submodule with uncommitted or unpushed work)",
                work.display()
            )),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_sweep_that_cannot_list_a_clone_says_so_and_is_not_ok() {
        let d = tempfile::tempdir().unwrap();
        let s = knows("agent:a/s/dv-1050");
        let gone = d.path().join("moved-away");
        let (ok, text) = sweep(
            &s,
            std::slice::from_ref(&gone),
            "agent:a/s/dv-1050",
            &none_merged,
        )
        .await;
        assert!(!ok, "{text}");
        assert!(text.contains("not looked at"), "{text}");
    }

    fn no_hook(f: &Fx) -> Plan<'_> {
        Plan {
            script: None,
            unhooked: None,
            ..f.plan()
        }
    }

    /// #1801: a test stand-in proven the retiring agent's own holds no retire back, and the
    /// retire ends it; another agent's retire is still refused by it.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_retire_takes_the_agents_own_test_stand_in() {
        use crate::standin::stage::{ME, has_tmux, stage};
        if !has_tmux() {
            return;
        }
        let f = fx();
        let base = crate::tmpdir::base().unwrap();
        let scratch = crate::tmpdir::dir_in(&base, ME).unwrap();
        let s = stage(Some(scratch), false, false);
        let wt = s.tree.to_str().unwrap();
        let state = crate::state::State::default();
        let closing = |agent| Closing {
            state: &state,
            host: "h",
            agents: vec![agent],
            panes: Vec::new(),
            sock: None,
            rule: false,
        };
        let why = clear_to_close(&no_hook(&f), wt, &closing("agent:h/s/other")).await;
        assert!(why.unwrap_err().contains("does not end"));
        let cleared = clear_to_close(&no_hook(&f), wt, &closing(ME)).await;
        assert_eq!(cleared, Ok(Vec::new()));
        // The thread that made `base` must be the one that asks for it.
        let notes = end_standins(&state, "h", ME).await;
        assert!(notes[0].starts_with("ended"), "{notes:?}");
        crate::standin::stage::until(|| (!crate::scan::alive(s.stand_in)).then_some(()));
        drop(s);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// #1544: the fleet's own lock is no refusal of its retire, by hook or by git.
    #[tokio::test]
    async fn a_retire_lifts_the_fleets_own_lock() {
        for hook in [true, false] {
            let f = fx();
            let reason = crate::treelock::reason("agent:h/s/a");
            sh(&f.co, &["worktree", "lock", "--reason", &reason, f.wt()]);
            assert_eq!(removal_refuses(f.wt(), false), None);
            let plan = if hook { f.plan() } else { no_hook(&f) };
            let (out, _) = guarded(&plan, f.wt(), None, WAIT).await.unwrap();
            assert!(!f.wt.exists(), "{hook}: {out:?}");
        }
    }

    #[test]
    fn repos_pushed_sees_bare_repos_and_the_trees_own_head_reflog() {
        let f = fx();
        // A bare repo holding a commit on no remote, under an ignored dir, in any case of name.
        let src = f.wt.join("src-repo");
        std::fs::create_dir_all(&src).unwrap();
        sh(&src, &["init", "-q"]);
        sh(&src, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        let bare = f.wt.join("ign/keep.git");
        std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
        sh(
            &f.wt,
            &["clone", "-q", "--bare", "src-repo", "ign/keep.git"],
        );
        std::fs::remove_dir_all(&src).unwrap();
        let e = repos_pushed(&f.wt, false).unwrap_err();
        assert!(e.contains("keep.git") && e.contains("log --all"), "{e}");
        std::fs::remove_dir_all(f.wt.join("ign")).unwrap();
        // A commit made on the tree's own detached HEAD, then moved away.
        sh(&f.wt, &["checkout", "-q", "--detach"]);
        sh(
            &f.wt,
            &["commit", "-q", "--allow-empty", "-m", "own reflog"],
        );
        sh(&f.wt, &["checkout", "-q", "HEAD~1"]);
        let e = repos_pushed(&f.wt, false).unwrap_err();
        assert!(
            e.contains("HEAD reflog") && e.contains("own reflog") && e.contains("reflog delete"),
            "{e}"
        );
        assert!(e.contains("names no GitHub repository"), "{e}");
    }

    fn rev(dir: &Path, what: &str) -> String {
        let out = git(dir, &["rev-parse", what]).unwrap();
        out.trim().to_string()
    }

    /// A worktree whose first branch, of `n` commits, is gone after its squash merge, now on a
    /// second one: the head of the first, which only the HEAD reflog holds.
    fn two_prs(f: &Fx, n: usize) -> String {
        for i in 0..n {
            sh(
                &f.wt,
                &["commit", "-q", "--allow-empty", "-m", &format!("first {i}")],
            );
        }
        let head = rev(&f.wt, "HEAD");
        sh(&f.wt, &["checkout", "-q", "-b", "second", "main"]);
        sh(&f.wt, &["branch", "-q", "-D", "feat"]);
        head
    }

    /// `repos_pushed` where GitHub answers `heads`.
    fn pushed_with(f: &Fx, heads: &[&str]) -> Result<(), Keep> {
        let heads: Vec<String> = heads.iter().map(|h| h.to_string()).collect();
        repos_pushed_by(&f.wt, false, &|_| Ok(heads.clone()))
    }

    /// Runs what the refusal prints between backquotes.
    fn run_printed(why: &str) {
        let commands: Vec<&str> = why.split('`').skip(1).step_by(2).collect();
        assert!(!commands.is_empty(), "{why}");
        for c in commands {
            let ok = Command::new("bash").args(["-c", c]).status().unwrap();
            assert!(ok.success(), "{c}");
        }
    }

    /// #2141: a GitHub repository of the same name (a mirror) says the commit is merged; the
    /// tree's origin is elsewhere, so it is not asked and the tree stays.
    #[test]
    fn a_mirror_of_the_same_name_proves_nothing_of_a_tree_with_no_forge() {
        let f = fx();
        let bare = f.co.parent().unwrap().join("bare");
        std::fs::create_dir(&bare).unwrap();
        sh(&bare, &["init", "-q", "--bare"]);
        sh(&f.co, &["remote", "add", "origin", bare.to_str().unwrap()]);
        sh(&f.co, &["push", "-q", "origin", "main"]);
        sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "unpushed"]);
        let head = rev(&f.wt, "HEAD");
        let gh = f.co.parent().unwrap().join("gh");
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\necho '[{{\"headRefName\":\"feat\",\"state\":\"MERGED\",\"headRefOid\":\"{head}\",\"number\":7}}]'\n"
            ),
        );
        let ask = |slug: &str| {
            crate::worktree::prs_with(gh.to_str().unwrap(), slug, Duration::from_secs(20))
        };
        assert!(
            ask("o/r").unwrap().iter().any(|p| p.tip == head),
            "the mirror does say merged"
        );
        let merged = |t: &Path, sha: &str| merged_head_by(t, "o/r", sha, ask, &|_, _| {});
        let why = live_work(&f.wt, &merged).unwrap();
        assert!(why.contains(crate::sweep::Phrase::NoRemote.text()), "{why}");

        // The same answer counts once the tree's own origin is that GitHub repository.
        sh(
            &f.co,
            &["remote", "set-url", "origin", "https://github.com/o/r"],
        );
        assert!(merged(&f.wt, &head));
    }

    /// #1530: also with the merge gate's ref on it, and a head this clone never had.
    #[test]
    fn a_merged_prs_head_and_its_ancestors_are_no_unique_work() {
        for n in [1, 3] {
            let f = fx();
            let head = two_prs(&f, n);
            sh(&f.co, &["update-ref", "refs/merge-gate/7", &head]);
            let unknown = "a".repeat(40);
            assert_eq!(pushed_with(&f, &[&unknown, &head]), Ok(()), "{n}");
            let why = pushed_with(&f, &[&unknown]).unwrap_err();
            assert!(why.contains(&format!("now: {n} commit")), "{why}");
        }
    }

    #[test]
    fn a_commit_no_merged_pr_has_still_refuses() {
        // On top of the merged head.
        let f = fx();
        let head = two_prs(&f, 1);
        sh(&f.wt, &["checkout", "-q", "--detach", &head]);
        sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "on top"]);
        sh(&f.wt, &["checkout", "-q", "second"]);
        let why = pushed_with(&f, &[&head]).unwrap_err();
        assert!(
            why.contains("now: 1 commit: ") && why.contains("on top"),
            "{why}"
        );
        // The version before a rebase, of the same change.
        let f = fx();
        std::fs::write(f.wt.join("b.txt"), "b\n").unwrap();
        sh(&f.wt, &["add", "b.txt"]);
        let old = two_prs_from_staged(&f);
        sh(
            &f.co,
            &["commit", "-q", "--allow-empty", "-m", "main moved"],
        );
        sh(&f.wt, &["checkout", "-q", "--detach", "main"]);
        sh(&f.wt, &["cherry-pick", &old]);
        let new = rev(&f.wt, "HEAD");
        sh(&f.wt, &["checkout", "-q", "second"]);
        let why = pushed_with(&f, &[&new]).unwrap_err();
        assert!(
            why.contains("now: 1 commit: ") && why.contains(&old[..7]),
            "{why}"
        );
    }

    fn two_prs_from_staged(f: &Fx) -> String {
        sh(&f.wt, &["commit", "-q", "-m", "the change"]);
        two_prs(f, 0)
    }

    #[test]
    fn no_answer_about_merged_prs_refuses() {
        let f = fx();
        let head = two_prs(&f, 1);
        let why = repos_pushed_by(&f.wt, false, &|_| Err("gh: not logged in".into())).unwrap_err();
        assert!(
            why.contains("first 0") && why.contains("not logged in"),
            "{why}"
        );
        let cut = &head[..20];
        let why = pushed_with(&f, &[&head, cut]).unwrap_err();
        assert!(
            why.contains("no commit id"),
            "one bad line spoils the answer: {why}"
        );
        // Not asked at all when nothing is in doubt.
        let f = fx();
        assert_eq!(repos_pushed_by(&f.wt, false, &|_| panic!("asked")), Ok(()));
    }

    /// The same through the `gh` call: what it prints, cut, and a failure.
    #[test]
    fn only_a_merged_pr_in_a_whole_answer_counts() {
        let f = fx();
        let head = two_prs(&f, 1);
        let gh = f.co.parent().unwrap().join("gh");
        let judged = |body: &str, exit: u8| {
            crate::write_script(
                &gh,
                &format!("#!/bin/sh\ncat <<'E'\n{body}\nE\nexit {exit}\n"),
            );
            repos_pushed_by(&f.wt, false, &|_| {
                let limit = std::time::Duration::from_secs(20);
                merged_tips(crate::worktree::prs_with(
                    gh.to_str().unwrap(),
                    "o/r",
                    limit,
                ))
            })
        };
        let pr = |state: &str| {
            format!(r#"[{{"headRefName":"b","state":"{state}","headRefOid":"{head}","number":7}}]"#)
        };
        assert_eq!(judged(&pr("MERGED"), 0), Ok(()));
        for state in ["CLOSED", "OPEN"] {
            let why = judged(&pr(state), 0).unwrap_err();
            assert!(why.contains("in a merged PR of yours"), "{state}: {why}");
        }
        let whole = pr("MERGED");
        for (body, exit) in [(&whole[..whole.len() - 1], 0), ("", 0), (&whole[..], 1)] {
            let why = judged(body, exit).unwrap_err();
            assert!(why.contains("GitHub did not say"), "{body} {exit}: {why}");
        }
    }

    #[test]
    fn the_printed_command_drops_what_the_refusal_names_and_no_more() {
        let f = fx();
        let merged = two_prs(&f, 2);
        for m in ["try 1", "try 2"] {
            sh(&f.wt, &["checkout", "-q", "--detach", "main"]);
            sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", m]);
        }
        sh(
            &f.co,
            &["update-ref", "refs/merge-gate/8", &rev(&f.wt, "HEAD")],
        );
        sh(
            &f.wt,
            &["commit", "-q", "--allow-empty", "-m", "kept by a ref"],
        );
        sh(&f.wt, &["update-ref", "refs/worktree/mine", "HEAD"]);
        sh(&f.wt, &["checkout", "-q", "second"]);
        let entries = || git(&f.wt, &["reflog", "show", "--format=%H", "HEAD"]).unwrap();
        let before = entries().lines().count();
        let why = pushed_with(&f, &[&merged]).unwrap_err();
        let (named, command) = why.split_once("for good").unwrap();
        for m in ["try 1", "try 2", "kept by a ref"] {
            assert!(named.contains(m), "{why}");
        }
        assert!(
            command.contains("reflog delete") && command.contains("refs/worktree/mine"),
            "{why}"
        );
        run_printed(&why);
        assert_eq!(pushed_with(&f, &[&merged]), Ok(()));
        assert_eq!(
            before - entries().lines().count(),
            3,
            "the merged entries stay"
        );
        assert!(entries().contains(&merged));
        // Without the PR the rest is named, and goes the same way.
        run_printed(&pushed_with(&f, &[]).unwrap_err());
        assert_eq!(pushed_with(&f, &[]), Ok(()));
    }

    /// Three stray commits more than a notice names, then more entries than it lists by number.
    #[test]
    fn more_commits_than_the_refusal_names_are_listed_by_its_command() {
        let f = fx();
        for (n, numbered) in [(5, true), (25, false)] {
            sh(&f.wt, &["checkout", "-q", "--detach", "main"]);
            for i in 0..n {
                let m = format!("stray {n}-{i}");
                sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", &m]);
            }
            sh(&f.wt, &["checkout", "-q", "feat"]);
            let why = pushed_with(&f, &[]).unwrap_err();
            let list = why.split('`').nth(1).unwrap();
            let out = Command::new("bash").args(["-c", list]).output().unwrap();
            let out = String::from_utf8(out.stdout).unwrap();
            for i in 0..n {
                assert!(out.contains(&format!("stray {n}-{i}\n")), "{why}\n{out}");
            }
            assert!(why.find(list) < why.find("reflog delete"), "{why}");
            assert_eq!(why.contains("HEAD@{<n>}"), !numbered, "{why}");
            if numbered {
                run_printed(&why);
                assert_eq!(pushed_with(&f, &[]), Ok(()));
            } else {
                assert!(why.len() < 1500, "{}: {why}", why.len());
            }
        }
    }

    /// The same commits are one episode of one class, whatever `gh` said, wherever the entries
    /// moved and whatever the commits are called; also as the error a removal ends with.
    #[test]
    fn what_changes_from_pass_to_pass_is_no_new_reason() {
        use crate::sweep::Class;
        let f = fx();
        let merged = two_prs(&f, 2);
        sh(&f.wt, &["checkout", "-q", "--detach", "main"]);
        let m = "tell of unpushed work, unproven: unreadable /x";
        sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", m]);
        sh(&f.wt, &["checkout", "-q", "second"]);
        let first = pushed_with(&f, &[&merged]).unwrap_err();
        sh(&f.wt, &["checkout", "-q", "--detach", "main"]);
        sh(&f.wt, &["checkout", "-q", "second"]);
        let later = repos_pushed_by(&f.wt, false, &|_| Err("gh: 502".into())).unwrap_err();
        assert!(
            first.contains("now: 1 commit: ") && first.contains(m),
            "{first}"
        );
        assert!(
            later.contains("now: 3 commits: ") && later.contains("502"),
            "{first}\n{later}"
        );
        assert!(
            first.contains("HEAD@{1}") && later.contains("HEAD@{3}"),
            "{first}\n{later}"
        );
        let removal = |w: Keep| {
            let met = w.within("would delete work in /w: ");
            anyhow::Error::from(met.then("; nothing removed")).context("the panes are closed")
        };
        for as_met in [
            &(|w: Keep| w) as &dyn Fn(Keep) -> Keep,
            &|w| Keep::of_error(&removal(w)),
            &|w| w.within("clone c: "),
            &|w| w.remove_failed(),
        ] {
            let (a, b) = (as_met(first.clone()), as_met(later.clone()));
            assert_ne!(a.to_string(), b.to_string());
            assert_eq!(a.episode(), b.episode());
            let named = "commits only the HEAD reflog or refs/worktree of ";
            assert!(a.episode().contains(named), "{}", a.episode());
            assert_eq!((a.class(), b.class()), (Class::Plain, Class::Plain));
        }
    }

    /// The sweep hears of a refusal by the class it was found with, however it got out: as the
    /// error of a removal too. A path that holds one of the sweep's phrases changes nothing;
    /// only a hook's own words are read.
    #[tokio::test]
    async fn a_refusal_keeps_the_class_it_was_found_with() {
        use crate::sweep::Class;
        let clone_in = |f: &Fx, name: &str| {
            let n = f.wt.join(name);
            std::fs::create_dir(&n).unwrap();
            // Ignored, so that only the removal's own proof sees it.
            let exclude = f.co.join(".git/info/exclude");
            std::fs::write(exclude, format!("{name}/\n")).unwrap();
            sh(&n, &["init", "-q"]);
            n
        };
        let refusal = async |f: &Fx, plan: Plan<'_>| match guarded(&plan, f.wt(), None, WAIT).await
        {
            Ok((Outcome::Refused(why), _)) => why,
            Ok((o, _)) => panic!("{o:?}"),
            Err(e) => Keep::of_error(&e),
        };
        let mut got = Vec::new();

        let f = fx();
        let n = clone_in(&f, "n");
        sh(&n, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        got.push((refusal(&f, no_hook(&f)).await, Class::Work, "on no remote"));

        let f = fx();
        let (log, _) = head_log(&f.wt).unwrap();
        std::fs::remove_file(&log).unwrap();
        std::fs::create_dir(&log).unwrap();
        let why = refusal(&f, no_hook(&f)).await;
        let path = format!("unproven: unreadable {}", log.display());
        assert!(why.episode().starts_with(&path), "{}", why.episode());
        got.push((why, Class::Unreadable, "nothing removed"));

        for (said, class) in [("2 unpushed commits", Class::Work), ("busy", Class::Plain)] {
            let f = fx_hook(&format!("echo '{said}' >&2; exit 1"));
            got.push((refusal(&f, f.plan()).await, class, said));
        }
        for (why, class, text) in &got {
            assert!(why.to_string().contains(text), "{why}");
            assert_eq!(why.class(), *class, "{why}");
        }

        let f = fx();
        let n = clone_in(&f, "unpushed");
        std::fs::remove_dir_all(n.join(".git")).unwrap();
        std::fs::write(n.join(".git"), "no pointer").unwrap();
        let why = refusal(&f, no_hook(&f)).await;
        assert!(why.to_string().contains("/unpushed/.git is no"), "{why}");
        assert_eq!(why.class(), Class::Plain, "{why}");

        // #1667: a small tree with uncommitted work in a repository inside it is told, once.
        let f = fx();
        let n = clone_in(&f, "n");
        std::fs::write(n.join("edit.txt"), "x").unwrap();
        let why = refusal(&f, no_hook(&f)).await;
        assert!(why.to_string().contains("/n has uncommitted"), "{why}");
        let mut rep = crate::sweep::Report::default();
        rep.keep(f.wt(), 5, why);
        let first = crate::sweep::select_told(&rep, &Default::default());
        assert_eq!((first.info.kept.len(), first.keys.len()), (1, 1));
        let told = first.keys.into_iter().collect();
        assert!(crate::sweep::select_told(&rep, &told).info.kept.is_empty());
    }

    #[test]
    fn github_is_asked_once_per_repository_and_pass() {
        let asked = std::cell::RefCell::new(Vec::new());
        let ask = |slug: &str| {
            asked.borrow_mut().push(slug.to_string());
            if slug == "o/down" {
                Err("hung".to_string())
            } else {
                Ok(vec![slug.to_string()])
            }
        };
        let mut said = Answers::new();
        for slug in ["o/r", "O/R", "o/r", "o/down", "o/down", "o/r2"] {
            let _ = asked_within(&mut said, slug, ONE_PASS, &ask);
        }
        assert_eq!(
            *asked.borrow(),
            ["o/r", "o/down", "o/r2"],
            "a failure once too"
        );
        assert_eq!(
            asked_within(&mut said, "o/down", ONE_PASS, &ask),
            Err("hung".into())
        );
        let _ = asked_within(&mut said, "o/r", std::time::Duration::ZERO, &ask);
        assert_eq!(asked.borrow().len(), 4, "an old answer is asked again");
    }

    #[test]
    fn repos_pushed_refuses_a_dirty_nested_clone_and_passes_an_amended_tree() {
        let f = fx();
        let n = f.wt.join("ign/n");
        std::fs::create_dir_all(&n).unwrap();
        sh(&n, &["init", "-q"]);
        std::fs::write(n.join("edit.txt"), "x").unwrap();
        let e = repos_pushed(&f.wt, false).unwrap_err();
        assert!(e.contains("uncommitted or untracked"), "{e}");
        std::fs::remove_dir_all(f.wt.join("ign")).unwrap();
        // An amend leaves the old commit only in reflogs a branch reflog also holds.
        sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "one"]);
        sh(
            &f.wt,
            &["commit", "-q", "--amend", "--allow-empty", "-m", "two"],
        );
        assert_eq!(repos_pushed(&f.wt, false), Ok(()));
    }

    #[test]
    fn repos_pushed_walks_into_a_bare_shaped_dir_and_refuses_an_unreadable_head_log() {
        let f = fx();
        // `HEAD`, `objects/`, `refs/` that is no repo, holding a dirty clone.
        let d = f.wt.join("ign/fake");
        std::fs::create_dir_all(d.join("objects")).unwrap();
        std::fs::create_dir_all(d.join("refs")).unwrap();
        std::fs::write(d.join("HEAD"), "ref: refs/heads/x\n").unwrap();
        let n = d.join("clone");
        std::fs::create_dir_all(&n).unwrap();
        sh(&n, &["init", "-q"]);
        std::fs::write(n.join("edit.txt"), "x").unwrap();
        let e = repos_pushed(&f.wt, false).unwrap_err();
        assert!(e.contains("uncommitted or untracked"), "{e}");
        std::fs::remove_dir_all(f.wt.join("ign")).unwrap();
        // A HEAD log that is not a readable file is unproven, not empty.
        let log = git(
            &f.wt,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "logs/HEAD",
            ],
        )
        .unwrap();
        let log = std::path::PathBuf::from(log.trim());
        std::fs::remove_file(&log).unwrap();
        std::fs::create_dir(&log).unwrap();
        let e = repos_pushed(&f.wt, false).unwrap_err();
        assert!(e.contains("unproven"), "{e}");
    }

    #[tokio::test]
    async fn no_retire_hook_forces_past_clean_pushed_submodules_only() {
        let f = fx();
        with_submodule(&f);
        // git alone refuses any tree with an initialized submodule
        assert_eq!(
            guarded(&no_hook(&f), f.wt(), None, WAIT).await.unwrap().0,
            Outcome::Retired
        );
        assert!(!f.wt.exists());

        let f = fx();
        with_submodule(&f);
        let s = f.wt.join("s");
        sh(&s, &["checkout", "-qb", "side"]);
        sh(&s, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        sh(&s, &["checkout", "-q", "-"]);
        f.dirty();
        let e = guarded(&no_hook(&f), f.wt(), Some(Decide::Delete), WAIT)
            .await
            .unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains("on no remote") && e.contains("only here"), "{e}");
        assert!(f.wt.join("new.txt").exists());
    }

    #[tokio::test]
    async fn no_retire_hook_never_forces_past_a_commit_only_a_submodule_reflog_holds() {
        let f = fx();
        with_submodule(&f);
        let s = f.wt.join("s");
        sh(&s, &["checkout", "-q", "--detach"]);
        sh(&s, &["commit", "-q", "--allow-empty", "-m", "reflog only"]);
        sh(&s, &["checkout", "-q", "HEAD~1"]);
        // `AHEAD` counts reflogs: the per-submodule check alone refuses it.
        assert_eq!(submodules_pushed(&f.wt, false), Some(false));
        let e = guarded(&no_hook(&f), f.wt(), None, WAIT).await.unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains("only a reflog"), "{e}");
        assert!(
            e.contains("reflog only") && e.contains("reflog expire --expire-unreachable=now"),
            "names the commit and the way out: {e}"
        );
        assert!(!e.contains("--expire=now"), "{e}");
        assert!(f.wt.exists());
    }

    /// `f` with its submodule `s` checked out (detached) at a commit its remote has only under
    /// `refs/pull/7/head`, as a reviewer leaves a submodule PR's head.
    fn at_pr_head(f: &Fx) {
        with_submodule(f);
        let up = f.co.parent().unwrap().join("up");
        sh(&up, &["commit", "-q", "--allow-empty", "-m", "pr head"]);
        sh(&up, &["update-ref", "refs/pull/7/head", "HEAD"]);
        sh(&up, &["reset", "-q", "--hard", "HEAD~1"]);
        let s = f.wt.join("s");
        sh(&s, &["fetch", "-q", "origin", "pull/7/head"]);
        sh(&s, &["checkout", "-q", "--detach", "FETCH_HEAD"]);
    }

    #[tokio::test]
    async fn a_reviewers_submodule_at_a_pushed_pr_head_is_no_work() {
        for script in [Some("x.sh"), None] {
            let f = fx();
            at_pr_head(&f);
            let plan = Plan {
                script,
                reviewer: true,
                ..f.plan()
            };
            assert_eq!(
                guarded(&plan, f.wt(), None, WAIT).await.unwrap().0,
                Outcome::Retired,
                "{script:?}"
            );
            assert!(!f.wt.exists());
        }

        // the same change in a non-reviewer's tree still refuses
        let f = fx();
        at_pr_head(&f);
        let Outcome::Refused(why) = guarded(&f.plan(), f.wt(), None, WAIT).await.unwrap().0 else {
            panic!("not refused")
        };
        assert!(why.contains(" M s — work"), "{why}");
        assert!(f.wt.exists());

        // a reviewer's real file edit still refuses
        let f = fx();
        at_pr_head(&f);
        f.dirty();
        let plan = Plan {
            reviewer: true,
            ..f.plan()
        };
        let Outcome::Refused(why) = guarded(&plan, f.wt(), None, WAIT).await.unwrap().0 else {
            panic!("not refused")
        };
        assert!(why.contains("a.txt — work"), "{why}");
        assert!(!why.contains(" s —"), "{why}");

        // a reviewer's submodule at a commit no remote has still refuses
        let f = fx();
        at_pr_head(&f);
        sh(
            &f.wt.join("s"),
            &["commit", "-q", "--allow-empty", "-m", "local"],
        );
        let plan = Plan {
            reviewer: true,
            ..f.plan()
        };
        let Outcome::Refused(why) = guarded(&plan, f.wt(), None, WAIT).await.unwrap().0 else {
            panic!("not refused")
        };
        assert!(why.contains(" M s — work"), "{why}");

        // a reviewer's submodule with work beside the PR head still refuses, hook or none:
        // commits on a side branch, an untracked file
        for script in [Some("x.sh"), None] {
            for side in [true, false] {
                let f = fx();
                at_pr_head(&f);
                let s = f.wt.join("s");
                if side {
                    sh(&s, &["checkout", "-qb", "side"]);
                    sh(&s, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                    sh(&s, &["checkout", "-q", "--detach", "HEAD~1"]);
                } else {
                    std::fs::write(s.join("x.txt"), "work\n").unwrap();
                }
                let plan = Plan {
                    script,
                    reviewer: true,
                    ..f.plan()
                };
                let Outcome::Refused(why) = guarded(&plan, f.wt(), None, WAIT).await.unwrap().0
                else {
                    panic!("not refused: {script:?} side={side}")
                };
                assert!(why.contains(" M s — work"), "{why}");
                assert!(f.wt.exists());
            }
        }

        // a reviewer's submodule whose remote cannot be asked still refuses
        let f = fx();
        at_pr_head(&f);
        let s = f.wt.join("s");
        sh(&s, &["remote", "set-url", "origin", "/nonexistent/up"]);
        let plan = Plan {
            reviewer: true,
            ..f.plan()
        };
        let Outcome::Refused(why) = guarded(&plan, f.wt(), None, WAIT).await.unwrap().0 else {
            panic!("not refused")
        };
        assert!(why.contains(" M s — work"), "{why}");
    }

    #[tokio::test]
    async fn no_retire_hook_refuses_a_locked_tree_and_commits_on_no_branch() {
        let f = fx();
        sh(&f.co, &["worktree", "lock", f.wt()]);
        f.dirty();
        let e = guarded(&no_hook(&f), f.wt(), Some(Decide::Delete), WAIT)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("locked"), "{e:#}");
        assert!(f.wt.join("new.txt").exists());

        let f = fx();
        sh(&f.wt, &["checkout", "-q", "--detach"]);
        sh(&f.wt, &["commit", "-q", "--allow-empty", "-m", "detached"]);
        let Outcome::Refused(why) = guarded(&no_hook(&f), f.wt(), Some(Decide::Delete), WAIT)
            .await
            .unwrap()
            .0
        else {
            panic!("not refused")
        };
        assert!(why.contains("commits on no branch"), "{why}");
        assert!(f.wt.exists());
    }

    #[tokio::test]
    async fn keep_removes_nothing_and_runs_no_hook() {
        let f = fx();
        f.dirty();
        assert_eq!(
            guarded(&f.plan(), f.wt(), Some(Decide::Keep), WAIT)
                .await
                .unwrap()
                .0,
            Outcome::Kept
        );
        assert_eq!(f.read("hook-args"), "");
        assert!(f.wt.join("new.txt").exists());
    }

    #[tokio::test]
    async fn delete_tells_the_hook_the_dirt_was_accepted() {
        let f = fx();
        f.dirty();
        assert_eq!(
            guarded(&f.plan(), f.wt(), Some(Decide::Delete), WAIT)
                .await
                .unwrap()
                .0,
            Outcome::Retired
        );
        assert_eq!(
            f.read("hook-args").trim(),
            format!("{} --decide=delete", f.wt())
        );
    }

    #[tokio::test]
    async fn stash_writes_a_patch_that_applies_back_before_the_hook_runs() {
        let f = fx();
        f.dirty();
        std::fs::write(f.wt.join("bin.dat"), [0u8, 1, 0, 255]).unwrap();
        assert!(matches!(
            guarded(&f.plan(), f.wt(), Some(Decide::Stash), WAIT)
                .await
                .unwrap()
                .0,
            Outcome::Stashed(_)
        ));
        assert_eq!(
            f.read("hook-args").trim(),
            format!("{} --decide=delete", f.wt())
        );
        let p: Vec<PathBuf> = std::fs::read_dir(&f.patches)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(p.len(), 1);
        assert!(
            p[0].file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("feat-")
        );
        sh(&f.co, &["switch", "-q", "feat"]);
        sh(&f.co, &["apply", p[0].to_str().unwrap()]);
        assert_eq!(
            std::fs::read_to_string(f.co.join("a.txt")).unwrap(),
            "edited, nowhere else\n"
        );
        assert_eq!(
            std::fs::read(f.co.join("bin.dat")).unwrap(),
            vec![0u8, 1, 0, 255]
        );
    }

    /// #2960: what git was told not to look at is a change like any other: shown without a
    /// decision, in the patch with one, by a script and without.
    #[tokio::test]
    async fn hidden_changes_are_shown_and_go_into_the_patch() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            for script in [true, false] {
                let f = fx();
                sh(&f.wt, &["update-index", flag, "a.txt"]);
                std::fs::write(f.wt.join("a.txt"), "hidden\n").unwrap();
                let plan = if script { f.plan() } else { no_hook(&f) };
                let got = guarded(&plan, f.wt(), None, WAIT).await.unwrap().0;
                let Outcome::Refused(why) = got else {
                    panic!("{flag}: {got:?}")
                };
                assert!(why.contains("a.txt"), "{why}");
                assert!(f.wt.exists(), "{flag}");
                let got = guarded(&plan, f.wt(), Some(Decide::Stash), WAIT)
                    .await
                    .unwrap()
                    .0;
                let Outcome::Stashed(patch) = got else {
                    panic!("{flag}: {got:?}")
                };
                assert!(!f.wt.exists(), "{flag}");
                sh(&f.co, &["switch", "-q", "feat"]);
                sh(&f.co, &["apply", patch.file.to_str().unwrap()]);
                let back = std::fs::read_to_string(f.co.join("a.txt")).unwrap();
                assert_eq!(back, "hidden\n", "{flag}");
            }
        }
    }

    /// #2960: a person's delete goes on, and what `git status` hid from them is saved first and
    /// named; the plain change they could see is not.
    #[tokio::test]
    async fn hidden_changes_are_saved_before_a_persons_delete() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let f = fx();
            sh(&f.wt, &["update-index", flag, "a.txt"]);
            std::fs::write(f.wt.join("a.txt"), "hidden\n").unwrap();
            std::fs::write(f.wt.join("new.txt"), "seen\n").unwrap();
            let (outcome, clean) = guarded(&f.plan(), f.wt(), Some(Decide::Delete), WAIT)
                .await
                .unwrap();
            assert_eq!(outcome, Outcome::Retired);
            let patches: Vec<PathBuf> = std::fs::read_dir(&f.patches)
                .map(|d| d.map(|e| e.unwrap().path()).collect())
                .unwrap_or_default();
            assert_eq!(patches.len(), 1, "{flag}");
            let said = clean.text();
            assert!(said.contains("a.txt"), "{said}");
            assert!(said.contains(patches[0].to_str().unwrap()), "{said}");
            let patch = std::fs::read_to_string(&patches[0]).unwrap();
            assert!(
                patch.contains("+hidden") && !patch.contains("seen"),
                "{patch}"
            );
        }
    }

    /// #2960: a delete whose hidden change cannot be saved takes nothing.
    #[tokio::test]
    async fn hidden_changes_that_cannot_be_saved_keep_the_tree_from_a_delete() {
        let f = fx();
        sh(&f.wt, &["update-index", "--assume-unchanged", "a.txt"]);
        std::fs::write(f.wt.join("a.txt"), "hidden\n").unwrap();
        std::fs::write(&f.patches, "a file where the folder goes").unwrap();
        let got = guarded(&f.plan(), f.wt(), Some(Decide::Delete), WAIT)
            .await
            .unwrap()
            .0;
        assert!(matches!(got, Outcome::Refused(_)), "{got:?}");
        assert!(f.wt.exists());
        assert_eq!(f.read("hook-args"), "");
    }

    /// #2960: an agent's extra tree goes by the same rule.
    #[tokio::test]
    async fn hidden_changes_of_an_extra_tree_are_stashed() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let f = fx();
            with_origin(&f);
            let check = extra_tree(&f, "dv-1-check");
            sh(&check, &["update-index", flag, "a.txt"]);
            std::fs::write(check.join("a.txt"), "hidden\n").unwrap();
            let trees = [check.clone()];
            let mut plan = no_hook(&f);
            plan.extra = &trees;
            let (_, clean) = guarded(&plan, f.wt(), Some(Decide::Stash), WAIT)
                .await
                .unwrap();
            assert!(!check.exists(), "{clean:?}");
            let patch = std::fs::read_dir(&f.patches)
                .into_iter()
                .flatten()
                .flatten()
                .find(|e| e.file_name().to_string_lossy().starts_with("dv-1-check"))
                .unwrap_or_else(|| panic!("{flag}: no patch, {clean:?}"));
            let text = std::fs::read_to_string(patch.path()).unwrap();
            assert!(text.contains("+hidden"), "{text}");
        }
    }

    /// #2960: a file marked assume-unchanged and gone is a deletion; one left out by a sparse
    /// checkout is none, and that tree goes.
    #[tokio::test]
    async fn hidden_deletion_is_a_change_and_a_sparse_checkout_is_none() {
        let f = fx();
        sh(&f.wt, &["update-index", "--assume-unchanged", "a.txt"]);
        std::fs::remove_file(f.wt.join("a.txt")).unwrap();
        let got = guarded(&f.plan(), f.wt(), None, WAIT).await.unwrap().0;
        assert!(matches!(got, Outcome::Refused(_)), "{got:?}");

        let f = fx();
        sh(&f.wt, &["sparse-checkout", "set", "--no-cone", "/nothing"]);
        assert!(!f.wt.join("a.txt").exists());
        let got = guarded(&no_hook(&f), f.wt(), None, WAIT).await.unwrap().0;
        assert_eq!(got, Outcome::Retired);
    }

    /// #2960: the repositories inside a tree are asked themselves; their parent says nothing.
    #[test]
    fn hidden_changes_in_a_repository_inside_keep_the_tree() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let f = fx();
            with_origin(&f);
            let origin = f.co.parent().unwrap().join("o.git");
            std::fs::write(f.co.join(".git/info/exclude"), "in/\n").unwrap();
            sh(
                &f.wt,
                &["clone", "-q", "-b", "main", origin.to_str().unwrap(), "in"],
            );
            let inner = f.wt.join("in");
            assert!(repos_pushed(&f.wt, false).is_ok());
            sh(&inner, &["update-index", flag, "a.txt"]);
            std::fs::write(inner.join("a.txt"), "hidden\n").unwrap();
            assert!(repos_pushed(&f.wt, false).is_err(), "{flag}");
        }
    }

    #[tokio::test]
    async fn stash_refuses_what_a_patch_cannot_carry_and_removes_nothing() {
        let f = fx();
        sh(&f.wt, &["init", "-q", "nested"]);
        std::fs::write(f.wt.join("nested/w.txt"), "w\n").unwrap();
        let Outcome::Refused(why) = guarded(&f.plan(), f.wt(), Some(Decide::Stash), WAIT)
            .await
            .unwrap()
            .0
        else {
            panic!("not refused")
        };
        assert!(why.contains("nested/"), "{why}");
        assert!(!f.patches.exists());
        assert_eq!(f.read("hook-args"), "");
    }

    #[tokio::test]
    async fn a_status_git_cannot_read_is_refused_never_clean() {
        let f = fx();
        let gd = git(&f.wt, &["rev-parse", "--absolute-git-dir"]).unwrap();
        std::fs::write(Path::new(gd.trim()).join("index"), "junk").unwrap();
        let Outcome::Refused(why) = guarded(&f.plan(), f.wt(), Some(Decide::Delete), WAIT)
            .await
            .unwrap()
            .0
        else {
            panic!("not refused")
        };
        assert!(why.contains("could not be read"), "{why}");
        assert_eq!(f.read("hook-args"), "");
    }

    #[tokio::test]
    async fn two_retires_of_one_tree_one_removes_it_and_the_other_finds_it_gone() {
        let f = fx_hook("sleep 1");
        let (p1, p2) = (f.plan(), f.plan());
        let both = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(
                guarded(&p1, f.wt(), None, WAIT),
                guarded(&p2, f.wt(), None, WAIT)
            )
        })
        .await
        .expect("a retire hung");
        let mut got = vec![both.0.unwrap().0, both.1.unwrap().0];
        got.sort_by_key(|o| format!("{o:?}"));
        assert_eq!(got, vec![Outcome::Gone, Outcome::Retired]);
        assert_eq!(f.read("hook-args").lines().count(), 1, "the hook ran twice");
    }

    #[tokio::test]
    async fn a_hook_child_left_running_with_the_inherited_fd_does_not_keep_the_lock() {
        // The fd is the held open file; unlocking it (Held's drop) releases the flock for every
        // process sharing it, so a background child the hook leaves behind holds nothing.
        let f = fx_hook("sleep 5 &");
        assert_eq!(
            guarded(&f.plan(), f.wt(), None, WAIT).await.unwrap().0,
            Outcome::Retired
        );
        let common = f.co.join(".git");
        crate::lock::lock_file(&common.join(REPO_LOCK), Duration::ZERO, "test")
            .await
            .expect("the repository lock is still held");
    }

    #[tokio::test]
    async fn stash_keeps_bytes_that_are_not_utf8_and_ignores_colour_and_prefix_config() {
        let f = fx();
        sh(&f.co, &["config", "color.ui", "always"]);
        sh(&f.co, &["config", "diff.noprefix", "true"]);
        let latin1 = b"caf\xe9, na\xefve\n".to_vec();
        std::fs::write(f.wt.join("a.txt"), &latin1).unwrap();
        std::fs::write(f.wt.join("l1.txt"), &latin1).unwrap();
        assert!(matches!(
            guarded(&f.plan(), f.wt(), Some(Decide::Stash), WAIT)
                .await
                .unwrap()
                .0,
            Outcome::Stashed(_)
        ));
        let p = std::fs::read_dir(&f.patches)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        sh(&f.co, &["switch", "-q", "feat"]);
        sh(&f.co, &["apply", p.to_str().unwrap()]);
        assert_eq!(std::fs::read(f.co.join("a.txt")).unwrap(), latin1);
        assert_eq!(std::fs::read(f.co.join("l1.txt")).unwrap(), latin1);
    }

    #[tokio::test]
    async fn a_tree_already_gone_runs_no_hook() {
        let f = fx();
        sh(&f.co, &["worktree", "remove", f.wt()]);
        assert_eq!(
            guarded(&f.plan(), f.wt(), None, WAIT).await.unwrap().0,
            Outcome::Gone
        );
        assert_eq!(f.read("hook-args"), "");
    }

    #[tokio::test]
    async fn a_retire_takes_the_claude_leftovers_the_plan_names() {
        let f = fx();
        let root = f.co.parent().unwrap();
        let name = crate::transcripts::encode(&crate::scan::real(f.wt()));
        let folders = [
            root.join("cc/projects").join(&name),
            root.join("scratch").join(&name),
        ];
        for d in &folders {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("s.jsonl"), "x".repeat(64)).unwrap();
        }
        let held: u64 = folders.iter().map(|d| crate::tmpdir::sizes(d).disk).sum();
        let plan = Plan {
            transcripts: &folders,
            devin: &[],
            ..f.plan()
        };
        let (outcome, clean) = guarded(&plan, f.wt(), None, WAIT).await.unwrap();
        assert_eq!(outcome, Outcome::Retired);
        for d in &folders {
            assert!(!d.exists(), "{} still there", d.display());
        }
        assert_eq!(clean.transcripts_freed, held);
        let t = clean.text();
        assert!(t.contains("transcripts freed"), "{t}");
    }

    /// #1452: once retired, each of the agent's sessions is deleted with `devin rm`; a
    /// plan that names none runs nothing.
    #[tokio::test]
    async fn a_retire_deletes_the_devin_sessions_the_plan_names() {
        let f = fx();
        let bin = crate::devin::cli_dir()
            .unwrap()
            .join("_versions/current/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log = bin.join("asked");
        std::fs::write(
            bin.join("devin"),
            format!("#!/bin/sh\necho \"$@\" >> {}\n", log.display()),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("devin"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let db = crate::devin::tests::test_db(&crate::devin::cli_dir().unwrap());
        db.execute(
            "insert or replace into sessions values ('bright-cockroach', '/wt', 1, 2)",
            [],
        )
        .unwrap();
        let ids = ["bright-cockroach".to_string()];
        let plan = Plan {
            devin: &ids,
            ..f.plan()
        };
        let (outcome, _) = guarded(&plan, f.wt(), None, WAIT).await.unwrap();
        assert_eq!(outcome, Outcome::Retired);
        // The retire does not wait for the delete.
        for _ in 0..1000 {
            if std::fs::read_to_string(&log).is_ok_and(|s| s.contains("bright-cockroach\n")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Other tests share this fake Devin and its log.
        let asked = std::fs::read_to_string(&log).unwrap();
        assert!(asked.contains("rm --force bright-cockroach\n"), "{asked}");
    }

    #[tokio::test]
    async fn a_retire_keeps_a_leftover_whose_name_also_encodes_a_live_path() {
        let f = fx();
        let root = f.co.parent().unwrap();
        // `-…-a-b` also encodes `<root>/a-b` — a live checkout, say the main one the name
        // resolves to while its `a/b` branch worktree is gone.
        std::fs::create_dir(root.join("a-b")).unwrap();
        let folder = root
            .join("cc/projects")
            .join(crate::transcripts::encode(&crate::scan::real(
                &root.join("a/b").to_string_lossy(),
            )));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("s.jsonl"), "x".repeat(64)).unwrap();
        let plan = Plan {
            transcripts: std::slice::from_ref(&folder),
            devin: &[],
            ..f.plan()
        };
        let (outcome, clean) = guarded(&plan, f.wt(), None, WAIT).await.unwrap();
        assert_eq!(outcome, Outcome::Retired);
        assert!(folder.is_dir(), "a decoding still lives: kept");
        assert_eq!(clean.transcripts_freed, 0);
    }

    #[test]
    fn checkout_for_takes_the_connected_one_else_only_a_checkout_of_the_same_repo() {
        let f = fx();
        sh(
            &f.co,
            &["remote", "add", "origin", "git@github.com:o/r.git"],
        );
        let other = PathBuf::from("/elsewhere");
        assert_eq!(
            checkout_for("o/r", Some(other.clone()), Some(f.co.clone())).unwrap(),
            other
        );
        assert_eq!(checkout_for("o/r", None, Some(f.co.clone())).unwrap(), f.co);
        let e = checkout_for("o/other", None, Some(f.co.clone()))
            .unwrap_err()
            .to_string();
        assert!(e.contains("not a checkout of o/other"), "{e}");
        assert!(checkout_for("o/r", None, None).is_err());
    }

    #[test]
    fn patches_dir_is_absolute_home_relative_or_the_data_dir() {
        let (home, data) = (Path::new("/h"), Path::new("/d"));
        assert_eq!(
            patches_dir(None, Some(home), data).unwrap(),
            PathBuf::from("/d/retired-patches")
        );
        assert_eq!(
            patches_dir(Some("~/p"), Some(home), data).unwrap(),
            PathBuf::from("/h/p")
        );
        assert_eq!(
            patches_dir(Some("/abs"), Some(home), data).unwrap(),
            PathBuf::from("/abs")
        );
        assert!(patches_dir(Some("rel"), Some(home), data).is_err());
        assert!(patches_dir(Some("~/p"), None, data).is_err());
    }

    #[test]
    fn pane_step_closes_an_up_agents_pane_and_refuses_when_it_cannot() {
        let s = &Mux::herdr("/sock");
        assert_eq!(
            pane_step(false, None, None),
            Ok(None),
            "an agent that is down needs nothing"
        );
        assert_eq!(pane_step(true, Some("p1"), Some(s)), Ok(Some(("p1", s))));
        assert!(
            pane_step(true, Some("p1"), None)
                .unwrap_err()
                .contains("no herdr here")
        );
        assert!(
            pane_step(true, None, Some(s))
                .unwrap_err()
                .contains("no pane")
        );
    }

    /// STEER (c) of #449: retire takes the owner's `run --detach` group by pgid and its
    /// other marked strays by identity — and leaves an unmarked process standing.
    #[cfg(unix)]
    #[tokio::test]
    async fn stop_detached_takes_the_group_and_marked_strays_leaving_the_unmarked() {
        use std::os::unix::process::CommandExt;
        let spawn_sleep = |arg: &str| {
            std::process::Command::new("sleep")
                .arg(arg)
                .process_group(0)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut leader = spawn_sleep("30"); // the recorded `run --detach` leader
        let mut unmarked = spawn_sleep("30"); // nobody's — stands
        let leader_pid = leader.id();
        // The marked stray, double-forked as a real leaked process is: reparented to
        // init, its cwd a tree the agent's spawn recorded — an inherited job mark outside
        // the recorded group signals only where the agent ran.
        let wt = tempfile::tempdir().unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", "nohup sleep 30 >/dev/null 2>&1 & echo $!"])
            .current_dir(wt.path())
            .output()
            .unwrap();
        let stray_pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let procs = tokio::task::spawn_blocking(crate::scan::Procs::read)
            .await
            .unwrap();
        let started = procs
            .0
            .get(&leader_pid)
            .and_then(|p| p.started)
            .expect("leader in the table");
        let mut s = crate::state::State::default();
        s.detached.insert(
            format!("h:{leader_pid}"),
            crate::state::Detached {
                host: "h".into(),
                pid: leader_pid,
                agent: "agent:h/s/r-1".into(),
                cmd: Some("sleep 30".into()),
                started,
                since: chrono::Utc::now(),
                confirmed: true,
                sid: None,
            },
        );
        // The stray's cwd is a tree the agent ran in: its spawn's result records it.
        s.spawns.insert(
            "e1".into(),
            crate::state::Spawn::requested(
                serde_json::from_value(serde_json::json!({
                    "name": "r-1", "agent": "agent:h/s/r-1", "host": "h", "session": "s",
                    "repo": "o/r", "branch": "b", "profile": "p", "brief": "x", "why": "t"
                }))
                .unwrap(),
                "agent:h/s/lead".into(),
                "p".into(),
                chrono::Utc::now(),
            )
            .with_answer_for_test(
                Some(crate::event::SpawnResult {
                    branch: None,
                    agent: "agent:h/s/r-1".into(),
                    ok: true,
                    pane: None,
                    worktree: Some(wt.path().to_string_lossy().into_owned()),
                    error: None,
                    model: None,
                }),
                Some(chrono::Utc::now()),
            ),
        );
        // The leader and the marked stray read `AGENT_FLEET_JOB` of the agent: the record
        // is honored only while the leader's env carries it.
        let env = move |pid| {
            (pid == stray_pid || pid == leader_pid).then_some(crate::scan::Marks {
                agent: Some("agent:h/s/r-1".into()),
                pane: None,
            })
        };
        let notes = stop_detached_in(&s, "h", "agent:h/s/r-1", &env).await;
        assert!(
            notes.iter().any(|n| n.contains("stopped group")),
            "{notes:?}"
        );
        let _ = leader.wait(); // it stays a zombie until reaped
        assert!(!crate::scan::alive(leader_pid));
        assert!(!crate::scan::alive(stray_pid), "{notes:?}");
        assert!(
            crate::scan::alive(unmarked.id()),
            "an unmarked process is nobody's to stop"
        );
        let _ = unmarked.kill();
        let _ = unmarked.wait();
    }
}
#[cfg(test)]
pub(crate) mod dev_service_tests {
    use super::tests::{Fx, fx};
    use super::*;
    use std::os::unix::process::CommandExt;

    /// A `dev up` service with its cwd in `cwd`: a group of its own, reaped as soon as it
    /// ends. Its pid and recorded start.
    pub(crate) struct Service {
        pid: u32,
        started: chrono::DateTime<chrono::Utc>,
    }

    impl Service {
        pub(crate) fn start(cwd: &Path) -> Self {
            let mut child = std::process::Command::new("sleep")
                .arg("60")
                .current_dir(cwd)
                .process_group(0)
                .spawn()
                .unwrap();
            let pid = child.id();
            std::thread::spawn(move || child.wait());
            let started = crate::scan::Procs::read().0[&pid].started.unwrap();
            Self { pid, started }
        }

        pub(crate) fn up(&self) -> bool {
            // SAFETY: signal 0 only checks that the group exists.
            (unsafe { libc::kill(-(self.pid as i32), 0) }) == 0
        }
    }

    impl Drop for Service {
        fn drop(&mut self) {
            if self.up() {
                // SAFETY: the group this test started and still finds running.
                unsafe { libc::kill(-(self.pid as i32), libc::SIGKILL) };
            }
        }
    }

    /// The dev claims of one test, read by `dev::retire_dir` on this thread.
    pub(crate) fn claims() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        crate::dev::TEST_DIR.set(Some(d.path().to_path_buf()));
        d
    }

    pub(crate) fn record(dir: &tempfile::TempDir, slot: u32, root: &str, s: &Service) {
        crate::dev::record_for_test(dir.path(), slot, root, "hub", s.pid, s.started);
    }

    /// `f`'s plan with no `retire` hook and nobody keeping anything.
    fn plain(f: &Fx) -> Plan<'_> {
        Plan {
            script: None,
            unhooked: None,
            protect: Some(Box::new(|_: &crate::scan::Procs, _: u32| false)),
            ..f.plan()
        }
    }

    async fn refusal(plan: &Plan<'_>, wt: &str) -> String {
        match guarded(plan, wt, None, Duration::from_secs(5))
            .await
            .unwrap()
            .0
        {
            Outcome::Refused(why) => why.to_string(),
            other => panic!("not refused: {other:?}"),
        }
    }

    #[tokio::test]
    async fn retire_stops_the_recorded_service_of_the_tree_it_removes() {
        let (f, dev) = (fx(), claims());
        let s = Service::start(Path::new(f.wt()));
        record(&dev, 1, f.wt(), &s);
        let (outcome, clean) = guarded(&plain(&f), f.wt(), None, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(outcome, Outcome::Retired);
        assert_eq!(clean.stopped, "stopped dev services: hub");
        assert!(!s.up() && !Path::new(f.wt()).exists());
    }

    #[tokio::test]
    async fn a_reused_pid_is_not_stopped_and_the_refusal_names_dev_down() {
        let (f, dev) = (fx(), claims());
        let s = Service::start(Path::new(f.wt()));
        let earlier = s.started - chrono::Duration::seconds(60);
        crate::dev::record_for_test(dev.path(), 1, f.wt(), "hub", s.pid, earlier);
        let why = refusal(&plain(&f), f.wt()).await;
        assert!(why.contains("`./dev down --release`"), "{why}");
        assert!(s.up() && Path::new(f.wt()).exists());
    }

    #[tokio::test]
    async fn a_retire_refused_for_another_reason_stops_nothing() {
        let (f, dev) = (fx(), claims());
        let s = Service::start(Path::new(f.wt()));
        record(&dev, 1, f.wt(), &s);
        // Somebody else's process in the tree.
        let other = Service::start(Path::new(f.wt()));
        let why = refusal(&plain(&f), f.wt()).await;
        assert!(why.contains("has processes in it"), "{why}");
        assert!(s.up() && other.up());
        drop(other);
        // Uncommitted work.
        std::fs::write(Path::new(f.wt()).join("a.txt"), "changed\n").unwrap();
        refusal(&plain(&f), f.wt()).await;
        assert!(s.up() && Path::new(f.wt()).exists());
    }

    #[tokio::test]
    async fn the_read_before_a_pane_closes_allows_the_trees_own_service_and_stops_nothing() {
        let (f, dev) = (fx(), claims());
        let s = Service::start(Path::new(f.wt()));
        let state = crate::state::State::default();
        let closing = Closing {
            state: &state,
            host: "h",
            agents: Vec::new(),
            panes: Vec::new(),
            sock: None,
            rule: false,
        };
        let why = clear_to_close(&plain(&f), f.wt(), &closing).await;
        assert!(why.is_err(), "no record: {why:?}");
        record(&dev, 1, f.wt(), &s);
        let cleared = clear_to_close(&plain(&f), f.wt(), &closing).await;
        assert_eq!(cleared, Ok(Vec::new()));
        assert!(s.up());
    }

    #[tokio::test]
    async fn another_trees_service_and_a_kept_one_are_left_alone() {
        let (f, dev) = (fx(), claims());
        let elsewhere = tempfile::tempdir().unwrap();
        let theirs = Service::start(elsewhere.path());
        record(&dev, 2, elsewhere.path().to_str().unwrap(), &theirs);
        let s = Service::start(Path::new(f.wt()));
        record(&dev, 1, f.wt(), &s);
        let kept = s.pid;
        let plan = Plan {
            protect: Some(Box::new(move |_: &crate::scan::Procs, p: u32| p == kept)),
            ..plain(&f)
        };
        refusal(&plan, f.wt()).await;
        assert!(s.up() && theirs.up());
        let (outcome, _) = guarded(&plain(&f), f.wt(), None, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(outcome, Outcome::Retired);
        assert!(!s.up() && theirs.up());
    }

    #[tokio::test]
    async fn a_retire_script_judges_first_and_what_it_leaves_running_is_stopped_after() {
        let (f, dev) = (fx(), claims());
        let s = Service::start(Path::new(f.wt()));
        record(&dev, 1, f.wt(), &s);
        let plan = Plan {
            protect: plain(&f).protect,
            ..f.plan()
        };
        let hook = f.co.join(plan.script.unwrap());
        let script = std::fs::read_to_string(&hook).unwrap();
        crate::write_script(&hook, "#!/bin/sh\nexit 1\n");
        let got = guarded(&plan, f.wt(), None, Duration::from_secs(5)).await;
        assert!(!matches!(got, Ok((Outcome::Retired, _))), "{got:?}");
        assert!(s.up() && Path::new(f.wt()).exists());
        crate::write_script(&hook, &script);
        let (outcome, clean) = guarded(&plan, f.wt(), None, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(outcome, Outcome::Retired);
        assert!(
            clean.stopped.ends_with("stopped dev services: hub"),
            "{clean:?}"
        );
        assert!(!s.up());
    }

    /// #2193: an adopted agent's retire closes its pane. A taken chat's refuses, so the retire
    /// fails and the chat stays as it was.
    #[tokio::test]
    async fn retiring_a_taken_chat_closes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (url, seen) = crate::mux::serve(|_, _| {
            Some(serde_json::json!({"thread": {"status": "completed", "archived": false}}))
        })
        .await;
        std::fs::write(dir.path().join("tok"), "tok\n").unwrap();
        let chats = serde_json::json!({"version": 1, "chats": [{"name": "mine", "session": "s",
            "program": "claude", "url": url, "token_file": dir.path().join("tok"),
            "thread": "mcp:mine"}]});
        std::fs::write(dir.path().join("taken-chats.json"), chats.to_string()).unwrap();
        let port = Mux::herdr(dir.path().join("none")).with_seat(dir.path(), "s", "i");
        // The list is read first, as a host does before it knows the pane.
        let get = serde_json::json!({ "target": "t3chat-mine" });
        crate::mux::herdr_call(&port, "agent.get", get)
            .await
            .unwrap();

        let closed = close_leftover(
            &Default::default(),
            "agent:h/s/mine",
            "t3chat-mine",
            &port,
            false,
        )
        .await;
        assert!(closed.is_err(), "{closed:?}");
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|(tool, _)| tool == "t3_thread_read")
        );
    }
}
