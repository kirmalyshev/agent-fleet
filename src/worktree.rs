//! `dev ls` and `dev clean`: the worktrees and local branches of every repository
//! connected on this machine, and which of them are finished.
//!
//! A local branch is stale when its tip is safe somewhere else: it is the head of one of your
//! merged or closed PRs (`pr`), an ancestor of the default branch (`in main`), or contained in
//! `origin/<branch>` (`pushed`). A branch with an open PR is never stale, and local-only commits
//! are never deleted. Only `pr` retires a worktree: one just made off main is `in main` too.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::scan::Procs;
use crate::state::{State, worktree_key};
use crate::tui::Fleet;

/// One of your PRs, as `gh pr list --json headRefName,state,headRefOid,number` gives it.
#[derive(Debug, Clone, Deserialize)]
pub struct Pr {
    #[serde(rename = "headRefName")]
    pub branch: String,
    /// `OPEN`, `MERGED` or `CLOSED`.
    pub state: String,
    #[serde(rename = "headRefOid")]
    pub tip: String,
    pub number: u64,
}

/// Why `branch` at `tip` may be deleted, or `None` to keep it. `in_main`: the tip is an ancestor
/// of the default branch; `pushed`: `origin/<branch>` contains it.
pub fn stale(
    branch: &str,
    tip: &str,
    prs: &[Pr],
    in_main: bool,
    pushed: bool,
) -> Option<&'static str> {
    let mine = || prs.iter().filter(|p| p.branch == branch);
    if mine().any(|p| p.state == "OPEN") {
        None
    } else if mine().any(|p| p.tip == tip) {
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

/// What a removal is judged on: this fleet's state, and the other instances' on this machine.
pub(crate) struct Ownership {
    pub state: State,
    /// Each other instance that has a fleet, by name; an `Err` could not be read.
    others: Result<Vec<(String, Result<State>)>>,
}

/// Reads it, with `Fleet::snapshot`'s note. An unreadable state of this fleet is an error, never
/// an empty fleet: only proof that there was never a fleet reads as no agents.
pub(crate) async fn ownership(fleet: &impl Fleet) -> Result<(Ownership, Option<String>)> {
    let (state, note) = match fleet.snapshot().await {
        Err(_) if fleet.never_had_fleet() => (State::default(), None),
        read => read?,
    };
    let others = fleet.other_states().await;
    Ok((Ownership { state, others }, note))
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
    let mut owners: Vec<String> = Vec::new();
    // A new-tree spawn names no path until it answers; the marker it wrote in the tree names it.
    let marked = marked_agent(path);
    // The marker's agent owns the tree even with no spawn record left: one the state does not
    // know makes it `Foreign`.
    owners.extend(marked.clone());
    for sp in s.spawns.values().filter(|sp| sp.request.host == host) {
        let named = |w: Option<&str>| w.is_some_and(|w| crate::scan::real(w) == path);
        if (named(sp.request.worktree.as_deref())
            || named(sp.result().and_then(|r| r.worktree.as_deref()))
            || marked.as_deref() == Some(sp.request.agent.as_str()))
            && !owners.contains(&sp.request.agent)
        {
            owners.push(sp.request.agent.clone());
        }
    }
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
                let names: Vec<&str> = owners.iter().map(|a| crate::host::short(a)).collect();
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

/// Past `SPAWN_KEPT`, how much older a marker must be before the state's silence about its agent
/// means anything.
const MARK_MARGIN: chrono::Duration = chrono::Duration::hours(1);

/// Why the marker of `agent`, which this fleet's state does not know, still keeps the tree at
/// `path`; `None` once the agent is proven gone: the marker is older than the state remembers a
/// spawn, and no instance on this machine knows the agent (an up agent is never forgotten).
fn marker_holds(own: &Ownership, path: &str, agent: &str) -> Option<String> {
    let name = crate::host::short(agent);
    let written = crate::scan::worktree_gitdir(path)
        .and_then(|d| std::fs::metadata(d.join(crate::scan::SPAWN_MARK)).ok())
        .and_then(|m| m.modified().ok());
    let age = written.map(|t| chrono::Utc::now() - chrono::DateTime::<chrono::Utc>::from(t));
    if age.is_none_or(|age| age <= crate::state::SPAWN_KEPT + MARK_MARGIN) {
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
    let mut seen: BTreeSet<PathBuf> = registered.values().cloned().collect();
    let mut out: Vec<(String, PathBuf)> = registered.into_iter().collect();
    let reported = s.worktrees.values().filter(|w| w.state.host == host);
    for dir in reported.map(|w| PathBuf::from(&w.state.repo)).chain(here) {
        if seen.insert(dir.clone()) {
            let slug = crate::spawn::slug_of(&dir).unwrap_or_else(|| dir.display().to_string());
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
const GIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// A first `git fetch` of a big repository may outlast `GIT_LIMIT`; its timeout only adds a note.
const FETCH_LIMIT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

pub(crate) fn git(dir: &Path, args: &[&str]) -> Option<String> {
    git_within(dir, args, GIT_LIMIT)
}

fn git_within(dir: &Path, args: &[&str], limit: std::time::Duration) -> Option<String> {
    let mut c = std::process::Command::new("git");
    c.arg("-C").arg(dir).args(args);
    let out = crate::kill::limited_sync(c, limit).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn ancestor(dir: &Path, tip: &str, of: &str) -> bool {
    git(dir, &["merge-base", "--is-ancestor", tip, of]).is_some()
}

/// How long `gh pr list` may run: a hung `gh` must not hold a sweep job (#919).
const GH_LIST_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Your PRs in `slug`: one `gh pr list`, killed (with its process group) past `GH_LIST_LIMIT`.
/// `AGENT_FLEET_GH` names the binary.
pub fn prs(slug: &str) -> Result<Vec<Pr>> {
    let gh = std::env::var("AGENT_FLEET_GH").unwrap_or_else(|_| "gh".into());
    prs_with(&gh, slug, GH_LIST_LIMIT)
}

fn prs_with(gh: &str, slug: &str, limit: std::time::Duration) -> Result<Vec<Pr>> {
    let mut c = std::process::Command::new(gh);
    c.args([
        "pr", "list", "-R", slug, "--state", "all", "--author", "@me",
    ])
    .args([
        "--limit",
        "1000",
        "--json",
        "headRefName,state,headRefOid,number",
    ]);
    let out = crate::kill::limited_sync(c, limit).context("gh pr list")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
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
        .map(|r| lock_note(r, repo, path, crate::scan::alive));
    // An unreadable status (a timeout too) is not a clean tree (#902).
    let status = git(Path::new(path), &["status", "--porcelain"]);
    let dirty = status.as_deref().map_or(0, |o| o.lines().count());
    let (tree, unknown) = match own {
        None => (crate::tree::Tree::Foreign, Some("agents unknown".into())),
        Some(own) => {
            let s = &own.state;
            let agents = crate::doctor::workers(s)
                .remove(&worktree_key(host, path))
                .unwrap_or_default();
            let mut marked = crate::scan::marked_agent(path);
            let mut unknown = None;
            if let Some(a) = marked.as_deref().filter(|a| !knows(s, a)) {
                unknown = marker_holds(own, path, a);
                // Proven gone: the marker names nobody any more.
                if unknown.is_none() {
                    marked = None;
                }
            }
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
        || crate::spawn::find_spawn_entry(s, agent).is_some()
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
    (branch, tip): (Option<&str>, &str),
    here: &Path,
) -> Result<(State, Vec<crate::scan::Leftover>), String> {
    let (own, _) = ownership(fleet)
        .await
        .map_err(|e| format!("fleet state unreadable: {e:#}"))?;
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
    /// Something keeps it — the `blocked` reason.
    Blocked { why: String },
    /// Stale without a PR (`in main`, `pushed`): kept, never retired.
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

/// `procs`: `None` when no cwd could be read; every worktree is then kept.
fn scan(
    slug: &str,
    dir: &Path,
    own: Option<&Ownership>,
    host: &str,
    here: &Path,
    procs: Option<&Procs>,
    groups: &Procs,
) -> Result<Scan> {
    let mut notes = Vec::new();
    if git_within(dir, &["fetch", "origin", "--prune", "--quiet"], FETCH_LIMIT).is_none() {
        notes.push("fetch failed, origin may be stale".into());
    }
    let base = git(dir, &["rev-parse", "--abbrev-ref", "origin/HEAD"])
        .unwrap_or_else(|| "origin/main".into());
    let default = base.trim_start_matches("origin/").to_string();
    let prs = prs(slug).unwrap_or_else(|e| {
        notes.push(format!("gh failed, PR checks skipped: {e:#}"));
        Vec::new()
    });
    let Some(list) = git(dir, &["worktree", "list", "--porcelain"]) else {
        bail!("{} is not a git checkout", dir.display());
    };
    let why = |b: &str, tip: &str| {
        let remote = format!("refs/remotes/origin/{b}");
        let pushed = git(dir, &["rev-parse", "-q", "--verify", &remote]).is_some()
            && ancestor(dir, tip, &remote);
        stale(b, tip, &prs, ancestor(dir, tip, &base), pushed)
    };
    let mut rows = Vec::new();
    for (i, (path, tip, branch)) in crate::scan::parse_worktrees(&list).into_iter().enumerate() {
        let Judged {
            dirty,
            block,
            stops,
        } = judge(dir, &list, &path, own, host, here, procs);
        let reason = branch.as_deref().and_then(|b| why(b, &tip));
        let verdict = verdict(reason, block, stops);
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

/// `dev ls` (`clean` false) or `dev clean`, over `repos`; the report.
pub async fn run(
    fleet: &impl Fleet,
    repos: &[(String, PathBuf)],
    own: Option<&Ownership>,
    clean: bool,
) -> String {
    let here = std::env::current_dir().unwrap_or_default();
    let host = fleet.host();
    let gh = std::env::var("AGENT_FLEET_GH").unwrap_or_else(|_| "gh".into());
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
        let sc = match scan(slug, dir, own, &host, &here, procs.as_ref(), &groups) {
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
                Verdict::Blocked { why } if r.stale == Some("pr") => {
                    out += &format!("  keep worktree {}: {why}\n", r.path);
                }
                _ => {}
            }
        }
        for (b, _, why) in &sc.delete {
            out += &format!("  delete {b} ({why})\n");
        }
        out += &format!(
            "  {} worktrees, {} branches; {} kept (open PR or local-only commits)\n",
            retire.len(),
            sc.delete.len(),
            sc.kept
        );
        if !clean {
            continue;
        }
        let repo = dir.to_string_lossy();
        git(dir, &["worktree", "prune"]);
        let mut branches: Vec<(&str, &str)> = sc
            .delete
            .iter()
            .map(|(b, tip, _)| (b.as_str(), tip.as_str()))
            .collect();
        for r in retire {
            let was = (r.branch.as_deref(), r.tip.as_str());
            let kept = |why: String| format!("  keep worktree {}: {why}\n", r.path);
            // Read again before each step that destroys: the fetches and `gh` calls took long.
            let (mut s, mut leftover) = match recheck(fleet, dir, &r.path, was, &here).await {
                Ok(now) => now,
                Err(why) => {
                    out += &kept(why);
                    continue;
                }
            };
            // Its dev services first, through their own process groups; then what is left.
            match crate::dev::release(Path::new(&r.path)) {
                Ok(Some(line)) => {
                    out += &format!("  {line}\n");
                    (s, leftover) = match recheck(fleet, dir, &r.path, was, &here).await {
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
                if let Err(why) = recheck(fleet, dir, &r.path, was, &here).await {
                    out += &kept(why);
                    continue;
                }
            }
            match crate::tui::retire(&repo, &r.path).await {
                Ok(()) => {
                    out += &format!(
                        "  {}\n",
                        crate::tui::removed_line(fleet, &gh, &repo, &r.path, r.branch.as_deref())
                            .await
                    );
                    branches.extend(r.branch.as_deref().map(|b| (b, r.tip.as_str())));
                }
                Err(e) => out += &format!("  could not remove {}: {e}; branch kept\n", r.path),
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

    use crate::event::{AgentState, Known, WorktreeState};
    use crate::state::{Agent, Usage, Worktree};
    use chrono::Utc;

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
        assert_eq!(stale("merged", "t1", &prs, false, false), Some("pr"));
        assert_eq!(
            stale("merged", "t1", &prs, true, true),
            Some("pr"),
            "merge commit"
        );
        assert_eq!(stale("closed", "t2", &prs, false, false), Some("pr"));
        assert_eq!(
            stale("open", "t3", &prs, true, true),
            None,
            "an open PR is kept"
        );
        assert_eq!(
            stale("moved", "new", &prs, false, false),
            None,
            "commits after the PR"
        );
        assert_eq!(stale("moved", "new", &prs, false, true), Some("pushed"));
        assert_eq!(stale("fresh", "t", &prs, true, false), Some("in main"));
        assert_eq!(
            stale("local", "t", &prs, false, false),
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
                }),
            },
        );
        s
    }

    #[test]
    fn a_live_agents_worktree_is_kept_and_named() {
        let s = state_with("/w/c-1", "/w/c-1/src");
        let agents = crate::doctor::workers(&s)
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
        assert!(crate::doctor::workers(&s).is_empty());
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
    }

    struct Stub(std::sync::Mutex<Option<State>>, bool);

    fn alone(state: State) -> Ownership {
        Ownership {
            state,
            others: Ok(vec![]),
        }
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
        async fn answer(&self, _: &str, _: &str, _: bool) -> Result<String> {
            unimplemented!()
        }
        fn cli(&self) -> Vec<String> {
            unimplemented!()
        }
        fn instance(&self) -> &str {
            unimplemented!()
        }
        fn hub(&self) -> String {
            unimplemented!()
        }
        fn host(&self) -> String {
            "h".into()
        }
        fn never_had_fleet(&self) -> bool {
            self.1
        }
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
        let other = |state: Result<State>| Ownership {
            state: State::default(),
            others: Ok(vec![("two".into(), state)]),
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
}
