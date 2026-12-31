//! Pull requests no live agent owns: an open PR in a fleet repo whose head branch is no live
//! agent's and that has sat untouched for `days`. `classify` is pure; `fetch` and `close` run `gh`.

use crate::fleet_config::{OrphanPrConfig as Config, Watch};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// `gh pr list` cuts `files` at this many; a PR at the cap may hide a guarded file.
const FILES_CAP: usize = 100;
const OPEN_LIMIT: usize = 100;

#[derive(Debug, Clone, PartialEq)]
pub struct Pr {
    pub number: u64,
    pub head: String,
    /// The head commit the snapshot saw: a `Closing` decision re-reads it before acting.
    pub head_sha: String,
    pub draft: bool,
    pub updated: DateTime<Utc>,
    /// Issues the PR closes.
    pub closes: Vec<u64>,
    /// It closes an issue in another repo (or one `gh` did not place): never covered.
    pub foreign: bool,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub repo: String,
    pub open: Vec<Pr>,
    /// Merged PRs: number → the issues they closed.
    pub merged: BTreeMap<u64, Vec<u64>>,
    /// Issue number → `OPEN` or `CLOSED`.
    pub issues: BTreeMap<u64, String>,
}

/// #649's `OrphanPr`, the two states a quiet, unowned PR leaves `classify` in — `Owned` and
/// `Quiet` produce no orphan, `Closed` is the applied answer. `Closing` carries the
/// snapshot's head sha: `close` re-reads the head and the live branches before
/// `gh pr close` and refuses when either moved since the snapshot.
#[derive(Debug, Clone, PartialEq)]
pub enum OrphanPr {
    /// Tell the root coordinator; why a person has to look.
    Reported(&'static str),
    /// A newer merged PR closes the same issue (`by`), or every issue it closes is closed
    /// already (`None`): close it with a comment, keep the branch.
    Closing { by: Option<u64>, head_sha: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Orphan {
    pub repo: String,
    pub number: u64,
    pub age: Duration,
    pub detail: String,
    pub action: OrphanPr,
}

fn guarded(files: &[String], patterns: &[String]) -> bool {
    files.iter().any(|f| {
        patterns.iter().any(|p| {
            if p.ends_with('/') {
                f.starts_with(p.as_str())
            } else {
                f == p || f.rsplit('/').next() == Some(p.as_str())
            }
        })
    })
}

/// The open PRs of `snap` that no live agent's branch owns and that are `cfg.days` quiet.
pub fn classify(
    snap: &Snapshot,
    live: &BTreeSet<String>,
    cfg: &Config,
    now: DateTime<Utc>,
) -> Vec<Orphan> {
    let mut out = Vec::new();
    for pr in &snap.open {
        let age = now - pr.updated;
        if live.contains(&pr.head) || age < Duration::days(cfg.days.into()) {
            continue;
        }
        let newer = |i: &u64| {
            snap.merged
                .iter()
                .find(|(n, closed)| **n > pr.number && closed.contains(i))
                .map(|(n, _)| *n)
        };
        let closed = |i: &u64| snap.issues.get(i).is_some_and(|s| s == "CLOSED");
        // Every issue it closes must be covered, and none may live in another repo.
        let covered = !pr.closes.is_empty()
            && !pr.foreign
            && pr.closes.iter().all(|i| closed(i) || newer(i).is_some());
        let by = pr.closes.iter().find_map(newer);
        let action = if pr.draft {
            OrphanPr::Reported("a draft waits for a person")
        } else if pr.files.len() >= FILES_CAP || guarded(&pr.files, &cfg.guarded) {
            OrphanPr::Reported("touches a guarded surface, waits for a person")
        } else if covered {
            OrphanPr::Closing {
                by,
                head_sha: pr.head_sha.clone(),
            }
        } else {
            OrphanPr::Reported("a newer merged PR or a closed issue does not cover all its issues")
        };
        let issues = if pr.closes.is_empty() {
            "closes no issue".to_string()
        } else {
            let v: Vec<String> = pr
                .closes
                .iter()
                .map(|i| {
                    format!(
                        "#{i} {}",
                        snap.issues.get(i).map_or("?", |s| s).to_lowercase()
                    )
                })
                .collect();
            format!("closes {}", v.join(", "))
        };
        let newer = by
            .map(|n| format!("; #{n} merged since"))
            .unwrap_or_default();
        out.push(Orphan {
            repo: snap.repo.clone(),
            number: pr.number,
            age,
            detail: format!("{}: {}d quiet, {issues}{newer}", pr.head, age.num_days()),
            action,
        });
    }
    out
}

/// The issues in `repo` that `v` closes, and whether it closes any other.
fn closes(v: &Value, repo: &str) -> (Vec<u64>, bool) {
    let (mut here, mut foreign) = (Vec::new(), false);
    for i in v["closingIssuesReferences"]
        .as_array()
        .into_iter()
        .flatten()
    {
        // `gh` gives `repository: {name, owner: {login}}`, not `nameWithOwner`.
        let r = &i["repository"];
        let at = match (r["owner"]["login"].as_str(), r["name"].as_str()) {
            (Some(o), Some(n)) => Some(format!("{o}/{n}")),
            _ => None,
        };
        match (i["number"].as_u64(), at) {
            (Some(n), Some(r)) if r.eq_ignore_ascii_case(repo) => here.push(n),
            _ => foreign = true,
        }
    }
    (here, foreign)
}

/// The watched open PRs of `repo` (under `OPEN_LIMIT` of them, else an error), the last 100
/// merged and 300 issues, read with `gh`. A row missing a field is an error: a PR is never judged
/// on a guess. Under `Watch::Ours` only the `gh` account's PRs are asked for: the rest of ours are
/// on a live agent's branch, and such a PR is no orphan.
pub async fn fetch(bin: &str, repo: &str, watch: Watch) -> Result<Snapshot> {
    let open = crate::forge::orphan_open_prs(bin, repo, watch == Watch::Ours).await?;
    let merged = crate::forge::orphan_merged_prs(bin, repo).await?;
    let issues = crate::forge::orphan_issues(bin, repo).await?;
    let list = |what: &str, v: &Value| -> Result<Vec<Value>> {
        v.as_array()
            .cloned()
            .with_context(|| format!("gh {what}: not a list"))
    };
    let open = list("pr list --state open", &open)?;
    if open.len() >= OPEN_LIMIT {
        bail!(
            "{} has {OPEN_LIMIT} or more open PRs: the list may be cut short",
            repo
        );
    }
    // ponytail: merged and issues cap at their limits; past them a PR is reported, not closed.
    let row = |p: &Value| -> Option<Pr> {
        Some(Pr {
            number: p["number"].as_u64()?,
            head: p["headRefName"].as_str()?.to_string(),
            head_sha: p["headRefOid"].as_str()?.to_string(),
            draft: p["isDraft"].as_bool()?,
            updated: p["updatedAt"].as_str()?.parse().ok()?,
            closes: closes(p, repo).0,
            foreign: closes(p, repo).1,
            files: p["files"]
                .as_array()?
                .iter()
                .map(|f| f["path"].as_str().map(str::to_string))
                .collect::<Option<_>>()?,
        })
    };
    let mut prs = Vec::new();
    for p in &open {
        prs.push(row(p).with_context(|| format!("gh pr list: unreadable PR {}", p["number"]))?);
    }
    Ok(Snapshot {
        repo: repo.to_string(),
        open: prs,
        merged: list("pr list --state merged", &merged)?
            .iter()
            .filter_map(|p| Some((p["number"].as_u64()?, closes(p, repo).0)))
            .collect(),
        issues: list("issue list", &issues)?
            .iter()
            .filter_map(|i| Some((i["number"].as_u64()?, i["state"].as_str()?.to_string())))
            .collect(),
    })
}

/// `close`'s answer: the close ran, or the re-check refused it.
#[derive(Debug, Clone, PartialEq)]
pub enum CloseOut {
    /// `gh pr close` ran; the branch is kept.
    Closed,
    /// What moved since the snapshot: the PR is left open.
    Refused(String),
}

const NAMED: &str = "an open task names it, so it is not closed";

/// Whether an open task's link is this pull request (#3185): its agent was let go, or is to come.
fn kept_in_mind(s: &crate::state::State, repo: &str, n: u64) -> bool {
    crate::release_wait::naming(s, repo, n).next().is_some()
}

/// The `Closing` re-check, the pure half of `close`: the head `gh` reads now must be the
/// snapshot's `snap_sha`, and no live or returning agent may own `head` — nor may an
/// agent's branch be unknown (`live_branches`' `unknown`, the earlier guard of the kind).
/// `Err` is what changed; a refused close is left open, never reported as closed.
fn close_gate(
    snap_sha: &str,
    now_sha: &str,
    head: &str,
    live: &BTreeSet<String>,
    unknown: bool,
) -> Result<(), String> {
    if now_sha != snap_sha {
        return Err("its head moved since the scan".to_string());
    }
    if unknown {
        return Err("an agent's branch is unknown".to_string());
    }
    if live.contains(head) {
        return Err("an agent owns the branch now".to_string());
    }
    Ok(())
}

/// Close PR `n` with a comment; the branch stays. First the `Closing` re-check: `gh pr
/// view` must still name the snapshot's `snap_sha` and the PR must still be open, and
/// `live_branches` on a state folded NOW — `fresh` re-reads it after `gh` answered; the
/// scan's state is stale by the time the close runs — must still find no owner, else
/// the close is refused: the comment claims "no live agent owns this branch" only while
/// that still holds.
pub async fn close<F, Fut>(
    bin: &str,
    repo: &str,
    n: u64,
    by: Option<u64>,
    snap_sha: &str,
    fresh: F,
) -> Result<CloseOut>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<crate::state::State>>,
{
    let v = crate::forge::orphan_pr_now(bin, repo, n).await?;
    if v["state"].as_str() != Some("OPEN") {
        return Ok(CloseOut::Refused(format!(
            "it is {}",
            v["state"].as_str().unwrap_or("gone")
        )));
    }
    let s = fresh().await.context("the live state is unreadable")?;
    let (live, unknown) = live_branches(&s);
    if let Err(why) = close_gate(
        snap_sha,
        v["headRefOid"].as_str().unwrap_or_default(),
        v["headRefName"].as_str().unwrap_or_default(),
        &live,
        unknown,
    ) {
        return Ok(CloseOut::Refused(why));
    }
    if kept_in_mind(&s, repo, n) {
        return Ok(CloseOut::Refused(NAMED.into()));
    }
    let why = match by {
        Some(by) => format!("#{by} merged since and closes the same issue"),
        None => "the issue it closes is closed already".to_string(),
    };
    let comment = format!(
        "Closed by agent-fleet doctor: no live agent owns this branch, and {why}. The branch is kept."
    );
    crate::forge::close_orphan_pr(bin, repo, n, &comment).await?;
    Ok(CloseOut::Closed)
}

/// Head branches of the worktrees live agents work in, and whether some agent has none we can
/// name (no cwd report, no worktree, detached HEAD): then any PR might be its.
pub fn live_branches(s: &crate::state::State) -> (BTreeSet<String>, bool) {
    live_branches_where(s, |_| true)
}

/// `live_branches` of the agents `counts` takes.
pub fn live_branches_where(
    s: &crate::state::State,
    counts: impl Fn(&str) -> bool,
) -> (BTreeSet<String>, bool) {
    let (set, unknown) = live_and_unknown(s, counts);
    (set, !unknown.is_empty())
}

/// The `(host, main checkout)` of an agent's tree record; `None` when it has none.
pub type Held = Option<(String, String)>;

/// Whether an agent with an unknown branch may hold a PR of `slug`: its tree record names one
/// repository. With no record, on another host, or a checkout that names none, any.
pub fn may_hold(
    unknown: &BTreeSet<Held>,
    host: &str,
    slug: &str,
    slug_of: impl Fn(&str) -> Option<String>,
) -> bool {
    unknown.iter().any(|held| match held {
        Some((h, repo)) if h == host => slug_of(repo).is_none_or(|s| s.eq_ignore_ascii_case(slug)),
        _ => true,
    })
}

/// The branches of the live agents, and where each agent with an unknown one stands.
pub fn live_and_unknown(
    s: &crate::state::State,
    counts: impl Fn(&str) -> bool,
) -> (BTreeSet<String>, BTreeSet<Held>) {
    let mut set = BTreeSet::new();
    let mut unknown = BTreeSet::new();
    for (_, a) in s.agents.iter().filter(|(id, _)| counts(id)) {
        let tree = crate::state::worktree_of(s, a).map(|(_, w)| &w.state);
        match tree.and_then(|w| w.branch.clone()) {
            Some(b) => {
                set.insert(b);
            }
            None => {
                unknown.insert(tree.map(|w| (w.host.clone(), w.repo.clone())));
            }
        }
    }
    // An agent briefly down may be back (#534): the branch of the tree it last landed in
    // is still its own — as is a respawning agent's. Retired and gone-for-good are not.
    let now = chrono::Utc::now();
    // The spawn records too: an away record expires while its landing still holds work.
    let spawned = s
        .spawns
        .values()
        .map(|sp| &sp.request.agent)
        .filter(|id| crate::spawn::landed_tree(s, id).is_some());
    for id in s.agents.not_up_ids().chain(spawned).filter(|id| counts(id)) {
        use crate::presence::Life;
        if matches!(
            s.life(id, now),
            Life::Up | Life::Retiring | Life::Retired | Life::Gone { .. }
        ) {
            continue;
        }
        // No landing means the fleet put it in no tree (a hand-started agent): nothing to name.
        let Some((host, tree)) = crate::spawn::landed_tree(s, id) else {
            continue;
        };
        let mut here =
            s.worktrees.values().map(|w| &w.state).filter(|w| {
                w.host == host && crate::scan::real(&w.path) == crate::scan::real(tree)
            });
        let record = here.clone().next();
        match here.find_map(|w| w.branch.clone()) {
            Some(b) => {
                set.insert(b);
            }
            None => {
                unknown.insert(record.map(|w| (w.host.clone(), w.repo.clone())));
            }
        }
    }
    (set, unknown)
}

/// Every orphan in the configured repos, and `(repo, error)` for each repo `gh` could not
/// read: a failure is a line, never a silent pass. With an agent whose branch is unknown, no
/// PR is closed.
pub async fn scan(
    bin: &str,
    s: &crate::state::State,
    cfg: &Config,
    now: DateTime<Utc>,
) -> (Vec<Orphan>, Vec<(String, String)>) {
    let (live, unknown) = live_branches(s);
    let (mut found, mut errs) = (Vec::new(), Vec::new());
    for repo in cfg.repos() {
        if crate::forge::to_ask(repo) != crate::forge::Forge::GitHub {
            continue;
        }
        match fetch(bin, repo, cfg.watch.of(repo)).await {
            Ok(snap) => found.extend(classify(&snap, &live, cfg, now)),
            Err(e) => errs.push((repo.clone(), format!("{e:#}"))),
        }
    }
    for o in &mut found {
        if matches!(o.action, OrphanPr::Closing { .. }) && kept_in_mind(s, &o.repo, o.number) {
            o.action = OrphanPr::Reported(NAMED);
        }
    }
    if unknown {
        for o in &mut found {
            if matches!(o.action, OrphanPr::Closing { .. }) {
                o.action = OrphanPr::Reported("an agent's branch is unknown, so nothing is closed");
            }
        }
    }
    (found, errs)
}

/// `[orphan_pr]` of the fleet.toml in `dir`'s checkout (or the machine's own). No fleet.toml
/// anywhere means the check is off: `Ok(None)`. One that cannot be read or parsed is an error.
pub fn config(dir: &std::path::Path, instance: &str) -> Result<Option<Config>> {
    config_in(dir, crate::fleet_config::machine_dir(instance).as_deref())
}

/// `config` with the machine's config dir given. `repos` unset means the machine's connected
/// repos, in either file.
pub fn config_in(
    dir: &std::path::Path,
    machine: Option<&std::path::Path>,
) -> Result<Option<Config>> {
    let top = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| std::path::PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
    match crate::fleet_config::load_in(top.as_deref().unwrap_or(dir), machine) {
        Ok((mut c, _)) => {
            if c.orphan_pr.repos.is_none() {
                let connected = match machine {
                    Some(m) => crate::fleet_config::registered(m)?,
                    None => BTreeMap::new(),
                };
                c.orphan_pr.repos = Some(connected.into_keys().collect());
            }
            if let Some(m) = machine {
                c.orphan_pr.watch = crate::fleet_config::watch_prs(m)?;
            }
            Ok(Some(c.orphan_pr))
        }
        Err(e) if missing(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

fn missing(e: &anyhow::Error) -> bool {
    e.root_cause()
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// The `--apply` outcome of one orphan, as a finding-detail suffix: a `Closing` re-checks
/// then runs `gh pr close`, a report adds nothing. `fresh` folds the state at the close —
/// the scan's snapshot is stale by then (`close` re-reads live branches through it).
pub async fn close_note<F, Fut>(bin: &str, fresh: F, o: &Orphan) -> String
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<crate::state::State>>,
{
    match &o.action {
        OrphanPr::Closing { by, head_sha } => {
            match close(bin, &o.repo, o.number, *by, head_sha, fresh).await {
                Ok(CloseOut::Closed) => "; closed, branch kept".into(),
                Ok(CloseOut::Refused(why)) => format!("; left open: {why}"),
                Err(e) => format!("; close failed: {e:#}"),
            }
        }
        OrphanPr::Reported(_) => String::new(),
    }
}

/// What the watch loop does with the orphans of one scan.
#[derive(Debug, PartialEq)]
pub enum Act {
    Close(Orphan),
    /// A `msg.sent` to the root coordinator.
    Tell {
        to: String,
        key: String,
        text: String,
    },
}

/// A report is told again only after this long without a change.
pub const RETELL: Duration = Duration::days(7);

/// Close each `Closing`; tell the root coordinator of each `Reported` it was not told of
/// within `RETELL` (the log is the dedupe across restarts).
pub fn acts(
    orphans: Vec<Orphan>,
    s: &crate::state::State,
    events: &[crate::event::Event],
    now: DateTime<Utc>,
) -> Vec<Act> {
    let root = root_of(s);
    let mut out = Vec::new();
    for o in orphans {
        if matches!(o.action, OrphanPr::Closing { .. }) {
            out.push(Act::Close(o));
            continue;
        }
        let key = format!("{}#{}", o.repo, o.number);
        if let Some(to) = root.clone()
            && !already_told(s, &to, &key)
            && !crate::watch::unsent(events, vec![to.clone()], "orphan-pr", &key, now - RETELL)
                .is_empty()
        {
            out.push(Act::Tell {
                text: format!("{key} has no live agent: {}", o.detail),
                to,
                key,
            });
        }
    }
    out
}

/// `owner/repo` of a git remote URL (`git@host:o/r.git`, `https://host/o/r`, `ssh://git@host/o/r`).
pub fn slug_of(url: &str) -> Option<String> {
    let path = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let path = path.rsplit_once(':').map_or(path, |(h, p)| {
        if p.contains('/') && !h.ends_with("http") && !h.ends_with("https") && !h.ends_with("ssh") {
            p
        } else {
            path
        }
    });
    let mut parts = path.rsplit('/');
    let (r, o) = (parts.next()?, parts.next()?);
    (!r.is_empty() && !o.is_empty() && !o.contains(':')).then(|| format!("{o}/{r}"))
}

/// The note a retire adds to its outcome line when the branch it retired still has an open PR:
/// `(PR number, line)`. `Ok(None)` when it has none; an error when that could not be found out.
pub async fn retire_note(bin: &str, repo: &str, branch: &str) -> Result<Option<(u64, String)>> {
    retire_note_within(bin, repo, branch, RETIRE_TIMEOUT).await
}

async fn retire_note_within(
    bin: &str,
    repo: &str,
    branch: &str,
    limit: std::time::Duration,
) -> Result<Option<(u64, String)>> {
    // The TUI waits on this: a hung `gh` must not freeze it (kill_on_drop ends the child).
    tokio::time::timeout(limit, retire_note_inner(bin, repo, branch))
        .await
        .map_err(|_| anyhow::anyhow!("gh did not answer in {}s", limit.as_secs_f32()))?
}

const RETIRE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

async fn retire_note_inner(bin: &str, repo: &str, branch: &str) -> Result<Option<(u64, String)>> {
    let url = tokio::process::Command::new("git")
        .args(["-C", repo, "remote", "get-url", "origin"])
        .kill_on_drop(true)
        .output()
        .await
        .context("run git remote get-url")?;
    if !url.status.success() {
        bail!("{repo} has no origin remote");
    }
    let slug =
        slug_of(&String::from_utf8_lossy(&url.stdout)).context("origin is not owner/repo")?;
    // `slug` is the last two parts of any address: asked of a repository that is elsewhere, it
    // would be another one's.
    if crate::forge::for_proof(&slug, std::path::Path::new(repo)) != crate::forge::Forge::GitHub {
        return Ok(None);
    }
    let v = crate::forge::open_prs_of_branch(bin, &slug, branch).await?;
    let Some(n) = v
        .as_array()
        .context("gh pr list: not a list")?
        .first()
        .map(|p| p["number"].as_u64().context("gh pr list: no number"))
        .transpose()?
    else {
        return Ok(None);
    };
    Ok(Some((
        n,
        format!("PR {slug}#{n} is still open: a coordinator item now"),
    )))
}

/// The configs the watch loop acts on: one per spawn checkout (`owner/repo` → path) whose
/// fleet.toml sets `apply`. Read from the checkouts, never from the process's directory: a
/// service manager starts the host in `/`. A checkout whose fleet.toml cannot be read is an error.
pub fn watch_configs(
    checkouts: &BTreeMap<String, std::path::PathBuf>,
    machine: Option<&std::path::Path>,
) -> Result<Vec<Config>> {
    let mut out = Vec::new();
    for (repo, dir) in checkouts {
        let c = config_in(dir, machine).with_context(|| format!("{repo}: fleet.toml"))?;
        out.extend(watch_enabled(c));
    }
    Ok(out)
}

/// The config the watch loop acts on: only a fleet.toml that sets `apply` and names repos.
pub fn watch_enabled(cfg: Option<Config>) -> Option<Config> {
    cfg.filter(|c| c.apply && !c.repos().is_empty())
}

/// The root coordinator's agent id.
pub fn root_of(s: &crate::state::State) -> Option<String> {
    s.roles
        .iter()
        .find(|(_, r)| r.level == crate::event::Level::RootCoordinator)
        .map(|(id, _)| id.clone())
}

/// A message to `root` about `key` is still pending (delivery removes it from the state).
pub fn already_told(s: &crate::state::State, root: &str, key: &str) -> bool {
    s.msgs()
        .values()
        .any(|m| m.to == root && m.reference == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        "2026-11-16T12:00:00Z".parse().unwrap()
    }

    fn pr(n: u64, head: &str, days_old: i64, closes: &[u64]) -> Pr {
        Pr {
            number: n,
            head: head.into(),
            head_sha: format!("sha{n}"),
            draft: false,
            updated: now() - Duration::days(days_old),
            closes: closes.to_vec(),
            foreign: false,
            files: vec!["src/a.rs".into()],
        }
    }

    fn snap(open: Vec<Pr>) -> Snapshot {
        Snapshot {
            repo: "o/r".into(),
            open,
            merged: BTreeMap::from([(9, vec![5])]),
            issues: BTreeMap::from([(5, "CLOSED".into()), (6, "OPEN".into())]),
        }
    }

    fn run(s: &Snapshot, live: &[&str]) -> Vec<Orphan> {
        let live = live.iter().map(|s| s.to_string()).collect();
        classify(s, &live, &Config::default(), now())
    }

    #[test]
    fn a_live_agents_branch_is_no_orphan() {
        assert!(run(&snap(vec![pr(1, "s-1", 30, &[6])]), &["s-1"]).is_empty());
    }

    #[test]
    fn a_recent_pr_is_no_orphan() {
        assert!(run(&snap(vec![pr(1, "s-1", 2, &[6])]), &[]).is_empty());
    }

    #[test]
    fn a_dead_stale_pr_is_reported_with_age_and_issue_state() {
        let o = run(&snap(vec![pr(1, "s-1", 4, &[6])]), &[]);
        assert_eq!(o.len(), 1);
        assert_eq!(
            o[0].action,
            OrphanPr::Reported("a newer merged PR or a closed issue does not cover all its issues")
        );
        assert_eq!(o[0].age, Duration::days(4));
        assert!(o[0].detail.contains("4d"), "{}", o[0].detail);
        assert!(o[0].detail.contains("#6 open"), "{}", o[0].detail);
    }

    #[test]
    fn a_pr_a_newer_merged_pr_supersedes_is_closed() {
        let o = run(&snap(vec![pr(1, "s-1", 4, &[5])]), &[]);
        assert_eq!(
            o[0].action,
            OrphanPr::Closing {
                by: Some(9),
                head_sha: "sha1".into()
            }
        );
        assert!(o[0].detail.contains("#5 closed"), "{}", o[0].detail);
    }

    #[test]
    fn a_pr_whose_every_issue_is_closed_is_closed_with_no_successor() {
        let mut s = snap(vec![pr(20, "s-1", 4, &[5]), pr(21, "s-2", 4, &[5, 6])]);
        s.merged.clear();
        let o = run(&s, &[]);
        assert_eq!(
            o[0].action,
            OrphanPr::Closing {
                by: None,
                head_sha: "sha20".into()
            }
        );
        assert!(matches!(o[1].action, OrphanPr::Reported(_)), "#6 is open");
    }

    #[test]
    fn one_covered_issue_of_two_is_not_enough() {
        // PR closes 5 and 6; a newer merged PR closes only 5, and 6 is open.
        let o = run(&snap(vec![pr(1, "s-1", 4, &[5, 6])]), &[]);
        assert!(matches!(o[0].action, OrphanPr::Reported(_)), "{o:?}");
    }

    #[test]
    fn an_issue_in_another_repo_is_never_covered() {
        let mut p = pr(1, "s-1", 4, &[5]);
        p.foreign = true;
        assert!(matches!(
            run(&snap(vec![p]), &[])[0].action,
            OrphanPr::Reported(_)
        ));
    }

    #[test]
    fn closing_refs_are_matched_on_repo_and_number() {
        // The shape `gh pr list --json closingIssuesReferences` prints (ids and names anonymised).
        let v: Value = serde_json::from_str(
            r#"{"closingIssuesReferences":[
              {"id":"I_a","number":5,"repository":{"id":"R_a","name":"r","owner":{"id":"U_a","login":"o"}},"url":"https://github.com/o/r/issues/5"},
              {"id":"I_b","number":5,"repository":{"id":"R_b","name":"y","owner":{"id":"U_b","login":"x"}},"url":"https://github.com/x/y/issues/5"},
              {"number":7}]}"#,
        )
        .unwrap();
        assert_eq!(closes(&v, "o/r"), (vec![5], true));
        assert_eq!(closes(&serde_json::json!({}), "o/r"), (vec![], false));
    }

    #[test]
    fn no_fleet_toml_is_off_and_a_broken_one_is_an_error() {
        let gone = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::NotFound))
            .context("read fleet.toml");
        assert!(missing(&gone));
        assert!(!missing(&anyhow::anyhow!("fleet.toml: bad")));
        let dir = tempfile::tempdir().unwrap();
        let c = dir.path().join(".agent-fleet");
        std::fs::create_dir(&c).unwrap();
        std::fs::write(
            c.join("fleet.toml"),
            "brief = \"b.md\"\n[orphan_pr]\ndayz = 1\n",
        )
        .unwrap();
        assert!(config_in(dir.path(), None).is_err());
        std::fs::write(
            c.join("fleet.toml"),
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n[orphan_pr]\nrepos = [\"o/r\"]\n",
        )
        .unwrap();
        assert_eq!(
            config_in(dir.path(), None).unwrap().unwrap().repos(),
            ["o/r"]
        );
    }

    #[test]
    fn apply_is_off_unless_set_and_slugs_come_from_any_remote_form() {
        assert!(!Config::default().apply);
        let c: Config = toml::from_str("repos = [\"o/r\"]\napply = true").unwrap();
        assert!(c.apply);
        for u in [
            "git@host.example:o/r.git\n",
            "https://host.example/o/r",
            "https://host.example/o/r.git/",
            "ssh://git@host.example/o/r.git",
        ] {
            assert_eq!(slug_of(u).as_deref(), Some("o/r"), "{u}");
        }
        assert_eq!(slug_of("r"), None);
    }

    #[test]
    fn the_watch_reads_each_checkouts_fleet_toml_not_the_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        let mk = |name: &str, apply: bool| {
            let c = dir.path().join(name).join(".agent-fleet");
            std::fs::create_dir_all(&c).unwrap();
            std::fs::write(
                c.join("fleet.toml"),
                format!(
                    "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n[orphan_pr]\nrepos = [\"o/{name}\"]\napply = {apply}\n"
                ),
            )
            .unwrap();
            dir.path().join(name)
        };
        let checkouts = BTreeMap::from([
            ("o/on".to_string(), mk("on", true)),
            ("o/off".to_string(), mk("off", false)),
            ("o/none".to_string(), dir.path().join("none")),
        ]);
        let got = watch_configs(&checkouts, None).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].repos(), ["o/on"]);
        let broken = BTreeMap::from([("o/b".to_string(), {
            let d = mk("b", true);
            std::fs::write(d.join(".agent-fleet/fleet.toml"), "nope = 1").unwrap();
            d
        })]);
        assert!(watch_configs(&broken, None).is_err());
    }

    #[tokio::test]
    async fn a_hung_gh_gives_up_instead_of_freezing_the_retire() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
            && std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["remote", "add", "origin", "https://github.com/o/r"])
                .status()
                .unwrap()
                .success();
        assert!(ok);
        let bin = dir.path().join("gh");
        crate::write_script(&bin, "#!/bin/sh\nexec sleep 600\n");
        let e = retire_note_within(
            bin.to_str().unwrap(),
            repo.to_str().unwrap(),
            "s-1",
            std::time::Duration::from_millis(300),
        )
        .await
        .unwrap_err();
        assert!(format!("{e:#}").contains("did not answer"), "{e:#}");
    }

    #[test]
    fn the_watch_acts_only_on_apply_with_repos() {
        let on = || Config {
            repos: Some(vec!["o/r".into()]),
            apply: true,
            ..Config::default()
        };
        assert!(watch_enabled(None).is_none());
        assert!(watch_enabled(Some(Config::default())).is_none());
        assert!(
            watch_enabled(Some(Config {
                apply: false,
                ..on()
            }))
            .is_none()
        );
        assert!(
            watch_enabled(Some(Config {
                repos: Some(vec![]),
                ..on()
            }))
            .is_none()
        );
        assert!(watch_enabled(Some(on())).is_some());
    }

    #[test]
    fn a_pending_tell_blocks_a_re_tell_even_past_a_week() {
        let mut s = with_root();
        s.mail.insert(
            "m".into(),
            crate::tell::Mail::sent(crate::state::Msg {
                from: "x".into(),
                to: "agent:h/s/root".into(),
                kind: "orphan-pr".into(),
                reference: "o/r#2".into(),
                text: "t".into(),
                since: now(),
            }),
        );
        let old = [told("o/r#2", now() - Duration::days(9))];
        assert!(
            acts(
                vec![orphan(2, OrphanPr::Reported("a draft waits for a person"))],
                &s,
                &old,
                now()
            )
            .is_empty()
        );
    }

    fn orphan(n: u64, action: OrphanPr) -> Orphan {
        Orphan {
            repo: "o/r".into(),
            number: n,
            age: Duration::days(5),
            detail: "s: 5d quiet".into(),
            action,
        }
    }

    fn with_root() -> crate::state::State {
        let mut s = crate::state::State::default();
        s.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: crate::event::Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "x".into(),
                since: now(),
            },
        );
        s
    }

    fn told(key: &str, at: DateTime<Utc>) -> crate::event::Event {
        use crate::event::*;
        let mut e = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/root".into(),
                kind: "orphan-pr".into(),
                reference: key.into(),
                text: "t".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        e.ts = at;
        e.into_event()
    }

    #[test]
    fn the_watch_closes_what_is_superseded_and_tells_the_root_once_a_week() {
        let s = with_root();
        let mk = || {
            vec![
                orphan(
                    1,
                    OrphanPr::Closing {
                        by: Some(9),
                        head_sha: "sha1".into(),
                    },
                ),
                orphan(2, OrphanPr::Reported("a draft waits for a person")),
            ]
        };
        let a = acts(mk(), &s, &[], now());
        assert!(matches!(&a[0], Act::Close(o) if o.number == 1));
        assert!(matches!(&a[1], Act::Tell { key, .. } if key == "o/r#2"));
        // Told two days ago: quiet. Told eight days ago: again.
        let two = [told("o/r#2", now() - Duration::days(2))];
        assert_eq!(acts(mk(), &s, &two, now()).len(), 1);
        let eight = [told("o/r#2", now() - Duration::days(8))];
        assert_eq!(acts(mk(), &s, &eight, now()).len(), 2);
        // No root coordinator: nobody to tell, the close still runs.
        let none = acts(mk(), &crate::state::State::default(), &[], now());
        assert_eq!(none.len(), 1);
    }

    #[tokio::test]
    async fn a_retired_branch_with_an_open_pr_gets_a_note_and_one_without_gets_none() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            )
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "git@github.com:o/r.git"]);
        let bin = dir.path().join("gh");
        crate::write_script(
            &bin,
            "#!/bin/sh\ncase \"$*\" in\n  *\"-R o/r --head s-1 \"*) echo '[{\"number\":7}]' ;;\n  *) echo '[]' ;;\nesac\n",
        );
        let (gh, repo) = (bin.to_str().unwrap(), repo.to_str().unwrap());
        let (n, line) = retire_note(gh, repo, "s-1").await.unwrap().unwrap();
        assert_eq!(n, 7);
        assert!(line.contains("o/r#7 is still open"), "{line}");
        assert!(retire_note(gh, repo, "s-2").await.unwrap().is_none());
        assert!(retire_note("/nonexistent/gh", repo, "s-1").await.is_err());
        assert!(retire_note(gh, "/nonexistent", "s-1").await.is_err());
    }

    #[test]
    fn an_older_merged_pr_does_not_supersede() {
        let mut s = snap(vec![pr(20, "s-1", 4, &[6])]);
        s.merged = BTreeMap::from([(9, vec![6])]);
        assert!(matches!(run(&s, &[])[0].action, OrphanPr::Reported(_)));
    }

    /// A fake `gh` answering each call from canned JSON, logging `pr close` calls.
    fn fake_gh(dir: &std::path::Path) -> String {
        let log = dir.join("calls");
        let path = dir.join("gh");
        crate::write_script(
            &path,
            &format!(
                r#"#!/bin/sh
case "$1 $2 $6" in
  "pr list open") echo '[{{"number":1,"headRefName":"s-1","headRefOid":"sha1","isDraft":false,"updatedAt":"2026-11-01T00:00:00Z","closingIssuesReferences":[{{"id":"I_x","number":5,"repository":{{"id":"R_x","name":"r","owner":{{"id":"U_x","login":"o"}}}},"url":"https://github.com/o/r/issues/5"}}],"files":[{{"path":"src/a.rs"}}]}},{{"number":2,"headRefName":"s-2","headRefOid":"sha2","isDraft":false,"updatedAt":"2026-11-01T00:00:00Z","closingIssuesReferences":[{{"id":"I_y","number":6,"repository":{{"id":"R_x","name":"r","owner":{{"id":"U_x","login":"o"}}}},"url":"https://github.com/o/r/issues/6"}}],"files":[{{"path":"src/b.rs"}}]}}]' ;;
  "pr list merged") echo '[{{"number":9,"closingIssuesReferences":[{{"id":"I_x","number":5,"repository":{{"id":"R_x","name":"r","owner":{{"id":"U_x","login":"o"}}}},"url":"https://github.com/o/r/issues/5"}}]}}]' ;;
  "issue list all") echo '[{{"number":5,"state":"CLOSED"}},{{"number":6,"state":"OPEN"}}]' ;;
  "pr view"*) echo '{{"number":1,"headRefOid":"sha1","headRefName":"s-1","state":"OPEN"}}' ;;
  "pr close"*) echo "$@" >> {log:?} ;;
  *) echo "unexpected: $@" >&2; exit 1 ;;
esac
"#
            ),
        );
        path.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn scan_reads_gh_and_close_keeps_the_branch() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_gh(dir.path());
        let cfg = Config {
            repos: Some(vec!["o/r".into()]),
            ..Config::default()
        };
        let s = crate::state::State::default();
        let (found, errs) = scan(&bin, &s, &cfg, "2026-11-16T12:00:00Z".parse().unwrap()).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[0].action,
            OrphanPr::Closing {
                by: Some(9),
                head_sha: "sha1".into()
            }
        );
        assert!(matches!(found[1].action, OrphanPr::Reported(_)));
        let out = close(&bin, "o/r", 1, Some(9), "sha1", || async { Ok(s.clone()) })
            .await
            .unwrap();
        assert_eq!(out, CloseOut::Closed);
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
        assert!(calls.starts_with("pr close 1 -R o/r --comment"), "{calls}");
        assert!(!calls.contains("--delete-branch"), "{calls}");
    }

    /// #3185: the task that keeps a pull request in mind keeps it open, however old it is.
    #[tokio::test]
    async fn a_pull_request_an_open_task_links_is_reported_and_never_closed() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_gh(dir.path());
        let cfg = Config {
            repos: Some(vec!["o/r".into()]),
            ..Config::default()
        };
        let free = with_root();
        let closing = |o: &Orphan| matches!(o.action, OrphanPr::Closing { .. });
        let (found, errs) = scan(&bin, &free, &cfg, Utc::now()).await;
        assert!(errs.is_empty(), "{errs:?}");
        let would: Vec<_> = found.into_iter().filter(closing).collect();
        assert!(!would.is_empty());
        for o in would {
            let mut s = free.clone();
            let open = crate::event::TaskState::Submitted;
            let mut task = crate::state::task_for_test("r", "last steps", open, None, Utc::now());
            task.url = Some(format!("https://github.com/o/r/pull/{}", o.number));
            s.tasks.insert("task:r/later".into(), task);
            let (found, _) = scan(&bin, &s, &cfg, Utc::now()).await;
            let same = found.iter().find(|f| f.number == o.number).unwrap();
            assert_eq!(same.action, OrphanPr::Reported(NAMED));
            // A task made between the scan and the close counts as well.
            let note = close_note(&bin, || async { Ok(s) }, &o).await;
            assert!(note.contains(NAMED), "{note}");
        }
    }

    #[tokio::test]
    async fn an_unreadable_repo_is_an_error_not_a_pass() {
        let cfg = Config {
            repos: Some(vec!["o/r".into()]),
            ..Config::default()
        };
        let (found, errs) = scan(
            "/nonexistent/gh",
            &crate::state::State::default(),
            &cfg,
            Utc::now(),
        )
        .await;
        assert!(found.is_empty());
        assert_eq!(errs.len(), 1);
    }

    fn state_with(agents: &[(&str, Option<&str>, Option<&str>)]) -> crate::state::State {
        // (agent id, cwd, branch of the worktree at /w/<id>)
        use crate::event::WorktreeState;
        use crate::state::{Agent, Usage, Worktree, worktree_key};
        let mut s = crate::state::State::default();
        for (id, cwd, branch) in agents {
            s.agents.insert(
                id.to_string(),
                Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: crate::event::AgentState::Working,
                    since: now(),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: Some(Usage {
                        rss_kb: None,
                        cpu_pct: None,
                        procs: None,
                        cwd: cwd.map(String::from),
                        ts: now(),
                        behind: None,
                    }),
                },
            );
            let path = format!("/w/{id}");
            s.worktrees.insert(
                worktree_key("h", &path),
                Worktree {
                    state: WorktreeState {
                        host: "h".into(),
                        path,
                        repo: "/r".into(),
                        branch: branch.map(String::from),
                        head: "abc".into(),
                        unpushed: 0,
                        dirty: 0,
                        dirty_submodules: 0,
                        files: vec![],
                        last_commit: now(),
                        in_main: false,
                        herdr: false,
                    },
                    since: now(),
                    orphaned: None,
                },
            );
        }
        s
    }

    #[test]
    fn a_live_agents_worktree_branch_is_owned() {
        let s = state_with(&[("a", Some("/w/a/src"), Some("s-1"))]);
        let (set, unknown) = live_branches(&s);
        assert_eq!((set.contains("s-1"), unknown), (true, false));
    }

    #[test]
    fn a_briefly_down_agents_spawn_branch_is_still_live() {
        // #534: the orphan-PR close loses the branch of an agent that is briefly down (a
        // herdr restart); it may be back, so its spawn's worktree branch is still its own.
        let a = "agent:h/s/a";
        let mut s = state_with(&[(a, Some("/w/agent:h/s/a/src"), Some("s-1"))]);
        s.agents.remove(a);
        s.agents
            .insert_away(a.into(), chrono::Utc::now() - chrono::Duration::minutes(2));
        s.spawns.insert("p".into(), down_spawn(a));
        let (set, unknown) = live_branches(&s);
        assert_eq!((set.contains("s-1"), unknown), (true, false));
        // Gone for good is not briefly down: its branch no longer shields its PRs.
        s.agents
            .insert_away(a.into(), chrono::Utc::now() - chrono::Duration::hours(2));
        let (set, unknown) = live_branches(&s);
        assert_eq!((set.contains("s-1"), unknown), (false, false));
    }

    #[test]
    fn only_a_briefly_down_agent_the_fleet_landed_can_make_the_set_unknown() {
        let mut s = state_with(&[]);
        s.agents.insert_away(
            "agent:h/s/a".into(),
            chrono::Utc::now() - chrono::Duration::minutes(2),
        );
        // Hand-started: the fleet put it in no tree, so one restart pauses no close.
        assert!(!live_branches(&s).1);
        // Landed in a tree nothing records a branch for.
        s.spawns.insert("p".into(), down_spawn("agent:h/s/a"));
        assert!(live_branches(&s).1);
    }

    fn down_spawn(agent: &str) -> crate::state::Spawn {
        // Answered ok, into the worktree `/w/<agent>` `state_with` records with `s-1`;
        // requested before the agent went down, as a landing's request always is.
        let mut sp = crate::cache::tests::spawn(agent, "h", true);
        sp.result_mut_for_test().unwrap().worktree = Some(format!("/w/{agent}"));
        sp.since = chrono::Utc::now() - chrono::Duration::hours(4);
        sp.set_answered_for_test(Some(sp.since));
        sp
    }

    #[test]
    fn a_respawning_agents_last_landing_is_still_live() {
        // The respawn is unanswered, but the tree it last landed in still holds its work:
        // a stale PR on that branch is not an orphan yet.
        let a = "agent:h/s/a";
        let mut s = state_with(&[(a, Some("/w/agent:h/s/a/src"), Some("s-1"))]);
        s.agents.remove(a);
        s.agents
            .insert_away(a.into(), chrono::Utc::now() - chrono::Duration::minutes(2));
        s.spawns.insert("p".into(), down_spawn(a));
        let mut req = crate::cache::tests::spawn(a, "h", true);
        req.set_answer_for_test(None, None);
        req.since = chrono::Utc::now() - chrono::Duration::minutes(1);
        s.spawns.insert("q".into(), req);
        let (set, unknown) = live_branches(&s);
        assert_eq!((set.contains("s-1"), unknown), (true, false));
    }

    #[test]
    fn a_respawn_with_no_presence_left_keeps_its_last_landing_live() {
        // The away record expired (or was never written): only the spawn records name it.
        let a = "agent:h/s/a";
        let mut s = state_with(&[(a, Some("/w/agent:h/s/a/src"), Some("s-1"))]);
        s.agents.remove(a);
        s.spawns.insert("p".into(), down_spawn(a));
        let mut req = crate::cache::tests::spawn(a, "h", true);
        req.set_answer_for_test(None, None);
        req.since = chrono::Utc::now() - chrono::Duration::minutes(1);
        s.spawns.insert("q".into(), req);
        assert!(live_branches(&s).0.contains("s-1"));
    }

    #[test]
    fn a_retired_agents_landing_is_not_live() {
        let a = "agent:h/s/a";
        let mut s = state_with(&[(a, Some("/w/agent:h/s/a/src"), Some("s-1"))]);
        s.agents.remove(a);
        s.agents.insert_away(a.into(), chrono::Utc::now());
        s.spawns.insert("p".into(), down_spawn(a));
        let retire = crate::state::Retire::requested(
            crate::event::RetireRequested {
                agent: a.into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            },
            "agent:h/s/lead".into(),
            "default".into(),
            chrono::Utc::now(),
            None,
        )
        .answered(crate::event::RetireOutcome::Retired);
        s.retires.insert("r".into(), retire);
        assert_eq!(live_branches(&s), (Default::default(), false));
    }

    #[test]
    fn a_down_agents_failed_respawn_still_names_its_last_landing() {
        // The latest spawn failed: the work is still in the tree it last landed in.
        let a = "agent:h/s/a";
        let mut s = state_with(&[(a, Some("/w/agent:h/s/a/src"), Some("s-1"))]);
        s.agents.remove(a);
        s.agents
            .insert_away(a.into(), chrono::Utc::now() - chrono::Duration::minutes(2));
        s.spawns.insert("p".into(), down_spawn(a));
        let mut failed = crate::cache::tests::spawn(a, "h", false);
        failed.result_mut_for_test().unwrap().worktree = None;
        failed.since = chrono::Utc::now() - chrono::Duration::minutes(1);
        s.spawns.insert("q".into(), failed);
        let (set, _) = live_branches(&s);
        assert!(set.contains("s-1"));
    }

    #[test]
    fn an_agent_with_no_nameable_branch_makes_the_set_unknown() {
        for s in [
            state_with(&[("a", None, Some("s-1"))]),
            state_with(&[("a", Some("/w/a"), None)]),
            state_with(&[("a", Some("/elsewhere"), Some("s-1"))]),
        ] {
            assert!(live_branches(&s).1);
        }
    }

    #[tokio::test]
    async fn with_an_unknown_agent_branch_nothing_is_closed_and_a_live_branch_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_gh(dir.path());
        let cfg = Config {
            repos: Some(vec!["o/r".into()]),
            ..Config::default()
        };
        let live = state_with(&[("a", Some("/w/a"), Some("s-1"))]);
        let (found, _) = scan(&bin, &live, &cfg, "2026-11-16T12:00:00Z".parse().unwrap()).await;
        assert_eq!(found.len(), 1, "s-1 is owned: {found:?}");
        let blind = state_with(&[("a", None, None)]);
        let (found, _) = scan(&bin, &blind, &cfg, "2026-11-16T12:00:00Z".parse().unwrap()).await;
        assert_eq!(found.len(), 2);
        assert!(
            found
                .iter()
                .all(|o| matches!(o.action, OrphanPr::Reported(_))),
            "{found:?}"
        );
    }

    #[test]
    fn the_close_gate_refuses_a_moved_or_newly_owned_or_unknown_branch() {
        let live = BTreeSet::from(["s-2".to_string()]);
        let gate =
            |sha, live: &BTreeSet<String>, unknown| close_gate("sha1", sha, "s-1", live, unknown);
        assert!(gate("sha1", &live, false).is_ok());
        assert_eq!(
            gate("sha9", &live, false),
            Err("its head moved since the scan".to_string())
        );
        assert_eq!(
            gate("sha1", &live, true),
            Err("an agent's branch is unknown".to_string())
        );
        assert_eq!(
            gate("sha1", &BTreeSet::from(["s-1".to_string()]), false),
            Err("an agent owns the branch now".to_string())
        );
    }

    #[test]
    fn guarded_matches_prefix_name_and_exact_path_only() {
        let g = |f: &str, p: &str| guarded(&[f.to_string()], &[p.to_string()]);
        assert!(g("docs/a.md", "docs/"));
        assert!(!g("mydocs/a.md", "docs/"));
        assert!(g("src/AGENTS.md", "AGENTS.md"));
        assert!(!g("src/NOTAGENTS.md", "AGENTS.md"));
        assert!(g("src/x.rs", "src/x.rs"));
        assert!(!g("src/y.rs", "src/x.rs"));
    }

    #[test]
    fn the_age_boundary_and_a_capped_file_list() {
        assert_eq!(run(&snap(vec![pr(1, "s-1", 3, &[6])]), &[]).len(), 1);
        let mut big = pr(2, "s-2", 4, &[5]);
        big.files = (0..FILES_CAP).map(|i| format!("f{i}")).collect();
        assert!(matches!(
            run(&snap(vec![big]), &[])[0].action,
            OrphanPr::Reported(_)
        ));
        let none = pr(3, "s-3", 4, &[]);
        assert!(
            run(&snap(vec![none]), &[])[0]
                .detail
                .contains("closes no issue")
        );
    }

    #[test]
    fn the_coordinator_is_told_once_until_it_answers() {
        use crate::state::Msg;
        let mut s = crate::state::State::default();
        assert_eq!(root_of(&s), None);
        s.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: crate::event::Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "x".into(),
                since: now(),
            },
        );
        assert_eq!(root_of(&s).as_deref(), Some("agent:h/s/root"));
        assert!(!already_told(&s, "agent:h/s/root", "o/r#1"));
        s.mail.insert(
            "m1".into(),
            crate::tell::Mail::sent(Msg {
                from: "x".into(),
                to: "agent:h/s/root".into(),
                kind: "orphan-pr".into(),
                reference: "o/r#1".into(),
                text: "t".into(),
                since: now(),
            }),
        );
        assert!(already_told(&s, "agent:h/s/root", "o/r#1"));
        assert!(!already_told(&s, "agent:h/s/root", "o/r#2"));
    }

    #[tokio::test]
    async fn a_malformed_pr_row_or_a_failed_close_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("gh");
        crate::write_script(
            &bad,
            "#!/bin/sh\ncase \"$6\" in open) echo '[{\"number\":1}]' ;; *) echo '[]' ;; esac\n",
        );
        let e = fetch(bad.to_str().unwrap(), "o/r", Watch::All)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("unreadable PR"), "{e:#}");
        assert!(
            close("/nonexistent/gh", "o/r", 1, Some(9), "sha1", || async {
                Ok(crate::state::State::default())
            })
            .await
            .is_err()
        );
    }

    #[test]
    fn a_draft_or_guarded_pr_is_reported_never_closed() {
        let mut d = pr(1, "s-1", 4, &[5]);
        d.draft = true;
        let mut g = pr(2, "s-2", 4, &[5]);
        g.files = vec!["src/AGENTS.md".into()];
        let mut p = pr(3, "s-3", 4, &[5]);
        p.files = vec!["docs/PROTOCOL.md".into()];
        for o in run(&snap(vec![d, g, p]), &[]) {
            assert!(matches!(o.action, OrphanPr::Reported(_)), "{o:?}");
        }
    }

    /// #1360: `doctor --apply` scans and closes only what is watched.
    #[tokio::test]
    async fn an_unwatched_pr_is_neither_found_nor_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (gh, log) = (dir.path().join("gh"), dir.path().join("log"));
        let row = r#"{"number":2,"headRefName":"x","headRefOid":"s2","isDraft":false,"updatedAt":"2026-01-01T00:00:00Z","closingIssuesReferences":[{"number":7,"repository":{"name":"r","owner":{"login":"o"}}}],"files":[]}"#;
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\necho \"$*\" >> {log}\ncase \"$*\" in\n\
                 *'--state open'*--author*) echo '[]';;\n*'--state open'*) echo '[{row}]';;\n\
                 *'--state merged'*) echo '[]';;\n'issue list'*) echo '[{{\"number\":7,\"state\":\"CLOSED\"}}]';;\n\
                 'pr view'*) echo '{{\"state\":\"OPEN\",\"headRefName\":\"x\",\"headRefOid\":\"s2\"}}';;\nesac\n",
                log = log.display()
            ),
        );
        let gh = gh.display().to_string();
        let mut cfg = Config {
            repos: Some(vec!["o/r".into()]),
            ..Config::default()
        };
        let s = crate::state::State::default();
        let (found, errs) = scan(&gh, &s, &cfg, now()).await;
        assert!(found.is_empty() && errs.is_empty(), "{found:?} {errs:?}");
        assert!(!std::fs::read_to_string(&log).unwrap().contains("pr close"));

        cfg.watch = toml::from_str("\"o/r\" = \"all\"").unwrap();
        let (found, _) = scan(&gh, &s, &cfg, now()).await;
        assert_eq!(found.len(), 1);
        close_note(&gh, || async { Ok(s.clone()) }, &found[0]).await;
        assert!(
            std::fs::read_to_string(&log)
                .unwrap()
                .contains("pr close 2")
        );
    }
}

#[cfg(test)]
mod may_hold_tests {
    use super::*;

    #[test]
    fn an_unknown_branch_counts_for_the_repository_of_its_tree() {
        let slug_of = |dir: &str| (dir == "/a").then(|| "o/a".to_string());
        let at =
            |host: &str, repo: &str| BTreeSet::from([Some((host.to_string(), repo.to_string()))]);
        let holds = |unknown: &BTreeSet<Held>, slug| may_hold(unknown, "h", slug, slug_of);
        assert!(!holds(&BTreeSet::new(), "o/a"));
        assert!(holds(&at("h", "/a"), "O/A"));
        assert!(
            !holds(&at("h", "/a"), "o/b"),
            "another repository is still said"
        );
        assert!(holds(&at("h", "/nameless"), "o/b"));
        assert!(holds(&at("other", "/a"), "o/b"));
        assert!(holds(&BTreeSet::from([None]), "o/b"), "no record: any");
    }
}
