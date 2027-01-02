//! `dev ls` and `dev clean`: the worktrees and local branches of every repository
//! connected on this machine, and which of them are finished.
//!
//! A local branch is stale when its tip is safe somewhere else: it is the head of one of your
//! merged or closed PRs (`pr`), an ancestor of the default branch (`in main`), or contained in
//! `origin/<branch>` (`pushed`). A branch with an open PR is never stale, and local-only commits
//! are never deleted. Only `pr` retires a worktree: one just made off main is `in main` too.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::retire::containers::Looks;
use crate::scan::Procs;
use crate::state::{State, worktree_key};
use crate::sweep::Keep;
use crate::tui::Fleet;

pub(crate) use crate::forge::merged_prs_of;
pub use crate::forge::{Head as OpenHead, Pr};

/// Why `branch` at `tip` may be deleted, or `None` to keep it. `in_main`: the tip is an ancestor
/// of the default branch; `pushed`: `origin/<branch>` contains it; `behind`: its commits are on
/// no remote and `in_merged_pr` finds them all in a merged PR of the branch.
pub fn stale(
    branch: &str,
    tip: &str,
    prs: &[Pr],
    in_main: bool,
    pushed: bool,
    behind: impl FnOnce() -> bool,
) -> Option<&'static str> {
    let mine = || prs.iter().filter(|p| p.branch == branch);
    if mine().any(|p| p.state == "OPEN") {
        None
    } else if mine().any(|p| p.tip == tip) || behind() {
        // Before `in main`: a PR merged with a merge commit has its tip in main too, and is done.
        Some("pr")
    } else if in_main {
        Some("in main")
    } else if pushed {
        Some("pushed")
    } else {
        None
    }
}

/// What is known of a repository's open pull requests when branches are judged (#2141).
enum Open {
    /// Every open one, anyone's.
    Known(Vec<OpenHead>),
    /// fleet.toml says it has no forge, so there is none.
    NoForge,
    /// The list could not be had: any branch may have one.
    Unknown,
}

struct Listed {
    /// Your own, which prove what was merged: a list cut short only proves less.
    prs: Vec<Pr>,
    open: Open,
    /// Why branches are kept, in one line.
    note: Option<String>,
}

/// The pull requests of `slug` as `forge` allows them to be asked; `ask` gives your own and
/// every open one.
fn listed(
    forge: crate::forge::Forge,
    slug: &str,
    ask: impl FnOnce() -> (Result<Vec<Pr>>, Result<Vec<OpenHead>>),
) -> Listed {
    use crate::forge::Forge;
    let (prs, open, note) = match forge {
        Forge::None => (Vec::new(), Open::NoForge, None),
        Forge::Elsewhere => {
            let note = format!(
                "branches kept: {slug} is not on GitHub as far as this machine can tell; if it has no forge, say so in fleet.toml: [forge.\"{slug}\"] kind = \"none\""
            );
            (Vec::new(), Open::Unknown, Some(note))
        }
        Forge::GitHub => match ask() {
            (Ok(prs), Ok(heads)) => (prs, Open::Known(heads), None),
            (Err(e), _) | (_, Err(e)) => {
                let e = format!("{e:#}").replace('\n', " ");
                let note = format!("branches kept: the PR list could not be had ({e})");
                (Vec::new(), Open::Unknown, Some(note))
            }
        },
    };
    Listed { prs, open, note }
}

/// [`stale`], as far as what is known of open pull requests lets a branch go: with any open one,
/// or none to be had, it stays; with no forge only git's proof that the work is in the default
/// branch counts.
fn finished(
    of: &Listed,
    branch: &str,
    tip: &str,
    in_main: bool,
    pushed: bool,
    behind: impl FnOnce() -> bool,
) -> Option<&'static str> {
    match &of.open {
        Open::Unknown => None,
        Open::NoForge => in_main.then_some("in main"),
        Open::Known(heads) if heads.iter().any(|h| h.branch == branch) => None,
        Open::Known(_) => stale(branch, tip, &of.prs, in_main, pushed, behind),
    }
}

/// The default branch of a repository with no `origin`: its own `main`, else `master`.
fn local_default(dir: &Path) -> Option<&'static str> {
    if git(dir, &["remote", "get-url", "origin"]).is_some() {
        return None;
    }
    ["main", "master"].into_iter().find(|b| {
        let branch = format!("refs/heads/{b}");
        git(dir, &["rev-parse", "-q", "--verify", &branch]).is_some()
    })
}

/// Whether every commit up to `tip` is in a merged PR of `branch`: `tip` is that PR's head or
/// an ancestor of it (#1896; GitHub may add commits to a branch after the last push). Only the
/// PR's own head commit proves it, fetched from `refs/pull/<n>/head` when the repository lacks
/// it. `Err`: a head could not be read, which proves nothing. A closed PR, and a PR of another
/// branch, prove nothing here.
pub(crate) fn in_merged_pr(
    tree: &Path,
    branch: &str,
    tip: &str,
    prs: &[Pr],
) -> Result<bool, String> {
    in_merged_pr_by(tree, branch, tip, prs, &|tree, pr| {
        fetch_pr_head(tree, pr, GIT_LIMIT);
    })
}

/// [`in_merged_pr`] with what fetches a pull request's head.
pub(crate) fn in_merged_pr_by(
    tree: &Path,
    branch: &str,
    tip: &str,
    prs: &[Pr],
    fetch: &dyn Fn(&Path, u64),
) -> Result<bool, String> {
    let has = |sha: &str| git(tree, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_some();
    let mut unread = Ok(false);
    for p in prs
        .iter()
        .filter(|p| p.state == "MERGED" && p.branch == branch)
    {
        if p.tip == tip {
            return Ok(true);
        }
        if !p.tip.bytes().all(|b| b.is_ascii_hexdigit()) {
            unread = Err(format!("PR #{}'s head is no commit id", p.number));
            continue;
        }
        if !has(&p.tip) {
            fetch(tree, p.number);
            if !has(&p.tip) {
                unread = Err(format!("PR #{}'s head could not be fetched", p.number));
                continue;
            }
        }
        // A replace ref must not make up the ancestry.
        let args = [
            "--no-replace-objects",
            "merge-base",
            "--is-ancestor",
            tip,
            &p.tip,
        ];
        if git(tree, &args).is_some() {
            return Ok(true);
        }
    }
    unread
}

/// Fetches PR `number`'s head commit from `origin`, moving no ref. The caller looks for the
/// commit; false: `origin` gave none.
pub(crate) fn fetch_pr_head(tree: &Path, number: u64, limit: std::time::Duration) -> bool {
    let head = format!("refs/pull/{number}/head");
    let mut c = crate::git::untrusted(
        tree,
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "origin",
            &head,
        ],
    );
    c.env("GIT_TERMINAL_PROMPT", "0");
    crate::kill::limited_sync(c, limit).is_ok_and(|o| o.status.success())
}

/// What a removal is judged on: this fleet's state, and the other instances' on this machine.
pub(crate) struct Ownership {
    pub state: State,
    /// Each other instance that has a fleet, by name; an `Err` could not be read.
    others: Others,
    /// The extra trees any instance attributes to an agent.
    attribution: Result<crate::sweep::Attribution>,
    /// The checkout of every connected repository, of any instance.
    checkouts: Result<Vec<PathBuf>>,
    /// The trees a person answered "keep" for, to any instance (`scan::real`).
    pub kept: Kept,
}

impl Ownership {
    pub(crate) fn new(
        state: State,
        others: Others,
        attribution: Result<crate::sweep::Attribution>,
        checkouts: Result<Vec<PathBuf>>,
        kept: Kept,
    ) -> Self {
        Self {
            state,
            others,
            attribution,
            checkouts,
            kept,
        }
    }
}

/// Reads it, with `Fleet::snapshot`'s note. An unreadable state of this fleet is an error, never
/// an empty fleet: only proof that there was never a fleet reads as no agents.
pub(crate) async fn ownership(fleet: &impl Fleet) -> Result<(Ownership, Option<String>)> {
    let (state, note) = match fleet.snapshot().await {
        Err(_) if fleet.never_had_fleet() => (State::default(), None),
        read => read?,
    };
    let others = fleet.other_states().await;
    let (attribution, checkouts) = (fleet.attribution(), fleet.checkouts());
    let kept = fleet.kept(&state, &others);
    Ok((
        Ownership::new(state, others, attribution, checkouts, kept),
        note,
    ))
}

/// Whether none of `dirs` holds any file a hub, a host or a join leaves. A stat error is no proof.
pub(crate) fn no_fleet_files(dirs: &[PathBuf]) -> bool {
    dirs.iter().all(|dir| {
        let p = crate::client::Paths { dir: dir.clone() };
        [p.token(), p.hub_file(), p.hub_db(), p.replica(), p.spool()]
            .iter()
            .all(|f| matches!(f.try_exists(), Ok(false)))
    })
}

/// The tree at `path`, as the ownership table sees it (`tree.rs`): held while a worker is in it;
/// else read from the spawn records that name it and the persisted retirement state, so a tree
/// a spawn claims or boots, or a retire owns, is not dead however empty its worker list is. A
/// tree no spawn names is the user's own: dead as of now (a branch finished by hand has no
/// death time to wait for). A marker's agent is an owner too: one the state does not know makes
/// the tree `Foreign`, which nothing retires.
pub(crate) fn tree_at(
    s: &State,
    host: &str,
    path: &str,
    agents: &[String],
    now: chrono::DateTime<chrono::Utc>,
    marked_agent: &dyn Fn(&str) -> Option<String>,
) -> crate::tree::Tree {
    use crate::tree::Tree;
    if !agents.is_empty() {
        return Tree::Held {
            owners: agents.iter().cloned().collect(),
        };
    }
    let mark = marked_agent(path).map(|agent| (path.to_string(), agent));
    let owners = crate::tree::owners(s, host, &crate::scan::real, mark)
        .remove(path)
        .unwrap_or_default();
    let derived = if owners.is_empty() {
        Tree::Dead { since: now }
    } else {
        crate::tree::tree_of(s, &owners, now)
    };
    crate::tree::owned(s, host, path, derived)
}

/// Why the worktree at `path` must stay even when its branch is finished; `None` when it may go.
/// `lock` is already said (`lock_note`); `guarded` are processes clean must not stop.
fn blocked(
    main: bool,
    here: bool,
    lock: Option<String>,
    tree: &crate::tree::Tree,
    dirty: usize,
    guarded: &[String],
) -> Option<String> {
    if main {
        Some("main checkout".into())
    } else if lock.is_some() {
        lock
    } else if here {
        Some("you are in it".into())
    } else if !crate::tree::may_retire(tree, chrono::Utc::now(), chrono::Duration::zero()) {
        Some(match tree {
            crate::tree::Tree::Held { owners } => {
                let names: Vec<&str> = owners.iter().map(|a| crate::agent_id::short(a)).collect();
                format!("{} works in it", names.join(", "))
            }
            crate::tree::Tree::Claimed { .. } | crate::tree::Tree::Booting { .. } => {
                "a spawn claims it".into()
            }
            crate::tree::Tree::Retiring { .. } => "a retire owns it".into(),
            _ => UNPROVEN.into(),
        })
    } else if dirty > 0 {
        Some(format!("{dirty} uncommitted files"))
    } else if !guarded.is_empty() {
        Some(format!(
            "{} runs in it (an agent's or yours)",
            guarded.join(", ")
        ))
    } else {
        None
    }
}

/// The agent the marker of the tree at `path` names, and why that marker keeps the tree when
/// this fleet's state does not know the agent. An agent proven gone (`marker_holds`) is named no
/// more: `(None, None)`, as for a tree with no marker.
fn marker_of(own: &Ownership, path: &str) -> (Option<String>, Option<String>) {
    let Some(agent) = crate::scan::marked_agent(path) else {
        return (None, None);
    };
    if knows(&own.state, &agent) {
        return (Some(agent), None);
    }
    match marker_holds(own, path, &agent) {
        Some(why) => (Some(agent), Some(why)),
        None => (None, None),
    }
}

/// Why the marker of `agent`, which this fleet's state does not know, still keeps the tree at
/// `path`; `None` once the agent is proven gone: the marker is older than the state remembers a
/// spawn, and no instance on this machine knows the agent (an up agent is never forgotten).
fn marker_holds(own: &Ownership, path: &str, agent: &str) -> Option<String> {
    let name = crate::agent_id::short(agent);
    let written = crate::scan::worktree_gitdir(path)
        .and_then(|d| std::fs::metadata(d.join(crate::scan::SPAWN_MARK)).ok())
        .and_then(|m| m.modified().ok());
    let age = written.map(|t| chrono::Utc::now() - chrono::DateTime::<chrono::Utc>::from(t));
    if age.is_none_or(|age| age <= crate::state::SPAWN_KEPT + crate::state::MARK_MARGIN) {
        return Some(format!(
            "marked for {name}, which the fleet state does not know, too recently to be gone"
        ));
    }
    let others = match &own.others {
        Ok(others) => others,
        Err(e) => {
            return Some(format!(
                "marked for {name}, and the other instances cannot be listed: {e:#}"
            ));
        }
    };
    others.iter().find_map(|(instance, state)| match state {
        Ok(s) if knows(s, agent) => Some(format!(
            "marked for {name}, an agent of instance {instance}"
        )),
        Ok(_) => None,
        Err(e) => Some(format!(
            "marked for {name}, and instance {instance} cannot be read: {e:#}"
        )),
    })
}

const UNPROVEN: &str = "its owner is not proven dead";

/// `path` → lock reason (maybe empty) of each locked worktree in `git worktree list --porcelain`.
fn locks(list: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for block in list.split("\n\n") {
        let path = block.lines().find_map(|l| l.strip_prefix("worktree "));
        let lock = block
            .lines()
            .find_map(|l| (l == "locked").then_some("").or(l.strip_prefix("locked ")));
        if let (Some(p), Some(r)) = (path, lock) {
            out.insert(p.to_string(), r.to_string());
        }
    }
    out
}

/// Whether a lock is the fleet's own (#1544) and its agent is up on no instance here: then the
/// ownership proofs decide alone, and the removal lifts it. An unreadable instance keeps it.
fn lock_yields(own: &Ownership, reason: &str) -> bool {
    let Some(agent) = crate::treelock::agent_of(reason) else {
        return false;
    };
    !up_in_any_fleet(&own.state, &own.others, agent)
}

/// The state of each other fleet on this machine, by name; an `Err` could not be read.
pub(crate) type Others = Result<Vec<(String, Result<State>)>>;

/// Whether `agent` is up in this fleet or another on this machine. One that this fleet knows and
/// that is down is not; for any other a fleet that cannot be read counts as one it is up in.
pub(crate) fn up_in_any_fleet(own: &State, others: &Others, agent: &str) -> bool {
    own.agents.contains_key(agent)
        || !knows(own, agent)
            && !others.as_ref().is_ok_and(|others| {
                others
                    .iter()
                    .all(|(_, s)| s.as_ref().is_ok_and(|s| !s.agents.contains_key(agent)))
            })
}

/// Whether the lock on one of `trees` is for an agent that only another fleet's state can tell
/// of: then `up_in_any_fleet` needs the `others`, which take a while to read.
pub(crate) fn asks_other_fleets<'a>(own: &State, trees: impl Iterator<Item = &'a str>) -> bool {
    let of = |tree: &str| crate::lockowner::owner_of(Path::new(tree), |a| knows(own, a));
    let mut trees = trees;
    trees.any(|t| {
        matches!(
            of(t),
            Some(crate::lockowner::Owner::Fleet { up: false, .. })
        )
    })
}

/// What the lock on the tree from before the fleet at `path` says against a person's yes (#2968).
/// Only the fleet's own, of an agent that is up nowhere here, says nothing: the removal lifts it.
/// git refuses a tree with any other, and nobody lifts that but the person.
fn keeps_an_old_one(own: &Ownership, repo: &Path, path: &str) -> Option<String> {
    use crate::lockowner::Owner;
    let up = |agent: &str| up_in_any_fleet(&own.state, &own.others, agent);
    let owner = crate::lockowner::owner_of(Path::new(path), up)?;
    match owner {
        Owner::Fleet { up: false, .. } => None,
        Owner::Gone { .. } => Some(format!(
            "{}: `git -C {} worktree unlock {}` takes the lock off",
            owner.said(),
            crate::cmdline::sh_quote(&repo.to_string_lossy()),
            crate::cmdline::sh_quote(&crate::scan::real(path))
        )),
        _ => Some(owner.said()),
    }
}

/// What keeps a locked worktree. A lock whose reason names a pid that is gone (Claude Code locks
/// a subagent's as `claude agent <id> (pid N start S)`) is stale: the note gives the unlock
/// command, and clean never unlocks or forces by itself.
fn lock_note(reason: &str, repo: &Path, path: &str, alive: impl Fn(u32) -> bool) -> String {
    let pid = reason.split("pid ").nth(1).and_then(|r| {
        let digits: String = r.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    match pid {
        Some(pid) if !alive(pid) => format!(
            "locked, stale (pid {pid} gone): git -C {} worktree unlock {path}",
            repo.display()
        ),
        _ if reason.is_empty() => "locked".into(),
        _ => format!("locked: {reason}"),
    }
}

/// The processes whose cwd is in `path`: the leftovers clean stops, and the names of those it
/// must not: the fleet (`scan::fleet_pids` — the multiplexer, `agent-fleet` and agent
/// programs — and everything under them), the caller and its ancestors (`mine`), and any the
/// service manager owns.
fn leftovers(
    procs: &Procs,
    path: &str,
    mine: &HashSet<u32>,
) -> (Vec<crate::scan::Leftover>, Vec<String>) {
    let path = &crate::scan::real(path);
    let fleet = crate::scan::fleet_pids(procs);
    let (mut stop, mut guarded) = (Vec::new(), BTreeSet::new());
    for (&pid, p) in &procs.0 {
        if !p
            .cwd
            .as_deref()
            .is_some_and(|c| crate::scan::inside(c, path))
        {
            continue;
        }
        if p.zombie {
            continue;
        }
        if p.service.is_some()
            || fleet.contains(&pid)
            || procs.under_any(pid, &fleet)
            || mine.contains(&pid)
        {
            guarded.insert(p.name.clone());
        } else {
            stop.push(crate::scan::Leftover {
                pid,
                started: p.started,
                command: p.args.clone().unwrap_or_else(|| p.name.clone()),
            });
        }
    }
    stop.sort_by_key(|l| l.pid);
    (stop, guarded.into_iter().collect())
}

/// The `[repos]` name of the checkout `dir`.
pub fn name_of(registered: &BTreeMap<String, PathBuf>, dir: &Path) -> Option<String> {
    let real = |d: &Path| std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf());
    let dir = real(dir);
    let found = registered.iter().find(|(_, d)| real(d) == dir);
    found.map(|(name, _)| name.clone())
}

/// The repositories to look at: the machine's `[repos]`, the main checkouts of the worktrees
/// `host` reports (the `host --repo` ones and those agents work in) and `here`, the checkout you
/// are in; or only `only` of them.
pub fn repos(
    registered: BTreeMap<String, PathBuf>,
    s: &State,
    host: &str,
    here: Option<PathBuf>,
    only: Option<&str>,
) -> Result<Vec<(String, PathBuf)>> {
    // One checkout is one repository however its path is spelled: listed twice, the second
    // pass has no slug to read PRs by (macOS's `/var` is a symlink).
    let real = |d: &Path| std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf());
    let mut seen: BTreeSet<PathBuf> = registered.values().map(|d| real(d)).collect();
    let mut out: Vec<(String, PathBuf)> = registered.into_iter().collect();
    let reported = s.worktrees.values().filter(|w| w.state.host == host);
    for dir in reported.map(|w| PathBuf::from(&w.state.repo)).chain(here) {
        if seen.insert(real(&dir)) {
            let slug =
                crate::fleet_config::slug_of(&dir).unwrap_or_else(|| dir.display().to_string());
            out.push((slug, dir));
        }
    }
    if let Some(only) = only {
        out.retain(|(slug, _)| slug == only);
        if out.is_empty() {
            bail!("{only} is not connected here: agent-fleet repo add {only} <checkout>");
        }
    }
    Ok(out)
}

/// How long one `git` read may run: a hung `git` (a dead network mount) must not hold a
/// sweep job; a timeout reads as `None`, which every caller treats as unproven (#925).
pub(crate) const GIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// A first `git fetch` of a big repository may outlast `GIT_LIMIT`; its timeout only adds a note.
const FETCH_LIMIT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

pub(crate) fn git(dir: &Path, args: &[&str]) -> Option<String> {
    git_within(dir, args, GIT_LIMIT)
}

fn git_within(dir: &Path, args: &[&str], limit: std::time::Duration) -> Option<String> {
    let out = crate::kill::limited_sync(crate::git::command(dir, args), limit).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn ancestor(dir: &Path, tip: &str, of: &str) -> bool {
    git(dir, &["merge-base", "--is-ancestor", tip, of]).is_some()
}

/// How long `gh pr list` may run: a hung `gh` must not hold a sweep job (#919).
pub(crate) const GH_LIST_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Your PRs in `slug`: one `gh pr list`, killed (with its process group) past `GH_LIST_LIMIT`.
/// `AGENT_FLEET_GH` names the binary.
pub fn prs(slug: &str) -> Result<Vec<Pr>> {
    let gh = crate::forge::program();
    prs_with(&gh, slug, GH_LIST_LIMIT)
}

pub(crate) fn prs_with(gh: &str, slug: &str, limit: std::time::Duration) -> Result<Vec<Pr>> {
    crate::forge::own_prs(gh, slug, limit)
}

/// More open PRs than this and the list may be cut short, which proves no branch has none.
const OPEN_HEADS_LIMIT: usize = 1000;

/// How long the retire's PR lookup may run.
const OPEN_HEADS_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// Every open PR of `slug`, anyone's, drafts included: one `gh pr list`. An Err is no answer.
pub fn open_heads(slug: &str) -> Result<Vec<OpenHead>> {
    // It has no pull request to keep an agent for. One that is only not known to be on GitHub
    // is refused by the forge, which keeps.
    if crate::forge::to_ask(slug) == crate::forge::Forge::None {
        return Ok(Vec::new());
    }
    let gh = crate::forge::program();
    open_heads_with(&gh, slug, OPEN_HEADS_WAIT)
}

fn open_heads_with(gh: &str, slug: &str, limit: std::time::Duration) -> Result<Vec<OpenHead>> {
    let heads = crate::forge::open_heads_now(gh, slug, OPEN_HEADS_LIMIT, limit)?;
    if heads.len() >= OPEN_HEADS_LIMIT {
        bail!("{slug} has {OPEN_HEADS_LIMIT} or more open PRs: the list may be cut short");
    }
    Ok(heads)
}

/// How long a tree nobody owns must have been idle before it goes (#1229).
pub(crate) const IDLE: std::time::Duration = std::time::Duration::from_secs(3 * 24 * 3600);

/// `idle_tree`'s answer.
#[derive(Debug)]
pub(crate) enum Idle {
    /// Every proof holds: it may go. `unseen` are the processes nothing could be read of.
    /// `landed`: its changed files are all on the default branch, and this puts them back first.
    Ready {
        tip: String,
        unseen: Vec<u32>,
        landed: Option<Box<crate::sweep::deletions::Proof>>,
    },
    /// Every proof holds but the idle time: it may go from `until` on.
    Waits {
        until: chrono::DateTime<chrono::Utc>,
    },
    /// Someone owns it.
    Owned(String),
    /// A proof fails or cannot be read.
    Keep(Keep),
    /// The repository's script ran past its limit (`reap_idle` only): its other trees wait.
    RanPast(Keep),
}

/// The one rule for removing a linked worktree nobody owns, whatever its branch (#1229), shared
/// by the disk sweep and `dev ls`/`clean`: listed and linked, not a checkout the fleet needs, no
/// other worktree below it, not locked, no owner in any instance, no "keep" of a person's, no
/// process in it, no unique work, idle for `IDLE`. What cannot be read keeps it.
pub(crate) async fn idle_tree(
    repo: &Path,
    path: &str,
    own: &Ownership,
    host: &str,
    now: chrono::DateTime<chrono::Utc>,
    probe: crate::sweep::Prober,
    pr_head: crate::sweep::PrHead,
) -> Idle {
    idle_by(repo, path, own, host, now, probe, pr_head, false).await
}

/// `idle_tree`; with `old_too` also for one from before the fleet: what a person is asked about,
/// and what only their yes lets go (#2968).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn idle_by(
    repo: &Path,
    path: &str,
    own: &Ownership,
    host: &str,
    now: chrono::DateTime<chrono::Utc>,
    probe: crate::sweep::Prober,
    pr_head: crate::sweep::PrHead,
    old_too: bool,
) -> Idle {
    let Some(list) = git(repo, &["worktree", "list", "--porcelain"]) else {
        return Idle::Keep(Keep::unproven("worktrees unreadable"));
    };
    let trees = crate::scan::parse_worktrees(&list);
    let at = trees.iter().position(|(p, ..)| p == path);
    let tree = Path::new(path);
    match at {
        None => return Idle::Keep(Keep::unproven("not a listed worktree")),
        Some(0) => return Idle::Keep(Keep::plain("main checkout")),
        Some(_) if !crate::sweep::is_linked(tree) => {
            return Idle::Keep(Keep::plain("main checkout"));
        }
        Some(_) => {}
    }
    if let Err(why) = needed(own, tree) {
        return Idle::Keep(why);
    }
    // It would go with this one, unjudged; it goes first, by its own rule.
    let real = crate::scan::real(path);
    if let Some((inner, ..)) = trees
        .iter()
        .find(|(p, ..)| p != path && Path::new(&crate::scan::real(p)).starts_with(&real))
    {
        return Idle::Keep(Keep::plain(format!("worktree {inner} lies below it")));
    }
    let kept = match old_too {
        true => keeps_an_old_one(own, repo, path),
        false => (locks(&list).get(path))
            .filter(|r| !lock_yields(own, r))
            .map(|r| lock_note(r, repo, path, crate::scan::alive)),
    };
    if let Some(why) = kept {
        return Idle::Keep(Keep::plain(why));
    }
    if let Err(kept) = unowned(own, host, path, now) {
        return kept;
    }
    if let Some(why) = crate::sweep::before_fleet(path).filter(|_| !old_too) {
        return Idle::Keep(why);
    }
    // The card about a tree from before the fleet leaves out what was answered, and its "Delete"
    // is the later word.
    if let Err(why) = kept_by_answer(&own.kept, &real).or_else(|why| match old_too {
        true => Ok(()),
        false => Err(why),
    }) {
        return Idle::Keep(why);
    }
    let seen = match probe(tree).await {
        Ok(seen) => seen,
        Err(e) => return Idle::Keep(Keep::unproven(e)),
    };
    if let Some(&pid) = seen.holders.first() {
        let name = crate::platform::glance(pid)
            .map_or_else(String::new, |g| format!(" ({})", g.name.trim()));
        return Idle::Keep(Keep::in_use_by(pid, &name));
    }
    let marked = crate::scan::marked_agent(path);
    let reviewed = |sha: &str| own.state.reviewed_prs(marked.as_deref(), sha);
    // The card about the trees from before the fleet says that all of a tree is committed.
    let (tip, landed) = match crate::sweep::vet_reviewed(tree, pr_head, reviewed, !old_too).await {
        Ok(vetted) => vetted,
        Err(why) => return Idle::Keep(why),
    };
    // Nested repositories in ignored directories, and the HEAD reflog that goes with the tree.
    let t = tree.to_path_buf();
    match tokio::task::spawn_blocking(move || crate::retire::repos_pushed_in_pass(&t)).await {
        Ok(Ok(())) => {}
        Ok(Err(why)) => return Idle::Keep(why),
        Err(e) => return Idle::Keep(Keep::unproven(e)),
    }
    let Some(used) = last_used(path) else {
        return Idle::Keep(Keep::unproven("no time of last use (no HEAD reflog)"));
    };
    let until = used + IDLE;
    if now < until {
        Idle::Waits { until }
    } else {
        Idle::Ready {
            tip,
            unseen: seen.unseen,
            landed: landed.map(Box::new),
        }
    }
}

/// The trees a person answered "keep" for, as `scan::real` writes them, or why that is unknown.
pub(crate) type Kept = Result<BTreeSet<String>>;

/// Whether a person answered "keep" about the tree at `real` (#3301). Each pass that removes a
/// tree nobody owns asks it.
pub(crate) fn kept_by_answer(kept: &Kept, real: &str) -> Result<(), Keep> {
    let kept = kept.as_ref().map_err(|e| {
        Keep::unproven(format!(
            "what a person answered \"keep\" for is unreadable: {e:#}"
        ))
    })?;
    match kept.contains(real) {
        true => Err(Keep::quiet(crate::sweep::Phrase::KeptByAnswer.text())),
        false => Ok(()),
    }
}

/// Keeps a linked tree the fleet itself runs from: a connected repository's checkout, or the
/// clone it updates itself from. Either may be a linked worktree.
fn needed(own: &Ownership, tree: &Path) -> Result<(), Keep> {
    let real = |p: &Path| crate::scan::real(&p.to_string_lossy());
    let checkouts = own
        .checkouts
        .as_ref()
        .map_err(|e| Keep::unproven(format!("the connected repositories are unreadable: {e:#}")))?;
    // The compiled path and the recorded one, checked or not: a failed check keeps no less.
    let compiled = PathBuf::from(crate::update::COMPILED_CLONE);
    let mut clones = [Some(compiled), crate::update::recorded_clone()]
        .into_iter()
        .flatten();
    let what = if clones.any(|c| real(tree) == real(&c)) {
        "the clone it updates itself from"
    } else if checkouts.iter().any(|c| real(c) == real(tree)) {
        "a connected repository's checkout"
    } else {
        return Ok(());
    };
    Err(Keep::quiet(format!(
        "{}: {what}",
        crate::sweep::Phrase::FleetNeeds
    )))
}

/// `Ok` only when no instance on this machine knows an owner of the tree at `path`: no agent in
/// it, no spawn, retire or attribution naming it, no marker of an agent not proven gone. A dead
/// owner still on record is an owner: the dead-tree sweep is its way out, or its records
/// expiring.
fn unowned(
    own: &Ownership,
    host: &str,
    path: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), Idle> {
    let unproven = |why: String| Idle::Keep(Keep::unproven(why));
    let others = own
        .others
        .as_ref()
        .map_err(|e| unproven(format!("the other instances cannot be listed: {e:#}")))?;
    let mut states = vec![(None, &own.state)];
    for (instance, state) in others {
        let state = state
            .as_ref()
            .map_err(|e| unproven(format!("instance {instance} cannot be read: {e:#}")))?;
        states.push((Some(instance), state));
    }
    let (marked, unknown) = marker_of(own, path);
    if let Some(why) = unknown {
        return Err(Idle::Keep(Keep::plain(why)));
    }
    for (instance, s) in &states {
        let of = instance.map_or(String::new(), |i| format!(" (instance {i})"));
        // Another instance may name this machine otherwise.
        let hosts: BTreeSet<&str> = s.hosts.keys().map(String::as_str).chain([host]).collect();
        let marked = marked.as_deref().filter(|a| knows(s, a));
        for host in hosts {
            let agents = crate::state::workers(s)
                .remove(&worktree_key(host, path))
                .unwrap_or_default();
            let tree = tree_at(s, host, path, &agents, now, &|_| marked.map(str::to_string));
            // With no owner `tree_at` says dead as of now.
            if tree != (crate::tree::Tree::Dead { since: now }) {
                return Err(Idle::Owned(format!("it has an owner{of}")));
            }
        }
    }
    let attribution = own
        .attribution
        .as_ref()
        .map_err(|e| unproven(format!("attributed trees unreadable: {e:#}")))?;
    let attributed = attribution.iter().any(|(agent, trees)| {
        trees.contains(path) && states.iter().any(|(_, s)| crate::cache::in_use(s, agent))
    });
    if attributed {
        return Err(Idle::Owned("an agent uses it".into()));
    }
    Ok(())
}

/// When someone last worked in the tree at `path`: the latest of its creation (`commondir`), its
/// root dir's mtime (a top-level entry made or removed), its `HEAD`'s (a checkout) and the time
/// written in the last HEAD reflog entry (commit, reset, merge, rebase, stash). Never the index,
/// which a `git status` rewrites, nor the reflog's mtime, which `git gc` renews; a fetch writes
/// none of these. `None` when one cannot be read.
pub(crate) fn last_used(path: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let gitdir = crate::scan::worktree_gitdir(path)?;
    let mtime = |p: PathBuf| std::fs::metadata(p).ok()?.modified().ok();
    let files = [
        gitdir.join("commondir"),
        gitdir.join("HEAD"),
        PathBuf::from(path),
    ];
    let mut last = chrono::DateTime::<chrono::Utc>::MIN_UTC;
    for file in files {
        last = last.max(mtime(file)?.into());
    }
    let log = std::fs::read(gitdir.join("logs/HEAD")).ok()?;
    // `<old> <new> <name> <<email>> <seconds> <zone>\t<message>`; an expired log is empty.
    if let Some(line) = String::from_utf8_lossy(&log).lines().last() {
        let head = line.split('\t').next()?;
        let seconds = head.split_whitespace().rev().nth(1)?.parse().ok()?;
        last = last.max(chrono::DateTime::from_timestamp(seconds, 0)?);
    }
    Some(last)
}

/// A worktree as `clean` judges it now.
struct Judged {
    dirty: usize,
    /// Why it stays; `None` when it may go.
    block: Option<String>,
    /// The leftovers to stop first.
    stops: Vec<crate::scan::Leftover>,
}

/// Reads the marker and the status of the tree at `path`; `list` is `git worktree list
/// --porcelain` of its repository. `own`: `None` when the fleet state could not be read.
fn judge(
    repo: &Path,
    list: &str,
    path: &str,
    own: Option<&Ownership>,
    host: &str,
    here: &Path,
    procs: Option<&Procs>,
) -> Judged {
    let trees = crate::scan::parse_worktrees(list);
    let at = trees.iter().position(|(p, ..)| p == path);
    let mine = procs.map_or_else(HashSet::new, |p| {
        crate::scan::lineage(p, std::process::id())
    });
    let (stops, guarded) = match procs {
        Some(procs) => leftovers(procs, path, &mine),
        None => (vec![], vec![]),
    };
    let lock = locks(list)
        .get(path)
        .filter(|r| !own.is_some_and(|own| lock_yields(own, r)))
        .map(|r| lock_note(r, repo, path, crate::scan::alive));
    // An unreadable status (a timeout too) is not a clean tree (#902).
    let status = git(Path::new(path), &["status", "--porcelain"]);
    let dirty = status.as_deref().map_or(0, |o| o.lines().count());
    let (tree, unknown) = match own {
        None => (crate::tree::Tree::Foreign, Some("agents unknown".into())),
        Some(own) => {
            let s = &own.state;
            let agents = crate::state::workers(s)
                .remove(&worktree_key(host, path))
                .unwrap_or_default();
            let (marked, unknown) = marker_of(own, path);
            let tree = tree_at(s, host, path, &agents, chrono::Utc::now(), &|_| {
                marked.clone()
            });
            (tree, unknown)
        }
    };
    let block = blocked(
        at == Some(0),
        here.starts_with(path),
        lock,
        &tree,
        dirty,
        &guarded,
    )
    .map(|why| match unknown {
        Some(unknown) if why == UNPROVEN => unknown,
        _ => why,
    })
    .or_else(|| at.is_none().then(|| "not a listed worktree".to_string()))
    .or_else(|| status.is_none().then(|| "status unreadable".to_string()))
    .or_else(|| procs.is_none().then(|| "processes unknown".to_string()));
    Judged {
        dirty,
        block,
        stops,
    }
}

/// Whether the state remembers `agent`: up, gone down, spawned, or renamed to one of those.
fn knows(s: &State, agent: &str) -> bool {
    s.agents.contains_key(agent)
        || s.agents.away_since(agent).is_some()
        || s.renamed.contains_key(agent)
        || crate::state::find_spawn_entry(s, agent).is_some()
}

/// Whether the worktree at `path` of the checkout `repo` may be removed, read now: the leftovers
/// to stop first, or why it stays. `own` is from `ownership`, read just before; `here` is the
/// caller's directory. It says nothing about whether the branch is finished.
pub(crate) fn removable(
    repo: &Path,
    path: &str,
    own: &Ownership,
    host: &str,
    here: &Path,
) -> Result<Vec<crate::scan::Leftover>, String> {
    let list = git(repo, &["worktree", "list", "--porcelain"]).ok_or("worktrees unreadable")?;
    let procs = crate::scan::table();
    let j = judge(repo, &list, path, Some(own), host, here, procs.as_ref());
    j.block.map_or(Ok(j.stops), Err)
}

/// `removable` on a state read now, for a tree checked earlier with `branch` at `tip`. Its git
/// and process reads run on a blocking thread: the TUI polls this between keys.
pub(crate) async fn recheck(
    fleet: &impl Fleet,
    repo: &Path,
    path: &str,
    was: (Option<&str>, &str),
    here: &Path,
) -> Result<(State, Vec<crate::scan::Leftover>), String> {
    recheck_by(fleet, repo, path, was, here, true).await
}

/// `recheck`; `named`: a person picked this very tree, which is a later word than their "keep".
async fn recheck_by(
    fleet: &impl Fleet,
    repo: &Path,
    path: &str,
    (branch, tip): (Option<&str>, &str),
    here: &Path,
    named: bool,
) -> Result<(State, Vec<crate::scan::Leftover>), String> {
    let (own, _) = ownership(fleet)
        .await
        .map_err(|e| format!("fleet state unreadable: {e:#}"))?;
    if !named {
        kept_by_answer(&own.kept, &crate::scan::real(path)).map_err(|why| why.to_string())?;
    }
    let (repo, path, here) = (repo.to_owned(), path.to_owned(), here.to_owned());
    let (host, tip) = (fleet.host(), tip.to_owned());
    let branch = branch.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        let stops = removable(&repo, &path, &own, &host, &here)?;
        if head(&repo, &path)? != (branch, tip) {
            return Err("it moved since it was checked".into());
        }
        Ok((own.state, stops))
    })
    .await
    .map_err(|e| format!("the check failed: {e}"))?
}

/// The branch and tip of the worktree at `path`, as `repo` lists it now.
pub(crate) fn head(repo: &Path, path: &str) -> Result<(Option<String>, String), String> {
    let list = git(repo, &["worktree", "list", "--porcelain"]).ok_or("worktrees unreadable")?;
    crate::scan::parse_worktrees(&list)
        .into_iter()
        .find(|(p, ..)| p == path)
        .map(|(_, tip, branch)| (branch, tip))
        .ok_or_else(|| "not a listed worktree".into())
}

/// The worktree that has `branch` out: on its HEAD, or in a rebase or a bisect.
fn checked_out(repo: &Path, branch: &str) -> Result<Option<String>, String> {
    let list = git(repo, &["worktree", "list", "--porcelain"]).ok_or("worktrees unreadable")?;
    let full = format!("refs/heads/{branch}");
    for (path, _, b) in crate::scan::parse_worktrees(&list) {
        let busy = git(Path::new(&path), &["rev-parse", "--absolute-git-dir"]).is_some_and(|d| {
            [
                "rebase-merge/head-name",
                "rebase-apply/head-name",
                "BISECT_START",
            ]
            .iter()
            .any(|f| {
                std::fs::read_to_string(Path::new(&d).join(f))
                    .is_ok_and(|s| s.trim() == full || s.trim() == branch)
            })
        });
        if busy || b.as_deref() == Some(branch) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Deletes `branch` only while it is still at `tip` and no worktree has it out.
fn delete_branch(repo: &Path, branch: &str, tip: &str) -> Result<String, String> {
    if let Some(path) = checked_out(repo, branch)? {
        return Err(format!("checked out in {path}"));
    }
    let full = format!("refs/heads/{branch}");
    git(repo, &["update-ref", "-d", &full, tip]).ok_or("not at the checked tip any more")?;
    // As `git branch -D` does; a branch with no such section fails here, harmlessly.
    git(
        repo,
        &["config", "--remove-section", &format!("branch.{branch}")],
    );
    let short = tip.get(..7).unwrap_or(tip);
    Ok(format!("Deleted branch {branch} (was {short})."))
}

/// What `clean` does with a worktree; the `ls` column and the `clean` lines
/// derive from it (#648).
enum Verdict {
    /// A merged or closed PR's worktree: retire it, stopping `stops` first.
    Retire { stops: Vec<crate::scan::Leftover> },
    /// `idle_tree` says it may go.
    Idle { unseen: Vec<u32> },
    /// `idle_tree` says it goes at `until`.
    Waits {
        until: chrono::DateTime<chrono::Utc>,
    },
    /// Something keeps it — the `blocked` reason.
    Blocked { why: String },
    /// Stale without a PR (`in main`, `pushed`), before `idle_tree` is asked.
    KeepStale { reason: &'static str },
    /// Not stale.
    Keep,
}

impl Verdict {
    fn stops(&self) -> &[crate::scan::Leftover] {
        match self {
            Verdict::Retire { stops } => stops,
            _ => &[],
        }
    }

    fn retires(&self) -> bool {
        matches!(self, Verdict::Retire { .. })
    }
}

impl std::fmt::Display for Verdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Verdict::Retire { .. } => f.write_str("retire (pr)"),
            Verdict::Idle { .. } => write!(f, "retire (idle {}d)", IDLE.as_secs() / 86400),
            Verdict::Waits { until } => {
                let left = (*until - chrono::Utc::now()).num_milliseconds().max(0);
                write!(f, "keep: goes in {}", crate::ui::dur(left as u64))
            }
            Verdict::Blocked { why } => write!(f, "keep: {why}"),
            Verdict::KeepStale { reason } => write!(f, "keep ({reason})"),
            Verdict::Keep => f.write_str("-"),
        }
    }
}

/// The one classification: only a `pr` finish retires, and never while a block
/// stands; a non-pr staleness is kept with its reason.
fn verdict(
    reason: Option<&'static str>,
    block: Option<String>,
    stops: Vec<crate::scan::Leftover>,
) -> Verdict {
    match (reason, block) {
        (Some("pr"), None) => Verdict::Retire { stops },
        (_, Some(why)) => Verdict::Blocked { why },
        (Some(r), None) => Verdict::KeepStale { reason: r },
        (None, None) => Verdict::Keep,
    }
}

/// A worktree and what `clean` does with it.
struct Row {
    path: String,
    tip: String,
    branch: Option<String>,
    pr: String,
    ahead: String,
    dirty: usize,
    /// The `stale()` reason when the branch is finished.
    stale: Option<&'static str>,
    verdict: Verdict,
    /// Its `dev` slot, ports and running services (`dev::line`).
    dev: Option<String>,
}

/// One repository, read: its worktrees and the stale branches no worktree has out.
struct Scan {
    rows: Vec<Row>,
    delete: Vec<(String, String, &'static str)>,
    kept: usize,
    /// What could not be read, said once above the rows.
    notes: Vec<String>,
}

/// What a branch of `dir` is judged against.
struct Judging {
    of: Listed,
    /// The default branch as git knows it, and its name.
    base: String,
    default: String,
}

fn judging(slug: &str, dir: &Path) -> Judging {
    let forge = crate::forge::for_proof(slug, dir);
    let of = listed(forge, slug, || (prs(slug), open_heads(slug)));
    // With no forge and no remote the proof is the local default branch.
    let local = local_default(dir).filter(|_| matches!(of.open, Open::NoForge));
    let base = local.map(str::to_string).unwrap_or_else(|| {
        git(dir, &["rev-parse", "--abbrev-ref", "origin/HEAD"])
            .unwrap_or_else(|| "origin/main".into())
    });
    let default = base.trim_start_matches("origin/").to_string();
    Judging { of, base, default }
}

/// Why branch `b` at `tip` is finished, if it is.
fn why_finished(dir: &Path, of: &Listed, base: &str, b: &str, tip: &str) -> Option<&'static str> {
    let remote = format!("refs/remotes/origin/{b}");
    let pushed = git(dir, &["rev-parse", "-q", "--verify", &remote]).is_some()
        && ancestor(dir, tip, &remote);
    let in_main = ancestor(dir, tip, base);
    // Asked of a tip on no remote alone: a tree just made off another branch is not done.
    let behind = || {
        !in_main
            && !pushed
            && git(dir, &["branch", "-r", "--contains", tip]).is_some_and(|o| o.is_empty())
            && in_merged_pr(dir, b, tip, &of.prs) == Ok(true)
    };
    finished(of, b, tip, in_main, pushed, behind)
}

/// Fetches `origin`, noting a failure. True when there is one and it did not answer: what was
/// last heard of it proves nothing is there still (#2851).
fn fetch(dir: &Path, notes: &mut Vec<String>) -> bool {
    if git_within(dir, &["fetch", "origin", "--prune", "--quiet"], FETCH_LIMIT).is_some() {
        return false;
    }
    notes.push("fetch failed, origin may be stale".into());
    let unheard = git(dir, &["remote", "get-url", "origin"]).is_some();
    if unheard {
        notes.push("no branch is deleted as pushed or in main until a fetch answers".into());
    }
    unheard
}

/// [`why_finished`] in a scan: with `origin` unheard only a pull request proves a branch done.
fn why_scanned(
    dir: &Path,
    of: &Listed,
    base: &str,
    b: &str,
    tip: &str,
    unheard: bool,
) -> Option<&'static str> {
    why_finished(dir, of, base, b, tip).filter(|&r| !unheard || r == "pr")
}

/// `dev clean`'s delete for the one branch `b` of `dir`: only while it is at `tip`, finished by
/// the same rule, not the default branch and in no worktree. The line said, or why it is kept.
pub(crate) fn delete_if_finished(
    slug: &str,
    dir: &Path,
    b: &str,
    tip: &str,
) -> Result<String, String> {
    delete_judged(dir, &judging(slug, dir), b, tip)
}

fn delete_judged(dir: &Path, judged: &Judging, b: &str, tip: &str) -> Result<String, String> {
    let Judging { of, base, default } = judged;
    if b == default || why_finished(dir, of, base, b, tip).is_none() {
        return Err("it is not proved finished".into());
    }
    delete_branch(dir, b, tip)
}

/// `procs`: `None` when no cwd could be read; every worktree is then kept.
async fn scan(
    slug: &str,
    dir: &Path,
    own: Option<&Ownership>,
    host: &str,
    here: &Path,
    procs: Option<&Procs>,
    groups: &Procs,
) -> Result<Scan> {
    let mut notes = Vec::new();
    let unheard = fetch(dir, &mut notes);
    let Judging { of, base, default } = judging(slug, dir);
    notes.extend(of.note.clone());
    let prs = &of.prs;
    let Some(list) = git(dir, &["worktree", "list", "--porcelain"]) else {
        bail!("{} is not a git checkout", dir.display());
    };
    let why = |b: &str, tip: &str| why_scanned(dir, &of, &base, b, tip, unheard);
    let mut rows = Vec::new();
    for (i, (path, tip, branch)) in crate::scan::parse_worktrees(&list).into_iter().enumerate() {
        let Judged {
            dirty,
            block,
            stops,
        } = judge(dir, &list, &path, own, host, here, procs);
        let reason = branch.as_deref().and_then(|b| why(b, &tip));
        let before = || crate::sweep::before_fleet(&path).filter(|_| i > 0);
        let block = block.or_else(|| before().map(|why| why.to_string()));
        let kept = || {
            let own = own.filter(|_| i > 0)?;
            kept_by_answer(&own.kept, &crate::scan::real(&path)).err()
        };
        let block = block.or_else(|| kept().map(|why| why.to_string()));
        let mut verdict = verdict(reason, block, stops);
        // A finished PR's tree goes by the rule above; any other by `idle_tree` (#1229).
        let asked = reason != Some("pr") && i > 0 && procs.is_some() && !here.starts_with(&path);
        if let Some(own) = own.filter(|_| asked) {
            let now = chrono::Utc::now();
            let probe = crate::sweep::real_probe;
            let pr_head = crate::sweep::real_pr_head;
            verdict = match idle_tree(dir, &path, own, host, now, probe, pr_head).await {
                Idle::Ready { unseen, .. } => Verdict::Idle { unseen },
                Idle::Waits { until } => Verdict::Waits { until },
                // What the check above says of an owner names them.
                Idle::Owned(why) => match verdict {
                    kept @ Verdict::Blocked { .. } => kept,
                    _ => Verdict::Blocked { why },
                },
                // Unique work: with its size.
                Idle::Keep(why) if why.class() == crate::sweep::Class::Work => {
                    let bytes = crate::sweep::measured_size(Path::new(&path)).await;
                    let gb = bytes as f64 / 1e9;
                    Verdict::Blocked {
                        why: format!("{why} ({gb:.1} GB)"),
                    }
                }
                Idle::Keep(why) | Idle::RanPast(why) => Verdict::Blocked {
                    why: why.to_string(),
                },
            };
        }
        let pr = branch
            .as_deref()
            .and_then(|b| prs.iter().find(|p| p.branch == b))
            .map_or("-".into(), |p| {
                format!("#{} {}", p.number, p.state.to_lowercase())
            });
        let ahead = branch
            .as_deref()
            .and_then(|b| git(dir, &["rev-list", "--count", &format!("{base}..{b}")]))
            .unwrap_or_else(|| "-".into());
        let dev = crate::dev::line(Path::new(&path), i == 0, groups);
        rows.push(Row {
            path,
            tip,
            branch,
            pr,
            ahead,
            dirty,
            stale: reason,
            verdict,
            dev,
        });
    }
    let out: BTreeSet<&str> = rows.iter().filter_map(|r| r.branch.as_deref()).collect();
    let (mut delete, mut kept) = (Vec::new(), 0);
    let refs = git(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
            "refs/heads",
        ],
    )
    .unwrap_or_default();
    for (b, tip) in refs.lines().filter_map(|l| l.split_once(' ')) {
        if b == default || out.contains(b) {
            continue;
        }
        match why(b, tip) {
            Some(r) => delete.push((b.to_string(), tip.to_string(), r)),
            None => kept += 1,
        }
    }
    Ok(Scan {
        rows,
        delete,
        kept,
        notes,
    })
}

/// Reads the fleet again, then removes the tree at `path` as `reap_idle` does.
async fn remove_idle(
    fleet: &impl Fleet,
    repo: &Path,
    path: &str,
    machine: Option<&Path>,
    looks: &Looks,
) -> Result<String, (String, bool)> {
    let (own, _) = ownership(fleet)
        .await
        .map_err(|e| (format!("fleet state unreadable: {e:#}"), false))?;
    let (probe, pr_head) = (crate::sweep::real_probe, crate::sweep::real_pr_head);
    let now = chrono::Utc::now();
    let host = fleet.host();
    match reap_idle(repo, path, &own, &host, now, probe, pr_head, machine, looks).await {
        Ok((unseen, note)) => {
            let mut line = format!("removed {path}");
            if !unseen.is_empty() {
                line += &format!(" (processes nothing could be read of: {unseen:?})");
            }
            if let Some(note) = note {
                line += &format!("; {note}");
            }
            Ok(line)
        }
        Err(Idle::Waits { .. }) => Err(("used again since it was checked".into(), false)),
        Err(Idle::Keep(why)) => Err((why.to_string().replace('\n', " "), false)),
        Err(Idle::RanPast(why)) => Err((why.to_string().replace('\n', " "), true)),
        Err(Idle::Owned(why)) => Err((why, false)),
        Err(Idle::Ready { .. }) => unreachable!("a ready tree is removed"),
    }
}

/// Removes the tree at `path` if `idle_tree` says so on a fresh read of every proof, taken and
/// used under the retire locks; the pids nothing could be read of, or what keeps it. A
/// repository's own script (`retire::caller_script`) removes it, else its `dev` slot is freed
/// and git does.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn reap_idle(
    repo: &Path,
    path: &str,
    own: &Ownership,
    host: &str,
    now: chrono::DateTime<chrono::Utc>,
    probe: crate::sweep::Prober,
    pr_head: crate::sweep::PrHead,
    machine: Option<&Path>,
    looks: &Looks,
) -> Result<(Vec<u32>, Option<String>), Idle> {
    reap_by(
        repo, path, own, host, now, probe, pr_head, machine, looks, None,
    )
    .await
}

/// Asked with the tree's tip, and the repository's own script that is about to remove it, once
/// every proof holds: does the person's yes still stand for this tree as it is now?
pub(crate) type Yes<'a> = &'a (dyn Fn(&str, Option<&str>) -> Result<(), Keep> + Sync);

/// `reap_idle`; with `yes` also for a tree from before the fleet.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn reap_by(
    repo: &Path,
    path: &str,
    own: &Ownership,
    host: &str,
    now: chrono::DateTime<chrono::Utc>,
    probe: crate::sweep::Prober,
    pr_head: crate::sweep::PrHead,
    machine: Option<&Path>,
    looks: &Looks,
    yes: Option<Yes<'_>>,
) -> Result<(Vec<u32>, Option<String>), Idle> {
    let script = crate::retire::caller_script(repo, machine)
        .map_err(|why| Idle::Keep(Keep::problem(why)))?;
    let wait = std::time::Duration::from_secs(30);
    let held = crate::retire::locks(repo, Path::new(path), wait)
        .await
        .map_err(|e| Idle::Keep(Keep::plain(format!("{e:#}; nothing removed"))))?;
    let old_too = yes.is_some();
    let judged = idle_by(repo, path, own, host, now, probe, pr_head, old_too).await;
    let (tip, unseen, landed) = match judged {
        Idle::Ready {
            tip,
            unseen,
            landed,
        } => (tip, unseen, landed),
        kept => return Err(kept),
    };
    if let Some(yes) = yes {
        yes(&tip, script.as_deref()).map_err(Idle::Keep)?;
    }
    // The person's yes named the script that runs; else another repository's tree has none.
    let mut left = None;
    let mut by = script.as_deref();
    if !old_too {
        let marked = crate::scan::marked_agent(path);
        let (of, tree) = (
            crate::fleet_config::slug_of(repo).unwrap_or_default(),
            Path::new(path),
        );
        let who = marked.as_deref();
        let (judge, look) = crate::retire::judged_by(by, looks, &own.state, who, &of, tree).await;
        by = judge;
        if let Some(look) = look {
            left = Some(look.look(tree).await.map_err(Idle::Keep)?);
        }
    }
    if let (Some(script), Some(_)) = (by, &landed) {
        // What would refuse the script is asked while the tree is still as it was.
        crate::retire::script_may_run(repo, path, script, false).map_err(Idle::Keep)?;
    }
    if by.is_none() {
        crate::dev::release(Path::new(path)).map_err(|e| {
            Idle::Keep(Keep::plain(format!(
                "could not release its dev slot: {e:#}"
            )))
        })?;
    }
    // Before the last look at the tree: reading the files may take a while.
    let (tree, checkout) = (PathBuf::from(path), repo.to_path_buf());
    let going =
        tokio::task::spawn_blocking(move || crate::sweep::proof::ignored_going(&tree, &checkout));
    let going = going
        .await
        .unwrap_or_else(|_| Some("the ignored files that went with it are not known".into()));
    if let Some(proof) = &landed {
        put_back(Path::new(path), proof, probe).await?;
    }
    let gone = match by {
        Some(script) => crate::retire::run_caller_script(repo, path, script, &held)
            .await
            .map_err(|n| match n.ran_past {
                true => Idle::RanPast(n.why),
                false => Idle::Keep(n.why),
            }),
        None => crate::sweep::remove_tree(Path::new(path), &tip)
            .await
            .map(|()| left)
            .map_err(|e| Idle::Keep(e.remove_failed())),
    };
    match gone {
        Ok(note) => {
            let notes = [landed.map(|proof| proof.said()), note, going];
            let notes: Vec<String> = notes.into_iter().flatten().collect();
            Ok((unseen, (!notes.is_empty()).then(|| notes.join("; "))))
        }
        Err(why) => {
            if landed.is_some()
                && let Some(said) = crate::sweep::deletions::PutBack::said(path)
            {
                eprintln!("agent-fleet: {path} stays: {said}");
            }
            Err(why)
        }
    }
}

/// Makes the tree at `path` clean, the last step before its removal: nobody came into it since it
/// was judged, and it is still what `proof` says.
async fn put_back(
    path: &Path,
    proof: &crate::sweep::deletions::Proof,
    probe: crate::sweep::Prober,
) -> Result<(), Idle> {
    let seen = probe(path)
        .await
        .map_err(|e| Idle::Keep(Keep::unproven(e)))?;
    if let Some(&pid) = seen.holders.first() {
        return Err(Idle::Keep(Keep::in_use_by(pid, "")));
    }
    let (at, proof) = (path.to_path_buf(), proof.clone());
    tokio::task::spawn_blocking(move || crate::sweep::deletions::clear(&at, &proof))
        .await
        .map_err(|e| Idle::Keep(Keep::unproven(e)))?
        .map_err(|stopped| Idle::Keep(Keep::plain(stopped.why)))?;
    Ok(())
}

/// `dev ls` (`clean` false) or `dev clean`, over `repos`; the report.
pub async fn run(
    fleet: &impl Fleet,
    repos: &[(String, PathBuf)],
    own: Option<&Ownership>,
    clean: bool,
) -> String {
    let here = std::env::current_dir().unwrap_or_default();
    let looks = Looks::default();
    let host = fleet.host();
    let gh = crate::forge::program();
    let procs = crate::scan::table();
    // Process groups and start times, which every platform reports: what `dev` records.
    let groups = Procs::read();
    let mut out = String::new();
    if procs.is_none() {
        out += "processes unknown (no cwd from /proc or lsof): every worktree is kept\n";
    }
    // One line per process clean stops, under its worktree's line.
    let stops = |r: &Row| -> String {
        r.verdict
            .stops()
            .iter()
            .map(|l| {
                let cmd: String = l.command.chars().take(100).collect();
                format!("      stop {} {cmd}\n", l.pid)
            })
            .collect()
    };
    for (slug, dir) in repos {
        out += &format!("{slug} {}\n", dir.display());
        let sc = match scan(slug, dir, own, &host, &here, procs.as_ref(), &groups).await {
            Ok(sc) => sc,
            Err(e) => {
                out += &format!("  skipped: {e:#}\n");
                continue;
            }
        };
        for n in &sc.notes {
            out += &format!("  {n}\n");
        }
        if !clean {
            out += &format!(
                "  {:<28} {:<14} {:>5} {:>5} {:<30} WORKTREE\n",
                "BRANCH", "PR", "AHEAD", "DIRTY", "CLEAN"
            );
            for r in &sc.rows {
                out += &format!(
                    "  {:<28} {:<14} {:>5} {:>5} {:<30} {}\n",
                    r.branch.as_deref().unwrap_or("-"),
                    r.pr,
                    r.ahead,
                    r.dirty,
                    r.verdict,
                    r.path
                );
                if let Some(d) = &r.dev {
                    out += &format!("      {d}\n");
                }
                out += &stops(r);
            }
            continue;
        }
        use crate::sweep::Phrase::{BeforeFleet, BeforeProject};
        let of = |r: &Row, p: crate::sweep::Phrase| matches!(&r.verdict, Verdict::Blocked { why } if why.contains(p.text()));
        let old = |r: &&Row| of(r, BeforeFleet) || of(r, BeforeProject);
        let retire: Vec<&Row> = sc.rows.iter().filter(|r| r.verdict.retires()).collect();
        for r in &sc.rows {
            match &r.verdict {
                Verdict::Retire { .. } => {
                    let b = r.branch.as_deref().unwrap_or("-");
                    out += &format!("  retire {} [{b}: pr]\n", r.path);
                    if let Some(d) = &r.dev {
                        out += &format!("      dev down --release: {d}\n");
                    }
                    out += &stops(r);
                }
                Verdict::Idle { unseen } => {
                    let b = r.branch.as_deref().unwrap_or("-");
                    out += &format!(
                        "  retire {} [{b}: idle {}d]\n",
                        r.path,
                        IDLE.as_secs() / 86400
                    );
                    if !unseen.is_empty() {
                        out += &format!("      processes nothing could be read of: {unseen:?}\n");
                    }
                }
                Verdict::Blocked { why } if r.stale.is_some() && !old(&r) => {
                    out += &format!("  keep worktree {}: {why}\n", r.path);
                }
                _ => {}
            }
        }
        for phrase in [BeforeFleet, BeforeProject] {
            let old: Vec<&Row> = sc.rows.iter().filter(|r| of(r, phrase)).collect();
            if old.is_empty() {
                continue;
            }
            let before = phrase.text();
            out += &match old.len() {
                1 => format!("  1 worktree stays, it is {before}:\n"),
                n => format!("  {n} worktrees stay, each {before}:\n"),
            };
            for r in old {
                out += &format!("      {}\n", r.path);
            }
            out += &format!(
                "      to remove one yourself: git -C {} worktree remove <path>\n      (git keeps a worktree with uncommitted work, but deletes ignored files such as .env)\n",
                dir.display()
            );
        }
        for (b, _, why) in &sc.delete {
            out += &format!("  delete {b} ({why})\n");
        }
        let idle: Vec<&Row> = sc
            .rows
            .iter()
            .filter(|r| matches!(r.verdict, Verdict::Idle { .. }))
            .collect();
        out += &format!(
            "  {} worktrees, {} branches; {} kept (open PR or local-only commits)\n",
            retire.len() + idle.len(),
            sc.delete.len(),
            sc.kept
        );
        if !clean {
            continue;
        }
        let repo = dir.to_string_lossy();
        crate::treelock::forget_all_gone(dir);
        let machine = crate::fleet_config::machine_dir(fleet.instance());
        let script = crate::retire::caller_script(dir, machine.as_deref());
        // One script past its limit, and this repository's other trees wait for the next run.
        let mut hung = false;
        const WAIT: &str = "  the retire script ran past its limit: this repository's other \
                            trees wait for the next run\n";
        let mut branches: Vec<(&str, &str)> = sc
            .delete
            .iter()
            .map(|(b, tip, _)| (b.as_str(), tip.as_str()))
            .collect();
        for r in retire {
            if hung {
                break;
            }
            let was = (r.branch.as_deref(), r.tip.as_str());
            let kept = |why: String| format!("  keep worktree {}: {why}\n", r.path);
            if let Some(why) = crate::sweep::before_fleet(&r.path) {
                out += &kept(why.to_string());
                continue;
            }
            // Read again before each step that destroys: the fetches and `gh` calls took long.
            let (mut s, mut leftover) =
                match recheck_by(fleet, dir, &r.path, was, &here, false).await {
                    Ok(now) => now,
                    Err(why) => {
                        out += &kept(why);
                        continue;
                    }
                };
            // Before anything is stopped: a script that may not run leaves all of it running.
            let may = match &script {
                Ok(Some(s)) => crate::retire::script_may_run(dir, &r.path, s, false)
                    .map_err(|why| why.to_string()),
                Ok(None) => Ok(()),
                Err(why) => Err(why.clone()),
            };
            if let Err(why) = may {
                out += &kept(why.replace('\n', " "));
                continue;
            }
            // Its dev services first, through their own process groups; then what is left. With
            // a script the slot stays until the tree is gone: the script may need its facts.
            let released = match &script {
                Ok(None) => crate::dev::release(Path::new(&r.path)),
                _ => Ok(None),
            };
            match released {
                Ok(Some(line)) => {
                    out += &format!("  {line}\n");
                    (s, leftover) = match recheck_by(fleet, dir, &r.path, was, &here, false).await {
                        Ok(now) => now,
                        Err(why) => {
                            out += &kept(why);
                            continue;
                        }
                    };
                }
                Ok(None) => {}
                Err(e) => {
                    out += &format!("  could not release {}'s slot: {e:#}; kept\n", r.path);
                    continue;
                }
            }
            if !leftover.is_empty() {
                let protect = |table: &crate::scan::Procs, pid: u32| {
                    let at = chrono::Utc::now();
                    crate::scan::keep_covers_for_automation(&s, table, &host, pid, at)
                };
                match crate::scan::stop_guarded(&leftover, &r.path, crate::scan::GRACE, &protect)
                    .await
                {
                    Ok(line) => out += &format!("  {line}\n"),
                    Err(e) => {
                        out += &format!("  could not stop all in {}: {e}; kept\n", r.path);
                        continue;
                    }
                }
                if let Err(why) = recheck_by(fleet, dir, &r.path, was, &here, false).await {
                    out += &kept(why);
                    continue;
                }
            }
            match crate::tui::retire(&repo, &r.path, machine.as_deref()).await {
                Ok(note) => {
                    if let Some(note) = note {
                        out += &format!("  {}: {note}\n", r.path);
                    }
                    out += &format!(
                        "  {}\n",
                        crate::tui::removed_line(fleet, &gh, &repo, &r.path, r.branch.as_deref())
                            .await
                    );
                    branches.extend(r.branch.as_deref().map(|b| (b, r.tip.as_str())));
                }
                Err(e) => {
                    hung = e.ran_past;
                    let e = e.to_string().replace('\n', " ");
                    out += &format!("  could not remove {}: {e}; branch kept\n", r.path);
                    if hung {
                        out += WAIT;
                    }
                }
            }
        }
        for r in idle {
            if hung {
                break;
            }
            match remove_idle(fleet, dir, &r.path, machine.as_deref(), &looks).await {
                Ok(line) => {
                    out += &format!("  {line}\n");
                    if r.stale.is_some() {
                        branches.extend(r.branch.as_deref().map(|b| (b, r.tip.as_str())));
                    }
                }
                Err((why, ran_past)) => {
                    out += &format!("  keep worktree {}: {why}\n", r.path);
                    hung = ran_past;
                    if hung {
                        out += WAIT;
                    }
                }
            }
        }
        for (b, tip) in branches {
            // `git branch <b> <sha>` restores one: the sha is in the line it prints.
            match delete_branch(dir, b, tip) {
                Ok(line) => out += &format!("  {line}\n"),
                Err(why) => out += &format!("  could not delete {b}: {why}\n"),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn a_checkout_is_known_by_its_repos_entry_however_its_path_is_spelled() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir(&app).unwrap();
        let registered = BTreeMap::from([("team/app".to_string(), app.clone())]);
        let spelled = app.join("..").join("app");
        assert_eq!(name_of(&registered, &spelled).as_deref(), Some("team/app"));
        assert_eq!(name_of(&registered, dir.path()), None);
    }

    use crate::event::{AgentState, Known, WorktreeState};
    use crate::state::{Agent, Usage, Worktree};
    use chrono::Utc;
    use std::future::Future;

    #[test]
    fn open_heads_is_no_answer_when_gh_fails_or_hangs() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        let bin = gh.to_str().unwrap();
        let limit = std::time::Duration::from_secs(10);
        crate::write_script(
            &gh,
            "#!/bin/sh\necho '[{\"number\":7,\"headRefName\":\"b\",\"isCrossRepository\":false}]'\n",
        );
        let got = open_heads_with(bin, "o/r", limit).unwrap();
        assert_eq!((got[0].number, got[0].branch.as_str()), (7, "b"));
        let fails = dir.path().join("fails");
        crate::write_script(&fails, "#!/bin/sh\nexit 1\n");
        assert!(open_heads_with(fails.to_str().unwrap(), "o/r", limit).is_err());
        let hangs = dir.path().join("hangs");
        crate::write_script(&hangs, "#!/bin/sh\nsleep 60\n");
        let short = std::time::Duration::from_millis(200);
        assert!(open_heads_with(hangs.to_str().unwrap(), "o/r", short).is_err());
    }

    /// The lists behind the delete proofs: one that failed or was cut short is no answer, so
    /// it never reads as "this branch has no PR" (#2141).
    #[test]
    fn a_list_that_failed_is_an_error_and_never_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let limit = std::time::Duration::from_secs(10);
        for (name, body) in [
            ("fails", "exit 1"),
            ("says-nothing", "exit 0"),
            ("says-half", "printf '[{\"number\":7,'"),
        ] {
            let gh = dir.path().join(name);
            crate::write_script(&gh, &format!("#!/bin/sh\n{body}\n"));
            let bin = gh.to_str().unwrap();
            assert!(prs_with(bin, "o/r", limit).is_err(), "{name}");
            assert!(merged_prs_of(bin, "o/r", "b", limit).is_err(), "{name}");
            assert!(open_heads_with(bin, "o/r", limit).is_err(), "{name}");
        }
    }

    #[test]
    fn a_list_of_open_heads_that_may_be_cut_short_is_no_answer() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        let one = r#"{"number":7,"headRefName":"b","isCrossRepository":false}"#;
        let list = dir.path().join("list");
        let limit = std::time::Duration::from_secs(10);
        crate::write_script(&gh, &format!("#!/bin/sh\ncat '{}'\n", list.display()));
        let answer = |n| {
            std::fs::write(&list, format!("[{}]", vec![one; n].join(","))).unwrap();
            open_heads_with(gh.to_str().unwrap(), "o/r", limit)
        };
        assert_eq!(
            answer(OPEN_HEADS_LIMIT - 1).unwrap().len(),
            OPEN_HEADS_LIMIT - 1
        );
        assert!(answer(OPEN_HEADS_LIMIT).is_err());
    }

    /// A fake `gh`: `prs` answers your list, `heads` the list of every open one.
    fn lists(dir: &Path, prs: &str, heads: &str) -> Listed {
        let gh = dir.join("gh-lists");
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n*isCrossRepository*) {heads};;\n*) {prs};;\nesac\n"
            ),
        );
        let bin = gh.to_str().unwrap();
        let limit = std::time::Duration::from_secs(10);
        listed(crate::forge::Forge::GitHub, "o/r", || {
            (
                prs_with(bin, "o/r", limit),
                open_heads_with(bin, "o/r", limit),
            )
        })
    }

    /// A branch that today's proofs let go: merged in a PR at its tip, pushed and in main.
    fn goes(of: &Listed) -> Option<&'static str> {
        finished(of, "b", "t1", true, true, || true)
    }

    const MERGED: &str =
        r#"echo '[{"headRefName":"b","state":"MERGED","headRefOid":"t1","number":1}]'"#;

    #[test]
    fn a_branch_stays_when_the_pr_list_cannot_be_had() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(goes(&lists(dir.path(), MERGED, "echo '[]'")), Some("pr"));
        for (prs, heads) in [(MERGED, "exit 1"), ("exit 1", "echo '[]'")] {
            let of = lists(dir.path(), prs, heads);
            assert_eq!(goes(&of), None, "{prs} {heads}");
            let note = of.note.unwrap();
            assert!(note.starts_with("branches kept: the PR list could not be had"));
            assert!(!note.contains('\n'), "{note}");
        }
    }

    #[test]
    fn a_branch_stays_when_the_open_list_is_cut_short() {
        let dir = tempfile::tempdir().unwrap();
        let one = r#"{"number":7,"headRefName":"x","isCrossRepository":false}"#;
        let list = dir.path().join("list");
        let cut = vec![one; OPEN_HEADS_LIMIT].join(",");
        std::fs::write(&list, format!("[{cut}]")).unwrap();
        let of = lists(dir.path(), MERGED, &format!("cat '{}'", list.display()));
        assert_eq!(goes(&of), None);
        assert!(of.note.unwrap().contains("cut short"));
    }

    #[test]
    fn a_branch_stays_while_another_author_has_a_pr_open_on_it() {
        let dir = tempfile::tempdir().unwrap();
        let theirs = r#"echo '[{"number":9,"headRefName":"b","isCrossRepository":false}]'"#;
        let of = lists(dir.path(), "echo '[]'", theirs);
        assert_eq!(goes(&of), None);
        assert_eq!(
            finished(&of, "c", "t", false, true, || false),
            Some("pushed")
        );
    }

    #[test]
    fn with_no_forge_only_work_in_the_default_branch_goes() {
        let of = listed(crate::forge::Forge::None, "o/r", || {
            unreachable!("no forge")
        });
        assert_eq!(finished(&of, "b", "t", false, true, || true), None);
        assert_eq!(
            finished(&of, "b", "t", true, false, || false),
            Some("in main")
        );
    }

    #[test]
    fn a_repository_not_known_to_be_on_github_keeps_and_names_the_setting() {
        let of = listed(crate::forge::Forge::Elsewhere, "o/r", || {
            unreachable!("not asked")
        });
        assert_eq!(goes(&of), None);
        assert!(of.note.unwrap().contains("[forge.\"o/r\"] kind = \"none\""));
    }

    #[test]
    fn only_a_repository_with_no_origin_has_a_local_default_branch() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let ok = crate::git::command(dir.path(), args).status().unwrap();
            assert!(ok.success(), "{args:?}");
        };
        run(&["init", "-q", "-b", "master"]);
        run(&["config", "maintenance.auto", "false"]);
        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "a",
        ]);
        assert_eq!(local_default(dir.path()), Some("master"));
        run(&["remote", "add", "origin", "/nowhere"]);
        assert_eq!(local_default(dir.path()), None);
    }

    #[test]
    fn a_hung_gh_is_killed_at_the_limit() {
        let d = std::env::temp_dir().join(format!("hang-gh-{}", std::process::id()));
        crate::write_script(&d, "#!/bin/sh\nsleep 30\n");
        let t = std::time::Instant::now();
        let e = prs_with(
            d.to_str().unwrap(),
            "x/y",
            std::time::Duration::from_millis(200),
        )
        .unwrap_err();
        let _ = std::fs::remove_file(&d);
        assert!(format!("{e:#}").contains("timed out"), "{e:#}");
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
    }

    fn pr(branch: &str, state: &str, tip: &str) -> Pr {
        Pr {
            branch: branch.into(),
            state: state.into(),
            tip: tip.into(),
            number: 1,
        }
    }

    fn dead() -> crate::tree::Tree {
        crate::tree::Tree::Dead {
            since: Utc::now() - chrono::Duration::hours(2),
        }
    }

    fn folded(bodies: Vec<crate::event::Known>) -> State {
        use crate::event::{Actor, ActorKind, Envelope};
        let evs: Vec<crate::event::Event> = bodies
            .into_iter()
            .map(|b| {
                Envelope::new(
                    Actor {
                        kind: ActorKind::Host,
                        id: "host:h".into(),
                    },
                    "p",
                    b,
                )
                .into_event()
            })
            .collect();
        State::fold(&evs)
    }

    #[test]
    fn the_verdict_is_one_decision_and_its_display_is_derived() {
        let stops = vec![crate::scan::Leftover {
            pid: 7,
            started: None,
            command: "x".into(),
        }];
        // A `pr` finish retires, and carries what clean stops before it does.
        match verdict(Some("pr"), None, stops.clone()) {
            Verdict::Retire { stops: s } => assert_eq!(s, stops),
            _ => panic!(),
        }
        assert_eq!(verdict(Some("pr"), None, vec![]).to_string(), "retire (pr)");
        // A block keeps whatever is stale, and a non-pr staleness never retires.
        for reason in [Some("pr"), Some("in main"), None] {
            match verdict(reason, Some("main checkout".into()), vec![]) {
                Verdict::Blocked { why } => assert_eq!(why, "main checkout"),
                _ => panic!("{reason:?}"),
            }
        }
        assert_eq!(
            verdict(Some("in main"), None, vec![]).to_string(),
            "keep (in main)"
        );
        assert_eq!(verdict(None, None, vec![]).to_string(), "-");
        assert!(verdict(Some("pushed"), None, vec![]).stops().is_empty());
    }

    #[test]
    fn a_tree_a_spawn_or_a_retire_owns_is_not_removable_by_clean() {
        use crate::event::{Known, SpawnRequested, WorktreeRetiring};
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t", "worktree": "/w/a"
        }))
        .unwrap();
        let ask = Known::SpawnRequested(Box::new(req));
        let removable = |s: &State, path: &str| {
            let tree = tree_at(s, "h", path, &[], Utc::now(), &|_| None);
            blocked(false, false, None, &tree, 0, &[])
        };
        let s = folded(vec![]);
        assert_eq!(removable(&s, "/w/a"), None, "control: nobody's tree");
        let s = folded(vec![ask.clone()]);
        assert_eq!(removable(&s, "/w/a").unwrap(), "a spawn claims it");
        assert_eq!(removable(&s, "/w/other"), None, "another path");
        let retire = Known::WorktreeRetiring(WorktreeRetiring {
            host: "h".into(),
            path: "/w/b".into(),
            by: "h".into(),
            at: Utc::now(),
            agent: None,
        });
        let s = folded(vec![retire]);
        assert_eq!(removable(&s, "/w/b").unwrap(), "a retire owns it");
    }

    /// `agent:h/s/a`'s spawn asked into `asked`, answered ok into `landed`, then `after`.
    fn spawned(asked: Option<&str>, landed: &str, after: Vec<crate::event::Known>) -> State {
        use crate::event::{Actor, ActorKind, Envelope, Known, SpawnRequested, SpawnResult};
        let mut req = serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        });
        if let Some(w) = asked {
            req["worktree"] = w.into();
        }
        let req: SpawnRequested = serde_json::from_value(req).unwrap();
        let host = |b: Known| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                b,
            )
        };
        let request = host(Known::SpawnRequested(Box::new(req)));
        let result = host(Known::SpawnResult(SpawnResult {
            branch: None,
            agent: "agent:h/s/a".into(),
            ok: true,
            pane: Some("p".into()),
            worktree: Some(landed.into()),
            error: None,
            model: None,
        }))
        .re(&request.id);
        let mut evs = vec![request, result];
        evs.extend(after.into_iter().map(host));
        let evs: Vec<crate::event::Event> = evs.into_iter().map(Envelope::into_event).collect();
        State::fold(&evs)
    }

    fn removable_at(s: &State, path: &str, now: chrono::DateTime<Utc>) -> Option<String> {
        blocked(
            false,
            false,
            None,
            &tree_at(s, "h", path, &[], now, &|_| None),
            0,
            &[],
        )
    }

    #[test]
    fn a_booting_tree_is_not_removable_by_clean() {
        let s = spawned(Some("/w/a"), "/w/a", vec![]);
        assert!(matches!(
            tree_at(&s, "h", "/w/a", &[], Utc::now(), &|_| None),
            crate::tree::Tree::Booting { .. }
        ));
        assert_eq!(
            removable_at(&s, "/w/a", Utc::now()).unwrap(),
            "a spawn claims it"
        );
    }

    #[test]
    fn an_unanswered_new_tree_spawn_blocks_the_tree_its_marker_names() {
        use crate::event::{Known, SpawnRequested};
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let s = folded(vec![Known::SpawnRequested(Box::new(req))]);
        let mark = |p: &str| (p == "/w/new").then(|| "agent:h/s/a".to_string());
        let blocked_at = |p: &str| {
            blocked(
                false,
                false,
                None,
                &tree_at(&s, "h", p, &[], Utc::now(), &mark),
                0,
                &[],
            )
        };
        assert_eq!(blocked_at("/w/new").unwrap(), "a spawn claims it");
        assert_eq!(blocked_at("/w/other"), None, "an unmarked tree");
    }

    #[test]
    fn a_spawn_named_only_in_its_result_blocks_its_tree() {
        let s = spawned(None, "/w/c", vec![]);
        assert_eq!(
            removable_at(&s, "/w/c", Utc::now()).unwrap(),
            "a spawn claims it"
        );
    }

    #[test]
    fn a_tree_whose_owner_is_dead_past_dead_after_is_removable() {
        use crate::event::{AgentDown, AgentUp, Known};
        let later = Utc::now() + crate::tree::DEAD_AFTER + chrono::Duration::minutes(1);
        let up = Known::AgentUp(AgentUp {
            agent: "agent:h/s/a".into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Working,
            pane: None,
        });
        let down = Known::AgentDown(AgentDown {
            agent: "agent:h/s/a".into(),
            reason: None,
            session: None,
        });
        let went = spawned(Some("/w/a"), "/w/a", vec![up, down]);
        assert_eq!(
            removable_at(&went, "/w/a", later),
            None,
            "its agent went down"
        );
        // A claim nobody answered for DEAD_AFTER is dead too, read at the time asked.
        let ask: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t", "worktree": "/w/a"
        }))
        .unwrap();
        let s = folded(vec![Known::SpawnRequested(Box::new(ask))]);
        assert_eq!(
            removable_at(&s, "/w/a", Utc::now()).unwrap(),
            "a spawn claims it"
        );
        assert_eq!(
            removable_at(&s, "/w/a", later),
            None,
            "a stale claim holds nothing"
        );
    }

    #[test]
    fn the_rules() {
        let prs = [
            pr("merged", "MERGED", "t1"),
            pr("closed", "CLOSED", "t2"),
            pr("open", "OPEN", "t3"),
            pr("open", "MERGED", "t3"),
            pr("moved", "MERGED", "old"),
        ];
        assert_eq!(
            stale("merged", "t1", &prs, false, false, || false),
            Some("pr")
        );
        assert_eq!(
            stale("merged", "t1", &prs, true, true, || false),
            Some("pr"),
            "merge commit"
        );
        assert_eq!(
            stale("closed", "t2", &prs, false, false, || false),
            Some("pr")
        );
        assert_eq!(
            stale("open", "t3", &prs, true, true, || false),
            None,
            "an open PR is kept"
        );
        assert_eq!(
            stale("moved", "new", &prs, false, false, || false),
            None,
            "commits after the PR"
        );
        assert_eq!(
            stale("moved", "new", &prs, false, true, || false),
            Some("pushed")
        );
        assert_eq!(
            stale("fresh", "t", &prs, true, false, || false),
            Some("in main")
        );
        assert_eq!(
            stale("moved", "new", &prs, false, false, || true),
            Some("pr"),
            "behind the merged head"
        );
        assert_eq!(
            stale("open", "new", &prs, false, false, || true),
            None,
            "an open PR is kept"
        );
        assert_eq!(
            stale("local", "t", &prs, false, false, || false),
            None,
            "local-only commits"
        );
    }

    #[test]
    fn what_keeps_a_worktree() {
        let none: [String; 0] = [];
        assert_eq!(blocked(false, false, None, &dead(), 0, &none), None);
        assert_eq!(
            blocked(true, false, None, &dead(), 0, &none).unwrap(),
            "main checkout"
        );
        assert_eq!(
            blocked(false, true, None, &dead(), 0, &none).unwrap(),
            "you are in it"
        );
        assert_eq!(
            blocked(false, false, None, &dead(), 2, &none).unwrap(),
            "2 uncommitted files"
        );
        let lock = Some("locked".to_string());
        assert_eq!(
            blocked(false, true, lock, &dead(), 2, &none).unwrap(),
            "locked",
            "lock first"
        );
        let bun = ["bun".to_string()];
        assert_eq!(
            blocked(false, false, None, &dead(), 0, &bun).unwrap(),
            "bun runs in it (an agent's or yours)"
        );
    }

    #[test]
    fn a_lock_is_said_and_a_stale_one_gets_its_unlock_command() {
        let list = "worktree /r\nHEAD a\nbranch refs/heads/main\n\n\
                    worktree /w/sub\nHEAD b\nbranch refs/heads/x\n\
                    locked claude agent a1 (pid 42 start 9)\n\n\
                    worktree /w/bare\nHEAD c\ndetached\nlocked\n";
        let l = locks(list);
        assert_eq!(l.len(), 2, "{l:?}");
        assert_eq!(l["/w/bare"], "");
        let reason = &l["/w/sub"];
        let repo = Path::new("/r");
        assert_eq!(
            lock_note(reason, repo, "/w/sub", |_| false),
            "locked, stale (pid 42 gone): git -C /r worktree unlock /w/sub"
        );
        assert_eq!(
            lock_note(reason, repo, "/w/sub", |p| p == 42),
            "locked: claude agent a1 (pid 42 start 9)"
        );
        assert_eq!(lock_note("", repo, "/w/bare", |_| false), "locked");
    }

    fn proc(ppid: u32, name: &str, cwd: &str) -> crate::scan::Proc {
        crate::scan::Proc {
            start: None,
            ppid,
            cpu_ms: 0,
            rss_kb: 0,
            name: name.into(),
            cwd: Some(cwd.into()),
            deleted: false,
            args: Some(format!("{name} --flag")),
            started: None,
            pgid: None,
            sid: None,
            zombie: false,
            service: None,
        }
    }

    #[test]
    fn leftovers_are_stopped_but_never_an_agents_a_panes_or_the_callers() {
        let procs = Procs(std::collections::HashMap::from([
            (1, proc(0, "init", "/")),
            (10, proc(1, "bun", "/w/done/web")), // left behind: stopped
            (20, proc(1, "herdr", "/w/done")),
            (21, proc(20, "zsh", "/w/done")), // a pane's shell
            (30, proc(1, "claude", "/w/other")),
            (31, proc(30, "bash", "/w/other")),
            (32, proc(31, "cargo", "/w/done")), // an agent elsewhere runs it here
            (40, proc(1, "sh", "/w/done")),     // the caller's ancestor
            (41, proc(40, "agent-fleet", "/w/done")),
            (50, proc(1, "vite", "/w/donee")), // a sibling directory
        ]));
        let mine = crate::scan::lineage(&procs, 41);
        assert_eq!(mine, HashSet::from([41, 40, 1]));
        let (stop, guarded) = leftovers(&procs, "/w/done", &mine);
        let pids: Vec<u32> = stop.iter().map(|l| l.pid).collect();
        assert_eq!(pids, [10]);
        assert_eq!(stop[0].command, "bun --flag");
        assert_eq!(guarded, ["agent-fleet", "cargo", "herdr", "sh", "zsh"]);
        assert_eq!(
            blocked(false, false, None, &dead(), 0, &guarded[1..2]).unwrap(),
            "cargo runs in it (an agent's or yours)"
        );
    }

    #[test]
    fn leftovers_never_stop_a_service_or_a_zombie() {
        let mut service = proc(1, "fileserver", "/w/done/srv");
        service.service = Some("files.service".into());
        let mut zombie = proc(1, "old-worker", "/w/done");
        zombie.zombie = true;
        let procs = Procs(std::collections::HashMap::from([
            (1, proc(0, "init", "/")),
            (10, service),
            (11, zombie),
        ]));
        let (stop, guarded) = leftovers(&procs, "/w/done", &HashSet::new());
        assert!(
            stop.is_empty(),
            "service-owned and dead processes are not leftovers"
        );
        assert_eq!(guarded, ["fileserver"]);
    }

    #[tokio::test]
    async fn a_leftover_is_stopped_and_a_reused_pid_is_not_hit() {
        let dir = tempfile::tempdir().unwrap();
        // The worktree path names a symlink; the process's cwd is the resolved directory.
        let (target, link) = (dir.path().join("real"), dir.path().join("link"));
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let path = link.to_str().unwrap().to_string();
        // Orphaned, as a leftover is: not under the agent that may be running this test.
        let out = std::process::Command::new("sh")
            .args(["-c", "sleep 60 >/dev/null 2>&1 & echo $!"])
            .current_dir(&path)
            .output()
            .unwrap();
        let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        let procs = crate::scan::table().expect("cwds readable");
        let (them, _) = leftovers(&procs, &path, &HashSet::new());
        assert!(them.iter().any(|l| l.pid == pid), "{them:?}");
        let mut reused = them.clone();
        for l in &mut reused {
            l.started = l.started.map(|t| t - chrono::Duration::seconds(5));
        }
        assert_eq!(
            crate::scan::stop(&reused, &path, crate::scan::GRACE)
                .await
                .unwrap(),
            "stopped "
        );
        assert!(crate::scan::alive(pid), "another start time: not hit");
        let line = crate::scan::stop(&them, &path, crate::scan::GRACE)
            .await
            .unwrap();
        assert!(line.contains(&format!("{pid} TERM")), "{line}");
    }

    #[tokio::test]
    async fn a_sweep_takes_a_leftovers_group_but_never_a_child_in_its_own_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap().to_string();
        let (im, g1, g2, inner) = (
            dir.path().join("im"),
            dir.path().join("g1"),
            dir.path().join("g2"),
            dir.path().join("inner.sh"),
        );
        // The leftover must be reparented — anything still parented to the test is under an
        // agent's own tree and correctly guarded — so a launching shell spawns it and dies.
        // `POSIX::setsid` rather than setsid(8): the binary does not exist on macOS.
        std::fs::write(
            &inner,
            format!(
                "#!/bin/sh\necho $$ > {}\nsleep 60 & echo $! > {}\nperl -MPOSIX -e 'POSIX::setsid(); exec \"sleep\",\"60\"' & echo $! > {}\nexec sleep 60\n",
                im.display(),
                g1.display(),
                g2.display()
            ),
        )
        .unwrap();
        std::process::Command::new("sh")
            .args(["-c", &format!("sh {} &", inner.display())])
            .current_dir(&path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .unwrap();
        let mark = |f: &std::path::Path| {
            for _ in 0..100 {
                // The shell creates the file before it writes the pid: an empty read is a retry.
                if let Some(pid) = std::fs::read_to_string(f)
                    .ok()
                    .and_then(|s| s.trim().parse().ok())
                {
                    return pid;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            panic!("the child never wrote its pid");
        };
        let (leftover, group_child, own_session) = (mark(&im), mark(&g1), mark(&g2));
        // The mark lands at spawn — perl still has to reach POSIX::setsid before its group
        // is its own. Wait for the table to show it, or the sweep reads it as a group-mate.
        let procs = {
            let mut found = None;
            for _ in 0..100 {
                let t = crate::scan::table().expect("cwds readable");
                if t.0
                    .get(&own_session)
                    .is_some_and(|p| p.pgid == Some(own_session))
                {
                    found = Some(t);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            found.expect("the own-session child never made its own group")
        };
        let started = procs.0.get(&leftover).and_then(|p| p.started);
        let them = vec![crate::scan::Leftover {
            pid: leftover,
            started,
            command: "sleep".into(),
        }];
        let line = crate::scan::stop(&them, &path, crate::scan::GRACE)
            .await
            .unwrap();
        assert!(line.contains(&group_child.to_string()), "{line}");
        assert!(!line.contains(&own_session.to_string()), "{line}");
        assert!(
            crate::scan::alive(own_session),
            "a descendant that made its own session is a tree of its own"
        );
        // cleanup: kill the surviving session's whole group (its leader is the pid itself).
        // SAFETY: killpg only sends a signal, to the session the child made for itself.
        unsafe { libc::killpg(own_session as i32, libc::SIGKILL) };
    }

    fn state_with(path: &str, cwd: &str) -> State {
        let now = Utc::now();
        let mut s = State::default();
        let w = Worktree {
            state: WorktreeState {
                host: "h".into(),
                path: path.into(),
                repo: "/r/main".into(),
                branch: Some("b".into()),
                head: "abc".into(),
                unpushed: 0,
                dirty: 0,
                dirty_submodules: 0,
                files: vec![],
                last_commit: now,
                in_main: true,
                herdr: true,
            },
            since: now,
            orphaned: None,
        };
        s.worktrees.insert(worktree_key("h", path), w);
        s.agents.insert(
            "agent:h/s/c-1".into(),
            Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Working,
                since: now,
                worked: None,
                finished: None,
                session: String::new(),
                usage: Some(Usage {
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some(cwd.into()),
                    ts: now,
                    behind: None,
                }),
            },
        );
        s
    }

    #[test]
    fn a_live_agents_worktree_is_kept_and_named() {
        let s = state_with("/w/c-1", "/w/c-1/src");
        let agents = crate::state::workers(&s)
            .remove(&worktree_key("h", "/w/c-1"))
            .unwrap();
        assert_eq!(
            blocked(
                false,
                false,
                None,
                &crate::tree::Tree::Held {
                    owners: agents.iter().cloned().collect()
                },
                0,
                &[]
            )
            .unwrap(),
            "c-1 works in it"
        );
        let s = state_with("/w/c-1", "/elsewhere");
        assert!(crate::state::workers(&s).is_empty());
    }

    #[test]
    fn repos_are_the_connected_ones_and_the_hosts() {
        let s = state_with("/w/c-1", "/w/c-1");
        let reg = BTreeMap::from([("o/a".to_string(), PathBuf::from("/r/a"))]);
        let here = Some(PathBuf::from("/r/here"));
        let all = repos(reg.clone(), &s, "h", here.clone(), None).unwrap();
        let dirs: Vec<&Path> = all.iter().map(|(_, d)| d.as_path()).collect();
        assert_eq!(
            dirs,
            [
                Path::new("/r/a"),
                Path::new("/r/main"),
                Path::new("/r/here")
            ]
        );
        assert_eq!(
            repos(reg.clone(), &s, "other", None, None).unwrap().len(),
            1
        );
        assert_eq!(
            repos(reg.clone(), &s, "h", None, Some("o/a"))
                .unwrap()
                .len(),
            1
        );
        assert!(repos(reg, &s, "h", here, Some("o/b")).is_err());

        // The checkout you are in, spelled through a symlink, is the connected one.
        let dir = tempfile::tempdir().unwrap();
        let (checkout, link) = (dir.path().join("co"), dir.path().join("link"));
        std::fs::create_dir(&checkout).unwrap();
        std::os::unix::fs::symlink(&checkout, &link).unwrap();
        let reg = BTreeMap::from([("o/c".to_string(), link)]);
        let got = repos(reg, &State::default(), "h", Some(checkout), None).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
    }

    struct Stub(std::sync::Mutex<Option<State>>, bool);

    fn alone(state: State) -> Ownership {
        let none = Ok(Default::default());
        Ownership::new(state, Ok(vec![]), none, Ok(vec![]), Ok(BTreeSet::new()))
    }

    impl Fleet for Stub {
        async fn snapshot(&self) -> Result<(State, Option<String>)> {
            let s = self.0.lock().unwrap().clone();
            Ok((s.context("500")?, None))
        }
        async fn task(&self, _: &str, _: Known, _: Option<String>) -> Result<String> {
            unimplemented!()
        }
        async fn tell(&self, _: &str, _: &str) -> Result<String> {
            unimplemented!()
        }
        async fn answer(
            &self,
            _: &str,
            _: &crate::client::Press,
        ) -> Result<Option<crate::client::Held>> {
            unimplemented!()
        }
        fn cli(&self) -> Vec<String> {
            unimplemented!()
        }
        fn instance(&self) -> &str {
            "no-such-instance"
        }
        async fn hub(&self) -> String {
            unimplemented!()
        }
        fn host(&self) -> String {
            "h".into()
        }
        fn never_had_fleet(&self) -> bool {
            self.1
        }
        async fn other_states(&self) -> Result<Vec<(String, Result<State>)>> {
            Ok(vec![])
        }
        fn attribution(&self) -> Result<crate::sweep::Attribution> {
            Ok(Default::default())
        }
        fn checkouts(&self) -> Result<Vec<PathBuf>> {
            Ok(vec![])
        }
        fn kept(&self, _: &State, _: &Others) -> Kept {
            match KEPT.with_borrow(Clone::clone) {
                Some(kept) => Ok(kept),
                None => Err(anyhow::anyhow!("torn")),
            }
        }
    }

    thread_local! {
        /// What `Stub` says a person keeps; `None`: that cannot be read.
        static KEPT: std::cell::RefCell<Option<BTreeSet<String>>> =
            const { std::cell::RefCell::new(Some(BTreeSet::new())) };
    }

    /// A checkout with a linked worktree `tree` on branch `done`: (dir, checkout, tree, tip).
    fn checkout() -> (tempfile::TempDir, PathBuf, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (repo, tree) = (root.join("repo"), root.join("tree"));
        let tree = tree.to_str().unwrap().to_string();
        std::fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "maintenance.auto", "false"],
            &["config", "user.name", "t"],
            &["config", "user.email", "t@example.com"],
            &["config", "commit.gpgsign", "false"],
            &["commit", "-q", "--allow-empty", "-m", "one"],
            &["worktree", "add", "-q", "-b", "done", &tree],
        ] {
            git(&repo, args).unwrap_or_else(|| panic!("{args:?}"));
        }
        let tip = git(&repo, &["rev-parse", "done"]).unwrap();
        (dir, repo, tree, tip)
    }

    #[tokio::test]
    async fn an_unreadable_state_is_no_empty_fleet_unless_there_never_was_one() {
        let down = |never| Stub(std::sync::Mutex::new(None), never);
        assert!(ownership(&down(false)).await.is_err());
        assert!(
            ownership(&down(true))
                .await
                .unwrap()
                .0
                .state
                .agents
                .is_empty()
        );

        let dir = tempfile::tempdir().unwrap();
        let dirs = [dir.path().to_path_buf()];
        assert!(no_fleet_files(&dirs));
        for file in ["token", "hub", "hub.db", "replica.db", "spool.jsonl"] {
            std::fs::write(dir.path().join(file), "x").unwrap();
            assert!(!no_fleet_files(&dirs), "{file}");
            std::fs::remove_file(dir.path().join(file)).unwrap();
        }

        // `ls` then judges no tree removable, and says why.
        let (_dir, repo, tree, _) = checkout();
        let list = git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
        let procs = Procs(Default::default());
        let j = judge(&repo, &list, &tree, None, "h", &repo, Some(&procs));
        assert_eq!(j.block.unwrap(), "agents unknown");
    }

    #[test]
    fn a_marker_keeps_the_tree_until_its_agent_is_proven_gone() {
        let (_dir, repo, tree, _) = checkout();
        let gone = "agent:h/s/gone";
        let judged = |own: &Ownership| removable(&repo, &tree, own, "h", &repo);
        assert_eq!(judged(&alone(State::default())), Ok(vec![]), "unmarked");
        let mark = crate::scan::worktree_gitdir(&tree)
            .unwrap()
            .join(crate::scan::SPAWN_MARK);
        std::fs::write(&mark, gone).unwrap();
        assert!(matches!(
            tree_at(&State::default(), "h", &tree, &[], Utc::now(), &|_| Some(
                gone.into()
            )),
            crate::tree::Tree::Foreign
        ));
        // Young: a booting agent, or one the state has not heard of yet.
        assert_eq!(
            judged(&alone(State::default())).unwrap_err(),
            "marked for gone, which the fleet state does not know, too recently to be gone"
        );
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(26 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&mark)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(judged(&alone(State::default())), Ok(vec![]), "forgotten");
        // Another instance on this machine knows it, or may.
        let other = |state: Result<State>| {
            Ownership::new(
                State::default(),
                Ok(vec![("two".into(), state)]),
                Ok(Default::default()),
                Ok(vec![]),
                Ok(BTreeSet::new()),
            )
        };
        let mut up = state_with("/w/x", "/w/x");
        let agent = up.agents.get("agent:h/s/c-1").unwrap().clone();
        up.agents.insert(gone.into(), agent);
        assert_eq!(
            judged(&other(Ok(up))).unwrap_err(),
            "marked for gone, an agent of instance two"
        );
        assert_eq!(judged(&other(Ok(State::default()))), Ok(vec![]));
        assert_eq!(
            judged(&other(Err(anyhow::anyhow!("401")))).unwrap_err(),
            "marked for gone, and instance two cannot be read: 401"
        );
        // Renamed: up under another id, so the old one is no proof.
        let mut renamed = State::default();
        renamed.renamed.insert(gone.into(), "agent:h/s/new".into());
        assert!(judged(&alone(renamed)).is_err());
    }

    #[tokio::test]
    async fn ownership_and_the_tip_are_read_again_before_a_removal() {
        let (_dir, repo, tree, tip) = checkout();
        let fleet = Stub(std::sync::Mutex::new(Some(State::default())), false);
        let was = (Some("done"), tip.as_str());
        assert!(recheck(&fleet, &repo, &tree, was, &repo).await.is_ok());
        // An agent moved in since the first read.
        *fleet.0.lock().unwrap() = Some(state_with(&tree, &tree));
        let why = recheck(&fleet, &repo, &tree, was, &repo).await;
        assert_eq!(why.unwrap_err(), "c-1 works in it");
        // The hub failed since.
        *fleet.0.lock().unwrap() = None;
        let why = recheck(&fleet, &repo, &tree, was, &repo).await;
        assert_eq!(why.unwrap_err(), "fleet state unreadable: 500");
        // A commit landed since.
        *fleet.0.lock().unwrap() = Some(State::default());
        git(
            Path::new(&tree),
            &["commit", "-q", "--allow-empty", "-m", "two"],
        )
        .unwrap();
        let why = recheck(&fleet, &repo, &tree, was, &repo).await;
        assert_eq!(why.unwrap_err(), "it moved since it was checked");
    }

    #[test]
    fn a_branch_is_deleted_only_at_the_checked_tip_and_never_while_checked_out() {
        let (_dir, repo, tree, tip) = checkout();
        let has = || git(&repo, &["rev-parse", "-q", "--verify", "refs/heads/done"]);
        let why = delete_branch(&repo, "done", &tip).unwrap_err();
        assert_eq!(why, format!("checked out in {tree}"));
        git(Path::new(&tree), &["checkout", "-q", "--detach"]).unwrap();
        git(&repo, &["branch", "-f", "done", "main"]).unwrap();
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "two"]).unwrap();
        git(&repo, &["branch", "-f", "done", "main"]).unwrap();
        let why = delete_branch(&repo, "done", &tip).unwrap_err();
        assert_eq!(why, "not at the checked tip any more");
        let now = has().expect("kept");
        let line = delete_branch(&repo, "done", &now).unwrap();
        assert_eq!(line, format!("Deleted branch done (was {}).", &now[..7]));
        assert_eq!(has(), None);
    }

    /// #2151: the one-branch delete asks what the scan asks: in the default branch or not.
    #[test]
    fn one_branch_goes_only_when_it_is_finished() {
        let (_dir, repo, tree, _) = checkout();
        git(Path::new(&tree), &["checkout", "-q", "--detach"]).unwrap();
        let tip = |b: &str| git(&repo, &["rev-parse", b]).unwrap();
        git(&repo, &["branch", "-f", "done", "main"]).unwrap();
        git(
            Path::new(&tree),
            &["commit", "-q", "--allow-empty", "-m", "w"],
        )
        .unwrap();
        git(Path::new(&tree), &["branch", "-f", "work", "HEAD"]).unwrap();
        // A repository with no forge and no remote: the local default branch is the proof.
        let judged = Judging {
            of: listed(crate::forge::Forge::None, "o/r", || unreachable!()),
            base: "main".into(),
            default: "main".into(),
        };
        let delete = |b: &str| delete_judged(&repo, &judged, b, &tip(b));
        assert_eq!(delete("work").unwrap_err(), "it is not proved finished");
        assert_eq!(delete("main").unwrap_err(), "it is not proved finished");
        delete("done").unwrap();
        assert!(git(&repo, &["rev-parse", "-q", "--verify", "refs/heads/done"]).is_none());
    }

    fn nobody(
        _: &Path,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<crate::scan::Probe, String>> + Send + '_>>
    {
        Box::pin(async { Ok(Default::default()) })
    }

    fn held(
        _: &Path,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<crate::scan::Probe, String>> + Send + '_>>
    {
        Box::pin(async {
            Ok(crate::scan::Probe {
                holders: vec![4_000_000],
                unseen: vec![],
            })
        })
    }

    fn unseen(
        _: &Path,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<crate::scan::Probe, String>> + Send + '_>>
    {
        Box::pin(async {
            Ok(crate::scan::Probe {
                holders: vec![],
                unseen: vec![7],
            })
        })
    }

    fn broken(
        _: &Path,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<crate::scan::Probe, String>> + Send + '_>>
    {
        Box::pin(async { Err("no table".into()) })
    }

    fn no_pr<'a>(
        _: &'a Path,
        _: &'a str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }

    #[allow(clippy::too_many_arguments)]
    async fn reap_idle(
        repo: &Path,
        path: &str,
        own: &Ownership,
        host: &str,
        now: chrono::DateTime<Utc>,
        probe: crate::sweep::Prober,
        pr_head: crate::sweep::PrHead,
        machine: Option<&Path>,
    ) -> Result<(Vec<u32>, Option<String>), Idle> {
        let looks = Looks::default();
        super::reap_idle(repo, path, own, host, now, probe, pr_head, machine, &looks).await
    }

    /// `checkout` with every commit on a remote ref.
    fn pushed() -> (tempfile::TempDir, PathBuf, String, String) {
        let (dir, repo, tree, tip) = checkout();
        git(&repo, &["update-ref", "refs/remotes/origin/done", &tip]).unwrap();
        (dir, repo, tree, tip)
    }

    /// The rule `days` from now, with nothing running in the tree.
    async fn ruled(repo: &Path, tree: &str, own: &Ownership, days: i64) -> Idle {
        let now = Utc::now() + chrono::Duration::days(days);
        idle_tree(repo, tree, own, "h", now, nobody, no_pr).await
    }

    fn keeps(got: Idle, want: &str) {
        match got {
            Idle::Keep(why) => assert!(why.contains(want), "{why}"),
            Idle::Owned(why) => assert!(why.contains(want), "{why}"),
            other => panic!("expected to keep for {want}: {other:?}"),
        }
    }

    fn no_owner() -> Ownership {
        alone(State::default())
    }

    #[tokio::test]
    async fn an_unowned_idle_tree_goes_with_its_ignored_files_and_not_before() {
        let (_dir, repo, tree, _) = pushed();
        std::fs::write(repo.join(".git/info/exclude"), ".env\n").unwrap();
        std::fs::write(Path::new(&tree).join(".env"), "K=1").unwrap();
        let own = no_owner();
        assert!(matches!(
            ruled(&repo, &tree, &own, 2).await,
            Idle::Waits { .. }
        ));
        let now = Utc::now() + chrono::Duration::days(4);
        let got = reap_idle(&repo, &tree, &own, "h", now, nobody, no_pr, None).await;
        assert_eq!(got.unwrap().0, Vec::<u32>::new());
        assert!(!Path::new(&tree).exists());
        assert!(repo.exists());
        assert!(git(&repo, &["rev-parse", "-q", "--verify", "refs/heads/done"]).is_some());
    }

    /// #2882: a tree whose HEAD the repository of a reviewed pull request holds is idle work of
    /// nobody; with that repository silent it stays, and says so.
    #[tokio::test]
    async fn an_idle_tree_on_a_reviewed_head_goes_once_its_repository_shows_it() {
        let (dir, repo, tree, _) = pushed();
        let at = Path::new(&tree);
        let run = |args: &[&str]| {
            let mut c = std::process::Command::new("git");
            c.args(["-c", "user.email=t@t", "-c", "user.name=t", "-C", &tree]);
            assert!(c.args(args).status().unwrap().success(), "{args:?}");
        };
        run(&["checkout", "-q", "--detach"]);
        run(&["commit", "-q", "--allow-empty", "-m", "the PR"]);
        let head = git(at, &["rev-parse", "HEAD"]).unwrap();
        let other = dir.path().join("other.git");
        let to = other.to_str().unwrap();
        run(&["init", "-q", "--bare", to]);
        run(&["push", "-q", to, "HEAD:refs/pull/7/head"]);
        let key = format!("url.{to}.insteadOf");
        run(&["config", &key, "https://github.com/other/lib.git"]);
        let ended = serde_json::json!({"ended": {
            "sha": head.trim(), "at": "2026-01-01T00:00:00Z", "recorded_reviews": [{
                "sha": head.trim(), "findings": 0, "by": "agent:h/s/gone",
                "at": "2026-01-01T00:00:00Z",
            }],
        }});
        let mut s = State::default();
        s.prs
            .insert("other/lib#7".into(), serde_json::from_value(ended).unwrap());
        let (own, now) = (alone(s), Utc::now() + chrono::Duration::days(4));
        let hidden = dir.path().join("hidden.git");
        std::fs::rename(&other, &hidden).unwrap();
        match idle_tree(&repo, &tree, &own, "h", now, nobody, no_pr).await {
            Idle::Keep(why) => assert!(why.contains("did not answer"), "{why}"),
            got => panic!("{got:?}"),
        }
        std::fs::rename(&hidden, &other).unwrap();
        {
            // #2968: its work is saved, and it still goes only on a person's yes.
            let _line = crate::since::tests::fleet_comes_later();
            let got = reap_idle(&repo, &tree, &own, "h", now, nobody, no_pr, None).await;
            let Err(Idle::Keep(why)) = got else {
                panic!("{got:?}")
            };
            assert!(why.contains("before the fleet") && at.exists(), "{why}");
        }
        let got = reap_idle(&repo, &tree, &own, "h", now, nobody, no_pr, None).await;
        assert!(got.is_ok() && !at.exists(), "{got:?}");
    }

    /// #2882: the hook of the clone an idle tree stands in is not asked about a head another
    /// repository holds; about any other it is, and a container that works in the tree keeps it.
    #[tokio::test]
    async fn an_idle_tree_of_another_repository_goes_past_the_hook_of_its_clone() {
        use crate::retire::{containers::tests as docker, reviewed::tests::elsewhere};
        for (case, asked, goes) in [
            ("reviewed elsewhere", false, true),
            ("the clone's own pull request", true, false),
            ("a running container", false, false),
        ] {
            let (dir, repo, tree, _) = pushed();
            let slug = match case {
                "the clone's own pull request" => "o/r",
                _ => "other/lib",
            };
            let why = elsewhere(dir.path(), Path::new(&tree), slug);
            let request = serde_json::json!({
                "name": "rv", "agent": "agent:h/s/gone", "host": "h", "session": "s",
                "repo": "o/r", "branch": "rv", "profile": "y", "brief": "b", "why": why,
            });
            let request = serde_json::from_value(request).unwrap();
            let asked_at = Utc::now() - chrono::Duration::days(9);
            let sp = crate::state::Spawn::requested(request, "host:h".into(), "p".into(), asked_at);
            let mut s = State::default();
            s.spawns.insert("e1".into(), sp);
            let log = stand_in(&repo, "echo no merged PR names this HEAD >&2; exit 1");
            if case == "a running container" {
                docker::fake(
                    dir.path(),
                    &[docker::container("db-1", "running", &tree, "")],
                );
            }
            let (own, now) = (alone(s), Utc::now() + chrono::Duration::days(4));
            let got = reap_idle(&repo, &tree, &own, "h", now, nobody, no_pr, None).await;
            assert_eq!(log.exists(), asked, "{case}: {got:?}");
            assert_eq!(!Path::new(&tree).exists(), goes, "{case}: {got:?}");
            match got {
                Ok((_, note)) => assert!(note.unwrap().contains("may remain"), "{case}"),
                Err(Idle::Keep(why)) if asked => assert!(why.contains("no merged PR"), "{why}"),
                Err(Idle::Keep(why)) => assert!(why.contains("docker stop db-1"), "{why}"),
                Err(other) => panic!("{case}: {other:?}"),
            }
        }
    }

    /// A second linked tree beside `done`, pushed as it is.
    fn another(repo: &Path, tree: &str) -> String {
        let next = Path::new(tree).with_file_name("next");
        let next = next.to_str().unwrap().to_string();
        git(repo, &["worktree", "add", "-q", "-b", "next", &next]).unwrap();
        next
    }

    async fn reaped(repo: &Path, tree: &str) -> Result<(Vec<u32>, Option<String>), Idle> {
        let now = Utc::now() + chrono::Duration::days(4);
        reap_idle(repo, tree, &no_owner(), "h", now, nobody, no_pr, None).await
    }

    /// The repository's `hook`, which notes its arguments and then does `then`.
    fn stand_in(repo: &Path, then: &str) -> PathBuf {
        std::fs::create_dir_all(repo.join(".agent-fleet")).unwrap();
        let log = repo.join(".git/hook-ran");
        let script = format!("#!/bin/sh\necho \"$*\" >> '{}'\n{then}\n", log.display());
        crate::write_script(&repo.join(".agent-fleet/hook"), &script);
        log
    }

    /// #2034: an idle tree is removed by the repository's own hook, run once with its path; one
    /// the hook refuses stays, and the next still goes.
    #[tokio::test]
    async fn an_idle_tree_is_removed_by_the_repositorys_hook_and_stays_when_it_refuses() {
        let (_dir, repo, tree, _) = pushed();
        let next = another(&repo, &tree);
        let log = stand_in(
            &repo,
            "case \"$2\" in */next) git worktree remove \"$2\" ;; *) echo database busy >&2; exit 1 ;; esac",
        );
        let Err(Idle::Keep(why)) = reaped(&repo, &tree).await else {
            panic!("a refused tree is kept")
        };
        assert!(why.contains("database busy"), "{why}");
        assert!(Path::new(&tree).exists());
        reaped(&repo, &next).await.unwrap();
        assert!(!Path::new(&next).exists());
        let ran = std::fs::read_to_string(log).unwrap();
        assert_eq!(ran, format!("retire {tree}\nretire {next}\n"));
    }

    /// A hook that says it went well and leaves the tree: nothing here removes it.
    #[tokio::test]
    async fn a_tree_its_hook_leaves_on_disk_stays() {
        let (_dir, repo, tree, _) = pushed();
        stand_in(&repo, "exit 0");
        let Err(Idle::Keep(why)) = reaped(&repo, &tree).await else {
            panic!("the tree is there")
        };
        assert!(why.contains("still on disk"), "{why}");
        assert!(Path::new(&tree).exists());
    }

    /// A hook past its limit is ended with what it started, and the tree stays.
    #[tokio::test]
    async fn a_hook_that_hangs_is_ended_with_its_children_and_the_tree_stays() {
        let (_dir, repo, tree, _) = pushed();
        let pid = repo.join(".git/child");
        stand_in(
            &repo,
            &format!("sleep 300 &\necho $! > '{}'\nwait", pid.display()),
        );
        crate::retire::SCRIPT_LIMIT_HERE.set(Some(std::time::Duration::from_secs(3)));
        let got = reaped(&repo, &tree).await;
        crate::retire::SCRIPT_LIMIT_HERE.set(None);
        assert!(matches!(got, Err(Idle::RanPast(_))), "{got:?}");
        assert!(Path::new(&tree).exists());
        let child: u32 = std::fs::read_to_string(pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        for _ in 0..100 {
            if !crate::scan::alive(child) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(!crate::scan::alive(child), "the hook's child still runs");
    }

    /// A repository with both runs its retire script, the one `agent-fleet retire` picks.
    #[tokio::test]
    async fn a_proven_retire_script_runs_and_the_hook_does_not() {
        let (_dir, repo, tree, _) = pushed();
        let hook = stand_in(&repo, "git worktree remove \"$2\"");
        let ran = repo.join(".git/script-ran");
        crate::write_script(
            &repo.join(crate::retire::REPO_RETIRE),
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ngit worktree remove \"$1\"\n",
                ran.display()
            ),
        );
        for args in [
            &["add", crate::retire::REPO_RETIRE][..],
            &["commit", "-q", "-m", "retire.sh"],
            &["update-ref", "refs/remotes/origin/main", "HEAD"],
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        ] {
            git(&repo, args).unwrap_or_else(|| panic!("{args:?}"));
        }
        reaped(&repo, &tree).await.unwrap();
        assert!(!Path::new(&tree).exists());
        assert_eq!(std::fs::read_to_string(ran).unwrap(), format!("{tree}\n"));
        assert!(!hook.exists(), "the hook ran too");
    }

    /// #2997: the records of trees deleted by hand go, one by one. A locked one stays, and so
    /// does that of a tree another git is adding.
    #[tokio::test]
    async fn dev_clean_takes_the_records_of_deleted_trees_and_no_other() {
        let (dir, repo, tree, _) = checkout();
        let locked = dir.path().canonicalize().unwrap().join("locked");
        let locked = locked.to_str().unwrap();
        git(
            &repo,
            &["worktree", "add", "-q", "--lock", "-b", "l", locked],
        )
        .unwrap();
        for gone in [tree.as_str(), locked] {
            std::fs::remove_dir_all(gone).unwrap();
        }
        let begun = crate::treelock::unfinished_add(&repo);
        let fleet = Stub(std::sync::Mutex::new(Some(State::default())), false);
        let repos = vec![("r".to_string(), repo.clone())];
        run(&fleet, &repos, Some(&no_owner()), true).await;
        let list = git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
        let listed = |tree: &str| list.contains(&format!("worktree {tree}\n"));
        assert!(!listed(&tree), "deleted by hand: {list}");
        assert!(listed(locked), "locked: {list}");
        assert!(begun.exists(), "another add under way");
    }

    /// `dev clean` leaves a repository's other trees for the next run once its script ran past
    /// its limit, and says so.
    #[tokio::test]
    async fn dev_clean_stops_at_a_hook_that_ran_past_its_limit() {
        let (_dir, repo, tree, _) = pushed();
        let next = another(&repo, &tree);
        let log = stand_in(&repo, "exec sleep 300");
        for tree in [&tree, &next] {
            backdate(tree);
        }
        crate::retire::SCRIPT_LIMIT_HERE.set(Some(std::time::Duration::from_secs(3)));
        let fleet = Stub(std::sync::Mutex::new(Some(State::default())), true);
        let repos = [("o/r".to_string(), repo.clone())];
        let out = run(&fleet, &repos, Some(&no_owner()), true).await;
        crate::retire::SCRIPT_LIMIT_HERE.set(None);
        assert_eq!(
            std::fs::read_to_string(log).unwrap().lines().count(),
            1,
            "{out}"
        );
        assert!(out.contains("wait for the next run"), "{out}");
        assert!(
            Path::new(&tree).exists() && Path::new(&next).exists(),
            "{out}"
        );
    }

    /// #2851: with a fetch that failed, a stale remote ref is no proof that a branch is pushed
    /// or in main.
    #[tokio::test]
    async fn no_branch_is_deleted_on_a_remote_ref_a_failed_fetch_left() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, repo) = (dir.path().join("origin.git"), dir.path().join("repo"));
        git(
            dir.path(),
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        )
        .unwrap();
        git(dir.path(), &["clone", "-q", "origin.git", "repo"]).unwrap();
        for args in [
            &["checkout", "-qb", "main"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "i",
                "--allow-empty",
            ],
            &["push", "-q", "origin", "main"],
            &["remote", "set-head", "origin", "main"],
            &["branch", "done"],
        ] {
            git(&repo, args).unwrap();
        }
        let tip = git(&repo, &["rev-parse", "done"]).unwrap();
        let merged = Pr {
            tip: tip.clone(),
            branch: "done".into(),
            state: "MERGED".into(),
            number: 1,
        };
        let judged = |prs: Vec<Pr>| {
            let mut notes = Vec::new();
            let unheard = fetch(&repo, &mut notes);
            let (open, note) = (Open::Known(Vec::new()), None);
            let of = Listed { prs, open, note };
            let why = why_scanned(&repo, &of, "origin/main", "done", &tip, unheard);
            (why, notes.join("; "))
        };
        assert_eq!(judged(Vec::new()).0, Some("in main"));
        std::fs::rename(&origin, dir.path().join("away.git")).unwrap();
        let (why, notes) = judged(Vec::new());
        assert_eq!(why, None);
        assert!(notes.contains("until a fetch answers"), "{notes}");
        assert_eq!(judged(vec![merged]).0, Some("pr"));
    }

    /// Every time the idle rule reads in `tree`, ten days old.
    fn backdate(tree: &str) {
        let gitdir = crate::scan::worktree_gitdir(tree).unwrap();
        std::fs::write(gitdir.join("logs/HEAD"), "").unwrap();
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 86400);
        for file in [gitdir.join("commondir"), gitdir.join("HEAD"), tree.into()] {
            let file = std::fs::File::open(file).unwrap();
            file.set_modified(then).unwrap();
        }
    }

    /// A `retire.sh` that is not the default branch's may not run, and git does not remove the
    /// tree in its place.
    #[tokio::test]
    async fn an_unproven_retire_script_keeps_the_tree() {
        let (_dir, repo, tree, _) = pushed();
        std::fs::create_dir_all(repo.join(".agent-fleet")).unwrap();
        crate::write_script(
            &repo.join(crate::retire::REPO_RETIRE),
            "#!/bin/sh\ngit worktree remove \"$1\"\n",
        );
        let got = reaped(&repo, &tree).await;
        assert!(matches!(got, Err(Idle::Keep(_))), "{got:?}");
        assert!(Path::new(&tree).exists());
    }

    /// #1544: the fleet's lock of an agent nothing here has up is no block; the proofs decide,
    /// and the removal lifts it.
    #[tokio::test]
    async fn an_idle_reap_lifts_the_lock_of_a_gone_agent() {
        let (_dir, repo, tree, _) = pushed();
        let reason = crate::treelock::reason("agent:h/s/gone");
        git(&repo, &["worktree", "lock", "--reason", &reason, &tree]).unwrap();
        let (own, now) = (no_owner(), chrono::Utc::now() + chrono::Duration::days(4));
        reap_idle(&repo, &tree, &own, "h", now, nobody, no_pr, None)
            .await
            .unwrap();
        assert!(!Path::new(&tree).exists());
    }

    #[tokio::test]
    async fn a_forgotten_agents_marker_does_not_keep_the_tree_but_a_young_one_does() {
        let (_dir, repo, tree, _) = pushed();
        let mark = crate::scan::worktree_gitdir(&tree)
            .unwrap()
            .join(crate::scan::SPAWN_MARK);
        std::fs::write(&mark, "agent:h/s/gone").unwrap();
        keeps(ruled(&repo, &tree, &no_owner(), 4).await, "too recently");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(26 * 3600);
        let file = std::fs::File::options().write(true).open(&mark).unwrap();
        file.set_modified(old).unwrap();
        assert!(matches!(
            ruled(&repo, &tree, &no_owner(), 4).await,
            Idle::Ready { .. }
        ));
    }

    #[tokio::test]
    async fn the_main_checkout_and_a_locked_tree_stay() {
        let (_dir, repo, tree, _) = pushed();
        let main = repo.to_str().unwrap();
        keeps(ruled(&repo, main, &no_owner(), 4).await, "main checkout");
        git(&repo, &["worktree", "lock", "--reason", "mine", &tree]).unwrap();
        keeps(ruled(&repo, &tree, &no_owner(), 4).await, "locked: mine");
    }

    #[tokio::test]
    async fn a_linked_tree_the_fleet_runs_from_stays() {
        let (_dir, repo, tree, _) = pushed();
        let with = |checkouts: Result<Vec<PathBuf>>| {
            Ownership::new(
                State::default(),
                Ok(vec![]),
                Ok(Default::default()),
                checkouts,
                Ok(BTreeSet::new()),
            )
        };
        let own = with(Ok(vec![PathBuf::from(&tree)]));
        keeps(
            ruled(&repo, &tree, &own, 4).await,
            "a connected repository's checkout",
        );
        let own = with(Err(anyhow::anyhow!("bad toml")));
        keeps(ruled(&repo, &tree, &own, 4).await, "unreadable");
        let clone = Path::new(crate::update::COMPILED_CLONE);
        assert!(needed(&no_owner(), clone).is_err());
        assert!(needed(&no_owner(), Path::new(&tree)).is_ok());
    }

    #[tokio::test]
    async fn an_outer_tree_stays_while_a_fresh_or_locked_one_lies_below_it() {
        let (_dir, repo, tree, _) = pushed();
        std::fs::write(repo.join(".git/info/exclude"), "in/\n").unwrap();
        let inner = format!("{tree}/in/x");
        git(&repo, &["worktree", "add", "-q", "--detach", &inner]).unwrap();
        let below = format!("worktree {inner} lies below it");
        keeps(ruled(&repo, &tree, &no_owner(), 4).await, &below);
        git(&repo, &["worktree", "lock", &inner]).unwrap();
        keeps(ruled(&repo, &tree, &no_owner(), 4).await, &below);
        git(&repo, &["worktree", "unlock", &inner]).unwrap();
        git(&repo, &["worktree", "remove", &inner]).unwrap();
        assert!(matches!(
            ruled(&repo, &tree, &no_owner(), 4).await,
            Idle::Ready { .. }
        ));
    }

    #[tokio::test]
    async fn any_owner_in_any_instance_or_an_unreadable_one_keeps_the_tree() {
        let (_dir, repo, tree, _) = pushed();
        let owned = || spawned(None, &tree, vec![]);
        let dead = spawned(
            None,
            &tree,
            vec![Known::AgentDown(crate::event::AgentDown {
                agent: "agent:h/s/a".into(),
                reason: None,
                session: None,
            })],
        );
        let with = |others: Result<Vec<(String, Result<State>)>>| {
            let (none, kept) = (Ok(Default::default()), Ok(BTreeSet::new()));
            Ownership::new(State::default(), others, none, Ok(vec![]), kept)
        };
        for (own, want) in [
            (alone(owned()), "it has an owner"),
            (alone(dead), "it has an owner"),
            (alone(state_with(&tree, &tree)), "it has an owner"),
            (
                with(Ok(vec![("two".into(), Ok(owned()))])),
                "it has an owner (instance two)",
            ),
            (
                with(Ok(vec![("two".into(), Err(anyhow::anyhow!("401")))])),
                "instance two cannot be read",
            ),
            (with(Err(anyhow::anyhow!("no dir"))), "cannot be listed"),
            (
                Ownership::new(
                    State::default(),
                    Ok(vec![]),
                    Err(anyhow::anyhow!("bad")),
                    Ok(vec![]),
                    Ok(BTreeSet::new()),
                ),
                "attributed trees unreadable",
            ),
        ] {
            keeps(ruled(&repo, &tree, &own, 4).await, want);
        }
        // Attributed to a live agent; not to one nobody remembers.
        let attributed = |state: State, agent: &str| {
            let trees = BTreeSet::from([tree.clone()]);
            let attr = BTreeMap::from([(agent.to_string(), trees)]);
            let kept = Ok(BTreeSet::new());
            Ownership::new(state, Ok(vec![]), Ok(attr), Ok(vec![]), kept)
        };
        let up = state_with("/w/x", "/w/x");
        let own = attributed(up, "agent:h/s/c-1");
        keeps(ruled(&repo, &tree, &own, 4).await, "an agent uses it");
        let own = attributed(State::default(), "agent:h/s/c-1");
        assert!(matches!(
            ruled(&repo, &tree, &own, 4).await,
            Idle::Ready { .. }
        ));
    }

    #[tokio::test]
    async fn a_holder_or_a_failed_probe_keeps_the_tree_and_an_unseen_process_does_not() {
        let (_dir, repo, tree, _) = pushed();
        let now = Utc::now() + chrono::Duration::days(4);
        let run = async |probe| idle_tree(&repo, &tree, &no_owner(), "h", now, probe, no_pr).await;
        keeps(run(held).await, "in use by pid 4000000");
        keeps(run(broken).await, "no table");
        assert!(matches!(run(unseen).await, Idle::Ready { unseen, .. } if unseen == [7]));
    }

    #[tokio::test]
    async fn unique_work_keeps_the_tree() {
        let (_dir, repo, tree, tip) = pushed();
        let at = Path::new(&tree);
        let ruled = async || ruled(&repo, &tree, &no_owner(), 4).await;
        // Untracked, though a config hides it.
        git(&repo, &["config", "status.showUntrackedFiles", "no"]).unwrap();
        std::fs::write(at.join("new"), "x").unwrap();
        keeps(ruled().await, "dirty");
        git(at, &["add", "new"]).unwrap();
        keeps(ruled().await, "dirty");
        git(at, &["commit", "-q", "-m", "local"]).unwrap();
        keeps(ruled().await, "unpushed");
        // Pushed, then changed where `status` is told not to look.
        git(at, &["update-ref", "refs/remotes/origin/done", "HEAD"]).unwrap();
        git(at, &["update-index", "--assume-unchanged", "new"]).unwrap();
        std::fs::write(at.join("new"), "y").unwrap();
        keeps(ruled().await, "new, which git is told not to look at");
        git(at, &["update-index", "--no-assume-unchanged", "new"]).unwrap();
        git(at, &["checkout", "-q", "new"]).unwrap();
        // A repository of its own under an ignored dir, its commit nowhere else.
        std::fs::write(repo.join(".git/info/exclude"), "ign/\n").unwrap();
        let nested = at.join("ign/n");
        std::fs::create_dir_all(&nested).unwrap();
        git(&nested, &["init", "-q"]).unwrap();
        let commit = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "only here",
        ];
        git(&nested, &commit).unwrap();
        assert!(matches!(ruled().await, Idle::Keep(_)), "{tip}");
        std::fs::remove_dir_all(at.join("ign")).unwrap();
        assert!(matches!(ruled().await, Idle::Ready { .. }));
    }

    /// `pushed`, with the files `a` and `d/b`.
    fn pushed_files() -> (tempfile::TempDir, PathBuf, String) {
        let (dir, repo, tree, _) = pushed();
        let at = Path::new(&tree);
        std::fs::create_dir(at.join("d")).unwrap();
        for f in ["a", "d/b"] {
            std::fs::write(at.join(f), "x\n").unwrap();
        }
        git(at, &["add", "."]).unwrap();
        git(at, &["commit", "-q", "-m", "files"]).unwrap();
        git(at, &["update-ref", "refs/remotes/origin/done", "HEAD"]).unwrap();
        (dir, repo, tree)
    }

    /// #2960: a sparse checkout marks every file it leaves out. With only pushed work it goes;
    /// with a changed file on disk it stays, and so does a tree with either mark on one.
    #[tokio::test]
    async fn hidden_changes_keep_an_idle_tree_and_a_sparse_checkout_alone_does_not() {
        let (_dir, repo, tree) = pushed_files();
        let at = Path::new(&tree);
        git(at, &["sparse-checkout", "set", "--cone", "e"]).unwrap();
        assert!(!at.join("d").exists());
        let ruled = async || ruled(&repo, &tree, &no_owner(), 4).await;
        let got = ruled().await;
        assert!(matches!(got, Idle::Ready { .. }), "{got:?}");
        std::fs::create_dir(at.join("d")).unwrap();
        std::fs::write(at.join("d/b"), "y\n").unwrap();
        keeps(ruled().await, "dirty");
        std::fs::remove_dir_all(at.join("d")).unwrap();
        // In a sparse checkout git takes the mark off a file that is on disk by itself.
        git(at, &["sparse-checkout", "disable"]).unwrap();
        std::fs::write(at.join("a"), "y\n").unwrap();
        for flag in ["assume-unchanged", "skip-worktree"] {
            git(at, &["update-index", &format!("--{flag}"), "a"]).unwrap();
            keeps(ruled().await, "a, which git is told not to look at");
            git(at, &["update-index", &format!("--no-{flag}"), "a"]).unwrap();
        }
        git(at, &["checkout", "-q", "a"]).unwrap();
        assert!(matches!(ruled().await, Idle::Ready { .. }));
        assert!(reaped(&repo, &tree).await.is_ok());
        assert!(!at.exists());
    }

    /// #2960: what `dev clean` and the TUI's `x` remove a tree with, by git and by a script.
    #[tokio::test]
    async fn hidden_changes_stop_dev_clean() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            for script in [false, true] {
                let (_dir, repo, tree) = pushed_files();
                if script {
                    stand_in(&repo, "git worktree remove --force \"$2\"");
                }
                let at = Path::new(&tree);
                git(at, &["update-index", flag, "a"]).unwrap();
                std::fs::write(at.join("a"), "y\n").unwrap();
                let got = crate::tui::retire(&repo.to_string_lossy(), &tree, None).await;
                let why = got.err().map(|n| n.to_string()).unwrap_or_default();
                assert!(why.contains(" a "), "{flag}, script {script}: {why:?}");
                assert!(at.join("a").exists(), "{flag}, script {script}");
            }
        }
    }

    #[tokio::test]
    async fn work_resets_the_idle_time_and_a_read_a_fetch_or_gc_does_not() {
        let (_dir, repo, tree, _) = pushed();
        let at = Path::new(&tree);
        let gitdir = crate::scan::worktree_gitdir(&tree).unwrap();
        // Ten days old: every file `last_used` reads, and the reflog's one entry.
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 86400);
        let log = gitdir.join("logs/HEAD");
        let entry = std::fs::read_to_string(&log).unwrap();
        let seconds = entry
            .split('\t')
            .next()
            .and_then(|head| head.split_whitespace().rev().nth(1))
            .unwrap();
        let old = (Utc::now() - chrono::Duration::days(10)).timestamp();
        std::fs::write(&log, entry.replace(seconds, &old.to_string())).unwrap();
        for file in [gitdir.join("commondir"), gitdir.join("HEAD"), at.into()] {
            let file = std::fs::File::open(file).unwrap();
            file.set_modified(then).unwrap();
        }
        let idle_for = || Utc::now() - last_used(&tree).unwrap();
        assert!(idle_for() > chrono::Duration::days(9));
        git(at, &["status"]).unwrap();
        git(at, &["log", "-1"]).unwrap();
        git(at, &["fetch", "-q", repo.to_str().unwrap(), "main"]).unwrap();
        git(&repo, &["gc", "-q"]).unwrap();
        assert!(idle_for() > chrono::Duration::days(9));
        assert!(matches!(
            ruled(&repo, &tree, &no_owner(), 0).await,
            Idle::Ready { .. }
        ));
        git(at, &["commit", "-q", "--allow-empty", "-m", "work"]).unwrap();
        assert!(idle_for() < chrono::Duration::hours(1));
        std::fs::remove_file(&log).unwrap();
        keeps(ruled(&repo, &tree, &no_owner(), 4).await, "unpushed");
        git(at, &["update-ref", "refs/remotes/origin/done", "HEAD"]).unwrap();
        keeps(
            ruled(&repo, &tree, &no_owner(), 4).await,
            "no time of last use",
        );
    }

    /// Not a test: the process `a_sealed_process_keeps_the_tree_only_when_its_argv_names_it`
    /// runs. It hides itself as the fleet's daemons do, says so and waits to be killed.
    #[cfg(target_os = "linux")]
    #[test]
    fn sealed_process_helper() {
        let Ok(ready) = std::env::var("AF_SEALED_READY") else {
            return;
        };
        // SAFETY: clears this process's own dumpable flag.
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
        std::fs::write(ready, "").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_sealed_process_keeps_the_tree_only_when_its_argv_names_it() {
        let (dir, repo, tree, _) = pushed();
        let now = Utc::now() + chrono::Duration::days(4);
        for named in [false, true] {
            let ready = dir.path().join(format!("ready-{named}"));
            let mut c = std::process::Command::new(std::env::current_exe().unwrap());
            c.args(["--exact", "worktree::tests::sealed_process_helper"]);
            if named {
                // One more test filter, matching nothing.
                c.arg(&tree);
            }
            let mut child = c
                .env("AF_SEALED_READY", &ready)
                .current_dir("/")
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            for _ in 0..600 {
                if ready.exists() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            assert!(ready.exists(), "the helper never sealed itself");
            let probe = crate::sweep::real_probe;
            let got = idle_tree(&repo, &tree, &no_owner(), "h", now, probe, no_pr).await;
            let pid = child.id();
            child.kill().unwrap();
            child.wait().unwrap();
            match got {
                Idle::Keep(why) if named => {
                    assert!(why.starts_with(&format!("in use by pid {pid}")), "{why}");
                }
                Idle::Ready { unseen, .. } if !named => {
                    assert!(unseen.contains(&pid), "{unseen:?}");
                }
                other => panic!("named {named}: {other:?}"),
            }
        }
    }

    use crate::since::{Line, tests as since};

    /// The host's sweep and `dev clean` both ask `idle_tree`.
    #[tokio::test]
    async fn an_idle_tree_from_before_the_fleet_stays_and_a_later_one_goes() {
        let (_dir, repo, tree, _) = pushed();
        const STAYS: &str = "from before the fleet";
        for line in since::sparing() {
            let _line = since::pretend(line);
            keeps(ruled(&repo, &tree, &no_owner(), 4).await, STAYS);
            // An agent may claim a person's tree: its mark alone proves nothing.
            let gd = crate::scan::worktree_gitdir(&tree).unwrap();
            std::fs::write(gd.join(crate::scan::SPAWN_MARK), "agent:h/s/gone").unwrap();
            assert!(crate::sweep::before_fleet(&tree).is_some());
            std::fs::remove_file(gd.join(crate::scan::SPAWN_MARK)).unwrap();
        }
        for line in [Line::NoFile, Line::Unknown("x".into())] {
            let _line = since::pretend(line);
            keeps(ruled(&repo, &tree, &no_owner(), 4).await, STAYS);
        }
        let ready = async || {
            matches!(
                ruled(&repo, &tree, &no_owner(), 4).await,
                Idle::Ready { .. }
            )
        };
        assert!(ready().await, "`existing`: as before there was the line");
        let _line = since::fleet_was_first();
        assert!(ready().await);
        reaped(&repo, &tree).await.unwrap();
        assert!(!Path::new(&tree).exists());
    }

    /// A worktree a person made in a project before they connected it is theirs, though the fleet
    /// was here first; one the fleet or its agent made there goes as before.
    #[tokio::test]
    async fn a_project_connected_later_loses_no_tree_from_before() {
        use crate::connected_since::tests as projects;
        let (_dir, repo, tree, _) = pushed();
        let _line = since::fleet_was_first();
        const STAYS: &str = "from before its project was connected";
        let ready = async || {
            matches!(
                ruled(&repo, &tree, &no_owner(), 4).await,
                Idle::Ready { .. }
            )
        };
        assert!(ready().await, "no list yet: by the computer's time");
        {
            let _list = projects::connected(&repo, -1);
            assert!(ready().await, "it was made after the connection");
        }
        let _list = projects::connected(&repo, 1);
        keeps(ruled(&repo, &tree, &no_owner(), 4).await, STAYS);
        assert!(crate::born::record(&crate::born::Birth {
            path: tree.clone(),
            agent: "agent:h/s/dv-1".into(),
            session: None,
            task: None,
            at: Utc::now(),
            command: None,
        }));
        assert!(crate::sweep::before_fleet(&tree).is_none());
    }

    /// Put back from a backup a tree is born anew; its first reflog entry still tells.
    #[test]
    fn a_tree_put_back_from_a_backup_keeps_its_age() {
        let (_dir, _repo, tree, _) = pushed();
        let _line = since::fleet_was_first();
        assert!(crate::sweep::before_fleet(&tree).is_none());
        let log = crate::scan::worktree_gitdir(&tree)
            .unwrap()
            .join("logs/HEAD");
        let zero = "0".repeat(40);
        let old = format!("{zero} {zero} A <a@b> 1700000000 +0000\tcheckout\n");
        let now = std::fs::read_to_string(&log).unwrap();
        std::fs::write(&log, old + &now).unwrap();
        assert!(crate::sweep::before_fleet(&tree).is_some());
    }

    /// Whatever the line says, also when it was unknown and `setup` began anew.
    #[test]
    fn the_fleets_own_tree_is_known_by_its_birth_record() {
        let (_dir, _repo, tree, _) = pushed();
        assert!(crate::born::record(&crate::born::Birth {
            path: tree.clone(),
            agent: "agent:h/s/dv-1".into(),
            session: None,
            task: None,
            at: Utc::now(),
            command: None,
        }));
        for line in [Line::Unknown("x".into()), Line::SetUp { time: Utc::now() }] {
            let _line = since::pretend(line);
            assert!(crate::sweep::before_fleet(&tree).is_none());
        }
        let _line = since::fleet_comes_later();
        assert!(crate::sweep::before_fleet(&tree).is_none());
        // Nor by old dates in git's folder for it, which on a Mac move its birth back too.
        let gd = crate::scan::worktree_gitdir(&tree).unwrap();
        let old = std::time::SystemTime::now() - 30 * IDLE;
        for file in [gd.join("commondir"), gd.clone()] {
            std::fs::File::open(file)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let _line = since::fleet_was_first();
        assert!(crate::sweep::before_fleet(&tree).is_none());
        std::fs::remove_file(gd.join("agent-fleet-birth")).unwrap();
        assert!(crate::sweep::before_fleet(&tree).is_some());
    }

    #[tokio::test]
    async fn dev_clean_names_a_tree_from_before_the_fleet_and_how_to_remove_it() {
        let (_dir, repo, tree, _) = pushed();
        let _line = since::fleet_comes_later();
        let repos = [("o/r".to_string(), repo.clone())];
        let fleet = Stub(std::sync::Mutex::new(Some(State::default())), true);
        let said = run(&fleet, &repos, Some(&no_owner()), true).await;
        assert!(
            said.contains("1 worktree stays, it is from before the fleet"),
            "{said}"
        );
        assert!(
            said.contains(&tree) && said.contains("worktree remove <path>"),
            "{said}"
        );
        assert!(
            said.contains("such as .env") && !said.contains("--force"),
            "{said}"
        );
        assert!(Path::new(&tree).exists());
    }

    /// Whoever runs it in a project nobody connected wants the cleaning; in one just connected it
    /// waits until a host has noted since when.
    #[tokio::test]
    async fn dev_clean_goes_as_before_where_nobody_connected_the_project() {
        use crate::connected_since::tests::not_noted;
        let (_dir, repo, tree, _) = pushed();
        let _line = since::fleet_was_first();
        let repos = [("o/r".to_string(), repo.clone())];
        const STAYS: &str = "it is from before its project was connected";
        for (connected, stays) in [(&[][..], false), (&[&*repo][..], true)] {
            let _list = not_noted(Some(connected));
            let fleet = Stub(std::sync::Mutex::new(Some(State::default())), true);
            let said = run(&fleet, &repos, Some(&no_owner()), true).await;
            assert_eq!(said.contains(STAYS), stays, "{said}");
            let idle = matches!(
                ruled(&repo, &tree, &no_owner(), 4).await,
                Idle::Ready { .. }
            );
            assert_eq!(idle, !stays, "the rule `dev clean` asks");
        }
    }

    /// A tree nobody owns with `n` changed files the default branch has, pushed, its last commit
    /// two hours old: (dir, checkout, tree).
    fn landed_tree(n: usize) -> (tempfile::TempDir, PathBuf, String) {
        use crate::sweep::deletions::tests::{ago, many, tree_at};
        let (dir, repo, tree) = tree_at("t", ago(7200));
        many(&repo, &tree, n);
        let tree = tree.to_str().unwrap().to_string();
        (dir, repo, tree)
    }

    fn changed(tree: &str) -> usize {
        let args = ["status", "--porcelain", "--untracked-files=all"];
        git(Path::new(tree), &args).unwrap().lines().count()
    }

    /// #3100: the files of a tree are all on the default branch: it goes like a clean one, after
    /// the same 3 days, and the log says what it held.
    #[tokio::test]
    async fn an_idle_tree_whose_files_the_default_branch_has_goes_without_a_word() {
        let (_dir, repo, tree) = landed_tree(199);
        assert!(matches!(
            ruled(&repo, &tree, &no_owner(), 2).await,
            Idle::Waits { .. }
        ));
        assert_eq!(changed(&tree), 199, "judged, and nothing written");
        let tip = git(Path::new(&tree), &["rev-parse", "HEAD"]).unwrap();
        let (_, note) = reaped(&repo, &tree).await.unwrap();
        assert!(!Path::new(&tree).exists());
        let note = note.unwrap();
        for part in [
            "199 changed files",
            "0 of them only in an earlier",
            tip.trim(),
        ] {
            assert!(note.contains(part), "{note}");
        }
    }

    /// #3100: a tree goes with what it ignores, clean or not; the note names the secret files,
    /// the notes and the pictures the checkout does not have so, and nothing of what is in them.
    #[tokio::test]
    async fn the_note_of_a_removal_names_the_ignored_files_that_went_with_the_tree() {
        use std::os::unix::fs::PermissionsExt;
        for files in [0, 3] {
            let (_dir, repo, tree) = landed_tree(files);
            let put = |at: &Path, f: &str, text: &str| {
                let f = at.join(f);
                std::fs::create_dir_all(f.parent().unwrap()).unwrap();
                std::fs::write(f, text).unwrap();
            };
            let at = Path::new(&tree);
            for (f, here, there) in [
                (".env", "KEY=same", "KEY=same"),
                ("app/.env", "KEY=hers", "KEY=mine"),
                ("shut/.env", "KEY=shut", "KEY=shut"),
                ("gen/out", "one", "two"),
            ] {
                put(&repo, f, here);
                put(at, f, there);
            }
            put(at, "src/.env", "KEY=alone");
            put(at, "gen/login.md", "KEY of the test login");
            put(at, "gen/.pytest_cache/README.md", "made");
            put(at, "gen/dist/README.md", "made");
            put(at, "gen/dialog.PNG", "a picture");
            put(at, "gen/dist/logo.png", "made");
            let shut = std::fs::Permissions::from_mode(0o000);
            std::fs::set_permissions(at.join("shut/.env"), shut).unwrap();
            // Root reads it all the same.
            let is_shut = std::fs::read(at.join("shut/.env")).is_err();

            let (_, note) = reaped(&repo, &tree).await.unwrap();
            assert!(!at.exists(), "it keeps nothing");
            let note = note.unwrap();
            for part in [
                r#""app/.env" differs"#,
                r#""src/.env" only there"#,
                r#""gen/login.md" only there"#,
                r#""gen/dialog.PNG" only there"#,
            ] {
                assert!(note.contains(part), "{files}: {part}: {note}");
            }
            let unread = note.contains(r#""shut/.env" cannot be read"#);
            assert_eq!(unread, is_shut, "{files}: {note}");
            assert!(!note.contains(r#"".env""#), "the same there: {note}");
            assert!(!note.contains("gen/out") && !note.contains("KEY"), "{note}");
            for made in ["README", "logo"] {
                assert!(!note.contains(made), "nobody made it by hand: {note}");
            }
            assert_eq!(note.contains("already on the default branch"), files > 0);
        }
        // However many pictures there are, the secret and the note come first.
        let (_dir, repo, tree) = landed_tree(0);
        let shots = Path::new(&tree).join("gen");
        std::fs::create_dir_all(shots.join("z")).unwrap();
        for n in 0..25 {
            std::fs::write(shots.join(format!("{n:02}.png")), "a picture").unwrap();
        }
        std::fs::write(shots.join("z/.env"), "KEY").unwrap();
        std::fs::write(shots.join("z/told.md"), "a note").unwrap();
        let note = reaped(&repo, &tree).await.unwrap().1.unwrap();
        let first =
            r#"went with it: "gen/z/.env" only there, "gen/z/told.md" only there, "gen/00.png""#;
        assert!(note.contains(first), "{note}");
        assert!(note.ends_with(" and 7 more"), "{note}");

        let (_dir, repo, tree) = landed_tree(0);
        assert_eq!(
            reaped(&repo, &tree).await.unwrap().1,
            None,
            "nothing to say"
        );
    }

    /// #3100: each of these keeps the tree, and every file in it as it was.
    #[tokio::test]
    async fn what_keeps_a_clean_idle_tree_keeps_one_the_default_branch_has() {
        use crate::sweep::deletions::tests::{ago, git_at};
        type Make = fn(&Path, &str);
        let cases: [(&str, Make); 8] = [
            ("dirty", |_, t| {
                std::fs::write(Path::new(t).join("many/0"), "mine\n").unwrap();
            }),
            ("locked: mine", |co, t| {
                git(co, &["worktree", "lock", "--reason", "mine", t]).unwrap();
            }),
            // An agent of another host may have made it.
            ("marked for dv-1", |_, t| {
                let gitdir = crate::scan::worktree_gitdir(t).unwrap();
                std::fs::write(gitdir.join(crate::scan::SPAWN_MARK), "agent:far/s/dv-1").unwrap();
            }),
            ("unpushed", |_, t| {
                let at = ["commit", "-q", "--allow-empty", "-m", "mine"];
                git_at(Path::new(t), ago(7200), &at);
            }),
            ("dirty", |_, t| {
                let t = Path::new(t);
                std::fs::write(t.join("src/a"), "stashed\n").unwrap();
                git_at(t, ago(0), &["stash", "push", "-q", "--", "src/a"]);
            }),
            ("rebase", |_, t| {
                let gitdir = crate::scan::worktree_gitdir(t).unwrap();
                std::fs::create_dir(gitdir.join("rebase-merge")).unwrap();
            }),
            ("dirty", |_, t| {
                let t = Path::new(t);
                git(t, &["update-index", "--assume-unchanged", "src/a"]).unwrap();
                std::fs::write(t.join("src/a"), "hidden\n").unwrap();
            }),
            ("dirty", |_, t| {
                let back = ["update-ref", "refs/remotes/origin/main", "HEAD"];
                git(Path::new(t), &back).unwrap();
            }),
        ];
        for (n, (why, make)) in cases.into_iter().enumerate() {
            let (_dir, repo, tree) = landed_tree(3);
            make(&repo, &tree);
            let before = changed(&tree);
            match reaped(&repo, &tree).await {
                Err(got) => keeps(got, why),
                Ok(_) => panic!("{n}, {why}: it went"),
            }
            assert_eq!(changed(&tree), before, "{n}, {why}");
        }
        let (_dir, repo, tree) = landed_tree(3);
        let now = Utc::now() + chrono::Duration::days(4);
        let own = no_owner();
        let got = reap_idle(&repo, &tree, &own, "h", now, held, no_pr, None).await;
        keeps(got.unwrap_err(), "in use by pid");
        assert_eq!(changed(&tree), 3);
    }

    thread_local! {
        static LOOKS_IN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Somebody comes in after the first look.
    fn comes_in(
        _: &Path,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<crate::scan::Probe, String>> + Send + '_>>
    {
        let n = LOOKS_IN.replace(LOOKS_IN.get() + 1);
        Box::pin(async move {
            Ok(crate::scan::Probe {
                holders: if n == 0 { vec![] } else { vec![4_000_000] },
                unseen: vec![],
            })
        })
    }

    /// #3100: a tree is written in last, so what can refuse its removal does so before.
    #[tokio::test]
    async fn a_removal_that_would_refuse_puts_nothing_back() {
        let (_dir, repo, tree) = landed_tree(3);
        let (own, now) = (no_owner(), Utc::now() + chrono::Duration::days(4));
        LOOKS_IN.set(0);
        let got = reap_idle(&repo, &tree, &own, "h", now, comes_in, no_pr, None).await;
        keeps(got.unwrap_err(), "in use by pid");
        assert_eq!(changed(&tree), 3, "somebody came in");
        // A script that is not the default branch's may not run.
        std::fs::create_dir_all(repo.join(".agent-fleet")).unwrap();
        crate::write_script(
            &repo.join(crate::retire::REPO_RETIRE),
            "#!/bin/sh\nexit 0\n",
        );
        assert!(reaped(&repo, &tree).await.is_err());
        assert_eq!(changed(&tree), 3, "a script that may not run");
    }

    /// #3100: the project's own script meets a clean tree, and removes it or refuses. Refused,
    /// the tree says what was put back, and goes as a clean one 3 days later.
    #[tokio::test]
    async fn the_projects_script_runs_on_the_clean_tree_and_its_refusal_leaves_a_record() {
        use crate::sweep::deletions::PutBack;
        let clean =
            "[ -z \"$(git -C \"$2\" status --porcelain)\" ] || { echo not clean >&2; exit 1; }";
        let (_dir, repo, tree) = landed_tree(3);
        stand_in(&repo, &format!("{clean}\ngit worktree remove \"$2\""));
        let got = reaped(&repo, &tree).await;
        assert!(got.is_ok() && !Path::new(&tree).exists(), "{got:?}");

        let (_dir, repo, tree) = landed_tree(3);
        stand_in(
            &repo,
            &format!("{clean}\necho the database is up >&2; exit 1"),
        );
        assert_eq!(PutBack::said(&tree), None);
        keeps(
            reaped(&repo, &tree).await.unwrap_err(),
            "the database is up",
        );
        assert_eq!(changed(&tree), 0, "it is clean now");
        let said = PutBack::said(&tree).unwrap();
        assert!(said.contains("many/0 (in "), "{said}");
        stand_in(&repo, "git worktree remove \"$2\"");
        reaped(&repo, &tree).await.unwrap();
        assert!(!Path::new(&tree).exists());
    }

    /// #3301: a person's "keep" holds a clean tree, and one the default branch has; a record of it
    /// that cannot be read holds every one.
    #[tokio::test]
    async fn a_tree_a_person_kept_stays_until_they_say_otherwise() {
        let now = Utc::now() + chrono::Duration::days(4);
        for files in [0, 3] {
            let (_dir, repo, tree) = landed_tree(files);
            let own = |kept| {
                let none = Ok(Default::default());
                Ownership::new(State::default(), Ok(vec![]), none, Ok(vec![]), kept)
            };
            let reap = async |kept| {
                let own = own(kept);
                reap_idle(&repo, &tree, &own, "h", now, nobody, no_pr, None).await
            };
            let got = reap(Ok(BTreeSet::from([crate::scan::real(&tree)]))).await;
            keeps(got.unwrap_err(), "a person keeps it");
            let got = reap(Err(anyhow::anyhow!("torn"))).await;
            keeps(got.unwrap_err(), "unreadable: torn");
            assert_eq!(changed(&tree), files);
            reap(Ok(BTreeSet::from(["/w/other".into()]))).await.unwrap();
            assert!(!Path::new(&tree).exists());
        }
    }

    /// #3100: the card about the trees from before the fleet says that all of a tree is committed.
    #[tokio::test]
    async fn a_tree_from_before_the_fleet_is_not_judged_by_what_the_default_branch_has() {
        let (_dir, repo, tree) = landed_tree(3);
        let _line = crate::since::tests::fleet_comes_later();
        let (own, now) = (no_owner(), Utc::now() + chrono::Duration::days(4));
        let got = idle_by(&repo, &tree, &own, "h", now, nobody, no_pr, true).await;
        keeps(got, "dirty");
    }

    /// #3301: `dev clean` leaves a finished pull request's tree that a person keeps, by what is
    /// read at its start and again before the removal. `x` on that very tree is a later word.
    #[tokio::test]
    async fn dev_clean_leaves_a_finished_tree_a_person_kept() {
        let (dir, repo, tree, tip) = checkout();
        let tip = tip.trim();
        for args in [
            &["remote", "add", "origin", "https://github.com/o/r.git"][..],
            // No test asks GitHub.
            &["config", "protocol.https.allow", "never"],
        ] {
            git(&repo, args).unwrap_or_else(|| panic!("{args:?}"));
        }
        let gh = dir.path().join("gh");
        let pr = serde_json::json!([
            {"headRefName": "done", "state": "MERGED", "headRefOid": tip, "number": 7}
        ]);
        let script =
            format!("#!/bin/sh\ncase \"$*\" in *@me*) echo '{pr}';; *) echo '[]';; esac\n");
        crate::write_script(&gh, &script);
        crate::forge::GH_HERE.set(Some(gh.display().to_string()));
        let fleet = Stub(std::sync::Mutex::new(Some(State::default())), true);
        let repos = [("o/r".to_string(), repo.clone())];
        let of = |kept| {
            let none = Ok(Default::default());
            Ownership::new(State::default(), Ok(vec![]), none, Ok(vec![]), kept)
        };
        let real = crate::scan::real(&tree);
        let set = || BTreeSet::from([real.clone()]);
        // (at the start, before the removal, what it says)
        let cases = [
            (Ok(set()), Some(BTreeSet::new()), "a person keeps it"),
            (Ok(BTreeSet::new()), Some(set()), "a person keeps it"),
            (
                Err(anyhow::anyhow!("torn")),
                Some(BTreeSet::new()),
                "unreadable: torn",
            ),
            (Ok(BTreeSet::new()), None, "unreadable: torn"),
        ];
        for (n, (first, then, why)) in cases.into_iter().enumerate() {
            KEPT.set(then);
            let said = run(&fleet, &repos, Some(&of(first)), true).await;
            assert!(Path::new(&tree).exists(), "{n}: {said}");
            assert!(said.contains(why), "{n}: {said}");
        }
        KEPT.set(Some(set()));
        let was = (Some("done"), tip);
        assert!(recheck(&fleet, &repo, &tree, was, &repo).await.is_ok());
        KEPT.set(Some(BTreeSet::from(["/w/other".into()])));
        let said = run(&fleet, &repos, Some(&of(Ok(BTreeSet::new()))), true).await;
        crate::forge::GH_HERE.set(None);
        assert!(!Path::new(&tree).exists(), "{said}");
    }
}
