//! Spawning: `<checkout>/.agent-fleet/fleet.toml` routes an issue to a profile and a host,
//! `agent-fleet spawn` renders the brief and writes `spawn.requested`, and the host agent on
//! the named host executes it — worktree or workspace, env scrub, agent start, the brief —
//! and answers `spawn.result`. Choosing the profile and host is in `spawn/routing.rs`;
//! a handoff's request and tree are in `handoff/request.rs`; driving the pane is in
//! `spawn/pane.rs`; what it knows about each agent program is in `spawn/programs.rs`; fleet.toml
//! itself is in `fleet_config.rs`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::agent_id::short;
use crate::client::Refused;
use crate::event::*;
use crate::host::{Busy, Host};
use crate::mux::herdr_call;
use crate::service_unit::Away;
use crate::state::{SPAWN_EXPIRED, Spawn, State, goes_by};
use std::sync::atomic::Ordering;

mod grok;
mod pane;
mod programs;

mod routing;
mod unfinished;
pub(crate) use routing::HOST_DOWN_AFTER;

pub(crate) use pane::*;
use programs::*;
pub(crate) use routing::*;

use crate::brief::*;
use crate::ended::NotProved;
use crate::fleet_config::*;
use crate::git::text as git;
use crate::lean::*;
use crate::program::screen::*;
use crate::program::start::{At, Place, Setup, claude_setup, setup_of, unguarded};
use crate::program::{Program, RENDERER_VARS, claude_version};
use crate::rejects::*;
use crate::retire::retire_in;

use crate::handoff::{Handoff as Held, NameMove};
use crate::handoff::{
    fresh_handoff_path, handed_tree_problem, handoff_attempts, handoff_moves, handoff_tell_result,
    name_pending_tell, scanned_tree,
};

use crate::cmdline::tail;
use crate::state::{label_of, name_problem, task_project};

/// The worktree `agent`'s latest spawn answered ok put it in (`find_spawn`'s "latest"
/// rule): where its branch lives while it is down or being spawned again.
pub fn landed_tree<'a>(s: &'a State, agent: &str) -> Option<(&'a str, &'a str)> {
    s.spawns
        .values()
        .filter(|sp| {
            (sp.request.agent == agent || short(&sp.request.agent) == agent)
                && sp.result().is_some_and(|r| r.ok && r.worktree.is_some())
        })
        .max_by_key(|sp| sp.since)
        .and_then(|sp| {
            sp.result()
                .and_then(|r| r.worktree.as_deref())
                .map(|w| (sp.request.host.as_str(), w))
        })
}

/// How long `spawn` follows the hub for its `spawn.result`.
pub(crate) const WAIT: Duration = Duration::from_secs(600);

pub(crate) use crate::pane_setup::cargo_debuginfo_line;

/// Follows the hub until the request's `spawn.result` arrives (10 min); fails on !ok.
pub async fn wait_result(client: &crate::client::Client, id: &str) -> Result<()> {
    let mut seen = None;
    let result = |s: State| {
        let answer = s.spawns.get(id).and_then(|s| s.result().cloned());
        seen = Some(s);
        answer
    };
    let poll = Duration::from_secs(2);
    let done = crate::client::follow(|| client.state(), "spawn result", poll, WAIT, result).await?;
    let r = done.map_err(|last| anyhow!("{}{last}", no_answer(seen.as_ref(), id, Utc::now())))?;
    if !r.ok {
        bail!("spawn failed: {}", r.error.unwrap_or_default());
    }
    println!(
        "{} is up (pane {}, {})",
        r.agent,
        r.pane.as_deref().unwrap_or("-"),
        r.worktree.as_deref().unwrap_or("-")
    );
    Ok(())
}

/// What the asker is told when `spawn` stops waiting for the answer to `id`: only what the
/// state it last saw shows. An older program skips a request it cannot read and says nothing
/// (#2902), so that is named as possible, never as the cause.
fn no_answer(state: Option<&State>, id: &str, now: DateTime<Utc>) -> String {
    let head = format!("no spawn.result for {id} within 10 min");
    let Some((s, sp)) = state.and_then(|s| Some((s, s.spawns.get(id)?))) else {
        return format!("{head} — the host may be down");
    };
    let host = &sp.request.host;
    let at = |t| crate::ui::at(now, t);
    if let Some(start) = sp.start() {
        // A restarted host takes an open start up again (`adopt_started`, #3290); one whose agent
        // is not up is answered by `select` once it is this old (#729, #2487).
        return format!(
            "{head}: {host} began it at {} and has not answered: it may still be at work, or its \
             agent has shown no turn yet. A start with no turn is answered by about {}. A host \
             that restarted meanwhile takes it up again where the agent is up, and else answers \
             \"host restarted\" from {}. Do not start it again before an answer: that can start \
             two agents.",
            at(start.at),
            at(start.at + pane::GIVE_UP_AFTER),
            at(start.at + CUTOFF_MIN_AGE)
        );
    }
    let report = s.hosts.get(host);
    let why = match report.filter(|h| now - h.ts <= crate::state::HOST_DOWN_AFTER) {
        None => format!("The hub has no recent report from {host}: it may be down."),
        Some(h) => {
            let update = match h.homebrew {
                true => "brew upgrade agent-fleet".to_string(),
                false => format!("agent-fleet self-update --host {host}"),
            };
            let runs = match h.commit.as_deref() {
                Some(c) => format!("The host runs {}, which", c.get(..12).unwrap_or(c)),
                None => "The host names no commit, and its program".into(),
            };
            format!(
                "{runs} may be older than this request: `{update}` updates it. It may also be \
                 busy with another start."
            )
        }
    };
    format!(
        "{head}: {host} has not taken the request. {why} It can still start until {}: a second \
         spawn before then can start two agents.",
        at(sp.since + REQUEST_MAX_AGE)
    )
}

// ---------- the host executes ----------

use crate::state::REQUEST_MAX_AGE;
/// Default `host --stall-min`; doctor's `stalled` finding uses the same.
pub const STALL_MIN: u64 = 15;
/// What a spawn took, so a failure hands back exactly that.
#[derive(Default)]
struct Made {
    pane: Option<String>,
    workspace: Option<String>,
    worktree: Option<String>,
    branch: String,
    /// Where `branch` was when its tree was made: it is deleted only while still there.
    sha: Option<String>,
    /// The commit a reviewer's tree was detached at.
    detached: Option<String>,
    /// The worktree was created for this spawn (vs. `worktree` set on the request).
    fresh: bool,
    /// How the agent was started is recorded (`starts`).
    recorded: bool,
}

/// A spawn's yield: the pane and the directory the agent works in.
struct Done {
    pane: String,
    worktree: String,
    /// The branch the fresh tree was made on, when not the requested one (#1155).
    branch: Option<String>,
    /// What is to be said of a start that the guard does not reach.
    unguarded: Option<String>,
    /// No turn of the first message was seen yet: how to keep looking.
    open: Option<Proving>,
}

/// What a look at a start left open asks.
struct Proving {
    kind: String,
    pane: String,
    since: DateTime<Utc>,
    session: Option<crate::first_turn::Watch>,
    /// The brief's text: never quoted back from the screen.
    brief: String,
    /// The profile's config still asked about the folder when the start was left open. Judged
    /// then, so a failure names the trust also where the person gave it meanwhile, and the
    /// coordinator hears that the start can be made (#3346).
    asked: bool,
}

/// One start left open, kept by the process that made it. After a restart of the host it is
/// adopted, or answered failed with its pane untouched.
pub(crate) struct OpenStart {
    state: pane::LeftOpen,
    sp: Spawn,
    made: Made,
    done: Done,
    proving: Proving,
}

/// Whether `tree` is a checkout of its own, no linked worktree.
pub(crate) fn is_checkout(tree: &str) -> bool {
    Path::new(tree).join(".git").is_dir()
}

/// Said in the host's log, and to who started it unless their own command did
/// (`cli::spawns`): a host's own handoff has no command, and another machine does not know that
/// this one runs its agents in T3 Code.
async fn say_unguarded(host: &Host, sp: &Spawn, why: &str) {
    let r = &sp.request;
    eprintln!("agent-fleet host: spawn {}: {why}", r.name);
    let here = format!("agent:{}/", host.cfg.host);
    let by_hand = !sp.by.starts_with("host:");
    if by_hand && (host.cfg.mux.has_shell() || sp.by.starts_with(&here)) {
        return;
    }
    let to = match (is_agent_id(&sp.by), &r.lead) {
        (true, _) => sp.by.clone(),
        (false, Some(lead)) => lead.clone(),
        (false, None) => COORDINATOR.into(),
    };
    let about = format!("unguarded:{}", r.agent);
    let text = format!("{} on {}: {why}", r.name, host.cfg.host);
    host.tell_ref(to, "INFO", &about, text).await;
}

async fn worktree_create(
    host: &Host,
    checkout: &Path,
    r: &SpawnRequested,
    base: &str,
    path: Option<&str>,
) -> Result<Value> {
    let mut p = json!({
        "cwd": checkout,
        "branch": r.branch,
        "base": base,
        "label": label_of(r),
        "focus": false,
        "trust_repository": true,
    });
    if let Some(path) = path {
        p["path"] = json!(path);
    }
    herdr_call(&host.cfg.mux, "worktree.create", p).await
}

/// A branch left by an earlier failed spawn is removed ONLY while it holds no work: no commit
/// on it that is not on a remote, and a clean tree. True when the leftovers were cleared and a
/// retry is safe.
/// An up agent whose cwd is inside `path`.
fn agent_inside(state: &State, path: &str) -> bool {
    state.agents.values().any(|a| {
        a.usage
            .as_ref()
            .and_then(|u| u.cwd.as_deref())
            .is_some_and(|c| c == path || c.starts_with(&format!("{path}/")))
    })
}

/// Why the ownership table keeps the tree at `path`, on the log as it stands now; `None` once it
/// reads the tree dead (#1213). `own` is the spawn asking, whose claim holds nothing: it is left
/// out, or, when it is its agent's only record, counted as failed, so that a marker naming the
/// agent still finds it known.
fn tree_kept(host: &Host, path: &str, own: &str) -> Option<String> {
    let mut s = match host.view() {
        Ok(v) => v.state.clone(),
        Err(e) => return Some(format!("no view of the log: {e:#}")),
    };
    if let Some(agent) = s.spawns.get(own).map(|sp| sp.request.agent.clone()) {
        if s.spawns
            .iter()
            .any(|(id, sp)| id != own && sp.request.agent == agent)
        {
            s.spawns.remove(own);
        } else {
            let failed = host.presence(Known::SpawnResult(SpawnResult {
                branch: None,
                agent,
                ok: false,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }));
            s.apply(&failed.re(own).into_event());
        }
    }
    let tree = crate::worktree::tree_at(
        &s,
        &host.cfg.host,
        &crate::scan::real(path),
        &[],
        Utc::now(),
        &crate::scan::marked_agent,
    );
    match tree {
        crate::tree::Tree::Dead { .. } => None,
        // No agent the fleet knows will retire it, so the line names what removes it (#1229).
        crate::tree::Tree::Foreign => Some(format!(
            "no owner of it is proven dead; `agent-fleet retire --worktree {path}` removes it now, \
             `agent-fleet dev clean` only once its PR is merged or closed, its marker is over \
             a day old and no instance knows its agent"
        )),
        held => Some(format!("the ownership table reads it {held:?}")),
    }
}

async fn reclaim(host: &Host, checkout: &Path, branch: &str, state: &State, own: &str) -> bool {
    let sha = format!("refs/heads/{branch}");
    if git(checkout, &["rev-parse", "--verify", "-q", &sha])
        .await
        .is_err()
    {
        return false;
    }
    let Ok(local) = git(
        checkout,
        &["log", "--format=%h", branch, "--not", "--remotes"],
    )
    .await
    else {
        return false;
    };
    if !local.trim().is_empty() {
        return false;
    }
    let list = git(checkout, &["worktree", "list", "--porcelain"])
        .await
        .unwrap_or_default();
    let stale = crate::scan::parse_worktrees(&list)
        .into_iter()
        .find(|(_, _, b)| b.as_deref() == Some(branch))
        .map(|(p, _, _)| p);
    if let Some(p) = &stale
        && Path::new(p).is_dir()
    {
        if agent_inside(state, p) {
            return false;
        }
        let Ok(dirty) = git(Path::new(p), &["status", "--porcelain"]).await else {
            return false;
        };
        if !dirty.trim().is_empty() {
            return false;
        }
        // The removal below is `--force`: only positive proof that nothing lives only here (#525).
        let tree = p.clone();
        let proof = tokio::task::spawn_blocking(move || {
            crate::retire::repos_pushed(Path::new(&tree), false)
        })
        .await
        .unwrap_or_else(|e| Err(crate::sweep::Keep::plain(e.to_string())));
        if let Err(why) = proof {
            eprintln!("agent-fleet host: spawn: keeping the stale tree of {branch}: {why}");
            return false;
        }
    }
    // Locked and judged by `retire::hold` before anything is removed, herdr's tree too, and held
    // through the prune and the branch delete; a refusal keeps the tree (#120).
    let mut _held = None;
    if let Some(p) = &stale {
        match crate::retire::hold(checkout, p, "origin/main", None, crate::retire::HOST_WAIT).await
        {
            Ok(h) => _held = h,
            Err(why) => {
                eprintln!("agent-fleet host: spawn: keeping the stale tree of {branch}: {why}");
                return false;
            }
        }
    }
    // Asked last, after the lock wait: nothing runs between this read and the removal.
    if let Some(p) = &stale
        && Path::new(p).is_dir()
        && let Some(why) = tree_kept(host, p, own)
    {
        eprintln!("agent-fleet host: spawn: keeping the stale tree of {branch}: {why}");
        return false;
    }
    if let Some(why) = stale.as_deref().and_then(crate::sweep::before_fleet) {
        eprintln!("agent-fleet host: spawn: keeping the stale tree of {branch}: {why}");
        return false;
    }
    eprintln!("agent-fleet host: spawn: clearing stale leftovers of {branch}");
    let _lock = stale.as_deref().map(|p| {
        crate::treelock::release_gone(checkout, p);
        crate::treelock::lift(Path::new(p))
    });
    if let Ok(list) = herdr_call(&host.cfg.mux, "worktree.list", json!({ "cwd": checkout })).await {
        let ws = list["worktrees"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|w| w["branch"].as_str() == Some(branch))
            .and_then(|w| w["open_workspace_id"].as_str())
            .map(str::to_string);
        if let Some(ws) = ws {
            let _ = herdr_call(
                &host.cfg.mux,
                "worktree.remove",
                json!({ "workspace_id": ws, "force": true }),
            )
            .await;
        }
    }
    if let Some(p) = &stale
        && _held.is_some()
    {
        let _ = git(checkout, &["worktree", "remove", "--force", p]).await;
    }
    crate::treelock::forget_gone(checkout, stale.as_deref(), branch);
    let _ = git(checkout, &["branch", "-D", branch]).await;
    true
}

/// `ready` runs inside a NEW worktree with its path as $1, before the agent starts. The script
/// is the host checkout's copy — the worktree the request made is not a config source.
/// A repository's own ready hook, run when its fleet.toml names no `ready` (#590).
pub(crate) const REPO_READY: &str = ".agent-fleet/ready.sh";

/// Whether the new worktree's own `REPO_READY` runs: only the copy committed on the default
/// branch (`origin/HEAD`), as for a repo's `[sweep] clean`, so neither an edit nor a branch of
/// the host's clone becomes code the host runs. The tree's copy, not the host clone's: the tree
/// was just made from `base`, while the clone's HEAD may be days old. A copy on disk that does
/// not qualify is logged and skipped.
async fn repo_ready(wt: &Path) -> bool {
    if !wt.join(REPO_READY).is_file() {
        return false;
    }
    let checked = crate::git::repo_script(wt, REPO_READY);
    if let Err(why) = &checked {
        eprintln!(
            "agent-fleet host: {REPO_READY} not run in {}: {why}",
            wt.display()
        );
    }
    checked == Ok(true)
}

async fn run_ready(checkout: &Path, worktree: &str, ready: &str) -> Result<()> {
    let (script, args) = crate::fleet_config::command_in(checkout, ready);
    if !script.is_file() {
        bail!("ready script {ready:?} is not in {}", checkout.display());
    }
    // A ready script builds: below the person's own programs, as a heavy job (#2367).
    let lower = crate::fleet_config::lowers();
    let mut cmd =
        tokio::process::Command::from(crate::platform::class_command(script.as_os_str(), lower));
    cmd.args(args).arg(worktree).current_dir(worktree);
    let out = crate::kill::limited(cmd, crate::state::START_READY)
        .await
        .with_context(|| "ready script did not finish".to_string())?;
    if !out.status.success() {
        bail!(
            "ready script {ready} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Wire fields that reach git or a shell must not look like flags; `branch` must be a ref.
async fn check_wire_fields(checkout: &Path, r: &SpawnRequested) -> Result<()> {
    for (what, v) in [("name", &r.name), ("branch", &r.branch)] {
        if v.starts_with('-') {
            bail!("{what} must not start with '-': {v:?}");
        }
    }
    // A fresh handoff's tree is named for it (#779): a `/` or `..` would put it elsewhere.
    if let Some(why) = name_problem(&r.name) {
        bail!("name {:?}: {why}", r.name);
    }
    git(checkout, &["check-ref-format", "--branch", &r.branch])
        .await
        .with_context(|| format!("branch {:?} is not a valid ref", r.branch))?;
    Ok(())
}

/// Refuses MCP servers named for an agent whose program cannot keep them by name (#1271): the
/// CLI before it writes the request, the host before it makes anything.
pub(crate) fn check_mcp_kind(profile: &str, kind: &str, mcp: &[String]) -> Result<()> {
    if !mcp.is_empty() && !claude_setup(kind) {
        bail!(
            "mcp: profile {profile:?} runs {kind}; only a claude agent keeps MCP servers by name"
        );
    }
    Ok(())
}

/// A handoff gives the replacement another tree only once the replaced agent's own is gone:
/// else that tree would be left with no owner (#779). On the host the disk says.
fn replaced_tree_gone(target: &Spawn) -> Result<()> {
    let own = target
        .result()
        .and_then(|x| x.worktree.as_deref())
        .or(target.request.worktree.as_deref());
    if let Some(t) = own.filter(|t| Path::new(t).is_dir()) {
        bail!(
            "{}'s worktree {t} is live: hand it over without `--worktree` or `--fresh`",
            target.request.name
        );
    }
    Ok(())
}

/// The host's own check of a tree a handoff hands on in place of the replaced agent's own
/// (`handoff --worktree`, #779): an absolute path to a linked worktree of this host's checkout
/// of the repo, that the fold lets go (`handed_tree_problem`).
async fn check_handed_tree(state: &State, checkout: &Path, r: &SpawnRequested) -> Result<()> {
    // An in-place handoff takes this host's checkout, or the tree the replaced agent was in
    // (a checkout the repo mapping has since left); nothing else (#635). The path compared is
    // the one `workspace.create` gets. No target (a pruned record): nothing to compare with.
    if let (true, Some(wt), Some(replaces)) =
        (r.in_place, r.worktree.as_deref(), r.replaces.as_deref())
        && let Some((_, target)) = state.replacement_target(replaces)
    {
        let real = crate::scan::real;
        let own = [
            target.result().and_then(|x| x.worktree.as_deref()),
            target.request.worktree.as_deref(),
        ];
        if real(wt) != real(&checkout.to_string_lossy())
            && !own.into_iter().flatten().any(|t| real(t) == real(wt))
        {
            bail!(
                "{wt} is neither {}'s checkout {} nor {}'s own tree: an in-place handoff takes one of them",
                r.repo,
                checkout.display(),
                target.request.name
            );
        }
    }
    let (Some(wt), Some(replaces), false) =
        (r.worktree.as_deref(), r.replaces.as_deref(), r.in_place)
    else {
        return Ok(());
    };
    // No target: the hub refuses such a handoff; nothing here to compare with.
    let Some((_, target)) = state.replacement_target(replaces) else {
        return Ok(());
    };
    let own = [
        target.result().and_then(|x| x.worktree.as_deref()),
        target.request.worktree.as_deref(),
    ];
    let real = crate::scan::real;
    // A target with no recorded tree has nothing a `--worktree` replaced (`handoff_request`
    // refuses one); the request's own tree is the replaced agent's.
    let mut own = own.into_iter().flatten().peekable();
    if own.peek().is_none() || own.any(|t| real(t) == real(wt)) {
        return Ok(());
    }
    replaced_tree_gone(target)?;
    if !Path::new(wt).is_absolute() {
        bail!("{wt} is no absolute path");
    }
    let common = |d: &Path| {
        let d = d.to_path_buf();
        async move {
            git(
                &d,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
            .await
            .map(|c| real(c.trim()))
        }
    };
    let ours = common(checkout).await?;
    if common(Path::new(wt)).await.ok().as_ref() != Some(&ours)
        || real(wt) == real(&checkout.to_string_lossy())
    {
        bail!(
            "{wt} is no linked worktree of {}'s checkout {}",
            r.repo,
            checkout.display()
        );
    }
    if let Some(why) = handed_tree_problem(state, &target.request, &r.agent, wt) {
        bail!("{why}");
    }
    Ok(())
}

// A test whose fetch hangs shortens the wait.
#[cfg(test)]
thread_local!(static SHORT_FETCH: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) });
fn fetch_time() -> Duration {
    #[cfg(test)]
    if let Some(short) = SHORT_FETCH.get() {
        return short;
    }
    crate::state::START_FETCH
}

/// One git fetch of a start, within what is `left` for all of its fetches. One cut off there is a
/// `TimedOut` (#3033): without a limit it held up every other spawn of the host.
async fn fetch(checkout: &Path, args: &[&str], left: &mut Duration) -> Result<()> {
    let began = Instant::now();
    let args = [&["fetch"], args].concat();
    let out = crate::kill::limited(crate::git::command_async(checkout, &args), *left).await;
    *left = left.saturating_sub(began.elapsed());
    let out = out.with_context(|| format!("git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// The checkout of `r`'s repository here and the command to type, where the config of `r`'s
/// profile still asks about that folder (#3346). A file that does not load says nothing.
fn trust_missing(host: &Host, r: &SpawnRequested) -> Option<(PathBuf, String)> {
    let checkout = host.cfg.checkouts_now().ok()?.remove(&r.repo)?;
    let (cfg, _) = load_in(&checkout, host.cfg.config_dir.as_deref()).ok()?;
    let command = crate::lean::trust_asked(cfg.profiles.get(&r.profile)?, &checkout)?;
    Some((checkout, command))
}

/// What a start that failed to show a turn or its input box also says where the profile's config
/// still asks about the folder: claude's first screens come ahead of that question, and no check
/// of the screen knows them (#3346).
fn trust_unasked(prof: &Profile, checkout: &Path) -> String {
    match crate::lean::trust_asked(prof, checkout) {
        Some(_) => format!("{CLAUDE_TRUST_CAUSE}. "),
        None => String::new(),
    }
}

/// The whole request: worktree or workspace, ready, env scrub, agent start, brief. `made`
/// accumulates what was created so the caller can hand it back on failure.
async fn run_spawn(
    host: &Host,
    id: &str,
    r: &SpawnRequested,
    made: &mut Made,
    state: &State,
) -> Result<Done> {
    if r.session != host.cfg.session {
        bail!(
            "this host serves session {:?}, not {:?}",
            host.cfg.session,
            r.session
        );
    }
    // Started without the check, it would lack what its work needs and nobody would know (#3377).
    if r.needs.is_some() {
        bail!("this host cannot check what the work needs (`needs`); nothing was made");
    }
    let Some(checkout) = host.cfg.checkouts_now()?.remove(&r.repo) else {
        return Err(no_checkout(&r.repo));
    };
    // The profile and its launch config always come from the HOST's checkout — a handoff's
    // worktree is the agent's own tree and is never read for config.
    let (cfg, mut prof) = host_profile(&checkout, host.cfg.config_dir.as_deref(), r)?;
    if let Some(why) = crate::program::unknown(&prof.kind) {
        bail!("profile {:?} on host {}: {why}", r.profile, host.cfg.host);
    }
    // What the profile gave: everything added to `args` after this is the fleet's.
    let profile_args = prof.args.len();
    let profile_project = prof.env.contains_key("AGENT_FLEET_PROJECT");
    log_arg(host, &r.name, &mut prof)?;
    check_wire_fields(&checkout, r).await?;
    let mut grok_program = None;
    if prof.kind == "grok" {
        // A handoff may name a checkout as its tree and say nothing of it.
        let named = r.worktree.as_deref().is_some_and(is_checkout);
        grok::admit(&prof.args, r.in_place || named)
            .with_context(|| format!("profile {:?}", r.profile))?;
        if !host.cfg.mux.has_shell() {
            bail!("grok needs a pane with a shell, for the agent's own HOME");
        }
        // A test's spawn asks its own stand-in, never the machine's program.
        let path = if cfg!(test) {
            crate::tmpdir::base().map(|b| b.join("bin").into_os_string())
        } else {
            std::env::var_os("PATH")
        };
        let program = crate::setup::grok_build(&path.unwrap_or_default()).await?;
        // A key in an env_file reaches the pane alone, so Grok cannot be asked here.
        if prof.env_file.is_empty() {
            grok::signed_in(&program, &prof.env, &prof.unset_env).await?;
        }
        grok_program = Some(program);
    }
    if !prof.env_file.is_empty() {
        // Without the key the program would run on whatever account it is signed in to.
        if !host.cfg.mux.has_shell() {
            bail!(
                "profile {:?} sets env_file, and this host's multiplexer has no shell to read it",
                r.profile
            );
        }
        let home = if cfg!(test) {
            crate::tmpdir::base()
        } else {
            crate::tmpdir::home()
        };
        let home = home.context("env_file: no home directory")?;
        check_env_files(&prof.env_file, &home)
            .with_context(|| format!("profile {:?}", r.profile))?;
    }
    check_mcp_kind(&r.profile, &prof.kind, &r.mcp)?;
    if prof.kind == "cursor" {
        // A test's spawn asks its own stand-in, never the machine's program.
        let path = if cfg!(test) {
            crate::tmpdir::base().map(|b| b.join("bin").into_os_string())
        } else {
            std::env::var_os("PATH")
        };
        if let Some(path) = path
            && let Some(why) = crate::setup::cursor_is_grok(&path).await
        {
            bail!("profile {:?}: {why}", r.profile);
        }
    }
    if r.in_place && r.worktree.is_some() && r.replaces.is_none() {
        bail!("in_place and worktree are mutually exclusive");
    }
    // In place: the host's own checkout is the "existing worktree"; nothing is created, so a
    // failure or a retire only ever closes the pane. A handoff of one names that checkout in
    // `worktree`, so the replacement does not follow a changed repo mapping elsewhere.
    let existing = match r.place() {
        StartPlace::Tree(w) => Some(crate::scan::real(w)),
        StartPlace::Checkout => Some(crate::scan::real(&checkout.to_string_lossy())),
        StartPlace::New => None,
    };
    // A test's spawn never reads the operator's own agent configs.
    let home = if cfg!(test) {
        crate::tmpdir::base()
    } else {
        crate::tmpdir::home()
    };
    let config = home.as_deref().and_then(|h| pane_config(&prof, h));
    // #489: a claude spawn of any kind (a rule, a manual spawn, a reroute) is refused before any
    // tree or pane is made when the config Claude reads would ask to trust the tree; the screen
    // read stays the second guard. A fresh tree's path is herdr's to pick unless a handoff plans
    // it; a new worktree goes by its checkout's trust, so the checkout stands in for it.
    let planned = || {
        r.replaces
            .as_deref()
            .and_then(|x| state.replacement_target(x))
            .and_then(|(_, t)| fresh_handoff_path(t, r))
    };
    let tree = existing
        .clone()
        .or_else(planned)
        .map(PathBuf::from)
        .unwrap_or_else(|| checkout.clone());
    if claude_setup(&prof.kind)
        && let Some(c) = config.as_deref()
        && let Some(h) = home.as_deref()
        && claude_trusts_tree(c, &checkout, &tree) == Some(false)
    {
        bail!(
            "{CLAUDE_WOULD_ASK} {} on {}, and the fleet never answers: the operator runs `{}` there once and accepts its question about the folder; nothing retries this: once it is trusted, the coordinator is told to spawn again",
            r.repo,
            host.cfg.host,
            crate::lean::trust_command(&checkout, c, h, &prof.unset_env)
        );
    }
    // T3 Code takes no arguments for its claude, so no settings of the fleet's either.
    if claude_setup(&prof.kind) && host.cfg.mux.has_shell() {
        crate::lean::guard::admitted(prof.env.get("PATH").map(String::as_str)).await?;
    }
    let mut other_branch = None;
    let mut fetching = fetch_time();
    let res = match &existing {
        Some(wt) => {
            if !Path::new(wt).is_dir() {
                bail!("no such worktree: {wt}");
            }
            check_handed_tree(state, &checkout, r).await?;
            herdr_call(
                &host.cfg.mux,
                "workspace.create",
                json!({ "cwd": wt, "label": label_of(r), "focus": false }),
            )
            .await
            .context("workspace.create")?
        }
        None => {
            // A handoff `--fresh` (#779): git still holds the branch for a gone tree until
            // its record is taken away.
            let handoff = r.replaces.is_some();
            let target = r
                .replaces
                .as_deref()
                .and_then(|x| state.replacement_target(x))
                .map(|(_, t)| t);
            if let Some(t) = target {
                replaced_tree_gone(t)?;
            }
            let path = target.and_then(|t| fresh_handoff_path(t, r));
            if let Some(p) = &path
                && (Path::new(p).exists() || scanned_tree(state, &host.cfg.host, p).is_some())
            {
                bail!("{p}, where a fresh handoff makes its tree, is taken");
            }
            if handoff {
                let gone = target.and_then(|t| t.result()?.worktree.as_deref());
                if let Some(p) = gone {
                    crate::treelock::release_gone(&checkout, p);
                }
                crate::treelock::forget_gone(&checkout, gone, &r.branch);
            }
            // A stale base still exists when fetch has no network; create fails clearly without it.
            // One that hangs ends the start instead.
            if let Err(e) = fetch(&checkout, &["origin"], &mut fetching).await {
                if e.is::<crate::kill::TimedOut>() {
                    return Err(e);
                }
                eprintln!(
                    "agent-fleet host: spawn {}: git fetch origin: {}",
                    r.name,
                    crate::cmdline::without_userinfo(&format!("{e:#}"))
                );
            }
            let has = |rf: String| {
                let c = checkout.clone();
                async move { git(&c, &["rev-parse", "--verify", "-q", &rf]).await.is_ok() }
            };
            // #1155: a name whose branch origin already holds (an earlier agent's, maybe
            // squash-merged) never starts on that branch: this spawn takes the first free
            // `<branch>-N` from the base. The old branch is left alone: it may hold unique work.
            let renamed;
            // A local-only branch with work no remote holds is just as much an earlier agent's
            // (retire keeps local branches); one with none is `reclaim`'s to rebuild.
            let local_work = async {
                has(format!("refs/heads/{}", r.branch)).await
                    && git(
                        &checkout,
                        &["log", "--format=%h", &r.branch, "--not", "--remotes"],
                    )
                    .await
                    .is_ok_and(|l| !l.trim().is_empty())
            };
            let r = if !handoff
                && (has(format!("refs/remotes/origin/{}", r.branch)).await || local_work.await)
            {
                let mut n = 2;
                let free = loop {
                    let b = format!("{}-{n}", r.branch);
                    if !has(format!("refs/remotes/origin/{b}")).await
                        && !has(format!("refs/heads/{b}")).await
                    {
                        break b;
                    }
                    n += 1;
                };
                other_branch = Some(free.clone());
                renamed = SpawnRequested {
                    branch: free,
                    ..r.clone()
                };
                &renamed
            } else {
                r
            };
            let remote = format!("refs/remotes/origin/{}", r.branch);
            // The agent's branch that only origin has becomes local first, so the new tree
            // continues it and does not start at the base.
            if handoff
                && !has(format!("refs/heads/{}", r.branch)).await
                && has(remote.clone()).await
            {
                let _ = git(&checkout, &["branch", &r.branch, &remote]).await;
            }
            let existed = has(format!("refs/heads/{}", r.branch)).await;
            if handoff {
                let list = git(&checkout, &["worktree", "list", "--porcelain"])
                    .await
                    .unwrap_or_default();
                if let Some((p, ..)) = crate::scan::parse_worktrees(&list)
                    .into_iter()
                    .find(|(_, _, b)| b.as_deref() == Some(r.branch.as_str()))
                {
                    bail!(
                        "{} is checked out in {p}; a handoff makes no second tree of it",
                        r.branch
                    );
                }
            }
            let (res, ours) =
                match worktree_create(host, &checkout, r, &cfg.base, path.as_deref()).await {
                    Ok(res) => (res, !existed),
                    // `reclaim` force-removes a tree and rebuilds the branch from the base: never
                    // for a handoff, whose branch is the agent's work.
                    Err(err) if handoff => return Err(err.context("worktree.create")),
                    Err(err) => {
                        if reclaim(host, &checkout, &r.branch, state, id).await {
                            (
                                worktree_create(host, &checkout, r, &cfg.base, None)
                                    .await
                                    .context("worktree.create (after clearing leftovers)")?,
                                true,
                            )
                        } else {
                            return Err(err.context("worktree.create"));
                        }
                    }
                };
            made.fresh = true;
            // The branch is handed back on failure only when this spawn created it.
            if ours {
                made.branch = r.branch.clone();
            }
            res
        }
    };
    let pane = res["root_pane"]["pane_id"]
        .as_str()
        .context("worktree/workspace create: no root_pane.pane_id")?
        .to_string();
    let ws = res["workspace"]["workspace_id"]
        .as_str()
        .context("worktree/workspace create: no workspace.workspace_id")?
        .to_string();
    // herdr may answer with a workspace already open on the path (the replaced agent's, when
    // its gone tree had the path a fresh one takes): never drive or close another's pane (#779).
    // The replaced agent's recorded pane too: down or returning, herdr may still hold it.
    let replaced = r
        .replaces
        .as_deref()
        .and_then(|x| state.replacement_target(x))
        .filter(|(_, t)| t.result().and_then(|x| x.pane.as_deref()) == Some(pane.as_str()))
        .map(|(_, t)| t.request.agent.as_str());
    if let Some(id) = state
        .agents
        .iter()
        .find(|(_, a)| a.host == host.cfg.host && a.pane.as_deref() == Some(pane.as_str()))
        .map(|(id, _)| id.as_str())
        .or(replaced)
    {
        made.fresh = false;
        made.branch.clear();
        bail!(
            "herdr answered with {pane}, the pane of {}: left untouched",
            short(id)
        );
    }
    let wt = existing
        .or_else(|| res["worktree"]["path"].as_str().map(str::to_string))
        .or_else(|| {
            res["workspace"]["worktree"]["checkout_path"]
                .as_str()
                .map(str::to_string)
        })
        .context("worktree/workspace create: no worktree path")?;
    // Internally the spawn keeps the spelling herdr opened (program launch config may key it
    // verbatim); the answer is canonical, so one tree has one spelling in the log.
    let answer_wt = crate::scan::real(&wt);
    made.pane = Some(pane);
    made.workspace = Some(ws);
    made.worktree = Some(wt.clone());
    // Read before anything runs in the tree.
    if !made.branch.is_empty() {
        made.sha = git(Path::new(&wt), &["rev-parse", "HEAD"])
            .await
            .ok()
            .map(|h| h.trim().to_string());
    }
    // The durable "the fleet made this tree": a marker in git's admin dir outlives the spawn
    // record's pruning and even an rm -rf of the tree — the sweep's orphan proofs and a
    // retire-by-path trust it where a record's 24 h would run out, and while the spawn is
    // still in flight the agent it names claims the tree where the record cannot yet. A
    // marker that did not write only reverts the proof to what the record alone shows.
    if made.fresh {
        crate::born::record(&crate::born::Birth {
            path: answer_wt.clone(),
            agent: r.agent.clone(),
            session: None,
            task: r.issue.map(|i| format!("{}#{i}", r.repo)),
            at: Utc::now(),
            command: None,
        });
    }
    // A host-made reviewer's fresh tree is light (#713): positioned at the PR's commit with a
    // detached HEAD — the reviewer only reads the diff there — and the ready hook is skipped
    // unless the review profile opts in with `review_ready` for a review that must build. The
    // pull ref is fetched only when the ordinary fetch did not bring the commit (a fork's, or
    // one force-pushed away on the PR's branch).
    let review_at = if made.fresh {
        crate::state::made_parts(&r.why)
    } else {
        None
    };
    if let Some((_, slug, pr, sha)) = &review_at {
        let object = format!("{sha}^{{commit}}");
        if git(&checkout, &["rev-parse", "--verify", "-q", &object])
            .await
            .is_err()
        {
            // The same transport the checkout's own origin uses, so a private repository is
            // fetched with the credentials that already work here (#629).
            let origin = git(&checkout, &["remote", "get-url", "origin"])
                .await
                .unwrap_or_default();
            let remote = crate::forge::pr_remote(&origin, &r.repo, slug);
            let head = crate::forge::pr_ref(slug, *pr);
            fetch(&checkout, &["-q", &remote, &head], &mut fetching)
                .await
                .with_context(|| format!("fetching {head} of {slug}"))?;
        }
        if git(&checkout, &["rev-parse", "--verify", "-q", &object])
            .await
            .is_err()
        {
            bail!("{sha}, the commit under review, is not in {}", r.repo);
        }
        git(Path::new(&wt), &["checkout", "-q", "--detach", sha])
            .await
            .with_context(|| format!("detaching the review tree at {sha}"))?;
        made.detached = Some(sha.clone());
        // The tree was made at the branch tip: a submodule pointer the reviewed commit moves
        // is stale under the detached HEAD. No-op where the commit moves none.
        git(Path::new(&wt), &["submodule", "update", "-q", "--init"])
            .await
            .with_context(|| format!("updating submodules of the review tree at {sha}"))?;
    }
    if made.fresh {
        let light = review_at.is_some() && !prof.review_ready;
        if !light {
            match &cfg.ready {
                Some(r) => run_ready(&checkout, &wt, r).await?,
                None if repo_ready(Path::new(&wt)).await => {
                    run_ready(Path::new(&wt), &wt, REPO_READY).await?
                }
                None => {}
            }
        }
    }
    // A mux with no shell in its pane (T3 Code) takes no setup line: it would reach the agent as
    // a prompt. Its agent's identity goes in the brief instead.
    let shell = host.cfg.mux.has_shell();
    if shell {
        pane_ready(
            &host.cfg.mux,
            made.pane.as_deref().unwrap_or_default(),
            &r.name,
        )
        .await?;
    }
    // Best effort: a pane that refuses it costs the person's windows their lead, not the spawn.
    if shell
        && host.cfg.lower
        && let Err(e) = lower(
            &host.cfg.mux,
            made.pane.as_deref().unwrap_or_default(),
            &r.name,
        )
        .await
    {
        eprintln!(
            "agent-fleet host: spawn {}: not at a lower class: {e:#}",
            r.name
        );
    }
    let identity = pane_identity(&host.cfg.mux, &r.agent);
    prof.env.extend(identity.clone());
    // `task add` in the pane lands in the repo's project by default, so a bare `task add
    // <issue>` cannot split one issue into a second task under `default` (#456). A profile
    // that sets its own project keeps it.
    prof.env
        .entry("AGENT_FLEET_PROJECT".to_string())
        .or_insert_with(|| task_project(&r.repo).to_string());
    if shell {
        // A test's spawn never reads the operator's own files.
        let home = if cfg!(test) {
            crate::tmpdir::base()
        } else {
            crate::tmpdir::home()
        };
        profile_env(
            &host.cfg.mux,
            made.pane.as_deref().unwrap_or_default(),
            &r.name,
            ProfileEnv {
                name: &r.profile,
                unset_env: &prof.unset_env,
                env: &prof.env,
                env_file: &prof.env_file,
            },
            home,
        )
        .await?;
    }
    // Scratch outside any checkout, so nothing that walks the repo meets it; the pane close
    // (`Host::agent_down`) or a failed spawn removes it.
    // Best effort: a pane that refuses the line costs the isolation, not the spawn.
    crate::tmpdir::release(&r.agent);
    let scratch = crate::tmpdir::dir(&r.agent).filter(|_| shell);
    match crate::tmpdir::dir(&r.agent) {
        _ if !shell => {}
        Some(d) => {
            if let Err(e) = pane_run_confirmed(
                &host.cfg.mux,
                made.pane.as_deref().unwrap_or_default(),
                &r.name,
                "TMPDIR export",
                &crate::tmpdir::export_line(&d),
                "",
            )
            .await
            {
                eprintln!("agent-fleet host: spawn {}: TMPDIR export: {e:#}", r.name);
            }
        }
        None => eprintln!(
            "agent-fleet host: spawn {}: no scratch dir for {} (no home directory?); TMPDIR left as is",
            r.name, r.agent
        ),
    }
    if let Some(program) = &grok_program {
        grok_prepare(
            host,
            r,
            &prof,
            program,
            &wt,
            made.pane.as_deref().unwrap_or_default(),
        )
        .await?;
        let added = grok::args(&prof.args);
        prof.args.extend(added.into_iter().map(String::from));
    }
    // Best effort as TMPDIR: a pane that refuses it costs disk, not the spawn.
    if let Some(line) = cargo_debuginfo_line(
        std::path::Path::new(&wt),
        crate::platform::FACTS.unpacked_debuginfo,
        std::env::var_os("CARGO_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| crate::tmpdir::home().map(|h| h.join(".cargo")))
            .as_deref(),
    ) && shell
        && let Err(e) = pane_run_confirmed(
            &host.cfg.mux,
            made.pane.as_deref().unwrap_or_default(),
            &r.name,
            "cargo split-debuginfo export",
            &line,
            "",
        )
        .await
    {
        eprintln!(
            "agent-fleet host: spawn {}: cargo split-debuginfo export: {e:#}",
            r.name
        );
    }
    // Best effort as TMPDIR: a pane that refuses it costs the protection, not the spawn.
    if shell
        && let Err(e) = goes_first(
            &host.cfg.mux,
            made.pane.as_deref().unwrap_or_default(),
            &r.name,
            Program::of(&prof.kind),
            &host.cfg.data_dir,
        )
        .await
    {
        eprintln!(
            "agent-fleet host: spawn {}: not first to go when memory runs out: {e:#}",
            r.name
        );
    }
    if shell {
        let pane = made.pane.as_deref().unwrap_or_default();
        pane_interrupt(&host.cfg.mux, pane, &r.name)
            .await
            .context("ctrl-c before agent.start")?;
    }
    if let Some(args) = Program::of(&prof.kind).and_then(|p| p.start.args) {
        let more = args(&At {
            tree: &wt,
            real: crate::scan::real(&wt),
            home: home.as_deref(),
            level: r.level,
            scratch: scratch.as_deref(),
            args: &prof.args,
            given: shell,
        })?;
        prof.args.extend(more);
    }
    let setup = setup_of(&prof.kind);
    let note = match (config, crate::tmpdir::dir(&r.agent)) {
        _ if setup == Setup::Untouched || (prof.browser && setup != Setup::Claude) => None,
        (Some(config), Some(scratch)) => {
            let mut mcp = prof.mcp.clone();
            mcp.extend(r.mcp.iter().filter(|n| !prof.mcp.contains(n)).cloned());
            let received = crate::files::received(&host.cfg.data_dir);
            let path = prof.env.get("PATH").cloned();
            // Only claude is asked: a hung one must not hold another program's start.
            let version = match setup {
                Setup::Claude => {
                    tokio::task::spawn_blocking(move || claude_version(path.as_deref()))
                        .await
                        .ok()
                        .flatten()
                }
                _ => None,
            };
            let keep = Keep {
                version: version.as_deref(),
                renderer_by_env: (RENDERER_VARS.iter())
                    .any(|v| prof.env.contains_key(*v) || prof.env_file.contains_key(*v)),
                folder: None,
                received: Some(&received),
                mcp: &mcp,
                checkout: Some(&checkout),
                connectors: false,
            };
            browser_launch(&mut prof, &config, &wt, &scratch, &keep).context("lean start")?
        }
        _ => bail!("lean start: no home or scratch dir for {}", r.agent),
    };
    // Last, with every argument it will have: nothing is typed any more but the start. The file
    // that answers is the one the pane starts, and it is asked with the variables it starts with.
    let pane = made.pane.as_deref().unwrap_or_default();
    let (env, unset) = (&prof.env, &prof.unset_env);
    let mut program = crate::program::start::found(&prof.kind, env, None);
    let proof = Program::of(&prof.kind).and_then(|p| Some((p.process, p.start.proof?.env)));
    let checked = match (&grok_program, proof, &program) {
        (Some(file), ..) => Some((crate::kill::GROK, file, &[][..])),
        (None, Some((word, vars)), Some(file)) if shell => Some((word, file, vars)),
        _ => None,
    };
    let checked = match checked {
        None => None,
        Some((word, file, vars)) => Some(Checked {
            word,
            file: file.clone(),
            bin: crate::tmpdir::bin(&r.agent)
                .with_context(|| format!("{word}: no folder for its link"))?,
            vars,
        }),
    };
    let mut told = None;
    if let Some(c) = &checked {
        told = Some(c.first(&host.cfg.mux, pane, &r.name).await?);
        program = Some(c.link());
    }
    let more = crate::program::start::proved(
        &prof.kind,
        program,
        told.clone(),
        &prof.args,
        &wt,
        env,
        unset,
    )
    .await?;
    prof.args.extend(more);
    let pane = made.pane.as_deref().unwrap_or_default();
    // A coordinator or a lead (#1538), whichever brief file it was rendered from.
    let brief = match r.level {
        Some(Level::Implementer) | None => r.brief.clone(),
        Some(_) => crate::setup::with_card_rule(r.brief.clone()),
    };
    let brief = match note {
        Some(n) => format!("{brief}\n\n{n}"),
        None => brief,
    };
    // A brief may quote a file the operator attached (#1713): it is named on this machine.
    let received = crate::files::received(&host.cfg.data_dir);
    let brief = crate::files::localized(&host.client, &received, &brief, host.fs, Utc::now())
        .await
        .0;
    let brief = if shell {
        brief
    } else {
        // The repo's project too: a bare `task add` would land in `default` (#456).
        let mut vars: Vec<(String, String)> = identity
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        vars.extend(
            prof.env
                .get("AGENT_FLEET_PROJECT")
                .map(|p| ("AGENT_FLEET_PROJECT".to_string(), p.clone())),
        );
        shellless_brief(&brief, &vars)
    };
    // Written before the start, so that the program's first message can name it (#3290).
    let named = match crate::program::start::first_message(&prof.kind) {
        Some(form) if shell && !prof.args.iter().any(|a| a == "--") => {
            let file = brief_file(&r.agent, &brief)?;
            let line = crate::program::start::brief_line(&file, &r.name);
            Some((form, line, file))
        }
        _ => None,
    };
    // Before the start: a host that dies during it still knows what it started.
    let mut fleet_env = identity.clone();
    if !profile_project && let Some(p) = prof.env.get("AGENT_FLEET_PROJECT") {
        fleet_env.insert("AGENT_FLEET_PROJECT".into(), p.clone());
    }
    if let Some(d) = &scratch {
        for name in ["TMPDIR", "TMP", "TEMP"] {
            fleet_env.insert(name.into(), d.to_string_lossy().into_owned());
        }
    }
    crate::starts::save(
        &host.cfg.data_dir,
        &crate::starts::Record {
            agent: r.agent.clone(),
            kind: prof.kind.clone(),
            args: Some(prof.args[profile_args..].to_vec()),
            model: crate::starts::model_of(&prof.args),
            lost: Vec::new(),
            folder: answer_wt.clone(),
            scratch,
            mux: host.cfg.mux.kind().into(),
            source: crate::starts::Source::Profile {
                profile: r.profile.clone(),
                repo: r.repo.clone(),
            },
            env: fleet_env,
            origin: crate::starts::Origin::Fleet,
            asks_nothing: Program::of(&prof.kind).is_some_and(|p| p.asking.widest(&prof.args)),
            fleet_session: None,
            at: Some(Utc::now()),
        },
    );
    made.recorded = true;
    // After the record: a later start must not be given the line again.
    if let Some((form, line, _)) = &named {
        // The fleet's own words, never a person's (`typed`).
        crate::typed::note(&host.cfg.data_dir, line);
        prof.args
            .extend(form.iter().map(|a| a.replace("{line}", line)));
    }
    let session = named.as_ref().and_then(|(_, _, file)| {
        // The folder the pane's shell names, else the profile's, else the usual one.
        let shells = |name: &str| told.as_ref().and_then(|t| t.get(name)?.clone());
        session_watch(&prof, shells, home.as_deref()?, &wt, file)
    });
    let mut open = None;
    // No doorbell lands in the brief, from before the agent can be rung (#2714).
    let _briefing = host.briefing(pane);
    let mut tries = 0;
    let started = Utc::now();
    let mut again = false;
    let sent = loop {
        // A line was typed since: the shell tells anew what this start meets.
        if again
            && let Some(c) = &checked
            && Some(c.told(&host.cfg.mux, pane, &r.name).await?) != told
        {
            bail!("the pane's shell changed between two starts, so it is not started again");
        }
        again = true;
        if let Err(e) = agent_start(host, &r.name, &prof, pane).await {
            // A second start of a program that ended at once: the multiplexer still holds its
            // name, which says nothing of what happened (#3290).
            if tries > 0 && format!("{e:#}").contains("agent_name_taken") {
                let screen = screen_tail(&host.cfg.mux, pane).await;
                let look = named.as_ref().map(|_| format!(". {LOOK}"));
                bail!(
                    "{NO_TURN_SEEN}{}; the pane's last lines:\n{}",
                    look.unwrap_or_default(),
                    without_brief(&screen, &brief).trim_end()
                );
            }
            return Err(e);
        }
        host.program_started(&r.agent);
        // #2237: a command the shell dropped, or a program that ended at once.
        // A role declared since is the agent's own word that it runs: never a second start then.
        // Nor once it reported a prompt: its brief went with the first start (#3290).
        if shell
            && program_missing(&host.cfg.mux, pane).await
            && !declared_role(host, &r.agent, started).await
            && !host.reported_prompt(&r.agent, &prof.kind, started)
        {
            if tries > 0 {
                let why = not_started(&host.cfg.mux, pane).await;
                match named {
                    Some(_) => bail!("{why}\n{LOOK}."),
                    None => bail!(why),
                }
            }
            tries += 1;
            pane_interrupt(&host.cfg.mux, pane, &r.name)
                .await
                .context("ctrl-c before the agent.start retry")?;
            continue;
        }
        let sent = match named {
            Some(_) => {
                let session = session.as_ref();
                first_message_taken(host, r, &prof.kind, pane, started, session).await
            }
            None => brief_send(host, r, &brief, &prof.kind, pane).await,
        };
        // #799: a start whose typed command got a stray `~` is cleared and made once more. Only
        // where the processes show the shell alone: what is typed into a program that runs
        // reaches it as messages. Where that cannot be told there is no retry.
        if shell
            && !matches!(sent, Ok(Brief::Taken { .. }))
            && tries == 0
            && !declared_role(host, &r.agent, started).await
            && !host.reported_prompt(&r.agent, &prof.kind, started)
            && mangled_start(&prof.kind, &screen_tail(&host.cfg.mux, pane).await)
            && shell_alone(&host.cfg.mux, pane).await == Some(true)
        {
            tries += 1;
            pane_interrupt(&host.cfg.mux, pane, &r.name)
                .await
                .context("ctrl-c before the agent.start retry")?;
            continue;
        }
        break sent;
    };
    // The screen is a guess at what the agent did; a role it declared since is its own word.
    let sent = match sent {
        Ok(Brief::Taken { .. } | Brief::Blocked { .. }) => sent,
        _ if declared_role(host, &r.agent, started).await => Ok(Brief::Taken { n: 1 }),
        _ => sent,
    };
    // Read after the brief either way: an agent the brief reached may still sit on a startup
    // screen that never lets it run.
    // A transcript is no screen: no startup dialog is read off it.
    let screen = if shell {
        screen_tail(&host.cfg.mux, pane).await
    } else {
        String::new()
    };
    // Its own error below: a screen quoted here could hold the brief (#3290).
    let no_key = matches!(sent, Ok(Brief::Ended { .. } | Brief::Unread { .. }));
    if !no_key && let Some(cause) = blocking_screen(Some(&prof.kind), &screen) {
        bail!("{cause}; the screen:\n{screen}");
    }
    match sent {
        Ok(stop @ (Brief::Ended { .. } | Brief::Unread { .. })) => {
            // Once it was typed, never word it as if nothing had happened.
            let why = match stop {
                // Given with the start, so a turn may have begun unseen.
                Brief::Ended { typed: false } if named.is_some() => {
                    format!("{NO_TURN_SEEN}. {LOOK}")
                }
                Brief::Ended { typed: false } => {
                    "the program ended before it took the brief".to_string()
                }
                Brief::Ended { typed: true } => format!(
                    "the program ended after the brief was typed and may not have read it: the \
                     shell may have run lines of it. {LOOK}"
                ),
                Brief::Unread { typed: false } => {
                    "the pane's processes cannot be read, so the brief was not typed".to_string()
                }
                _ => {
                    format!("the pane's processes cannot be read after the brief was typed. {LOOK}")
                }
            };
            bail!(
                "{why}; the pane's last lines:\n{}",
                without_brief(&screen, &brief).trim_end()
            );
        }
        Ok(Brief::Taken { .. }) => {}
        Ok(Brief::Blocked { cause }) => {
            let file = grok_program
                .iter()
                .map(|p| format!(" (the program here: {})", p.display()))
                .collect::<String>();
            bail!("{cause}{file}; the screen:\n{screen}")
        }
        // The program runs and may still begin: left open, and looked at on every pass.
        Ok(Brief::NeverTook) if named.is_some() => {
            open = Some(Proving {
                kind: prof.kind.clone(),
                pane: pane.to_string(),
                since: started,
                session,
                brief,
                asked: crate::lean::trust_asked(&prof, &checkout).is_some(),
            });
        }
        Ok(Brief::NeverTook) => bail!(
            "{}the agent never took the brief; the screen:\n{screen}",
            trust_unasked(&prof, &checkout)
        ),
        Ok(Brief::RunFailed { why }) => bail!("the agent's first run failed: {why}"),
        Ok(_) => bail!("the brief is undelivered; the screen:\n{screen}"),
        Err(e) => bail!(
            "{}{e:#}; the screen:\n{screen}",
            trust_unasked(&prof, &checkout)
        ),
    }
    Ok(Done {
        pane: made.pane.clone().unwrap_or_default(),
        unguarded: unguarded(
            &prof.kind,
            r.level,
            Place {
                checkout: is_checkout(&answer_wt),
                given: shell,
            },
        ),
        worktree: answer_wt,
        branch: other_branch,
        open,
    })
}

/// What is known of a program that ended after a start that carried its brief.
const NO_TURN_SEEN: &str = "the program ended and no turn of it was seen";

/// What a person does before a task whose brief an agent may have read is given out again.
const LOOK: &str = "Before you give the task out again, look at the lines below, and at the \
                    worktree if it is still there (one with changes is kept)";

/// Where the session files of `prof`'s program say that the brief in `file` began a turn.
fn session_watch(
    prof: &Profile,
    shells: impl Fn(&str) -> Option<String>,
    home: &Path,
    tree: &str,
    file: &Path,
) -> Option<crate::first_turn::Watch> {
    let files = Program::of(&prof.kind)?.start.session_file?;
    let root = shells(files.env)
        .map(std::ffi::OsString::from)
        .or_else(|| {
            crate::fleet_config::profile_env_value(
                &prof.env,
                &prof.unset_env,
                home,
                files.env,
                |name| std::env::var_os(name),
            )
        })
        .map_or_else(|| home.join(files.dot), PathBuf::from);
    Some(crate::first_turn::Watch {
        files,
        root,
        tree: tree.to_string(),
        brief: file.to_string_lossy().into_owned(),
    })
}

/// `brief` in a file of `agent`'s scratch that only this user reads, in a folder of its own.
fn brief_file(agent: &str, brief: &str) -> Result<PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    let scratch = crate::tmpdir::dir(agent)
        .with_context(|| format!("no scratch folder for {agent}'s brief"))?;
    let file = crate::lean::reminder::brief_path(&scratch);
    let dir = scratch.join(crate::lean::BRIEF_DIR);
    let write = || -> std::io::Result<()> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)?
            .write_all(brief.as_bytes())
    };
    write().with_context(|| format!("write the brief to {}", file.display()))?;
    Ok(file)
}

/// Whether `agent` has declared a role of its own since `since`: the host writes one only after
/// a spawn's success.
async fn declared_role(host: &Host, agent: &str, since: DateTime<Utc>) -> bool {
    host.client.state().await.is_ok_and(|state| {
        state
            .roles
            .get(agent)
            .is_some_and(|role| role.by == agent && role.since >= since)
    })
}

/// How old a cut-off start must be before the restart undoes it: more than the longest
/// single spawn step, the ready hook's 15-minute cap. A younger start can still be a live
/// overlapping host process inside that hook — nothing stops two host processes running at
/// once — and undoing it would tear down a spawn in flight. Past it, every step the dead
/// run could still be in is over, so the leavings really are a dead run's.
pub(crate) const CUTOFF_MIN_AGE: chrono::Duration = chrono::Duration::minutes(20);

/// The tree of a cut-off start, with the branch it is on (`<branch>-N` when the name was taken,
/// none when detached), when it is proved the attempt's own: the one tree whose spawn marker
/// names the request's agent and was written since the start at `since`, with no up agent
/// inside. Anything else — a live agent's tree, an earlier agent's of the same name, a kept tree
/// of a refused retire, the operator's — is left exactly where it is.
async fn proven_cutoff_tree(
    host: &Host,
    r: &SpawnRequested,
    since: Option<DateTime<Utc>>,
    state: &State,
) -> Option<(String, Option<String>)> {
    if r.worktree.is_some() || r.in_place {
        return None;
    }
    let since = since?;
    let checkout = host.cfg.checkouts_now().ok()?.remove(&r.repo)?;
    let list = git(&checkout, &["worktree", "list", "--porcelain"])
        .await
        .ok()?;
    let mut trees = marked_trees(&list, &r.agent, since);
    let tree = trees.pop().filter(|_| trees.is_empty())?;
    if agent_inside(state, &tree.0) {
        return None;
    }
    Some(tree)
}

/// A process's start time is coarse (on Linux the boot time is in whole seconds), so a shell of
/// this very start can read as a little older than it.
const START_SLACK: chrono::Duration = chrono::Duration::seconds(2);

fn born_since(started: Option<DateTime<Utc>>, since: DateTime<Utc>) -> bool {
    started.is_some_and(|at| at >= since - START_SLACK)
}

/// Whether the shell of `pane` began with the start made at `since` or after it: a name and a
/// label outlive a life, so they alone prove nothing of this start (#2851).
async fn pane_of_start(mux: &crate::mux::Mux, pane: &str, since: Option<DateTime<Utc>>) -> bool {
    let target = json!({ "pane_id": pane });
    let Ok(info) = herdr_call(mux, "pane.process_info", target).await else {
        return false;
    };
    let shell = info["process_info"]["shell_pid"].as_u64();
    let shell = shell.and_then(|p| u32::try_from(p).ok());
    let (Some(shell), Some(since)) = (shell, since) else {
        return false;
    };
    let started = crate::scan::Procs::read()
        .0
        .get(&shell)
        .and_then(|p| p.started);
    born_since(started, since)
}

/// The panes of window `target`: herdr lists every pane with its workspace, tmux those of one
/// window. `Err` of a multiplexer that cannot say, or of a window that is gone.
async fn window_panes(mux: &crate::mux::Mux, listed: bool, target: &str) -> Result<Vec<String>> {
    let (method, params) = match listed {
        true => ("pane.list", json!({})),
        false => ("workspace.panes", json!({ "workspace_id": target })),
    };
    let got = herdr_call(mux, method, params).await?;
    let panes = got["panes"].as_array().context("no panes")?;
    Ok(panes
        .iter()
        .filter(|p| !listed || p["workspace_id"].as_str() == Some(target))
        .filter_map(|p| p["pane_id"].as_str().map(str::to_string))
        .collect())
}

/// Hands back what a spawn cut off by the restart took — never a raw kill, and never anything
/// that is not proved the attempt's own. The pane closes only when the mux shows it named for
/// this agent with no agent running in it, and its shell began since the start; the workspace
/// only the one the spawn's label names with every pane's shell born since then (the attempt's
/// own window) or, on a proven fresh tree, the mux's window on that tree. The
/// tree and branch go only through `reclaim`'s guards — no unpushed commits, a clean tree, no
/// agent inside, a tree the ownership table reads dead — on a tree the spawn marker proves this attempt made; a handoff's branch is
/// the replaced agent's work and is never deleted. What cannot be proved stays, and the
/// answer says so.
async fn undo_cutoff(
    host: &Host,
    id: &str,
    r: &SpawnRequested,
    since: Option<DateTime<Utc>>,
    state: &State,
) -> Option<String> {
    let mut left: Vec<String> = Vec::new();
    let got = herdr_call(&host.cfg.mux, "agent.get", json!({ "target": r.name })).await;
    if got
        .as_ref()
        .ok()
        .and_then(crate::mux::running_agent)
        .is_some()
    {
        // The dead run did start the agent: it is adoption's or the operator's, and undo
        // never closes anything of a live agent's.
        return None;
    }
    // Only the dead run's own record, not one an earlier agent of the name left.
    if let crate::starts::Read::Found(rec) = crate::starts::read(&host.cfg.data_dir, &r.agent)
        && rec.at >= since
        && since.is_some()
    {
        crate::starts::remove(&host.cfg.data_dir, &r.agent);
    }
    // The pane the attempt named and left at its shell.
    if let Ok(g) = &got {
        let a = &g["agent"];
        if a["name"].as_str() == Some(r.name.as_str())
            && let Some(pane) = a["pane_id"].as_str()
        {
            if pane_of_start(&host.cfg.mux, pane, since).await {
                let _ = herdr_call(&host.cfg.mux, "pane.close", json!({ "pane_id": pane })).await;
            } else {
                left.push(format!(
                    "its pane {pane} is not proved this start's, and stays"
                ));
            }
        }
    }
    let fresh = r.worktree.is_none() && !r.in_place;
    let tree = proven_cutoff_tree(host, r, since, state).await;
    let checkout = host
        .cfg
        .checkouts_now()
        .ok()
        .and_then(|mut c| c.remove(&r.repo));
    if fresh && tree.is_none() {
        left.push("its tree and branch are unproven or held, and stay".to_string());
    }
    if let (true, Some((t, branch)), Some(co)) = (fresh, &tree, &checkout) {
        // The removal below is `--force`: nothing of the tree may live only here (#902, #2960).
        let kept = match git(Path::new(t), &["rev-parse", "HEAD"]).await {
            Ok(head) => crate::sweep::unchanged(Path::new(t), head.trim())
                .await
                .err()
                .map(|why| why.to_string()),
            Err(e) => Some(format!("{e:#}")),
        };
        if let Some(why) = kept {
            left.push(format!(
                "its tree {t} holds uncommitted work, and stays: {why}"
            ));
        } else if r.replaces.is_some() {
            // The tree is the attempt's own scratch, but the branch continues the replaced
            // agent's work: the tree goes, the branch never. No workspace lookup by branch
            // or path: the replaced agent's own tree is on that branch too, and its
            // workspace is live until the handoff succeeds — a forced worktree.remove
            // there would close its panes. The attempt's own window is the label close
            // below, and git removes the proved tree itself.
            if Path::new(t).is_dir() {
                let _lock = crate::treelock::lift(Path::new(t));
                let _ = git(co, &["worktree", "remove", "--force", t]).await;
            }
            crate::treelock::forget_gone(co, Some(t), branch.as_deref().unwrap_or_default());
        } else if let Some(b) = branch {
            if !reclaim(host, co, b, state, id).await {
                left.push(format!(
                    "its branch {b} stays: unpushed commits, a dirty tree, work only the tree holds or an agent inside"
                ));
            }
        } else {
            left.push(format!("its tree {t} is on no branch, and stays"));
        }
    }
    // The window the attempt opened goes wherever it sits. Its label alone may be an earlier
    // life's of the name, so every pane in it must be of this start. Where `reclaim` or the
    // tree removal already took it there is nothing to do; a window the mux refuses as not its
    // own is exactly the one that must stay.
    let label = label_of(r);
    // Real herdr closes workspaces by id only — a label is `workspace_not_found` there, and
    // the window would leak. Where the mux lists workspaces the label resolves to its id
    // first, exactly one match: a close that guesses between two can kill the wrong agent's.
    // The embedded muxes have no `workspace.list`; they resolve a name in the close itself.
    let mut target = Some(label.clone());
    let mut listed = false;
    if let Ok(list) = herdr_call(&host.cfg.mux, "workspace.list", json!({})).await {
        listed = true;
        let hits: Vec<String> = list["workspaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["label"].as_str() == Some(label.as_str()))
            .filter_map(|w| w["workspace_id"].as_str().map(str::to_string))
            .collect();
        if hits.len() > 1 {
            left.push(format!(
                "its window {label:?} is one of {} of that label, and stays",
                hits.len()
            ));
        }
        target = hits.first().filter(|_| hits.len() == 1).cloned();
    }
    if let Some(target) = target {
        let panes = window_panes(&host.cfg.mux, listed, &target).await;
        let ours = match &panes {
            Ok(panes) => {
                let mut all = !panes.is_empty();
                for pane in panes {
                    all = all && pane_of_start(&host.cfg.mux, pane, since).await;
                }
                all
            }
            Err(_) => false,
        };
        let gone = panes
            .as_ref()
            .is_err_and(|e| crate::mux::mux_gone(e, &["workspace_not_found"]));
        if ours {
            let params = json!({ "workspace_id": target });
            let _ = herdr_call(&host.cfg.mux, "workspace.close", params).await;
        } else if !gone {
            left.push(format!(
                "its window {label:?} is not proved this start's, and stays"
            ));
        }
    }
    if left.is_empty() {
        None
    } else {
        Some(format!("; {}", left.join("; ")))
    }
}

/// Proves the tree a failed spawn made may go: nothing in it is uncommitted
/// (`sweep::unchanged`, #902) and no commit of it would be left without a name, as it is on the
/// spawn's branch, or detached where the spawn put it. Its HEAD; `None`: it is gone already.
async fn proven_made(tree: &Path, made: &Made) -> Result<Option<String>> {
    if !tree.exists() {
        return Ok(None);
    }
    // Else git would answer for whatever checkout is around it.
    if !crate::sweep::is_linked(tree) {
        bail!("{} is no linked worktree", tree.display());
    }
    let on = git(tree, &["branch", "--show-current"]).await?;
    let on = on.trim();
    let head = git(tree, &["rev-parse", "HEAD"]).await?.trim().to_string();
    let named = if on.is_empty() {
        made.detached.as_deref() == Some(head.as_str())
    } else {
        made.branch.is_empty() || on == made.branch
    };
    if !named {
        bail!("{} is not as this spawn made it", tree.display());
    }
    crate::sweep::unchanged(tree, &head)
        .await
        .map_err(|why| anyhow::anyhow!("{} stays: {why}", tree.display()))?;
    Ok(Some(head))
}

/// git's removal of the tree a failed spawn made, on the same proof.
async fn remove_made(tree: &Path, made: &Made) -> Result<()> {
    let Some(head) = proven_made(tree, made).await? else {
        return Ok(());
    };
    crate::sweep::remove_tree(tree, &head)
        .await
        .map_err(|why| anyhow::anyhow!("{why}"))
}

async fn undo(host: &Host, r: &SpawnRequested, made: &Made) {
    let sock = &host.cfg.mux;
    if let Some(p) = &made.pane {
        let _ = herdr_call(sock, "pane.close", json!({ "pane_id": p })).await;
    }
    if made.recorded {
        crate::starts::remove(&host.cfg.data_dir, &r.agent);
    }
    if made.fresh {
        // The failed agent never ran, so nothing uses its scratch dir.
        if let Some(d) = crate::tmpdir::dir(&r.agent) {
            crate::tmpdir::remove_logged(&d);
        }
        if let Some(wt) = &made.worktree
            && let Err(e) = retire_in(host, &r.repo, wt, &r.agent, true).await
        {
            // Refused (or no script runnable): the tree may hold work, so it and its branch stay.
            host.retire_refused(&r.agent, &r.repo, r.issue, wt, &e)
                .await;
            return;
        }
        let checkout = host
            .cfg
            .checkouts_now()
            .ok()
            .and_then(|mut c| c.remove(&r.repo))
            .unwrap_or_default();
        // Nobody is asked to remove the tree without the proof: a multiplexer told to remove it
        // by force would take uncommitted work with it. Asked right before.
        let _lock = made
            .worktree
            .as_deref()
            .map(|wt| crate::treelock::lift(Path::new(wt)));
        if let Some(wt) = &made.worktree
            && let Err(why) = proven_made(Path::new(wt), made).await
        {
            host.retire_refused(&r.agent, &r.repo, r.issue, wt, &why)
                .await;
            return;
        }
        // The multiplexer removes the tree it made; when it cannot, git does.
        let removed = match &made.workspace {
            Some(ws) => herdr_call(
                sock,
                "worktree.remove",
                json!({ "workspace_id": ws, "force": true }),
            )
            .await
            .is_ok(),
            None => false,
        };
        if !removed
            && let Some(wt) = &made.worktree
            && let Err(why) = remove_made(Path::new(wt), made).await
        {
            host.retire_refused(&r.agent, &r.repo, r.issue, wt, &why)
                .await;
            return;
        }
        crate::treelock::forget_gone(&checkout, made.worktree.as_deref(), &made.branch);
        if !made.branch.is_empty() {
            let name = format!("refs/heads/{}", made.branch);
            let at = git(&checkout, &["rev-parse", "--verify", "-q", &name]).await;
            match at {
                // Gone already.
                Err(_) => {}
                Ok(at) if made.sha.as_deref() == Some(at.trim()) => {
                    // `-D` still refuses a branch some tree has checked out.
                    let _ = git(&checkout, &["branch", "-D", &made.branch]).await;
                }
                Ok(at) => {
                    let why = match &made.sha {
                        Some(_) => "it is no longer where this spawn made it",
                        None => "where this spawn made it was never noted",
                    };
                    let why =
                        anyhow::anyhow!("branch {} stays at {}: {why}", made.branch, at.trim());
                    let wt = made.worktree.as_deref().unwrap_or_default();
                    host.retire_refused(&r.agent, &r.repo, r.issue, wt, &why)
                        .await;
                }
            }
        }
    } else if let Some(ws) = &made.workspace {
        let _ = herdr_call(sock, "workspace.close", json!({ "workspace_id": ws })).await;
    }
}

fn task_assignment(host: &Host, sp: &Spawn, task: &str, attempt: Option<&str>) -> Envelope<Known> {
    let lead = sp
        .request
        .lead
        .clone()
        .filter(|l| is_agent_id(l))
        .or_else(|| is_agent_id(&sp.by).then(|| sp.by.clone()));
    let mut e = Envelope::new(
        host.actor(),
        task_project(&sp.request.repo),
        Known::TaskAssigned(TaskAssigned {
            expect: sp.request.expect,
            agent: sp.request.agent.clone(),
            lead,
        }),
    )
    .task(task);
    if let Some(attempt) = attempt {
        e = e.re(attempt);
    }
    e
}

async fn write_task_assignment(
    host: &Host,
    sp: &Spawn,
    task: &str,
    attempt: Option<&str>,
) -> Result<()> {
    let e = task_assignment(host, sp, task, attempt);
    host.client.write_exclusive(&e).await?;
    if let Err(err) = host.replica.lock().unwrap().append(&e.into_event()) {
        eprintln!("agent-fleet host: replica append: {err}");
    }
    Ok(())
}

/// Whether a handoff may still move `task` in the hub's authoritative state. A task the old
/// owner released while the replacement spawned is still its work when the orphan names that
/// owner last; the spawn's own task is transferable whenever it is open and unowned.
fn handoff_transferable(s: &State, r: &SpawnRequested, task: &str, by: &str) -> bool {
    if r.replaces.is_none() {
        return false;
    }
    let Some(t) = s.tasks.get(task) else {
        return false;
    };
    if t.state().is_terminal() {
        return false;
    }
    let proof = (by == format!("host:{}", r.host))
        .then(|| s.current_handoff_target_of_request(r))
        .flatten();
    match t.owner() {
        Some(owner) => proof.is_some_and(|(_, target)| owner == target.request.agent),
        None => match proof {
            Some((_, target)) => {
                let (old, since) = (&target.request.agent, target.since);
                t.orphaned_during(old, since)
                    // Same rule as `handoff_moves`: the spawn's own task is not this handoff's
                    // when it is an earlier incarnation's orphan, inside the skew window or not.
                    || (spawn_task(r).as_deref() == Some(task)
                        && !(t.owner_or_last_owner() == Some(old.as_str())
                            && !t.orphaned_during(old, since)))
            }
            None => spawn_task(r).as_deref() == Some(task),
        },
    }
}

/// `task.assigned` for the spawned agent's task. A handoff takeover can name an attempt the
/// old owner has since replaced; on that conflict, re-read the hub and retry once against the
/// attempt it actually has. Other assignment refusals are
/// returned to the caller: the agent already has its brief, but a handoff must not report a
/// transfer that did not happen.
async fn assign_task(host: &Host, sp: &Spawn, task: &str, attempt: Option<&str>) -> Result<()> {
    let first = match write_task_assignment(host, sp, task, attempt).await {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };
    if first
        .downcast_ref::<Refused>()
        .is_none_or(|r| r.status != reqwest::StatusCode::CONFLICT)
    {
        return Err(first);
    }
    let fresh = match host.client.state().await {
        Ok(s) => s,
        Err(err) => {
            return Err(anyhow!(
                "task.assigned for {task} refused ({first:#}); the authoritative state could not be read: {err:#}"
            ));
        }
    };
    let Some(old) = sp
        .request
        .replaces
        .as_deref()
        .map(|x| fresh.replaced_agent(x))
    else {
        return Err(first);
    };
    // Taken over already, or finished since the view: either way nothing is left to move.
    if fresh.owner_of(task) == Some(sp.request.agent.as_str())
        || fresh
            .tasks
            .get(task)
            .is_some_and(|t| t.state().is_terminal())
    {
        return Ok(());
    }
    if !handoff_transferable(&fresh, &sp.request, task, &host.actor().id) {
        // The spawn's own task, claimed by a third party meanwhile, was never the replaced
        // agent's: warn, and let the replaced pane close.
        if spawn_task(&sp.request).as_deref() == Some(task)
            && fresh.owner_of(task).is_some_and(|o| o != old)
        {
            eprintln!("agent-fleet host: {task} was claimed by another agent; not moved");
            return Ok(());
        }
        return Err(anyhow!(
            "task.assigned for {task} refused ({first:#}); {task} is no longer {old}'s open work"
        ));
    }
    let fresh_attempt = fresh
        .tasks
        .get(task)
        .and_then(|t| t.attempt().map(str::to_string));
    if fresh_attempt.as_deref() == attempt {
        return Err(first);
    }
    write_task_assignment(host, sp, task, fresh_attempt.as_deref())
        .await
        .map_err(|err| anyhow!("task.assigned for {task} retry failed: {err:#}"))
}

/// The replaced agent's pane and workspace close once the new agent has its brief; its
/// worktree is the new agent's now — never removed. The pane is the one its own spawn result
/// named: never a short name, which a later agent may already have taken (#640). Returns false
/// only when the pane verifiably stays open as the replaced agent's — a pane another agent
/// took is not a failed close, there is nothing of the replaced agent left in it. `old_closed`
/// turns true on the `agent.down` of that pane.
async fn close_replaced(host: &Host, old: &Spawn, live: Option<&str>) -> bool {
    let sock = &host.cfg.mux;
    let agent = &old.request.agent;
    let Some(pane) = live.or_else(|| old.result().and_then(|r| r.pane.as_deref())) else {
        eprintln!("agent-fleet host: the replaced agent {agent} has no pane in its spawn result");
        return false;
    };
    // The pane id is also the `agent.get` target, so a name reuse cannot point the close at a
    // newcomer. The workspace id is not in the spawn result; herdr still knows it by pane.
    // Only a positive name match closes (the rule `retire::close_leftover` follows): herdr
    // reuses pane ids, so an unreadable pane, or one naming no agent, may be a newcomer's.
    let workspace = match herdr_call(sock, "agent.get", json!({ "target": pane })).await {
        Ok(info) => match info["agent"]["name"].as_str() {
            Some(n) if goes_by(agent, n) => {
                info["agent"]["workspace_id"].as_str().map(str::to_string)
            }
            other => {
                let holds = other.unwrap_or("no agent");
                eprintln!("agent-fleet host: pane {pane} holds {holds} now, not {agent}");
                return true;
            }
        },
        // Gone, or not an agent's pane: nothing of the replaced agent is left to close.
        Err(e)
            if crate::mux::mux_gone(
                &e,
                &["pane_not_found", "terminal_not_found", "agent_not_found"],
            ) =>
        {
            eprintln!("agent-fleet host: the replaced agent {agent} at {pane}: {e:#}");
            return true;
        }
        // Unknown: the pane may still be the replaced agent's, but closing it blind may not be.
        Err(e) => {
            eprintln!("agent-fleet host: the replaced agent {agent} at {pane}: {e:#}");
            return false;
        }
    };
    // A `*_not_found` answer means the close already landed — herdr removes a workspace when
    // its last pane goes (#699: that is what the false "close it by hand" reports were), so
    // these count the pane closed instead of retrying what can never land. Only the call's
    // own gone codes count: another refusal is a real failure.
    let mut closed = match herdr_call(sock, "pane.close", json!({ "pane_id": pane })).await {
        Ok(_) => true,
        Err(e) if crate::mux::mux_gone(&e, &["pane_not_found", "terminal_not_found"]) => true,
        Err(e) => {
            eprintln!("agent-fleet host: close replaced pane {pane} of {agent}: {e:#}");
            false
        }
    };
    // #3075: the workspace of an agent somebody started by hand is theirs, and may hold other panes.
    if let Some(ws) = workspace.filter(|_| !old.adopted) {
        match herdr_call(sock, "workspace.close", json!({ "workspace_id": ws })).await {
            // A closed — or already gone — workspace took its panes with it, so even a pane
            // that refused its own close is gone. herdr's and tmux's do that: Orca's
            // `workspace.close` is a no-op and counts nothing (#700). A real workspace
            // error leaves an empty tab at worst: the pane is what `old_closed` tracks.
            Ok(_) if sock.workspace_close_closes_panes() => closed = true,
            Ok(_) => {}
            Err(e) if crate::mux::mux_gone(&e, &["workspace_not_found"]) => closed = true,
            Err(e) => {
                eprintln!("agent-fleet host: close replaced workspace {ws} of {agent}: {e:#}")
            }
        }
    }
    closed
}

/// Answers request `id` with a failed `spawn.result`, unless its attempt state is cooling or
/// terminal. The first attempt rings `SPAWN-FAILED <name>: <error>` to whoever asked
/// and to the agent's lead (once each): a `--no-wait` requester is not watching. A recipient
/// outside the fleet tree is never rung on the fleet's own initiative — the coordinator hears
/// (`State::outcome_recipient`). A retry does not ring again.
async fn reject(host: &Host, id: &str, sp: &Spawn, error: &str, s: &State) {
    let writing = {
        let mut rejects = host.rejects.lock().unwrap();
        rejects.writing_or_begin(id, error, Utc::now())
    };
    let Some((event, error)) = writing else {
        return;
    };
    let ring = host.reject_rings.lock().unwrap().insert(id.to_string());
    let mv = write_reject(host, id, sp, &error, s, ring, &event).await;
    let refused = match &mv {
        RejectMove::Refused { why, .. } => Some(why.clone()),
        _ => None,
    };
    let (finished, capped) = {
        let mut rejects = host.rejects.lock().unwrap();
        let finished = rejects.finish(id, mv);
        (finished, rejects.capped(id))
    };
    if !finished {
        eprintln!("agent-fleet host: spawn {id}: reject answer finished with no recorded attempt");
    } else if let Some(why) = refused {
        eprintln!(
            "agent-fleet host: spawn {id}: the hub refused its reject answer permanently: {why}"
        );
    } else if capped {
        eprintln!(
            "agent-fleet host: spawn {id}: reject answer never folded after {REJECT_RETRY_MAX} attempts; giving up"
        );
    }
}

/// Writes one failed answer and, when `ring` is true, its notices. The returned move records
/// how the answer's own publish ended.
async fn write_reject(
    host: &Host,
    id: &str,
    sp: &Spawn,
    error: &str,
    s: &State,
    ring: bool,
    event: &str,
) -> RejectMove {
    let r = &sp.request;
    // A tree the spawn's undo could not remove stays the fleet's to retire (#196): named only
    // when the spawn marker proves this attempt made it (never a given or in-place tree) and
    // no up agent works inside. Phase 1 (#1012) made every reader take it.
    // `sp` may be the snapshot from before this process's own start was written.
    let since = sp.start().map(|x| x.at).or_else(|| {
        let view = host.view().ok()?;
        view.state.spawns.get(id)?.start().map(|x| x.at)
    });
    let left = proven_cutoff_tree(host, r, since, s).await.map(|(t, _)| t);
    let mut answer = host
        .presence(Known::SpawnResult(SpawnResult {
            branch: None,
            agent: r.agent.clone(),
            ok: false,
            pane: None,
            worktree: left,
            error: Some(error.to_string()),
            model: None,
        }))
        .re(id);
    answer.id = event.to_string();
    let event = event.to_string();
    let outcome = host.publish_outcome(answer).await;
    let mv = match outcome {
        crate::host::PublishOutcome::Written { .. } => RejectMove::Written { event },
        crate::host::PublishOutcome::Unwritten(_) => RejectMove::Unwritten { event },
        crate::host::PublishOutcome::Refused(why) => RejectMove::Refused { event, why },
    };
    if ring {
        for (to, rerouted) in s.reject_recipients(r.lead.as_deref(), &sp.by, &r.agent, Utc::now()) {
            host.publish(host.presence(Known::MsgSent(MsgSent {
                to,
                kind: "SPAWN-FAILED".into(),
                reference: r.name.clone(),
                text: if rerouted {
                    format!("{error} {}", crate::state::REROUTED)
                } else {
                    error.to_string()
                },
                closes: Vec::new(),
                group: None,
                answer_by: None,
            })))
            .await;
        }
    }
    mv
}

/// The unanswered spawns of this host and session whose agent is up, which `select` passes
/// over: one an earlier run started (its answer was lost), and one no run recorded a start of,
/// which is otherwise nobody's for ever (#2437). One this process ran (`seen`, or started by
/// `run`) may still have its start and answer unfolded, or lost: it is taken only once older
/// than `REQUEST_MAX_AGE`. `serve` awaits each spawn it runs, so none is then on its way.
fn adoptable(
    state: &State,
    host: &str,
    session: &str,
    run: &str,
    seen: &HashSet<String>,
    now: DateTime<Utc>,
) -> Vec<String> {
    state
        .spawns
        .iter()
        .filter(|(id, sp)| {
            let own = seen.contains(*id) || sp.start().is_some_and(|started| started.run == run);
            let since = sp.start().map_or(sp.since, |started| started.at);
            sp.request.host == host
                && sp.request.session == session
                && sp.result().is_none()
                && (!own || now - since > REQUEST_MAX_AGE)
                && state.agents.contains_key(&sp.request.agent)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// Whether the spawn marker of the tree at `path` names `agent` and was written since `since`:
/// the mark of the start that began then, not of an earlier agent of the same name.
fn marked_since(path: &str, agent: &str, since: DateTime<Utc>) -> bool {
    crate::scan::marked_agent(path).as_deref() == Some(agent)
        // A tree the agent made itself is not its spawn's (#1830).
        && !crate::born::by_command(path)
        && crate::scan::worktree_gitdir(path)
            .and_then(|gd| std::fs::metadata(gd.join(crate::scan::SPAWN_MARK)).ok())
            .and_then(|m| m.modified().ok())
            // A file's time is coarser than the clock that stamped the start.
            .is_some_and(|at| DateTime::<Utc>::from(at) >= since - chrono::Duration::seconds(1))
}

/// The trees of a `git worktree list --porcelain` that the start at `since` marked for `agent`,
/// each with the branch it is on. One is the proof of a start's own tree; two prove nothing.
fn marked_trees(list: &str, agent: &str, since: DateTime<Utc>) -> Vec<(String, Option<String>)> {
    crate::scan::parse_worktrees(list)
        .into_iter()
        .map(|(path, _, branch)| (crate::scan::real(&path), branch))
        .filter(|(path, _)| marked_since(path, agent, since))
        .collect()
}

/// The tree an up agent's lost spawn result should name: the tree the request itself names, or,
/// for a fresh spawn, the one tree this start marked (its branch may be `<branch>-N`, #1155),
/// else the one git still holds on the request's branch. Never the pane's current cwd: the
/// agent may have moved after the spawn.
async fn adopted_worktree(host: &Host, r: &SpawnRequested, since: DateTime<Utc>) -> Option<String> {
    if let Some(w) = &r.worktree {
        return Some(crate::scan::real(w));
    }
    let checkout = host.cfg.checkouts_now().ok()?.remove(&r.repo)?;
    if r.in_place {
        return Some(crate::scan::real(&checkout.to_string_lossy()));
    }
    let list = git(&checkout, &["worktree", "list", "--porcelain"])
        .await
        .ok()?;
    match marked_trees(&list, &r.agent, since).as_slice() {
        [(path, _)] => Some(path.clone()),
        [] => crate::scan::parse_worktrees(&list)
            .into_iter()
            .find(|(_, _, branch)| branch.as_deref() == Some(r.branch.as_str()))
            .map(|(path, ..)| crate::scan::real(&path)),
        _ => None,
    }
}

/// The branch an adopted answer names: the one a fresh spawn's tree is on, when not the
/// requested one. `None` when the tree cannot be read or is detached, and for a tree the spawn
/// was given (a handed, borrowed or in-place one), whose branch it did not pick.
async fn adopted_branch(r: &SpawnRequested, tree: &str) -> Option<String> {
    if r.worktree.is_some() || r.in_place {
        return None;
    }
    let head = git(Path::new(tree), &["symbolic-ref", "-q", "--short", "HEAD"])
        .await
        .ok()?;
    Some(head.trim().to_string()).filter(|b| !b.is_empty() && *b != r.branch)
}

/// The pane the request's agent is up in, from herdr's own record: the replica may still name
/// a pane that died while the host was down.
async fn adopted_pane(host: &Host, r: &SpawnRequested) -> Option<String> {
    let got = herdr_call(&host.cfg.mux, "agent.get", json!({ "target": r.name }))
        .await
        .ok()?;
    let agent = crate::mux::running_agent(&got)?;
    if agent["name"].as_str().is_some_and(|n| n != r.name) {
        return None;
    }
    agent["pane_id"].as_str().map(str::to_string)
}

/// What a host that was restarted can still ask of a first message: the program's report of a
/// prompt, or the line in its session file. The folder is the profile's or the usual one, not what
/// the pane's shell named, so no proof here says nothing: nothing is closed for it.
async fn turn_left_proof(host: &Host, r: &SpawnRequested, since: DateTime<Utc>) -> bool {
    let checkout = host
        .cfg
        .checkouts_now()
        .ok()
        .and_then(|mut c| c.remove(&r.repo));
    let Some(Ok((_, prof))) = checkout.map(|c| host_profile(&c, host.cfg.config_dir.as_deref(), r))
    else {
        return false;
    };
    if crate::program::start::first_message(&prof.kind).is_none() {
        return false;
    }
    if host.reported_prompt(&r.agent, &prof.kind, since) {
        return true;
    }
    let (Some(tree), Some(scratch)) = (
        adopted_worktree(host, r, since).await,
        crate::tmpdir::dir(&r.agent),
    ) else {
        return false;
    };
    // A test reads nothing of the machine's home.
    let home = if cfg!(test) {
        crate::tmpdir::base()
    } else {
        crate::tmpdir::home()
    };
    let file = crate::lean::reminder::brief_path(&scratch);
    home.and_then(|home| session_watch(&prof, |_| None, &home, &tree, &file))
        .is_some_and(|w| w.shows(since))
}

/// Answers a started spawn whose pane is already up. The pane alone proves nothing: a host that
/// died between `agent.start` and the brief left an agent at an empty prompt, so adoption also
/// needs the agent seen `working` since the start. What cannot be proved within
/// `REQUEST_MAX_AGE` of the start is answered failed once, and no agent is touched.
async fn adopt_started(host: &Host, id: &str, sp: &Spawn, state: &State, events: &[Event]) -> bool {
    let r = &sp.request;
    if host.adopt_refused.lock().unwrap().contains(id) || host.rejects.lock().unwrap().contains(id)
    {
        return false;
    }
    let start = sp.start();
    let since = start.map_or(sp.since, |s| s.at);
    let over = Utc::now() - since > REQUEST_MAX_AGE;
    let unproven = |missing: &str| match start {
        Some(_) => {
            "the start was never answered: the agent is up, but its brief, pane or worktree is \
             unproven"
                .into()
        }
        None => format!("no host recorded a start of this request: {missing}"),
    };
    // A later request for the same name is the one that agent answers to.
    let later = start.is_none()
        && state
            .spawns
            .values()
            .any(|x| x.request.agent == r.agent && x.since > sp.since);
    let proof = if later {
        Err("a later request names this agent")
    } else if !reached_working(events, &r.agent, since) && !turn_left_proof(host, r, since).await {
        Err("the agent was not seen working since the request")
    } else {
        let pane = match start {
            Some(_) => adopted_pane(host, r)
                .await
                .ok_or("the multiplexer shows no agent of that name"),
            None => {
                let up = state.agents.get(&r.agent);
                let up = up.map(|a| (a.life.as_str(), a.pane.as_deref()));
                crate::mux::proven_pane(&host.cfg.mux, &r.name, r.worktree.as_deref(), since, up)
                    .await
            }
        };
        match pane {
            Ok(pane) => adopted_worktree(host, r, since)
                .await
                .map(|w| (pane, w))
                .ok_or("no tree of this request is found"),
            Err(e) => Err(e),
        }
    };
    let (pane, worktree) = match proof {
        Ok(p) => p,
        Err(missing) => {
            if over {
                let mut why = unproven(missing);
                if start.is_some() && trust_missing(host, r).is_some() {
                    why = format!("{CLAUDE_TRUST_CAUSE}. {why}");
                }
                eprintln!("agent-fleet host: spawn {id}: {why}");
                reject(host, id, sp, &why, state).await;
            }
            return false;
        }
    };
    // The fold refuses a success for a tree a retire owns (#505): wait for that retire to end,
    // never send it every tick, and never undo a live agent.
    if crate::state::retire_owns_landed(&state.retiring, r, Some(&worktree)) {
        let waited = {
            let mut waits = host.adopt_waits.lock().unwrap();
            let first = *waits.entry(id.to_string()).or_insert_with(|| {
                eprintln!(
                    "agent-fleet host: spawn {id}: not answered while a retire owns its tree"
                );
                Utc::now()
            });
            Utc::now() - first
        };
        if waited > REQUEST_MAX_AGE {
            reject(host, id, sp, "a retire still owns the tree", state).await;
        }
        return false;
    }
    // Held to the end of the follow-up: it is never retried, so a drain waits for it.
    let Some(_busy) = host.busy_guard(format!("adopt {id}")) else {
        return false;
    };
    let branch = adopted_branch(r, &worktree).await;
    let e = host
        .presence(Known::SpawnResult(SpawnResult {
            branch,
            agent: host.agent_id(crate::agent_id::short(&r.agent)),
            ok: true,
            pane: Some(pane),
            worktree: Some(worktree),
            error: None,
            model: None,
        }))
        .re(id);
    // Never spooled: a success the hub has not taken must not move tasks or close an agent.
    if let Err(err) = host.client.write_unspooled(&e).await {
        eprintln!("agent-fleet host: spawn {id}: adoption not written: {err:#}");
        // A definitive refusal never changes on a retry: stop offering this spawn (#755).
        if let Some(refused) = err.downcast_ref::<crate::client::Refused>() {
            host.adopt_refused.lock().unwrap().insert(id.to_string());
            let why = crate::cmdline::without_quoted(&refused.message);
            let why = format!("the hub refused the adoption: {why}");
            reject(host, id, sp, &why, state).await;
        }
        return false;
    }
    if let Err(err) = host.replica.lock().unwrap().append(&e.into_event()) {
        eprintln!("agent-fleet host: replica append: {err}");
    }
    let landed = success_refused(host, id);
    if landed == Some(true) {
        if over {
            reject(host, id, sp, "the adoption did not take", state).await;
        }
        return false;
    }
    finish_up(host, sp, landed == Some(false)).await;
    true
}

/// Starts one spawn this process runs (#503). The batch came from one snapshot and runs
/// serially, so the request is read from the log again first (#536): answered meanwhile —
/// a retire's stale-claim resolution among them — it is left alone; claimed by another run's
/// `spawn.started`, or its agent up, the same; past its 15 minutes it is answered `expired`,
/// never run. Then the busy guard is taken, `spawn.started` written while holding it, and the
/// spawn runs only once the start is recorded, so a drain that begins meanwhile waits for it
/// and never strands a start. A start that is not recorded runs nothing, and is removed from
/// `seen` so the next scan tries it again.
async fn start_and_run(
    host: &Host,
    id: &str,
    sp: &Spawn,
    state: &State,
    run: &str,
    seen: &mut HashSet<String>,
    open: &mut BTreeMap<String, OpenStart>,
) {
    match host.view() {
        Ok(v) => match v.state.spawns.get(id) {
            Some(fresh) => {
                if fresh.result().is_some() || v.state.agents.contains_key(&fresh.request.agent) {
                    return;
                }
                if fresh.start().is_some() {
                    // Another run started it: the next scan takes it as `lost`.
                    seen.remove(id);
                    return;
                }
                if Utc::now() - fresh.since > REQUEST_MAX_AGE {
                    reject(host, id, fresh, SPAWN_EXPIRED, &v.state).await;
                    return;
                }
            }
            None => {
                seen.remove(id);
                return;
            }
        },
        Err(e) => {
            eprintln!("agent-fleet host: spawn {id}: no view of the log: {e:#}");
            seen.remove(id);
            return;
        }
    }
    // With tmux's server a unit of its own (#1901), nothing starts until that one has it. While
    // it is on its way the request stays as it is, with no start written and nothing tried, until
    // the server answers or the request is too old; a unit that is down is said.
    match host.cfg.mux.server_away().await {
        None => host.awaits_server.store(false, Ordering::Relaxed),
        Some((name, Away::OnItsWay)) => {
            if !host.awaits_server.swap(true, Ordering::Relaxed) {
                eprintln!("agent-fleet host: spawn {id}: waits for {name} to have its server");
            }
            seen.remove(id);
            return;
        }
        Some((name, Away::Down)) => {
            let why = crate::service_unit::words(&name, Away::Down);
            reject(host, id, sp, &why, state).await;
            return;
        }
    }
    // A restart that began meanwhile takes no new spawn: the new process runs it.
    let Some(busy) = host.busy_guard(format!("spawn of {}", sp.request.agent)) else {
        return;
    };
    let started = Known::SpawnStarted(SpawnStarted {
        agent: sp.request.agent.clone(),
        run: run.to_string(),
    });
    if host.publish(host.presence(started).re(id)).await {
        execute(host, id, sp, state, busy, open).await;
    } else {
        seen.remove(id);
        eprintln!("agent-fleet host: spawn {id}: start not recorded, retrying");
    }
}

/// Executes one `spawn.requested` and answers it with `spawn.result`.
/// `_busy` is the caller's guard: it was taken before `spawn.started` was written, so a restart
/// that begins meanwhile waits for this spawn and never strands its start (#503).
pub async fn execute(
    host: &Host,
    id: &str,
    sp: &Spawn,
    state: &State,
    _busy: Busy<'_>,
    open: &mut BTreeMap<String, OpenStart>,
) {
    let r = &sp.request;
    // Nothing launches on a tree a retire owns, read from the log now, not from `state`, the
    // snapshot this request was taken from (#505). No view of the log launches nothing either.
    match host.view() {
        Ok(v) if retire_owns_real(&v.state, r) => {
            reject(host, id, sp, "a retire owns the tree", state).await;
            return;
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("agent-fleet host: spawn {id}: no view of the log: {e:#}");
            reject(host, id, sp, &format!("no view of the log: {e:#}"), state).await;
            return;
        }
    }
    // A replacement is not started where its predecessor could not be ended (#2506): refused
    // now it costs nothing, and the handoff can be asked again.
    if let Some(pane) = replaced_pane(host, state, r)
        && let Some(old) = r.replaces.as_deref().map(|x| state.replaced_agent(x))
    {
        match crate::ended::in_the_way(&host.cfg.mux, pane).await {
            Ok(held) => {
                let mut noted = host.noted.lock().unwrap();
                match held {
                    Some(held) => noted.insert(old.to_string(), held),
                    None => noted.remove(old),
                };
            }
            // Records nobody can read hold only a name that goes over: two would lead.
            Err(no) if matches!(no, NotProved::Stands(_)) || name_goes_over(state, r) => {
                let why = format!("the agent it replaces could not be ended: {:#}", no.why());
                reject(host, id, sp, &why, state).await;
                return;
            }
            Err(_) => {}
        }
    }
    // The one rule for every start of the root: none while it sits in a chat or is on its way.
    if r.level == Some(Level::RootCoordinator) {
        let why = match crate::seat::may_start_coordinator(&host.cfg.data_dir) {
            crate::seat::MayStart::Yes => None,
            crate::seat::MayStart::No => Some(crate::seat::MOVED.to_string()),
            crate::seat::MayStart::Unreadable(why) => Some(why),
            crate::seat::MayStart::Unproved(why) => {
                // Nobody may be there to start another: the standing leads hear it, too.
                for to in crate::rotate::failure_recipients(state, true) {
                    let text = format!("spawn of the coordinator refused: {why}");
                    if !host
                        .tell_ref(to, "BLOCKED", "coordinator-unproved", text)
                        .await
                    {
                        eprintln!("agent-fleet host: spawn {id}: the leads were not told");
                    }
                }
                Some(why)
            }
        };
        if let Some(why) = why {
            reject(host, id, sp, &why, state).await;
            return;
        }
    }
    // A forced handover (#2506) is asked again right before the replacement starts: since the
    // request, a person may have spoken or the old lead begun to work.
    if let Some(old) = r.replaces.as_deref().map(|x| state.replaced_agent(x))
        && let Some(why) = host.forced_refused(id, old).await
    {
        let why = format!("the forced handover no longer holds: {why}");
        reject(host, id, sp, &why, state).await;
        return;
    }
    let mut made = Made::default();
    match run_spawn(host, id, r, &mut made, state).await {
        Ok(mut done) => match done.open.take() {
            Some(proving) => {
                host.hold_briefing(&proving.pane);
                let start = OpenStart {
                    state: pane::LeftOpen::Quiet,
                    sp: sp.clone(),
                    made,
                    done,
                    proving,
                };
                open.insert(id.to_string(), start);
            }
            None => answer_up(host, id, sp, &done, &made, state).await,
        },
        Err(err) => {
            undo(host, r, &made).await;
            reject(host, id, sp, &tail(&format!("{err:#}")), state).await;
        }
    }
}

/// Answers a start whose agent took its brief.
async fn answer_up(host: &Host, id: &str, sp: &Spawn, done: &Done, made: &Made, state: &State) {
    let r = &sp.request;
    let result = || {
        host.presence(Known::SpawnResult(SpawnResult {
            branch: done.branch.clone(),
            agent: host.agent_id(crate::agent_id::short(&r.agent)),
            ok: true,
            pane: Some(done.pane.clone()),
            worktree: Some(done.worktree.clone()),
            error: None,
            model: None,
        }))
        .re(id)
    };
    // The success counts once the fold has it. A retire that claimed the tree while this
    // spawn ran refuses it (#505): it is sent again once that retire has ended, else the
    // spawn is undone and answered failed, and the old agent, its tasks and the role stay.
    host.publish(result()).await;
    if success_refused(host, id) == Some(true)
        && host.view().is_ok_and(|v| !retire_owns_real(&v.state, r))
    {
        host.publish(result()).await;
    }
    let landed = match success_refused(host, id) {
        Some(false) => true,
        Some(true) => {
            undo(host, r, made).await;
            reject(host, id, sp, "a retire owns the tree", state).await;
            return;
        }
        // Unverified: only work the hub itself proves may move; the old one is not closed.
        None => false,
    };
    finish_up(host, sp, landed).await;
    if let Some(why) = &done.unguarded {
        say_unguarded(host, sp, why).await;
    }
}

/// Whether the turn of an open start's first message began.
async fn open_turn(host: &Host, o: &OpenStart) -> bool {
    let (r, p) = (&o.sp.request, &o.proving);
    declared_role(host, &r.agent, p.since).await
        || pane::turn_began(host, r, &p.kind, p.since, p.session.as_ref()).await
}

async fn open_look(host: &Host, o: &OpenStart, now: DateTime<Utc>) -> Option<pane::Look> {
    use pane::Look;
    let p = &o.proving;
    if open_turn(host, o).await {
        return Some(Look::TurnBegan);
    }
    let sock = &host.cfg.mux;
    let bare = at_bare_shell(sock, &p.pane).await == Some(true);
    let info = herdr_call(sock, "pane.process_info", json!({ "pane_id": p.pane })).await;
    let gone = bare
        || info
            .as_ref()
            .is_err_and(|e| crate::mux::mux_gone(e, &["pane_not_found", "terminal_not_found"]));
    let screen = crate::pane_shell::screen_text(sock, &p.pane).await;
    let over = now - p.since >= pane::GIVE_UP_AFTER;
    let end = match &screen {
        _ if gone => Some(Look::Gone),
        // A pane that cannot be asked about is not closed.
        Err(_) if over => return Some(unanswered(host, o).await),
        Ok(_) if over && info.is_err() => return Some(unanswered(host, o).await),
        Ok(screen) => blocking_screen(Some(&p.kind), screen)
            .map(Look::Dialog)
            .or(over.then_some(Look::TimeUp)),
        Err(_) => None,
    };
    match end {
        // What follows closes the pane: asked once more.
        Some(_) if open_turn(host, o).await => Some(Look::TurnBegan),
        Some(end) => Some(end),
        None => (o.state == pane::LeftOpen::Quiet && now - p.since >= pane::SAY_AFTER)
            .then_some(Look::SayTime),
    }
}

/// The last word on a start whose time is up and whose pane cannot be asked about: the proofs
/// that need no multiplexer.
async fn unanswered(host: &Host, o: &OpenStart) -> pane::Look {
    let (r, p) = (&o.sp.request, &o.proving);
    let proven = declared_role(host, &r.agent, p.since).await
        || host.reported_prompt(&r.agent, &p.kind, p.since)
        || p.session.as_ref().is_some_and(|s| s.shows(p.since));
    if proven {
        pane::Look::TurnBegan
    } else {
        pane::Look::NoAnswer
    }
}

/// One look at every start left open, all at once and each within `OPEN_LOOK_CAP`, so none holds
/// the others or the host's pass.
async fn look_at_open(
    host: &Host,
    state: &State,
    open: &mut BTreeMap<String, OpenStart>,
    now: DateTime<Utc>,
) {
    // Answered by somebody else: nothing is left to do for it, and nothing of it is touched.
    open.retain(|id, o| {
        let waits = state.spawns.get(id).is_some_and(|s| s.result().is_none());
        if !waits {
            host.release_briefing(&o.proving.pane);
        }
        waits
    });
    let looks = futures_util::future::join_all(open.iter().map(|(id, o)| async move {
        let look = match tokio::time::timeout(OPEN_LOOK_CAP, open_look(host, o, now)).await {
            Ok(look) => look,
            // Before the time is up a look that did not end says nothing.
            Err(_) if now - o.proving.since >= pane::GIVE_UP_AFTER => {
                Some(unanswered(host, o).await)
            }
            Err(_) => None,
        };
        (id.clone(), look)
    }))
    .await;
    for (id, look) in looks {
        let Some(next) = look.and_then(|l| open.get(&id)?.state.next(l)) else {
            continue;
        };
        if next == pane::LeftOpen::Said {
            if let Some(o) = open.get_mut(&id) {
                o.state = next;
                say_not_known(host, &id, o).await;
            }
            continue;
        }
        // An end is never retried, so a drain waits for it (as in `adopt_started`). Where one has
        // begun the start is left as it is: the next process adopts it.
        let Some(_busy) = host.busy_guard(format!("open start {id}")) else {
            continue;
        };
        let Some(o) = open.remove(&id) else { continue };
        host.release_briefing(&o.proving.pane);
        end_open(host, &id, o, next, state).await;
    }
}

const OPEN_LOOK_CAP: Duration = Duration::from_secs(10);

async fn end_open(host: &Host, id: &str, o: OpenStart, end: pane::LeftOpen, state: &State) {
    use pane::LeftOpen;
    let trust = match o.proving.asked {
        true => format!("{CLAUDE_TRUST_CAUSE}. "),
        false => String::new(),
    };
    let why = match end {
        LeftOpen::Taken => return answer_up(host, id, &o.sp, &o.done, &o.made, state).await,
        LeftOpen::Ended(None) => format!("{trust}{NO_TURN_SEEN}. {LOOK}"),
        LeftOpen::Ended(Some(cause)) => format!("{cause}. {LOOK}"),
        LeftOpen::GivenUp => format!(
            "{trust}no turn of it was seen in {} minutes and its pane was closed. {LOOK}",
            pane::GIVE_UP_AFTER.num_minutes()
        ),
        // Nothing is closed or undone for a pane nobody could look at.
        LeftOpen::Unseen => {
            let why = format!(
                "{trust}no turn of it was seen and its pane could not be looked at, so nothing \
                 was closed. Look at the pane, and close it, before you give the task out again."
            );
            return reject(host, id, &o.sp, &why, state).await;
        }
        LeftOpen::Quiet | LeftOpen::Said => return,
    };
    let screen = screen_tail(&host.cfg.mux, &o.proving.pane).await;
    let screen = without_brief(&screen, &o.proving.brief);
    let why = format!("{why}; the pane's last lines:\n{}", screen.trim_end());
    undo(host, &o.sp.request, &o.made).await;
    reject(host, id, &o.sp, &tail(&why), state).await;
}

async fn say_not_known(host: &Host, id: &str, o: &OpenStart) {
    let r = &o.sp.request;
    let trust = trust_missing(host, r);
    let to = match (is_agent_id(&o.sp.by), &r.lead) {
        (true, _) => Some(o.sp.by.clone()),
        (false, lead) => lead.clone(),
    };
    // A person is needed: then somebody hears it in any case.
    let to = to.or_else(|| {
        let root = || Some(host.view().ok()?.state.coordinator()?.to_string());
        trust.as_ref().and_then(|_| root())
    });
    let Some(to) = to else { return };
    let by = (o.proving.since + pane::GIVE_UP_AFTER).format("%H:%MZ");
    let wait = format!(
        "Do not start this task again, under this name or another, until the answer comes: by {by} \
         at the latest."
    );
    // `BLOCKED` rings; an `INFO` of a host is kept off the doorbell (`Msg::silent`).
    let (kind, text) = match trust {
        Some((checkout, command)) => {
            let missing = crate::lean::trust_sentence(&r.repo, &checkout, &command);
            let text = format!(
                "not known yet whether {} began: most likely it stands at Claude Code's first \
                 screens and \
                 its pane stays open. {missing} Only the person can do that: pass it on to them \
                 and wait for the start's answer. {wait}",
                r.agent
            );
            ("BLOCKED", text)
        }
        None => {
            let text = format!(
                "not known yet whether {} began: no turn of it has been seen. Its pane stays \
                 open. {wait}",
                r.agent
            );
            ("INFO", text)
        }
    };
    if !host.tell_ref(to, kind, id, text).await {
        eprintln!("agent-fleet host: spawn {id}: nobody was told that its start is not known");
    }
}

/// The pane of the agent `r` replaces, where a session of it may be moved out of it.
fn replaced_pane<'a>(host: &Host, state: &'a State, r: &SpawnRequested) -> Option<&'a str> {
    let old = state.replaced_agent(r.replaces.as_deref()?);
    let here = r.session == host.cfg.session;
    host.movable_pane(state.agents.get(old).filter(|_| here)?)
}

/// How long a handoff waits for a session the program moved out of the old pane to end its turn.
const MOVED_TURN: Duration = Duration::from_secs(60);

// A test whose old session never ends shortens the wait, as `SHORT_DOWN_POLL` does.
#[cfg(test)]
thread_local!(pub(crate) static SHORT_MOVED_TURN: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) });
fn moved_turn() -> Duration {
    #[cfg(test)]
    if let Some(short) = SHORT_MOVED_TURN.get() {
        return short;
    }
    MOVED_TURN
}

/// What a handoff's report says when the old agent's pane was left up: [`crate::ended`] could
/// not prove that nothing of it runs on.
fn may_run_on(why: &str) -> String {
    format!(
        " The old agent's pane was left open: a session of it may run on outside it, and would \
         go on beside the replacement ({why}). See `claude agents`, end the session with `claude \
         stop <id>`; the host then closes the pane itself."
    )
}

/// Why the pane of `old` is not to be closed for what may stand in its prompt line (#3075, #3085).
/// An agent in a turn or with a shell in the background is no reason: it handed itself over. One
/// the log has as down may still sit in its pane, by a program not known. A program whose prompt
/// line the fleet cannot read at all keeps only a pane somebody opened by hand: the fleet's own
/// would never close.
async fn unsent(host: &Host, state: &State, old: &Spawn) -> Option<&'static str> {
    let why = held_later(host, state, old, false).await;
    why.filter(|why| *why != crate::retire::IN_TURN)
}

/// As `unsent`; `turns`: a turn is a reason too, by the record or by the screen. So a later pass
/// asks: somebody gave the old session that turn after the handoff (#1390).
async fn held_later(host: &Host, state: &State, old: &Spawn, turns: bool) -> Option<&'static str> {
    let up = state.agents.get(&old.request.agent);
    let landed = || old.result().and_then(|r| r.pane.as_deref());
    let pane = up.and_then(|a| a.pane.as_deref()).or_else(landed)?;
    if held_by_another(host, &old.request.agent, pane).await {
        return None;
    }
    let kind = up.and_then(|a| a.kind.as_deref());
    let boxless = kind.is_some_and(|k| !crate::program::screen::box_reader(k));
    match up.map(|a| a.state).filter(|_| turns) {
        Some(AgentState::Working) => return Some(crate::retire::IN_TURN),
        Some(AgentState::Unknown) if boxless => return Some(WORK_UNKNOWN),
        _ => {}
    }
    if !old.adopted && boxless {
        return None;
    }
    crate::retire::held_by_screen(&host.cfg.mux, kind, pane).await
}

/// What a handoff's report says when the old pane was not closed: a forced handover held back at
/// the close (#2506), or a pane that may hold a draft (#3075, #3085).
fn held_open(old: &str, why: &str) -> String {
    format!(
        " The old agent's pane was left open: {why}. Once nothing in it is wanted, \
         `agent-fleet retire {old} --pane-only` closes it."
    )
}

/// What a handoff's report says of a plain agent whose old session was closed without proof.
fn not_proved(why: &str) -> String {
    format!(" That nothing of the old agent runs on was not proved: {why}. See `claude agents`.")
}

/// How long a kept pane waits before its end is asked about again.
const KEPT_AGAIN: Duration = Duration::from_secs(300);

/// A replaced agent's pane that the handoff left up.
#[derive(Debug, Default)]
pub(crate) struct KeptPane {
    tried: Option<Instant>,
    /// Why it is open, as its lead was last told.
    told: Option<Left>,
}

impl KeptPane {
    fn told(left: Left) -> Self {
        KeptPane {
            tried: None,
            told: Some(left),
        }
    }
}

/// Why a replaced agent's pane is still open. Its lead hears of each change, once.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Left {
    /// What `unsent` says.
    Held(&'static str),
    /// A session of it may run on outside the pane.
    RunsOn,
    /// The multiplexer did not close it.
    NotClosed,
}

/// What became of a kept pane in one pass.
enum Kept {
    /// It is closed, or no longer the fleet's to close.
    Done,
    /// Nothing to say: a name has to go first, or nobody is up to take the work over.
    Waits,
    Open(Left, String),
    /// A pane somebody opened by hand, over what may be a draft: theirs, and asked no more.
    Theirs(&'static str),
}

/// Closes each pane a handoff left up once its session rests, is proved ended, and its prompt
/// line holds nothing unsent (#1390). It tries for as long as the pane is there: quietly, its
/// lead hears only of another reason. Which those are is kept in this process alone: after a
/// restart [`Host::handoffs_left`] takes up an old agent that is still up.
pub(crate) async fn close_kept(host: &Host, state: &State) {
    let due: Vec<String> = host
        .kept_panes
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, kept)| kept.tried.is_none_or(|t| t.elapsed() >= KEPT_AGAIN))
        .map(|(id, _)| id.clone())
        .collect();
    for id in due {
        let now = try_kept(host, state, &id).await;
        let news = {
            let mut all = host.kept_panes.lock().unwrap();
            let Some(kept) = all.get_mut(&id) else {
                continue;
            };
            kept.tried = Some(Instant::now());
            match now {
                Kept::Done => {
                    all.remove(&id);
                    None
                }
                Kept::Theirs(why) => {
                    all.remove(&id);
                    Some((why.to_string(), false))
                }
                Kept::Open(left, why) if kept.told != Some(left) => {
                    kept.told = Some(left);
                    Some((why, true))
                }
                Kept::Waits | Kept::Open(..) => None,
            }
        };
        if let Some((why, again)) = news {
            tell_left(host, state, &id, &why, again).await;
        }
    }
}

/// One try at the pane that the handoff to the spawn `id` left up.
async fn try_kept(host: &Host, state: &State, id: &str) -> Kept {
    let replaced = |s: &State| {
        let r = s.spawns.get(id)?.request.replaces.clone()?;
        s.replacement_target(&r).map(|(_, old)| old.clone())
    };
    let Some(old) = replaced(state) else {
        return Kept::Done;
    };
    let agent = old.request.agent.as_str();
    // The name goes first: it is taken from the old pane.
    let due = matches!(
        old.handoff,
        Held::Replaced {
            name: NameMove::Due,
            ..
        }
    );
    if due || state.heir(agent).is_none() {
        return Kept::Waits;
    }
    let up = state.agents.get(agent);
    // Started again since the handoff: no longer the session that was replaced.
    if up.is_some_and(|a| a.life.as_str() > id) {
        return Kept::Done;
    }
    let landed = old.result().and_then(|r| r.pane.as_deref());
    let Some(pane) = up.and_then(|a| a.pane.as_deref()).or(landed) else {
        return Kept::Done;
    };
    // A newcomer's pane under the same id: nothing in it is the replaced agent's.
    if held_by_another(host, agent, pane).await {
        return Kept::Done;
    }
    let held = |why| match old.adopted && why != crate::retire::IN_TURN {
        true => Kept::Theirs(why),
        false => Kept::Open(Left::Held(why), why.to_string()),
    };
    if let Some(why) = held_later(host, state, &old, true).await {
        return held(why);
    }
    if let Err(no) = host.end_noted(agent, pane, Duration::ZERO).await {
        let why = format!(
            "a session of it may run on outside it ({:#}); see `claude agents`",
            no.why()
        );
        return Kept::Open(Left::RunsOn, why);
    }
    // Again, right before the close, and by what the log says now: it may have begun a turn.
    let fresh = host.view().ok();
    let fresh = fresh.as_ref().map_or(state, |v| &v.state);
    if let Some(why) = held_later(host, fresh, &old, true).await {
        return held(why);
    }
    match close_replaced(host, &old, Some(pane)).await {
        true => Kept::Done,
        false => Kept::Open(Left::NotClosed, NOT_CLOSED.into()),
    }
}

/// Why the pane of a program with no prompt line the fleet reads is left.
const WORK_UNKNOWN: &str = "whether it still works cannot be told";

/// Why a pane that should have closed is open.
const NOT_CLOSED: &str = "the multiplexer did not close it";

/// Tells the lead of the successor that the spawn `id` started why the old pane is still open.
/// `again`: the host goes on trying.
async fn tell_left(host: &Host, state: &State, id: &str, why: &str, again: bool) {
    let Some(sp) = state.spawns.get(id) else {
        return;
    };
    let now = state.current(&sp.request.agent);
    let lead = state.roles.get(now).and_then(|r| r.lead.clone());
    let Some(lead) = lead.or_else(|| spawned_lead(sp)) else {
        return;
    };
    let old = (sp.request.replaces.as_deref()).map_or("", |r| state.replaced_agent(r));
    let then = match again {
        true => GOES_ON.to_string(),
        false => format!(
            "It was started by hand, so it stays. Once nothing in it is wanted, `agent-fleet \
             retire {} --pane-only` closes it; no card is needed.",
            short(old)
        ),
    };
    let text = format!(
        "The pane of {}, which {} replaced, is still open: {why}. {then}",
        short(old),
        short(now)
    );
    host.tell_ref(lead, "INFO", short(now), text).await;
}

/// What a lead is told of every pane the host tries again.
const GOES_ON: &str = "The host tries again every 5 minutes and closes it by itself: nothing is \
                       yours to do, and no card is needed.";

/// Whether `pane` answers for someone who is not `agent`.
async fn held_by_another(host: &Host, agent: &str, pane: &str) -> bool {
    let asked = herdr_call(&host.cfg.mux, "agent.get", json!({ "target": pane })).await;
    asked.is_ok_and(|info| {
        !info["agent"]["name"]
            .as_str()
            .is_some_and(|n| goes_by(agent, n))
    })
}

/// Whether a name goes over with this replacement: the coordinator's, a lead's, or one the
/// request takes.
fn name_goes_over(state: &State, r: &SpawnRequested) -> bool {
    let old = r.replaces.as_deref().map(|x| state.replaced_agent(x));
    let level = old.and_then(|a| state.roles.get(a)).map(|x| x.level);
    r.takes_name == Some(true) || matches!(level, Some(Level::DomainLead | Level::RootCoordinator))
}

/// The lead a spawn gives its agent: the one the request names, else the agent that asked. The
/// root coordinator has none but a named one.
fn spawned_lead(sp: &Spawn) -> Option<String> {
    let asked_by = || {
        let root = sp.request.level == Some(Level::RootCoordinator);
        (!root && is_agent_id(&sp.by)).then(|| sp.by.clone())
    };
    sp.request
        .lead
        .clone()
        .filter(|l| is_agent_id(l))
        .or_else(asked_by)
}

/// The domain a handoff's replacement keeps: the replaced lead's (#1223).
fn kept_domain(state: &State, r: &SpawnRequested) -> Option<String> {
    let old = state.replaced_agent(r.replaces.as_deref()?);
    state.roles.get(old)?.domain.clone()
}

/// How long before this process started an ok answer may be and still be finished by it.
const FINISH_LOST_FOR: chrono::Duration = chrono::Duration::minutes(10);

/// #1225: a host that died right after answering a spawn ok left the agent with no role and no
/// task, and an answered request is never adopted. Once per process: fill what is missing for
/// the spawns answered just before it started. A handoff's task moves need the proof of the
/// close, so only its role is filled. `false` when the hub could not be read: asked again.
async fn finish_lost(host: &Host, booted: DateTime<Utc>) -> bool {
    let Ok(state) = host.client.state().await else {
        return false;
    };
    for sp in state.spawns.values() {
        let r = &sp.request;
        // An adoption has no start to finish.
        let lost = !sp.adopted
            && sp.result().is_some_and(|res| res.ok)
            && r.host == host.cfg.host
            && r.session == host.cfg.session
            && sp
                .answered()
                .is_some_and(|at| at < booted && booted - at < FINISH_LOST_FOR)
            && state.agents.contains_key(&r.agent);
        if !lost {
            continue;
        }
        if let Some(level) = r.level
            && !state.roles.contains_key(&r.agent)
        {
            host.publish(host.presence(Known::AgentRole(AgentRole {
                agent: r.agent.clone(),
                level: Some(level),
                lead: spawned_lead(sp),
                domain: kept_domain(&state, r),
            })))
            .await;
        }
        let unowned = |task: &String| {
            state
                .tasks
                .get(task)
                .is_none_or(|t| !t.state().is_terminal() && t.owner_or_last_owner().is_none())
        };
        if let Some(task) = spawn_task(r).filter(|t| r.replaces.is_none() && unowned(t))
            && let Err(e) = assign_task(host, sp, &task, None).await
        {
            eprintln!("agent-fleet host: {task} of {}: {e:#}", r.agent);
        }
    }
    true
}

/// What an ok answer does next: the role the request asked for, the tasks, and the close of a
/// replaced agent. Shared by a fresh start and an adopted one (#573). `landed` is whether the
/// log is known to hold the success.
pub(crate) async fn finish_up(host: &Host, sp: &Spawn, landed: bool) {
    let asked = sp;
    let r = &sp.request;
    let lead = spawned_lead(sp);
    // A role written since the spawn was asked stands: this may be a pass hours later (#2698).
    let set_since = host.view().ok().is_some_and(|v| {
        let role = v.state.roles.get(&r.agent);
        role.is_some_and(|x| x.since > sp.since)
    });
    if let Some(level) = r.level
        && !set_since
    {
        host.publish(host.presence(Known::AgentRole(AgentRole {
            agent: r.agent.clone(),
            level: Some(level),
            lead: lead.clone(),
            domain: host.view().ok().and_then(|v| kept_domain(&v.state, r)),
        })))
        .await;
    }
    // A handoff moves what the old agent still owns now, not at the request. Its proof and
    // task list are authoritative hub reads: a faster replica can carry a spooled or soon
    // refused success, and ownerless work would otherwise move before the close-time gate.
    let mut unknown = Vec::new();
    let (tasks, mut tasks_known): (Vec<(String, Option<String>)>, bool) = match &r.replaces {
        None => (spawn_task(r).into_iter().map(|t| (t, None)).collect(), true),
        Some(_) => match host.client.state().await {
            Ok(fresh) => {
                if fresh.current_handoff_target_of_request(r).is_some() {
                    let scan = handoff_moves(&fresh, r);
                    let attempts = handoff_attempts(&fresh, &scan.tasks);
                    unknown = scan.unknown;
                    let known = unknown.is_empty();
                    (attempts, known)
                } else {
                    eprintln!(
                        "agent-fleet host: handoff of {}: the hub's handoff state does not prove its success",
                        r.agent
                    );
                    (Vec::new(), false)
                }
            }
            Err(e) => {
                eprintln!(
                    "agent-fleet host: handoff of {}: the hub's task list could not be read: {e:#}",
                    r.agent
                );
                (Vec::new(), false)
            }
        },
    };
    let mut untransferred = Vec::new();
    for (task, attempt) in &tasks {
        if let Err(err) = assign_task(host, sp, task, attempt.as_deref()).await {
            eprintln!("agent-fleet host: task.assigned for {task} not written: {err:#}");
            if r.replaces.is_some() {
                untransferred.push(task.clone());
            }
        }
    }
    // Work can reach the replaced agent after the first authoritative read. Re-read it before
    // the close and move what the first pass could not see; a read or proof that is missing
    // keeps the old agent up.
    if r.replaces.is_some() && landed && tasks_known && untransferred.is_empty() {
        match host.client.state().await {
            Ok(fresh) => {
                if fresh.current_handoff_target_of_request(r).is_some() {
                    let scan = handoff_moves(&fresh, r);
                    for task in scan.unknown {
                        if !unknown.contains(&task) {
                            unknown.push(task);
                        }
                        tasks_known = false;
                    }
                    for (task, attempt) in handoff_attempts(&fresh, &scan.tasks) {
                        if tasks.iter().any(|(seen, _)| seen == &task) {
                            continue;
                        }
                        if let Err(err) = assign_task(host, sp, &task, attempt.as_deref()).await {
                            eprintln!(
                                "agent-fleet host: close-time task.assigned for {task} not written: {err:#}"
                            );
                            untransferred.push(task);
                        }
                    }
                } else {
                    eprintln!(
                        "agent-fleet host: handoff of {}: the hub's handoff state does not prove its success",
                        r.agent
                    );
                    tasks_known = false;
                }
            }
            Err(err) => {
                eprintln!(
                    "agent-fleet host: handoff of {}: the hub's task list could not be read before the close: {err:#}",
                    r.agent
                );
                tasks_known = false;
            }
        }
    }
    // A forced handover is asked once more before anything of the old agent is ended: asked
    // here, while its id and its mail are still under its name.
    let forced = host.is_forced(sp);
    let mut held_back = match landed && tasks_known && untransferred.is_empty() {
        true => host.forced_refused_of(sp).await,
        false => None,
    }
    .map(|why| format!("this handover was the host's own, and {why}. Nothing closes it by itself"));
    if let Some(why) = &held_back {
        eprintln!(
            "agent-fleet host: handoff of {}: the old pane stays open, forced: {why}",
            r.agent
        );
    }
    // The name goes before the old session does, so a pane that will not close costs no suffix
    // (#1356). Taken or not, one view gives both records below: the agent and the old session
    // each under the id they have in it.
    if landed && tasks_known && untransferred.is_empty() {
        host.take_name(r).await;
    }
    let view = host.view().ok();
    let sp = view
        .as_ref()
        .and_then(|v| v.state.under_its_name(r))
        .unwrap_or(sp);
    let r = &sp.request;
    // The old agent closes only once the start is verified and all its work moved; else
    // it stays, and the lead hears why.
    if let Some(replaces) = r.replaces.as_deref() {
        let mut late = Some(Vec::new());
        let mut left_open = false;
        // A close that failed is tried again by later passes.
        let mut again = false;
        // Why a session of the old agent may run on, outside its pane.
        let mut still = None;
        // The fleet's own pane stays for what its prompt line may hold: asked again later.
        let mut drafted = None;
        // Why a plain agent's old session was closed without proof that nothing of it runs on.
        let mut unproved = None;
        let old_agent = view
            .as_ref()
            .map_or(replaces, |v| v.state.replaced_agent(replaces));
        // The old agent's sub-agents: each one left out of the repoint below is named to the
        // lead (#743).
        let mut unmoved: Vec<(String, crate::state::Role)> =
            view.as_ref().map_or_else(Vec::new, |v| {
                v.state
                    .roles
                    .iter()
                    .filter(|(id, role)| {
                        role.lead.as_deref() == Some(old_agent) && id.as_str() != r.agent
                    })
                    .map(|(id, role)| (id.clone(), role.clone()))
                    .collect()
            });
        if landed && tasks_known && untransferred.is_empty() {
            match view
                .as_ref()
                .and_then(|v| v.state.current_handoff_target_of_request(r))
            {
                // Retried here, behind the same gate: a later pass cannot know whether the
                // start and the task moves were verified.
                Some((_, old)) => {
                    // Its sub-agents report to the replacement from now on (#743).
                    let mut kept = Vec::new();
                    for (sub, role) in std::mem::take(&mut unmoved) {
                        let written = host
                            .publish(host.presence(Known::AgentRole(AgentRole {
                                agent: sub.clone(),
                                level: Some(role.level),
                                lead: Some(r.agent.clone()),
                                domain: role.domain.clone(),
                            })))
                            .await;
                        if !written {
                            kept.push((sub, role));
                        }
                    }
                    unmoved = kept;
                    left_open = true;
                    // Asked before the wait below, so that nothing more of it is ended over a
                    // draft (a lead's name went over already, which ends what its program moved
                    // out of the pane), and again right before the close.
                    if held_back.is_none()
                        && let Some(v) = &view
                        && let Some(why) = unsent(host, &v.state, old).await
                    {
                        eprintln!("agent-fleet host: {old_agent}'s pane stays open: {why}");
                        held_back = Some(why.into());
                        drafted = (!old.adopted).then_some(why);
                    }
                    // What the program moved out of the old pane goes first: closing the pane
                    // does not end it, and it would go on beside the replacement.
                    if held_back.is_none()
                        && let Some((v, pane)) = view
                            .as_ref()
                            .and_then(|v| Some((v, replaced_pane(host, &v.state, r)?)))
                        && let Err(no) = host.end_noted(old_agent, pane, moved_turn()).await
                    {
                        match no {
                            NotProved::Unread(why) if !name_goes_over(&v.state, r) => {
                                unproved = Some(format!("{why:#}"));
                            }
                            no => {
                                still = Some(format!("{:#}", no.why()));
                                // A kept pane is closed later with nothing asked again, so
                                // a forced handover keeps none.
                                if !forced && let Some((id, _)) = v.state.spawn_entry_of(&r.agent) {
                                    let kept = KeptPane::told(Left::RunsOn);
                                    host.kept_panes.lock().unwrap().insert(id.into(), kept);
                                }
                            }
                        }
                    }
                    if still.is_none()
                        && held_back.is_none()
                        && let Some(v) = &view
                        && let Some(why) = unsent(host, &v.state, old).await
                    {
                        eprintln!("agent-fleet host: {old_agent}'s pane stays open: {why}");
                        held_back = Some(why.into());
                        drafted = (!old.adopted).then_some(why);
                    }
                    // A forced handover keeps none: `close_kept` does not ask what it asks.
                    if let Some(held) = drafted
                        && !forced
                        && let Some(v) = &view
                        && let Some((id, _)) = v.state.spawn_entry_of(&r.agent)
                    {
                        let kept = KeptPane::told(Left::Held(held));
                        host.kept_panes.lock().unwrap().insert(id.into(), kept);
                        held_back = held_back.map(|why| {
                            format!("{why}. The host closes it once that line is empty")
                        });
                    }
                    for _ in 0..3 {
                        if still.is_some() || held_back.is_some() {
                            break;
                        }
                        let live = view
                            .as_ref()
                            .and_then(|v| v.state.agents.get(&old.request.agent))
                            .and_then(|a| a.pane.as_deref());
                        if close_replaced(host, old, live).await {
                            left_open = false;
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    if left_open
                        && still.is_none()
                        && held_back.is_none()
                        && !forced
                        && let Some(v) = &view
                        && let Some((id, _)) = v.state.spawn_entry_of(&r.agent)
                    {
                        let kept = KeptPane::told(Left::NotClosed);
                        host.kept_panes.lock().unwrap().insert(id.into(), kept);
                        again = true;
                    }
                    if !left_open {
                        late = move_after_down(host, sp).await;
                    }
                }
                None => eprintln!(
                    "agent-fleet host: handoff of {}: replaced spawn {replaces} is unknown; the old agent stays up",
                    r.agent
                ),
            }
        }
        // Only a sub-agent that may still work needs moving by hand (#762).
        let now = Utc::now();
        unmoved.retain(|(sub, _)| {
            !view.as_ref().is_some_and(|v| {
                matches!(
                    v.state.life(sub, now),
                    crate::presence::Life::Down { .. }
                        | crate::presence::Life::Gone { .. }
                        | crate::presence::Life::Retired
                )
            })
        });
        if !unmoved.is_empty() {
            eprintln!(
                "agent-fleet host: handoff of {old_agent}: its sub-agents were not repointed at {}",
                r.agent
            );
        }
        // The name is not taken yet (#1381): what is said of `old_agent` below would be about the
        // successor a moment later.
        let prev = view
            .as_ref()
            .filter(|_| {
                r.takes_name == Some(true) && !crate::state::is_prev_of(old_agent, &r.agent)
            })
            .and_then(|v| v.state.prev_id(old_agent));
        if let (Some(l), Some(prev)) = (lead.as_deref(), prev) {
            let moved = landed && tasks_known && untransferred.is_empty();
            let left = (left_open && still.is_none() && held_back.is_none()) || !moved;
            let mut m = name_pending_tell(r, l, old_agent, &prev, left);
            if let Some(why) = &still {
                m.text.push_str(&may_run_on(why));
            }
            if let Some(why) = &unproved {
                m.text.push_str(&not_proved(why));
            }
            if let Some(why) = &held_back {
                // By the name it gets: the one it has now is the successor's in a moment.
                m.text.push_str(&held_open(&prev, why));
            }
            host.publish(host.presence(Known::MsgSent(m))).await;
        } else if let Some(mut m) = lead.as_deref().and_then(|l| {
            handoff_tell_result(
                r,
                l,
                &untransferred,
                &unknown,
                tasks_known,
                landed,
                old_agent,
            )
        }) {
            if let Some(why) = &unproved {
                m.text.push_str(&not_proved(why));
            }
            if let Some(why) = &held_back {
                m.text.push_str(&held_open(old_agent, why));
            } else if let Some(why) = &still {
                m.text.push_str(&may_run_on(why));
            } else if left_open {
                // #699: a lead has no pane to close by hand — the fleet way is a pane-only
                // retire of the replaced agent, which its host closes and nothing else.
                m.text.push_str(&format!(
                    " Closing the old agent's pane failed: `agent-fleet retire {old_agent} --pane-only` closes it without its worktree."
                ));
                if again {
                    m.text.push_str(&format!(" {GOES_ON}"));
                }
            }
            if late.is_none() {
                m.text.push_str(&format!(
                    " {old_agent}'s down did not fold in time: tasks it took after it was closed were not checked (`agent-fleet ps` shows who holds what)."
                ));
            }
            if let Some(late) = late.as_ref().filter(|l| !l.is_empty()) {
                m.text.push_str(&format!(
                    " These tasks were released when {old_agent} went down and did not move to {}: {}.",
                    r.agent,
                    late.join(", ")
                ));
            }
            if !unmoved.is_empty() {
                let cmds: Vec<String> = unmoved
                    .iter()
                    .map(|(sub, role)| repoint_command(sub, role, &r.agent))
                    .collect();
                m.text.push_str(&format!(
                    " Its sub-agents still report to {old_agent}; {} points them at {}.",
                    cmds.join(", "),
                    r.agent
                ));
            }
            host.publish(host.presence(Known::MsgSent(m))).await;
        }
    }
    host.forced_over(asked);
}

/// How often and how many times a handoff asks whether the old agent's down folded.
const DOWN_POLLS: u32 = 20;
const DOWN_POLL: Duration = Duration::from_millis(500);
// A test that sits this wait out shortens it, for its own thread only: every other test waits
// as the product does, so a slow machine misses no answer (#1563).
#[cfg(test)]
thread_local!(pub(crate) static SHORT_DOWN_POLL: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) });
fn down_poll() -> Duration {
    #[cfg(test)]
    if let Some(short) = SHORT_DOWN_POLL.get() {
        return short;
    }
    DOWN_POLL
}

/// #710: work the replaced agent acquired after the close-time read is released as its orphan
/// when its `agent.down` folds. Wait (bounded) until the hub shows that fold, then move what it
/// released. Returns the tasks whose assignment was refused, or `None` when the down never
/// folded in time, so that what it released could not be checked.
async fn move_after_down(host: &Host, sp: &Spawn) -> Option<Vec<String>> {
    let r = &sp.request;
    for _ in 0..DOWN_POLLS {
        tokio::time::sleep(down_poll()).await;
        let Ok(fresh) = host.client.state().await else {
            continue;
        };
        let Some((_, old)) = fresh.current_handoff_target_of_request(r) else {
            return Some(Vec::new());
        };
        if !matches!(
            old.handoff,
            crate::handoff::Handoff::Replaced {
                old_closed: true,
                ..
            }
        ) {
            continue;
        }
        let scan = handoff_moves(&fresh, r);
        let mut failed = Vec::new();
        for (task, attempt) in handoff_attempts(&fresh, &scan.tasks) {
            if assign_task(host, sp, &task, attempt.as_deref())
                .await
                .is_err()
            {
                failed.push(task);
            }
        }
        return Some(failed);
    }
    eprintln!(
        "agent-fleet host: handoff of {}: the old agent's down did not fold; late tasks unchecked",
        r.agent
    );
    None
}

/// The `agent-fleet role` command that points `sub` at `lead`, keeping its level and domain:
/// `role` without `--domain` clears it (#762).
fn repoint_command(sub: &str, role: &crate::state::Role, lead: &str) -> String {
    let domain = role
        .domain
        .as_deref()
        .map_or_else(String::new, |d| format!(" --domain {d}"));
    format!(
        "`agent-fleet role {sub} {} --lead {lead}{domain}`",
        role.level
    )
}

/// `retire_owns` with the request's tree canonical, as a retire keys its claim: a path through
/// a symlink names the same tree.
fn retire_owns_real(state: &State, r: &SpawnRequested) -> bool {
    let real = SpawnRequested {
        worktree: r.worktree.as_deref().map(crate::scan::real),
        ..r.clone()
    };
    crate::state::retire_owns(&state.retiring, &real)
}

/// Whether the fold has spawn `id` but not its success: refused, as a retire that owns the tree
/// refuses it. A request the log does not hold has nothing to refuse. No view: unknown.
fn success_refused(host: &Host, id: &str) -> Option<bool> {
    match host.view() {
        Ok(v) => Some(
            v.state
                .spawns
                .get(id)
                .is_some_and(|s| !s.result().is_some_and(|x| x.ok)),
        ),
        Err(e) => {
            eprintln!("agent-fleet host: spawn {id}: its success is unverified, no view: {e:#}");
            None
        }
    }
}

/// Did the log see `agent` turn `working` at or after `since`? `agent.up` or `agent.seen`
/// already `working` counts.
pub(crate) fn reached_working(events: &[Event], agent: &str, since: DateTime<Utc>) -> bool {
    events.iter().any(|e| {
        e.ts >= since
            && (matches!(&e.body,
                Body::Known(Known::AgentState(d)) if d.agent == agent && d.state == AgentState::Working)
                || matches!(&e.body,
                Body::Known(Known::AgentUp(u)) if u.agent == agent && u.state == AgentState::Working)
                || matches!(&e.body,
                Body::Known(Known::AgentSeen(u)) if u.agent == agent && u.state == AgentState::Working))
    })
}

/// `agent`'s current incarnation has a replacement requested or successfully spawned. The
/// state lives on that incarnation's own spawn record, so a failed replacement frees it for a
/// retry and a re-spawned agent id is never blocked by its predecessor's handoff (#640).
pub fn replacement_open(state: &State, agent: &str) -> bool {
    state.spawn_of(agent).is_some_and(|s| {
        matches!(
            s.handoff,
            crate::handoff::Handoff::Requested { .. } | crate::handoff::Handoff::Replaced { .. }
        )
    })
}

/// What closing a pane stops besides its agent (#743): the shells running anywhere under the
/// agent program (a child of the pane's `shell`; codex's tool shells sit under a node
/// wrapper), a tool call or a background job, as `name(pid) argv`. A shell counts once, not
/// what runs under it; an MCP server's tree is the program's own and not listed.
pub fn background_shells(procs: &crate::scan::Procs, shell: u32) -> Vec<String> {
    const SHELLS: [&str; 5] = ["sh", "bash", "zsh", "fish", "dash"];
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, p) in &procs.0 {
        children.entry(p.ppid).or_default().push(pid);
    }
    let mut todo: Vec<u32> = children.get(&shell).cloned().unwrap_or_default();
    let mut out = Vec::new();
    // `ps` is no atomic snapshot: a pid reused mid-read can close a parent cycle (#762).
    let mut seen = HashSet::from([shell]);
    while let Some(pid) = todo.pop() {
        if !seen.insert(pid) {
            continue;
        }
        let Some(p) = procs.0.get(&pid) else { continue };
        if crate::scan::is_mcp(p) {
            continue;
        }
        if p.ppid != shell && SHELLS.contains(&p.name.rsplit('/').next().unwrap_or(&p.name)) {
            let args = p.args.as_deref().map(crate::cmdline::short_cmd);
            let line = format!("{}({pid}) {}", p.name, args.unwrap_or_default());
            out.push((pid, line.trim_end().to_string()));
            continue;
        }
        todo.extend(children.get(&pid).into_iter().flatten());
    }
    out.sort();
    out.into_iter().map(|(_, s)| s).collect()
}

/// The sub-agents of `agent` that are up: a handoff that lands with its work moved points
/// their lead at the replacement (#743).
pub fn live_sub_agents<'a>(state: &'a State, agent: &str) -> Vec<&'a str> {
    state
        .roles
        .iter()
        .filter(|(id, r)| {
            r.lead.as_deref() == Some(agent)
                && id.as_str() != agent
                && state.agents.contains_key(id.as_str())
        })
        .map(|(id, _)| id.as_str())
        .collect()
}

/// How long a host stays silent before another host answers its unstarted requests failed
/// (#109). Well past `HOST_DOWN_AFTER`: a host under heavy load reports late, and an answer
/// for one that is only slow would leave its late ok to correct a failure the requester
/// already acted on.
const STAND_IN_AFTER: chrono::Duration = chrono::Duration::minutes(10);

/// The unanswered, unstarted requests for another host that has sent no `host.health` since
/// before the request and for `STAND_IN_AFTER`, with the error to answer them: the fold takes
/// that failed answer from this host (`State::answered_for_silent_host`).
fn silent_host_requests(state: &State, me: &str, now: DateTime<Utc>) -> Vec<(String, String)> {
    state
        .spawns
        .iter()
        .filter(|(_, sp)| sp.result().is_none() && sp.start().is_none())
        .filter(|(_, sp)| sp.request.host != me)
        .filter_map(|(id, sp)| {
            let h = state.hosts.get(&sp.request.host)?;
            (h.ts < sp.since && now - h.ts > STAND_IN_AFTER).then(|| {
                let err = format!(
                    "host {} is down (last seen {} ago): nothing answered the request",
                    sp.request.host,
                    crate::ui::ago(now, h.ts)
                );
                (id.clone(), err)
            })
        })
        .collect()
}

/// Whether this request is the replacement its target incarnation's handoff table accepted.
/// A second initiator's request that still reached a replica is inert: it is never run (#640).
fn accepted_replacement(state: &State, id: &str, sp: &Spawn) -> bool {
    if sp.request.replaces.is_none() {
        return true;
    }
    // The request id is unique, and the incarnation that accepted it names it in its own
    // handoff. Scanning that fact is immune to a newer incarnation of a legacy agent-id
    // `replaces` appearing before this host runs the request.
    state
        .spawns
        .values()
        .any(|target| crate::handoff::requests(&target.handoff, id))
}

/// The unanswered requests for this host/session, split into `expired` (answered "expired",
/// not executed), `todo`, `lost` (started by an earlier host process — `run` is another — and
/// answered "host restarted" rather than run again, #503), and `retry` (a failed answer this
/// process already owes, due again after its backoff). Selection is pure: the writer begins
/// the attempt only after re-taking the spawn record. A fresh execution is attempted at most
/// once per process. A reject answer is one recorded attempt instead: while no result folds it
/// is retried after its backoff and capped after the eighth send, and a definitive hub refusal
/// ends the retries.
fn select(
    state: &State,
    host: &str,
    session: &str,
    run: &str,
    seen: &mut HashSet<String>,
    rejects: &Rejects,
    now: DateTime<Utc>,
) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    let mut expired = Vec::new();
    let mut todo = Vec::new();
    let mut lost = Vec::new();
    let mut retry = Vec::new();
    for (id, sp) in &state.spawns {
        if sp.request.host != host || sp.request.session != session || sp.result().is_some() {
            continue;
        }
        // A failed answer this process already owes supersedes the request's original class:
        // the retry re-sends that answer, it does not reinterpret the spawn.
        if rejects.retry_due(id, now) {
            retry.push(id.clone());
            continue;
        }
        if rejects.contains(id) {
            continue;
        }
        // The agent is up: the request already ran and only its result was lost.
        if state.agents.contains_key(&sp.request.agent) {
            continue;
        }
        match sp.start() {
            // This process began it and has not owed a failed answer for it.
            Some(started) if started.run == run => continue,
            Some(started) => {
                // Too young to prove the dead run is really gone: a live overlapping host
                // process could still be inside the ready hook. Neither lost nor run — the
                // next scans age it past the threshold (#729).
                if now - started.at >= CUTOFF_MIN_AGE {
                    lost.push(id.clone());
                }
                continue;
            }
            None => {}
        }
        if !accepted_replacement(state, id, sp) && now - sp.since <= REQUEST_MAX_AGE {
            continue;
        }
        if now - sp.since > REQUEST_MAX_AGE {
            expired.push(id.clone());
        } else if seen.insert(id.clone()) {
            todo.push(id.clone());
        }
    }
    (expired, todo, lost, retry)
}

/// What the host remembers between two passes of `serve`.
pub(crate) struct Seen {
    ids: HashSet<String>,
    /// Names this process in every `spawn.started` it writes, so a restart can tell them apart.
    run: String,
    booted: DateTime<Utc>,
    finished_lost: bool,
    open: BTreeMap<String, OpenStart>,
}

impl Default for Seen {
    fn default() -> Self {
        Self {
            ids: HashSet::new(),
            run: ulid::Ulid::new().to_string(),
            booted: Utc::now(),
            finished_lost: false,
            open: BTreeMap::new(),
        }
    }
}

/// One pass over the `spawn.requested` events for this host: answers the ones that are over and
/// starts the ones that are due.
pub(crate) async fn serve(host: &Arc<Host>, state: &State, events: &[Event], seen: &mut Seen) {
    if !seen.finished_lost {
        seen.finished_lost = finish_lost(host, seen.booted).await;
    }
    seen.ids
        .retain(|id| state.spawns.get(id).is_some_and(|s| s.result().is_none()));
    host.reject_rings
        .lock()
        .unwrap()
        .retain(|id| state.spawns.contains_key(id));
    let (expired, todo, lost, retry) = {
        let mut rejects = host.rejects.lock().unwrap();
        rejects.retain_spawns(state);
        if let Ok(verdicts) = host.client.verdicts() {
            for (id, why) in rejects.apply_verdicts(&verdicts) {
                eprintln!(
                    "agent-fleet host: spawn {id}: the hub refused its spooled reject answer permanently: {why}"
                );
            }
        }
        select(
            state,
            &host.cfg.host,
            &host.cfg.session,
            &seen.run,
            &mut seen.ids,
            &rejects,
            Utc::now(),
        )
    };
    for id in expired {
        if let Some(sp) = state.spawns.get(&id) {
            reject(host, &id, sp, SPAWN_EXPIRED, state).await;
        }
    }
    let (me, session) = (&host.cfg.host, &host.cfg.session);
    for id in adoptable(state, me, session, &seen.run, &seen.ids, Utc::now()) {
        if let Some(sp) = state.spawns.get(&id)
            && !seen.open.contains_key(&id)
        {
            adopt_started(host, &id, sp, state, events).await;
        }
    }
    look_at_open(host, state, &mut seen.open, Utc::now()).await;
    for id in lost {
        if let Some(sp) = state.spawns.get(&id) {
            // First hand back what the cut-off attempt took, then answer for it: once the
            // result stands nothing follows the spawn, and undo's proofs — not the
            // answer — decide what is safe to remove. What was left is the answer's text.
            let since = sp.start().map(|x| x.at);
            let note = undo_cutoff(host, &id, &sp.request, since, state).await;
            let error = format!("host restarted{}", note.unwrap_or_default());
            reject(host, &id, sp, &error, state).await;
        }
    }
    for id in retry {
        let error = host.rejects.lock().unwrap().error(&id);
        if let (Some(sp), Some(error)) = (state.spawns.get(&id), error) {
            reject(host, &id, sp, &error, state).await;
        }
    }
    for (id, error) in silent_host_requests(state, &host.cfg.host, Utc::now()) {
        let known = host.rejects.lock().unwrap().contains(&id);
        if let (false, Some(sp)) = (known, state.spawns.get(&id)) {
            reject(host, &id, sp, &error, state).await;
        }
    }
    for id in todo {
        if let Some(sp) = state.spawns.get(&id) {
            // None is begun while the host has its most open: it is taken on a later pass.
            if seen.open.len() >= pane::MAX_OPEN {
                seen.ids.remove(&id);
                continue;
            }
            start_and_run(
                host,
                &id,
                sp,
                state,
                &seen.run,
                &mut seen.ids,
                &mut seen.open,
            )
            .await;
        }
    }
}

/// The brief of an agent whose pane has no shell to export its identity from: the variables are
/// named in the brief, for the agent to put in front of each fleet command.
fn shellless_brief(brief: &str, vars: &[(String, String)]) -> String {
    if vars.is_empty() {
        return brief.to_string();
    }
    let vars = vars
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "{brief}\n\nYour fleet identity (this pane has no shell to export it from): put {vars} in the environment of every agent-fleet command you run."
    )
}

/// The agent's own `HOME`, the fleet's hook in its tree, and the proof that Grok loads that hook
/// and no permission rule. Not best effort: a grok agent without them does not start.
async fn grok_prepare(
    host: &Host,
    r: &SpawnRequested,
    prof: &Profile,
    program: &Path,
    tree: &str,
    pane: &str,
) -> Result<()> {
    // A test's spawn reads nothing of the machine's home.
    let home = if cfg!(test) {
        crate::tmpdir::base()
    } else {
        directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf())
    };
    let home = home.context("grok: no home directory")?;
    let scratch = crate::tmpdir::dir(&r.agent).context("grok: no scratch dir")?;
    let var = |k: &str| {
        if cfg!(test) {
            None
        } else {
            std::env::var(k).ok()
        }
    };
    let env = grok::env(&var, &home, &scratch, &host.cfg.data_dir);
    for dir in ["home", "tmp"] {
        std::fs::create_dir_all(scratch.join(dir)).context("grok: make the agent's folders")?;
    }
    let tree = Path::new(tree);
    // What agents that ended without a retire left there.
    crate::scan::remove_sandbox_leftovers(Path::new(&env["GROK_HOME"]));
    // The herdr a test's spawn asks is its own stand-in.
    let path = if cfg!(test) {
        crate::tmpdir::base().map(|b| b.join("bin").into_os_string())
    } else {
        std::env::var_os("PATH")
    };
    if host.cfg.mux.is_herdr() {
        let herdr = crate::setup::on(&path.unwrap_or_default(), "herdr")
            .context("herdr is not on the host's PATH")?;
        grok::integration(&herdr, Path::new(&env["GROK_HOME"])).await?;
    }
    let guard = grok::guard_program()?;
    grok::write_hook(tree, &env, &guard).await?;
    let mut inspected = prof.env.clone();
    inspected.extend(env.clone());
    grok::check(program, tree, &inspected, &prof.unset_env, &guard).await?;
    pane_run_confirmed(
        &host.cfg.mux,
        pane,
        &r.name,
        "grok HOME export",
        &env_export_line(&env, &home),
        &env_arithmetic_guard(&env, &home),
    )
    .await
    .context("grok HOME export")?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn a_tree_the_agent_made_itself_is_not_its_spawns_own() {
        let tmp = tempfile::tempdir().unwrap();
        let since = chrono::Utc::now() - chrono::Duration::seconds(5);
        for (name, command, own) in [
            ("spawned", None, true),
            ("extra", Some("git worktree add ../extra"), false),
        ] {
            let gd = tmp.path().join(format!("{name}.git"));
            let wt = tmp.path().join(name);
            std::fs::create_dir_all(&gd).unwrap();
            std::fs::create_dir_all(&wt).unwrap();
            std::fs::write(wt.join(".git"), format!("gitdir: {}", gd.display())).unwrap();
            let path = wt.to_string_lossy().into_owned();
            assert!(crate::born::record(&crate::born::Birth {
                path: path.clone(),
                agent: "agent:h/s/a".into(),
                session: None,
                task: None,
                at: chrono::Utc::now(),
                command: command.map(str::to_string),
            }));
            let marked = super::marked_since(&path, "agent:h/s/a", since);
            assert_eq!(marked, own, "{name}");
        }
    }

    #[test]
    fn a_pane_without_a_shell_gets_its_identity_and_project_in_the_brief() {
        let vars = vec![
            ("AGENT_FLEET_AGENT".to_string(), "w-1".to_string()),
            ("AGENT_FLEET_PROJECT".to_string(), "proj".to_string()),
        ];
        let b = super::shellless_brief("do it", &vars);
        assert!(b.starts_with("do it\n\n"));
        assert!(b.contains("AGENT_FLEET_AGENT=w-1 AGENT_FLEET_PROJECT=proj"));
        assert_eq!(super::shellless_brief("do it", &[]), "do it");
    }

    /// A request of host `h` asked ten minutes ago, and the state a waiting `spawn` last saw:
    /// `heard` is how long ago `h` reported.
    fn unanswered(now: DateTime<Utc>, heard: i64) -> (State, String) {
        let mut e =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        e.ts = now - chrono::Duration::minutes(10);
        let id = e.id.clone();
        let mut s = State::fold(std::slice::from_ref(&e));
        let mut h = machine_host(0.0);
        h.ts = now - chrono::Duration::minutes(heard);
        h.commit = Some("0123456789abcdef0123456789abcdef01234567".into());
        s.hosts.insert(req(None).host, h);
        (s, id)
    }

    /// #2902: a live host that never took the request is named, with what it runs, how to
    /// update it and until when the request can still start.
    #[test]
    fn a_spawn_nobody_took_names_the_host_and_until_when_it_can_start() {
        let now = Utc::now();
        let (mut s, id) = unanswered(now, 1);
        let host = req(None).host;
        let said = no_answer(Some(&s), &id, now);
        let until = crate::ui::at(now, now + chrono::Duration::minutes(5));
        for part in [
            format!("{host} has not taken the request"),
            "runs 0123456789ab, which may be older than this request".into(),
            format!("`agent-fleet self-update --host {host}`"),
            format!("can still start until {until}"),
            "two agents".into(),
        ] {
            assert!(said.contains(&part), "{part}: {said}");
        }
        assert!(!said.contains("may be down"), "{said}");

        s.hosts.get_mut(&host).unwrap().homebrew = true;
        let said = no_answer(Some(&s), &id, now);
        assert!(said.contains("brew upgrade agent-fleet"), "{said}");

        let (s, id) = unanswered(now, 30);
        let said = no_answer(Some(&s), &id, now);
        assert!(said.contains("may be down"), "{said}");
        assert!(said.contains("two agents"), "{said}");
        assert!(!said.contains("older"), "{said}");
    }

    /// #2487: a start the host began is no old program's, and one a restart cut off is answered
    /// once it is old enough.
    #[test]
    fn a_spawn_begun_and_not_answered_says_when_a_restarted_host_answers() {
        let now = Utc::now();
        let (mut s, id) = unanswered(now, 1);
        let host = req(None).host;
        let begun = Known::SpawnStarted(SpawnStarted {
            agent: req(None).agent,
            run: "r".into(),
        });
        let by = Actor {
            kind: ActorKind::Host,
            id: format!("host:{host}"),
        };
        let mut e = Envelope::new(by, "p", begun).into_event();
        e.ts = now - chrono::Duration::minutes(9);
        e.re = Some(id.clone());
        s.apply(&e);
        let said = no_answer(Some(&s), &id, now);
        let at = |m| crate::ui::at(now, now + chrono::Duration::minutes(m));
        for part in [
            format!("{host} began it at {}", at(-9)),
            format!("answered by about {}", at(6)),
            "takes it up again where the agent is up".into(),
            format!("\"host restarted\" from {}", at(11)),
            "Do not start it again".into(),
            "two agents".into(),
        ] {
            assert!(said.contains(&part), "{part}: {said}");
        }
        assert!(!said.contains("older"), "{said}");
    }

    #[test]
    fn another_hosts_unstarted_request_is_answered_only_once_its_host_is_long_silent() {
        let request: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let req =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(request))).into_event();
        let id = req.id.clone();
        let mut s = State::fold(std::slice::from_ref(&req));
        let now = Utc::now();
        let silent = |s: &mut State, age: i64| {
            let mut h = machine_host(0.0);
            h.ts = now - chrono::Duration::minutes(age) - chrono::Duration::hours(1);
            s.hosts.insert("h".into(), h);
        };
        // The request is in the log under host "h"; `me` is another host.
        assert!(
            silent_host_requests(&s, "me", now).is_empty(),
            "host never heard of"
        );
        s.hosts.insert("h".into(), {
            let mut h = machine_host(0.0);
            h.ts = now - chrono::Duration::minutes(5);
            h
        });
        assert!(
            silent_host_requests(&s, "me", now).is_empty(),
            "slow is not down"
        );
        silent(&mut s, 0);
        let got = silent_host_requests(&s, "me", now);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, id);
        assert!(got[0].1.contains("host h is down"), "{}", got[0].1);
        assert!(
            silent_host_requests(&s, "h", now).is_empty(),
            "never for itself"
        );
    }

    #[test]
    fn a_task_names_its_repo_by_project_or_url_never_by_prefix() {
        // #785: `repo rm`'s sweep — the project match is the repository's name exactly, the
        // url match needs the path boundary so `o/app` does not take `o/app-x`'s tasks.
        let n = super::names_repo;
        assert!(n("o/app", "app", None));
        assert!(n("o/app", "p", Some("https://github.com/o/app/issues/3")));
        assert!(!n("o/app", "app-x", None), "a name is not a prefix");
        assert!(
            !n("o/app", "p", Some("https://github.com/o/app-x/issues/3")),
            "a url match needs the /"
        );
        assert!(!n("o/app", "p", Some("https://gitlab.com/o/app/issues/3")));
        assert!(!n("o/app", "p", None));
    }

    #[test]
    fn a_rust_worktree_on_macos_gets_packed_debuginfo_unless_the_repo_sets_it() {
        let d = tempfile::tempdir().unwrap();
        let wt = d.path();
        assert_eq!(
            super::cargo_debuginfo_line(wt, true, None),
            None,
            "no Cargo.toml"
        );
        std::fs::write(wt.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        assert_eq!(
            super::cargo_debuginfo_line(wt, true, None).as_deref(),
            Some(
                "export CARGO_PROFILE_DEV_SPLIT_DEBUGINFO=\"${CARGO_PROFILE_DEV_SPLIT_DEBUGINFO:-packed}\" CARGO_PROFILE_TEST_SPLIT_DEBUGINFO=\"${CARGO_PROFILE_TEST_SPLIT_DEBUGINFO:-packed}\""
            )
        );
        assert_eq!(
            super::cargo_debuginfo_line(wt, false, None),
            None,
            "Linux has no leak"
        );
        // A cargo home that sets it wins too: the env var would override it.
        let home = d.path().join("home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            "[profile.dev]\nsplit-debuginfo = \"off\"\n",
        )
        .unwrap();
        assert_eq!(
            super::cargo_debuginfo_line(wt, true, Some(&home)),
            None,
            "the user decides"
        );
        std::fs::create_dir(wt.join(".cargo")).unwrap();
        std::fs::write(
            wt.join(".cargo/config.toml"),
            "[profile.dev]\nsplit-debuginfo = \"unpacked\"\n",
        )
        .unwrap();
        assert_eq!(
            super::cargo_debuginfo_line(wt, true, None),
            None,
            "the repo decides"
        );
    }

    use super::*;
    use crate::program::{cursor::CURSOR_LOGIN_CAUSE, grok::GROK_SIGNIN_CAUSE};
    use crate::retire::run_retire;
    use std::collections::BTreeMap;

    /// A clone of a new bare origin whose default branch commits `REPO_READY` (`origin/HEAD`
    /// set, as a fleet checkout has it). Returns the clone.
    fn clone_with_ready(t: &Path) -> PathBuf {
        let git = |dir: &Path, args: &[&str]| {
            let st = std::process::Command::new("git")
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .current_dir(dir)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        let (origin, seed, wt) = (t.join("o.git"), t.join("seed"), t.join("wt"));
        git(
            t,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(
            t,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                seed.to_str().unwrap(),
            ],
        );
        std::fs::create_dir(seed.join(".agent-fleet")).unwrap();
        std::fs::write(seed.join(REPO_READY), "#!/bin/sh\ntouch \"$1/ready-ran\"\n").unwrap();
        git(&seed, &["add", "--chmod=+x", REPO_READY]);
        git(&seed, &["commit", "-qm", "ready"]);
        git(&seed, &["push", "-q", "origin", "HEAD:main"]);
        git(
            t,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                wt.to_str().unwrap(),
            ],
        );
        wt
    }

    /// #590: a tree's `.agent-fleet/ready.sh` runs only as committed on origin/HEAD.
    #[tokio::test]
    async fn only_the_ready_sh_committed_on_the_default_branch_runs() {
        let t = tempfile::tempdir().unwrap();
        let wt = clone_with_ready(t.path());
        assert!(repo_ready(&wt).await);
        let script = wt.join(REPO_READY);
        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        assert!(!repo_ready(&wt).await, "edited in the tree");
        let st = std::process::Command::new("git")
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-qam",
                "x",
            ])
            .current_dir(&wt)
            .status()
            .unwrap();
        assert!(st.success());
        assert!(
            !repo_ready(&wt).await,
            "committed on a branch, not on origin/HEAD"
        );
        std::fs::remove_file(&script).unwrap();
        assert!(!repo_ready(&wt).await, "none");
        let bare = t.path().join("plain");
        std::fs::create_dir_all(bare.join(".agent-fleet")).unwrap();
        std::fs::write(bare.join(REPO_READY), "#!/bin/sh\n").unwrap();
        assert!(!repo_ready(&bare).await, "not a repository");
    }

    #[test]
    fn an_agent_seen_working_counts_as_reaching_working() {
        let since = Utc::now();
        let seen = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentSeen(AgentSeen {
                agent: "agent:h/s/a".into(),
                session: "01S".into(),
                state: AgentState::Working,
            }),
        )
        .into_event();
        assert!(reached_working(
            std::slice::from_ref(&seen),
            "agent:h/s/a",
            since
        ));
        assert!(!reached_working(&[seen], "agent:h/s/b", since));
    }
    use crate::client::Client;
    pub(crate) use crate::fleet_config::tests::{CFG, cfg};
    use crate::handoff::{Tree, handoff_request, handoff_tree};
    use crate::host::Config;
    use crate::store::Store;
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    pub(crate) fn actor() -> Actor {
        Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/x".into(),
        }
    }

    /// The spawn's own host: the only writer whose `spawn.result` folds (#503).
    pub(crate) fn host_actor() -> Actor {
        Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        }
    }

    /// Finish the answer event whose id the attempt table chose, as `write_reject` does.
    fn finish_answer(
        rejects: &mut Rejects,
        id: &str,
        outcome: impl FnOnce(String) -> RejectMove,
    ) -> bool {
        let (event, _) = rejects.writing_answer(id).expect("an answer is writing");
        rejects.finish(id, outcome(event))
    }

    pub(super) fn issue(title: &str, labels: &[&str]) -> Issue {
        Issue {
            repo: "o/r".into(),
            title: title.into(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
        }
    }

    pub(crate) fn machine_host(load5: f64) -> crate::state::Host {
        crate::state::Host {
            session: String::new(),
            with_cleanup: Vec::new(),
            rotate_refused: Vec::new(),
            disk_free: 50_000_000_000,
            disk_total: 100_000_000_000,
            agents: 0,
            machine: Some(MachineStats {
                load1: load5,
                load5,
                load15: load5,
                cores: 8,
                memory_used: 1_000_000_000,
                memory_total: 32_000_000_000,
                ..Default::default()
            }),
            disk: None,
            repos: vec!["o/r".into()],
            mux_down: None,
            away: None,
            no_check: None,
            claude_untrusted: None,
            commit: None,
            behind_since: None,
            held: None,
            renames: false,
            succeeds: false,
            gives: false,
            scanned_at: None,
            heavy_running: None,
            heavy: None,
            homebrew: false,
            ts: Utc::now(),
            started: None,
            programs: Vec::new(),
        }
    }

    pub(crate) fn agy_valid(_host: &str) -> crate::state::Quota {
        let reset = Utc::now() + chrono::Duration::hours(3);
        crate::state::Quota {
            windows: vec![
                QuotaWindow {
                    name: "gemini 5h".into(),
                    used_pct: 20.0,
                    resets_at: Some(reset),
                },
                QuotaWindow {
                    name: "gemini week".into(),
                    used_pct: 20.0,
                    resets_at: Some(reset),
                },
            ],
            plan: None,
            exhausted: false,
            read_at: Utc::now(),
            ts: Utc::now(),
            exhausted_since: None,
        }
    }

    #[test]
    fn brief_render_is_one_pass_and_names_missing_tokens() {
        let mut vals: BTreeMap<String, String> =
            [("A".into(), "@@B@@".into()), ("B".into(), "bee".into())]
                .into_iter()
                .collect();
        assert_eq!(render("@@A@@ @@B@@", &vals).unwrap(), "@@B@@ bee");
        let err = render("hi @@MISSING@@ @@A@@", &vals)
            .unwrap_err()
            .to_string();
        assert!(err.contains("MISSING"), "{err}");
        vals.insert("C".into(), "see".into());
        assert_eq!(render("@@ C @@ @@C@@@@", &vals).unwrap(), "@@ C @@ see@@");
        let src = "head\n--- brief ---\n\nbody @@C@@";
        assert_eq!(brief_body(src), "body @@C@@");
        assert_eq!(brief_body("no marker"), "no marker");
    }

    #[test]
    fn reducer_tracks_and_prunes_spawns() {
        let req = |_id: &str| SpawnRequested {
            class: None,
            estimate: None,
            role: None,
            expect: None,
            name: "a".into(),
            agent: "agent:h/s/a".into(),
            host: "h".into(),
            session: "s".into(),
            repo: "o/r".into(),
            issue: Some(1),
            branch: "b".into(),
            profile: "devin".into(),
            brief: String::new(),
            level: None,
            lead: None,
            worktree: None,
            replaces: None,
            handoff: None,
            takes_name: None,
            in_place: false,
            mcp: Vec::new(),
            needs: None,
            why: String::new(),
        };
        let actor = || Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/x".into(),
        };
        let req_ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req("_a")))).into_event();
        let mut s = State::fold(std::slice::from_ref(&req_ev));
        assert_eq!(s.spawns[&req_ev.id].request.agent, "agent:h/s/a");
        assert_eq!(s.profile_of("agent:h/s/a"), Some("devin"));
        let res = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w".into()),
                error: None,
                model: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        s.apply(&res);
        assert!(s.spawns[&req_ev.id].result().unwrap().ok);
        // A later event 25 h on prunes the finished spawn.
        let mut late = Envelope::new(
            actor(),
            "p",
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/z".into(),
                reason: None,
                session: None,
            }),
        )
        .into_event();
        late.ts = res.ts + chrono::Duration::hours(25);
        s.apply(&late);
        assert!(s.spawns.is_empty());
        // A second result for the same request is ignored (s.result kept as first).
    }

    // ---------- the executor, against a fake herdr socket ----------

    /// A herdr stand-in: answers each call from a per-method script of replies (the last one
    /// repeats), records every (method, params).
    #[derive(Default)]
    pub(crate) struct Stub {
        calls: Mutex<Vec<(String, Value)>>,
        script: Mutex<BTreeMap<String, Vec<Value>>>,
        /// Runs on each call's method before the reply: a test's way to change the log mid-spawn.
        on_call: OnCall,
        /// The setup lines typed so far, after what the pane's start-up files did: the shell that
        /// tells what a start meets has run them.
        shell: Mutex<Vec<String>>,
        /// What the pane's shell runs at each prompt.
        at_prompt: Mutex<String>,
    }

    type OnCall = Mutex<Option<Box<dyn Fn(&str) + Send + Sync>>>;

    impl Stub {
        pub(crate) async fn serve(self: Arc<Self>, l: UnixListener) {
            while let Ok((s, _)) = l.accept().await {
                let f = self.clone();
                tokio::spawn(async move {
                    let (rd, mut wr) = s.into_split();
                    let Ok(Some(line)) = BufReader::new(rd).lines().next_line().await else {
                        return;
                    };
                    let req: Value = serde_json::from_str(&line).unwrap();
                    let m = req["method"].as_str().unwrap().to_string();
                    f.calls
                        .lock()
                        .unwrap()
                        .push((m.clone(), req["params"].clone()));
                    if let Some(f) = f.on_call.lock().unwrap().as_ref() {
                        f(&m);
                    }
                    if let Some(text) = req["params"]["text"].as_str() {
                        f.typed(text);
                    }
                    let reply = {
                        let mut sc = f.script.lock().unwrap();
                        // A ready claude input box: a spawn's screen reads show it unless scripted.
                        let blank =
                            json!({"result": {"type": "pane_read", "read": {"text": READY_BOX}}});
                        // herdr names a shell for every live pane and what is in front of it:
                        // here a program. Pid 1 holds no session.
                        let shell = json!({"result": {"process_info": {
                            "shell_pid": 1, "foreground_process_group_id": 7}}});
                        // A styled read draws the box's suggestion dim, so it is no draft.
                        let styled = req["params"]["format"] == "ansi";
                        let blank = match styled {
                            true => {
                                let dim = READY_BOX
                                    .replace("Try \"", "\x1b[2mTry \"")
                                    .replace("?\"", "?\"\x1b[0m");
                                json!({"result": {"type": "pane_read", "read": {"text": dim}}})
                            }
                            false => blank,
                        };
                        let q = sc.entry(m.clone()).or_insert_with(|| {
                            vec![if m == "pane.read" || m == "agent.read" {
                                blank
                            } else if m == "pane.process_info" {
                                shell
                            } else {
                                json!({})
                            }]
                        });
                        if q.len() > 1 {
                            q.remove(0)
                        } else {
                            q[0].clone()
                        }
                    };
                    let mut resp = json!({"id": "fleet", "result": reply["result"]});
                    if !reply["error"].is_null() {
                        resp["error"] = reply["error"].clone();
                    }
                    wr.write_all(format!("{resp}\n").as_bytes()).await.unwrap();
                });
            }
        }
        fn typed(&self, text: &str) {
            let mut shell = self.shell.lock().unwrap();
            if ["export ", "unset ", "set +x"]
                .iter()
                .any(|s| text.starts_with(s))
            {
                shell.push(text.into());
            }
            if !text.contains("-told") {
                return;
            }
            let late = self.at_prompt.lock().unwrap();
            let lines = format!("{}\n{late}\n{text}\n", shell.join("\n"));
            let mut sh = std::process::Command::new("/bin/sh");
            sh.args(["-c", &lines]).env_remove("CODEX_HOME");
            sh.env("HOME", crate::tmpdir::base().unwrap());
            sh.output().unwrap();
        }

        pub(crate) fn on(&self, f: impl Fn(&str) + Send + Sync + 'static) {
            *self.on_call.lock().unwrap() = Some(Box::new(f));
        }

        pub(crate) fn calls(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(m, _)| m.clone())
                .collect()
        }
    }

    fn err(code: &str) -> Value {
        json!({ "error": { "code": code, "message": code } })
    }

    fn created(wt: &str) -> Value {
        json!({ "result": {
            "type": "worktree_created",
            "root_pane": { "pane_id": "w:1" },
            "workspace": { "workspace_id": "ws1", "worktree": { "checkout_path": wt } },
            "worktree": { "path": wt } } })
    }

    pub(crate) fn ws_created(wt: &str) -> Value {
        json!({ "result": {
            "type": "workspace_created",
            "root_pane": { "pane_id": "w:2" },
            "workspace": { "workspace_id": "ws2", "worktree": { "checkout_path": wt } } } })
    }

    #[test]
    fn busy_guards_count_the_work_in_flight_and_drain_is_sticky() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("sock"), false);
        assert!(!host.is_busy() && !host.is_draining());
        let (a, b) = (host.busy_guard("a").unwrap(), host.busy_guard("b").unwrap());
        assert_eq!(host.busy_work(), ["a", "b"]);
        drop(a);
        assert_eq!(host.busy_work(), ["b"], "one left, and it is named");
        assert!(host.is_busy());
        drop(b);
        assert!(!host.is_busy());
        host.drain("test".into(), tokio::time::Instant::now());
        assert!(host.is_draining());
        assert!(
            host.busy_guard("c").is_none(),
            "no new work once a restart waits"
        );
        assert!(!host.is_busy(), "the refused guard is not counted");
    }

    pub(crate) fn host_at(dir: &Path, sock: PathBuf, stuck_act: bool) -> Arc<Host> {
        host_of(dir, host_cfg(dir, sock, stuck_act))
    }

    /// A host that acts hands work off, and a handoff request is never spooled (#640): it gets
    /// a hub that takes every write. Any other host keeps the unreachable one.
    fn hub_of(stuck_act: bool) -> String {
        if !stuck_act {
            return "http://127.0.0.1:1".into();
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/events",
            axum::routing::post(|| async { axum::Json(json!({"duplicate": false})) }),
        );
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    pub(crate) fn host_of(dir: &Path, cfg: Config) -> Arc<Host> {
        let cfg_act = cfg.stuck_act;
        Arc::new(Host::new(
            cfg,
            Client::new(&hub_of(cfg_act), "t".into(), dir.join("spool.jsonl")),
            Store::open(&dir.join("replica.db")).unwrap(),
        ))
    }

    pub(crate) fn host_cfg(dir: &Path, sock: PathBuf, stuck_act: bool) -> Config {
        Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(sock),
            replica: dir.join("replica.db"),
            data_dir: dir.to_path_buf(),
            repos: Vec::new(),
            checkouts: [("o/r".to_string(), dir.join("co"))].into_iter().collect(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act,
            scratch: None,
        }
    }

    /// The fleet.toml the host resolves profiles from — the request only names the profile.
    const HOST_CFG: &str = r#"
session = "s"
brief = "b.md"
[profiles.devin]
kind = "devin"
prefix = "dv-"
fallback = "sonnet"
[profiles.sonnet]
kind = "claude"
args = ["--model", "sonnet"]
unset_env = ["SCRUB_ME"]
prefix = "s-"
[[rules]]
profile = "devin"
"#;

    /// #3346: a start that showed no turn names the trust too, where the config still asks.
    #[test]
    fn a_failed_start_names_the_trust_only_where_claude_would_still_ask() {
        let dir = tempfile::tempdir().unwrap();
        let prof = |kind: &str| -> Profile {
            toml::from_str(&format!(
                "kind = \"{kind}\"\nenv = {{ CLAUDE_CONFIG_DIR = \"{}\" }}",
                dir.path().join("none").display()
            ))
            .unwrap()
        };
        let said = trust_unasked(&prof("claude"), dir.path());
        assert!(said.starts_with(CLAUDE_TRUST_CAUSE), "{said}");
        assert_eq!(trust_unasked(&prof("codex"), dir.path()), "");
    }

    pub(crate) fn fleet_toml(dir: &Path) {
        let d = dir.join(".agent-fleet");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("fleet.toml"), HOST_CFG).unwrap();
    }

    /// A git checkout dir with one commit and an `origin/main` ref.
    pub(crate) fn checkout(dir: &Path) -> PathBuf {
        let co = dir.join("co");
        std::fs::create_dir_all(&co).unwrap();
        for args in [
            vec!["init", "-b", "main"],
            vec!["config", "maintenance.auto", "false"],
            vec![
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "--allow-empty",
                "-m",
                "x",
            ],
        ] {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(&args)
                .status()
                .unwrap();
            assert!(st.success());
        }
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["update-ref", "refs/remotes/origin/main", "HEAD"])
            .status()
            .unwrap();
        assert!(st.success());
        fleet_toml(&co);
        co
    }

    const RUN: &str = "run";

    pub(crate) fn busy(host: &Host) -> Busy<'_> {
        host.busy_guard("test").unwrap()
    }

    pub(crate) const OLD_SPAWN: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

    pub(crate) fn req(wt: Option<String>) -> SpawnRequested {
        SpawnRequested {
            class: None,
            estimate: None,
            role: None,
            expect: None,
            name: "dv-7".into(),
            agent: "agent:h/s/dv-7".into(),
            host: "h".into(),
            session: "s".into(),
            repo: "o/r".into(),
            issue: Some(7),
            branch: "dv-7".into(),
            profile: "devin".into(),
            brief: "do it".into(),
            level: Some(Level::Implementer),
            lead: Some("agent:h/s/me".into()),
            worktree: wt,
            replaces: None,
            handoff: None,
            takes_name: None,
            in_place: false,
            mcp: Vec::new(),
            needs: None,
            why: "t".into(),
        }
    }

    #[test]
    fn an_orphans_last_owner_alone_is_not_transfer_authority() {
        let old_agent = "agent:h/s/dv-7";
        let task = "task:r/7";
        let mut s = State::default();
        for e in spawned_old(old_agent) {
            s.apply(&e);
        }
        let assigned = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old_agent.into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old_agent.into(),
                lead: None,
            }),
        )
        .task(task)
        .into_event();
        s.apply(&assigned);
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: old_agent.into(),
                },
                "p",
                Known::TaskUnassigned(TaskUnassigned { reason: None }),
            )
            .task(task)
            .re(&assigned.id)
            .into_event(),
        );
        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.issue = None;
        r.replaces = Some(old_agent.into());
        assert!(
            !handoff_transferable(&s, &r, task, "host:h"),
            "without the handoff's successful proof the orphan is not the replacement's to take"
        );
    }

    /// #746: a handoff's old issue id is also the spawn's own task id. An orphan an earlier
    /// same-id incarnation released is not this handoff's to take, however close to it.
    pub(crate) fn earlier_orphan_state(secs_before_since: i64) -> (State, SpawnRequested, String) {
        let old_agent = "agent:h/s/dv-7";
        let t0 = Utc::now();
        let second_at = t0 + chrono::Duration::hours(1);
        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.replaces = Some(old_agent.into());
        let task = spawn_task(&r).unwrap();
        let mut second = spawned_old(old_agent);
        second[0].ts = second_at;
        second[1].ts = second_at + chrono::Duration::seconds(1);
        let mut asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        asked.ts = second_at + chrono::Duration::seconds(2);
        let mut answered = replacement_answered(&asked, &r);
        answered.ts = second_at + chrono::Duration::seconds(3);
        let mut s = State::default();
        for e in second.iter().chain([&asked, &answered]) {
            s.apply(e);
        }
        let since = s.current_handoff_target_of_request(&r).unwrap().1.since;
        let assigned = task_assign(old_agent, &task).into_event();
        let mut release = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old_agent.into(),
            },
            "p",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .task(&task)
        .re(&assigned.id)
        .into_event();
        release.ts = since - chrono::Duration::seconds(secs_before_since);
        s.apply(&assigned);
        s.apply(&release);
        (s, r, task)
    }

    #[test]
    fn the_spawns_own_task_is_not_transferred_when_an_earlier_incarnation_orphaned_it() {
        let (s, r, task) = earlier_orphan_state(3600);
        assert!(!handoff_transferable(&s, &r, &task, "host:h"));
        assert!(handoff_moves(&s, &r).tasks.is_empty());
    }

    #[tokio::test]
    async fn a_briefs_title_from_the_log_is_cleaned_and_cut() {
        let (_, r, _) = earlier_orphan_state(3600);
        let own = title_task_id(&r.repo, &r.name);
        let long = format!("a\u{202e}b{}", "x".repeat(300));
        let mut s = State::default();
        let task = crate::state::task_for_test(
            "r",
            &long,
            crate::event::TaskState::Working,
            Some(r.agent.clone()),
            Utc::now(),
        );
        s.tasks.insert(own, task);
        let got = task_title(&s, &spawn_of(r)).await;
        assert_eq!(got, format!("ab{}", "x".repeat(198)));
    }

    /// #722: a `--title` agent has no issue to read a title from; its handoff's brief takes the
    /// title of its own task, and a replacement's next handoff that of the task it took over.
    #[tokio::test]
    async fn a_title_agents_handoff_keeps_its_task_title() {
        let mut s = State::default();
        let mut r = req(None);
        r.issue = None;
        r.name = "h-beta".into();
        r.agent = "agent:h/s/h-beta".into();
        let own = title_task_id(&r.repo, &r.name);
        s.tasks.insert(
            own.clone(),
            crate::state::task_for_test(
                "r",
                "make BETA.txt",
                crate::event::TaskState::Working,
                Some(r.agent.clone()),
                Utc::now(),
            ),
        );
        assert_eq!(task_title(&s, &spawn_of(r.clone())).await, "make BETA.txt");
        // The replacement has no issue and no task of its own, but owns h-beta's now.
        let mut next = r;
        next.name = "s-beta".into();
        next.agent = "agent:h/s/s-beta".into();
        next.replaces = Some("01OLD".into());
        s.tasks.insert(
            own,
            crate::state::task_for_test(
                "r",
                "make BETA.txt",
                crate::event::TaskState::Working,
                Some(next.agent.clone()),
                Utc::now(),
            ),
        );
        assert_eq!(task_title(&s, &spawn_of(next)).await, "make BETA.txt");
    }

    /// #743: what closing a pane stops: the shells anywhere under the agent program (codex's
    /// sit under a node wrapper), not the program itself, its MCP servers, or what runs under
    /// those shells.
    #[test]
    fn background_shells_are_the_agent_programs_own_shells() {
        let p = |ppid, name: &str, args: &str| crate::scan::Proc {
            ppid,
            name: name.into(),
            args: Some(args.into()),
            ..Default::default()
        };
        let procs = crate::scan::Procs(
            [
                (10, p(1, "zsh", "-zsh")),
                (11, p(10, "claude", "claude")),
                (12, p(11, "zsh", "/bin/zsh -c cargo watch")),
                (13, p(12, "cargo", "cargo watch")),
                (14, p(11, "sh", "sh -c npx some-mcp")),
                (15, p(11, "node", "node server.js")),
                (16, p(14, "bash", "bash -c inside-mcp")),
                (20, p(1, "bash", "bash -c other")),
                (30, p(1, "zsh", "-zsh")),
                (31, p(30, "node", "node codex.js")),
                (32, p(31, "codex", "codex")),
                (33, p(32, "bash", "bash -lc make test")),
            ]
            .into(),
        );
        assert_eq!(
            background_shells(&procs, 10),
            ["zsh(12) /bin/zsh -c cargo watch"]
        );
        assert_eq!(
            background_shells(&procs, 30),
            ["bash(33) bash -lc make test"]
        );
        // #762: pids reused mid-read close a parent cycle through the pane shell; the walk ends.
        let cycle = crate::scan::Procs(
            [
                (40, p(42, "zsh", "-zsh")),
                (41, p(40, "claude", "claude")),
                (42, p(41, "node", "node x.js")),
                (43, p(42, "bash", "bash -c job")),
            ]
            .into(),
        );
        assert_eq!(background_shells(&cycle, 40), ["bash(43) bash -c job"]);
        assert!(background_shells(&procs, 99).is_empty());
    }

    #[tokio::test]
    async fn run_retire_passes_the_worktree_and_reports_a_refusal() {
        let d = tempfile::tempdir().unwrap();
        let sh = d.path().join("r.sh");
        crate::write_script(
            &sh,
            "#!/bin/sh\necho \"$1\" > \"$1/seen\"\n[ -e \"$1/dirty\" ] && { echo 'has uncommitted work' >&2; exit 1; }\nexit 0\n",
        );
        // The checkout is a git repository: the retire locks live in its common dir.
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(d.path())
                .status()
                .unwrap()
                .success()
        );
        let wt = d.path().join("wt");
        std::fs::create_dir(&wt).unwrap();
        let scratch = crate::tmpdir::dir("agent:h/s/a").unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        run_retire(
            d.path(),
            wt.to_str().unwrap(),
            "r.sh",
            "origin/main",
            "agent:h/s/a",
            &[],
            &[],
            &[],
            false,
            &[],
            &[],
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(wt.join("seen")).unwrap().trim(),
            wt.to_str().unwrap()
        );
        // A close-retire can end minutes after the pane closed, when a respawn of the same
        // name may already use the dir: the pane close removed it, the retire leaves it be.
        assert!(
            scratch.exists(),
            "the close-retire leaves the scratch alone"
        );
        std::fs::write(wt.join("dirty"), "").unwrap();
        let e = run_retire(
            d.path(),
            wt.to_str().unwrap(),
            "r.sh",
            "origin/main",
            "agent:h/s/a",
            &[],
            &[],
            &[],
            false,
            &[],
            &[],
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(e.contains("uncommitted"), "{e}");
        let e = run_retire(
            d.path(),
            wt.to_str().unwrap(),
            "missing.sh",
            "origin/main",
            "agent:h/s/a",
            &[],
            &[],
            &[],
            false,
            &[],
            &[],
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(e.contains("not in"), "{e}");
    }
    fn answered(mut r: SpawnRequested, agent: &str, wt: &str, secs: i64) -> Spawn {
        r.agent = agent.into();
        let mut s = spawn_of(r);
        s.since = Utc::now() + chrono::Duration::seconds(secs);
        s.set_result_for_test(Some(SpawnResult {
            branch: None,
            agent: agent.into(),
            ok: true,
            pane: None,
            worktree: Some(wt.into()),
            error: None,
            model: None,
        }));
        s
    }
    fn state_with(spawns: Vec<Spawn>) -> State {
        let mut s = State::default();
        for (i, sp) in spawns.into_iter().enumerate() {
            s.spawns.insert(format!("e{i}"), sp);
        }
        s
    }

    /// Fixtures only: give the spawn at `e<n>` the handoff proof its replacement's events
    /// would have folded in a real log.
    fn prove_handoff(s: &mut State, target: usize, by: &str) {
        s.spawns.get_mut(&format!("e{target}")).unwrap().handoff =
            crate::handoff::Handoff::Replaced {
                by: by.into(),
                old_closed: true,
                name: Default::default(),
            };
    }
    #[test]
    fn retire_target_is_the_worktree_the_fleet_made_for_the_agent() {
        let s = state_with(vec![answered(req(None), "agent:h/s/a", "/w/a", 0)]);
        assert_eq!(
            s.retire_target("agent:h/s/a", "h"),
            Some(("o/r".into(), "/w/a".into(), Some(7)))
        );
        assert_eq!(s.retire_target("agent:h/s/a", "other"), None);
        assert_eq!(s.retire_target("agent:h/s/nobody", "h"), None);
    }
    /// #638: a path string is not unique across hosts.
    #[test]
    fn retire_target_ignores_a_same_path_tree_on_another_host() {
        let mut maker = req(None);
        maker.host = "h1".into();
        let mut other = req(Some("/w/a".into()));
        other.host = "h2".into();
        let s = state_with(vec![
            answered(maker, "agent:h1/s/m", "/w/a", 0),
            answered(other, "agent:h2/s/a", "/w/a", 1),
        ]);
        // h2's checkout was not made by the fleet: h1's maker proves nothing there
        assert_eq!(s.retire_target("agent:h2/s/a", "h2"), None);
        // and h2's agent holding the same string does not hold h1's tree
        assert!(s.retire_target("agent:h1/s/m", "h1").is_some());
    }
    /// #196: a failed spawn whose undo left its tree answers with that tree; retire reaches it.
    /// A failed answer with no tree (every writer today) names nothing.
    #[test]
    fn retire_target_reaches_the_tree_a_failed_spawn_left() {
        let mut left = answered(req(None), "agent:h/s/a", "/w/a", 0);
        left.set_result_for_test(Some(SpawnResult {
            branch: None,
            agent: "agent:h/s/a".into(),
            ok: false,
            pane: None,
            worktree: Some("/w/a".into()),
            error: Some("agent.wait: agent_not_running".into()),
            model: None,
        }));
        let s = state_with(vec![left]);
        assert_eq!(
            s.retire_target("agent:h/s/a", "h"),
            Some(("o/r".into(), "/w/a".into(), Some(7)))
        );
        let mut bare = answered(req(None), "agent:h/s/b", "/w/b", 0);
        bare.set_result_for_test(Some(SpawnResult {
            branch: None,
            agent: "agent:h/s/b".into(),
            ok: false,
            pane: None,
            worktree: None,
            error: Some("x".into()),
            model: None,
        }));
        assert_eq!(
            state_with(vec![bare]).retire_target("agent:h/s/b", "h"),
            None
        );
    }
    #[test]
    fn retire_target_skips_a_tree_the_fleet_did_not_make() {
        // spawned into an existing directory (a main checkout, say): nobody here made it
        let s = state_with(vec![answered(
            req(Some("/main".into())),
            "agent:h/s/a",
            "/main",
            0,
        )]);
        assert_eq!(s.retire_target("agent:h/s/a", "h"), None);
    }
    /// #569: a READY reviewer borrows its author's tree; it never owns it.
    fn borrowing_reviewer(secs: i64) -> Spawn {
        let mut r = req(Some("/w".into()));
        r.name = "s-rv12-01234567".into();
        r.profile = "sonnet".into();
        r.why =
            "agent:h/s/dv READY o/r#12 at 01234567; profile devin has review = \"sonnet\"".into();
        let mut sp = answered(r, "agent:h/s/s-rv12-01234567", "/w", secs);
        sp.by = "host:h".into();
        assert!(crate::state::borrowed(&State::default(), &sp));
        sp
    }
    #[test]
    fn a_borrowing_reviewer_never_owns_the_author_s_tree() {
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/w", 0),
            borrowing_reviewer(10),
        ]);
        let rv = "agent:h/s/s-rv12-01234567";
        assert_eq!(
            s.retire_target(rv, "h"),
            None,
            "never the reviewer's to retire"
        );
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            None,
            "answered, its pane not up yet: starting in the tree"
        );
        let up = crate::state::Agent {
            bg_job: false,
            host: "h".into(),
            kind: Some("claude".into()),
            pane: None,
            state: AgentState::Working,
            since: Utc::now(),
            worked: None,
            finished: None,
            session: String::new(),
            life: String::new(),
            usage: None,
        };
        s.agents.insert(rv.into(), up);
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            None,
            "the reviewer is up in the tree"
        );
        s.agents.remove(rv);
        s.agents
            .insert_away(rv.into(), Utc::now() + chrono::Duration::seconds(20));
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            Some(("o/r".into(), "/w".into(), Some(7))),
            "a reviewer that is down holds nothing: still the author's"
        );
    }
    #[test]
    fn retire_block_names_the_holder_and_why_it_holds_the_tree() {
        use crate::state::{RetireBlock, TreeHolder};

        let rv = "agent:h/s/s-rv12-01234567";
        let s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/w", 0),
            borrowing_reviewer(10),
        ]);
        assert_eq!(
            s.retire_block("agent:h/s/dv", "h"),
            Some(RetireBlock::Held(TreeHolder::BorrowingReviewer(rv.into())))
        );

        let mut up = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/w", 0),
            answered(req(Some("/w".into())), "agent:h/s/x", "/w", 10),
        ]);
        up.agents.insert("agent:h/s/x".into(), live_agent());
        assert_eq!(
            up.retire_block("agent:h/s/dv", "h"),
            Some(RetireBlock::Held(TreeHolder::UpInTree(
                "agent:h/s/x".into()
            )))
        );

        let landing = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/w", 0),
            answered(req(Some("/w".into())), "agent:h/s/x", "/w", 10),
        ]);
        assert_eq!(
            landing.retire_block("agent:h/s/dv", "h"),
            Some(RetireBlock::Held(TreeHolder::NewerHandoff(
                "agent:h/s/x".into()
            ))),
            "answered but not up yet: the newer handoff holds the tree"
        );
    }

    #[test]
    fn retire_block_splits_no_fleet_made_tree_from_no_tree_here() {
        use crate::state::RetireBlock;

        let existing = state_with(vec![answered(
            req(Some("/main".into())),
            "agent:h/s/dv",
            "/main",
            0,
        )]);
        assert_eq!(
            existing.retire_block("agent:h/s/dv", "h"),
            Some(RetireBlock::NotFleetMade("/main".into()))
        );
        assert_eq!(
            existing.retire_block("agent:h/s/dv", "other"),
            Some(RetireBlock::NoWorktree)
        );
    }

    #[test]
    fn a_tree_the_fleet_did_not_make_is_the_cause_even_when_two_agents_are_up() {
        use crate::state::RetireBlock;

        let mut s = state_with(vec![
            answered(req(Some("/main".into())), "agent:h/s/a", "/main", 0),
            answered(req(Some("/main".into())), "agent:h/s/x", "/main", 10),
        ]);
        s.agents.insert("agent:h/s/a".into(), live_agent());
        s.agents.insert("agent:h/s/x".into(), live_agent());
        for agent in ["agent:h/s/a", "agent:h/s/x"] {
            assert_eq!(
                s.retire_block(agent, "h"),
                Some(RetireBlock::NotFleetMade("/main".into())),
                "retiring the other agent can never make this tree the fleet's"
            );
        }
    }

    /// #617: a reviewer borrowing the submodule checkout inside the author's tree still holds
    /// that tree: retiring the author would remove the checkout from under the reviewer.
    #[test]
    fn a_borrowing_reviewer_in_a_submodule_holds_the_author_s_tree() {
        let mut rv = borrowing_reviewer(10);
        rv.request.worktree = Some("/w/src/platform".into());
        rv.result_mut_for_test().unwrap().worktree = Some("/w/src/platform".into());
        let mut s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), rv]);
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);
        let rv = "agent:h/s/s-rv12-01234567";
        s.agents
            .insert_away(rv.into(), Utc::now() + chrono::Duration::seconds(20));
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            Some(("o/r".into(), "/w".into(), Some(7))),
            "once the reviewer is down the author's tree is its own again"
        );
    }

    /// Canonical and recorded path spellings can differ across a symlinked component. The
    /// reviewer spawn's own author metadata still proves which tree it borrowed.
    #[test]
    fn a_borrowing_reviewer_holds_the_tree_named_in_its_spawn_even_across_path_spelling() {
        let mut rv = borrowing_reviewer(10);
        rv.request.worktree = Some("/private/w/src/platform".into());
        rv.result_mut_for_test().unwrap().worktree = Some("/private/w/src/platform".into());
        let s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), rv]);
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);
    }

    /// #617: containment is by path components, never a string prefix: a nested worktree holds
    /// its outer tree, while a sibling whose name only starts with the tree's does not.
    #[test]
    fn path_containment_holds_a_nested_tree_but_not_a_sibling_prefix() {
        let nested = answered(
            req(Some("/w/nested".into())),
            "agent:h/s/x",
            "/w/nested",
            10,
        );
        let s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), nested]);
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);

        let sibling = answered(
            req(Some("/w2/src/platform".into())),
            "agent:h/s/x",
            "/w2/src/platform",
            10,
        );
        let s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), sibling]);
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            Some(("o/r".into(), "/w".into(), Some(7)))
        );
    }

    /// #617: the written-not-answered window holds the author's tree for a nested checkout too:
    /// the reviewer's pane may still be about to open there.
    #[test]
    fn an_unanswered_borrowing_reviewer_in_a_submodule_holds_the_author_s_tree() {
        let mut rv = borrowing_reviewer(10);
        rv.request.worktree = Some("/w/src/platform".into());
        rv.set_result_for_test(None);
        let s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), rv]);
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);
    }

    /// #569: written, not answered yet: the reviewer is about to open in the tree.
    #[test]
    fn an_unanswered_borrowing_reviewer_holds_the_author_s_tree() {
        let mut rv = borrowing_reviewer(10);
        rv.set_result_for_test(None);
        let s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), rv]);
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);
    }
    /// #569: a handoff of a borrowing reviewer (quota, stuck) borrows too: it never takes the
    /// author's tree over.
    #[test]
    fn a_handoff_of_a_borrowing_reviewer_still_borrows() {
        let rv = "agent:h/s/s-rv12-01234567";
        let mut r = req(Some("/w".into()));
        r.name = "x-rv12".into();
        r.replaces = Some(rv.into());
        r.why = format!("handoff: {rv} -> x-rv12");
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/w", 0),
            borrowing_reviewer(10),
            answered(r, "agent:h/s/x-rv12", "/w", 20),
        ]);
        prove_handoff(&mut s, 1, "agent:h/s/x-rv12");
        s.agents
            .insert_away(rv.into(), Utc::now() + chrono::Duration::seconds(15));
        let h = crate::state::find_spawn(&s, "agent:h/s/x-rv12").unwrap();
        assert!(
            crate::state::borrowed(&s, h),
            "follows replaces to the reviewer"
        );
        assert_eq!(s.retire_target("agent:h/s/x-rv12", "h"), None);
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            None,
            "the replacement is answered and not down: it holds the tree"
        );
        s.agents.insert_away(
            "agent:h/s/x-rv12".into(),
            Utc::now() + chrono::Duration::seconds(30),
        );
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            Some(("o/r".into(), "/w".into(), Some(7)))
        );
    }
    /// A tree on host `h` as its scan reports it.
    pub(crate) fn scanned(s: &mut State, co: &Path, tree: &Path, branch: &str, dirty: u32) {
        let path = tree.to_string_lossy().into_owned();
        s.worktrees.insert(
            crate::state::worktree_key("h", &path),
            crate::state::Worktree {
                state: crate::event::WorktreeState {
                    host: "h".into(),
                    path,
                    repo: co.to_string_lossy().into_owned(),
                    branch: Some(branch.into()),
                    head: "x".into(),
                    unpushed: 0,
                    dirty,
                    dirty_submodules: 0,
                    files: Vec::new(),
                    last_commit: Utc::now(),
                    in_main: false,
                    herdr: true,
                },
                since: Utc::now(),
                orphaned: None,
            },
        );
    }

    /// An agent up on `h` whose pane's cwd is `cwd`.
    pub(crate) fn up_in(s: &mut State, id: &str, pane: &str, cwd: &Path) {
        s.agents.insert(
            id.into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: Some("claude".into()),
                pane: Some(pane.into()),
                state: AgentState::Working,
                since: Utc::now(),
                worked: Some(Utc::now()),
                finished: None,
                session: String::new(),
                usage: Some(crate::state::Usage {
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some(cwd.to_string_lossy().into_owned()),
                    ts: Utc::now(),
                    behind: None,
                }),
            },
        );
    }

    /// #779: a checkout `co` with a live linked tree `live` (branch `other`) that a fleet spawn
    /// of `dv-8` (now down) made, and agent `dv-7`, its pane in `live`, whose recorded tree
    /// `gone` (branch `dv-7`) was removed half an hour after it landed. The fold has the host's
    /// scan, both spawns, and the agent up.
    pub(crate) fn gone_tree(dir: &Path) -> (PathBuf, PathBuf, PathBuf, Spawn, State) {
        let co = checkout(dir);
        std::fs::write(co.join(".agent-fleet/b.md"), "do @@NAME@@").unwrap();
        let real = |p: PathBuf| PathBuf::from(crate::scan::real(&p.to_string_lossy()));
        let (live, gone) = (
            real(dir.to_path_buf()).join("live"),
            real(dir.to_path_buf()).join("gone"),
        );
        let git = |args: &[&str]| {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            live.to_str().unwrap(),
        ]);
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "dv-7",
            gone.to_str().unwrap(),
        ]);
        std::fs::remove_dir_all(&gone).unwrap();
        let at = |old: SpawnRequested, wt: &Path| {
            let mut sp = spawn_of(old.clone());
            sp.since = Utc::now() - chrono::Duration::minutes(40);
            sp.set_result_for_test(Some(SpawnResult {
                branch: None,
                agent: old.agent.clone(),
                ok: true,
                pane: Some("w:7".into()),
                worktree: Some(wt.to_string_lossy().into_owned()),
                error: None,
                model: None,
            }));
            sp.set_answered_for_test(Some(sp.since));
            sp
        };
        let mut maker = req(None);
        maker.name = "dv-8".into();
        maker.agent = "agent:h/s/dv-8".into();
        maker.branch = "other".into();
        let mut s = State::default();
        s.spawns.insert("01MAKER".into(), at(maker, &live));
        let sp = at(req(Some(gone.to_string_lossy().into_owned())), &gone);
        s.spawns.insert(OLD_SPAWN.into(), sp.clone());
        scanned(&mut s, &co, &co, "main", 0);
        scanned(&mut s, &co, &live, "other", 0);
        up_in(&mut s, "agent:h/s/dv-7", "w:9", &live);
        (co, live, gone, sp, s)
    }

    /// The handoff request `handoff_request` builds for the fixture's `dv-7`.
    pub(crate) fn handed(s: &State, sp: &Spawn) -> SpawnRequested {
        let b = tempfile::tempdir().unwrap();
        std::fs::write(b.path().join("b.md"), "do @@NAME@@").unwrap();
        handoff_request(s, &cfg(CFG).unwrap(), b.path(), sp, "sonnet", "", "", None).unwrap()
    }

    /// The replacement's request for the fixture, as the host executes it.
    fn replacement(s: &State, sp: &Spawn, tree: Tree) -> SpawnRequested {
        let mut r = handed(s, sp);
        handoff_tree(s, sp, &mut r, &tree, false).unwrap();
        r.replaces = Some(sp.request.agent.clone());
        r
    }

    /// #2227: the host starts no root coordinator while that sits in a chat.
    #[tokio::test]
    async fn no_root_coordinator_is_started_while_it_sits_in_a_chat() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let seat = crate::seat::Seat {
            version: 1,
            attempt: "one".into(),
            at: crate::seat::At::Seated {
                place: crate::seat::Place {
                    session: "s".into(),
                    program: "claude".into(),
                    url: "u".into(),
                    token_file: "t".into(),
                },
                thread: "th".into(),
            },
        };
        crate::seat::write(&host.cfg.data_dir, &seat).unwrap();
        let mut r = req(None);
        r.name = "coordinator".into();
        r.agent = "agent:h/s/coordinator".into();
        r.level = Some(Level::RootCoordinator);
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let res = result(&host).unwrap();
        assert!(!res.ok);
        let why = res.error.unwrap_or_default();
        assert!(why.contains(crate::seat::MOVED), "{why}");
    }

    /// #779 I5: the host checks a handed-over tree itself: a linked worktree of its checkout
    /// of the repo, by absolute path, that the fold lets go.
    #[tokio::test]
    async fn the_host_checks_a_handed_tree_itself() {
        let elsewhere = tempfile::tempdir().unwrap();
        let cases: [(&str, &str); 4] = [
            ("live", ""),
            ("co", "is no linked worktree"),
            ("elsewhere", "is no linked worktree"),
            ("relative", "no such worktree"),
        ];
        for (case, why) in cases {
            let dir = tempfile::tempdir().unwrap();
            let (co, live, _gone, sp, s) = gone_tree(dir.path());
            let mut r = replacement(&s, &sp, Tree::At(live.to_string_lossy().into()));
            r.worktree = Some(match case {
                "live" => live.to_string_lossy().into_owned(),
                "co" => co.to_string_lossy().into_owned(),
                "elsewhere" => elsewhere.path().to_string_lossy().into_owned(),
                _ => "live".to_string(),
            });
            let (host, _stub) = run(
                dir.path(),
                &[("workspace.create", vec![created(live.to_str().unwrap())])],
            )
            .await;
            execute(
                &host,
                "req1",
                &spawn_of(r),
                &s,
                busy(&host),
                &mut Default::default(),
            )
            .await;
            let res = result(&host).unwrap();
            if why.is_empty() {
                assert!(res.ok, "{case}: {res:?}");
            } else {
                let e = res.error.clone().unwrap_or_default();
                assert!(!res.ok && e.contains(why), "{case}: {res:?}");
            }
        }
    }

    /// #779: `handoff --fresh` asks for no tree, and the host makes a new one on the agent's
    /// branch, which git first frees from the gone tree.
    #[tokio::test]
    async fn a_fresh_handoff_gets_a_new_worktree_on_the_agents_branch() {
        let dir = tempfile::tempdir().unwrap();
        let (co, _live, gone, sp, s) = gone_tree(dir.path());
        let r = replacement(&s, &sp, Tree::Fresh);
        assert_eq!(r.worktree, None);

        let wt = dir.path().join("new");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let begun = crate::treelock::unfinished_add(&co);
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &s,
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(begun.exists(), "another add under way");

        let res = result(&host).unwrap();
        assert!(res.ok, "{res:?}");
        assert_eq!(res.worktree, Some(crate::scan::real(&wt.to_string_lossy())));
        let calls = stub.calls.lock().unwrap().clone();
        let create = &calls
            .iter()
            .find(|(m, _)| m == "worktree.create")
            .unwrap()
            .1;
        assert_eq!(create["branch"], "dv-7", "{create}");
        // Not herdr's default path for the branch, the gone tree's own: there herdr answers
        // with the workspace still open on it (seen live, #779).
        assert_eq!(
            create["path"],
            gone.parent()
                .unwrap()
                .join("s-7")
                .to_string_lossy()
                .as_ref(),
            "{create}"
        );
        let list = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["worktree", "list"])
            .output()
            .unwrap();
        let list = String::from_utf8_lossy(&list.stdout);
        assert!(!list.contains(gone.to_str().unwrap()), "its record: {list}");
    }

    /// #779 I4 and minor: on the host a fresh handoff never reaches `reclaim`, refuses a branch
    /// checked out in a live tree, and continues a branch only origin has.
    #[tokio::test]
    async fn a_fresh_handoff_keeps_the_agents_branch() {
        let git = |co: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(co)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        // A create that fails leaves the branch and its tree as they were: no reclaim.
        let dir = tempfile::tempdir().unwrap();
        let (co, _live, _gone, sp, s) = gone_tree(dir.path());
        let tip = git(&co, &["rev-parse", "dv-7"]);
        let r = replacement(&s, &sp, Tree::Fresh);
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![err("already exists")])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(r.clone()),
            &s,
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(!result(&host).unwrap().ok);
        assert_eq!(git(&co, &["rev-parse", "dv-7"]), tip, "the branch is kept");

        // Checked out in a live tree: refused before any create.
        let dir = tempfile::tempdir().unwrap();
        let (co, _live, _gone, sp, s) = gone_tree(dir.path());
        let r = replacement(&s, &sp, Tree::Fresh);
        let held = dir.path().join("held");
        git(&co, &["worktree", "prune"]);
        git(
            &co,
            &["worktree", "add", "-q", held.to_str().unwrap(), "dv-7"],
        );
        let (host, stub) = run(dir.path(), &[]).await;
        execute(
            &host,
            "req1",
            &spawn_of(r.clone()),
            &s,
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let res = result(&host).unwrap();
        assert!(
            res.error
                .as_deref()
                .unwrap_or_default()
                .contains("dv-7 is checked out in"),
            "{res:?}"
        );
        assert!(
            !stub
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|(m, _)| m == "worktree.create")
        );

        // Only origin has it: the new tree continues origin's branch.
        let dir = tempfile::tempdir().unwrap();
        let (co, _live, _gone, sp, s) = gone_tree(dir.path());
        git(&co, &["worktree", "prune"]);
        git(
            &co,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "--allow-empty",
                "-q",
                "-m",
                "work",
            ],
        );
        let work = git(&co, &["rev-parse", "HEAD"]);
        git(&co, &["update-ref", "refs/remotes/origin/dv-7", &work]);
        git(&co, &["reset", "-q", "--hard", "HEAD~1"]);
        git(&co, &["branch", "-D", "dv-7"]);
        let wt = dir.path().join("new");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(replacement(&s, &sp, Tree::Fresh)),
            &s,
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        assert_eq!(
            git(&co, &["rev-parse", "dv-7"]),
            work,
            "local dv-7 starts at origin's"
        );
    }

    /// `undo` of a spawn whose multiplexer cannot take its tree: what was made goes, what
    /// was added since stays.
    #[tokio::test]
    async fn a_failed_spawn_keeps_what_was_added_to_its_tree_and_branch() {
        for case in [
            "untouched",
            "reviewer",
            "committed",
            "unnoted",
            "dirty",
            "elsewhere",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let (host, _stub) = run(dir.path(), &[("worktree.remove", vec![err("busy")])]).await;
            let tree = dir.path().join("tree");
            let at = |dir: &Path, args: &[&str]| {
                let out = std::process::Command::new("git")
                    .arg("-C")
                    .arg(dir)
                    .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                    .args(args)
                    .output()
                    .unwrap();
                assert!(out.status.success(), "git {args:?}");
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            };
            at(
                &co,
                &["worktree", "add", "-b", "dv-7", tree.to_str().unwrap()],
            );
            let sha = at(&tree, &["rev-parse", "HEAD"]);
            let mut made = Made {
                workspace: Some("ws1".into()),
                worktree: Some(tree.to_string_lossy().into_owned()),
                branch: "dv-7".into(),
                sha: Some(sha.clone()),
                fresh: true,
                ..Made::default()
            };
            match case {
                "reviewer" => {
                    at(&tree, &["checkout", "-q", "--detach"]);
                    made.detached = Some(sha);
                }
                "committed" => {
                    at(&tree, &["commit", "--allow-empty", "-m", "work"]);
                }
                "unnoted" => made.sha = None,
                "dirty" => std::fs::write(tree.join("work"), "w").unwrap(),
                "elsewhere" => {
                    at(&tree, &["checkout", "-q", "-b", "other"]);
                }
                _ => {}
            }
            undo(&host, &req(None), &made).await;
            let tree_stays = matches!(case, "dirty" | "elsewhere");
            let branch_stays = tree_stays || matches!(case, "committed" | "unnoted");
            assert_eq!(tree.exists(), tree_stays, "{case}: the tree");
            assert_eq!(
                !at(&co, &["branch", "--list", "dv-7"]).is_empty(),
                branch_stays,
                "{case}: the branch"
            );
        }
    }

    /// A multiplexer that agrees removes by force: it is asked only about a tree already proved.
    #[tokio::test]
    async fn a_failed_spawn_asks_the_multiplexer_to_remove_only_a_proved_tree() {
        for case in ["clean", "dirty", "elsewhere"] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let ok = json!({ "result": {} });
            let (host, stub) = run(dir.path(), &[("worktree.remove", vec![ok])]).await;
            let tree = dir.path().join("tree");
            let at = |dir: &Path, args: &[&str]| {
                let out = std::process::Command::new("git")
                    .arg("-C")
                    .arg(dir)
                    .args(args)
                    .output()
                    .unwrap();
                assert!(out.status.success(), "git {args:?}");
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            };
            at(
                &co,
                &["worktree", "add", "-b", "dv-7", tree.to_str().unwrap()],
            );
            let made = Made {
                workspace: Some("ws1".into()),
                worktree: Some(tree.to_string_lossy().into_owned()),
                branch: "dv-7".into(),
                sha: Some(at(&tree, &["rev-parse", "HEAD"])),
                fresh: true,
                ..Made::default()
            };
            match case {
                "dirty" => std::fs::write(tree.join("work"), "w").unwrap(),
                "elsewhere" => {
                    at(&tree, &["checkout", "-q", "-b", "other"]);
                }
                _ => {}
            }
            undo(&host, &req(None), &made).await;
            let asked = stub
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|(m, _)| m == "worktree.remove");
            assert_eq!(asked, case == "clean", "{case}");
            assert!(tree.exists(), "{case}: the stand-in removes nothing");
            assert!(case != "dirty" || tree.join("work").exists());
        }
    }

    /// #779, seen live: herdr answered a fresh handoff's `worktree.create` with the replaced
    /// agent's own workspace (its gone tree had the path). The spawn fails and neither drives
    /// nor closes that pane.
    #[tokio::test]
    async fn a_create_that_answers_another_agents_pane_leaves_it_alone() {
        // An up agent's pane, and the replaced agent's recorded pane while it is down.
        for (down, pane) in [(false, "w:9"), (true, "w:7")] {
            let dir = tempfile::tempdir().unwrap();
            let (_co, _live, gone, sp, mut s) = gone_tree(dir.path());
            if down {
                s.agents.remove("agent:h/s/dv-7");
            }
            let mut taken = created(gone.to_str().unwrap());
            taken["result"]["root_pane"]["pane_id"] = json!(pane);
            let (host, stub) = run(dir.path(), &[("worktree.create", vec![taken])]).await;
            let r = replacement(&s, &sp, Tree::Fresh);
            execute(
                &host,
                "req1",
                &spawn_of(r),
                &s,
                busy(&host),
                &mut Default::default(),
            )
            .await;
            let res = result(&host).unwrap();
            let e = res.error.clone().unwrap_or_default();
            assert!(e.contains("the pane of dv-7"), "down {down}: {res:?}");
            let calls: Vec<String> = stub
                .calls
                .lock()
                .unwrap()
                .iter()
                .map(|(m, _)| m.clone())
                .collect();
            for m in [
                "pane.close",
                "worktree.remove",
                "workspace.close",
                "pane.send_text",
                "pane.wait_for_output",
            ] {
                assert!(
                    !calls.contains(&m.to_string()),
                    "down {down}, {m}: {calls:?}"
                );
            }
        }
    }

    /// #779: a fresh handoff's path beside the gone tree must be free: a kept earlier
    /// replacement's tree there is refused from the fold before the request, and on the host
    /// before any create.
    #[tokio::test]
    async fn a_fresh_handoff_refuses_a_taken_path() {
        let dir = tempfile::tempdir().unwrap();
        let (co, _live, gone, sp, mut s) = gone_tree(dir.path());
        let kept = gone.parent().unwrap().join("s-7");
        let r = replacement(&s, &sp, Tree::Fresh);
        // The fold: the scan lists a tree at that path.
        let mut scanned_there = s.clone();
        scanned(&mut scanned_there, &co, &kept, "s-7-old", 0);
        let mut q = handed(&scanned_there, &sp);
        let e = handoff_tree(&scanned_there, &sp, &mut q, &Tree::Fresh, false).unwrap_err();
        assert!(
            format!("{e:#}").contains("where the new tree goes, is a live tree"),
            "{e:#}"
        );
        // The host: the path is on disk, though the fold does not know it yet.
        std::fs::create_dir(&kept).unwrap();
        s.worktrees
            .retain(|_, w| w.state.path != kept.to_string_lossy());
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(kept.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &s,
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let res = result(&host).unwrap();
        let e = res.error.clone().unwrap_or_default();
        assert!(
            e.contains("where a fresh handoff makes its tree, is taken"),
            "{res:?}"
        );
        // The look at the old pane (#2506), and no create.
        assert_eq!(stub.calls(), ["pane.process_info"]);
    }

    /// #779: the host refuses a name herdr would, so a `/` or `..` cannot place a handoff's tree.
    #[tokio::test]
    async fn the_host_refuses_a_name_that_would_place_a_tree_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        checkout(dir.path());
        let (host, stub) = run(dir.path(), &[]).await;
        let mut r = req(None);
        r.name = "../s-7".into();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let res = result(&host).unwrap();
        assert!(
            res.error
                .as_deref()
                .unwrap_or_default()
                .contains("name \"../s-7\""),
            "{res:?}"
        );
        assert!(stub.calls.lock().unwrap().is_empty());
    }

    /// #779 minor: the host refuses `--worktree` and `--fresh` while the replaced agent's own
    /// tree is on disk (the fold may not know yet), so it is never left without an owner.
    #[tokio::test]
    async fn the_host_refuses_another_tree_while_the_replaced_agents_own_is_live() {
        for fresh in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (_co, live, gone, sp, s) = gone_tree(dir.path());
            let tree = if fresh {
                Tree::Fresh
            } else {
                Tree::At(live.to_string_lossy().into())
            };
            let r = replacement(&s, &sp, tree);
            std::fs::create_dir(&gone).unwrap();
            let (host, stub) = run(
                dir.path(),
                &[
                    ("workspace.create", vec![created(live.to_str().unwrap())]),
                    ("worktree.create", vec![created(live.to_str().unwrap())]),
                ],
            )
            .await;
            execute(
                &host,
                "req1",
                &spawn_of(r),
                &s,
                busy(&host),
                &mut Default::default(),
            )
            .await;
            let res = result(&host).unwrap();
            let e = res.error.clone().unwrap_or_default();
            assert!(
                e.contains("is live: hand it over without"),
                "fresh {fresh}: {res:?}"
            );
            // The look at the old pane (#2506), and nothing opened.
            assert_eq!(stub.calls(), ["pane.process_info"], "fresh {fresh}");
        }
    }

    #[test]
    fn a_handoff_holds_its_tree_across_a_change_in_answer_spelling() {
        let mut second = req(Some("/linked/wt".into()));
        second.replaces = Some("agent:h/s/dv".into());
        let mut third = req(Some("/real/wt".into()));
        third.replaces = Some("agent:h/s/s".into());
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/linked/wt", 0),
            answered(second, "agent:h/s/s", "/real/wt", 10),
            answered(third, "agent:h/s/c", "/real/wt", 20),
        ]);
        prove_handoff(&mut s, 0, "agent:h/s/s");
        prove_handoff(&mut s, 1, "agent:h/s/c");
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            None,
            "the handoff names the first spelling and answers the canonical one"
        );
        assert_eq!(
            s.retire_target("agent:h/s/c", "h"),
            Some(("o/r".into(), "/real/wt".into(), Some(7))),
            "the fleet-made tree is still the last replacement's to retire"
        );
    }

    #[test]
    fn a_holder_outside_the_handoff_chain_counts_across_a_change_in_answer_spelling() {
        let mut second = req(Some("/linked/wt".into()));
        second.replaces = Some("agent:h/s/dv".into());
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/linked/wt", 0),
            answered(second, "agent:h/s/s", "/real/wt", 10),
            answered(
                req(Some("/linked/wt".into())),
                "agent:h/s/x",
                "/linked/wt",
                20,
            ),
        ]);
        s.agents.insert("agent:h/s/x".into(), live_agent());
        assert_eq!(
            s.retire_target("agent:h/s/s", "h"),
            None,
            "the holder outside the chain still spells the tree as its pre-fix answer did"
        );
    }

    #[test]
    fn a_handoff_cannot_import_an_unrelated_made_tree_through_replaces() {
        let mut victim = req(Some("/victim".into()));
        victim.replaces = Some("agent:h/s/maker".into());
        let s = state_with(vec![
            answered(req(None), "agent:h/s/maker", "/made", 0),
            answered(victim, "agent:h/s/v", "/victim", 10),
        ]);
        assert_eq!(
            s.retire_target("agent:h/s/v", "h"),
            None,
            "naming a replaced agent does not make its tree the victim tree"
        );
    }

    #[test]
    fn retire_target_skips_a_tree_handed_to_a_newer_agent_and_follows_a_handoff_to_its_end() {
        let s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/w", 0),
            answered(req(Some("/w".into())), "agent:h/s/s", "/w", 10),
        ]);
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            None,
            "handed off: the tree is the sonnet\'s now"
        );
        assert_eq!(
            s.retire_target("agent:h/s/s", "h"),
            Some(("o/r".into(), "/w".into(), Some(7)))
        );
    }
    #[test]
    fn a_handoff_of_an_in_place_agent_never_retires_the_checkout() {
        let mut r = req(None);
        r.in_place = true;
        let s = state_with(vec![
            answered(r, "agent:h/s/a", "/main", 0),
            answered(req(Some("/main".into())), "agent:h/s/b", "/main", 10),
        ]);
        assert_eq!(s.retire_target("agent:h/s/a", "h"), None);
        assert_eq!(s.retire_target("agent:h/s/b", "h"), None);
    }
    #[test]
    fn an_in_place_agent_does_not_inherit_an_older_spawns_tree_of_the_same_name() {
        let mut r = req(None);
        r.in_place = true;
        let s = state_with(vec![
            answered(req(None), "agent:h/s/a", "/w/old", 0),
            answered(r, "agent:h/s/a", "/main", 10),
        ]);
        assert_eq!(s.retire_target("agent:h/s/a", "h"), None);
    }
    #[test]
    fn retire_target_skips_a_tree_another_live_agent_works_in_or_a_handoff_still_pending() {
        let mut rv = answered(req(Some("/w".into())), "agent:h/s/rev", "/w", 20);
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/a", "/w", 0),
            rv.clone(),
        ]);
        s.agents.insert("agent:h/s/rev".into(), live_agent());
        assert_eq!(
            s.retire_target("agent:h/s/a", "h"),
            None,
            "a reviewer is in the tree"
        );
        rv.set_result_for_test(None); // requested, not answered yet: the pane that dies in that window
        let s = state_with(vec![answered(req(None), "agent:h/s/a", "/w", 0), rv]);
        assert_eq!(
            s.retire_target("agent:h/s/a", "h"),
            None,
            "a handoff is pending"
        );
    }
    #[test]
    fn a_replaced_incarnation_still_up_does_not_hold_the_tree() {
        // #652: a handoff that could not close the old pane leaves its incarnation up in
        // the tree it handed on — a leftover, not a holder. The chain's last agent retires
        // it; an up agent nobody replaced still holds it.
        let mut second = req(Some("/w".into()));
        second.replaces = Some("agent:h/s/dv".into());
        let mut third = req(Some("/w".into()));
        third.replaces = Some("agent:h/s/dv-2".into());
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/w", 0),
            answered(second, "agent:h/s/dv-2", "/w", 10),
            answered(third, "agent:h/s/s", "/w", 20),
        ]);
        // The replacements the log folded: the handoff state lives on the replaced record.
        s.spawns.get_mut("e0").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/dv-2".into(),
            old_closed: false,
            name: Default::default(),
        };
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/s".into(),
            old_closed: false,
            name: Default::default(),
        };
        for a in ["agent:h/s/dv", "agent:h/s/dv-2", "agent:h/s/s"] {
            s.agents.insert(a.into(), live_agent());
        }
        assert_eq!(
            s.retire_target("agent:h/s/s", "h"),
            Some(("o/r".into(), "/w".into(), Some(7))),
            "the still-up replaced incarnations are leftovers, not holders"
        );
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);
        assert_eq!(s.retire_target("agent:h/s/dv-2", "h"), None);
        // An up agent nobody replaced still holds it.
        s.agents.insert("agent:h/s/x".into(), live_agent());
        s.spawns.insert(
            "e9".into(),
            answered(req(Some("/w".into())), "agent:h/s/x", "/w", 30),
        );
        assert_eq!(s.retire_target("agent:h/s/s", "h"), None);
    }
    pub(crate) fn live_agent() -> crate::state::Agent {
        crate::state::Agent {
            bg_job: false,
            life: String::new(),
            host: "h".into(),
            kind: None,
            pane: None,
            state: AgentState::Idle,
            since: Utc::now(),
            worked: None,
            finished: None,
            session: String::new(),
            usage: None,
        }
    }
    pub(crate) fn spawn_of(r: SpawnRequested) -> Spawn {
        crate::state::Spawn::requested(r, "agent:h/s/me".into(), "p".into(), Utc::now())
    }

    /// #2157: T3 Code accepts the brief and fails the run afterwards.
    #[tokio::test]
    async fn a_t3code_first_run_that_fails_fails_the_spawn_with_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        let wt = checkout(dir.path()).join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (t3, _, seen) = crate::mux::signed_out(dir.path()).await;
        let mut cfg = host_cfg(dir.path(), dir.path().join("no.sock"), false);
        cfg.mux = crate::mux::Mux::T3Code(t3);
        let host = Arc::new(Host::new(
            cfg,
            Client::new(
                "http://127.0.0.1:1",
                "t".into(),
                dir.path().join("spool.jsonl"),
            ),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.profile = "sonnet".into();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let got = result(&host).unwrap();
        assert!(!got.ok, "{got:?}");
        let why = got.error.unwrap();
        assert!(
            why.contains("first run failed") && why.contains(crate::mux::SIGNED_OUT),
            "{why}"
        );
        // The failed thread is not left behind.
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|(n, _)| n == "t3_thread_organize")
        );
    }

    /// The replacement's own request event, with the id the direct `execute` call uses.
    fn replacement_asked(r: &SpawnRequested, id: &str) -> Event {
        let mut e =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        e.id = id.into();
        e
    }

    /// The replacement's successful answer to its own request.
    pub(crate) fn replacement_answered(asked: &Event, r: &SpawnRequested) -> Event {
        Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: r.agent.clone(),
                ok: true,
                pane: Some("w9:p2".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&asked.id)
        .into_event()
    }

    /// An event read back as the typed envelope `client.write` takes.
    fn typed(e: &Event) -> Envelope<Known> {
        let Body::Known(body) = &e.body else {
            panic!("a test replay writes known events")
        };
        Envelope {
            id: e.id.clone(),
            v: e.v,
            ts: e.ts,
            actor: e.actor.clone(),
            project: e.project.clone(),
            task: e.task.clone(),
            re: e.re.clone(),
            body: body.clone(),
        }
    }

    /// Write an already shaped event through the same client path production uses.
    pub(crate) async fn write_replayed(host: &Host, e: &Event) {
        let e = typed(e);
        match &e.body {
            Known::TaskAssigned(_) => host.client.write_exclusive(&e).await.map(|_| ()),
            Known::TaskUnassigned(_) | Known::TaskState(_) => host.client.write_unspooled(&e).await,
            _ => host.client.write(&e).await.map(|_| ()),
        }
        .unwrap();
    }

    /// What the host's presence loop does once the multiplexer closed the pane: the old
    /// agent's `agent.down`. Without it a handoff waits out its whole bound for it.
    fn down_once_closed(host: &Arc<Host>, stub: &Arc<Stub>, agent: &str) {
        let (host, stub, agent) = (host.clone(), stub.clone(), agent.to_string());
        tokio::spawn(async move {
            while !stub.calls().contains(&"pane.close".into()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // The fold counts a down only of an agent it saw up (#1563).
            let up = Known::AgentUp(AgentUp {
                agent: agent.clone(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: Some("w9:p1".into()),
            });
            write_replayed(&host, &Envelope::new(host_actor(), "p", up).into_event()).await;
            let down = Known::AgentDown(AgentDown {
                agent,
                reason: None,
                session: None,
            });
            write_replayed(&host, &Envelope::new(host_actor(), "p", down).into_event()).await;
        });
    }

    /// The replacement request and its successful answer, folded as the host's replica has
    /// them once the spawn is done.
    pub(crate) fn fold_replacement_success(s: &mut State, r: &SpawnRequested) {
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        s.apply(&asked);
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: r.agent.clone(),
                    ok: true,
                    pane: Some("w9:p2".into()),
                    worktree: None,
                    error: None,
                    model: None,
                }),
            )
            .re(&asked.id)
            .into_event(),
        );
    }

    /// The fleet's spawn of the agent a handoff replaces, answered with its pane: what
    /// `replaces` points at.
    pub(crate) fn spawned_old(agent: &str) -> [Event; 2] {
        let mut r = req(None);
        r.agent = agent.into();
        r.name = agent.rsplit('/').next().unwrap().into();
        let asked = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let answered = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: agent.into(),
                ok: true,
                pane: Some("w9:p1".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&asked.id)
        .into_event();
        [asked, answered]
    }

    /// The replaced agent, up in its pane: its program says how its prompt line is read.
    fn up_claude(agent: &str) -> Event {
        let up = Known::AgentUp(AgentUp {
            agent: agent.into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: Some("w9:p1".into()),
        });
        Envelope::new(host_actor(), "p", up).into_event()
    }

    fn task_assign(agent: &str, task: &str) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: agent.into(),
            },
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: agent.into(),
                lead: None,
            }),
        )
        .task(task)
    }

    fn task_release(agent: &str, task: &str, assignment: &str) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: agent.into(),
            },
            "r",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .task(task)
        .re(assignment)
    }

    fn handoff_tell(h: &Host) -> MsgSent {
        h.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.clone()),
                _ => None,
            })
            .expect("the lead is told")
    }

    fn result(h: &Host) -> Option<SpawnResult> {
        h.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::SpawnResult(r)) => Some(r.clone()),
                _ => None,
            })
    }

    pub(crate) async fn run_with(
        dir: &Path,
        script: &[(&str, Vec<Value>)],
        act: bool,
    ) -> (Arc<Host>, Arc<Stub>) {
        let stub = Arc::new(Stub::default());
        stub.script
            .lock()
            .unwrap()
            .extend(script.iter().map(|(m, r)| (m.to_string(), r.clone())));
        let sock = dir.join("herdr.sock");
        tokio::spawn(stub.clone().serve(UnixListener::bind(&sock).unwrap()));
        let host = host_at(dir, sock, act);
        (host, stub)
    }

    /// `run` against a real hub, for a write that only counts once the hub takes it.
    pub(crate) async fn run_hubbed(
        dir: &Path,
        script: &[(&str, Vec<Value>)],
    ) -> (Arc<Host>, Arc<Stub>) {
        run_hubbed_tokens(dir, script, crate::hub::Tokens::new("t".into()), "t").await
    }

    /// `run_hubbed` with the hub's token table chosen by the test.
    async fn run_hubbed_tokens(
        dir: &Path,
        script: &[(&str, Vec<Value>)],
        tokens: crate::hub::Tokens,
        token: &str,
    ) -> (Arc<Host>, Arc<Stub>) {
        let (_, stub) = run(dir, script).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = crate::hub::Hub::new(Store::open(&dir.join("hub.db")).unwrap()).unwrap();
        let app = crate::hub::scoped_router(hub, tokens);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir, dir.join("herdr.sock"), false),
            Client::new(&base, token.into(), dir.join("spool-hubbed.jsonl")),
            Store::open(&dir.join("replica-hubbed.db")).unwrap(),
        ));
        (host, stub)
    }

    /// `run` with the host's stuck-action switch off — the production default.
    pub(crate) async fn run(dir: &Path, script: &[(&str, Vec<Value>)]) -> (Arc<Host>, Arc<Stub>) {
        run_with(dir, script, false).await
    }

    /// `run` with `--stuck-act` on: the host may type into agents and hand work off.
    pub(crate) async fn run_act(
        dir: &Path,
        script: &[(&str, Vec<Value>)],
    ) -> (Arc<Host>, Arc<Stub>) {
        run_with(dir, script, true).await
    }

    #[tokio::test]
    async fn a_pane_that_refuses_the_tmpdir_line_costs_the_isolation_not_the_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                (
                    "pane.send_input",
                    vec![
                        json!({"result": {}}),
                        json!({"result": {}}),
                        json!({"result": {}}),
                        // The tmpdir line, then each proof of its retry's ctrl-c; the pane takes
                        // what comes after.
                        err("agent_pane_busy"),
                        err("agent_pane_busy"),
                        err("agent_pane_busy"),
                        err("agent_pane_busy"),
                        err("agent_pane_busy"),
                        err("agent_pane_busy"),
                        json!({"result": {}}),
                    ],
                ),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(stub.calls().contains(&"agent.start".to_string()));
        assert!(result(&host).unwrap().ok);
    }

    /// The claim a retire of `wt` on host `h` writes, keyed as the retire keys it: canonical.
    fn retire_claim(host: &Host, wt: &Path) {
        let claim = host.presence(Known::WorktreeRetiring(WorktreeRetiring {
            host: "h".into(),
            path: crate::scan::real(wt.to_str().unwrap()),
            by: "h".into(),
            at: chrono::Utc::now(),
            agent: None,
        }));
        host.replica
            .lock()
            .unwrap()
            .append(&claim.into_event())
            .unwrap();
    }

    fn results(h: &Host) -> Vec<SpawnResult> {
        h.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::SpawnResult(r)) => Some(r.clone()),
                _ => None,
            })
            .collect()
    }

    /// Appends spawn request `r` to the host's replica; returns its id.
    fn asked(host: &Host, r: &SpawnRequested) -> String {
        asked_at(host, r, Utc::now())
    }

    /// As `asked`, with the request's `ts` — the record's age — set.
    fn asked_at(host: &Host, r: &SpawnRequested, ts: DateTime<Utc>) -> String {
        let agent = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/me".into(),
        };
        let mut e =
            Envelope::new(agent, "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        e.ts = ts;
        let id = e.id.clone();
        host.replica.lock().unwrap().append(&e).unwrap();
        id
    }

    fn answer_ok(host: &Host, id: &str, r: &SpawnRequested) {
        let ok = host.presence(Known::SpawnResult(SpawnResult {
            branch: None,
            agent: r.agent.clone(),
            ok: true,
            pane: Some("w:1".into()),
            worktree: r.worktree.as_deref().map(crate::scan::real),
            error: None,
            model: None,
        }));
        host.replica
            .lock()
            .unwrap()
            .append(&ok.re(id).into_event())
            .unwrap();
    }

    /// #505 review: a success counts as refused only when the log holds the request and not
    /// the success: a retire's claim before the answer refuses it, one after does not.
    #[tokio::test]
    async fn a_success_is_refused_only_when_the_log_has_the_request_and_not_the_success() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        std::fs::create_dir(&wt).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&wt, &link).unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let r = req(Some(link.to_str().unwrap().into()));
        assert_eq!(success_refused(&host, "unrecorded"), Some(false));
        let landed = asked(&host, &r);
        answer_ok(&host, &landed, &r);
        retire_claim(&host, &wt);
        assert_eq!(
            success_refused(&host, &landed),
            Some(false),
            "it landed first"
        );
        let late = asked(&host, &r);
        answer_ok(&host, &late, &r);
        assert_eq!(
            success_refused(&host, &late),
            Some(true),
            "the claim came first"
        );
    }

    /// #505 review A: a retire that claims the tree while the spawn runs makes the fold refuse
    /// its success. The spawn is then undone and answered failed, and the old agent of the
    /// handoff is not closed.
    #[tokio::test]
    async fn a_retire_claim_during_the_spawn_undoes_it_and_keeps_the_old_agent() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&wt, &link).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("workspace.create", vec![ws_created(wt.to_str().unwrap())])],
        )
        .await;
        let (h, w) = (host.clone(), wt.clone());
        *stub.on_call.lock().unwrap() = Some(Box::new(move |m| {
            if m == "agent.start" {
                retire_claim(&h, &w);
            }
        }));
        let mut r = req(Some(link.to_str().unwrap().into()));
        r.replaces = Some("agent:h/s/dv-6".into());
        let id = asked(&host, &r);
        execute(
            &host,
            &id,
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let calls = stub.calls();
        assert!(calls.contains(&"agent.start".to_string()), "{calls:?}");
        assert!(
            calls.contains(&"pane.close".to_string()),
            "undone: {calls:?}"
        );
        assert!(
            !calls.contains(&"agent.get".to_string()),
            "the old agent is not closed: {calls:?}"
        );
        let last = results(&host).pop().unwrap();
        assert!(!last.ok && last.error.unwrap().contains("retire"));
    }

    /// #505 review (a665b82c, 2): the retire keys its claim by the canonical path, so a request
    /// that names the tree through a symlink is refused too.
    #[tokio::test]
    async fn a_spawn_through_a_symlink_to_a_tree_a_retire_owns_launches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&wt, &link).unwrap();
        let (host, stub) = run(dir.path(), &[]).await;
        retire_claim(&host, &wt);
        let r = req(Some(link.to_str().unwrap().into()));
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        let got = result(&host).unwrap();
        assert!(!got.ok && got.error.unwrap().contains("retire"));
    }

    /// #505 review C, T9: with no view of the log the spawn launches nothing, and its answer
    /// says so rather than blaming a retire.
    #[tokio::test]
    async fn a_spawn_with_no_view_of_the_log_launches_nothing_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(dir.path(), &[]).await;
        rusqlite::Connection::open(dir.path().join("replica.db"))
            .unwrap()
            .execute("DROP TABLE events", [])
            .unwrap();
        assert!(host.view().is_err());
        let r = req(Some(wt.to_str().unwrap().into()));
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        let spool = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        let line = spool
            .lines()
            .find(|l| l.contains("spawn.result"))
            .expect("the answer is spooled");
        assert!(line.contains("no view of the log"), "{line}");
        assert!(!line.contains("a retire owns"), "{line}");
    }

    #[tokio::test]
    async fn a_spawn_on_a_tree_a_retire_owns_launches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        retire_claim(&host, &wt);
        let r = req(Some(wt.to_str().unwrap().into()));
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        let got = result(&host).unwrap();
        assert!(!got.ok && got.error.unwrap().contains("retire"));
    }

    /// #701 review: the common reject path is a failure inside this run's own execution. Its
    /// answer is in the same retry table even though `select` still skips the running start.
    #[tokio::test]
    async fn an_execution_reject_that_never_folds_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(dir.path(), &[]).await;
        retire_claim(&host, &wt);
        // A spool path that cannot be opened makes the answer publish `Unwritten`: it reaches
        // neither the hub nor the local replica.
        let spool = dir.path().join("spool.jsonl");
        std::fs::create_dir(&spool).unwrap();
        let r = req(Some(wt.to_str().unwrap().into()));
        let sp = spawn_of(r.clone());
        execute(
            &host,
            "req1",
            &sp,
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        assert!(
            results(&host).is_empty(),
            "the first failure answer never folded"
        );
        assert_eq!(
            host.rejects.lock().unwrap().error("req1").as_deref(),
            Some("a retire owns the tree")
        );

        // The scan still sees this run's start. Once the answer's backoff is due, the retry
        // supersedes that start instead of being skipped with it.
        let mut s = State::default();
        let mut asked = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r)));
        asked.id = "req1".into();
        s.apply(&asked.into_event());
        let mut started = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnStarted(crate::event::SpawnStarted {
                agent: "agent:h/s/dv-7".into(),
                run: RUN.into(),
            }),
        );
        started.re = Some("req1".into());
        s.apply(&started.into_event());
        let mut seen = HashSet::new();
        let retry = {
            let mut rejects = host.rejects.lock().unwrap();
            let Some(RejectPhase::Cooling { at, .. }) = rejects.inner.get_mut("req1") else {
                panic!("the first answer is cooling");
            };
            *at -= chrono::Duration::minutes(2);
            let (_, _, _, retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
            retry
        };
        assert_eq!(retry, ["req1"]);

        std::fs::remove_dir(&spool).unwrap();
        let error = host.rejects.lock().unwrap().error("req1").unwrap();
        reject(&host, "req1", &sp, &error, &s).await;
        let got = result(&host).unwrap();
        assert!(!got.ok && got.error.as_deref() == Some("a retire owns the tree"));
    }

    /// The pane calls of a spawn: `calls` names them without the out-of-memory line (#2216),
    /// which a system with such a number types last, before the ctrl-c and the start.
    fn ordered(calls: &[&str]) -> Vec<String> {
        let mut calls: Vec<String> = calls.iter().map(|c| c.to_string()).collect();
        if crate::platform::FACTS.oom_score.is_some() {
            let start = calls.iter().position(|c| c == "agent.start").unwrap();
            let ctrl_c = calls[..start].iter().rposition(|c| c == "pane.send_keys");
            let at = ctrl_c.expect("a ctrl-c before the start");
            let pair = ["pane.send_input", "pane.wait_for_output"].map(String::from);
            calls.splice(at..at, pair);
        }
        calls
    }

    #[tokio::test]
    async fn new_worktree_happy_path() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert_eq!(
            stub.calls(),
            ordered(&[
                "worktree.create",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "agent.start",
                "pane.process_info",
                "agent.wait",
                "pane.process_info",
                "agent.prompt",
                "pane.read"
            ])
        );
        let r = result(&host).unwrap();
        let real = crate::scan::real(wt.to_str().unwrap());
        assert!(
            r.ok && r.pane.as_deref() == Some("w:1")
                && r.worktree.as_deref() == Some(real.as_str())
        );
        assert_eq!(r.branch, None, "the requested branch is not named");
    }

    /// #2367: the pane's shell is lowered before any setup line, over which a new shell's
    /// startup files would otherwise go.
    #[tokio::test]
    async fn a_spawn_lowers_the_panes_shell_before_its_setup() {
        let Some(line) = crate::platform::FACTS.lower_shell else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (mut host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        Arc::get_mut(&mut host).unwrap().cfg.lower = true;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        let calls = stub.calls.lock().unwrap().clone();
        let sent: Vec<&str> = calls
            .iter()
            .filter_map(|(_, p)| p["text"].as_str())
            .collect();
        let at = |what: &str| sent.iter().position(|t| t.contains(what));
        let lowered = at(line).expect("the lowering line");
        assert!(lowered < at("export ").expect("the setup"), "{sent:?}");
    }

    #[tokio::test]
    async fn a_new_worktree_answer_uses_the_canonical_path() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&wt, &link).unwrap();
        let real = crate::scan::real(link.to_str().unwrap());
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(link.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let r = result(&host).unwrap();
        assert!(r.ok, "{:?}", r.error);
        assert_eq!(r.worktree.as_deref(), Some(real.as_str()));
    }

    #[tokio::test]
    async fn an_in_place_spawn_opens_a_workspace_in_the_main_checkout_and_makes_no_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let (host, stub) = run(
            dir.path(),
            &[("workspace.create", vec![ws_created("unused")])],
        )
        .await;
        let mut r = req(None);
        r.in_place = true;
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let calls = stub.calls();
        assert_eq!(calls[0], "workspace.create");
        assert!(!calls.contains(&"worktree.create".to_string()));
        let real = crate::scan::real(co.to_str().unwrap());
        let create = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == "workspace.create")
            .map(|(_, params)| params.clone())
            .unwrap();
        assert_eq!(create["cwd"], real, "the checkout opens by one spelling");
        let res = result(&host).unwrap();
        assert!(res.ok, "{:?}", res.error);
        assert_eq!(res.worktree.as_deref(), Some(real.as_str()));
    }

    #[test]
    fn an_in_place_spawn_is_never_a_retire_target() {
        let mut r = req(None);
        r.in_place = true;
        let s = state_with(vec![answered(r, "agent:h/s/a", "/main", 0)]);
        assert_eq!(s.retire_target("agent:h/s/a", "h"), None);
    }

    #[tokio::test]
    async fn a_repo_connected_after_the_host_started_is_spawned_into() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let git = |args: &[&str]| {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(args)
                .status()
                .unwrap();
            assert!(st.success());
        };
        git(&["remote", "add", "origin", "https://github.com/o/r"]);
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let machine = dir.path().join("cfg");
        crate::setup::init(&machine, &["claude"]).unwrap();
        let stub = Arc::new(Stub::default());
        stub.script.lock().unwrap().insert(
            "worktree.create".into(),
            vec![created(wt.to_str().unwrap())],
        );
        let sock = dir.path().join("herdr.sock");
        tokio::spawn(stub.clone().serve(UnixListener::bind(&sock).unwrap()));
        // No `--repo` flag: the host knows only the machine's config dir.
        let mut cfg = host_cfg(dir.path(), sock, false);
        cfg.checkouts.clear();
        cfg.config_dir = Some(machine.clone());
        let host = host_of(dir.path(), cfg);
        let results = || -> Vec<SpawnResult> {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::SpawnResult(r)) => Some(r.clone()),
                    _ => None,
                })
                .collect()
        };

        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let r = &results()[0];
        assert!(
            !r.ok && r.error.as_deref().unwrap().contains("repo add o/r"),
            "{r:?}"
        );
        assert!(stub.calls().is_empty());

        crate::setup::add(&machine, "o/r", &co, false).unwrap();
        execute(
            &host,
            "req2",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let r = &results()[1];
        assert!(r.ok, "{r:?}");
        let real = crate::scan::real(wt.to_str().unwrap());
        assert_eq!(r.worktree.as_deref(), Some(real.as_str()));
        assert_eq!(stub.calls()[0], "worktree.create");
        let cwd = &stub.calls.lock().unwrap()[0].1;
        let real_co = crate::scan::real(co.to_str().unwrap());
        assert!(cwd.to_string().contains(&real_co), "{cwd}");
    }

    #[tokio::test]
    async fn a_not_ready_shell_is_probed_until_it_reads_a_complete_line_before_the_agent_starts() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                (
                    "pane.wait_for_output",
                    vec![err("timeout"), json!({"result": {}})],
                ),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert_eq!(
            stub.calls(),
            ordered(&[
                "worktree.create",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "agent.start",
                "pane.process_info",
                "agent.wait",
                "pane.process_info",
                "agent.prompt",
                "pane.read"
            ])
        );
        assert!(result(&host).unwrap().ok);
    }

    /// #1538: a brief from a file older than the card rule still brings it to a lead.
    #[tokio::test]
    async fn a_spawned_lead_gets_the_card_rule_and_an_implementer_does_not() {
        for (level, ruled) in [
            (Level::RootCoordinator, true),
            (Level::DomainLead, true),
            (Level::ImplementationLead, true),
            (Level::Implementer, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let wt = checkout(dir.path()).join("wt");
            std::fs::create_dir(&wt).unwrap();
            let made = vec![created(wt.to_str().unwrap())];
            let (host, stub) = run(dir.path(), &[("worktree.create", made)]).await;
            let mut r = req(None);
            r.level = Some(level);
            execute(
                &host,
                "req1",
                &spawn_of(r),
                &State::default(),
                busy(&host),
                &mut Default::default(),
            )
            .await;
            assert!(result(&host).unwrap().ok, "{level:?}");
            let calls = stub.calls.lock().unwrap().clone();
            let sent = calls.iter().find(|(m, _)| m == "agent.prompt").unwrap();
            let text = sent.1["text"].as_str().unwrap();
            assert!(text.contains("do it"), "{text}");
            let rule = "A question to the operator is a card in the same turn";
            assert_eq!(text.contains(rule), ruled, "{level:?}: {text}");
        }
    }

    #[tokio::test]
    async fn an_unconfirmed_env_scrub_is_cleared_and_retried_before_the_agent_starts() {
        let _typed = crate::program::start::TypedOnly::here();
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                (
                    "pane.wait_for_output",
                    vec![
                        json!({"result": {}}),
                        json!({"result": {}}),
                        err("timeout"),
                        json!({"result": {}}),
                    ],
                ),
            ],
        )
        .await;
        let mut r = req(None);
        r.profile = "sonnet".into();
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let got = stub.calls.lock().unwrap().clone();
        let scrubs = got
            .iter()
            .filter(|(m, p)| {
                m == "pane.send_input"
                    && p["text"]
                        .as_str()
                        .unwrap_or_default()
                        .starts_with("unset SCRUB_ME &&")
            })
            .count();
        assert_eq!(scrubs, 2, "{got:?}");
        assert_eq!(
            stub.calls(),
            ordered(&[
                "worktree.create",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "agent.start",
                "pane.process_info",
                "agent.wait",
                // A claude screen is read before the brief too (#487).
                "pane.read",
                "pane.process_info",
                "agent.prompt",
                "pane.read"
            ])
        );
        assert!(result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn agent_pane_busy_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                (
                    "agent.start",
                    vec![err("agent_pane_busy"), json!({"result": {}})],
                ),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert_eq!(
            stub.calls().iter().filter(|m| *m == "agent.start").count(),
            2
        );
        assert!(result(&host).unwrap().ok);
    }

    /// #2237: by the pane's processes the shell is alone, so the program is not there.
    #[tokio::test]
    async fn a_program_that_is_not_there_is_started_once_more_and_then_refused() {
        let alone = json!({ "result": { "process_info": {
            "shell_pid": 1, "foreground_process_group_id": 1 } } });
        let there = json!({ "result": { "process_info": {
            "shell_pid": 1, "foreground_process_group_id": 7 } } });
        // Gone for both starts; gone for the first alone.
        for (looks, ok) in [
            (vec![alone.clone()], false),
            (
                vec![alone.clone(), alone.clone(), alone.clone(), there],
                true,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let wt = co.join("wt");
            std::fs::create_dir(&wt).unwrap();
            let (host, stub) = run(
                dir.path(),
                &[
                    ("worktree.create", vec![created(wt.to_str().unwrap())]),
                    ("pane.process_info", looks),
                ],
            )
            .await;
            execute(
                &host,
                "req1",
                &spawn_of(req(None)),
                &State::default(),
                busy(&host),
                &mut Default::default(),
            )
            .await;
            let calls = stub.calls();
            let starts = calls.iter().filter(|m| *m == "agent.start").count();
            assert_eq!(starts, 2, "never a third: {calls:?}");
            let got = result(&host).unwrap();
            assert_eq!(got.ok, ok, "{:?}", got.error);
            if !ok {
                let error = got.error.unwrap();
                assert!(error.contains("did not start or ended at once"), "{error}");
                assert!(!calls.contains(&"agent.prompt".to_string()), "{calls:?}");
            }
        }
    }

    #[tokio::test]
    async fn an_agent_that_declared_its_role_is_never_started_a_second_time() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let alone = json!({ "result": { "process_info": {
            "shell_pid": 1, "foreground_process_group_id": 1 } } });
        let (host, stub) = run_hubbed(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("pane.process_info", vec![alone]),
            ],
        )
        .await;
        let r = req(None);
        let role = Known::AgentRole(AgentRole {
            agent: r.agent.clone(),
            level: Some(Level::Implementer),
            lead: None,
            domain: None,
        });
        let own = Actor {
            id: r.agent.clone(),
            ..actor()
        };
        // Stamped after the attempt began, which is all the host compares.
        let mut said = Envelope::new(own, "p", role);
        said.ts = Utc::now() + chrono::Duration::minutes(1);
        host.client.write(&said).await.unwrap();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let calls = stub.calls();
        let starts = calls.iter().filter(|m| *m == "agent.start").count();
        assert_eq!(starts, 1, "{calls:?}");
        let done = result(&host).unwrap();
        assert!(done.ok, "{:?}", done.error);
    }

    /// The screen shows the stray `~` of #799; the processes decide whether to type at all.
    #[tokio::test]
    async fn a_stray_tilde_is_retried_only_where_the_shell_is_known_to_be_alone() {
        let _typed = crate::program::start::TypedOnly::here();
        let front = |pid: u32| {
            json!({ "result": { "process_info": {
                "shell_pid": 1, "foreground_process_group_id": pid } } })
        };
        let screen = json!({ "result": { "type": "pane_read", "read": {
            "text": format!("claude --flag~\n{READY_BOX}") } } });
        // A program in front, processes that cannot be told, and a shell alone by then.
        for (looks, starts) in [
            (vec![front(7)], 1),
            (vec![json!({ "result": {} })], 1),
            (vec![front(7), front(1)], 2),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let wt = co.join("wt");
            std::fs::create_dir(&wt).unwrap();
            let (host, stub) = run(
                dir.path(),
                &[
                    ("worktree.create", vec![created(wt.to_str().unwrap())]),
                    ("pane.process_info", looks),
                    ("pane.read", vec![screen.clone()]),
                    ("agent.prompt", vec![err("agent_prompt_stalled")]),
                    ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
                ],
            )
            .await;
            // A claude profile: the line the screen shows names that program.
            let mut r = req(None);
            r.profile = "sonnet".into();
            r.name = "s-7".into();
            r.agent = "agent:h/s/s-7".into();
            execute(
                &host,
                "req1",
                &spawn_of(r),
                &State::default(),
                busy(&host),
                &mut Default::default(),
            )
            .await;
            let calls = stub.calls();
            let first = calls.iter().position(|m| m == "agent.start").unwrap();
            let typed = calls[first..].iter().filter(|m| *m == "pane.send_input");
            let got = calls.iter().filter(|m| *m == "agent.start").count();
            assert_eq!(got, starts, "{calls:?}");
            assert_eq!(typed.count(), starts - 1, "{calls:?}");
        }
    }

    /// #3290: no send and no Enter once the program has left the pane's shell alone, and none
    /// where that cannot be told. The screen's lines of the brief stay out of the error.
    #[tokio::test]
    async fn a_brief_is_not_typed_unless_the_program_is_seen_in_front() {
        let _typed = crate::program::start::TypedOnly::here();
        let front = |pid: u32| {
            json!({ "result": { "process_info": {
                "shell_pid": 1, "foreground_process_group_id": pid } } })
        };
        let (on, gone, unread) = (front(7), front(1), json!({ "result": {} }));
        let ended = "the program ended before it took the brief";
        let after = "the program ended after the brief was typed and may not have read it: the \
                     shell may have run lines of it. Before you give the task out again, look at \
                     the lines below, and at the worktree if it is still there (one with changes \
                     is kept)";
        // The first look is the one after the start; then one before each key.
        for (looks, sends, enters, why) in [
            (vec![on.clone(), gone.clone()], 0, 0, ended),
            (vec![on.clone(), on.clone(), gone.clone()], 1, 0, after),
            (
                vec![on.clone(), on.clone(), on.clone(), gone.clone()],
                1,
                1,
                after,
            ),
            (
                vec![on.clone(), unread.clone()],
                0,
                0,
                "cannot be read, so the brief was not typed",
            ),
            (
                vec![on.clone(), on.clone(), unread],
                1,
                0,
                "cannot be read after the brief was typed. Before you give the task out again, \
                 look at the lines below, and at the worktree if it is still there (one with \
                 changes is kept)",
            ),
        ] {
            let (calls, r) = program_spawn(
                "codex",
                &[
                    ("pane.process_info", looks),
                    (
                        "pane.read",
                        vec![pane_read("› Ask Codex\n› do it\ncodex: bye\n$ ")],
                    ),
                    ("agent.prompt", vec![err("agent_prompt_stalled")]),
                    ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
                ],
            )
            .await;
            let count = |m: &str| calls.iter().filter(|(c, _)| c == m).count();
            assert_eq!(count("agent.prompt"), sends, "{calls:?}");
            assert_eq!(count("agent.send_keys"), enters, "{calls:?}");
            let error = r.error.unwrap();
            assert!(!r.ok && error.contains(why), "{error}");
            assert!(error.contains("codex: bye"), "{error}");
            assert!(!error.contains("do it"), "{error}");
        }
    }

    /// #3290, #487: no input box and a bare shell ends it there. A program seen in front by
    /// a later look gets no key: its box was never seen.
    #[tokio::test]
    async fn no_box_and_a_bare_shell_types_nothing_whatever_is_seen_later() {
        let _typed = crate::program::start::TypedOnly::here();
        let front = |pid: u32| {
            json!({ "result": { "process_info": {
                "shell_pid": 1, "foreground_process_group_id": pid } } })
        };
        let (on, gone) = (front(7), front(1));
        let (with_box, none) = (pane_read(READY_BOX), pane_read("$ "));
        // The first look is the one after the start.
        for (looks, reads, sends, why) in [
            (
                vec![on.clone(), gone.clone(), on.clone()],
                vec![none.clone()],
                0,
                "ended before it took the brief",
            ),
            (
                vec![on.clone(), on.clone(), gone, on.clone()],
                vec![with_box, none],
                1,
                "ended after the brief was typed",
            ),
        ] {
            let (calls, r) = program_spawn(
                "claude",
                &[
                    ("pane.process_info", looks),
                    ("pane.read", reads),
                    ("agent.prompt", vec![err("agent_prompt_stalled")]),
                ],
            )
            .await;
            let count = |m: &str| calls.iter().filter(|(c, _)| c == m).count();
            assert_eq!(count("agent.prompt"), sends, "{calls:?}");
            assert_eq!(count("agent.send_keys"), 0, "{calls:?}");
            let error = r.error.unwrap();
            assert!(error.contains(why), "{error}");
        }
    }

    #[tokio::test]
    async fn a_stalled_prompt_gets_one_enter_and_no_resend() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.prompt", vec![err("agent_prompt_stalled")]),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert_eq!(
            stub.calls(),
            ordered(&[
                "worktree.create",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "agent.start",
                "pane.process_info",
                "agent.wait",
                "pane.process_info",
                "agent.prompt",
                // the screen is read before the Enter (#489)
                "pane.read",
                "pane.process_info",
                "agent.send_keys",
                "agent.wait",
                "pane.read"
            ])
        );
        let keys = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == "agent.send_keys")
            .unwrap()
            .1
            .clone();
        assert_eq!(keys["keys"], json!(["enter"]));
        assert!(result(&host).unwrap().ok);
    }

    /// #489: a dialog that comes up after the stalled send gets no Enter: the screen is read
    /// before the Enter as before the brief, and the spawn fails with the dialog's cause.
    #[tokio::test]
    async fn a_dialog_after_a_stalled_brief_gets_no_enter() {
        let _typed = crate::program::start::TypedOnly::here();
        let (calls, r) = program_spawn(
            "codex",
            &[
                ("agent.prompt", vec![err("agent_prompt_stalled")]),
                (
                    "pane.read",
                    vec![pane_read("› Ask Codex"), pane_read(HOOK_REVIEW)],
                ),
            ],
        )
        .await;
        assert!(
            !calls.iter().any(|(m, _)| m == "agent.send_keys"),
            "{calls:?}"
        );
        assert!(!r.ok);
        assert!(
            r.error
                .as_deref()
                .unwrap_or_default()
                .contains(HOOK_REVIEW_CAUSE),
            "{r:?}"
        );
    }

    /// codex's startup screen for a hook it has not reviewed (#368).
    pub(crate) const HOOK_REVIEW: &str = "  ⚠ 1 hook needs review before it can run\n\n  (SessionStart: 3 installed, 1 needs review)   t trust all · enter review\n";

    /// codex 0.172's first startup dialog for a new or changed hook (#368).
    pub(crate) const HOOKS_DIALOG: &str = "  Hooks need review\n\n  1 hook is new or changed.\n  Hooks can run outside the sandbox after you trust them.\n\n› 1. Review hooks\n  2. Trust all and continue\n  3. Continue without trusting (hooks won't run)\n\n  enter confirm · esc skip\n";

    /// #2151: a fresh tree goes by its checkout's trust, so herdr's folder for this repository's
    /// trees being trusted does not let the spawn through: Claude would ask there.
    #[tokio::test]
    async fn a_trusted_folder_over_the_trees_does_not_let_a_fresh_claude_spawn_through() {
        let home = crate::tmpdir::base().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let cfg = home.join(".claude.json");
        // `program_spawn`'s checkout is `<tmp>/co`: herdr's folder for its trees is `<root>/co`.
        let folder = crate::scan::herdr_worktrees().unwrap().join("co");
        let trusted = serde_json::json!({ "projects": {
            folder.to_string_lossy(): { "hasTrustDialogAccepted": true }
        }});
        std::fs::write(&cfg, trusted.to_string()).unwrap();
        let (calls, r) = program_spawn("claude", &[]).await;
        let _ = std::fs::remove_file(&cfg);
        let e = r.error.unwrap_or_default();
        assert!(e.contains("Claude Code would ask to trust"), "{e}");
        assert!(e.contains("/co && claude`"), "{e}");
        assert!(calls.is_empty(), "{calls:?}");
    }

    /// #489: the executing host refuses a claude spawn before it makes any tree or pane when the
    /// config its pane reads trusts neither the checkout nor a folder the tree would sit in.
    #[tokio::test]
    async fn an_untrusted_claude_spawn_is_refused_before_it_starts() {
        let home = crate::tmpdir::base().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".claude.json"), r#"{"projects":{}}"#).unwrap();
        let (calls, r) = program_spawn("claude", &[]).await;
        let _ = std::fs::remove_file(home.join(".claude.json"));
        let e = r.error.unwrap_or_default();
        assert!(e.contains("Claude Code would ask to trust"), "{e}");
        // Refused before anything is made: herdr made no tree, workspace or pane to tear down.
        assert!(calls.is_empty(), "{calls:?}");
    }

    /// Claude Code 2.1's input box at rest, as a fresh pane shows it.
    pub(crate) const READY_BOX: &str = " ▐▛███▜▌   Claude Code v2.1\n\n────────────────────────\n❯ Try \"how do I log an error?\"\n────────────────────────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n";

    /// Claude Code 2.1's folder-trust dialog, as a fresh untrusted folder shows it (#487).
    pub(crate) const CLAUDE_TRUST: &str = "────────\n Accessing workspace:\n\n /work/repo\n\n Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source\n project, or work from your team). If not, take a moment to review what's in this folder first.\n\n Claude Code'll be able to read, edit, and execute files here.\n\n Security guide\n\n ❯ No, exit\n   Yes, I trust this folder\n\n enter to confirm · esc to cancel\n";

    #[tokio::test]
    async fn a_hook_review_screen_fails_the_spawn_without_a_key() {
        let (calls, r) = codex_spawn(&[("pane.read", vec![pane_read(HOOK_REVIEW)])]).await;
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(e.starts_with(HOOK_REVIEW_CAUSE), "{e}");
        assert!(
            e.ends_with("1 needs review)   t trust all · enter review"),
            "{e}"
        );
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        // Trusting a hook is the operator's call: neither the brief nor a key reaches it.
        assert!(!calls.contains(&"agent.prompt"), "{calls:?}");
        assert!(!calls.contains(&"agent.send_keys"), "{calls:?}");
        assert!(calls.contains(&"pane.close"), "{calls:?}");
    }

    /// `tmux capture-pane` of a signed-out `cursor-agent` 2026.10.01 in a 40-row pane.
    pub(crate) const CURSOR_LOGIN: &str = "\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\
\x20                                              Cursor Agent\n\
\x20                                              v2026.10.01-e373342\n\
\x20                                              Press any key to log in...\n\
\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n";

    /// A stand-in `grok` that answers `inspect` for the tree it runs in, with `loaded` rules.
    fn grok_stand_in(loaded: u32) {
        let bin = crate::tmpdir::base().unwrap().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let guard = super::grok::guard_program().unwrap();
        let guard = guard.display();
        let hook = |matcher: &str| {
            format!(
                "{{\"event\":\"pre_tool_use\",\"matcher\":\"{matcher}\",\
                 \"target\":\"{guard} hook bash --grok\",\
                 \"source\":{{\"type\":\"project\",\"path\":\"%s/.grok/hooks\"}}}}"
            )
        };
        let body = format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo 'grok 2.0.25'; exit; }}\n\
             [ \"$1\" = models ] && exit\n\
             printf '{{\"projectTrusted\":true,\"permissions\":{{\"loaded\":{loaded},\
             \"sources\":[]}},\"hooks\":[{},{}]}}' \"$PWD\" \"$PWD\"\n",
            hook("Bash"),
            hook(".*")
        );
        crate::write_script(&bin.join("grok"), &body);
        crate::write_script(
            &bin.join("herdr"),
            "#!/bin/sh\nmkdir -p \"$GROK_HOME/hooks\" && cd \"$GROK_HOME/hooks\" && \
             touch herdr.json herdr-agent-state.sh\n",
        );
    }

    async fn grok_spawn(screen: &str) -> (Vec<(String, Value)>, SpawnResult) {
        program_spawn("grok", &[("pane.read", vec![pane_read(screen)])]).await
    }

    #[tokio::test]
    async fn a_signed_out_grok_is_refused_before_a_tree() {
        let bin = crate::tmpdir::base().unwrap().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        crate::write_script(
            &bin.join("grok"),
            "#!/bin/sh\n[ \"$1\" = --version ] && { echo 'grok 2.0.25'; exit; }\n\
             echo 'You are not authenticated.'\n",
        );
        let (calls, r) = grok_spawn("").await;
        let e = r.error.unwrap_or_default();
        assert!(!r.ok && e.contains("signed out"), "{e}");
        assert!(e.contains("login"), "{e}");
        assert!(
            !calls.iter().any(|(m, _)| m == "worktree.create"),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn a_grok_with_rules_of_someone_elses_is_not_started() {
        grok_stand_in(3);
        let (calls, r) = grok_spawn("").await;
        let e = r.error.unwrap_or_default();
        assert!(!r.ok && e.contains("permission rules"), "{e}");
        assert!(!calls.iter().any(|(m, _)| m == "agent.start"), "{calls:?}");
    }

    /// The old npm `grok-cli` answers `--version` with a bare number.
    #[tokio::test]
    async fn another_program_called_grok_is_refused_by_its_file_before_a_tree() {
        let bin = crate::tmpdir::base().unwrap().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        crate::write_script(&bin.join("grok"), "#!/bin/sh\necho 1.0.1\n");
        let (calls, r) = grok_spawn("").await;
        let e = r.error.unwrap_or_default();
        let file = bin.join("grok").display().to_string();
        assert!(!r.ok && e.contains(&file), "{e}");
        assert!(
            e.contains("is not Grok Build") && e.contains("1.0.1"),
            "{e}"
        );
        assert!(
            !calls.iter().any(|(m, _)| m == "worktree.create"),
            "{calls:?}"
        );
    }

    /// The signed-out screen of Grok Build 2.0.25 (`tmux capture-pane`), art left out.
    #[tokio::test]
    async fn a_guarded_grok_starts_asking_and_a_signed_out_one_gets_no_key() {
        grok_stand_in(0);
        let screen = "  Grok Build\n    v2.0.25\n  Choose a sign-in method\n  ▶ Sign in with Grok Build\n\
                      \x20 Select ↑/↓ | Continue Enter | Continue signed out Esc | Quit Ctrl+q\n\n";
        let (calls, r) = grok_spawn(screen).await;
        let e = r.error.unwrap_or_default();
        assert!(!r.ok && e.starts_with(GROK_SIGNIN_CAUSE), "{e}");
        let start = &calls.iter().find(|(m, _)| m == "agent.start").unwrap().1;
        assert_eq!(
            start["args"],
            json!([
                "--trust",
                "--sandbox",
                "agent-fleet",
                "--allow",
                "Bash(agent-fleet *)",
                "--permission-mode",
                "default"
            ]),
            "{start}"
        );
        for export in ["GROK_HOME=", "export PATH="] {
            assert!(
                calls.iter().any(|(_, p)| p.to_string().contains(export)),
                "{export}: {calls:?}"
            );
        }
        assert!(
            !calls
                .iter()
                .any(|(m, _)| m == "agent.prompt" || m == "agent.send_keys"),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn a_cursor_profile_that_would_start_grok_is_refused_before_a_tree() {
        let bin = crate::tmpdir::base().unwrap().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let program = bin.join("cursor-agent");
        crate::write_script(&program, "#!/bin/sh\necho 'grok 2.0.25 (d45bc0d81417)'\n");
        let (calls, r) = program_spawn("cursor", &[]).await;
        std::fs::remove_file(&program).unwrap();
        let e = r.error.unwrap_or_default();
        assert!(!r.ok);
        assert!(e.contains("is Grok Build"), "{e}");
        assert!(
            !calls.iter().any(|(m, _)| m == "worktree.create"),
            "{calls:?}"
        );
    }

    /// #2007: a host that does not know a profile's program says so before it makes a tree.
    #[tokio::test]
    async fn a_kind_the_host_does_not_know_is_refused_before_a_tree() {
        let (calls, r) = program_spawn("no-such-program", &[]).await;
        let e = r.error.unwrap_or_default();
        assert!(!r.ok);
        for said in ["profile \"", "on host h:", "no-such-program.toml in "] {
            assert!(e.contains(said), "{said}: {e}");
        }
        assert!(
            !calls.iter().any(|(m, _)| m == "worktree.create"),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn a_signed_out_cursor_fails_the_spawn_without_a_key() {
        let (calls, r) =
            program_spawn("cursor", &[("pane.read", vec![pane_read(CURSOR_LOGIN)])]).await;
        let e = r.error.unwrap_or_default();
        assert!(!r.ok);
        assert!(e.starts_with(CURSOR_LOGIN_CAUSE), "{e}");
        let start = &calls.iter().find(|(m, _)| m == "agent.start").unwrap().1;
        assert_eq!(start["args"], json!(["--trust"]), "{start}");
        // Any key on that screen starts a login.
        assert!(
            !calls
                .iter()
                .any(|(m, _)| m == "agent.prompt" || m == "agent.send_keys"),
            "{calls:?}"
        );
    }

    pub(crate) fn pane_read(text: &str) -> Value {
        json!({"result": {"type": "pane_read", "read": {"text": text}}})
    }

    /// #3253: the offer of the fullscreen renderer is named after the first slice of the wait,
    /// and no key is sent to it.
    #[tokio::test]
    async fn a_spawn_stops_at_claudes_renderer_offer_without_a_key() {
        let offer = "  Try the new fullscreen renderer?\n\n  ❯ 1. Yes, try it\n    2. Not now\n\n  enter to confirm · esc to cancel\n";
        let (calls, r) = trusted_spawn(
            "claude",
            &[
                ("agent.wait", vec![err("timeout")]),
                ("pane.read", vec![pane_read(offer)]),
            ],
        )
        .await;
        let e = r.error.unwrap();
        assert!(
            e.starts_with("claude offers its fullscreen renderer"),
            "{e}"
        );
        let names: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        // The look that saw the offer, and the last one before the pane closes (#3290).
        assert_eq!(names.iter().filter(|m| **m == "agent.wait").count(), 2);
        for key in ["agent.prompt", "agent.send_keys"] {
            assert!(!names.contains(&key), "{names:?}");
        }
    }

    /// #487: a screen that never shows claude's input box gets no key, whatever it says.
    #[tokio::test]
    async fn claude_gets_no_key_until_its_input_box_shows() {
        let _typed = crate::program::start::TypedOnly::here();
        let login = "  Select login method:\n ❯ 1. Claude account with subscription\n   2. Anthropic Console account\n";
        let (calls, r) = trusted_spawn("claude", &[("pane.read", vec![pane_read(login)])]).await;
        let e = r.error.unwrap();
        assert!(e.starts_with("claude never showed its input prompt"), "{e}");
        assert!(
            e.contains("Select login method"),
            "the screen rides along: {e}"
        );
        let names: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!names.contains(&"agent.prompt"), "{names:?}");
        assert!(!names.contains(&"agent.send_keys"), "{names:?}");
        // A screen that cannot be read before the brief gets no key either, and says why
        // (#489).
        let (calls, r) =
            program_spawn("claude", &[("pane.read", vec![err("pane_not_found")])]).await;
        let e = r.error.unwrap();
        assert!(e.contains("cannot read the screen before the brief"), "{e}");
        let names: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!names.contains(&"agent.prompt"), "{names:?}");
        assert!(!names.contains(&"agent.send_keys"), "{names:?}");
        // A slow start: the box shows on a later read, and the brief goes.
        let (calls, r) = program_spawn(
            "claude",
            &[("pane.read", vec![pane_read(""), pane_read(READY_BOX)])],
        )
        .await;
        assert!(r.ok, "{r:?}");
        assert!(calls.iter().any(|(m, _)| m == "agent.prompt"));
        // The stall path re-checks: a dialog drawn after the first brief gets no Enter.
        let (calls, r) = program_spawn(
            "claude",
            &[
                ("agent.prompt", vec![err("agent_prompt_timeout")]),
                (
                    "pane.read",
                    vec![pane_read(READY_BOX), pane_read(CLAUDE_TRUST)],
                ),
            ],
        )
        .await;
        assert!(!r.ok);
        let names: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(
            names.iter().filter(|m| **m == "agent.prompt").count(),
            1,
            "{names:?}"
        );
        assert!(!names.contains(&"agent.send_keys"), "{names:?}");
    }

    /// #487: the brief never lands on Claude's folder-trust dialog, whose Enter would answer it.
    #[tokio::test]
    async fn claudes_trust_dialog_fails_the_spawn_before_the_brief_without_a_key() {
        let (calls, r) =
            program_spawn("claude", &[("pane.read", vec![pane_read(CLAUDE_TRUST)])]).await;
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(e.starts_with(CLAUDE_TRUST_CAUSE), "{e}");
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!calls.contains(&"agent.prompt"), "{calls:?}");
        assert!(!calls.contains(&"agent.send_keys"), "{calls:?}");
        assert!(calls.contains(&"pane.close"), "{calls:?}");
    }

    #[tokio::test]
    async fn the_hooks_dialog_fails_the_spawn_without_a_key() {
        let (calls, r) = codex_spawn(&[("pane.read", vec![pane_read(HOOKS_DIALOG)])]).await;
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(e.starts_with(HOOK_REVIEW_CAUSE), "{e}");
        assert!(e.ends_with("enter confirm · esc skip"), "{e}");
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!calls.contains(&"agent.prompt"), "{calls:?}");
        assert!(!calls.contains(&"agent.send_keys"), "{calls:?}");
        assert!(calls.contains(&"pane.close"), "{calls:?}");
    }

    #[tokio::test]
    async fn a_hook_review_screen_after_the_brief_fails_the_spawn() {
        let _typed = crate::program::start::TypedOnly::here();
        let (calls, r) = codex_spawn(&[(
            "pane.read",
            vec![
                pane_read("› Explain this codebase\n"),
                pane_read(HOOK_REVIEW),
            ],
        )])
        .await;
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(e.starts_with(HOOK_REVIEW_CAUSE), "{e}");
        assert!(e.ends_with("t trust all · enter review"), "{e}");
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(calls.iter().filter(|m| **m == "agent.prompt").count(), 1);
        assert!(calls.contains(&"pane.close"), "{calls:?}");
    }

    #[tokio::test]
    async fn an_unreadable_screen_before_the_brief_sends_no_brief() {
        let _typed = crate::program::start::TypedOnly::here();
        let (calls, r) = codex_spawn(&[("pane.read", vec![err("pane_read_failed")])]).await;
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(e.contains("cannot read the screen before the brief"), "{e}");
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!calls.contains(&"agent.prompt"), "{calls:?}");
        assert!(!calls.contains(&"agent.send_keys"), "{calls:?}");
    }

    #[tokio::test]
    async fn a_normal_codex_spawn_still_succeeds() {
        let (_, r) =
            codex_spawn(&[("pane.read", vec![pane_read("› Explain this codebase\n")])]).await;
        assert!(r.ok, "{r:?}");
    }

    /// A fresh codex agent in `state` on the hook-review screen, with a lead.
    fn hook_screen_state(state: AgentState) -> State {
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.episodes.clear();
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.kind = Some("codex".into());
        a.state = state;
        a.since = Utc::now();
        a.worked = None;
        s
    }

    async fn check_twice(host: &Arc<Host>, s: &State) -> crate::stuck::Cause {
        let a = s.agents["agent:h/s/a"].clone();
        let mut eps = Default::default();
        let mut last = None;
        for _ in 0..2 {
            last = crate::stuck::check(host, s, &[], &mut eps, "agent:h/s/a", &a, Utc::now()).await;
        }
        last.unwrap().0
    }

    fn tells(host: &Host) -> Vec<MsgSent> {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) => Some(m.clone()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_hook_review_screen_is_a_permission_wait_at_once() {
        // herdr may call the screen idle, blocked, or done (as it does codex's fresh screen).
        for state in [AgentState::Idle, AgentState::Blocked, AgentState::Done] {
            let dir = tempfile::tempdir().unwrap();
            let _co = checkout(dir.path());
            let (host, _stub) =
                run(dir.path(), &[("agent.read", vec![pane_read(HOOK_REVIEW)])]).await;
            let c = check_twice(&host, &hook_screen_state(state)).await;
            assert_eq!(c.kind, StuckCause::Permission, "{state:?}");
            assert_eq!(c.detail, HOOK_REVIEW_CAUSE);
            let t = tells(&host);
            assert_eq!(t.len(), 1, "{state:?}: {t:?}");
            assert_eq!(t[0].to, "agent:h/s/lead");
            assert_eq!(t[0].kind, "PERMISSION");
            assert!(t[0].text.contains(HOOK_REVIEW_CAUSE), "{}", t[0].text);
        }
    }

    #[tokio::test]
    async fn a_held_agent_on_the_hook_screen_stays_held() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[("agent.read", vec![pane_read(HOOK_REVIEW)])]).await;
        let mut s = hook_screen_state(AgentState::Idle);
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "t",
                TaskState::Working,
                Some("agent:h/s/a".into()),
                Utc::now(),
            ),
        );
        s.blockers.insert(
            "b1".into(),
            crate::state::Blocker {
                agent: None,
                task: Some("task:p/1".into()),
                what: "waits on purpose".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
                by: "agent:h/s/x".into(),
                since: Utc::now(),
                woken: None,
            },
        );
        assert_eq!(check_twice(&host, &s).await.kind, StuckCause::Held);
        assert!(tells(&host).is_empty());
    }

    #[tokio::test]
    async fn a_normal_codex_prompt_is_no_permission_wait() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let screen =
            "› Explain this codebase\n\n  ? for shortcuts                100% context left\n";
        let (host, _stub) = run(dir.path(), &[("agent.read", vec![pane_read(screen)])]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.episodes.clear();
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.kind = Some("codex".into());
        a.since = Utc::now();
        a.worked = None;
        let a = a.clone();
        let got = crate::stuck::check(
            &host,
            &s,
            &[],
            &mut Default::default(),
            "agent:h/s/a",
            &a,
            Utc::now(),
        )
        .await
        .unwrap();
        assert_ne!(got.0.kind, StuckCause::Permission);
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            !evs.iter()
                .any(|e| matches!(&e.body, Body::Known(Known::MsgSent(_))))
        );
    }

    #[tokio::test]
    async fn a_brief_that_never_lands_names_the_screen() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let screen = "  Folder access\n\n  Trust this folder?\n\n> 1. Trust and continue\n\n\n";
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.prompt", vec![err("agent_prompt_stalled")]),
                ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
                (
                    "pane.read",
                    vec![json!({"result": {"type": "pane_read", "read": {"text": screen}}})],
                ),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let r = result(&host).unwrap();
        // #2714: a brief that failed frees its pane for rings.
        assert!(!host.being_briefed("w:1"));
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(
            e.contains("never took the brief"),
            "a dialog on screen refuses the re-send: {e}"
        );
        assert!(
            e.ends_with("  Folder access\n  Trust this folder?\n> 1. Trust and continue"),
            "{e}"
        );
        let read = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == "pane.read")
            .unwrap()
            .1
            .clone();
        assert_eq!(read["pane_id"], "w:1");
    }

    #[tokio::test]
    async fn an_agent_that_never_goes_idle_names_the_screen() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.wait", vec![err("timeout")]),
                (
                    "pane.read",
                    vec![json!({"result": {"read": {"text": "Update now?\n"}}})],
                ),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let e = result(&host).unwrap().error.unwrap();
        assert!(
            e.contains("never went idle") && e.ends_with("Update now?"),
            "{e}"
        );
    }

    /// The spawn's error when `agent.prompt` stalls and `pane.read` answers `read`.
    async fn stalled_with_screen(read: Value) -> String {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.prompt", vec![err("agent_prompt_stalled")]),
                ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
                ("pane.read", vec![read]),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        result(&host).unwrap().error.unwrap()
    }

    /// The screen showed no sign of the brief, and the agent has already said what it is.
    #[tokio::test]
    async fn a_role_the_agent_declared_counts_as_the_brief_taken() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run_hubbed(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.prompt", vec![err("agent_prompt_stalled")]),
                ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
                (
                    "pane.read",
                    vec![json!({"result": {"read": {"text": "?"}}})],
                ),
            ],
        )
        .await;
        let r = req(None);
        let role = Known::AgentRole(AgentRole {
            agent: r.agent.clone(),
            level: Some(Level::Implementer),
            lead: None,
            domain: None,
        });
        let own = Actor {
            id: r.agent.clone(),
            ..actor()
        };
        // Stamped after the attempt began, which is all the host compares.
        let mut said = Envelope::new(own, "p", role);
        said.ts = Utc::now() + chrono::Duration::minutes(1);
        host.client.write(&said).await.unwrap();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let done = result(&host).unwrap();
        assert!(done.ok, "{:?}", done.error);
    }

    #[tokio::test]
    async fn a_wide_screen_never_pushes_the_cause_out_and_a_blank_one_says_so() {
        let rule = "\u{2500}".repeat(200);
        let wide = format!("{}last\n", format!("{rule}\n").repeat(15));
        let e = stalled_with_screen(json!({"result": {"read": {"text": wide}}})).await;
        assert!(
            e.contains("never took the brief") && e.ends_with("last"),
            "{e}"
        );
        let e = stalled_with_screen(json!({"result": {"read": {"text": "\n \n"}}})).await;
        assert!(e.ends_with("(the screen is blank)"), "{e}");
        let e = stalled_with_screen(json!({"result": {"other": 1}})).await;
        assert!(
            e.ends_with("(unreadable: no read.text in herdr's reply)"),
            "{e}"
        );
        let e = stalled_with_screen(err("pane_not_found")).await;
        assert!(
            e.contains("cannot read the screen before the Enter")
                && e.contains("(unreadable: herdr pane.read"),
            "{e}"
        );
    }

    /// A spawn of profile `codex` (kind codex) with `script`; the stub's calls and the result.
    async fn codex_spawn(script: &[(&str, Vec<Value>)]) -> (Vec<(String, Value)>, SpawnResult) {
        program_spawn("codex", script).await
    }

    /// A claude whose guard cannot be found gets no tree and no pane; another program is not
    /// asked for it.
    #[tokio::test]
    async fn no_claude_starts_without_its_guard() {
        let base = crate::tmpdir::base().unwrap();
        std::fs::create_dir_all(base.join("no-guard")).unwrap();
        let (calls, r) = program_spawn("claude", &[]).await;
        let e = r.error.unwrap();
        assert!(
            e.contains("claude is not started: the fleet's guard"),
            "{e}"
        );
        assert!(calls.is_empty(), "{calls:?}");
        let (calls, _) = program_spawn("codex", &[]).await;
        assert!(calls.iter().any(|(m, _)| m == "worktree.create"));
    }

    /// A spawn of profile `kind` (prefix `cx-`) against the stub, `script` after the worktree.
    pub(crate) async fn program_spawn(
        kind: &str,
        script: &[(&str, Vec<Value>)],
    ) -> (Vec<(String, Value)>, SpawnResult) {
        let (_dir, host, stub, r) = program_setup(kind, script).await;
        let open = &mut Default::default();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            open,
        )
        .await;
        let calls = stub.calls.lock().unwrap().clone();
        (calls, result(&host).unwrap())
    }

    /// Which config folder a claude profile of a test reads. `Home` is the test home, where no
    /// `.claude.json` lies: claude would ask about the folder there.
    enum ClaudeConfig<'a> {
        Home,
        Trusted,
        At(&'a Path),
    }

    /// `program_spawn` with a made-up config that trusts the checkout.
    async fn trusted_spawn(
        kind: &str,
        script: &[(&str, Vec<Value>)],
    ) -> (Vec<(String, Value)>, SpawnResult) {
        let (_dir, host, stub, r) = program_setup_with(kind, script, ClaudeConfig::Trusted).await;
        let open = &mut Default::default();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            open,
        )
        .await;
        let calls = stub.calls.lock().unwrap().clone();
        (calls, result(&host).unwrap())
    }

    async fn program_setup(
        kind: &str,
        script: &[(&str, Vec<Value>)],
    ) -> (tempfile::TempDir, Arc<Host>, Arc<Stub>, SpawnRequested) {
        program_setup_with(kind, script, ClaudeConfig::Home).await
    }

    async fn program_setup_with(
        kind: &str,
        script: &[(&str, Vec<Value>)],
        config: ClaudeConfig<'_>,
    ) -> (tempfile::TempDir, Arc<Host>, Arc<Stub>, SpawnRequested) {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let config = match config {
            ClaudeConfig::Home => None,
            ClaudeConfig::At(folder) => Some(folder.to_path_buf()),
            ClaudeConfig::Trusted => {
                let folder = dir.path().join("claude-config");
                std::fs::create_dir_all(&folder).unwrap();
                let key = co.to_string_lossy().into_owned();
                let said = json!({"projects": {key: {"hasTrustDialogAccepted": true}}});
                std::fs::write(folder.join(".claude.json"), said.to_string()).unwrap();
                Some(folder)
            }
        };
        let env = config.map_or_else(String::new, |folder| {
            format!("env = {{ CLAUDE_CONFIG_DIR = \"{}\" }}\n", folder.display())
        });
        // agy's spawn asks its version: this stand-in answers, never the machine's program.
        if kind == "agy" {
            let bin = crate::tmpdir::base().unwrap().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            crate::write_script(&bin.join("agy"), "#!/bin/sh\necho 1.6.5\n");
        }
        if kind == "codex" {
            crate::program::codex_stand_in(None);
        }
        let toml_path = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml_path).unwrap();
        // Only claude needs its browser tools left on here (its browser-off args read a config
        // the test home lacks); codex keeps the browser-off path its profiles run (#489).
        let browser = if kind == "claude" {
            "browser = true\n"
        } else {
            ""
        };
        std::fs::write(
            &toml_path,
            format!(
                "{body}\n[profiles.codex]\nkind = \"{kind}\"\nprefix = \"cx-\"\n{browser}{env}"
            ),
        )
        .unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let mut sc = vec![("worktree.create", vec![created(wt.to_str().unwrap())])];
        sc.extend(script.iter().cloned());
        let (host, stub) = run(dir.path(), &sc).await;
        let mut r = req(None);
        r.profile = "codex".into();
        r.name = "cx-7".into();
        r.agent = "agent:h/s/cx-7".into();
        (dir, host, stub, r)
    }

    fn waits(calls: &[(String, Value)]) -> Vec<Value> {
        calls
            .iter()
            .filter(|(n, _)| n == "agent.wait")
            .map(|(_, p)| p["until"].clone())
            .collect()
    }

    /// #3290: claude and codex are started with a first message that names the brief's file, so
    /// nothing of the brief is typed.
    #[tokio::test]
    async fn the_brief_is_a_file_the_first_message_names() {
        use std::os::unix::fs::PermissionsExt as _;
        for kind in ["claude", "codex"] {
            let (calls, r) = program_spawn(kind, &[]).await;
            assert!(r.ok, "{kind}: {r:?}");
            assert!(!calls.iter().any(|(m, _)| m == "agent.prompt"), "{calls:?}");
            let (_, start) = calls.iter().find(|(m, _)| m == "agent.start").unwrap();
            let args: Vec<String> = serde_json::from_value(start["args"].clone()).unwrap();
            let [.., dashes, line] = &args[..] else {
                panic!("{args:?}")
            };
            assert_eq!(dashes, "--");
            let says = "is the brief the fleet gives you, the agent cx-7:";
            assert!(line.contains(says), "{line}");
            let file = crate::tmpdir::dir("agent:h/s/cx-7")
                .unwrap()
                .join("brief/brief.md");
            assert!(line.contains(&*file.to_string_lossy()), "{line}");
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(file.parent().unwrap()), 0o700);
            let brief = std::fs::read_to_string(&file).unwrap();
            assert!(brief.contains(&req(None).brief), "{brief}");
            assert!(!line.contains(&req(None).brief), "{line}");
        }
    }

    struct Left {
        _dir: tempfile::TempDir,
        host: Arc<Host>,
        stub: Arc<Stub>,
        state: State,
        open: BTreeMap<String, OpenStart>,
    }

    impl Left {
        async fn look(&mut self, after: chrono::Duration) {
            let now = self
                .open
                .values()
                .next()
                .map_or_else(Utc::now, |o| o.proving.since);
            look_at_open(&self.host, &self.state, &mut self.open, now + after).await;
        }

        fn script(&self, method: &str, says: Value) {
            let mut script = self.stub.script.lock().unwrap();
            script.insert(method.into(), vec![says]);
        }

        fn called(&self, method: &str) -> usize {
            self.stub.calls().iter().filter(|m| *m == method).count()
        }

        /// How often whoever asked heard that no turn has been seen.
        fn said(&self) -> usize {
            let events = self.host.replica.lock().unwrap().all().unwrap();
            let told = |e: &&Event| matches!(&e.body, Body::Known(Known::MsgSent(m)) if m.text.contains("not known yet"));
            events.iter().filter(told).count()
        }
    }

    /// A start of `kind` that showed no turn: `done` and `idle` are also what a program shows
    /// that never started one.
    async fn left_open(kind: &str) -> Left {
        left_open_with(kind, ClaudeConfig::Home).await
    }

    async fn left_open_with(kind: &str, config: ClaudeConfig<'_>) -> Left {
        let script = [("agent.wait", vec![err("timeout")])];
        let (_dir, host, stub, r) = program_setup_with(kind, &script, config).await;
        let sp = spawn_of(r);
        let mut state = State::default();
        state.spawns.insert("req1".into(), sp.clone());
        let mut open = BTreeMap::new();
        execute(&host, "req1", &sp, &state, busy(&host), &mut open).await;
        Left {
            _dir,
            host,
            stub,
            state,
            open,
        }
    }

    #[tokio::test]
    async fn a_first_message_with_no_turn_seen_is_left_open() {
        for kind in ["claude", "codex"] {
            let left = left_open(kind).await;
            assert_eq!(left.open.len(), 1, "{kind}");
            assert!(result(&left.host).is_none(), "{kind}");
            assert_eq!(left.called("pane.close"), 0);
            assert_eq!(left.called("agent.start"), 1);
            assert_eq!(left.called("agent.prompt"), 0);
        }
    }

    fn tells_of(host: &Host, kind: &str) -> Vec<crate::event::MsgSent> {
        let events = host.replica.lock().unwrap().all().unwrap();
        let of = |e: Event| match e.body {
            Body::Known(Known::MsgSent(m)) if m.kind == kind && m.reference == "req1" => Some(m),
            _ => None,
        };
        events.into_iter().filter_map(of).collect()
    }

    /// #3346: a start at claude's first screens needs a person: its word rings, says the
    /// command and who runs it, once; and its end names the trust, also where it was given
    /// meanwhile.
    #[tokio::test]
    async fn an_open_start_that_needs_the_trust_says_so_once_and_at_its_end() {
        let config = tempfile::tempdir().unwrap();
        let folder = config.path().join("claude");
        let mut left = left_open_with("claude", ClaudeConfig::At(&folder)).await;
        left.look(pane::SAY_AFTER).await;
        left.look(pane::SAY_AFTER).await;
        let got = tells_of(&left.host, "BLOCKED");
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(tells_of(&left.host, "INFO").is_empty());
        assert_eq!(got[0].to, "agent:h/s/me");
        for part in [
            "not known yet whether",
            "does not trust",
            "CLAUDE_CONFIG_DIR=",
            "Only the person can do that",
            "Do not start this task again",
        ] {
            assert!(got[0].text.contains(part), "{part}: {}", got[0].text);
        }

        let co = left._dir.path().join("co").to_string_lossy().into_owned();
        let said = serde_json::json!({"projects": {co: {"hasTrustDialogAccepted": true}}});
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(".claude.json"), said.to_string()).unwrap();
        left.look(pane::GIVE_UP_AFTER).await;
        let error = result(&left.host).unwrap().error.unwrap();
        assert!(error.starts_with(CLAUDE_TRUST_CAUSE), "{error}");
    }

    /// Where the trust is not in question, the word stays an `INFO` and the end names none.
    #[tokio::test]
    async fn an_open_start_of_a_program_with_no_trust_to_give_stays_as_it_was() {
        let mut left = left_open("codex").await;
        left.look(pane::SAY_AFTER).await;
        assert_eq!(tells_of(&left.host, "INFO").len(), 1);
        assert!(tells_of(&left.host, "BLOCKED").is_empty());
        left.look(pane::GIVE_UP_AFTER).await;
        let error = result(&left.host).unwrap().error.unwrap();
        assert!(!error.contains(CLAUDE_TRUST_CAUSE), "{error}");
    }

    #[tokio::test]
    async fn an_open_start_is_said_once_and_given_up_at_the_end() {
        let mut left = left_open_with("claude", ClaudeConfig::Trusted).await;
        left.look(chrono::Duration::seconds(30)).await;
        assert_eq!(left.said(), 0);
        left.look(pane::SAY_AFTER).await;
        left.look(pane::SAY_AFTER).await;
        assert_eq!(left.said(), 1);
        assert_eq!(tells_of(&left.host, "INFO").len(), 1);
        assert!(result(&left.host).is_none());
        left.look(pane::GIVE_UP_AFTER).await;
        let error = result(&left.host).unwrap().error.unwrap();
        assert!(error.contains("its pane was closed"), "{error}");
        assert!(left.open.is_empty());
        assert_eq!(left.called("pane.close"), 1);
    }

    #[tokio::test]
    async fn a_proof_ends_an_open_start_well_also_at_the_last_moment() {
        for after in [chrono::Duration::seconds(30), pane::GIVE_UP_AFTER] {
            let mut left = left_open("claude").await;
            reported(&left.host, "agent:h/s/cx-7", "claude", Utc::now());
            left.look(after).await;
            assert!(result(&left.host).unwrap().ok);
            assert!(left.open.is_empty());
            assert_eq!(left.called("pane.close"), 0);
        }
    }

    /// The program ended or somebody closed its pane; or a dialog the fleet knows stands there.
    #[tokio::test]
    async fn a_gone_program_or_a_known_dialog_ends_an_open_start() {
        let bare = json!({ "result": { "process_info": {
            "shell_pid": 1, "foreground_process_group_id": 1 } } });
        for (method, says, why) in [
            ("pane.process_info", bare, NO_TURN_SEEN),
            ("pane.process_info", err("pane_not_found"), NO_TURN_SEEN),
            ("pane.read", pane_read(CLAUDE_TRUST), "trust"),
        ] {
            let mut left = left_open("claude").await;
            left.script(method, says);
            left.look(chrono::Duration::seconds(30)).await;
            let error = result(&left.host).unwrap().error.unwrap();
            assert!(error.contains(why), "{error}");
            assert!(left.open.is_empty());
        }
    }

    /// A multiplexer that cannot be asked closes nothing: the start stays until its time is up,
    /// then is answered failed.
    #[tokio::test]
    async fn an_open_start_whose_pane_cannot_be_looked_at_is_answered_and_nothing_closed() {
        let mut left = left_open("claude").await;
        left.script("pane.process_info", err("busy"));
        left.script("pane.read", err("busy"));
        left.look(chrono::Duration::seconds(30)).await;
        assert_eq!(left.open.len(), 1);
        left.look(pane::GIVE_UP_AFTER).await;
        let error = result(&left.host).unwrap().error.unwrap();
        assert!(error.contains("could not be looked at"), "{error}");
        assert!(left.open.is_empty());
        assert_eq!(left.called("pane.close"), 0);
    }

    /// A request answered meanwhile is dropped from the open ones and nothing of it is touched.
    #[tokio::test]
    async fn an_open_start_answered_elsewhere_is_left_alone() {
        let mut left = left_open("claude").await;
        left.state.spawns.clear();
        left.look(pane::GIVE_UP_AFTER).await;
        assert!(left.open.is_empty());
        assert!(result(&left.host).is_none());
        assert_eq!(left.called("pane.close"), 0);
    }

    #[tokio::test]
    async fn no_start_is_begun_while_the_most_are_open() {
        let mut left = left_open("claude").await;
        let mut seen = Seen::default();
        let first = left.open.remove("req1").unwrap();
        let sp = first.sp.clone();
        let (kind, pane_id) = (first.proving.kind.clone(), first.proving.pane.clone());
        for n in 0..pane::MAX_OPEN {
            let id = format!("open{n}");
            left.state.spawns.insert(id.clone(), sp.clone());
            let start = OpenStart {
                state: pane::LeftOpen::Quiet,
                sp: sp.clone(),
                made: Made::default(),
                done: Done {
                    pane: pane_id.clone(),
                    worktree: String::new(),
                    branch: None,
                    unguarded: None,
                    open: None,
                },
                proving: Proving {
                    kind: kind.clone(),
                    pane: pane_id.clone(),
                    since: Utc::now(),
                    session: None,
                    brief: String::new(),
                    asked: false,
                },
            };
            seen.open.insert(id, start);
        }
        left.state.spawns.clear();
        for id in seen.open.keys() {
            left.state.spawns.insert(id.clone(), sp.clone());
        }
        let mut next = sp.request.clone();
        next.name = "cx-8".into();
        next.agent = "agent:h/s/cx-8".into();
        left.state.spawns.insert("req2".into(), spawn_of(next));
        let starts = left.called("agent.start");
        serve(&left.host, &left.state, &[], &mut seen).await;
        assert_eq!(left.called("agent.start"), starts);
        assert!(!seen.ids.contains("req2"));
        assert_eq!(seen.open.len(), pane::MAX_OPEN);
    }

    #[tokio::test]
    async fn a_program_gone_or_at_a_dialog_has_not_taken_its_first_message() {
        let front = |pid: u32| {
            json!({ "result": { "process_info": {
                "shell_pid": 1, "foreground_process_group_id": pid } } })
        };
        for (script, why) in [
            (
                // In front at the look after the start, gone by the next.
                ("pane.process_info", vec![front(7), front(1)]),
                "the program ended and no turn of it was seen. Before you give the task out",
            ),
            (("pane.read", vec![pane_read(CLAUDE_TRUST)]), "trust"),
        ] {
            let (_, r) =
                program_spawn("claude", &[("agent.wait", vec![err("timeout")]), script]).await;
            let error = r.error.unwrap();
            assert!(error.contains(why), "{error}");
        }
    }

    /// A `prompt` of `agent` from `program`, reported at `ts`.
    fn reported(host: &Host, agent: &str, program: &str, ts: DateTime<Utc>) {
        let actor = Actor {
            kind: ActorKind::Agent,
            id: agent.into(),
        };
        let signal = Known::AgentSignal(AgentSignal {
            agent: agent.into(),
            program: program.into(),
            signal: "prompt".into(),
            detail: None,
        });
        let mut event = Envelope::new(actor, "p", signal).into_event();
        event.ts = ts;
        host.replica.lock().unwrap().append(&event).unwrap();
    }

    /// The program's own report of the prompt is proof, whatever the screen's state says: also
    /// one sent before the multiplexer could name the program. One older than the start is none.
    #[tokio::test]
    async fn a_reported_prompt_proves_a_first_message() {
        let since = Utc::now();
        let after = since + chrono::Duration::milliseconds(1);
        let before = since - chrono::Duration::seconds(1);
        for (program, ts, taken) in [
            ("claude", after, true),
            ("?", after, true),
            ("?", before, false),
            ("claude", before, false),
            ("grok", after, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (host, _stub) = run(dir.path(), &[("agent.wait", vec![err("timeout")])]).await;
            let mut r = req(None);
            r.agent = "agent:h/s/cx-7".into();
            reported(&host, &r.agent, program, ts);
            let got = super::pane::first_message_taken(&host, &r, "claude", "w:1", since, None)
                .await
                .unwrap();
            let got = matches!(got, super::Brief::Taken { .. });
            assert_eq!(got, taken, "{program} {ts}");
        }
    }

    /// A hand-off's successor runs as `<name>-next` until its ok: the replaced agent's own
    /// prompt meanwhile proves nothing for it, and its brief is not written over.
    #[tokio::test]
    async fn the_replaced_agents_prompt_and_brief_are_not_its_successors() {
        let (old, next) = ("agent:h/s/cx-7", "agent:h/s/cx-7-next");
        let had = super::brief_file(old, "old").unwrap();
        let new = super::brief_file(next, "new").unwrap();
        assert_ne!(had, new);
        assert_eq!(std::fs::read_to_string(had).unwrap(), "old");
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = run(dir.path(), &[("agent.wait", vec![err("timeout")])]).await;
        let since = Utc::now();
        for program in ["claude", "?"] {
            reported(
                &host,
                old,
                program,
                since + chrono::Duration::milliseconds(1),
            );
        }
        let mut r = req(None);
        r.agent = next.into();
        let got = super::pane::first_message_taken(&host, &r, "claude", "w:1", since, None)
            .await
            .unwrap();
        assert!(matches!(got, super::Brief::NeverTook));
    }

    /// #3290: the first start carried the brief, so a program gone at the first look is not
    /// started again once it reported a prompt.
    #[tokio::test]
    async fn no_second_start_once_the_first_message_was_reported() {
        let gone = json!({ "result": { "process_info": {
            "shell_pid": 1, "foreground_process_group_id": 1 } } });
        for (prompted, starts) in [(false, 2), (true, 1)] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let wt = co.join("wt");
            std::fs::create_dir(&wt).unwrap();
            let script = [
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("pane.process_info", vec![gone.clone()]),
            ];
            let (host, stub) = run(dir.path(), &script).await;
            let mut r = req(None);
            r.profile = "sonnet".into();
            r.name = "s-7".into();
            r.agent = "agent:h/s/s-7".into();
            if prompted {
                let later = Utc::now() + chrono::Duration::hours(1);
                reported(&host, &r.agent, "?", later);
            }
            execute(
                &host,
                "req1",
                &spawn_of(r),
                &State::default(),
                busy(&host),
                &mut Default::default(),
            )
            .await;
            let started = stub.calls().iter().filter(|m| *m == "agent.start").count();
            assert_eq!(started, starts, "prompted {prompted}");
        }
    }

    /// Whatever would close the pane, the time, a dialog or a bare shell, the proof is asked
    /// once more after it.
    #[tokio::test]
    async fn a_proof_at_the_last_look_still_counts() {
        let bare = json!({ "result": { "process_info": {
            "shell_pid": 1, "foreground_process_group_id": 1 } } });
        for (way, then) in [
            ("the time", ("pane.read", vec![pane_read("")])),
            ("a dialog", ("pane.read", vec![pane_read(CLAUDE_TRUST)])),
            ("a bare shell", ("pane.process_info", vec![bare])),
        ] {
            let dir = tempfile::tempdir().unwrap();
            // The look before finds no turn; only the one after it finds `working`.
            let late = vec![err("timeout"), json!({"result": {}})];
            let (host, stub) = run(dir.path(), &[("agent.wait", late), then]).await;
            let mut r = req(None);
            r.agent = "agent:h/s/cx-7".into();
            let got =
                super::pane::first_message_taken(&host, &r, "claude", "w:1", Utc::now(), None)
                    .await
                    .unwrap();
            assert!(matches!(got, super::Brief::Taken { .. }), "{way}");
            let looks = stub.calls().iter().filter(|m| *m == "agent.wait").count();
            assert_eq!(looks, 2, "{way}");
        }
    }

    #[tokio::test]
    async fn a_screen_not_read_once_does_not_fail_a_first_message() {
        let dir = tempfile::tempdir().unwrap();
        let script = [
            ("pane.read", vec![err("busy"), pane_read("")]),
            ("agent.wait", vec![err("timeout"), json!({"result": {}})]),
        ];
        let (host, stub) = run(dir.path(), &script).await;
        let mut r = req(None);
        r.agent = "agent:h/s/cx-7".into();
        let got = super::pane::first_message_taken(&host, &r, "codex", "w:1", Utc::now(), None)
            .await
            .unwrap();
        assert!(matches!(got, super::Brief::Taken { .. }));
        // Read once and not, then asked again.
        assert!(stub.calls().iter().filter(|m| *m == "agent.wait").count() > 1);
    }

    /// The multiplexer holds the name of a program that ended at once: a second start's
    /// refusal says nothing of what happened. A name taken before the first keeps its words.
    #[tokio::test]
    async fn a_name_held_after_the_first_start_is_not_what_the_person_reads() {
        let gone = json!({ "result": { "process_info": {
            "shell_pid": 1, "foreground_process_group_id": 1 } } });
        let (took, held) = (json!({"result": {}}), err("agent_name_taken"));
        for (starts, second) in [(vec![took, held.clone()], true), (vec![held], false)] {
            let script = [
                ("pane.process_info", vec![gone.clone()]),
                ("pane.read", vec![pane_read("claude: bye")]),
                ("agent.start", starts),
            ];
            let (_, r) = program_spawn("claude", &script).await;
            let error = r.error.unwrap();
            let plain = "the program ended and no turn of it was seen";
            assert_eq!(error.contains(plain), second, "{error}");
            assert_eq!(error.contains("agent_name_taken"), !second, "{error}");
            assert_eq!(error.contains("claude: bye"), second, "{error}");
        }
    }

    #[tokio::test]
    async fn a_codex_resting_at_done_gets_its_brief() {
        let _typed = crate::program::start::TypedOnly::here();
        // codex 0.172's fresh home screen: herdr reports `done`, never `idle` (#305).
        let done = json!({"result": {"type": "agent_info", "agent": {"agent_status": "done"}}});
        let (calls, res) = codex_spawn(&[("agent.wait", vec![done])]).await;
        assert!(res.ok, "{res:?}");
        assert_eq!(waits(&calls), [json!(["idle", "done"])]);
        assert!(calls.iter().any(|(n, _)| n == "agent.prompt"));
    }

    #[tokio::test]
    async fn after_a_stall_done_is_not_taken_for_started() {
        let _typed = crate::program::start::TypedOnly::here();
        // At rest codex is `done`: after the Enter only working|blocked proves the brief landed.
        let (calls, res) = codex_spawn(&[
            ("agent.prompt", vec![err("agent_prompt_stalled")]),
            ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
        ])
        .await;
        assert!(!res.ok);
        assert_eq!(
            waits(&calls),
            [json!(["idle", "done"]), json!(["working", "blocked"])]
        );
        assert_eq!(calls.iter().filter(|(n, _)| n == "agent.prompt").count(), 2);
    }

    /// #649's `Brief` re-send gate: a second prompt only when the composer still shows —
    /// an agent already chewing on a landed brief never sees it twice.
    #[tokio::test]
    async fn a_brief_re_sends_only_while_the_box_still_shows() {
        let _typed = crate::program::start::TypedOnly::here();
        // The composer is up: the stall gets one Enter, then one re-send that lands.
        let (calls, res) = codex_spawn(&[
            (
                "agent.prompt",
                vec![err("agent_prompt_stalled"), json!({"result": {}})],
            ),
            ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
            ("pane.read", vec![pane_read("› Explain this codebase\n")]),
        ])
        .await;
        assert!(res.ok, "{res:?}");
        assert_eq!(calls.iter().filter(|(n, _)| n == "agent.prompt").count(), 2);
        // No composer on screen — the agent is already working on a landed brief — the
        // re-send is refused: a brief never lands twice.
        let (calls, res) = codex_spawn(&[
            ("agent.prompt", vec![err("agent_prompt_stalled")]),
            ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
            ("pane.read", vec![pane_read("⠋ working on it…\n")]),
        ])
        .await;
        assert!(!res.ok);
        assert_eq!(
            calls.iter().filter(|(n, _)| n == "agent.prompt").count(),
            1,
            "{calls:?}"
        );
        assert!(
            res.error.unwrap().contains("never took"),
            "the NeverTook state names itself"
        );
    }

    /// The re-send gate reads `kind`'s own composer, not codex's: a devin box opens with
    /// `❭`, an agy box with `>`. A stall on either still earns the one re-send.
    #[tokio::test]
    async fn a_devin_or_agy_brief_re_sends_while_its_own_composer_shows() {
        let devin = format!(
            "○ done with the last thing\n{0}\n❭ Ask Devin to build features\n{0}\nSWE-2.1 Medium · bypass   Context: 10%\n",
            "─".repeat(60)
        );
        let agy = format!(
            "Antigravity CLI 1.3.6\n{0}\n>\n{0}\n? for shortcuts            Gemini 3.8 Flash · high\n",
            "─".repeat(60)
        );
        for (kind, screen) in [("devin", devin), ("agy", agy)] {
            let (calls, res) = program_spawn(
                kind,
                &[
                    (
                        "agent.prompt",
                        vec![err("agent_prompt_stalled"), json!({"result": {}})],
                    ),
                    ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
                    ("pane.read", vec![pane_read(&screen)]),
                ],
            )
            .await;
            assert!(
                res.ok,
                "{kind}: the brief re-sends while its composer shows: {res:?}"
            );
            assert_eq!(
                calls.iter().filter(|(n, _)| n == "agent.prompt").count(),
                2,
                "{kind}: {calls:?}"
            );
        }
    }

    /// Their boxes stay drawn while they work — devin's `❭` then holding "Guide Devin
    /// while it works" under an `(esc` spinner, agy's bare `>` under an `esc to cancel`
    /// footer — so a busy screen is no place to re-send: the brief never lands twice.
    #[tokio::test]
    async fn a_busy_devin_or_agy_screen_refuses_the_re_send() {
        let devin = format!(
            " ✓ Edited ./a.rs +1\n\n⠈⠃ Thinking · 2m 45s (esc twice to interrupt)\n{0}\n❭ Guide Devin while it works\n{0}\nSWE-2.1 Medium · bypass   Context: 10%\n",
            "─".repeat(60)
        );
        let agy = format!(
            "{0}\n> Count from 1 to 40\n⣽  Generating...\n{0}\n>\n{0}\nesc to cancel            Gemini 3.8 Flash · high\n",
            "─".repeat(60)
        );
        for (kind, screen) in [("devin", devin), ("agy", agy)] {
            let (calls, res) = program_spawn(
                kind,
                &[
                    ("agent.prompt", vec![err("agent_prompt_stalled")]),
                    ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
                    ("pane.read", vec![pane_read(&screen)]),
                ],
            )
            .await;
            assert!(!res.ok, "{kind}: {res:?}");
            assert_eq!(
                calls.iter().filter(|(n, _)| n == "agent.prompt").count(),
                1,
                "{kind}: a working screen is no place to re-send: {calls:?}"
            );
            assert!(
                res.error.unwrap().contains("never took"),
                "{kind}: the NeverTook state names itself"
            );
        }
    }

    /// A spawn of codex in a worktree that holds `config` as the repository's, under `more` of
    /// its profile: how it ended, and whether the program was started.
    async fn guarded_codex(config: &str, more: &str) -> (Option<String>, bool) {
        codex_after("", "", config, more).await
    }

    /// The same in a pane whose start-up files ran `startup` and which runs `at_prompt` at each
    /// prompt.
    async fn codex_after(
        startup: &str,
        at_prompt: &str,
        config: &str,
        more: &str,
    ) -> (Option<String>, bool) {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let toml_path = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml_path).unwrap();
        let codex = "[profiles.codex]\nkind = \"codex\"\nprefix = \"cx-\"\n";
        std::fs::write(&toml_path, format!("{body}\n{codex}{more}\n")).unwrap();
        let wt = co.join("wt");
        std::fs::create_dir_all(wt.join(".codex")).unwrap();
        std::fs::write(wt.join(".codex/config.toml"), config).unwrap();
        let made = [("worktree.create", vec![created(wt.to_str().unwrap())])];
        let (host, stub) = run(dir.path(), &made).await;
        stub.shell.lock().unwrap().push(startup.into());
        *stub.at_prompt.lock().unwrap() = at_prompt.into();
        let mut r = req(None);
        r.profile = "codex".into();
        r.name = "cx-7".into();
        r.agent = "agent:h/s/cx-7".into();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let error = result(&host).unwrap().error;
        let calls = stub.calls.lock().unwrap();
        (error, calls.iter().any(|(m, _)| m == "agent.start"))
    }

    /// Every program but grok may be the coordinator by a spawn in place; where the guard does not
    /// reach, who asked is told once: by their own command, or by the host for its handoff.
    #[tokio::test]
    async fn a_spawn_takes_every_program_as_the_coordinator_and_says_who_has_no_guard() {
        for (kind, by, told) in [
            ("devin", "host:h", true),
            ("agy", "host:h", true),
            ("opencode", "host:h", true),
            ("omp", "host:h", true),
            ("omp", "human:me", false),
            ("codex", "host:h", false),
        ] {
            crate::program::codex_stand_in(None);
            let bin = crate::tmpdir::base().unwrap().join("bin");
            crate::write_script(&bin.join("agy"), "#!/bin/sh\necho 1.6.5\n");
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let toml_path = co.join(".agent-fleet/fleet.toml");
            let body = std::fs::read_to_string(&toml_path).unwrap();
            let profile = format!("[profiles.other]\nkind = \"{kind}\"\nprefix = \"o-\"\n");
            std::fs::write(&toml_path, format!("{body}\n{profile}")).unwrap();
            let made = vec![ws_created("unused")];
            let (host, _stub) = run(dir.path(), &[("workspace.create", made)]).await;
            let mut r = req(None);
            r.profile = "other".into();
            r.name = "coordinator".into();
            r.agent = "agent:h/s/coordinator".into();
            r.level = Some(Level::RootCoordinator);
            r.lead = None;
            r.in_place = true;
            let mut sp = spawn_of(r);
            sp.by = by.into();
            execute(
                &host,
                "req1",
                &sp,
                &State::default(),
                busy(&host),
                &mut Default::default(),
            )
            .await;
            let done = result(&host).unwrap();
            assert!(done.ok, "{kind}: {done:?}");
            let all = host.replica.lock().unwrap().all().unwrap();
            let said: Vec<&MsgSent> = all
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::MsgSent(m)) if m.reference.starts_with("unguarded:") => {
                        Some(m)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(said.len(), usize::from(told), "{kind} by {by}: {said:?}");
            assert!(said.iter().all(|m| m.text.contains(kind)), "{said:?}");
        }
    }

    /// Its guard is a file in its tree, and a person's checkout gets none: by no way does it work
    /// there, and nothing is opened or written.
    #[tokio::test]
    async fn grok_never_works_in_a_checkout() {
        for (in_place, handed) in [(true, false), (true, true), (false, true)] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let toml_path = co.join(".agent-fleet/fleet.toml");
            let body = std::fs::read_to_string(&toml_path).unwrap();
            let profile = "[profiles.other]\nkind = \"grok\"\nprefix = \"o-\"\n";
            std::fs::write(&toml_path, format!("{body}\n{profile}")).unwrap();
            let (host, stub) = run(dir.path(), &[]).await;
            let mut r = req(handed.then(|| co.display().to_string()));
            r.profile = "other".into();
            r.level = Some(Level::RootCoordinator);
            r.in_place = in_place;
            r.replaces = handed.then(|| "agent:h/s/dv-7".into());
            execute(
                &host,
                "req1",
                &spawn_of(r),
                &State::default(),
                busy(&host),
                &mut Default::default(),
            )
            .await;
            let why = result(&host).unwrap().error.unwrap();
            assert!(why.contains("grok cannot work in place"), "{why}");
            assert!(stub.calls().is_empty(), "{:?}", stub.calls());
            assert!(!co.join(".grok").exists());
        }
    }

    /// It would skip the guard and run on: it is not started, and the spawn says why.
    #[tokio::test]
    async fn a_codex_that_would_skip_the_guard_is_not_started() {
        let no = "does not run the fleet's guard";
        crate::program::codex_stand_in(None);
        assert_eq!(guarded_codex("", "").await, (None, true));
        // The folder is trusted for the run, so the repository's own config counts.
        let (e, started) = guarded_codex("[features]\nhooks = false\n", "").await;
        assert!(!started && e.as_ref().unwrap().contains(no), "{e:?}");
        // The codex on the profile's PATH is the one that starts, so it is the one asked.
        let elsewhere = tempfile::tempdir().unwrap();
        let old = "#!/bin/sh\n[ $1 = --help ] && echo ' --no-daemon' && exit\nread a; read b; read c\n\
                   echo '{\"id\":2,\"result\":{\"data\":[]}}'\n";
        crate::write_script(&elsewhere.path().join("codex"), old);
        let path = format!("env = {{ PATH = {:?} }}", elsewhere.path());
        let (e, started) = guarded_codex("", &path).await;
        assert!(!started && e.as_ref().unwrap().contains(no), "{e:?}");
        let none = "#!/bin/sh\n[ $1 = --version ] && echo codex-cli 0.155.0\n";
        crate::write_script(&elsewhere.path().join("codex"), none);
        let (e, started) = guarded_codex("", &path).await;
        assert!(!started && e.as_ref().unwrap().contains("0.155.0"), "{e:?}");
        let (e, started) = guarded_codex("", "args = [\"--profile\", \"work\"]").await;
        assert!(
            !started && e.as_ref().unwrap().contains("--profile"),
            "{e:?}"
        );
    }

    fn key_file(file: &Path, value: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(file, value).unwrap();
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// The config that is asked is the one that starts: the pane's shell says which, not the host.
    #[tokio::test]
    async fn codex_is_asked_with_the_config_of_its_panes_shell() {
        crate::program::codex_stand_in(None);
        let d = tempfile::tempdir().unwrap();
        let (off, on) = (d.path().join("off"), d.path().join("o n"));
        for (home, hooks) in [(&off, false), (&on, true)] {
            std::fs::create_dir(home).unwrap();
            let config = format!("[features]\nhooks = {hooks}\n");
            std::fs::write(home.join("config.toml"), config).unwrap();
        }
        let no = "does not run the fleet's guard";
        for (home, starts) in [(&off, false), (&on, true)] {
            let home = home.display().to_string();
            let set = format!("export CODEX_HOME='{home}'");
            let key = d.path().join("key");
            key_file(&key, &home);
            let by_file = format!("env_file = {{ CODEX_HOME = {key:?} }}");
            let by_profile = format!("env = {{ CODEX_HOME = {home:?} }}");
            for (startup, more) in [(&*set, ""), ("", &*by_file), ("", &*by_profile)] {
                let (e, started) = codex_after(startup, "", "", more).await;
                assert_eq!(started, starts, "{startup}{more}: {e:?}");
                assert!(
                    starts || e.as_ref().is_some_and(|e| e.contains(no)),
                    "{more}: {e:?}"
                );
            }
        }
        // Set, but no program gets it.
        let here = format!("CODEX_HOME='{}'", off.display());
        assert_eq!(codex_after(&here, "", "", "").await, (None, true));
    }

    /// What the shell sets or takes out at each prompt stands above what the profile sets.
    #[tokio::test]
    async fn a_config_picked_at_each_prompt_is_asked_whatever_the_profile_says() {
        crate::program::codex_stand_in(None);
        let d = tempfile::tempdir().unwrap();
        let usual = crate::tmpdir::base().unwrap().join(".codex");
        let (off, on) = (d.path().join("off"), d.path().join("on"));
        for (home, hooks) in [(&off, false), (&on, true), (&usual, false)] {
            std::fs::create_dir_all(home).unwrap();
            let config = format!("[features]\nhooks = {hooks}\n");
            std::fs::write(home.join("config.toml"), config).unwrap();
        }
        let set = |home: &Path| format!("export CODEX_HOME='{}'", home.display());
        let key = d.path().join("key");
        for (late, profiles, starts) in [
            (set(&off), &on, false),
            (set(&on), &off, true),
            ("unset CODEX_HOME".into(), &on, false),
        ] {
            key_file(&key, &profiles.display().to_string());
            for more in [
                format!("env = {{ CODEX_HOME = {profiles:?} }}"),
                format!("env_file = {{ CODEX_HOME = {key:?} }}"),
            ] {
                let (e, started) = codex_after("", &late, "", &more).await;
                assert_eq!(started, starts, "{late} {more}: {e:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_codex_start_trusts_its_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        crate::program::codex_stand_in(None);
        let toml_path = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml_path).unwrap();
        std::fs::write(
            &toml_path,
            format!(
                "{body}\n[profiles.codex]\nkind = \"codex\"\nargs = [\"--search\"]\nprefix = \"cx-\"\n"
            ),
        )
        .unwrap();
        // A dot and a quote in the path: the key must survive TOML quoting whole.
        let real_dir = co.join("w.t\"q");
        std::fs::create_dir(&real_dir).unwrap();
        // Reached through a symlink, as a checkout registered by a linked path is.
        let wt = co.join("link");
        std::os::unix::fs::symlink(&real_dir, &wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let mut r = req(None);
        r.profile = "codex".into();
        r.name = "cx-7".into();
        r.agent = "agent:h/s/cx-7".into();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        let start = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == "agent.start")
            .unwrap()
            .1
            .clone();
        assert_eq!(start["kind"], "codex");
        let args: Vec<String> = serde_json::from_value(start["args"].clone()).unwrap();
        assert_eq!(args[..2], ["--search", "-c"]);
        let v: toml::Table = toml::from_str(&args[2]).unwrap();
        // As given and as codex's cwd sees it: a symlinked path (macOS /var, /tmp) is keyed by both.
        let real = std::fs::canonicalize(&real_dir).unwrap();
        for key in [wt.to_str().unwrap(), real.to_str().unwrap()] {
            assert_eq!(
                v["projects"][key]["trust_level"].as_str(),
                Some("trusted"),
                "{key}: {}",
                args[2]
            );
        }
        // An outdated codex asks to update before its prompt: the brief would wait on it.
        assert_eq!(args[3..5], ["-c", "check_for_update_on_startup=false"]);
        // The fleet's guard, for this run only.
        for (i, start) in crate::program::CODEX_GUARD.iter().enumerate() {
            assert!(args[6 + 2 * i].starts_with(start), "{args:?}");
        }
    }

    #[tokio::test]
    async fn a_failed_start_hands_back_pane_worktree_and_branch() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        let made = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["worktree", "add", "-q", "-b", "dv-7"])
            .arg(&wt)
            .status()
            .unwrap();
        assert!(made.success());
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.start", vec![err("agent_broken")]),
            ],
        )
        .await;
        let begun = crate::treelock::unfinished_add(&co);
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(begun.exists(), "another add under way");
        let calls = stub.calls();
        assert!(calls.contains(&"pane.close".into()), "{calls:?}");
        assert!(calls.contains(&"worktree.remove".into()), "{calls:?}");
        let r = result(&host).unwrap();
        assert!(!r.ok && r.error.as_deref().unwrap().contains("agent.start"));
    }

    #[tokio::test]
    async fn a_failed_in_place_spawn_closes_the_workspace_and_never_touches_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let (host, stub) = run(
            dir.path(),
            &[
                ("workspace.create", vec![ws_created("unused")]),
                ("agent.start", vec![err("agent_broken")]),
            ],
        )
        .await;
        let mut r = req(None);
        r.in_place = true;
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let calls = stub.calls();
        assert!(calls.contains(&"pane.close".into()), "{calls:?}");
        assert!(calls.contains(&"workspace.close".into()), "{calls:?}");
        assert!(!calls.contains(&"worktree.remove".into()), "{calls:?}");
        assert!(co.join(".git").is_dir());
        assert!(!result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn in_place_with_a_worktree_is_refused_before_anything_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, stub) = run(dir.path(), &[]).await;
        let mut r = req(Some("/w".into()));
        r.in_place = true;
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let res = result(&host).unwrap();
        assert!(!res.ok && res.error.unwrap().contains("mutually exclusive"));
        assert!(stub.calls().is_empty());
    }

    #[tokio::test]
    async fn mcp_for_a_program_that_is_not_claude_is_refused_before_anything_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, stub) = run(dir.path(), &[]).await;
        let mut r = req(None);
        r.profile = "devin".into();
        r.mcp = vec!["db".into()];
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let res = result(&host).unwrap();
        let why = res.error.unwrap();
        let want =
            "mcp: profile \"devin\" runs devin; only a claude agent keeps MCP servers by name";
        assert!(!res.ok && why.contains(want), "{why}");
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        // The CLI asks the same before it writes the request.
        assert!(check_mcp_kind("sonnet", "claude", &["db".into()]).is_ok());
        assert!(check_mcp_kind("devin", "devin", &[]).is_ok());
    }

    /// #3377: a host that cannot check what the work needs starts nothing for it.
    #[tokio::test]
    async fn a_spawn_with_needs_is_refused_before_anything_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, stub) = run(dir.path(), &[]).await;
        let mut r = req(None);
        r.needs = Some(crate::event::Needs {
            browser: true,
            folders: Vec::new(),
        });
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let res = result(&host).unwrap();
        let why = res.error.unwrap();
        assert!(
            !res.ok && why.contains("cannot check what the work needs"),
            "{why}"
        );
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
    }

    #[tokio::test]
    async fn a_pane_another_agent_took_is_not_closed_nor_reported_failed() {
        // herdr reuses pane ids: a pane another agent holds is not the replaced agent's to
        // close — and not a failed close: nothing of the replaced agent is left in it, so
        // there is nothing to report the lead to `retire --pane-only` for.
        let dir = tempfile::tempdir().unwrap();
        let other = json!({"result": {"agent":
            {"name": "other", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run(dir.path(), &[("agent.get", vec![other])]).await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
        assert!(!stub.calls().contains(&"pane.close".into()));
    }

    /// #2864: the replaced session is the predecessor, so its close takes its `-prev` pane
    /// (#1356) as it did; a row per kind of name.
    #[tokio::test]
    async fn the_replaced_panes_close_takes_its_own_name_and_a_prev_one() {
        for (name, closes) in [
            ("dv-7", true),
            ("dv-7-prev", true),
            ("dv-7-prev-2", true),
            ("dv-7-next", false),
            ("other", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let got = json!({"result": {"agent":
                {"name": name, "pane_id": "w9:p1", "workspace_id": "ws9"}}});
            let (host, stub) = run(dir.path(), &[("agent.get", vec![got])]).await;
            let [asked, answered] = spawned_old("agent:h/s/dv-7");
            let mut s = State::default();
            s.apply(&asked);
            s.apply(&answered);
            assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
            assert_eq!(
                stub.calls().contains(&"pane.close".into()),
                closes,
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn a_workspace_gone_with_the_closed_pane_counts_the_replaced_closed() {
        // #699: herdr removes a workspace when its last pane goes, so `workspace.close` after
        // a landed `pane.close` answers `workspace_not_found` — the goal met, not a failure
        // the lead must close by hand. This is what every named handoff reported.
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("workspace.close", vec![err("workspace_not_found")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
        let calls = stub.calls();
        assert!(calls.contains(&"pane.close".into()) && calls.contains(&"workspace.close".into()));
    }

    #[tokio::test]
    async fn a_pane_already_gone_counts_the_replaced_closed() {
        // #699: the pane died between the spawn landing and the close — `agent.get` and
        // `pane.close` both answer `*_not_found`; reporting failure retries a close that
        // can never land on a dead pane.
        let dir = tempfile::tempdir().unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("agent.get", vec![err("agent_not_found")]),
                ("pane.close", vec![err("pane_not_found")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
        assert_eq!(stub.calls(), ["agent.get"]);
    }

    #[tokio::test]
    async fn an_unreadable_pane_that_closes_counts_the_replaced_closed() {
        // `agent_not_found` names no holder: the id may be a reused pane's shell, so nothing
        // proves it is the replaced agent's to close — it is not closed, nor reported open.
        let dir = tempfile::tempdir().unwrap();
        let (host, stub) = run(dir.path(), &[("agent.get", vec![err("agent_not_found")])]).await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
        assert_eq!(stub.calls(), ["agent.get"]);
    }

    #[tokio::test]
    async fn an_agent_get_error_that_proves_nothing_closes_nothing() {
        // M1 of #707: a transient `agent.get` error on a reused pane id must not reach
        // `pane.close` — the pane may be a newcomer's. Reported open: unverified.
        let dir = tempfile::tempdir().unwrap();
        let (host, stub) = run(dir.path(), &[("agent.get", vec![err("internal_error")])]).await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(!close_replaced(&host, &s.spawns[&asked.id], None).await);
        assert_eq!(stub.calls(), ["agent.get"]);
    }

    #[tokio::test]
    async fn a_reply_naming_no_agent_closes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent": {"pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run(dir.path(), &[("agent.get", vec![got])]).await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
        assert_eq!(stub.calls(), ["agent.get"]);
    }

    #[tokio::test]
    async fn a_real_workspace_close_error_still_reports_the_closed_pane_closed() {
        // M3 of #707: `pane.close` lands; `workspace.close` fails with a non-gone code. The
        // pane is what `old_closed` tracks, so it is closed.
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("workspace.close", vec![err("workspace_wedged")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
        assert_eq!(stub.calls(), ["agent.get", "pane.close", "workspace.close"]);
    }

    #[tokio::test]
    async fn a_workspace_close_counts_the_pane_it_took_with_it() {
        // #699: a pane that refuses its own close goes with its workspace's — herdr closes
        // the workspace's panes with it.
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, _) = run(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("pane.close", vec![err("pane_wedged")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
    }

    #[tokio::test]
    async fn a_pane_and_workspace_that_both_refuse_report_open() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, _) = run(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("pane.close", vec![err("pane_wedged")]),
                ("workspace.close", vec![err("workspace_wedged")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(!close_replaced(&host, &s.spawns[&asked.id], None).await);
    }

    #[tokio::test]
    async fn a_workspace_gone_before_a_refused_pane_close_counts_the_replaced_closed() {
        // #699: the pane wedged on its own close but its workspace is already gone — herdr
        // cannot drop a workspace while a pane of it lives, so the pane went with it.
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("pane.close", vec![err("pane_wedged")]),
                ("workspace.close", vec![err("workspace_not_found")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
        assert_eq!(stub.calls(), ["agent.get", "pane.close", "workspace.close"]);
    }

    #[tokio::test]
    async fn a_refusal_that_is_not_the_gone_code_is_not_a_close() {
        // #700: only the call's own `*_not_found` counts as already gone — another refusal
        // whose text happens to carry "not_found" (`method_not_found` here) is a real failure.
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, _) = run(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("pane.close", vec![err("method_not_found")]),
                ("workspace.close", vec![err("workspace_wedged")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(!close_replaced(&host, &s.spawns[&asked.id], None).await);
    }

    /// A `Mux::Orca` host on `mux/orca.rs`'s `orca` shell stub; `files` are its `<cmd>-<sub>.json`
    /// (or `<cmd>.json`) replies in `dir`.
    fn orca_host(dir: &Path, files: &[(&str, &str)]) -> Arc<Host> {
        for (name, body) in files {
            std::fs::write(dir.join(name), body).unwrap();
        }
        let mut cfg = host_cfg(dir, dir.join("herdr.sock"), false);
        cfg.mux = crate::mux::Mux::Orca(crate::mux::tests::stub(dir));
        host_of(dir, cfg)
    }

    #[tokio::test]
    async fn a_noop_workspace_close_on_orca_cannot_count_the_pane_it_never_took() {
        // #700: on Orca `workspace.close` is a no-op (`mux/orca.rs`: its workspace is its tree's
        // terminals) — a refused `pane.close` stays refused, no matter what the workspace
        // close answers.
        let dir = tempfile::tempdir().unwrap();
        let host = orca_host(
            dir.path(),
            &[
                (
                    "terminal-list.json",
                    r#"{"ok":true,"result":{"terminals":[{"handle":"w9:p1","tabId":"a","leafId":"l","title":"fleet:dv-7","worktreePath":"/w"}]}}"#,
                ),
                ("agent-list.json", r#"{"ok":true,"result":{"agents":[]}}"#),
                (
                    "terminal-close.json",
                    r#"{"ok":false,"error":{"code":"runtime_unavailable","message":"wedged"}}"#,
                ),
            ],
        );
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(!close_replaced(&host, &s.spawns[&asked.id], None).await);
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap_or_default();
        assert!(calls.contains("terminal"), "{calls}");
    }

    #[tokio::test]
    async fn a_handoff_opens_a_workspace_and_closes_the_replaced_agent() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let wt = dir.path().join("existing");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run_hubbed(
            dir.path(),
            &[
                ("workspace.create", vec![ws_created(wt.to_str().unwrap())]),
                (
                    "agent.get",
                    vec![json!({"result": {"agent": {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}})],
                ),
            ],
        )
        .await;
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.replaces = Some("agent:h/s/dv-7".into());
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        let mut state = State::default();
        // Up in the log the close is decided by, not in the state the start is run from.
        let up = up_claude("agent:h/s/dv-7");
        write_replayed(&host, &up).await;
        host.replica.lock().unwrap().append(&up).unwrap();
        for e in spawned_old("agent:h/s/dv-7") {
            write_replayed(&host, &e).await;
            state.apply(&e);
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        write_replayed(&host, &asked).await;
        state.apply(&asked);
        host.replica.lock().unwrap().append(&asked).unwrap();
        down_once_closed(&host, &stub, "agent:h/s/dv-7");
        execute(
            &host,
            &asked.id,
            &spawn_of(r),
            &state,
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let calls = stub.calls();
        assert_eq!(calls[0], "workspace.create");
        assert!(!calls.contains(&"worktree.create".into()));
        assert!(calls.contains(&"pane.close".into()) && calls.contains(&"workspace.close".into()));
        let got = stub.calls.lock().unwrap().clone();
        let pane_close = got
            .iter()
            .find(|(m, _)| m == "pane.close")
            .unwrap()
            .1
            .clone();
        let ws_close = got
            .iter()
            .find(|(m, _)| m == "workspace.close")
            .unwrap()
            .1
            .clone();
        assert_eq!(pane_close["pane_id"], "w9:p1");
        assert_eq!(ws_close["workspace_id"], "ws9");
        assert!(result(&host).unwrap().ok);
    }

    /// A claude in the pane `w9:p1` of `dv-7`, and a second session that writes under its name,
    /// both stood for by shells that end when their pipe closes.
    struct Records {
        dir: PathBuf,
        shells: Vec<std::process::Child>,
    }

    impl Records {
        fn new(dir: &Path) -> Self {
            let dir = dir.join("claude");
            std::fs::create_dir_all(dir.join("sessions")).unwrap();
            std::fs::create_dir_all(dir.join("daemon")).unwrap();
            let shell = |_| {
                std::process::Command::new("sh")
                    .args(["-c", "read _"])
                    .env("CLAUDE_CONFIG_DIR", &dir)
                    .env("AGENT_FLEET_AGENT", "agent:h/s/dv-7")
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                    .unwrap()
            };
            let shells = (0..2).map(shell).collect::<Vec<_>>();
            let pid = shells[0].id();
            let now = Utc::now().timestamp_millis();
            let held = json!({ "pid": pid, "sessionId": "old", "startedAt": now });
            std::fs::write(dir.join(format!("sessions/{pid}.json")), held.to_string()).unwrap();
            Records { dir, shells }
        }

        /// The second session: `moved` from the pane's own, or nobody's.
        fn second(&self, moved: bool) {
            Self::write_second(&self.dir, self.shells[1].id(), moved);
        }

        fn write_second(dir: &Path, pid: u32, moved: bool) {
            let worker = json!({ "sessionId": "second", "replPid": pid,
                "startedAt": Utc::now().timestamp_millis(),
                "dispatch": { "source": "shell" } });
            let all = json!({ "proto": 1, "workers": { "second01": worker } });
            std::fs::write(dir.join("daemon/roster.json"), all.to_string()).unwrap();
            if moved {
                let job = dir.join("jobs/second01");
                std::fs::create_dir_all(&job).unwrap();
                let state = json!({ "state": "idle", "sessionId": "second",
                    "movedFromSessionId": "old" });
                std::fs::write(job.join("state.json"), state.to_string()).unwrap();
            }
        }

        /// A new form of the program's records: nobody can read them.
        fn unreadable(&self) {
            std::fs::write(self.dir.join("daemon/roster.json"), "{half").unwrap();
        }

        fn stopped_by_a_person(&self) {
            std::fs::remove_file(self.dir.join("daemon/roster.json")).unwrap();
        }
    }

    impl Drop for Records {
        fn drop(&mut self) {
            for shell in &mut self.shells {
                drop(shell.stdin.take());
                let _ = shell.wait();
            }
        }
    }

    /// The host of a handoff of `dv-7`, whose pane holds the claude of `records`.
    async fn handoff_of_a_claude(
        dir: &Path,
        records: &Records,
    ) -> (Arc<Host>, Arc<Stub>, SpawnRequested, State) {
        let wt = dir.join("existing");
        std::fs::create_dir(&wt).unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let shell = json!({"result": {"process_info": {
            "shell_pid": records.shells[0].id(), "foreground_process_group_id": 7}}});
        let (host, stub) = run_hubbed(
            dir,
            &[
                ("workspace.create", vec![ws_created(wt.to_str().unwrap())]),
                ("agent.get", vec![got]),
                ("pane.process_info", vec![shell]),
            ],
        )
        .await;
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.replaces = Some("agent:h/s/dv-7".into());
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        let mut state = State::default();
        let up = Known::AgentUp(AgentUp {
            agent: "agent:h/s/dv-7".into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: Some("w9:p1".into()),
        });
        let up = Envelope::new(host_actor(), "p", up).into_event();
        for e in spawned_old("agent:h/s/dv-7").into_iter().chain([up]) {
            write_replayed(&host, &e).await;
            state.apply(&e);
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        (host, stub, r, state)
    }

    async fn ask_and_run(host: &Arc<Host>, r: &SpawnRequested, state: &mut State) {
        let asked = replacement_asked(r, &ulid::Ulid::new().to_string());
        write_replayed(host, &asked).await;
        state.apply(&asked);
        host.replica.lock().unwrap().append(&asked).unwrap();
        execute(
            host,
            &asked.id,
            &spawn_of(r.clone()),
            state,
            busy(host),
            &mut Default::default(),
        )
        .await;
    }

    /// #2506: refused before anything starts, and asked again once the person stopped it.
    #[tokio::test]
    async fn a_handoff_is_refused_before_it_starts_beside_a_session_nobody_can_end() {
        if crate::platform::environ(std::process::id()).is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let records = Records::new(dir.path());
        records.second(false);
        let (host, stub, r, mut state) = handoff_of_a_claude(dir.path(), &records).await;

        ask_and_run(&host, &r, &mut state).await;

        // The first answer in the log is the old agent's own start.
        let logged = host.replica.lock().unwrap().all().unwrap();
        let refused = logged.iter().rev().find_map(|e| match &e.body {
            Body::Known(Known::SpawnResult(r)) => Some(r.clone()),
            _ => None,
        });
        let refused = refused.unwrap();
        assert!(!refused.ok);
        let why = refused.error.unwrap();
        assert!(why.contains("claude stop second01"), "{why}");
        let calls = stub.calls();
        assert!(!calls.contains(&"workspace.create".into()), "{calls:?}");
        assert!(!calls.contains(&"pane.close".into()), "{calls:?}");

        records.stopped_by_a_person();
        let mut state = host.client.state().await.unwrap();
        down_once_closed(&host, &stub, "agent:h/s/dv-7");
        ask_and_run(&host, &r, &mut state).await;

        let calls = stub.calls();
        assert!(calls.contains(&"workspace.create".into()), "{calls:?}");
        assert!(calls.contains(&"pane.close".into()), "{calls:?}");
    }

    /// #2506: what the program moved is ended first; no proof of it, and the old pane stays.
    #[tokio::test]
    async fn a_handoff_leaves_the_old_pane_up_while_a_moved_session_may_run_on() {
        if crate::platform::environ(std::process::id()).is_none() {
            return;
        }
        SHORT_MOVED_TURN.set(Some(Duration::from_millis(100)));
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let records = Records::new(dir.path());
        // Moved, so not refused at the start; its "program" here is a shell, which ends nothing.
        records.second(true);
        let (host, stub, r, mut state) = handoff_of_a_claude(dir.path(), &records).await;

        ask_and_run(&host, &r, &mut state).await;

        let calls = stub.calls();
        assert!(calls.contains(&"workspace.create".into()), "{calls:?}");
        assert!(!calls.contains(&"pane.close".into()), "{calls:?}");
        let logged = host.replica.lock().unwrap().all().unwrap();
        let told = logged.iter().any(|e| {
            matches!(&e.body, Body::Known(Known::MsgSent(m)) if m.text.contains("may run on outside it"))
        });
        assert!(told, "the lead hears why the old pane is left up");

        // Stopped by a person, the fleet closes the pane itself.
        records.stopped_by_a_person();
        let up = Known::AgentUp(AgentUp {
            agent: r.agent.clone(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: Some("w9:p2".into()),
        });
        write_replayed(&host, &Envelope::new(host_actor(), "p", up).into_event()).await;
        let state = host.client.state().await.unwrap();
        close_kept(&host, &state).await;
        let calls = stub.calls();
        assert!(calls.contains(&"pane.close".into()), "{calls:?}");
    }

    /// #2506: the program moves the old session away while its replacement is being started. The
    /// pane then tells another session, and the one noted first is still asked about.
    #[tokio::test]
    async fn a_session_moved_during_its_handover_is_still_asked_about() {
        if crate::platform::environ(std::process::id()).is_none() {
            return;
        }
        SHORT_MOVED_TURN.set(Some(Duration::from_millis(100)));
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let records = Records::new(dir.path());
        let (host, stub, r, mut state) = handoff_of_a_claude(dir.path(), &records).await;
        let (folder, pane, second) = (
            records.dir.clone(),
            records.shells[0].id(),
            records.shells[1].id(),
        );
        *stub.on_call.lock().unwrap() = Some(Box::new(move |method| {
            if method != "workspace.create" {
                return;
            }
            let now = Utc::now().timestamp_millis();
            let list = json!({ "pid": pane, "sessionId": "list", "startedAt": now });
            let file = folder.join(format!("sessions/{pane}.json"));
            std::fs::write(file, list.to_string()).unwrap();
            Records::write_second(&folder, second, true);
        }));

        ask_and_run(&host, &r, &mut state).await;

        let calls = stub.calls();
        assert!(calls.contains(&"workspace.create".into()), "{calls:?}");
        assert!(!calls.contains(&"pane.close".into()), "{calls:?}");
    }

    /// #2506: records nobody can read hold a name that goes over, not a plain agent.
    #[tokio::test]
    async fn unreadable_records_hold_a_handoff_only_where_a_name_goes_over() {
        if crate::platform::environ(std::process::id()).is_none() {
            return;
        }
        for takes_name in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let _co = checkout(dir.path());
            let records = Records::new(dir.path());
            records.unreadable();
            let (host, stub, mut r, mut state) = handoff_of_a_claude(dir.path(), &records).await;
            r.takes_name = takes_name.then_some(true);
            if !takes_name {
                down_once_closed(&host, &stub, "agent:h/s/dv-7");
            }

            ask_and_run(&host, &r, &mut state).await;

            let calls = stub.calls();
            let started = calls.contains(&"workspace.create".into());
            assert_eq!(started, !takes_name, "{calls:?}");
            assert_eq!(
                calls.contains(&"pane.close".into()),
                !takes_name,
                "{calls:?}"
            );
            let logged = host.replica.lock().unwrap().all().unwrap();
            let said = logged.iter().any(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) => {
                    m.text.contains("was not proved") && m.text.contains("roster.json")
                }
                _ => false,
            });
            assert_eq!(said, !takes_name, "the lead hears which file and why");
        }
    }

    #[tokio::test]
    async fn a_handoff_without_folded_takeover_proof_leaves_the_replaced_agent_up() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let wt = dir.path().join("existing");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("workspace.create", vec![ws_created(wt.to_str().unwrap())]),
                (
                    "agent.get",
                    vec![json!({"result": {"agent": {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}})],
                ),
            ],
        )
        .await;
        let old = "agent:h/s/dv-7";
        let mut state = State::default();
        for e in spawned_old(old) {
            state.apply(&e);
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.replaces = Some(old.into());
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        // The request itself is absent here, so the ok answer cannot become `replaced` in the
        // target's handoff state. An empty move list must not read as "nothing was owned".
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &state,
            busy(&host),
            &mut Default::default(),
        )
        .await;

        let calls = stub.calls();
        assert!(
            !calls.contains(&"pane.close".into()) && !calls.contains(&"workspace.close".into()),
            "no handoff proof is not a clean handoff: {calls:?}"
        );
        let tell = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.clone()),
                _ => None,
            })
            .expect("the lead is told");
        assert!(
            tell.text.contains("handoff state could not be read")
                && !tell.text.contains("took over"),
            "{}",
            tell.text
        );
    }

    #[tokio::test]
    async fn a_handoff_reads_the_hub_for_work_the_replica_missed() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let [spawned, spawn_ok] = spawned_old(old);
        let old_spawn = [spawned, spawn_ok, up_claude(old)];
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let answered = replacement_answered(&asked, &r);
        // Both logs prove the handoff, but only the hub has the task assignment: the replica
        // is behind, exactly the lag the first move pass must not read as "nothing left to move".
        for e in old_spawn
            .into_iter()
            .chain([asked.clone(), answered.clone()])
        {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let owned = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old.into(),
            },
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old.into(),
                lead: None,
            }),
        )
        .task(task);
        host.client.write_exclusive(&owned).await.unwrap();

        down_once_closed(&host, &stub, "agent:h/s/dv-7");
        finish_up(&host, &spawn_of(r), true).await;

        let fresh = host.client.state().await.unwrap();
        assert_eq!(
            fresh.owner_of(task),
            Some("agent:h/s/dv-7-2"),
            "the authoritative hub pass moves what the replica had not seen"
        );
        assert!(
            stub.calls().contains(&"pane.close".into()),
            "with the work moved, the replaced pane closes: {:?}",
            stub.calls()
        );
    }

    /// #2698: the host stopped between the ok and `finish_up`; the next pass moves the tasks and
    /// closes the replaced pane, once, and leaves alone one that got work since.
    #[tokio::test]
    async fn a_handoff_nobody_finished_is_finished_by_a_later_pass_once() {
        // What is true of the old one since the ok, and whether it is still finished.
        for (since, finished) in [
            ("nothing", true),
            ("seen working 20 s after", true),
            ("seen working 150 s after", false),
            ("told", false),
            ("told, and the tell is unread", true),
            ("told, and it read the tell", false),
            ("a role set on the successor", true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let got = json!({"result": {"agent":
                {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
            let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
            let old = "agent:h/s/dv-7";
            let mut r = req(None);
            r.replaces = Some(old.into());
            r.name = "dv-7-2".into();
            r.agent = "agent:h/s/dv-7-2".into();
            let up = |agent: &str| {
                let up = crate::event::AgentUp {
                    agent: agent.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: crate::event::AgentState::Idle,
                    pane: None,
                };
                Envelope::new(host_actor(), "p", Known::AgentUp(up)).into_event()
            };
            // Ids are made in order: the old one came up before it was asked to be replaced.
            let [spawned, spawn_ok] = spawned_old(old);
            let old_up = up(old);
            let asked = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone())))
                .into_event();
            let mut answered = replacement_answered(&asked, &r);
            // Long enough ago that the spawn's own finish is not at it.
            answered.ts = chrono::Utc::now() - chrono::Duration::minutes(3);
            for e in [spawned, spawn_ok, old_up, asked, answered, up(&r.agent)] {
                write_replayed(&host, &e).await;
                host.replica.lock().unwrap().append(&e).unwrap();
            }
            if since == "a role set on the successor" {
                let role = AgentRole {
                    agent: r.agent.clone(),
                    level: Some(Level::Implementer),
                    lead: None,
                    domain: Some("set-since".into()),
                };
                let role = Envelope::new(actor(), "p", Known::AgentRole(role)).into_event();
                write_replayed(&host, &role).await;
                host.replica.lock().unwrap().append(&role).unwrap();
            }
            if since.starts_with("told, ") {
                let tell = crate::event::MsgSent {
                    to: old.into(),
                    kind: "ASK".into(),
                    reference: "r".into(),
                    text: "question".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                };
                let tell = Envelope::new(actor(), "p", Known::MsgSent(tell)).into_event();
                write_replayed(&host, &tell).await;
                if since.ends_with("it read the tell") {
                    let by = Actor {
                        kind: ActorKind::Agent,
                        id: old.into(),
                    };
                    let read: Known =
                        serde_json::from_value(json!({ "type": "msg.read", "data": {} })).unwrap();
                    let read = Envelope::new(by, "p", read).re(&tell.id).into_event();
                    write_replayed(&host, &read).await;
                }
            }
            let mut state = host.client.state().await.unwrap();
            if since.starts_with("told, ") {
                assert!(state.told.contains_key(old), "{since}");
                let unread = state.unread_for(old, Utc::now()).len();
                assert_eq!(unread, usize::from(finished), "{since}");
            }
            let ok = chrono::Utc::now() - chrono::Duration::minutes(3);
            let seen = |secs| Some(ok + chrono::Duration::seconds(secs));
            match since {
                "told" => drop(state.told.insert(old.into(), chrono::Utc::now())),
                "seen working 20 s after" => state.agents.get_mut(old).unwrap().worked = seen(20),
                "seen working 150 s after" => state.agents.get_mut(old).unwrap().worked = seen(150),
                _ => {}
            }
            down_once_closed(&host, &stub, old);
            host.handoffs_left(&state).await;
            host.handoffs_left(&state).await;
            let closes = stub.calls().iter().filter(|c| *c == "pane.close").count();
            assert_eq!(closes, usize::from(finished), "{since}: {:?}", stub.calls());
            if since == "a role set on the successor" {
                let now = host.client.state().await.unwrap();
                assert_eq!(now.roles[&r.agent].domain.as_deref(), Some("set-since"));
            }
        }
    }

    /// #3085: a turn at the handoff itself is no reason to leave the pane: the successor writes in
    /// the same tree from its first minute.
    #[tokio::test]
    async fn a_replaced_session_in_its_turn_is_closed_at_the_handoff() {
        let rule = "─".repeat(20);
        let busy = format!("✻ Thinking… (3s · esc to interrupt)\n\n{rule}\n❯ \n{rule}\n");
        let dir = tempfile::tempdir().unwrap();
        let (host, stub, r) = replaced_up(dir.path(), AgentState::Working, pane_read(&busy)).await;
        let state = host.client.state().await.unwrap();
        down_once_closed(&host, &stub, "agent:h/s/dv-7");
        finish_up(&host, state.spawn_of(&r.agent).unwrap(), true).await;
        assert!(stub.calls().contains(&"pane.close".to_string()));
        assert!(host.kept_panes.lock().unwrap().is_empty());
    }

    /// #1390: a later pass cuts no turn: an old session whose pane was left over a draft, or by a
    /// close that failed, and that works since, is left, by the record or by its screen alone, and
    /// closed once it rests. Its lead hears each new reason once.
    #[tokio::test]
    async fn a_replaced_session_that_works_is_closed_only_once_it_rests() {
        let rule = "─".repeat(20);
        let empty = format!("{rule}\n❯ \n{rule}\n");
        let busy = format!("✻ Thinking… (3s · esc to interrupt)\n\n{empty}");
        let drafted = format!("{rule}\n❯ half a thought\n{rule}\n");
        for (by_record, failed) in [(true, false), (false, false), (true, true)] {
            let case = format!("{by_record} {failed}");
            let dir = tempfile::tempdir().unwrap();
            let at_first = if failed { &empty } else { &drafted };
            let (host, stub, r) =
                replaced_up(dir.path(), AgentState::Idle, pane_read(at_first)).await;
            let script = |what: &'static str, answer: Value| {
                stub.script
                    .lock()
                    .unwrap()
                    .insert(what.into(), vec![answer]);
            };
            if failed {
                script("pane.close", err("pane_wedged"));
                script("workspace.close", err("workspace_wedged"));
            }
            let mut state = host.client.state().await.unwrap();
            let successor = state.spawn_of(&r.agent).unwrap().clone();
            finish_up(&host, &successor, true).await;
            assert_eq!(host.kept_panes.lock().unwrap().len(), 1, "{case}");
            script("pane.close", json!({"result": {}}));
            script("workspace.close", json!({"result": {}}));
            let closes = || stub.calls().iter().filter(|c| *c == "pane.close").count();
            let at_handoff = closes();
            assert_eq!(at_handoff > 0, failed, "{case}");
            let said = || {
                let all = host.replica.lock().unwrap().all().unwrap();
                let to_lead = |e: &Event| match &e.body {
                    Body::Known(Known::MsgSent(m)) if m.to == "agent:h/s/me" => {
                        Some(m.text.clone())
                    }
                    _ => None,
                };
                all.iter().filter_map(to_lead).collect::<Vec<_>>()
            };
            let first = said().len();
            let pass = async |state: &State| {
                for kept in host.kept_panes.lock().unwrap().values_mut() {
                    kept.tried = None;
                }
                close_kept(&host, state).await;
            };
            let now_in = |state: &mut State, to: &str| {
                let to = json!({ "agent": "agent:h/s/dv-7", "state": to });
                let to = Known::AgentState(serde_json::from_value(to).unwrap());
                let to = Envelope::new(host_actor(), "p", to).into_event();
                state.apply(&to);
                host.replica.lock().unwrap().append(&to).unwrap();
            };

            // Somebody gave it a turn since: that is news, once.
            match by_record {
                true => {
                    script("agent.read", pane_read(&empty));
                    now_in(&mut state, "working");
                }
                false => script("agent.read", pane_read(&busy)),
            }
            for _ in 0..3 {
                pass(&state).await;
            }
            assert_eq!(closes(), at_handoff, "{case}: {:?}", stub.calls());
            let told = said();
            assert_eq!(told.len(), first + 1, "{case}: {told:?}");
            let last = told.last().unwrap();
            assert!(last.contains("still working"), "{case}: {last}");
            assert!(!last.contains("ask retire"), "{case}: {last}");

            // At rest it goes, and nothing more is said.
            script("agent.read", pane_read(&empty));
            now_in(&mut state, "idle");
            pass(&state).await;
            assert_eq!(closes(), at_handoff + 1, "{case}: {:?}", stub.calls());
            assert!(host.kept_panes.lock().unwrap().is_empty(), "{case}");
            assert_eq!(said().len(), told.len(), "{case}");
        }
    }

    /// A host whose handoff of `dv-7` to `dv-7-2` was answered ok minutes ago and not finished:
    /// both are up, `dv-7` in `old_state` with `screen` in its pane.
    async fn replaced_up(
        dir: &Path,
        old_state: AgentState,
        screen: Value,
    ) -> (Arc<Host>, Arc<Stub>, SpawnRequested) {
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let script = [("agent.get", vec![got]), ("agent.read", vec![screen])];
        let (host, stub) = run_hubbed(dir, &script).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.lead = Some("agent:h/s/me".into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let up = |agent: &str, pane: &str, state| {
            let up = Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state,
                pane: Some(pane.into()),
            });
            Envelope::new(host_actor(), "p", up).into_event()
        };
        let lead = up("agent:h/s/me", "w9:p9", AgentState::Idle);
        let role = Known::AgentRole(AgentRole {
            agent: "agent:h/s/me".into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        });
        let role = Envelope::new(host_actor(), "p", role).into_event();
        let [spawned, spawn_ok] = spawned_old(old);
        let old_up = up(old, "w9:p1", old_state);
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let mut answered = replacement_answered(&asked, &r);
        // Long enough ago that a later pass takes the handoff up.
        answered.ts = Utc::now() - chrono::Duration::minutes(3);
        let new_up = up(&r.agent, "w9:p2", AgentState::Idle);
        for e in [
            lead, role, spawned, spawn_ok, old_up, asked, answered, new_up,
        ] {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        (host, stub, r)
    }

    /// #1390: a replaced pane that did not close at the handoff is closed by a later pass.
    #[tokio::test]
    async fn a_replaced_pane_whose_close_failed_is_closed_by_a_later_pass() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let rule = "─".repeat(20);
        let empty = pane_read(&format!("{rule}\n❯ \n{rule}\n"));
        let script = [
            ("agent.get", vec![got]),
            ("agent.read", vec![empty]),
            ("pane.close", vec![err("pane_wedged")]),
            ("workspace.close", vec![err("workspace_wedged")]),
        ];
        let (host, stub) = run_hubbed(dir.path(), &script).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let [spawned, spawn_ok] = spawned_old(old);
        let old_up = up_claude(old);
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let mut answered = replacement_answered(&asked, &r);
        answered.ts = Utc::now() - chrono::Duration::minutes(3);
        let new_up = Known::AgentUp(AgentUp {
            agent: r.agent.clone(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: Some("w9:p2".into()),
        });
        let new_up = Envelope::new(host_actor(), "p", new_up).into_event();
        for e in [spawned, spawn_ok, old_up, asked, answered, new_up] {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let state = host.client.state().await.unwrap();
        host.handoffs_left(&state).await;
        let closes = || stub.calls().iter().filter(|c| *c == "pane.close").count();
        let at_handoff = closes();
        assert!(at_handoff > 0, "it was tried: {:?}", stub.calls());

        // The multiplexer answers again; the passes of the host's loop go on.
        let fine = vec![json!({"result": {}})];
        stub.script
            .lock()
            .unwrap()
            .insert("pane.close".into(), fine);
        for tried in host.kept_panes.lock().unwrap().values_mut() {
            tried.tried = None;
        }
        host.handoffs_left(&state).await;
        close_kept(&host, &state).await;
        assert_eq!(closes(), at_handoff + 1, "nobody tried it again");
    }

    /// #3075, #3085: a handoff closes no pane over a draft, nor where none can be ruled out. The
    /// pane somebody opened by hand then stays until it is retired; a spawned agent's is closed by
    /// a later pass, once its prompt line is empty.
    #[tokio::test]
    async fn a_handoff_leaves_the_old_pane_open_over_an_unsent_draft() {
        let rule = "─".repeat(20);
        let screen = |typed: &str| pane_read(&format!("{rule}\n❯ {typed}\n{rule}\n"));
        let draft = || screen("half a sentence");
        let unread = Some("could not be read");
        let unsent = Some("text that was not sent");
        let gone = || err("pane_not_found");
        for (case, read, why) in [
            ("taken in", draft(), unsent),
            ("taken in", err("internal"), unread),
            ("taken in", pane_read("Allow this command?"), unread),
            ("taken in", screen(""), None),
            ("typed before the close", draft(), unsent),
            // A lead's successor has the name by now, and the old one is `dv-7-prev`.
            ("its name went over", draft(), unsent),
            // The same, and this host does not see it yet: the tell names it by what it will be.
            ("its name goes over", draft(), unsent),
            // The log has it down while its pane lives: by a program nobody can name.
            ("down", draft(), unread),
            ("down and gone", gone(), None),
            ("spawned", draft(), unsent),
            ("spawned", err("internal"), unread),
            ("spawned", screen(""), None),
            // What the program offers in an empty prompt line, drawn dim.
            (
                "spawned",
                screen("\x1b[2mTry \"fix the tests\"\x1b[0m"),
                None,
            ),
            // A program whose prompt line the fleet cannot read: only a person's own pane stays.
            ("spawned grok", draft(), None),
            ("taken in grok", draft(), unread),
        ] {
            let adopted = !case.starts_with("spawned");
            let kind = if case.ends_with("grok") {
                "grok"
            } else {
                "claude"
            };
            let dir = tempfile::tempdir().unwrap();
            let got = match case {
                "down and gone" => gone(),
                "its name went over" => json!({"result": {"agent":
                    {"name": "dv-7-prev", "pane_id": "w9:p1", "workspace_id": "ws9"}}}),
                _ => json!({"result": {"agent":
                    {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}}),
            };
            let reads = match case {
                "typed before the close" => vec![screen(""), read],
                _ => vec![read],
            };
            let script = [("agent.get", vec![got]), ("agent.read", reads)];
            let (host, stub) = run_hubbed(dir.path(), &script).await;
            let (old, lead) = ("agent:h/s/dv-7", "agent:h/s/me");
            let up = |agent: &str, pane: &str| {
                Known::AgentUp(AgentUp {
                    agent: agent.into(),
                    host: "h".into(),
                    kind: Some(kind.into()),
                    // It ran `handoff` itself, so it is in a turn.
                    state: AgentState::Working,
                    pane: Some(pane.into()),
                })
            };
            let written = |body| Envelope::new(host_actor(), "p", body).into_event();
            let role = Known::AgentRole(AgentRole {
                agent: lead.into(),
                level: Some(Level::DomainLead),
                lead: None,
                domain: None,
            });
            let mut events = vec![
                written(up(lead, "w9:p9")),
                written(role),
                written(up(old, "w9:p1")),
            ];
            match adopted {
                true => events.push(written(Known::AgentAdopted(crate::event::AgentAdopted {
                    agent: old.into(),
                    repo: "o/r".into(),
                    profile: "sonnet".into(),
                    worktree: Some("/w/dv-7".into()),
                    branch: None,
                    lead: Some(lead.into()),
                }))),
                false => events.extend(spawned_old(old)),
            }
            let mut r = req(None);
            r.replaces = Some(old.into());
            r.lead = Some(lead.into());
            r.name = "dv-7-2".into();
            r.agent = "agent:h/s/dv-7-2".into();
            let mut called = old;
            if case.starts_with("its name") {
                r.takes_name = Some(true);
                r.name = "dv-7-next".into();
                r.agent = "agent:h/s/dv-7-next".into();
                called = "agent:h/s/dv-7-prev";
                let health = json!({ "host": "h", "disk_free": 1, "disk_total": 1, "agents": 1,
                    "renames": true, "succeeds": true });
                events.push(written(Known::HostHealth(
                    serde_json::from_value(health).unwrap(),
                )));
            }
            if case.starts_with("down") {
                events.push(written(Known::AgentDown(AgentDown {
                    agent: old.into(),
                    reason: None,
                    session: None,
                })));
            }
            let asked = written(Known::SpawnRequested(Box::new(r.clone())));
            let mut answered = replacement_answered(&asked, &r);
            // Long enough ago that a later pass takes the handoff up.
            answered.ts = Utc::now() - chrono::Duration::minutes(3);
            events.extend([asked, answered, written(up(&r.agent, "w9:p2"))]);
            for e in &events {
                write_replayed(&host, e).await;
                host.replica.lock().unwrap().append(e).unwrap();
            }
            let state = host.client.state().await.unwrap();
            assert_eq!(state.adopted(old), adopted);
            assert_eq!(state.agents.contains_key(old), !case.starts_with("down"));
            if why.is_none() {
                down_once_closed(&host, &stub, old);
            }

            let successor = state.spawn_of(&r.agent).unwrap();
            let finish = finish_up(&host, successor, true);
            let follow = async {
                let mut name_seen = case != "its name went over";
                while !name_seen {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    for e in &host.client.events_after(None).await.unwrap() {
                        name_seen |= matches!(&e.body, Body::Known(Known::AgentRenamed(_)));
                        host.replica.lock().unwrap().append(e).unwrap();
                    }
                }
            };
            tokio::join!(finish, follow);

            let called_for = |what: &str| stub.calls().contains(&what.to_string());
            let closed = || called_for("pane.close");
            let to_close = why.is_none() && case != "down and gone";
            assert_eq!(closed(), to_close, "{case} {why:?}: {:?}", stub.calls());
            assert_eq!(called_for("agent.read"), case != "spawned grok", "{case}");
            // The workspace is the fleet's only where the fleet made it.
            assert_eq!(
                called_for("workspace.close"),
                to_close && !adopted,
                "{case}"
            );
            let logged = host.replica.lock().unwrap().all().unwrap();
            let said: Vec<&str> = (logged.iter())
                .filter_map(|e| match &e.body {
                    Body::Known(Known::MsgSent(m)) if m.to == lead => Some(m.text.as_str()),
                    _ => None,
                })
                .collect();
            let Some(why) = why else {
                assert!(!said.iter().any(|t| t.contains("left open")), "{said:?}");
                continue;
            };
            let way = format!("agent-fleet retire {called} --pane-only");
            let told = |t: &&str| {
                t.contains(why)
                    && t.contains(&way)
                    && t.contains("once that line is empty") != adopted
            };
            assert!(
                said.iter().any(told),
                "{case}: its lead hears {why:?}: {said:?}"
            );
            // A person's own pane is never closed by the fleet later; its own is.
            let kept = host.kept_panes.lock().unwrap().len();
            assert_eq!(kept, usize::from(!adopted), "{case}");
            let state = host.client.state().await.unwrap();
            close_kept(&host, &state).await;
            host.handoffs_left(&state).await;
            host.successions(&state, &mut Default::default()).await;
            assert!(!closed(), "a later pass closed it: {:?}", stub.calls());
            if !adopted {
                let empty = vec![screen("")];
                stub.script
                    .lock()
                    .unwrap()
                    .insert("agent.read".into(), empty);
                let mut state = state.clone();
                let rests = Known::AgentState(
                    serde_json::from_value(json!({ "agent": called, "state": "idle" })).unwrap(),
                );
                let rests = written(rests);
                state.apply(&rests);
                host.replica.lock().unwrap().append(&rests).unwrap();
                // Due again, without the wait.
                host.kept_panes
                    .lock()
                    .unwrap()
                    .values_mut()
                    .for_each(|kept| kept.tried = None);
                close_kept(&host, &state).await;
                assert!(closed(), "{case}: {:?}", stub.calls());
                assert!(host.kept_panes.lock().unwrap().is_empty());
            }
        }
    }

    /// #3075: the successor of a lead taken in from the main checkout, whose record names no
    /// tree, starts in this host's own checkout of the repository.
    #[tokio::test]
    async fn a_taken_in_lead_of_the_main_checkout_gets_a_successor_there() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let real = crate::scan::real(&co.to_string_lossy());
        let (host, stub) =
            run_hubbed(dir.path(), &[("workspace.create", vec![ws_created(&real)])]).await;
        let (old, lead) = ("agent:h/s/dv-7", "agent:h/s/me");
        let up = |agent: &str| {
            Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: None,
            })
        };
        let role = |agent: &str, over: Option<&str>| {
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(Level::DomainLead),
                lead: over.map(str::to_string),
                domain: None,
            })
        };
        let adopted = Known::AgentAdopted(crate::event::AgentAdopted {
            agent: old.into(),
            repo: "o/r".into(),
            profile: "sonnet".into(),
            worktree: None,
            branch: None,
            lead: None,
        });
        let mut state = State::default();
        for body in [
            up(lead),
            role(lead, None),
            up(old),
            role(old, Some(lead)),
            adopted,
        ] {
            let e = Envelope::new(host_actor(), "p", body).into_event();
            write_replayed(&host, &e).await;
            state.apply(&e);
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let r = handed(&state, state.spawn_of(old).unwrap());
        assert_eq!((r.in_place, r.worktree.as_deref()), (true, None));

        ask_and_run(&host, &r, &mut state).await;

        let calls = stub.calls.lock().unwrap().clone();
        let made = calls.iter().find(|(m, _)| m == "workspace.create");
        let why = || format!("no workspace: {:?}", result(&host).and_then(|r| r.error));
        assert_eq!(
            made.unwrap_or_else(|| panic!("{}", why())).1["cwd"],
            real.as_str()
        );
        assert!(!calls.iter().any(|(m, _)| m == "worktree.create"));
    }

    /// #1223: the replacement keeps the replaced lead's domain, and a down that never folds is
    /// reported as unchecked, not as nothing left behind.
    #[tokio::test]
    async fn a_handoff_keeps_the_domain_and_says_when_it_could_not_check() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, _stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.level = Some(Level::DomainLead);
        let old_spawn = spawned_old(old);
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let answered = replacement_answered(&asked, &r);
        let role = Envelope::new(
            actor(),
            "p",
            Known::AgentRole(AgentRole {
                agent: old.into(),
                level: Some(Level::DomainLead),
                lead: None,
                domain: Some("payments".into()),
            }),
        )
        .into_event();
        for e in old_spawn.into_iter().chain([role, asked.clone(), answered]) {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        // No down is ever written here: the handoff waits out its whole bound.
        SHORT_DOWN_POLL.set(Some(Duration::from_millis(100)));
        finish_up(&host, &spawn_of(r.clone()), true).await;
        let fresh = host.client.state().await.unwrap();
        assert_eq!(fresh.roles[&r.agent].domain.as_deref(), Some("payments"));
        // No `agent.down` was ever written, though the pane closed.
        assert_eq!(move_after_down(&host, &spawn_of(r)).await, None);
    }

    /// #1563: the shipped bound for a down.
    #[test]
    fn a_handoff_waits_ten_seconds_for_the_old_agents_down() {
        assert_eq!(DOWN_POLL * DOWN_POLLS, Duration::from_secs(10));
    }

    /// #1225: an ok answer whose role and task were never written is finished by the next
    /// host process; an answer older than the window is left alone.
    #[tokio::test]
    async fn a_new_host_process_finishes_a_spawn_the_old_one_only_answered() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = run_hubbed(dir.path(), &[]).await;
        let mut r = req(None);
        r.level = Some(Level::Implementer);
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let answered = replacement_answered(&asked, &r);
        let up = Envelope::new(
            host_actor(),
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: r.agent.clone(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Working,
            }),
        )
        .into_event();
        for e in [asked, up, answered] {
            write_replayed(&host, &e).await;
        }
        let task = spawn_task(&r).unwrap();
        let later = Utc::now() + FINISH_LOST_FOR + chrono::Duration::minutes(1);
        assert!(finish_lost(&host, later).await);
        assert!(
            !host
                .client
                .state()
                .await
                .unwrap()
                .roles
                .contains_key(&r.agent)
        );

        assert!(finish_lost(&host, Utc::now()).await);
        let fresh = host.client.state().await.unwrap();
        assert_eq!(fresh.roles[&r.agent].level, Level::Implementer);
        assert_eq!(fresh.owner_of(&task), Some(r.agent.as_str()));
    }

    /// #1430: an adoption has no start to finish: no task is made up for the agent.
    #[tokio::test]
    async fn a_new_host_process_gives_an_adopted_agent_no_task() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = run_hubbed(dir.path(), &[]).await;
        let (lead, hand) = ("agent:h/s/lead", "agent:h/s/dv-7");
        let up = |agent: &str| {
            Known::AgentUp(crate::event::AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Working,
            })
        };
        let role = Known::AgentRole(AgentRole {
            agent: lead.into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        });
        let adopted = Known::AgentAdopted(crate::event::AgentAdopted {
            agent: hand.into(),
            repo: "o/r".into(),
            profile: "devin".into(),
            worktree: Some("/w/dv-7".into()),
            branch: None,
            lead: Some(lead.into()),
        });
        for body in [up(lead), up(hand), role, adopted] {
            let e = Envelope::new(host_actor(), "p", body).into_event();
            write_replayed(&host, &e).await;
        }
        let before = host.client.state().await.unwrap();
        assert!(before.adopted(hand));
        let task = spawn_task(&before.spawn_of(hand).unwrap().request).unwrap();
        assert!(finish_lost(&host, Utc::now()).await);
        let after = host.client.state().await.unwrap();
        assert_eq!(after.owner_of(&task), None);
    }

    /// #743: once the handoff lands, the replaced agent's sub-agents report to the new agent.
    #[tokio::test]
    async fn a_handoff_repoints_the_old_agents_sub_agents_to_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let [spawned, spawn_ok] = spawned_old(old);
        let old_spawn = [spawned, spawn_ok, up_claude(old)];
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let answered = replacement_answered(&asked, &r);
        let sub = Envelope::new(
            host_actor(),
            "p",
            Known::AgentRole(AgentRole {
                agent: "agent:h/s/c-sub".into(),
                level: Some(Level::Implementer),
                lead: Some(old.into()),
                domain: None,
            }),
        )
        .into_event();
        for e in old_spawn
            .into_iter()
            .chain([asked.clone(), answered.clone(), sub])
        {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }

        down_once_closed(&host, &stub, "agent:h/s/dv-7");
        finish_up(&host, &spawn_of(r), true).await;

        assert!(
            stub.calls().contains(&"pane.close".into()),
            "{:?}",
            stub.calls()
        );
        let roles = host.view().unwrap().state.roles.clone();
        assert_eq!(
            roles["agent:h/s/c-sub"].lead.as_deref(),
            Some("agent:h/s/dv-7-2")
        );
        assert_eq!(roles["agent:h/s/c-sub"].level, Level::Implementer);
    }

    /// #743: a handoff whose success is unverified leaves the old agent up and its sub-agents
    /// where they were, and the lead hears which and how to move them.
    #[tokio::test]
    async fn an_unverified_handoff_repoints_nobody_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let answered = replacement_answered(&asked, &r);
        let sub = Envelope::new(
            host_actor(),
            "p",
            Known::AgentRole(AgentRole {
                agent: "agent:h/s/c-sub".into(),
                level: Some(Level::Implementer),
                lead: Some(old.into()),
                domain: None,
            }),
        )
        .into_event();
        // #762: a domain lead keeps its domain in the printed command; a sub-agent that is
        // down needs no moving.
        let role = |agent: &str, level, domain: Option<&str>| {
            Envelope::new(
                host_actor(),
                "p",
                Known::AgentRole(AgentRole {
                    agent: agent.into(),
                    level: Some(level),
                    lead: Some(old.into()),
                    domain: domain.map(Into::into),
                }),
            )
            .into_event()
        };
        let domain_sub = role("agent:h/s/d-sub", Level::DomainLead, Some("payments"));
        let gone_sub = role("agent:h/s/gone-sub", Level::Implementer, None);
        let up = Envelope::new(
            host_actor(),
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: "agent:h/s/gone-sub".into(),
                host: "h".into(),
                kind: None,
                state: crate::event::AgentState::Idle,
                pane: None,
            }),
        )
        .into_event();
        let down = Envelope::new(
            host_actor(),
            "p",
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/gone-sub".into(),
                reason: None,
                session: None,
            }),
        )
        .into_event();
        for e in old_spawn.into_iter().chain([
            asked.clone(),
            answered.clone(),
            sub,
            domain_sub,
            gone_sub,
            up,
            down,
        ]) {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }

        finish_up(&host, &spawn_of(r), false).await;

        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "{:?}",
            stub.calls()
        );
        let roles = host.view().unwrap().state.roles.clone();
        assert_eq!(
            roles["agent:h/s/c-sub"].lead.as_deref(),
            Some("agent:h/s/dv-7")
        );
        let tell = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.text.clone()),
                _ => None,
            })
            .expect("the lead is told");
        assert!(
            tell.contains("Its sub-agents still report to agent:h/s/dv-7; `agent-fleet role agent:h/s/c-sub implementer --lead agent:h/s/dv-7-2`"),
            "{tell}"
        );
        assert!(
            tell.contains("`agent-fleet role agent:h/s/d-sub domain-lead --lead agent:h/s/dv-7-2 --domain payments`"),
            "{tell}"
        );
        assert!(!tell.contains("gone-sub"), "{tell}");
    }

    #[tokio::test]
    async fn a_handoff_close_rejects_proof_the_hub_does_not_have() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let answered = replacement_answered(&asked, &r);
        // The replica has the successful answer folded into the handoff; the authoritative hub
        // is still at `requested`. A close may never synthesize authority the hub does not prove.
        for e in old_spawn.into_iter().chain([asked.clone()]) {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        host.replica.lock().unwrap().append(&answered).unwrap();
        let orphan = "task:r/orphan";
        let held = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old.into(),
            },
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old.into(),
                lead: None,
            }),
        )
        .task(orphan)
        .into_event();
        let released = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old.into(),
            },
            "r",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .task(orphan)
        .re(&held.id)
        .into_event();
        for e in [held, released] {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let debug_state = &host.view().unwrap().state;
        assert!(
            debug_state.current_handoff_target_of_request(&r).is_some(),
            "the test's replica view carries the false proof before the hub gate rejects it: {:?}",
            debug_state
                .spawns
                .iter()
                .map(|(id, sp)| (
                    id.clone(),
                    sp.request.agent.clone(),
                    sp.request.replaces.clone(),
                    sp.result().map(|r| r.ok),
                    sp.handoff.clone(),
                ))
                .collect::<Vec<_>>()
        );

        finish_up(&host, &spawn_of(r), true).await;

        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "replica-only proof does not close the replaced pane: {:?}",
            stub.calls()
        );
        let fresh = host.client.state().await.unwrap();
        assert!(
            !fresh.tasks.contains_key(orphan),
            "replica-only proof must not move even ownerless work into the replacement"
        );
        let texts: Vec<String> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) => Some(m.text.clone()),
                _ => None,
            })
            .collect();
        assert!(
            texts
                .iter()
                .any(|t| t.contains("handoff state could not be read")),
            "{texts:?}"
        );
    }

    /// #710: a task the replaced agent held at its shutdown is released by its `agent.down`,
    /// after every pre-close read; the post-close pass moves it to the replacement.
    #[tokio::test]
    async fn a_task_released_by_the_replaced_agents_down_moves_to_the_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = run_hubbed(dir.path(), &[]).await;
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        let answered = replacement_answered(&asked, &r);
        let up = Envelope::new(
            host_actor(),
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: old.into(),
                host: "h".into(),
                kind: Some("devin".into()),
                state: AgentState::Working,
                pane: Some("w9:p1".into()),
            }),
        )
        .into_event();
        let down = Envelope::new(
            host_actor(),
            "p",
            Known::AgentDown(AgentDown {
                agent: old.into(),
                reason: None,
                session: None,
            }),
        )
        .into_event();
        let t0 = Utc::now() - chrono::Duration::seconds(30);
        let mut old_spawn = spawned_old(old);
        old_spawn[0].ts = t0;
        old_spawn[1].ts = t0 + chrono::Duration::seconds(1);
        for e in old_spawn.into_iter().chain([
            up,
            task_assign(old, task).into_event(),
            asked,
            answered,
            down,
        ]) {
            write_replayed(&host, &e).await;
        }
        let before = host.client.state().await.unwrap();
        assert_eq!(before.tasks[task].owner(), None, "the down released it");

        let failed = move_after_down(&host, &spawn_of(r.clone())).await;

        assert_eq!(failed, Some(Vec::new()));
        let after = host.client.state().await.unwrap();
        assert_eq!(after.tasks[task].owner(), Some(r.agent.as_str()));
    }

    #[tokio::test]
    async fn a_clock_skewed_orphan_is_unknown_and_keeps_the_replaced_agent_up() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let t0 = Utc::now();
        let mut old_spawn = spawned_old(old);
        old_spawn[0].ts = t0;
        old_spawn[1].ts = t0 + chrono::Duration::seconds(1);
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        let answered = replacement_answered(&asked, &r);
        let mut held = task_assign(old, task).into_event();
        held.ts = t0 - chrono::Duration::seconds(2);
        let mut released = task_release(old, task, &held.id).into_event();
        released.ts = t0 - chrono::Duration::seconds(1);
        // The release is causally after this incarnation's request, but its writer's clock
        // stamps it before that request. That must be unknown work, never a clean empty list.
        for e in old_spawn
            .into_iter()
            .chain([held, released, asked.clone(), answered.clone()])
        {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }

        finish_up(&host, &spawn_of(r), true).await;

        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "an orphan outside the provable window keeps the replaced agent up: {:?}",
            stub.calls()
        );
        let tell = handoff_tell(&host);
        assert!(tell.text.contains(task), "{}", tell.text);
    }

    #[tokio::test]
    async fn an_orphan_released_days_before_the_replaced_incarnation_does_not_block_the_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let t0 = Utc::now();
        let [spawned, spawn_ok] = spawned_old(old);
        let mut old_spawn = [spawned, spawn_ok, up_claude(old)];
        old_spawn[0].ts = t0;
        old_spawn[1].ts = t0 + chrono::Duration::seconds(1);
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        let answered = replacement_answered(&asked, &r);
        let mut held = task_assign(old, task).into_event();
        held.ts = t0 - chrono::Duration::days(2) - chrono::Duration::seconds(1);
        let mut released = task_release(old, task, &held.id).into_event();
        released.ts = t0 - chrono::Duration::days(2);
        for e in old_spawn
            .into_iter()
            .chain([held, released, asked.clone(), answered.clone()])
        {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }

        down_once_closed(&host, &stub, "agent:h/s/dv-7");
        finish_up(&host, &spawn_of(r), true).await;

        let fresh = host.client.state().await.unwrap();
        let orphan = &fresh.tasks[task];
        assert_eq!(orphan.owner(), None);
        assert_eq!(
            orphan.owner_or_last_owner(),
            Some(old),
            "provably earlier work stays where it is rather than moving to the replacement"
        );
        assert!(
            stub.calls().contains(&"pane.close".into()),
            "provably earlier work does not keep the replaced agent up: {:?}",
            stub.calls()
        );
    }

    #[tokio::test]
    async fn a_legacy_orphan_without_released_at_is_unknown_and_keeps_the_replaced_agent_up() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (_, stub) = run(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        let answered = replacement_answered(&asked, &r);
        let held = task_assign(old, task).into_event();
        let released = task_release(old, task, &held.id).into_event();
        let mut hub_state = State::default();
        for e in old_spawn
            .iter()
            .chain([&held, &released, &asked, &answered])
        {
            hub_state.apply(e);
        }
        let mut state_json = serde_json::to_value(&hub_state).unwrap();
        state_json["tasks"][task]["phase"]
            .as_object_mut()
            .unwrap()
            .remove("released_at");
        let app = axum::Router::new()
            .route(
                "/state",
                axum::routing::get(move || {
                    let state_json = state_json.clone();
                    async move { axum::Json(state_json) }
                }),
            )
            .route(
                "/events",
                axum::routing::post(|| async { axum::Json(json!({"duplicate": false})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), dir.path().join("herdr.sock"), false),
            Client::new(&base, "t".into(), dir.path().join("spool-legacy.jsonl")),
            Store::open(&dir.path().join("replica-legacy.db")).unwrap(),
        ));
        for e in old_spawn
            .iter()
            .chain([&held, &released, &asked, &answered])
        {
            host.replica.lock().unwrap().append(e).unwrap();
        }

        finish_up(&host, &spawn_of(r), true).await;

        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "a legacy orphan whose release time is unknown keeps the replaced agent up: {:?}",
            stub.calls()
        );
        let tell = handoff_tell(&host);
        assert!(tell.text.contains(task), "{}", tell.text);
    }

    #[tokio::test]
    async fn a_first_handoff_state_read_error_keeps_the_replaced_agent_up() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        let answered = replacement_answered(&asked, &r);
        for e in spawned_old(old).into_iter().chain([asked, answered]) {
            host.replica.lock().unwrap().append(&e).unwrap();
        }

        finish_up(&host, &spawn_of(r), true).await;

        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "a failed authoritative read keeps the replaced agent up: {:?}",
            stub.calls()
        );
        let tell = handoff_tell(&host);
        assert!(
            tell.text
                .contains("task list or handoff state could not be read"),
            "{}",
            tell.text
        );
    }

    #[tokio::test]
    async fn a_second_handoff_state_read_error_keeps_the_replaced_agent_up() {
        use axum::response::IntoResponse;

        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (_, stub) = run(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        let answered = replacement_answered(&asked, &r);
        let mut hub_state = State::default();
        for e in old_spawn.iter().chain([&asked, &answered]) {
            hub_state.apply(e);
        }
        let state_json = serde_json::to_value(&hub_state).unwrap();
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reads_in_state = reads.clone();
        let app = axum::Router::new()
            .route(
                "/state",
                axum::routing::get(move || {
                    let state_json = state_json.clone();
                    let reads = reads_in_state.clone();
                    async move {
                        if reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                            axum::Json(state_json).into_response()
                        } else {
                            (
                                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                axum::Json(json!({"error": "state unavailable"})),
                            )
                                .into_response()
                        }
                    }
                }),
            )
            .route(
                "/events",
                axum::routing::post(|| async { axum::Json(json!({"duplicate": false})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), dir.path().join("herdr.sock"), false),
            Client::new(&base, "t".into(), dir.path().join("spool-second.jsonl")),
            Store::open(&dir.path().join("replica-second.db")).unwrap(),
        ));
        for e in old_spawn.iter().chain([&asked, &answered]) {
            host.replica.lock().unwrap().append(e).unwrap();
        }

        finish_up(&host, &spawn_of(r), true).await;

        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "a failed close-time read keeps the replaced agent up: {:?}",
            stub.calls()
        );
        let tell = handoff_tell(&host);
        assert!(
            tell.text
                .contains("task list or handoff state could not be read"),
            "{}",
            tell.text
        );
    }

    #[tokio::test]
    async fn a_handoff_that_cannot_close_the_replaced_pane_names_the_fleet_way() {
        // #699: "close it by hand" sent leads to a pane they had no fleet way to close. The
        // tell names `retire --pane-only`, which closes a replaced agent's pane and nothing
        // else — the lead or the coordinator can run it.
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, _) = run_hubbed(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("pane.close", vec![err("pane_wedged")]),
                ("workspace.close", vec![err("workspace_wedged")]),
            ],
        )
        .await;
        for e in spawned_old("agent:h/s/dv-7") {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let mut r = req(None);
        r.replaces = Some("agent:h/s/dv-7".into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        write_replayed(&host, &asked).await;
        host.replica.lock().unwrap().append(&asked).unwrap();
        let answered = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: r.agent.clone(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&asked.id)
        .into_event();
        write_replayed(&host, &answered).await;
        host.replica.lock().unwrap().append(&answered).unwrap();
        finish_up(&host, &spawn_of(r), true).await;
        let texts: Vec<String> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) => Some(m.text.clone()),
                _ => None,
            })
            .collect();
        assert!(
            texts
                .iter()
                .any(|t| t.contains("retire agent:h/s/dv-7 --pane-only")),
            "{texts:?}"
        );
    }

    #[tokio::test]
    async fn a_stale_handoff_takeover_is_retried_against_the_hub_state() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(
            crate::hub::Hub::new(Store::open(&dir.path().join("hub.db")).unwrap()).unwrap(),
            "t".into(),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = host_cfg(dir.path(), dir.path().join("herdr.sock"), false);
        let host = Arc::new(Host::new(
            cfg,
            Client::new(&base, "t".into(), dir.path().join("spool.jsonl")),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        let (old, new, task) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2", "task:r/7");
        let assign = |agent: &str| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: agent.into(),
                },
                "r",
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: agent.into(),
                    lead: None,
                }),
            )
            .task(task)
        };
        for e in spawned_old(old) {
            let e = serde_json::from_value(serde_json::to_value(&e).unwrap()).unwrap();
            host.client.write(&e).await.unwrap();
        }
        let first = assign(old);
        host.client.write_exclusive(&first).await.unwrap();
        let release = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old.into(),
            },
            "r",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .task(task)
        .re(&first.id);
        host.client.write_unspooled(&release).await.unwrap();
        let reclaim = assign(old);
        host.client.write_exclusive(&reclaim).await.unwrap();

        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = new.into();
        r.replaces = Some(old.into());
        let requested = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/me".into(),
            },
            "r",
            Known::SpawnRequested(Box::new(r.clone())),
        );
        host.client.write(&requested).await.unwrap();
        let answered = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "r",
            Known::SpawnResult(crate::event::SpawnResult {
                branch: None,
                agent: r.agent.clone(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&requested.id);
        host.client.write(&answered).await.unwrap();
        assert_ne!(
            host.client.state().await.unwrap().tasks[task].attempt(),
            Some(first.id.as_str()),
            "the replica's attempt is stale after the release and reclaim"
        );

        assign_task(&host, &spawn_of(r), task, Some(&first.id))
            .await
            .unwrap();
        let s = host.client.state().await.unwrap();
        assert_eq!(
            s.owner_of(task),
            Some(new),
            "the takeover is retried with the attempt the hub actually has"
        );
    }

    #[tokio::test]
    async fn a_handoff_whose_task_does_not_transfer_leaves_the_replaced_agent_up_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let wt = dir.path().join("existing");
        std::fs::create_dir(&wt).unwrap();
        let (_, stub) = run(
            dir.path(),
            &[("workspace.create", vec![ws_created(wt.to_str().unwrap())])],
        )
        .await;
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let owned = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old.into(),
            },
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old.into(),
                lead: None,
            }),
        )
        .task(task)
        .into_event();
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked = replacement_asked(&r, "req1");
        let answered = replacement_answered(&asked, &r);
        let mut hub_state = State::default();
        for e in old_spawn.iter().chain([&asked, &answered, &owned]) {
            hub_state.apply(e);
        }
        assert!(
            hub_state.current_handoff_target_of_request(&r).is_some(),
            "fixture handoff proof: {:?}",
            hub_state
                .spawns
                .iter()
                .map(|(id, sp)| (id.clone(), sp.handoff.clone(), sp.result().map(|r| r.ok)))
                .collect::<Vec<_>>()
        );
        let state_json = serde_json::to_value(&hub_state).unwrap();
        let app = axum::Router::new()
            .route(
                "/state",
                axum::routing::get(move || {
                    let state_json = state_json.clone();
                    async move { axum::Json(state_json) }
                }),
            )
            .route(
                "/events",
                axum::routing::post(|axum::Json(raw): axum::Json<Value>| async move {
                    if raw["type"] == "task.assigned" {
                        (
                            axum::http::StatusCode::CONFLICT,
                            axum::Json(json!({"error": "wedged"})),
                        )
                    } else {
                        (
                            axum::http::StatusCode::OK,
                            axum::Json(json!({"duplicate": false})),
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), dir.path().join("herdr.sock"), false),
            Client::new(&base, "t".into(), dir.path().join("spool.jsonl")),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        for e in old_spawn.iter().chain([&asked, &answered, &owned]) {
            host.replica.lock().unwrap().append(e).unwrap();
        }
        finish_up(&host, &spawn_of(r), true).await;

        let calls = stub.calls();
        assert!(
            !calls.contains(&"pane.close".into()) && !calls.contains(&"workspace.close".into()),
            "the old agent stays up while its task did not move: {calls:?}"
        );
        let res = result(&host).unwrap();
        assert!(res.ok, "the replacement itself did spawn");
        assert!(
            res.error.is_none(),
            "an ok spawn result carries no error: {res:?}"
        );
        let tell = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.clone()),
                _ => None,
            })
            .expect("the lead is told");
        assert!(
            tell.text.contains("did not transfer") && tell.text.contains(task),
            "{}",
            tell.text
        );
    }

    #[tokio::test]
    async fn a_task_the_old_agent_finished_during_the_handoff_does_not_keep_it_up() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let wt = dir.path().join("existing");
        std::fs::create_dir(&wt).unwrap();
        let stub = Arc::new(Stub::default());
        stub.script.lock().unwrap().extend([
            (
                "workspace.create".to_string(),
                vec![ws_created(wt.to_str().unwrap())],
            ),
            (
                "agent.get".to_string(),
                vec![json!({"result": {"agent": {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}})],
            ),
        ]);
        let sock = dir.path().join("herdr.sock");
        tokio::spawn(stub.clone().serve(UnixListener::bind(&sock).unwrap()));
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let by = Actor {
            kind: ActorKind::Agent,
            id: old.into(),
        };
        let owned = Envelope::new(
            by.clone(),
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old.into(),
                lead: None,
            }),
        )
        .task(task)
        .into_event();
        let done = Envelope::new(
            by,
            "r",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .task(task)
        .re(&owned.id)
        .into_event();
        // The hub has the finish; the host's view still shows the task owned.
        let hub_store = Store::open(&dir.path().join("hub.db")).unwrap();
        let [spawned, spawn_ok] = spawned_old(old);
        let old_spawn = [spawned, spawn_ok, up_claude(old)];
        for e in &old_spawn {
            hub_store.append(e).unwrap();
        }
        hub_store.append(&owned).unwrap();
        hub_store.append(&done).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(crate::hub::Hub::new(hub_store).unwrap(), "t".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), sock, false),
            Client::new(&base, "t".into(), dir.path().join("spool.jsonl")),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        for e in &old_spawn {
            host.replica.lock().unwrap().append(e).unwrap();
        }
        host.replica.lock().unwrap().append(&owned).unwrap();
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        write_replayed(&host, &asked).await;
        host.replica.lock().unwrap().append(&asked).unwrap();
        let mut state = State::default();
        for e in &old_spawn {
            state.apply(e);
        }
        state.apply(&asked);
        down_once_closed(&host, &stub, "agent:h/s/dv-7");
        execute(
            &host,
            &asked.id,
            &spawn_of(r),
            &state,
            busy(&host),
            &mut Default::default(),
        )
        .await;

        let events = host.client.all_events().await.unwrap();
        let tell = events
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.clone()),
                _ => None,
            })
            .expect("the lead is told");
        assert!(!tell.text.contains("did not transfer"), "{}", tell.text);
        assert!(
            stub.calls().contains(&"pane.close".into()),
            "nothing is left to move, so the old agent closes: {:?}",
            stub.calls()
        );
    }

    #[tokio::test]
    async fn a_handoff_whose_task_view_cannot_be_read_leaves_the_replaced_agent_up_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let wt = dir.path().join("existing");
        std::fs::create_dir(&wt).unwrap();
        let stub = Arc::new(Stub::default());
        stub.script.lock().unwrap().extend([
            (
                "workspace.create".to_string(),
                vec![ws_created(wt.to_str().unwrap())],
            ),
            (
                "agent.get".to_string(),
                vec![json!({"result": {"agent": {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}})],
            ),
        ]);
        let sock = dir.path().join("herdr.sock");
        tokio::spawn(stub.clone().serve(UnixListener::bind(&sock).unwrap()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(
            crate::hub::Hub::new(Store::open(&dir.path().join("hub.db")).unwrap()).unwrap(),
            "t".into(),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), sock, false),
            Client::new(&base, "t".into(), dir.path().join("spool.jsonl")),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        // The log is readable when the spawn starts and gone by the time it hands off.
        let replica = dir.path().join("replica.db");
        *stub.on_call.lock().unwrap() = Some(Box::new(move |m| {
            if m == "agent.start" {
                rusqlite::Connection::open(&replica)
                    .unwrap()
                    .execute_batch("DROP TABLE IF EXISTS events")
                    .unwrap();
            }
        }));
        let old = "agent:h/s/dv-7";
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, "req1");
        host.replica.lock().unwrap().append(&asked).unwrap();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;

        let calls = stub.calls();
        assert!(
            !calls.contains(&"pane.close".into()) && !calls.contains(&"workspace.close".into()),
            "an unreadable task list is not an empty one: {calls:?}"
        );
        let events = host.client.all_events().await.unwrap();
        let tell = events
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.clone()),
                _ => None,
            })
            .expect("the lead is told");
        assert!(
            tell.text.contains("could not be read") && !tell.text.contains("took over"),
            "{}",
            tell.text
        );
    }

    #[tokio::test]
    async fn an_in_place_handoff_uses_the_exact_checkout_it_inherited() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let inherited = dir.path().join("inherited");
        std::fs::create_dir(&inherited).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[(
                "workspace.create",
                vec![ws_created(inherited.to_str().unwrap())],
            )],
        )
        .await;
        let mut r = req(Some(inherited.to_str().unwrap().into()));
        r.in_place = true;
        r.replaces = Some("agent:h/s/dv-7".into());
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        for e in spawned_old("agent:h/s/dv-7") {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let asked = replacement_asked(&r, "req1");
        host.replica.lock().unwrap().append(&asked).unwrap();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let got = stub.calls.lock().unwrap().clone();
        let create = got.iter().find(|(m, _)| m == "workspace.create");
        let real = crate::scan::real(inherited.to_str().unwrap());
        assert!(
            create.is_some_and(|(_, params)| params["cwd"] == real),
            "the inherited checkout, not the host checkout {co:?}: {got:?}"
        );
        assert!(result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn an_in_place_handoff_of_an_unrelated_tree_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let other = dir.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let (host, stub) = run(dir.path(), &[]).await;
        let mut r = req(Some(other.to_str().unwrap().into()));
        r.in_place = true;
        r.replaces = Some("agent:h/s/dv-7".into());
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        let mut st = State::default();
        for e in spawned_old("agent:h/s/dv-7") {
            st.apply(&e);
        }
        let asked = replacement_asked(&r, "req1");
        host.replica.lock().unwrap().append(&asked).unwrap();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &st,
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let res = result(&host).unwrap();
        assert!(!res.ok, "{res:?}");
        assert!(
            stub.calls
                .lock()
                .unwrap()
                .iter()
                .all(|(m, _)| m != "workspace.create"),
            "no workspace opened on an unrelated tree"
        );
    }

    #[tokio::test]
    async fn a_worktree_create_collision_reclaims_an_empty_branch() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["branch", "dv-7"])
            .status()
            .unwrap();
        assert!(st.success());
        // A tree somebody deleted still holds the branch: only its record goes.
        let gone = dir.path().join("gone");
        let add = ["worktree", "add", "-q", gone.to_str().unwrap(), "dv-7"];
        git(&co, &add).await.unwrap();
        std::fs::remove_dir_all(&gone).unwrap();
        let begun = crate::treelock::unfinished_add(&co);
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[(
                "worktree.create",
                vec![
                    err("branch dv-7 already exists"),
                    created(wt.to_str().unwrap()),
                ],
            )],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert_eq!(
            stub.calls()
                .iter()
                .filter(|m| *m == "worktree.create")
                .count(),
            2
        );
        let branches = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["branch", "--list", "dv-7"])
            .output()
            .unwrap();
        // Reclaim deleted the stale branch; create's retry succeeded.
        assert!(result(&host).unwrap().ok);
        assert!(branches.stdout.is_empty(), "{branches:?}");
        assert!(begun.exists(), "another add under way");
    }

    // ---------- review regressions ----------

    #[test]
    fn a_request_carries_no_executable_fields() {
        let clean = serde_json::to_value(req(None)).unwrap();
        for (k, v) in [
            ("kind", json!("claude")),
            ("args", json!([])),
            ("unset_env", json!(["A"])),
            ("env", json!({"A": "1"})),
            ("ready", json!("ready.sh")),
        ] {
            assert!(clean.get(k).is_none(), "{k} leaked into spawn.requested");
            let mut forged = clean.clone();
            forged[k] = v;
            assert!(
                serde_json::from_value::<SpawnRequested>(forged).is_err(),
                "{k} was accepted on the wire"
            );
        }
    }

    #[test]
    fn a_fresh_execution_is_attempted_once_and_a_reject_backs_off() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let (ex, todo, lost, _retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
        assert_eq!(todo, [ev.id.as_str()]);
        assert!(ex.is_empty());
        let (ex, todo, lost, _retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
        assert!(
            ex.is_empty() && todo.is_empty(),
            "a publish failure must not retry"
        );
        let mut stale = req(None);
        stale.name = "old".into();
        stale.agent = "agent:h/s/old".into();
        let mut oe =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(stale))).into_event();
        oe.ts = Utc::now() - chrono::Duration::minutes(20);
        s.apply(&oe);
        let (ex, todo, lost, _retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
        assert_eq!(ex, [oe.id.as_str()]);
        assert!(todo.is_empty());
        assert!(rejects.begin(oe.id.as_str(), SPAWN_EXPIRED, Utc::now()));
        let (ex, todo, lost, _retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
        assert!(ex.is_empty() && todo.is_empty());
    }

    #[test]
    fn select_does_not_begin_a_reject_before_the_spawn_record_is_taken() {
        let mut s = State::default();
        let mut stale = req(None);
        stale.name = "old".into();
        stale.agent = "agent:h/s/old".into();
        let mut oe =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(stale))).into_event();
        oe.ts = Utc::now() - chrono::Duration::minutes(20);
        s.apply(&oe);
        let mut seen = HashSet::new();
        let rejects = Rejects::default();
        let (ex, _, _, _) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert_eq!(ex, [oe.id.as_str()]);
        assert!(
            !rejects.contains(oe.id.as_str()),
            "only the writer begins an attempt, after it re-takes the spawn record"
        );
    }

    #[test]
    fn an_expired_answer_that_does_not_fold_is_retried_with_backoff() {
        let mut s = State::default();
        let mut stale = req(None);
        stale.name = "old".into();
        stale.agent = "agent:h/s/old".into();
        let mut oe =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(stale))).into_event();
        oe.ts = Utc::now() - chrono::Duration::minutes(20);
        s.apply(&oe);
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let first = Utc::now();
        let (ex, _, _, _) = select(&s, "h", "s", RUN, &mut seen, &rejects, first);
        assert_eq!(ex, [oe.id.as_str()]);
        assert!(rejects.begin(oe.id.as_str(), SPAWN_EXPIRED, first));
        assert!(finish_answer(&mut rejects, oe.id.as_str(), |event| {
            RejectMove::Written { event }
        }));
        let (ex, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            first + chrono::Duration::seconds(5),
        );
        assert!(
            ex.is_empty() && retry.is_empty(),
            "the scan right after the answer is too soon"
        );
        let (ex, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            first + chrono::Duration::minutes(1),
        );
        assert!(ex.is_empty());
        assert_eq!(
            retry,
            [oe.id.as_str()],
            "an answer that never folded is retried after its backoff"
        );
        assert!(rejects.begin_retry(oe.id.as_str(), first + chrono::Duration::minutes(1)));
        assert!(finish_answer(&mut rejects, oe.id.as_str(), |event| {
            RejectMove::Unwritten { event }
        }));
        let second = first + chrono::Duration::minutes(1);
        let (_, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            second + chrono::Duration::seconds(5),
        );
        assert!(
            retry.is_empty(),
            "the second attempt backs off for two minutes"
        );
        let (_, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            second + chrono::Duration::minutes(2),
        );
        assert_eq!(retry, [oe.id.as_str()]);
    }

    #[test]
    fn a_lost_start_answer_that_does_not_fold_is_retried_with_backoff() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        let mut started = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnStarted(crate::event::SpawnStarted {
                agent: "agent:h/s/dv-7".into(),
                run: "old-run".into(),
            }),
        );
        started.re = Some(ev.id.clone());
        s.apply(&started.into_event());
        let aged = Utc::now() - chrono::Duration::minutes(21);
        s.spawns
            .get_mut(ev.id.as_str())
            .unwrap()
            .set_start_for_test("old-run", aged);
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let first = Utc::now();
        let (_, _, lost, _) = select(&s, "h", "s", "new-run", &mut seen, &rejects, first);
        assert_eq!(lost, [ev.id.as_str()]);
        assert!(rejects.begin(ev.id.as_str(), "host restarted", first));
        assert!(finish_answer(&mut rejects, ev.id.as_str(), |event| {
            RejectMove::Written { event }
        }));
        let (_, _, lost, retry) = select(
            &s,
            "h",
            "s",
            "new-run",
            &mut seen,
            &rejects,
            first + chrono::Duration::seconds(5),
        );
        assert!(
            lost.is_empty() && retry.is_empty(),
            "the scan right after the answer is too soon"
        );
        let (_, _, lost, retry) = select(
            &s,
            "h",
            "s",
            "new-run",
            &mut seen,
            &rejects,
            first + chrono::Duration::minutes(1),
        );
        assert!(lost.is_empty());
        assert_eq!(
            retry,
            [ev.id.as_str()],
            "an answer that never folded is retried after its backoff"
        );
    }

    #[test]
    fn reject_backoff_doubles_to_a_fifteen_minute_cap() {
        let want = [(1, 1), (2, 2), (3, 4), (4, 8), (5, 15), (8, 15)];
        for (attempt, minutes) in want {
            assert_eq!(
                reject_retry_after(attempt),
                chrono::Duration::minutes(minutes),
                "attempt {attempt}"
            );
        }
    }

    #[test]
    fn a_verdict_for_another_event_does_not_end_a_writing_reject_answer() {
        let at = Utc::now();
        let mut rejects = Rejects::default();
        assert!(rejects.begin("req", "expired", at));
        let notice = rejects.apply_verdicts(&[crate::client::Verdict {
            id: "another-answer".into(),
            status: 409,
            why: "a second answer".into(),
        }]);
        assert!(
            notice.is_empty(),
            "a verdict for another event is not this answer's verdict"
        );
        assert!(
            matches!(rejects.inner.get("req"), Some(RejectPhase::Writing { .. })),
            "the in-flight answer survives it: {:?}",
            rejects.inner.get("req")
        );
    }

    #[test]
    fn an_unfolded_reject_answer_stops_at_the_retry_cap() {
        let mut at = Utc::now();
        let mut rejects = Rejects::default();
        assert!(rejects.begin("req", "expired", at));
        for attempt in 1..=REJECT_RETRY_MAX {
            assert!(finish_answer(&mut rejects, "req", |event| {
                RejectMove::Written { event }
            }));
            let due = at + reject_retry_after(attempt);
            if attempt < REJECT_RETRY_MAX {
                assert!(
                    rejects.begin_retry("req", due),
                    "attempt {} is still inside the cap",
                    attempt + 1
                );
                at = due;
            }
        }
        assert!(
            matches!(
                rejects.inner.get("req"),
                Some(RejectPhase::Capped {
                    attempt: REJECT_RETRY_MAX,
                    ..
                })
            ),
            "the last send closes the retry: {:?}",
            rejects.inner.get("req")
        );
        assert!(
            !rejects.begin_retry("req", at + chrono::Duration::minutes(15)),
            "the attempt past the cap never begins"
        );
    }

    #[test]
    fn a_folded_result_ends_an_owed_answers_retries() {
        let mut s = State::default();
        let mut stale = req(None);
        stale.name = "old".into();
        stale.agent = "agent:h/s/old".into();
        let mut oe = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(stale.clone())))
            .into_event();
        oe.ts = Utc::now() - chrono::Duration::minutes(20);
        s.apply(&oe);
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let first = Utc::now();
        let (ex, _, _, _) = select(&s, "h", "s", RUN, &mut seen, &rejects, first);
        assert_eq!(ex, [oe.id.as_str()]);
        assert!(rejects.begin(oe.id.as_str(), SPAWN_EXPIRED, first));
        assert!(finish_answer(&mut rejects, oe.id.as_str(), |event| {
            RejectMove::Unwritten { event }
        }));
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: stale.agent.clone(),
                    ok: false,
                    pane: None,
                    worktree: None,
                    error: Some(SPAWN_EXPIRED.into()),
                    model: None,
                }),
            )
            .re(&oe.id)
            .into_event(),
        );
        let (_, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            first + chrono::Duration::minutes(1),
        );
        assert!(
            retry.is_empty(),
            "the folded answer is the end of the retry"
        );
    }

    #[test]
    fn a_failed_answer_from_this_run_is_retried_with_its_own_text() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        let mut started = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnStarted(crate::event::SpawnStarted {
                agent: "agent:h/s/dv-7".into(),
                run: RUN.into(),
            }),
        );
        started.re = Some(ev.id.clone());
        s.apply(&started.into_event());
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let first = Utc::now();
        let (ex, todo, lost, retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, first);
        assert!(
            ex.is_empty() && todo.is_empty() && lost.is_empty() && retry.is_empty(),
            "this run's start is still its own execution until a failure answer is owed"
        );
        assert!(rejects.begin(ev.id.as_str(), "boom", first));
        assert!(finish_answer(&mut rejects, ev.id.as_str(), |event| {
            RejectMove::Unwritten { event }
        }));
        let (_, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            first + chrono::Duration::minutes(1),
        );
        assert_eq!(retry, [ev.id.as_str()]);
        assert_eq!(rejects.error(ev.id.as_str()).as_deref(), Some("boom"));
    }

    #[test]
    fn reject_answer_attempts_move_only_on_their_table() {
        let at = Utc::now();
        let phases = [
            RejectPhase::Ready,
            RejectPhase::Writing {
                attempt: 2,
                at,
                error: "expired".into(),
                event: "e1".into(),
            },
            RejectPhase::Cooling {
                attempt: 2,
                at,
                error: "expired".into(),
                event: "e1".into(),
            },
            RejectPhase::Refused {
                attempt: 2,
                event: "e1".into(),
                why: "actor mismatch".into(),
            },
            RejectPhase::Capped {
                attempt: REJECT_RETRY_MAX,
                event: "e1".into(),
            },
        ];
        let moves = [
            RejectMove::Begin {
                at: at + chrono::Duration::minutes(2),
                error: "expired".into(),
                event: "e2".into(),
            },
            RejectMove::Written { event: "e1".into() },
            RejectMove::Unwritten { event: "e1".into() },
            RejectMove::Refused {
                event: "e1".into(),
                why: "actor mismatch".into(),
            },
        ];
        for phase in &phases {
            for mv in &moves {
                let legal = matches!(
                    (phase, mv),
                    (RejectPhase::Ready, RejectMove::Begin { .. })
                        | (RejectPhase::Cooling { .. }, RejectMove::Begin { .. })
                        | (RejectPhase::Writing { .. }, RejectMove::Written { .. })
                        | (RejectPhase::Writing { .. }, RejectMove::Unwritten { .. })
                        | (RejectPhase::Writing { .. }, RejectMove::Refused { .. })
                        | (RejectPhase::Cooling { .. }, RejectMove::Refused { .. })
                );
                assert_eq!(
                    reject_next(phase, mv).is_some(),
                    legal,
                    "{phase:?} + {mv:?}"
                );
            }
        }
    }

    #[test]
    fn a_reject_answer_refusal_is_terminal_and_a_late_one_is_ignored() {
        let at = Utc::now();
        let mut phase = RejectPhase::Ready;
        assert!(reject_apply(
            &mut phase,
            &RejectMove::Begin {
                at,
                error: "expired".into(),
                event: "e1".into(),
            }
        ));
        assert!(reject_apply(
            &mut phase,
            &RejectMove::Refused {
                event: "e1".into(),
                why: "actor mismatch".into(),
            },
        ));
        assert!(!reject_apply(
            &mut phase,
            &RejectMove::Begin {
                at: at + chrono::Duration::hours(1),
                error: "expired".into(),
                event: "e2".into(),
            },
        ));

        let mut cooling = RejectPhase::Cooling {
            attempt: 2,
            at,
            error: "expired".into(),
            event: "newer".into(),
        };
        assert!(!reject_apply(
            &mut cooling,
            &RejectMove::Refused {
                event: "older".into(),
                why: "actor mismatch".into(),
            },
        ));
        assert_eq!(
            cooling,
            RejectPhase::Cooling {
                attempt: 2,
                at,
                error: "expired".into(),
                event: "newer".into(),
            },
            "a verdict for an older attempt changes nothing"
        );
    }

    #[test]
    fn a_spooled_reject_answers_verdict_ends_its_retries() {
        let at = Utc::now();
        let mut rejects = Rejects::default();
        assert!(rejects.begin("req", "expired", at));
        assert!(finish_answer(&mut rejects, "req", |event| {
            RejectMove::Written { event }
        }));
        let Some(RejectPhase::Cooling { event: answer, .. }) = rejects.inner.get("req") else {
            panic!("the written answer is cooling");
        };
        let answer = answer.clone();
        let notice = rejects.apply_verdicts(&[crate::client::Verdict {
            id: answer.clone(),
            status: 409,
            why: "a second answer".into(),
        }]);
        assert_eq!(notice, [("req".into(), "a second answer".into())]);
        assert!(
            rejects
                .apply_verdicts(&[crate::client::Verdict {
                    id: answer,
                    status: 409,
                    why: "a second answer".into(),
                }])
                .is_empty(),
            "the same verdict is not logged again"
        );
        assert!(
            !rejects.begin("req", "expired", at + chrono::Duration::hours(1)),
            "a refused answer is not retried"
        );
    }

    #[test]
    fn a_restarted_host_loses_the_spawn_an_older_run_started() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        let start = |run: &str| {
            let mut e = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::SpawnStarted(crate::event::SpawnStarted {
                    agent: "agent:h/s/dv-7".into(),
                    run: run.into(),
                }),
            );
            e.re = Some(ev.id.clone());
            e.into_event()
        };
        s.apply(&start("old-run"));
        // Aged past the gate: the start is provably a dead run's, not a live overlap's.
        let aged = Utc::now() - chrono::Duration::minutes(21);
        s.spawns
            .get_mut(ev.id.as_str())
            .unwrap()
            .set_start_for_test("old-run", aged);
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let (ex, todo, lost, _retry) =
            select(&s, "h", "s", "new-run", &mut seen, &rejects, Utc::now());
        assert!(ex.is_empty() && todo.is_empty());
        assert_eq!(lost, [ev.id.as_str()], "the old run's start is lost");
        assert!(rejects.begin(ev.id.as_str(), "host restarted", Utc::now()));
        assert!(finish_answer(&mut rejects, ev.id.as_str(), |event| {
            RejectMove::Written { event }
        }));
        let (_, _, again, _) = select(&s, "h", "s", "new-run", &mut seen, &rejects, Utc::now());
        assert!(
            again.is_empty(),
            "a lost answer backs off after its first attempt"
        );

        // The two-overlapping-processes gate: a start younger than the longest spawn step
        // is not the new run's to undo — it is neither lost nor run, simply left to age.
        let young = {
            let mut s2 = State::default();
            let ev2 = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None))))
                .into_event();
            s2.apply(&ev2);
            let mut st = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::SpawnStarted(crate::event::SpawnStarted {
                    agent: "agent:h/s/dv-7".into(),
                    run: "old-run".into(),
                }),
            );
            st.re = Some(ev2.id.clone());
            let st = st.into_event();
            s2.apply(&st);
            (s2, ev2)
        };
        let (s2, ev2) = young;
        let mut seen2 = HashSet::new();
        let rejects2 = Rejects::default();
        // The fixture's events are seconds old: far inside the gate.
        let (_, _, lost_young, _) =
            select(&s2, "h", "s", "new-run", &mut seen2, &rejects2, Utc::now());
        assert!(
            lost_young.is_empty(),
            "a young start of another run is not lost: a live overlapping process may still be running it"
        );
        // Past the gate — longest spawn step, the ready hook's cap, plus margin — it is lost.
        let mut s3 = s2.clone();
        let aged = Utc::now() - chrono::Duration::minutes(21);
        s3.spawns
            .get_mut(ev2.id.as_str())
            .unwrap()
            .set_start_for_test("old-run", aged);
        let (_, _, lost_old, _) =
            select(&s3, "h", "s", "new-run", &mut seen2, &rejects2, Utc::now());
        assert_eq!(lost_old, [ev2.id.as_str()], "an aged start is lost");
        // This run's own start is in flight, not lost.
        let (_, _, lost, _) = select(&s, "h", "s", "old-run", &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
    }

    /// The git fixture of a cut-off spawn: a checkout with a linked worktree on the spawn's
    /// branch, the spawn marker written as `run_spawn` writes it. Returns (checkout, tree).
    fn cutoff_tree(dir: &Path) -> (PathBuf, PathBuf) {
        let co = checkout(dir);
        let wt = dir.join("wt-cut");
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["worktree", "add", "-q", "-b", "dv-7", wt.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(st.success());
        let gd = crate::scan::worktree_gitdir(wt.to_str().unwrap()).unwrap();
        std::fs::write(gd.join(crate::scan::SPAWN_MARK), "agent:h/s/dv-7").unwrap();
        (co, wt)
    }

    /// A start a minute old, before the marker `cutoff_tree` writes.
    fn started() -> Option<DateTime<Utc>> {
        Some(Utc::now() - chrono::Duration::minutes(1))
    }

    /// The marker of the tree at `wt` is an hour old: an earlier agent's of the same name.
    fn age_mark(wt: &Path) {
        let gd = crate::scan::worktree_gitdir(wt.to_str().unwrap()).unwrap();
        std::fs::File::options()
            .write(true)
            .open(gd.join(crate::scan::SPAWN_MARK))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
    }

    /// #1219: a cut-off start on `dv-7-2` hands back that tree and branch and leaves the older
    /// `dv-7` tree, marked for the same agent name; the older marker alone proves nothing.
    #[tokio::test]
    async fn a_cutoff_start_on_a_taken_name_hands_back_only_its_own_tree() {
        let dir = tempfile::tempdir().unwrap();
        let (co, older) = cutoff_tree(dir.path());
        age_mark(&older);
        let (host, _stub) = run(dir.path(), &[]).await;
        let note = undo_cutoff(&host, "req1", &req(None), started(), &State::default()).await;
        assert!(note.is_some());
        assert!(older.exists() && !branch_gone(&co, "dv-7"), "unproven");
        let newer = dir.path().join("wt-new");
        git(
            &co,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "dv-7-2",
                newer.to_str().unwrap(),
            ],
        )
        .await
        .unwrap();
        let gd = crate::scan::worktree_gitdir(newer.to_str().unwrap()).unwrap();
        std::fs::write(gd.join(crate::scan::SPAWN_MARK), "agent:h/s/dv-7").unwrap();
        assert_eq!(
            proven_cutoff_tree(&host, &req(None), None, &State::default()).await,
            None,
            "no start recorded"
        );
        let id = asked(&host, &req(None));
        let note = undo_cutoff(&host, &id, &req(None), started(), &State::default()).await;
        assert!(note.is_none(), "{note:?}");
        assert!(!newer.exists() && branch_gone(&co, "dv-7-2"));
        assert!(older.exists() && !branch_gone(&co, "dv-7"));
    }

    fn branch_gone(co: &Path, branch: &str) -> bool {
        !std::process::Command::new("git")
            .arg("-C")
            .arg(co)
            .args(["rev-parse", "--verify", "-q", branch])
            .status()
            .unwrap()
            .success()
    }

    fn commit_in(wt: &Path, file: &str) {
        std::fs::write(wt.join(file), "x\n").unwrap();
        for args in [vec!["add", file], vec!["commit", "-qm", "x"]] {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(wt)
                .args(&args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?}");
        }
    }

    /// #729: the dead run's tree, workspace and branch are handed back through `reclaim`'s
    /// guarded paths: the tree and branch are really gone, not just the stub called.
    #[tokio::test]
    async fn a_cutoff_spawn_hands_back_what_its_attempt_made() {
        let dir = tempfile::tempdir().unwrap();
        let (co, wt) = cutoff_tree(dir.path());
        let list = json!({ "result": { "worktrees": [
            { "path": crate::scan::real(&wt.to_string_lossy()), "branch": "dv-7", "open_workspace_id": "ws-cut" }
        ] } });
        let shell = Shell::born_now();
        let mut script = own_window(&["ws-cut"], &[shell.pid()]);
        script.push(("worktree.list", vec![list]));
        let (host, stub) = run(dir.path(), &script).await;
        let id = asked(&host, &req(None));
        let note = undo_cutoff(&host, &id, &req(None), started(), &State::default()).await;
        assert!(note.is_none(), "nothing left: {note:?}");
        assert!(!wt.exists(), "the tree is really removed");
        assert!(branch_gone(&co, "dv-7"), "its branch is really deleted");
        let calls = stub.calls();
        assert!(
            calls.contains(&"workspace.close".to_string()),
            "the attempt's own window closes: {calls:?}"
        );
    }

    /// #729 must-fix 2: a tree on the branch without the spawn marker is not proved the
    /// spawn's — a live agent's, a kept tree of a refused retire, the operator's — and
    /// everything stays, the answer's note saying so.
    #[tokio::test]
    async fn an_unmarked_tree_on_the_branch_is_never_touched() {
        let dir = tempfile::tempdir().unwrap();
        let (co, wt) = cutoff_tree(dir.path());
        let gd = crate::scan::worktree_gitdir(wt.to_str().unwrap()).unwrap();
        std::fs::remove_file(gd.join(crate::scan::SPAWN_MARK)).unwrap();
        let (host, stub) = run(dir.path(), &[]).await;
        let note = undo_cutoff(&host, "req1", &req(None), started(), &State::default()).await;
        assert!(note.is_some(), "the answer says what stays");
        assert!(wt.exists(), "the unproven tree stays");
        assert!(!branch_gone(&co, "dv-7"), "the unproven branch stays");
        let calls = stub.calls();
        assert!(
            !calls.contains(&"worktree.remove".to_string()),
            "no removal of another's tree: {calls:?}"
        );
    }

    /// #729 must-fix 2: a tree with an up agent inside is not the dead attempt's to take.
    #[tokio::test]
    async fn a_tree_with_an_up_agent_inside_is_never_touched() {
        let dir = tempfile::tempdir().unwrap();
        let (co, wt) = cutoff_tree(dir.path());
        let mut s = State::default();
        let mut a = live_agent();
        a.usage = Some(crate::state::Usage {
            rss_kb: None,
            cpu_pct: None,
            procs: None,
            cwd: Some(crate::scan::real(&wt.to_string_lossy())),
            ts: Utc::now(),
            behind: None,
        });
        s.agents.insert("agent:h/s/other".into(), a);
        let (host, _stub) = run(dir.path(), &[]).await;
        let note = undo_cutoff(&host, "req1", &req(None), started(), &s).await;
        assert!(note.is_some());
        assert!(wt.exists() && !branch_gone(&co, "dv-7"), "everything stays");
    }

    /// #196: a failed answer names the tree the spawn made and could not remove; one that
    /// asked for a given tree names nothing.
    #[tokio::test]
    async fn a_failed_answer_names_the_tree_the_spawn_left() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, wt) = cutoff_tree(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut sp = spawn_of(req(None));
        sp.set_start_for_test("run", started().unwrap());
        reject(&host, "req1", &sp, "boom", &State::default()).await;
        let r = result(&host).unwrap();
        assert!(!r.ok && r.pane.is_none(), "{r:?}");
        assert_eq!(
            r.worktree,
            Some(crate::scan::real(&wt.to_string_lossy())),
            "{r:?}"
        );
        let given = req(Some(wt.to_string_lossy().into_owned()));
        assert_eq!(
            proven_cutoff_tree(&host, &given, started(), &State::default()).await,
            None
        );
    }

    /// #729: the dirty tree of a cut-off attempt stays: the uncommitted-work guard is not
    /// optional just because the agent never ran.
    #[tokio::test]
    async fn a_dirty_cutoff_tree_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (co, wt) = cutoff_tree(dir.path());
        std::fs::write(wt.join("dirty"), "x\n").unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let note = undo_cutoff(&host, "req1", &req(None), started(), &State::default()).await;
        assert!(note.is_some(), "the answer names the dirty tree");
        assert!(wt.exists(), "the dirty tree stays");
        assert!(!branch_gone(&co, "dv-7"), "and its branch");
    }

    /// #2960: a cut-off start takes no tree with a change git was told not to look at, a
    /// handoff's scratch tree included.
    #[tokio::test]
    async fn hidden_changes_keep_a_cutoff_tree() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            for handoff in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let (_co, wt) = cutoff_tree(dir.path());
                std::fs::write(wt.join("a"), "x\n").unwrap();
                let run_git = |args: &[&str]| crate::worktree::git(&wt, args).unwrap();
                run_git(&["add", "a"]);
                commit_in(&wt, "a");
                run_git(&["update-ref", "refs/remotes/origin/a", "HEAD"]);
                run_git(&["update-index", flag, "a"]);
                std::fs::write(wt.join("a"), "hidden\n").unwrap();
                let mut r = req(None);
                r.replaces = handoff.then(|| "agent:h/s/dv-6".into());
                let (host, _stub) = run(dir.path(), &[]).await;
                let note = undo_cutoff(&host, "req1", &r, started(), &State::default()).await;
                assert!(wt.join("a").exists(), "{flag} {handoff}: {note:?}");
                assert!(note.is_some(), "{flag} {handoff}");
            }
        }
    }

    /// #729 must-fix 1: a branch with unpushed commits is never deleted — `reclaim`'s own
    /// refusal — however fresh the spawn.
    #[tokio::test]
    async fn a_branch_with_unpushed_commits_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (co, wt) = cutoff_tree(dir.path());
        commit_in(&wt, "work");
        // The tree is clean (the commit is committed) but ahead of every remote.
        let (host, _stub) = run(dir.path(), &[]).await;
        let note = undo_cutoff(&host, "req1", &req(None), started(), &State::default()).await;
        assert!(note.is_some(), "the refusal is the answer's note");
        assert!(
            !branch_gone(&co, "dv-7"),
            "the unpushed commits are not lost"
        );
    }

    /// #729 must-fix 1: a fresh handoff continues the replaced agent's branch. The tree is
    /// the attempt's scratch and goes, but the branch — commits and all — never does.
    #[tokio::test]
    async fn a_fresh_handoffs_branch_is_never_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (co, wt) = cutoff_tree(dir.path());
        commit_in(&wt, "work");
        let mut r = req(None);
        r.replaces = Some("agent:h/s/dv-6".into());
        // The mux still lists the replaced agent's workspace — live until the handoff
        // succeeds — open on a tree of the same branch.
        let list = json!({ "result": { "worktrees": [
            { "path": "/elsewhere/old-tree", "branch": "dv-7", "open_workspace_id": "ws-replaced" }
        ] } });
        let (host, stub) = run(dir.path(), &[("worktree.list", vec![list])]).await;
        undo_cutoff(&host, "req1", &r, started(), &State::default()).await;
        assert!(!wt.exists(), "the attempt's own tree goes");
        assert!(
            !branch_gone(&co, "dv-7"),
            "the replaced agent's branch and its unpushed commits stay"
        );
        let calls = stub.calls();
        assert!(
            !calls.contains(&"worktree.remove".to_string()),
            "never a forced removal where the live replaced agent's panes sit: {calls:?}"
        );
    }

    /// #729: the handoff variant with everything pushed is the same shape — the tree goes,
    /// the branch stays — because the branch is the replaced agent's however clean it is.
    #[tokio::test]
    async fn a_fresh_handoffs_branch_stays_even_fully_pushed() {
        let dir = tempfile::tempdir().unwrap();
        let (co, wt) = cutoff_tree(dir.path());
        let mut r = req(None);
        r.replaces = Some("agent:h/s/dv-6".into());
        let (host, _stub) = run(dir.path(), &[]).await;
        let begun = crate::treelock::unfinished_add(&co);
        undo_cutoff(&host, "req1", &r, started(), &State::default()).await;
        assert!(begun.exists(), "another add under way");
        assert!(!wt.exists(), "the attempt's own tree goes");
        assert!(
            !branch_gone(&co, "dv-7"),
            "the branch is never the attempt's"
        );
    }

    /// #729 must-fix 3: in place, nothing of the host's own checkout is touched; only the
    /// attempt's window — the one its label names — closes.
    #[tokio::test]
    async fn an_in_place_cutoff_closes_only_the_labelled_window() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let mut r = req(None);
        r.in_place = true;
        let shell = Shell::born_now();
        let script = own_window(&["ws-own"], &[shell.pid()]);
        let (host, stub) = run(dir.path(), &script).await;
        undo_cutoff(&host, "req1", &r, started(), &State::default()).await;
        assert!(co.exists() && !branch_gone(&co, "main"));
        let calls = stub.calls.lock().unwrap().clone();
        assert!(
            !calls.iter().any(|(m, _)| m == "worktree.remove"),
            "the main checkout is never removed: {calls:?}"
        );
        let close = calls.iter().find(|(m, _)| m == "workspace.close");
        assert!(close.is_some(), "the attempt's window closes: {calls:?}");
        assert_eq!(close.unwrap().1["workspace_id"], "ws-own", "{calls:?}");
    }

    /// #729 must-fix 3: a borrowed tree (the author's, or a handoff's still-live tree) is not
    /// the attempt's: no removal, no worktree-list workspace close — the label's alone.
    #[tokio::test]
    async fn a_borrowed_tree_is_never_removed_nor_its_workspace_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (co, wt) = cutoff_tree(dir.path());
        let r = req(Some(crate::scan::real(&wt.to_string_lossy())));
        let list = json!({ "result": { "worktrees": [
            { "path": crate::scan::real(&wt.to_string_lossy()), "branch": "dv-7", "open_workspace_id": "ws-author" }
        ] } });
        let (host, stub) = run(dir.path(), &[("worktree.list", vec![list])]).await;
        undo_cutoff(&host, "req1", &r, started(), &State::default()).await;
        assert!(
            wt.exists() && !branch_gone(&co, "dv-7"),
            "the author's tree and branch stay"
        );
        let calls = stub.calls.lock().unwrap().clone();
        assert!(
            !calls.iter().any(|(m, _)| m == "worktree.remove"),
            "the author's tree is never removed: {calls:?}"
        );
        for (_, params) in calls.iter().filter(|(m, _)| m == "workspace.close") {
            assert_eq!(
                params["workspace_id"], "dv-7 #7",
                "only the attempt's own label closes, never the author's workspace: {calls:?}"
            );
        }
    }

    /// #729: real herdr closes workspaces by id, never by label — the close resolves the
    /// attempt's label through the mux's workspace list and kills by the matched id.
    #[tokio::test]
    async fn the_label_close_resolves_to_the_workspaces_id() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, _wt) = cutoff_tree(dir.path());
        let shell = Shell::born_now();
        let script = own_window(&["w99"], &[shell.pid()]);
        let (host, stub) = run(dir.path(), &script).await;
        undo_cutoff(&host, "req1", &req(None), started(), &State::default()).await;
        let calls = stub.calls.lock().unwrap().clone();
        let close = calls.iter().find(|(m, _)| m == "workspace.close");
        assert!(close.is_some(), "the window closes: {calls:?}");
        assert_eq!(close.unwrap().1["workspace_id"], "w99", "{calls:?}");
    }

    /// #729: two workspaces of one exact label — a close would have to guess which, so
    /// neither dies and the answer says the window stays.
    #[tokio::test]
    async fn an_ambiguous_label_close_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, _wt) = cutoff_tree(dir.path());
        let list = json!({ "result": { "workspaces": [
            { "label": "dv-7 #7", "workspace_id": "w99" },
            { "label": "dv-7 #7", "workspace_id": "w98" }
        ] } });
        let (host, stub) = run(dir.path(), &[("workspace.list", vec![list])]).await;
        let note = undo_cutoff(&host, "req1", &req(None), started(), &State::default()).await;
        let calls = stub.calls.lock().unwrap().clone();
        assert!(
            !calls.iter().any(|(m, _)| m == "workspace.close"),
            "neither window is guessed at: {calls:?}"
        );
        assert!(
            note.as_deref().is_some_and(|n| n.contains("stays")),
            "the answer says it stays: {note:?}"
        );
    }

    /// #729: never undo a live agent's: the dead run that got as far as `agent.start` leaves
    /// the agent running in the pane, and adoption or the operator — not undo — owns it.
    #[tokio::test]
    async fn a_cutoff_spawn_never_undoes_a_live_agent() {
        let dir = tempfile::tempdir().unwrap();
        let (co, wt) = cutoff_tree(dir.path());
        let running = json!({ "result": { "agent": {
            "name": "dv-7", "agent": "devin", "agent_status": "working", "pane_id": "w:1" } } });
        let (host, stub) = run(dir.path(), &[("agent.get", vec![running])]).await;
        undo_cutoff(&host, "req1", &req(None), started(), &State::default()).await;
        let calls = stub.calls();
        assert!(
            !calls.contains(&"pane.close".to_string())
                && !calls.contains(&"worktree.remove".to_string())
                && !calls.contains(&"workspace.close".to_string()),
            "a live agent's pane, window and tree stay: {calls:?}"
        );
        assert!(
            wt.exists() && !branch_gone(&co, "dv-7"),
            "nothing is removed"
        );
    }

    /// A process that stands for a pane's shell, born now.
    struct Shell(std::process::Child);

    impl Shell {
        fn born_now() -> Shell {
            Shell(
                std::process::Command::new("sleep")
                    .arg("60")
                    .spawn()
                    .unwrap(),
            )
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }
    }

    impl Drop for Shell {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// The replies of a herdr with a window of the spawn's label for each id of `ids`, one
    /// pane for each of `shells` in the first, and `shells` as their shells, in that order.
    fn own_window(ids: &[&str], shells: &[u32]) -> Vec<(&'static str, Vec<Value>)> {
        let label = label_of(&req(None));
        let windows: Vec<Value> = ids
            .iter()
            .map(|id| json!({ "label": label, "workspace_id": id }))
            .collect();
        let panes: Vec<Value> = (0..shells.len())
            .map(|n| json!({ "pane_id": format!("w:{n}"), "workspace_id": ids.first() }))
            .collect();
        let processes = shells
            .iter()
            .map(|pid| json!({ "result": { "process_info": { "shell_pid": pid } } }))
            .collect();
        vec![
            (
                "workspace.list",
                vec![json!({ "result": { "workspaces": windows } })],
            ),
            ("pane.list", vec![json!({ "result": { "panes": panes } })]),
            ("pane.process_info", processes),
        ]
    }

    /// #2851: both sides of the slack a coarse start time is given.
    #[test]
    fn a_shell_is_of_a_start_from_two_seconds_before_it() {
        let since = Utc::now();
        let s = chrono::Duration::seconds;
        assert!(born_since(Some(since - s(2)), since));
        assert!(born_since(Some(since + s(60)), since));
        assert!(!born_since(Some(since - s(3)), since));
        assert!(!born_since(None, since));
    }

    /// #2851: a pane and a window of the spawn's name may be an earlier life's: with one shell
    /// older than the start, both stay and the answer says so.
    #[tokio::test]
    async fn a_pane_or_window_older_than_the_start_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, _wt) = cutoff_tree(dir.path());
        let at_shell = json!({ "result": { "agent": {
            "name": "dv-7", "agent_status": "idle", "pane_id": "w:0" } } });
        let shell = Shell::born_now();
        // The named pane's shell is as old as the machine; in the window one is new and one is
        // not.
        let mut script = own_window(&["ws"], &[shell.pid(), 1]);
        script.retain(|(m, _)| *m != "pane.process_info");
        let info = |pid: u32| json!({ "result": { "process_info": { "shell_pid": pid } } });
        script.push((
            "pane.process_info",
            vec![info(1), info(shell.pid()), info(1)],
        ));
        script.push(("agent.get", vec![at_shell]));
        let (host, stub) = run(dir.path(), &script).await;
        let note = undo_cutoff(&host, "req1", &req(None), started(), &State::default()).await;
        let calls = stub.calls();
        assert!(
            !calls
                .iter()
                .any(|c| c == "pane.close" || c == "workspace.close"),
            "{calls:?}"
        );
        let note = note.unwrap_or_default();
        assert!(note.contains("its pane w:0 is not proved"), "{note}");
        assert!(
            note.contains("its window \"dv-7 #7\" is not proved"),
            "{note}"
        );
    }

    /// #729: the pane the attempt named before it died is closed even where no worktree list
    /// answers — `agent.get` finds it by its fleet name, as `adopted_pane` does for adoption.
    #[tokio::test]
    async fn a_named_cutoff_pane_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, _wt) = cutoff_tree(dir.path());
        let at_shell = json!({ "result": { "agent": {
            "name": "dv-7", "agent_status": "idle", "pane_id": "w:9" } } });
        let shell = Shell::born_now();
        let mut script = own_window(&[], &[shell.pid()]);
        script.push(("agent.get", vec![at_shell]));
        let (host, stub) = run(dir.path(), &script).await;
        undo_cutoff(&host, "req1", &req(None), started(), &State::default()).await;
        let calls = stub.calls.lock().unwrap().clone();
        let close = calls.iter().find(|(m, _)| m == "pane.close");
        assert!(close.is_some(), "the shell pane is closed: {calls:?}");
        assert_eq!(close.unwrap().1["pane_id"], "w:9", "{calls:?}");
    }

    #[test]
    fn a_started_spawn_whose_agent_is_up_is_adopted_not_lost() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        let mut started = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnStarted(crate::event::SpawnStarted {
                agent: "agent:h/s/dv-7".into(),
                run: "old-run".into(),
            }),
        );
        started.re = Some(ev.id.clone());
        s.apply(&started.into_event());
        let mut up = live_agent();
        up.pane = Some("w:9".into());
        s.agents.insert("agent:h/s/dv-7".into(), up);
        assert_eq!(taken(&s, "h", "s", "new-run"), std::slice::from_ref(&ev.id));
        assert!(
            taken(&s, "h", "s", "old-run").is_empty(),
            "this process's own start is still executing: adoption must not answer it early"
        );
        assert!(taken(&s, "other", "s", "new-run").is_empty());
        assert!(taken(&s, "h", "other", "new-run").is_empty());
        let mut seen = HashSet::new();
        let rejects = Rejects::default();
        let (_, _, lost, _) = select(&s, "h", "s", "new-run", &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty(), "an up agent is proof the start finished");
        s.agents.remove("agent:h/s/dv-7");
        assert!(taken(&s, "h", "s", "new-run").is_empty());
    }

    /// `spawn_of(r)` started by an old run `ago` minutes back, and the log that shows its agent
    /// `working` since.
    fn started_and_worked(r: SpawnRequested, ago: i64) -> (Spawn, Vec<Event>) {
        let agent = r.agent.clone();
        let mut sp = spawn_of(r);
        sp.set_start_for_test("old-run", Utc::now() - chrono::Duration::minutes(ago));
        let working = Envelope::new(
            host_actor(),
            "p",
            Known::AgentState(crate::event::AgentStateChanged {
                bg_job: None,
                agent,
                state: AgentState::Working,
                session: None,
            }),
        )
        .into_event();
        (sp, vec![working])
    }

    #[tokio::test]
    async fn an_unproven_brief_is_never_adopted_and_fails_once_the_grace_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut r = req(None);
        r.worktree = Some(dir.path().to_string_lossy().into_owned());
        let mut state = State::default();
        let mut up = live_agent();
        up.pane = Some("w:9".into());
        state.agents.insert(r.agent.clone(), up);
        let (sp, _) = started_and_worked(r.clone(), 1);
        assert!(!adopt_started(&host, "req1", &sp, &state, &[]).await);
        assert!(result(&host).is_none(), "still inside the grace: wait");
        let (old, _) = started_and_worked(r, 60);
        assert!(!adopt_started(&host, "req1", &old, &state, &[]).await);
        let got = result(&host).unwrap();
        assert!(!got.ok, "{got:?}");
    }

    /// A self-update that began waits for no end it did not see begin: the next process adopts
    /// the start.
    #[tokio::test]
    async fn a_draining_host_leaves_an_open_start_as_it_is() {
        let mut left = left_open("claude").await;
        reported(&left.host, "agent:h/s/cx-7", "claude", Utc::now());
        left.host.drain("test".into(), tokio::time::Instant::now());
        left.look(chrono::Duration::seconds(30)).await;
        assert_eq!(left.open.len(), 1);
        assert!(result(&left.host).is_none());
        assert_eq!(left.called("pane.close"), 0);
    }

    struct Restarted {
        dir: tempfile::TempDir,
        host: Arc<Host>,
        stub: Arc<Stub>,
        state: State,
        sp: Spawn,
    }

    /// A claude start an earlier run made `ago` minutes back and never answered: its agent is up
    /// and was never seen working.
    async fn restarted(ago: i64) -> Restarted {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let toml = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml).unwrap();
        let config = dir.path().join("claude");
        std::fs::write(
            &toml,
            format!(
                "{body}\n[profiles.cc]\nkind = \"claude\"\nenv = {{ CLAUDE_CONFIG_DIR = {config:?} }}\n"
            ),
        )
        .unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let got = json!({ "result": { "agent": {
            "agent": "claude", "name": "cx-7", "pane_id": "w:9", "workspace_id": "ws9"
        } } });
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let mut r = req(Some(wt.to_string_lossy().into_owned()));
        r.profile = "cc".into();
        r.name = "cx-7".into();
        r.agent = "agent:h/s/cx-7".into();
        let mut state = State::default();
        let mut up = live_agent();
        up.pane = Some("w:9".into());
        state.agents.insert(r.agent.clone(), up);
        let (sp, _) = started_and_worked(r, ago);
        Restarted {
            dir,
            host,
            stub,
            state,
            sp,
        }
    }

    impl Restarted {
        async fn adopt(&self) -> bool {
            adopt_started(&self.host, "req1", &self.sp, &self.state, &[]).await
        }
    }

    #[tokio::test]
    async fn a_restarted_host_adopts_a_first_message_by_the_programs_report() {
        let after = restarted(1).await;
        reported(&after.host, &after.sp.request.agent, "claude", Utc::now());
        assert!(after.adopt().await);
        assert!(result(&after.host).unwrap().ok);
    }

    #[tokio::test]
    async fn a_restarted_host_adopts_a_first_message_by_the_session_file() {
        let after = restarted(1).await;
        let r = &after.sp.request;
        let tree = crate::scan::real(r.worktree.as_deref().unwrap());
        let file = crate::tmpdir::dir(&r.agent)
            .unwrap()
            .join(crate::lean::BRIEF_DIR)
            .join("brief.md");
        let line = crate::program::start::brief_line(&file, &r.name);
        let said = json!({
            "type": "user",
            "timestamp": Utc::now().to_rfc3339(),
            "message": { "role": "user", "content": line },
        });
        let folder = after
            .dir
            .path()
            .join("claude/projects")
            .join(crate::program::project_folder(&tree));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("s.jsonl"), format!("{said}\n")).unwrap();
        assert!(after.adopt().await);
        assert!(result(&after.host).unwrap().ok);
    }

    /// No proof after a restart says nothing of the agent: its pane is not closed for it.
    #[tokio::test]
    async fn a_restarted_host_with_no_proof_closes_no_pane() {
        for (ago, answered) in [(1, false), (60, true)] {
            let after = restarted(ago).await;
            assert!(!after.adopt().await);
            assert_eq!(
                result(&after.host).is_some_and(|r| !r.ok),
                answered,
                "{ago}"
            );
            let calls = after.stub.calls();
            assert!(!calls.iter().any(|m| m == "pane.close"), "{calls:?}");
        }
    }

    #[tokio::test]
    async fn adoption_publishes_the_result_from_the_pane_and_branch_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt-adopted");
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["worktree", "add", wt.to_str().unwrap(), "-b", "dv-7"])
            .status()
            .unwrap();
        assert!(st.success());
        let got = json!({ "result": { "agent": {
            "agent": "devin",
            "name": "dv-7",
            "pane_id": "w:9",
            "workspace_id": "ws9"
        } } });
        let (host, _stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let r = req(None);
        let (sp, events) = started_and_worked(r.clone(), 1);
        let mut state = State::default();
        let mut up = live_agent();
        up.kind = Some("devin".into());
        up.pane = Some("w:9".into());
        state.agents.insert(r.agent.clone(), up);
        assert!(adopt_started(&host, "req1", &sp, &state, &events).await);
        let result = result(&host).unwrap();
        assert!(result.ok, "{result:?}");
        assert_eq!(result.pane.as_deref(), Some("w:9"));
        assert_eq!(
            result.worktree.as_deref(),
            Some(crate::scan::real(wt.to_str().unwrap()).as_str())
        );
        assert_eq!(result.branch, None, "the requested branch is not named");
    }

    /// #1219: a restarted host adopts a start made on `<branch>-2`: the answer names the tree
    /// that start marked and its branch, not the older tree of the same name on `dv-7`; a
    /// detached one names no branch.
    #[tokio::test]
    async fn an_adopted_start_names_the_branch_of_its_own_tree() {
        for detached in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let r = req(None);
            let tree = |name: &str, branch: &str| {
                let wt = co.join(name).to_string_lossy().into_owned();
                let st = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&co)
                    .args(["worktree", "add", &wt, "-b", branch])
                    .status()
                    .unwrap();
                assert!(st.success());
                let gd = crate::scan::worktree_gitdir(&wt).unwrap();
                std::fs::write(gd.join(crate::scan::SPAWN_MARK), &r.agent).unwrap();
                wt
            };
            age_mark(Path::new(&tree("older", "dv-7")));
            let wt = tree("newer", "dv-7-2");
            if detached {
                git(Path::new(&wt), &["checkout", "-q", "--detach"])
                    .await
                    .unwrap();
            }
            let got = json!({ "result": { "agent": {
                "agent": "devin", "name": "dv-7", "pane_id": "w:9", "workspace_id": "ws9"
            } } });
            let (host, _stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
            let (sp, events) = started_and_worked(r.clone(), 1);
            let mut state = State::default();
            state.agents.insert(r.agent.clone(), live_agent());
            assert!(adopt_started(&host, "req1", &sp, &state, &events).await);
            let result = result(&host).unwrap();
            assert_eq!(
                result.worktree.as_deref(),
                Some(crate::scan::real(&wt).as_str())
            );
            assert_eq!(result.branch.as_deref(), (!detached).then_some("dv-7-2"));
        }
    }

    /// What a process that ran none of the spawns takes, now.
    fn taken(state: &State, host: &str, session: &str, run: &str) -> Vec<String> {
        adoptable(state, host, session, run, &HashSet::new(), Utc::now())
    }

    /// With the hub away its own start and answer lie in the spool, and an answer may be lost:
    /// what this process ran is taken only once nothing of it can be on its way.
    #[test]
    fn a_spawn_this_process_ran_is_adopted_only_once_it_is_old() {
        let (sp, mut state, _) = unstarted("/t", 0, 0);
        let ran: HashSet<String> = ["req1".to_string()].into();
        let after = |m| sp.since + chrono::Duration::minutes(m);
        let take = |state: &State, seen, now| adoptable(state, "h", "s", "run", seen, now);
        assert!(take(&state, &ran, after(5)).is_empty());
        assert_eq!(take(&state, &ran, after(16)), ["req1"]);
        let started = state.spawns.get_mut("req1").unwrap();
        started.set_start_for_test("run", sp.since);
        let none = HashSet::new();
        assert!(take(&state, &none, after(5)).is_empty());
        assert_eq!(take(&state, &none, after(16)), ["req1"]);
    }

    /// A borrowed request `ago` minutes old that no run recorded a start of, the agent of its
    /// name up in `pane` since now, or since `born` minutes ago, and seen working.
    fn unstarted(tree: &str, ago: i64, born: i64) -> (Spawn, State, Vec<Event>) {
        let r = req(Some(tree.into()));
        let (_, events) = started_and_worked(r.clone(), 1);
        let mut sp = spawn_of(r.clone());
        sp.since = Utc::now() - chrono::Duration::minutes(ago);
        let mut up = live_agent();
        up.pane = Some("w:9".into());
        let born = std::time::SystemTime::now() - Duration::from_secs(born as u64 * 60);
        up.life = ulid::Ulid::from_datetime(born).to_string();
        let mut state = State::default();
        state.agents.insert(r.agent.clone(), up);
        state.spawns.insert("req1".into(), sp.clone());
        (sp, state, events)
    }

    fn in_pane(cwd: &str) -> Value {
        json!({ "result": { "agent": {
            "agent": "devin", "name": "dv-7", "pane_id": "w:9", "cwd": cwd
        } } })
    }

    /// #2437: `select` passes an up agent's request over, so one with no start was nobody's.
    #[tokio::test]
    async fn an_unstarted_request_whose_agent_is_up_is_answered_from_its_pane() {
        let dir = tempfile::tempdir().unwrap();
        let wt = checkout(dir.path()).join("wt-author");
        std::fs::create_dir(&wt).unwrap();
        let wt = crate::scan::real(wt.to_str().unwrap());
        let (sp, state, events) = unstarted(&wt, 210, 200);
        assert_eq!(taken(&state, "h", "s", "run"), ["req1"]);
        let (host, _stub) = run_hubbed(dir.path(), &[("agent.get", vec![in_pane(&wt)])]).await;
        assert!(adopt_started(&host, "req1", &sp, &state, &events).await);
        let got = result(&host).unwrap();
        assert!(got.ok, "{got:?}");
        assert_eq!(got.pane.as_deref(), Some("w:9"));
        assert_eq!(got.worktree.as_deref(), Some(wt.as_str()));
    }

    /// An agent of the same name that was up before the request, one outside the given tree and
    /// one a later request names prove nothing: the request waits its time, then fails.
    #[tokio::test]
    async fn an_unstarted_request_is_never_answered_ok_by_an_agent_not_proved_its_own() {
        for case in ["older agent", "another tree", "a later request"] {
            let dir = tempfile::tempdir().unwrap();
            let wt = checkout(dir.path()).join("wt-author");
            std::fs::create_dir(&wt).unwrap();
            let wt = crate::scan::real(wt.to_str().unwrap());
            let cwd = if case == "another tree" { "/" } else { &wt };
            let got = vec![in_pane(cwd), in_pane(cwd)];
            let (host, _stub) = run_hubbed(dir.path(), &[("agent.get", got)]).await;
            for (ago, over) in [(5, false), (60, true)] {
                let born = if case == "older agent" { ago + 1 } else { 1 };
                let (sp, mut state, events) = unstarted(&wt, ago, born);
                if case == "a later request" {
                    let mut later = sp.clone();
                    later.since = Utc::now();
                    state.spawns.insert("req2".into(), later);
                }
                assert!(!adopt_started(&host, "req1", &sp, &state, &events).await);
                match result(&host) {
                    None => assert!(!over, "{case}: no answer after its time"),
                    Some(r) => {
                        assert!(over && !r.ok, "{case}: {r:?}");
                        assert!(r.error.unwrap().contains("no host recorded a start"));
                    }
                }
            }
        }
    }

    /// #2437: an adoption held by a retire of its tree does not wait for ever.
    #[tokio::test]
    async fn an_adoption_a_retire_holds_is_answered_after_its_bound() {
        let dir = tempfile::tempdir().unwrap();
        let wt = checkout(dir.path()).join("wt-author");
        std::fs::create_dir(&wt).unwrap();
        let wt = crate::scan::real(wt.to_str().unwrap());
        let (sp, mut state, events) = unstarted(&wt, 5, 1);
        state.retiring.insert(
            format!("h:{wt}"),
            crate::state::RetiringTree {
                by: "host:h".into(),
                at: Utc::now(),
                agent: None,
            },
        );
        let got = vec![in_pane(&wt), in_pane(&wt)];
        let (host, _stub) = run_hubbed(dir.path(), &[("agent.get", got)]).await;
        assert!(!adopt_started(&host, "req1", &sp, &state, &events).await);
        assert!(result(&host).is_none(), "the retire may still end");
        let long_ago = Utc::now() - REQUEST_MAX_AGE - chrono::Duration::minutes(1);
        host.adopt_waits
            .lock()
            .unwrap()
            .insert("req1".into(), long_ago);
        assert!(!adopt_started(&host, "req1", &sp, &state, &events).await);
        let got = result(&host).unwrap();
        assert!(!got.ok && got.error.unwrap().contains("a retire"));
    }

    #[tokio::test]
    async fn a_refused_adoption_answer_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let wt = checkout(dir.path()).join("wt-adopted");
        std::fs::create_dir(&wt).unwrap();
        let got = json!({ "result": { "agent": {
            "agent": "devin", "name": "dv-7", "pane_id": "w:9", "workspace_id": "ws9"
        } } });
        let (_, stub) = run(dir.path(), &[("agent.get", vec![got.clone(), got])]).await;
        // A hub that refuses every write with its own verdict.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().fallback(|| async {
            (
                reqwest::StatusCode::CONFLICT,
                axum::Json(json!({ "error": "refused for good" })),
            )
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), dir.path().join("herdr.sock"), false),
            Client::new(&base, "t".into(), dir.path().join("spool-refusing.jsonl")),
            Store::open(&dir.path().join("replica-refusing.db")).unwrap(),
        ));
        let mut r = req(None);
        r.worktree = Some(wt.to_string_lossy().into_owned());
        let (sp, events) = started_and_worked(r.clone(), 1);
        let mut state = State::default();
        state.agents.insert(r.agent.clone(), live_agent());
        assert!(!adopt_started(&host, "req1", &sp, &state, &events).await);
        let asked = stub.calls().len();
        assert!(host.adopt_refused.lock().unwrap().contains("req1"));
        assert!(!adopt_started(&host, "req1", &sp, &state, &events).await);
        assert_eq!(
            stub.calls().len(),
            asked,
            "a refused answer is not posted again"
        );
    }

    #[tokio::test]
    async fn adoption_does_what_a_success_does_and_waits_out_a_retire() {
        let dir = tempfile::tempdir().unwrap();
        let wt = checkout(dir.path()).join("wt-adopted");
        std::fs::create_dir(&wt).unwrap();
        let got = json!({ "result": { "agent": {
            "agent": "devin", "name": "dv-7", "pane_id": "w:9", "workspace_id": "ws9"
        } } });
        let (host, _stub) = run_hubbed(dir.path(), &[("agent.get", vec![got.clone(), got])]).await;
        let mut r = req(None);
        r.worktree = Some(wt.to_string_lossy().into_owned());
        r.level = Some(crate::event::Level::Implementer);
        let (sp, events) = started_and_worked(r.clone(), 1);
        let mut state = State::default();
        let mut up = live_agent();
        up.pane = Some("w:9".into());
        state.agents.insert(r.agent.clone(), up);

        let mut owned = state.clone();
        owned.retiring.insert(
            crate::state::worktree_key("h", &crate::scan::real(&wt.to_string_lossy())),
            crate::state::RetiringTree {
                by: "agent:h/s/me".into(),
                at: Utc::now(),
                agent: None,
            },
        );
        assert!(!adopt_started(&host, "req1", &sp, &owned, &events).await);
        assert!(result(&host).is_none(), "a success the fold would refuse");

        assert!(adopt_started(&host, "req1", &sp, &state, &events).await);
        assert!(result(&host).unwrap().ok);
        assert!(
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(
                    &e.body,
                    Body::Known(Known::AgentRole(d)) if d.agent == r.agent
                )),
            "the role the request asked for"
        );
    }

    #[tokio::test]
    async fn adoption_reads_the_pane_from_herdr_not_from_presence() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt-adopted");
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["worktree", "add", wt.to_str().unwrap(), "-b", "dv-7"])
            .status()
            .unwrap();
        assert!(st.success());
        let got = json!({ "result": { "agent": {
            "agent": "devin",
            "name": "dv-7",
            "pane_id": "w:10",
            "workspace_id": "ws10"
        } } });
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let r = req(None);
        let (sp, events) = started_and_worked(r.clone(), 1);
        let mut state = State::default();
        let mut up = live_agent();
        up.kind = Some("devin".into());
        up.pane = Some("w:dead".into());
        state.agents.insert(r.agent.clone(), up);
        assert!(adopt_started(&host, "req1", &sp, &state, &events).await);
        assert!(stub.calls().contains(&"agent.get".to_string()));
        let result = result(&host).unwrap();
        assert_eq!(result.pane.as_deref(), Some("w:10"));
        assert_eq!(
            result.worktree.as_deref(),
            Some(crate::scan::real(wt.to_str().unwrap()).as_str())
        );
    }

    /// The run of every `spawn.started` the replica holds.
    fn started_recorded(h: &Host) -> Vec<String> {
        h.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::SpawnStarted(s)) => Some(s.run.clone()),
                _ => None,
            })
            .collect()
    }

    /// A host whose tmux server has a unit that says `says`, and no server.
    fn host_without_server(dir: &std::path::Path, says: Away) -> Arc<Host> {
        let file = dir.join("unit");
        std::fs::write(&file, crate::service_unit::MARK).unwrap();
        let instance = format!("t{}-{says:?}", std::process::id());
        let tmux = crate::mux::Tmux::new(&instance, "s").unwrap();
        let mut cfg = host_cfg(dir, dir.join("no"), true);
        // As a host builds it: the agents' port inside the joined one.
        let port = crate::mux::Mux::Tmux(Arc::new(tmux.under_unit(&file, says)));
        cfg.mux = port.with_seat(dir, "s", "i");
        host_of(dir, cfg)
    }

    /// #1901: while tmux's unit is on its way the request stays as it was, with nothing
    /// started and nothing tried; with the unit down it is answered, in words.
    #[tokio::test]
    async fn a_spawn_waits_for_the_units_server_and_is_refused_when_it_is_down() {
        for says in [Away::OnItsWay, Away::Down] {
            let dir = tempfile::tempdir().unwrap();
            let host = host_without_server(dir.path(), says);
            let id = asked(&host, &req(None));
            let mut seen = HashSet::from([id.clone()]);
            start_and_run(
                &host,
                &id,
                &spawn_of(req(None)),
                &State::default(),
                RUN,
                &mut seen,
                &mut Default::default(),
            )
            .await;
            assert!(started_recorded(&host).is_empty(), "{says:?}");
            match says {
                Away::OnItsWay => {
                    assert!(result(&host).is_none());
                    assert!(!seen.contains(&id), "the next pass takes it again");
                }
                Away::Down => {
                    let error = result(&host).unwrap().error.unwrap();
                    assert!(error.contains("is not running"), "{error}");
                    assert!(error.contains("systemctl --user start"), "{error}");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_draining_host_writes_no_start_and_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let id = asked(&host, &req(None));
        host.drain("test".into(), tokio::time::Instant::now());
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
            &mut Default::default(),
        )
        .await;
        assert!(
            started_recorded(&host).is_empty(),
            "a start the host will not run is never written"
        );
        assert!(result(&host).is_none());
    }

    #[tokio::test]
    async fn a_start_that_is_not_recorded_runs_nothing_and_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        // The spool sits in a missing directory, so no write of the start can land.
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), dir.path().join("herdr.sock"), false),
            Client::new(
                "http://127.0.0.1:1",
                "t".into(),
                dir.path().join("missing").join("spool.jsonl"),
            ),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        let id = asked(&host, &req(None));
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
            &mut Default::default(),
        )
        .await;
        assert!(
            !seen.contains(&id),
            "a refused start is forgotten, so the next scan retries it"
        );
        assert!(started_recorded(&host).is_empty());
        assert!(result(&host).is_none(), "nothing ran");
    }

    #[tokio::test]
    async fn a_recorded_start_comes_before_the_spawn_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let id = asked(&host, &req(None));
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
            &mut Default::default(),
        )
        .await;
        assert_eq!(started_recorded(&host), [RUN], "the start is recorded");
        assert!(
            result(&host).is_some(),
            "then the spawn runs and is answered"
        );
        // The order is the point: the start is in the log before the spawn's answer.
        let order: Vec<&str> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::SpawnStarted(_)) => Some("started"),
                Body::Known(Known::SpawnResult(_)) => Some("result"),
                _ => None,
            })
            .collect();
        assert_eq!(order, ["started", "result"]);
    }

    /// #536: the batch is picked from one snapshot and run serially. A request that aged past
    /// its 15 minutes while earlier spawns of the batch ran is answered `expired`, never
    /// started — the sweep would count it dead mid-execution otherwise.
    #[tokio::test]
    async fn a_request_aged_out_since_the_batch_was_picked_is_expired_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let id = asked_at(
            &host,
            &req(None),
            Utc::now() - REQUEST_MAX_AGE - chrono::Duration::minutes(1),
        );
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
            &mut Default::default(),
        )
        .await;
        assert!(
            started_recorded(&host).is_empty(),
            "an aged-out request is never started"
        );
        let r = result(&host).expect("the request is still answered");
        assert!(!r.ok && r.error.as_deref() == Some(SPAWN_EXPIRED), "{r:?}");
    }

    /// #536: an answer that landed since the batch was picked — a retire's stale-claim
    /// resolution among them — stands; the request is not run under it.
    #[tokio::test]
    async fn a_request_answered_since_the_batch_was_picked_is_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let r = req(None);
        let id = asked(&host, &r);
        let failed = host.presence(Known::SpawnResult(SpawnResult {
            branch: None,
            agent: r.agent.clone(),
            ok: false,
            pane: None,
            worktree: None,
            error: Some("the agent is gone; its stale claim is resolved".into()),
            model: None,
        }));
        host.replica
            .lock()
            .unwrap()
            .append(&failed.re(&id).into_event())
            .unwrap();
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
            &mut Default::default(),
        )
        .await;
        assert!(
            started_recorded(&host).is_empty(),
            "nothing starts over an answer"
        );
        assert_eq!(results(&host).len(), 1, "the first answer stands");
    }

    /// #536: a recheck that cannot read the log forgets the request, so the next scan retries
    /// or expires it instead of skipping it for the life of the process.
    #[tokio::test]
    async fn a_request_whose_recheck_cannot_read_the_log_is_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let id = asked(&host, &req(None));
        rusqlite::Connection::open(dir.path().join("replica.db"))
            .unwrap()
            .execute_batch("DROP TABLE events")
            .unwrap();
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
            &mut Default::default(),
        )
        .await;
        assert!(!seen.contains(&id), "the next scan takes it again");
    }

    /// #536: a request another run of this host claimed by `spawn.started` is not run under
    /// it. Out of `seen`, the next scan takes it as `lost`.
    #[tokio::test]
    async fn a_request_another_run_started_is_not_run_again() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let r = req(None);
        let id = asked(&host, &r);
        let started = host.presence(Known::SpawnStarted(SpawnStarted {
            agent: r.agent.clone(),
            run: "another".into(),
        }));
        host.replica
            .lock()
            .unwrap()
            .append(&started.re(&id).into_event())
            .unwrap();
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
            &mut Default::default(),
        )
        .await;
        assert_eq!(started_recorded(&host), ["another"], "no second start");
        assert!(result(&host).is_none(), "a live claim is not answered");
        assert!(!seen.contains(&id), "the next scan takes it as `lost`");
    }

    #[test]
    fn an_exhausted_read_expires() {
        let q = |exhausted: bool, pct: f64, resets: Option<DateTime<Utc>>, mins_ago: i64| {
            crate::state::Quota {
                windows: vec![QuotaWindow {
                    name: "5h".into(),
                    used_pct: pct,
                    resets_at: resets,
                }],
                plan: None,
                exhausted,
                read_at: Utc::now() - chrono::Duration::minutes(mins_ago),
                ts: Utc::now(),
                exhausted_since: exhausted.then(Utc::now),
            }
        };
        let now = Utc::now();
        assert!(q(true, 50.0, None, 10).exhausted_at(now));
        assert!(
            !q(true, 50.0, None, 45).exhausted_at(now),
            "a stale flag clears"
        );
        assert!(q(false, 100.0, Some(now + chrono::Duration::hours(1)), 600).exhausted_at(now));
        assert!(!q(false, 100.0, Some(now - chrono::Duration::hours(1)), 10).exhausted_at(now));
        assert!(!q(false, 50.0, None, 10).exhausted_at(now));
    }

    #[test]
    fn an_issue_has_one_task_id() {
        assert_eq!(crate::state::task_id("owner/repo", 7), "task:repo/7");
        assert_eq!(task_project("owner/repo"), "repo");
    }

    #[test]
    fn the_host_assigns_a_title_spawns_task_as_well_as_an_issues() {
        // #376: `--title --no-wait` left its task unassigned because only the waiting CLI did it.
        let mut r = req(None);
        assert_eq!(spawn_task(&r).as_deref(), Some("task:r/7"));
        r.issue = None;
        assert_eq!(spawn_task(&r).as_deref(), Some("task:r/dv-7"));
        // A handoff with no issue has no task of its own to take over.
        r.replaces = Some("agent:h/s/old".into());
        assert_eq!(spawn_task(&r), None);
        r.issue = Some(7);
        assert_eq!(spawn_task(&r).as_deref(), Some("task:r/7"));
    }

    #[test]
    fn pruning_keeps_a_spawn_while_its_agent_is_up() {
        let mut s = State::default();
        let req_ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&req_ev);
        let res = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-7".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w".into()),
                error: None,
                model: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        s.apply(&res);
        // The agent is still up: a 25h-later event must not prune its spawn record.
        s.agents.insert(
            "agent:h/s/dv-7".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Working,
                since: Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        // An unanswered request is pruned by the keep window too.
        let mut p2 = req(None);
        p2.name = "p2".into();
        p2.agent = "agent:h/s/p2".into();
        let pend = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(p2))).into_event();
        s.apply(&pend);
        let mut late = Envelope::new(
            actor(),
            "p",
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/x".into(),
                reason: None,
                session: None,
            }),
        )
        .into_event();
        late.ts = pend.ts + chrono::Duration::hours(25);
        s.apply(&late);
        assert!(
            s.spawns.contains_key(&req_ev.id),
            "a live agent keeps its spawn"
        );
        assert!(
            !s.spawns.contains_key(&pend.id),
            "a stale pending is pruned"
        );
    }

    #[test]
    fn handoffs_match_this_host_and_session() {
        assert!("agent:h/s/a".starts_with(&crate::agent_id::agent_prefix("h", "s")));
        assert!(!"agent:h/other/a".starts_with(&crate::agent_id::agent_prefix("h", "s")));
        assert!(!"agent:g/s/a".starts_with(&crate::agent_id::agent_prefix("h", "s")));
    }

    #[test]
    fn a_failed_handoff_frees_the_agent_for_retry() {
        let mut s = State::default();
        let old = spawned_old("agent:h/s/dv-7");
        for e in &old {
            s.apply(e);
        }
        let mut r = req(None);
        r.agent = "agent:h/s/dv-7-2".into();
        r.replaces = Some("agent:h/s/dv-7".into());
        let ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        s.apply(&ev);
        assert!(replacement_open(&s, "agent:h/s/dv-7"));
        let res = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-7-2".into(),
                ok: false,
                pane: None,
                worktree: None,
                error: Some("x".into()),
                model: None,
            }),
        )
        .re(&ev.id)
        .into_event();
        s.apply(&res);
        assert!(!replacement_open(&s, "agent:h/s/dv-7"));
        let ok = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-7-2".into(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&ev.id)
        .into_event();
        let mut s = State::default();
        for e in old.iter().chain([&ev, &ok]) {
            s.apply(e);
        }
        assert!(replacement_open(&s, "agent:h/s/dv-7"));
    }

    /// #503: a replacement no host ever starts does not hold the handoff open forever. It
    /// lapses once no host would still begin it; a late ok for the same request still lands.
    #[test]
    fn an_unanswered_replacement_lapses_and_frees_the_agent_for_retry() {
        let mut s = State::default();
        for e in spawned_old("agent:h/s/dv-7") {
            s.apply(&e);
        }
        let mut r = req(None);
        r.agent = "agent:h/s/dv-7-2".into();
        r.replaces = Some("agent:h/s/dv-7".into());
        let ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        s.apply(&ev);
        let later = |min: i64| {
            let mut e = Envelope::new(
                actor(),
                "p",
                Known::MsgSent(crate::event::MsgSent {
                    to: "agent:h/s/x".into(),
                    kind: "NOTE".into(),
                    reference: "r".into(),
                    text: "t".into(),
                    closes: vec![],
                    group: None,
                    answer_by: None,
                }),
            )
            .into_event();
            e.ts = ev.ts + chrono::Duration::minutes(min);
            e
        };
        s.apply(&later(10));
        assert!(
            replacement_open(&s, "agent:h/s/dv-7"),
            "still within the window"
        );
        s.apply(&later(16));
        assert!(!replacement_open(&s, "agent:h/s/dv-7"), "nobody began it");
        let old = s.spawn_of("agent:h/s/dv-7").unwrap();
        assert!(crate::handoff::may_request(
            &old.handoff,
            crate::handoff::Why::Worn
        ));
        let mut ok = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-7-2".into(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&ev.id)
        .into_event();
        ok.ts = ev.ts + chrono::Duration::minutes(17);
        s.apply(&ok);
        assert!(
            replacement_open(&s, "agent:h/s/dv-7"),
            "the late ok replaces"
        );
    }

    #[test]
    fn a_replacement_is_accepted_on_the_incarnation_that_named_it() {
        let old = "agent:h/s/dv-7";
        let mut s = State::default();
        for e in spawned_old(old) {
            s.apply(&e);
        }
        let mut replacement = req(None);
        replacement.agent = "agent:h/s/dv-7-2".into();
        replacement.name = "dv-7-2".into();
        replacement.replaces = Some(old.into());
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(replacement))).into_event();
        s.apply(&asked);
        // A legacy `replaces` names the agent id. A newer incarnation of it must not make the
        // host read the open request as another incarnation's or as inert.
        let mut newer = req(None);
        newer.agent = old.into();
        newer.name = "dv-7".into();
        s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(newer))).into_event());
        assert!(accepted_replacement(&s, &asked.id, &s.spawns[&asked.id]));
    }

    #[test]
    fn replacement_open_reads_the_spawn_phase_not_the_answer_fields() {
        let mut s = State::default();
        for e in spawned_old("agent:h/s/dv-7") {
            s.apply(&e);
        }
        let mut r = req(None);
        r.agent = "agent:h/s/dv-7-2".into();
        r.replaces = Some("agent:h/s/dv-7".into());
        let ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        s.apply(&ev);
        assert!(
            replacement_open(&s, "agent:h/s/dv-7"),
            "requested is in flight"
        );
        let mut started = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnStarted(crate::event::SpawnStarted {
                agent: "agent:h/s/dv-7-2".into(),
                run: "run1".into(),
            }),
        );
        started.re = Some(ev.id.clone());
        s.apply(&started.into_event());
        assert!(
            replacement_open(&s, "agent:h/s/dv-7"),
            "running is in flight"
        );
        let answer = |ok: bool, error: Option<&str>| {
            Envelope::new(
                host_actor(),
                "p",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: "agent:h/s/dv-7-2".into(),
                    ok,
                    pane: None,
                    worktree: None,
                    error: error.map(str::to_string),
                    model: None,
                }),
            )
            .re(&ev.id)
            .into_event()
        };
        s.apply(&answer(false, Some("x")));
        assert!(
            !replacement_open(&s, "agent:h/s/dv-7"),
            "failed is terminal"
        );
        s.apply(&answer(true, None));
        assert!(
            replacement_open(&s, "agent:h/s/dv-7"),
            "the up correction is a successful replacement"
        );
    }

    #[test]
    fn an_error_message_keeps_only_its_tail() {
        let big = "x".repeat(5000);
        assert_eq!(tail(&big).len(), 4096);
        let uni = format!("{}é", "x".repeat(4095));
        let t = tail(&uni);
        assert_eq!(t.len(), 4096);
        assert!(t.ends_with('é'));
    }

    #[tokio::test]
    async fn flag_like_wire_fields_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, stub) = run(dir.path(), &[]).await;
        let mut r = req(None);
        r.branch = "--delete".into();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        // a syntactically bad ref is refused before herdr sees it
        let mut r = req(None);
        r.branch = "bad..ref".into();
        execute(
            &host,
            "req2",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        let res: Vec<_> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::SpawnResult(r)) => Some(r.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(res.len(), 2);
        assert!(res.iter().all(|r| !r.ok), "{res:?}");
    }

    #[tokio::test]
    async fn a_branch_holding_work_is_never_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        for args in [
            vec!["checkout", "-b", "dv-7"],
            vec![
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "--allow-empty",
                "-m",
                "work",
            ],
            vec!["checkout", "main"],
        ] {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(&args)
                .status()
                .unwrap();
            assert!(st.success());
        }
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![err("branch dv-7 already exists")])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let r = result(&host).unwrap();
        assert!(!r.ok, "{r:?}");
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["rev-parse", "--verify", "-q", "refs/heads/dv-7"])
            .status()
            .unwrap();
        assert!(st.success(), "the branch with unpushed commits survived");
    }

    #[tokio::test]
    async fn the_host_takes_kind_args_and_env_from_its_own_fleet_toml() {
        let _typed = crate::program::start::TypedOnly::here();
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let mut r = req(None);
        r.profile = "sonnet".into();
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert_eq!(
            stub.calls(),
            ordered(&[
                "worktree.create",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "agent.start",
                "pane.process_info",
                "agent.wait",
                // A claude screen is read before the brief too (#487).
                "pane.read",
                "pane.process_info",
                "agent.prompt",
                "pane.read"
            ])
        );
        let got = stub.calls.lock().unwrap().clone();
        let texts: Vec<String> = got
            .iter()
            .filter(|(m, _)| m == "pane.send_input")
            .map(|(_, p)| p["text"].as_str().unwrap().to_string())
            .filter(|line| !line.starts_with("command printf "))
            .collect();
        assert!(
            texts[0].starts_with("unset SCRUB_ME && command printf "),
            "{}",
            texts[0]
        );
        assert_eq!(
            texts[0].matches("${SCRUB_ME+/0}").count(),
            2,
            "{}",
            texts[0]
        );
        // texts[1] is the env export carrying AGENT_FLEET_PROJECT (#456); the scratch line
        // follows it.
        let tmpdir = texts
            .iter()
            .find(|l| l.contains("TMPDIR="))
            .expect("the TMPDIR export line");
        for v in ["TMPDIR", "TMP", "TEMP"] {
            assert!(
                tmpdir.contains(&format!("{v}='"))
                    && tmpdir.contains(&format!(
                        "{}/s/s-7'",
                        crate::tmpdir::base().unwrap().display()
                    ))
                    && !tmpdir.contains(wt.to_str().unwrap()),
                "{tmpdir}"
            );
        }
        let start = got
            .iter()
            .find(|(m, _)| m == "agent.start")
            .unwrap()
            .1
            .clone();
        assert_eq!(start["kind"], "claude");
        let args = start["args"].as_array().unwrap();
        assert_eq!(
            args[..4],
            ["--model", "sonnet", "--setting-sources", "project,local"]
        );
        assert!(
            !args.contains(&json!("--no-chrome")),
            "a profile with `browser` keeps claude's browser tools"
        );
        let prompt = &got.iter().find(|(m, _)| m == "agent.prompt").unwrap().1;
        assert!(
            !prompt["text"].as_str().unwrap().contains(BROWSER_OFF_NOTE),
            "{prompt}"
        );
        let text = got
            .iter()
            .filter(|(m, _)| m == "pane.send_input")
            .map(|(_, p)| p["text"].as_str().unwrap())
            .find(|line| line.starts_with("unset "))
            .unwrap();
        assert!(
            text.starts_with("unset SCRUB_ME && command printf "),
            "{text}"
        );
        assert!(result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn a_spawn_reads_a_key_file_in_the_pane_and_refuses_one_that_is_not_there() {
        use std::os::unix::fs::PermissionsExt as _;
        for there in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let key = dir.path().join("key");
            if there {
                std::fs::write(&key, "invented-key\n").unwrap();
                std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            let fleet = HOST_CFG.replace(
                "unset_env = [\"SCRUB_ME\"]",
                &format!(
                    "unset_env = [\"SCRUB_ME\"]\nenv_file = {{ API_KEY = {:?} }}",
                    key.to_str().unwrap()
                ),
            );
            std::fs::write(co.join(".agent-fleet/fleet.toml"), fleet).unwrap();
            let wt = co.join("wt");
            std::fs::create_dir(&wt).unwrap();
            let (host, stub) = run(
                dir.path(),
                &[("worktree.create", vec![created(wt.to_str().unwrap())])],
            )
            .await;
            let mut r = req(None);
            r.profile = "sonnet".into();
            r.name = "s-7".into();
            r.agent = "agent:h/s/s-7".into();
            execute(
                &host,
                "req1",
                &spawn_of(r),
                &State::default(),
                busy(&host),
                &mut Default::default(),
            )
            .await;
            let calls = format!("{:?}", stub.calls.lock().unwrap());
            assert!(!calls.contains("invented-key"), "{calls}");
            let got = result(&host).unwrap();
            if there {
                assert!(got.ok, "{:?}", got.error);
                let read = calls
                    .find("API_KEY=\\\"$(/bin/cat ")
                    .expect("the key file line");
                assert!(read < calls.find("agent.start").unwrap(), "{calls}");
            } else {
                let error = got.error.unwrap_or_default();
                assert!(error.contains("env_file API_KEY"), "{error}");
                assert!(!stub.calls().contains(&"worktree.create".to_string()));
            }
        }
    }

    #[tokio::test]
    async fn a_spawn_exports_the_profiles_env_before_the_agent_starts() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let fleet = HOST_CFG.replace(
            "unset_env = [\"SCRUB_ME\"]",
            "unset_env = [\"SCRUB_ME\"]\nenv = { CLAUDE_CONFIG_DIR = \"~/claude-work\", GREETING = \"two words\" }",
        );
        std::fs::write(co.join(".agent-fleet/fleet.toml"), fleet).unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let mut r = req(None);
        r.profile = "sonnet".into();
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let lines: Vec<String> = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "pane.send_input")
            .map(|(_, p)| p["text"].as_str().unwrap().to_string())
            .collect();
        let export = lines
            .iter()
            .find(|l| l.starts_with("export ") && l.contains("CLAUDE_CONFIG_DIR="))
            .unwrap();
        let home = crate::tmpdir::base().unwrap();
        assert!(
            export.contains(&format!(
                "CLAUDE_CONFIG_DIR={}",
                crate::cmdline::sh_quote(&home.join("claude-work").to_string_lossy())
            )),
            "{export}"
        );
        assert!(export.contains("GREETING='two words'"), "{export}");
        let env = [
            ("CLAUDE_CONFIG_DIR".to_string(), "~/claude-work".to_string()),
            ("GREETING".to_string(), "two words".to_string()),
        ]
        .into_iter()
        .collect();
        let guard = env_arithmetic_guard(&env, &home);
        assert!(export.contains(&guard), "{export}");
        for var in ["CLAUDE_CONFIG_DIR", "GREETING"] {
            assert_eq!(
                export.matches(&format!("/usr/bin/printenv {var}")).count(),
                2,
                "{export}"
            );
        }
        let pos = |prefix: &str| {
            lines
                .iter()
                .position(|l| l.starts_with(prefix))
                .unwrap_or(usize::MAX)
        };
        assert!(
            pos("unset SCRUB_ME") < pos("export AGENT_FLEET_PROJECT=")
                && pos("export AGENT_FLEET_PROJECT=") < pos("mkdir -p "),
            "{lines:?}"
        );
        // #2216: the pane is put ahead of the fleet before the program starts, and a claude is
        // told what to run before each command.
        if let Some(score) = crate::platform::FACTS.oom_score {
            let calls = stub.calls.lock().unwrap().clone();
            let at = calls
                .iter()
                .position(|(_, p)| p["text"].as_str().is_some_and(|t| t.contains(score)))
                .expect("the out-of-memory line");
            let line = calls[at].1["text"].as_str().unwrap();
            assert!(line.contains("export CLAUDE_ENV_FILE="), "{line}");
            let start = calls.iter().position(|(m, _)| m == "agent.start");
            assert!(Some(at) < start, "{calls:?}");
        }
        assert!(result(&host).unwrap().ok);
    }

    /// Every file below `dir` but the checkout, which is where the made-up keys were written.
    fn files_below(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() && e.file_name() != "co" => files_below(&e.path(), out),
                Ok(t) if t.is_file() => out.push(e.path()),
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn a_spawn_records_the_fleets_part_and_no_key_of_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let fleet = HOST_CFG.replace(
            r#"args = ["--model", "sonnet"]"#,
            r#"args = ["--model", "sonnet", "--settings", '{"env":{"K":"sk-made-up-args"}}']
env = { API_KEY = "sk-made-up-env" }"#,
        );
        std::fs::write(co.join(".agent-fleet/fleet.toml"), fleet).unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let mut r = req(None);
        r.profile = "sonnet".into();
        r.name = "s-8".into();
        r.agent = "agent:h/s/s-8".into();
        execute(
            &host,
            "req1",
            &spawn_of(r.clone()),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        // Read by the hub, not written yet (#3258), also where the start named a model.
        let sent = serde_json::to_value(result(&host).unwrap()).unwrap();
        assert!(sent.get("model").is_none(), "{sent}");

        let crate::starts::Read::Found(got) = crate::starts::read(dir.path(), &r.agent) else {
            panic!("no record");
        };
        let scratch = crate::tmpdir::dir(&r.agent).unwrap();
        assert_eq!(got.kind, "claude");
        assert_eq!(got.model.as_deref(), Some("sonnet"));
        assert_eq!(got.folder, crate::scan::real(wt.to_str().unwrap()));
        assert_eq!(got.scratch.as_deref(), Some(scratch.as_path()));
        assert_eq!(got.mux, "herdr");
        assert_eq!(got.origin, crate::starts::Origin::Fleet);
        assert_eq!(
            got.source,
            crate::starts::Source::Profile {
                profile: "sonnet".into(),
                repo: "o/r".into()
            }
        );
        let args = got.args.unwrap();
        // What was started is the profile's arguments and then the recorded ones.
        let launched: Vec<String> = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == "agent.start")
            .map(|(_, p)| serde_json::from_value(p["args"].clone()).unwrap())
            .unwrap();
        assert!(!args.is_empty());
        // The line that names the brief is given to the start and left out of the record.
        let (launched, line) = launched.split_at(launched.len() - 2);
        assert_eq!(line[0], "--");
        assert!(
            line[1].contains(crate::program::start::BRIEF_MARK),
            "{line:?}"
        );
        assert_eq!(launched[4..], args);
        // Read back from the running arguments, as for an agent already up.
        let own = crate::starts::Own {
            dirs: vec![scratch.clone()],
            data: dir.path().to_path_buf(),
        };
        let (again, _, lost) =
            crate::starts::from_running("claude", launched, &launched[..4], &own);
        assert_eq!((again, lost), (args, Vec::new()));
        assert_eq!(got.env["TMPDIR"], scratch.to_string_lossy());
        assert_eq!(got.env["AGENT_FLEET_PROJECT"], "r");
        assert!(!got.env.contains_key("API_KEY"));

        let mut files = Vec::new();
        files_below(dir.path(), &mut files);
        files_below(&crate::tmpdir::base().unwrap(), &mut files);
        assert!(!files.is_empty());
        for f in files {
            let text = String::from_utf8_lossy(&std::fs::read(&f).unwrap()).into_owned();
            assert!(!text.contains("sk-made-up"), "{}", f.display());
        }
    }

    #[tokio::test]
    async fn a_failed_spawn_leaves_no_record() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.start", vec![err("agent_broken")]),
            ],
        )
        .await;
        let mut r = req(None);
        r.profile = "sonnet".into();
        execute(
            &host,
            "req1",
            &spawn_of(r.clone()),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(stub.calls().contains(&"agent.start".to_string()));
        assert!(!result(&host).unwrap().ok);
        assert_eq!(
            crate::starts::read(dir.path(), &r.agent),
            crate::starts::Read::Missing
        );
    }

    #[tokio::test]
    async fn an_unconfirmed_profile_env_export_never_starts_the_agent() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let fleet = HOST_CFG.replace(
            "unset_env = [\"SCRUB_ME\"]",
            "unset_env = [\"SCRUB_ME\"]\nenv = { CLAUDE_CONFIG_DIR = \"~/claude-work\" }",
        );
        std::fs::write(co.join(".agent-fleet/fleet.toml"), fleet).unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                (
                    "pane.wait_for_output",
                    // The probe, its proof and the scrub; then each export times out and the
                    // proof before its retry comes.
                    [
                        true, true, true, false, true, false, true, false, true, false, true, false,
                    ]
                    .map(|ok| {
                        if ok {
                            json!({"result": {}})
                        } else {
                            err("timeout")
                        }
                    })
                    .to_vec(),
                ),
            ],
        )
        .await;
        let mut r = req(None);
        r.profile = "sonnet".into();
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let got = stub.calls.lock().unwrap().clone();
        let exports = got
            .iter()
            .filter(|(m, p)| {
                m == "pane.send_input"
                    && p["text"]
                        .as_str()
                        .unwrap_or_default()
                        .starts_with("export ")
                    && p["text"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("CLAUDE_CONFIG_DIR=")
            })
            .count();
        assert_eq!(exports, 5, "{got:?}");
        assert!(!stub.calls().contains(&"agent.start".to_string()));
        let result = result(&host).unwrap();
        assert!(!result.ok);
        assert!(
            result
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("env export"),
            "{result:?}"
        );
    }

    /// #456: the pane's `agent-fleet` defaults to the repository's project, so an agent's
    /// bare `task add <issue>` lands next to the task its spawn already opened instead of
    /// splitting the issue into a second task under `default`.
    #[tokio::test]
    async fn a_spawn_exports_the_repos_project_unless_the_profile_sets_one() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let lines: Vec<String> = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "pane.send_input")
            .map(|(_, p)| p["text"].as_str().unwrap_or_default().to_string())
            .collect();
        let export = lines
            .iter()
            .find(|l| l.starts_with("export "))
            .unwrap_or_else(|| panic!("an export line ran: {lines:?}"));
        assert!(
            export.contains("AGENT_FLEET_PROJECT=r"),
            "repo o/r's project: {export}"
        );
        assert!(result(&host).unwrap().ok);

        // A profile that sets its own project keeps it.
        let dir2 = tempfile::tempdir().unwrap();
        let co2 = checkout(dir2.path());
        let fleet = HOST_CFG.replace(
            "unset_env = [\"SCRUB_ME\"]",
            "unset_env = [\"SCRUB_ME\"]\nenv = { AGENT_FLEET_PROJECT = \"mine\" }",
        );
        std::fs::write(co2.join(".agent-fleet/fleet.toml"), fleet).unwrap();
        let wt2 = co2.join("wt");
        std::fs::create_dir(&wt2).unwrap();
        let (host2, stub2) = run(
            dir2.path(),
            &[("worktree.create", vec![created(wt2.to_str().unwrap())])],
        )
        .await;
        let mut r2 = req(None);
        r2.profile = "sonnet".into();
        r2.name = "s-7".into();
        r2.agent = "agent:h/s/s-7".into();
        execute(
            &host2,
            "req1",
            &spawn_of(r2),
            &State::default(),
            busy(&host2),
            &mut Default::default(),
        )
        .await;
        let lines2: Vec<String> = stub2
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "pane.send_input")
            .map(|(_, p)| p["text"].as_str().unwrap_or_default().to_string())
            .collect();
        let export2 = lines2
            .iter()
            .find(|l| l.starts_with("export "))
            .unwrap_or_else(|| panic!("an export line ran: {lines2:?}"));
        assert!(
            export2.contains("AGENT_FLEET_PROJECT=mine")
                && !export2.contains("AGENT_FLEET_PROJECT=r"),
            "the profile's own project wins: {export2}"
        );
    }

    // ---------- the stall report ----------

    /// An `agent.signal` folded straight into the state, as the hook's write would fold.
    pub(crate) fn signal(s: &mut State, id: &str, sig: &str, detail: Option<&str>) {
        s.episodes.insert(
            id.into(),
            crate::state::signalled(sig, detail, "claude", Utc::now()).unwrap(),
        );
    }

    /// An idle-20m agent that worked 40m ago, with `lead` optional.
    pub(crate) fn stalled_state(lead: Option<&str>) -> State {
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/a".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: Some("w:1".into()),
                state: AgentState::Idle,
                since: Utc::now() - chrono::Duration::minutes(20),
                worked: Some(Utc::now() - chrono::Duration::minutes(40)),
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        // The push needs the cause already recorded on an earlier pass.
        let classified_at = Utc::now() - chrono::Duration::minutes(15);
        s.episodes.insert(
            "agent:h/s/a".into(),
            crate::state::recorded(
                crate::event::StuckCause::Waiting,
                "idle",
                None,
                classified_at,
            ),
        );
        s.stalls.insert(
            "agent:h/s/a".into(),
            crate::stall::Ladder::Classified {
                session: String::new(),
                cause: crate::event::StuckCause::Waiting,
                since: classified_at,
            },
        );
        if let Some(l) = lead {
            s.roles.insert(
                "agent:h/s/a".into(),
                crate::state::Role {
                    level: Level::Implementer,
                    lead: Some(l.into()),
                    domain: None,
                    by: "agent:h/s/x".into(),
                    since: Utc::now(),
                },
            );
            // The lead's own chain reaches the root: the agent is in the fleet tree.
            for (id, level, lead) in [
                (l, Level::DomainLead, Some("agent:h/s/root")),
                ("agent:h/s/root", Level::RootCoordinator, None),
            ] {
                s.roles.insert(
                    id.into(),
                    crate::state::Role {
                        level,
                        lead: lead.map(Into::into),
                        domain: None,
                        by: "agent:h/s/x".into(),
                        since: Utc::now(),
                    },
                );
            }
        }
        s
    }

    /// #466: a spawned root coordinator's claude session is named `coordinator`; an implementer's
    /// is not, nor one whose profile names it already, nor another program's.
    #[tokio::test]
    async fn a_spawned_root_coordinator_is_named_coordinator() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let toml_path = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml_path).unwrap();
        std::fs::write(
            &toml_path,
            format!("{body}\n[profiles.cl]\nkind = \"claude\"\nbrowser = true\nprefix = \"cl-\"\n"),
        )
        .unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let mut r = req(None);
        r.profile = "cl".into();
        r.name = "coordinator".into();
        r.agent = "agent:h/s/coordinator".into();
        r.level = Some(Level::RootCoordinator);
        execute(
            &host,
            "req1",
            &spawn_of(r),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        let start = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == "agent.start")
            .unwrap()
            .1
            .clone();
        let args: Vec<String> = serde_json::from_value(start["args"].clone()).unwrap();
        assert!(
            args.windows(2).any(|w| w == ["--name", "coordinator"]),
            "{args:?}"
        );
        crate::program::codex_stand_in(None);
        let more = |kind: &str, level, args: &[String]| {
            let at = crate::program::start::At {
                tree: "/w/a",
                real: "/".into(),
                home: None,
                level,
                scratch: None,
                args,
                given: true,
            };
            Program::of(kind).unwrap().start.args.unwrap()(&at).unwrap()
        };
        let root = Some(Level::RootCoordinator);
        assert_eq!(more("claude", root, &[]), ["--name", "coordinator"]);
        assert!(more("claude", Some(Level::Implementer), &[]).is_empty());
        assert!(more("claude", None, &[]).is_empty());
        assert!(!more("codex", root, &[]).contains(&"--name".to_string()));
        // A profile that names the session already, in any of claude's spellings.
        for named in [
            vec!["-n".to_string(), "c".to_string()],
            vec!["--name".to_string(), "c".to_string()],
            vec!["--name=c".to_string()],
        ] {
            assert!(more("claude", root, &named).is_empty(), "{named:?}");
        }
    }

    pub(crate) fn msgs(host: &Host) -> Vec<crate::event::MsgSent> {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) => Some(m.clone()),
                _ => None,
            })
            .collect()
    }

    /// #2894: an agy in a person's own checkout has no guard hook; at the widest level it asks
    /// nothing either.
    #[tokio::test]
    async fn an_agy_with_no_question_and_no_guard_is_said_once() {
        for (own_checkout, asks_nothing, said) in [
            (true, true, 1),
            (true, false, 0),
            (false, true, 0),
            (false, false, 0),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (host, _stub) = run(dir.path(), &[]).await;
            let mut s = stalled_state(None);
            s.agents.get_mut("agent:h/s/a").unwrap().kind = Some("agy".into());
            let folder = dir.path().join("tree");
            std::fs::create_dir(&folder).unwrap();
            if own_checkout {
                std::fs::create_dir(folder.join(".git")).unwrap();
            } else {
                std::fs::write(folder.join(".git"), "gitdir: /x\n").unwrap();
            }
            let record = crate::starts::Record {
                agent: "agent:h/s/a".into(),
                kind: "agy".into(),
                folder: folder.to_string_lossy().into_owned(),
                asks_nothing,
                ..Default::default()
            };
            crate::starts::save(&host.cfg.data_dir, &record);
            let signals = || {
                let all = host.replica.lock().unwrap().all().unwrap();
                all.iter()
                    .filter(|e| matches!(&e.body, Body::Known(Known::AgentSignal(x)) if x.signal == "unguarded"))
                    .count()
            };
            let tells = || {
                let all = msgs(&host).into_iter();
                all.filter(|m| m.text.contains("no guard"))
                    .collect::<Vec<_>>()
            };
            let mut logs = crate::stuck::AgyLogs::default();
            for _ in 0..2 {
                crate::stuck::agy_logs(&host, &s, &mut logs).await;
            }
            let case = format!("own checkout {own_checkout}, asks nothing {asks_nothing}");
            assert_eq!((signals(), tells().len()), (said, said), "{case}");
            if let [m] = &tells()[..] {
                assert_eq!(m.kind, "INFO");
                assert!(m.text.contains("worktree") && m.text.contains("lower level"));
            }
            // A host that starts again finds it said in the log.
            let life = s.agents["agent:h/s/a"].life.clone();
            let asks = s.permission_asks.entry("agent:h/s/a".into()).or_default();
            (asks.life, asks.unguarded) = (life, true);
            let mut logs = crate::stuck::AgyLogs::default();
            crate::stuck::agy_logs(&host, &s, &mut logs).await;
            assert_eq!(tells().len(), said, "{case}");
        }
    }

    /// #2985: a start's record may be written after the host first looks at the agent.
    #[tokio::test]
    async fn an_agy_whose_record_comes_later_is_said_once_too() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = stalled_state(None);
        s.agents.get_mut("agent:h/s/a").unwrap().kind = Some("agy".into());
        let folder = dir.path().join("tree");
        std::fs::create_dir_all(folder.join(".git")).unwrap();
        let tells = || {
            let all = msgs(&host).into_iter();
            all.filter(|m| m.text.contains("no guard")).count()
        };
        let mut logs = crate::stuck::AgyLogs::default();
        crate::stuck::agy_logs(&host, &s, &mut logs).await;
        assert_eq!(tells(), 0, "no record yet");
        let record = crate::starts::Record {
            agent: "agent:h/s/a".into(),
            kind: "agy".into(),
            folder: folder.to_string_lossy().into_owned(),
            asks_nothing: true,
            ..Default::default()
        };
        crate::starts::save(&host.cfg.data_dir, &record);
        for pass in ["second", "third"] {
            crate::stuck::agy_logs(&host, &s, &mut logs).await;
            assert_eq!(tells(), 1, "{pass} pass");
        }
    }

    #[tokio::test]
    async fn an_agy_quota_log_line_becomes_one_signal() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = stalled_state(None);
        s.agents.get_mut("agent:h/s/a").unwrap().kind = Some("agy".into());
        let path = crate::host::log_path(dir.path(), "agy", "a");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let stamp = chrono::Local::now().format("%m%d %H:%M:%S");
        let line = format!(
            "E{stamp}.123456 99 errorreport.go:282] agent executor error: RESOURCE_EXHAUSTED (code 429): Individual quota reached. Resets in 4h2m29s.\n"
        );
        std::fs::write(&path, &line).unwrap();
        let mut logs = crate::stuck::AgyLogs::default();
        crate::stuck::agy_logs(&host, &s, &mut logs).await;
        let signals = || {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::AgentSignal(sig)) if sig.signal == "quota"))
                .count()
        };
        assert_eq!(signals(), 1, "the line is the program's quota signal");
        let quota_rows = || {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::AgentQuota(q)) if q.kind == "agy" => Some(q.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let rows = quota_rows();
        assert_eq!(rows.len(), 1, "the line spends the account row at once");
        let five_h = rows[0]
            .windows
            .iter()
            .find(|w| w.name == "gemini 5h")
            .unwrap();
        assert_eq!(five_h.used_pct, 100.0);
        assert!(
            five_h
                .resets_at
                .is_some_and(|r| r > Utc::now() + chrono::Duration::hours(3)),
            "the reset the line names is kept: {rows:?}"
        );
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{line}").unwrap();
        crate::stuck::agy_logs(&host, &s, &mut logs).await;
        assert_eq!(
            signals(),
            1,
            "retries in the same outage do not spam the log"
        );
        assert_eq!(quota_rows().len(), 1, "nor duplicate the account row");

        // An old line whose named reset has already passed stays dead even when a restart
        // makes the scanner read the file from byte zero again.
        let mut s2 = stalled_state(None);
        let b = s2.agents.get("agent:h/s/a").unwrap().clone();
        s2.agents.insert("agent:h/s/b".into(), b);
        s2.agents.get_mut("agent:h/s/b").unwrap().kind = Some("agy".into());
        s2.agents.remove("agent:h/s/a");
        let old = chrono::Local::now() - chrono::Duration::hours(2);
        let path = crate::host::log_path(dir.path(), "agy", "b");
        std::fs::write(
            &path,
            format!(
                "E{}.123456 99 x] RESOURCE_EXHAUSTED: Individual quota reached. Resets in 30m.\n",
                old.format("%m%d %H:%M:%S")
            ),
        )
        .unwrap();
        let mut logs = crate::stuck::AgyLogs::default();
        crate::stuck::agy_logs(&host, &s2, &mut logs).await;
        assert_eq!(signals(), 1, "an expired reset is not a live quota signal");

        // Age alone does not kill a reread line: a host restart hours later still needs the
        // handoff while the reset the line names remains ahead.
        let mut s3 = stalled_state(None);
        let c = s3.agents.get("agent:h/s/a").unwrap().clone();
        s3.agents.insert("agent:h/s/c".into(), c);
        s3.agents.get_mut("agent:h/s/c").unwrap().kind = Some("agy".into());
        s3.agents.remove("agent:h/s/a");
        let old = chrono::Local::now() - chrono::Duration::hours(3);
        let path = crate::host::log_path(dir.path(), "agy", "c");
        std::fs::write(
            &path,
            format!(
                "E{}.123456 99 x] RESOURCE_EXHAUSTED: Individual quota reached. Resets in 4h.\n",
                old.format("%m%d %H:%M:%S")
            ),
        )
        .unwrap();
        let mut logs = crate::stuck::AgyLogs::default();
        crate::stuck::agy_logs(&host, &s3, &mut logs).await;
        assert_eq!(signals(), 2, "a live reset survives a late reread");

        // A partial final line is not evidence yet: its reset duration may still be on the way.
        let mut s4 = stalled_state(None);
        let d = s4.agents.get("agent:h/s/a").unwrap().clone();
        s4.agents.insert("agent:h/s/d".into(), d);
        s4.agents.get_mut("agent:h/s/d").unwrap().kind = Some("agy".into());
        s4.agents.remove("agent:h/s/a");
        let path = crate::host::log_path(dir.path(), "agy", "d");
        let start = format!(
            "E{}.123456 99 x] RESOURCE_EXHAUSTED: Individual quota reached. Resets in 4h",
            chrono::Local::now().format("%m%d %H:%M:%S")
        );
        std::fs::write(&path, &start).unwrap();
        let mut logs = crate::stuck::AgyLogs::default();
        crate::stuck::agy_logs(&host, &s4, &mut logs).await;
        assert_eq!(signals(), 2, "an unterminated line waits for its end");
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "2m29s.").unwrap();
        crate::stuck::agy_logs(&host, &s4, &mut logs).await;
        assert_eq!(signals(), 3, "the completed line is read whole");

        // A truncated file is written again from byte zero; clamping the old offset to its
        // shorter end would skip exactly the new lines.
        let mut s5 = stalled_state(None);
        let e = s5.agents.get("agent:h/s/a").unwrap().clone();
        s5.agents.insert("agent:h/s/e".into(), e);
        s5.agents.get_mut("agent:h/s/e").unwrap().kind = Some("agy".into());
        s5.agents.remove("agent:h/s/a");
        let path = crate::host::log_path(dir.path(), "agy", "e");
        std::fs::write(&path, format!("{}\n", "x".repeat(400))).unwrap();
        crate::stuck::agy_logs(&host, &s5, &mut logs).await;
        assert_eq!(signals(), 3, "the filler line is only consumed");
        let stamp = chrono::Local::now().format("%m%d %H:%M:%S");
        std::fs::write(
            &path,
            format!(
                "E{stamp}.123456 99 x] RESOURCE_EXHAUSTED: Individual quota reached. Resets in 4h.\n"
            ),
        )
        .unwrap();
        crate::stuck::agy_logs(&host, &s5, &mut logs).await;
        assert_eq!(signals(), 4, "the short truncated file is reread from zero");
    }

    /// A codex agent that worked, which herdr calls `done`, on `screen`; no signal recorded.
    async fn done_codex(screen: &str) -> (Arc<Host>, Option<(crate::stuck::Cause, String)>) {
        done_agent(
            "codex",
            true,
            screen,
            Utc::now() - chrono::Duration::minutes(1),
        )
        .await
    }

    /// A `kind` agent herdr calls `done`, on `screen`, with a far-reset `on_quota` fallback.
    async fn done_agent(
        kind: &str,
        worked: bool,
        screen: &str,
        stopped: DateTime<Utc>,
    ) -> (Arc<Host>, Option<(crate::stuck::Cause, String)>) {
        let (host, got, _) = agent_at(
            kind,
            AgentState::Done,
            worked,
            screen,
            stopped,
            &At::default(),
        )
        .await;
        (host, got)
    }

    /// What `agent_at` sets beside the screen: no `on_quota` fallback, a `quota` signal detail,
    /// an adopted agent.
    #[derive(Default)]
    struct At {
        no_fallback: bool,
        quota_signal: Option<&'static str>,
        adopted: bool,
    }

    /// As `done_agent`, in herdr state `state`, checked twice with the same episodes; also the
    /// herdr calls made.
    async fn agent_at(
        kind: &str,
        state: AgentState,
        worked: bool,
        screen: &str,
        stopped: DateTime<Utc>,
        at: &At,
    ) -> (
        Arc<Host>,
        Option<(crate::stuck::Cause, String)>,
        Vec<String>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            format!("session = \"s\"\nbrief = \"b.md\"\n[profiles.cx]\nkind = \"{kind}\"\n{}prefix = \"cx-\"\n[profiles.cl]\nkind = \"claude\"\nprefix = \"cl-\"\n[[rules]]\nprofile = \"cx\"\n", if at.no_fallback { "" } else { "on_quota = \"cl\"\n" }),
        )
        .unwrap();
        std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
        let read = pane_read(screen);
        let (host, stub) = run_act(dir.path(), &[("agent.read", vec![read.clone(), read])]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.episodes.clear();
        {
            let a = s.agents.get_mut("agent:h/s/a").unwrap();
            a.kind = Some(kind.into());
            a.state = state;
            a.since = stopped;
            if !worked {
                a.worked = None;
            }
        }
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        r.profile = "cx".into();
        r.issue = None;
        r.worktree = Some(co.to_string_lossy().into_owned()); // live: a gone tree is refused (#779)
        s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
        for sp in s.spawns.values_mut() {
            sp.adopted = at.adopted;
        }
        if let Some(d) = at.quota_signal {
            s.apply(
                &Envelope::new(
                    actor(),
                    "p",
                    Known::AgentSignal(AgentSignal {
                        agent: "agent:h/s/a".into(),
                        program: kind.into(),
                        signal: "quota".into(),
                        detail: Some(d.into()),
                    }),
                )
                .into_event(),
            );
        }
        let a = s.agents["agent:h/s/a"].clone();
        let mut eps = Default::default();
        let mut got = None;
        for _ in 0..2 {
            got =
                crate::stuck::check(&host, &s, &[], &mut eps, "agent:h/s/a", &a, Utc::now()).await;
        }
        (host, got, stub.calls())
    }

    pub(crate) fn codex_pane(above: &str) -> String {
        format!(
            "› TASK 7: go\n\n\n{above}\n\n\n› Ask Codex to do anything\n\n  gpt medium · ~/w/x-1 · Ready · 5h 0% left\n  ← for agents · ? for shortcuts\n"
        )
    }

    #[tokio::test]
    async fn a_worked_codex_herdr_calls_done_at_its_usage_limit_is_on_quota() {
        // #381: herdr calls codex `done` when its turn ends, at its usage-limit notice too.
        let reset = chrono::Local::now() + chrono::Duration::hours(3);
        let screen = codex_notice(reset);
        // Worked or not: a fresh codex can open on the notice too.
        for worked in [true, false] {
            let (host, got) = done_agent(
                "codex",
                worked,
                &screen,
                Utc::now() - chrono::Duration::minutes(1),
            )
            .await;
            let (cause, _) = got.expect("a stuck record");
            assert_eq!(cause.kind, StuckCause::Quota, "worked {worked}");
            let until = cause.until.expect("the notice's reset");
            // The parser reads the clock time at today's offset: a DST change within 3h moves it.
            if reset.offset() == chrono::Local::now().offset() {
                assert!(
                    (until - reset.with_timezone(&Utc)).num_minutes().abs() <= 1,
                    "{until} vs {reset}"
                );
            }
            assert_eq!(
                handoffs_to_cl(&host),
                1,
                "a far reset hands off to the fallback"
            );
            assert!(quota_tells(&host).is_empty());
        }
    }

    fn handoffs_to_cl(host: &Host) -> usize {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter(
                |e| matches!(&e.body, Body::Known(Known::SpawnRequested(sp)) if sp.profile == "cl"),
            )
            .count()
    }

    fn quota_tells(host: &Host) -> Vec<MsgSent> {
        msgs(host)
            .into_iter()
            .filter(|m| m.kind == "QUOTA")
            .collect()
    }

    fn codex_notice(reset: chrono::DateTime<chrono::Local>) -> String {
        codex_pane(&format!(
            "■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at {}.",
            reset.format("%-I:%M %p")
        ))
    }

    /// codex 0.172's pre-limit model-switch picker (#385); wording from the binary's strings.
    pub(crate) const SWITCH_PICKER: &str = "\n  Approaching rate limits\n  Switch to gpt-5.4-mini for lower credit usage?\n\n› 1. Switch to gpt-5.4-mini   Uses fewer credits for upcoming turns\n  2. Keep current model\n  3. Keep current model (never show again)   Hide future rate limit reminders about switching models\n\n  Press enter to confirm or esc to go back\n";

    #[tokio::test]
    async fn a_switch_picker_spawn_fails_without_a_key() {
        let (calls, r) = codex_spawn(&[("pane.read", vec![pane_read(SWITCH_PICKER)])]).await;
        assert!(!r.ok);
        let e = r.error.unwrap();
        assert!(e.starts_with(SWITCH_PICKER_CAUSE), "{e}");
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!calls.contains(&"agent.prompt"), "{calls:?}");
        assert!(!calls.contains(&"agent.send_keys"), "{calls:?}");
    }

    #[tokio::test]
    async fn a_codex_at_the_switch_picker_is_on_quota_and_handed_off() {
        // herdr may call it idle, blocked or done; it shows on a fresh agent and mid-run.
        for state in [AgentState::Idle, AgentState::Blocked, AgentState::Done] {
            for worked in [true, false] {
                let (host, got, calls) = agent_at(
                    "codex",
                    state,
                    worked,
                    SWITCH_PICKER,
                    Utc::now() - chrono::Duration::minutes(1),
                    &At::default(),
                )
                .await;
                let why = format!("{state:?}, worked {worked}");
                let (cause, _) = got.expect("a stuck record");
                assert_eq!(cause.kind, StuckCause::Quota, "{why}");
                assert_eq!(cause.detail, SWITCH_PICKER_CAUSE, "{why}");
                // At once, without the stall grace.
                assert_eq!(handoffs_to_cl(&host), 1, "{why}");
                // Nothing is typed into the picker: no message to the agent itself, no key.
                assert!(!msgs(&host).iter().any(|m| m.to == "agent:h/s/a"), "{why}");
                assert_eq!(calls, ["agent.read", "agent.read"], "{why}");
            }
        }
    }

    /// #1382: a handoff would close the pane a person opened; its lead is told instead.
    #[tokio::test]
    async fn an_adopted_codex_out_of_quota_is_not_handed_off() {
        let (host, got, _) = agent_at(
            "codex",
            AgentState::Done,
            true,
            SWITCH_PICKER,
            Utc::now() - chrono::Duration::minutes(1),
            &At {
                adopted: true,
                ..At::default()
            },
        )
        .await;
        let (cause, _) = got.expect("a stuck record");
        assert_eq!(cause.kind, StuckCause::Quota);
        assert_eq!(handoffs_to_cl(&host), 0);
        assert_eq!(quota_tells(&host).len(), 1);
    }

    #[tokio::test]
    async fn a_codex_at_the_switch_picker_without_a_fallback_tells_its_lead_once() {
        for worked in [true, false] {
            let (host, got, calls) = agent_at(
                "codex",
                AgentState::Done,
                worked,
                SWITCH_PICKER,
                Utc::now() - chrono::Duration::minutes(1),
                &At {
                    no_fallback: true,
                    ..At::default()
                },
            )
            .await;
            let (cause, _) = got.expect("a stuck record");
            assert_eq!(cause.kind, StuckCause::Quota);
            // No usage-limit notice above the picker: no reset to name.
            assert!(cause.until.is_none());
            assert_eq!(handoffs_to_cl(&host), 0);
            // Two passes, one tell.
            let t = quota_tells(&host);
            assert_eq!(t.len(), 1, "worked {worked}: {t:?}");
            assert_eq!(t[0].to, "agent:h/s/lead");
            assert!(t[0].text.contains(SWITCH_PICKER_CAUSE), "{}", t[0].text);
            assert!(!t[0].text.contains("out of quota"), "{}", t[0].text);
            assert!(!msgs(&host).iter().any(|m| m.to == "agent:h/s/a"));
            assert_eq!(calls, ["agent.read", "agent.read"]);
        }
    }

    /// The live screens of #393: codex's usage-limit notice, then its model-switch picker below
    /// it (codex 0.172, `enter select · esc back`). The first as the issue quotes it; the second
    /// as herdr 0.9.5's `agent.read` returned it for an 80-column pane, the notice wrapped.
    fn live_limit_picker(reset: chrono::DateTime<chrono::Local>) -> [String; 2] {
        let at = reset.format("%-I:%M %p");
        let picker = "  Approaching rate limits\n  Switch to gpt-6-luna for lower credit usage?";
        [
            format!(
                "› TASK 7: go\n\n  browser tools: off (profile)\n■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at {at}.\n{picker}\n› 1. Switch to gpt-6-luna                   Fast and affordable model for easier tasks.\n  2. Keep current model\n  3. Keep current model (never show again)  Hide future rate limit reminders about switching models\n  enter select · esc back\n"
            ),
            format!(
                "  >_ OpenAI Codex (v0.172.0)\n\n› say hi\n\n\n■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro),\nvisit https://chatgpt.com/settings/usage to purchase more credits or try again at\n{at}.\n{}{picker}\n\n\n› 1. Switch to gpt-6-luna                   Fast and affordable model for easier\n                                            tasks.\n  2. Keep current model\n  3. Keep current model (never show again)  Hide future rate limit reminders about\n                                            switching models\n\n  enter select · esc back\n",
                "\n".repeat(19)
            ),
        ]
    }

    #[tokio::test]
    async fn a_done_codex_at_the_live_limit_and_picker_tells_its_lead_the_reset() {
        let reset = chrono::Local::now() + chrono::Duration::hours(2);
        for screen in live_limit_picker(reset) {
            let (host, got, calls) = agent_at(
                "codex",
                AgentState::Done,
                true,
                &screen,
                Utc::now() - chrono::Duration::minutes(20),
                &At {
                    no_fallback: true,
                    ..At::default()
                },
            )
            .await;
            let (cause, _) = got.expect("a stuck record");
            assert_eq!(cause.kind, StuckCause::Quota);
            let until = cause.until.expect("the notice's reset");
            // The reset the screen names, not just some time (unless a DST change lies between).
            if reset.offset() == chrono::Local::now().offset() {
                let off = (until - reset.with_timezone(&Utc)).num_minutes().abs();
                assert!(off <= 1, "{until} vs {reset}");
            }
            assert_eq!(handoffs_to_cl(&host), 0);
            let t = quota_tells(&host);
            assert_eq!(t.len(), 1, "{t:?}");
            assert_eq!(t[0].to, "agent:h/s/lead");
            let at = crate::ui::at(Utc::now(), cause.until.unwrap());
            assert!(t[0].text.contains(&at), "{} names {at}", t[0].text);
            assert!(!msgs(&host).iter().any(|m| m.to == "agent:h/s/a"));
            assert_eq!(calls, ["agent.read", "agent.read"]);
        }
    }

    #[tokio::test]
    async fn the_switch_picker_outranks_a_near_quota_signal() {
        // A near reset would only be told: the picker does not lift at the reset.
        let (host, got, _) = agent_at(
            "codex",
            AgentState::Idle,
            true,
            SWITCH_PICKER,
            Utc::now() - chrono::Duration::minutes(1),
            &At {
                quota_signal: Some("usage limit, resets in 10m"),
                ..At::default()
            },
        )
        .await;
        let (cause, _) = got.expect("a stuck record");
        assert_eq!(cause.detail, SWITCH_PICKER_CAUSE);
        assert_eq!(handoffs_to_cl(&host), 1);
    }

    #[tokio::test]
    async fn the_picker_words_in_prose_on_a_done_codex_are_nothing() {
        let prose = codex_pane("• Approaching rate limits? I will keep current model settings.");
        for worked in [true, false] {
            let (host, got) = done_agent("codex", worked, &prose, Utc::now()).await;
            assert!(got.is_none(), "{:?}", got.map(|(c, _)| c.detail));
            assert_eq!(handoffs_to_cl(&host), 0);
            assert!(msgs(&host).is_empty());
        }
    }

    #[tokio::test]
    async fn a_done_codex_with_a_near_reset_is_told_not_handed_off() {
        let near = codex_notice(chrono::Local::now() + chrono::Duration::minutes(10));
        let (host, got) = done_agent(
            "codex",
            true,
            &near,
            Utc::now() - chrono::Duration::minutes(1),
        )
        .await;
        assert_eq!(got.expect("a stuck record").0.kind, StuckCause::Quota);
        assert_eq!(handoffs_to_cl(&host), 0, "a near reset waits");
        assert_eq!(quota_tells(&host).len(), 1, "the lead hears at once");
    }

    #[tokio::test]
    async fn a_done_agent_without_a_quota_notice_is_not_stuck() {
        // 1 h past its reset, and 7 h: read against `now` the latter names tomorrow's.
        let ago = |h| Utc::now() - chrono::Duration::hours(h);
        let stale = codex_notice(chrono::Local::now() - chrono::Duration::hours(1));
        let old = codex_notice(chrono::Local::now() - chrono::Duration::hours(7));
        let devin = format!(
            "{}\n{}\n❭ Ask Devin to build features\n{}\nSWE-2.1 Medium\n",
            " ▲ Something went wrong\n   Reached free model rate limit. Your limit will reset in 10 minutes. Send a message to retry",
            "─".repeat(60),
            "─".repeat(60)
        );
        let cases = [
            (
                "codex",
                true,
                stale.as_str(),
                ago(3),
                "a notice past its reset",
            ),
            (
                "codex",
                true,
                old.as_str(),
                ago(9),
                "a notice long past its reset",
            ),
            (
                "codex",
                false,
                &codex_pane("• Ready."),
                ago(0),
                "codex's fresh screen (#305)",
            ),
            (
                "devin",
                true,
                devin.as_str(),
                ago(0),
                "devin's rate limit is no quota",
            ),
        ];
        for (kind, worked, screen, stopped, why) in cases {
            let (host, got) = done_agent(kind, worked, screen, stopped).await;
            assert!(got.is_none(), "{why}: {:?}", got.map(|(c, _)| c.detail));
            assert_eq!(handoffs_to_cl(&host), 0, "{why}");
            assert!(msgs(&host).is_empty(), "{why}");
        }
    }

    #[tokio::test]
    async fn a_worked_codex_herdr_calls_done_at_its_prompt_is_not_stuck() {
        let (host, got) = done_codex(&codex_pane("• Done: the PR is open.")).await;
        assert!(got.is_none(), "{:?}", got.map(|(c, _)| c.detail));
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(!evs.iter().any(|e| matches!(
            &e.body,
            Body::Known(Known::AgentStuck(_) | Known::MsgSent(_))
        )));
    }

    #[test]
    fn a_request_for_an_up_agent_is_not_rerun() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        s.agents.insert(
            "agent:h/s/dv-7".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Working,
                since: Utc::now(),
                worked: Some(Utc::now()),
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mut seen = HashSet::new();
        let rejects = Rejects::default();
        let (ex, todo, lost, _retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
        assert!(ex.is_empty() && todo.is_empty(), "the request already ran");
    }

    #[tokio::test]
    async fn reclaim_leaves_a_worktree_from_before_the_fleet() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path()).canonicalize().unwrap();
        for args in [
            &["branch", "dv-7"][..],
            &["worktree", "add", "-q", "old", "dv-7"],
        ] {
            git(&co, args).await.unwrap();
        }
        let (host, _stub) = run(dir.path(), &[]).await;
        let gone = async || reclaim(&host, &co, "dv-7", &State::default(), "req1").await;
        for line in crate::since::tests::sparing() {
            let _line = crate::since::tests::pretend(line);
            assert!(!gone().await && co.join("old").exists());
        }
        let _line = crate::since::tests::fleet_was_first();
        assert!(gone().await && !co.join("old").exists());
    }

    #[tokio::test]
    async fn reclaim_never_removes_a_worktree_an_agent_uses() {
        let dir = tempfile::tempdir().unwrap();
        // git worktree list resolves symlinks; on macOS the temp dir is reached through one.
        let co = checkout(dir.path()).canonicalize().unwrap();
        for args in [
            vec!["branch", "dv-7"],
            vec!["worktree", "add", "wt-live", "dv-7"],
        ] {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(&args)
                .status()
                .unwrap();
            assert!(st.success());
        }
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![err("branch dv-7 already exists")])],
        )
        .await;
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/live".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: Some("claude".into()),
                pane: None,
                state: AgentState::Working,
                since: Utc::now(),
                worked: Some(Utc::now()),
                finished: None,
                session: String::new(),
                usage: Some(crate::state::Usage {
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some(co.join("wt-live").to_string_lossy().into_owned()),
                    ts: Utc::now(),
                    behind: None,
                }),
            },
        );
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &s,
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let r = result(&host).unwrap();
        assert!(!r.ok, "{r:?}");
        assert!(co.join("wt-live").is_dir(), "the live worktree survived");
    }

    /// A tree on `dv-7` marked as `dv-7`'s, which has not reported a cwd, and the answer to a
    /// later spawn `dv-8` of the same branch. `first` is what the log holds of `dv-7`'s spawn:
    /// nothing, the request, or the request and its answer.
    async fn second_spawn_of_a_branch(first: Option<Option<bool>>) -> (bool, SpawnResult) {
        let dir = tempfile::tempdir().unwrap();
        let (co, wt) = cutoff_tree(dir.path());
        let next = co.join("wt-next");
        std::fs::create_dir(&next).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[(
                "worktree.create",
                vec![
                    err("branch dv-7 already exists"),
                    created(next.to_str().unwrap()),
                ],
            )],
        )
        .await;
        if let Some(answered) = first {
            let id = asked(&host, &req(None));
            if let Some(ok) = answered {
                let answer = host.presence(Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: req(None).agent,
                    ok,
                    pane: None,
                    worktree: None,
                    error: None,
                    model: None,
                }));
                let e = answer.re(&id).into_event();
                host.replica.lock().unwrap().append(&e).unwrap();
            }
        }
        let second = SpawnRequested {
            name: "dv-8".into(),
            agent: "agent:h/s/dv-8".into(),
            ..req(None)
        };
        let id = asked(&host, &second);
        // The snapshot the request was taken from predates the first one: the log is read.
        execute(
            &host,
            &id,
            &spawn_of(second),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        (wt.exists(), results(&host).pop().unwrap())
    }

    /// #1213: a booting agent has no cwd yet, and its tree is clean.
    #[tokio::test]
    async fn a_second_spawn_keeps_the_tree_of_one_still_booting() {
        for answered in [None, Some(true)] {
            let (kept, r) = second_spawn_of_a_branch(Some(answered)).await;
            assert!(kept, "{answered:?}: the first agent's tree stays");
            assert!(!r.ok, "{answered:?}: {r:?}");
        }
    }

    /// #1213: a marker of an agent the state does not know is no proof the tree is dead.
    #[tokio::test]
    async fn a_marker_of_an_unknown_agent_keeps_the_tree() {
        let (kept, r) = second_spawn_of_a_branch(None).await;
        assert!(kept, "the marked tree stays");
        assert!(!r.ok, "{r:?}");
    }

    /// #1213: the leftovers of a failed spawn are still cleared.
    #[tokio::test]
    async fn a_retry_clears_the_tree_of_a_failed_spawn() {
        let (kept, r) = second_spawn_of_a_branch(Some(Some(false))).await;
        assert!(!kept, "the failed spawn's tree goes");
        assert!(r.ok, "{r:?}");
    }

    /// #1213: the cut-off spawn's own unanswered claim does not hold its leftovers.
    #[tokio::test]
    async fn a_cutoff_spawns_own_claim_does_not_keep_its_tree() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, wt) = cutoff_tree(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let id = asked(&host, &req(None));
        let note = undo_cutoff(&host, &id, &req(None), started(), &State::default()).await;
        assert!(note.is_none() && !wt.exists(), "{note:?}");
    }

    #[tokio::test]
    async fn ready_runs_the_host_checkouts_script() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let d = co.join(".agent-fleet");
        std::fs::write(
            d.join("fleet.toml"),
            HOST_CFG.replacen(
                "brief = \"b.md\"",
                "brief = \"b.md\"\nready = \"./r.sh ready\"",
                1,
            ),
        )
        .unwrap();
        crate::write_script(
            &co.join("r.sh"),
            "#!/bin/sh\n[ \"$1\" = ready ] && touch \"$2/ready-ran\"\n",
        );
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        // A worktree copy that would fail proves the checkout's copy is the one that runs.
        std::fs::write(wt.join("r.sh"), "#!/bin/sh\nexit 1\n").unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        assert!(wt.join("ready-ran").exists(), "the checkout's ready ran");
    }

    /// A host-made reviewer's fresh tree: the checkout is positioned at the PR's commit with a
    /// detached HEAD, and the repository's ready hook does not run — the reviewer only reads
    /// the PR (#713). `git` helper: run in `dir`, panic on failure.
    fn tgit(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {:?}", out.stderr);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A checkout whose second commit is a PR head `origin/main` does not have, the ready hook
    /// wired in fleet.toml, and a real worktree of the base commit at `wt` — what the herdr
    /// stub claims `worktree.create` made. Returns (checkout, worktree, pr head sha).
    fn review_checkout(dir: &Path) -> (PathBuf, PathBuf, String) {
        let co = checkout(dir);
        tgit(&co, &["commit", "--allow-empty", "-m", "pr head"]);
        let sha = tgit(&co, &["rev-parse", "HEAD"]);
        let d = co.join(".agent-fleet");
        std::fs::write(
            d.join("fleet.toml"),
            HOST_CFG.replacen("brief = \"b.md\"", "brief = \"b.md\"\nready = \"r.sh\"", 1),
        )
        .unwrap();
        crate::write_script(&co.join("r.sh"), "#!/bin/sh\ntouch \"$1/ready-ran\"\n");
        let wt = dir.join("wt");
        tgit(
            &co,
            &[
                "worktree",
                "add",
                "-q",
                wt.to_str().unwrap(),
                "-b",
                "rv-test",
                "origin/main",
            ],
        );
        (co, wt, sha)
    }

    fn review_req(sha: &str) -> SpawnRequested {
        let mut r = req(None);
        r.name = "rv12-aaaa".into();
        r.agent = "agent:h/s/rv12-aaaa".into();
        r.branch = "rv12-aaaa".into();
        r.why =
            format!("agent:h/s/dv-7 READY o/r#12 at {sha}; profile devin has review = \"sonnet\"");
        r
    }

    #[tokio::test]
    async fn a_reviewers_fresh_tree_is_detached_at_the_pr_sha_and_skips_ready() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, wt, sha) = review_checkout(dir.path());
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(review_req(&sha)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        assert_eq!(
            tgit(&wt, &["rev-parse", "HEAD"]),
            sha,
            "the light tree sits at the PR's commit"
        );
        assert!(
            !std::process::Command::new("git")
                .arg("-C")
                .arg(&wt)
                .args(["symbolic-ref", "-q", "HEAD"])
                .env_remove("GIT_DIR")
                .status()
                .unwrap()
                .success(),
            "the light tree is detached"
        );
        assert!(
            !wt.join("ready-ran").exists(),
            "a reviewer only reads the PR: the ready hook does not run"
        );
    }

    #[tokio::test]
    async fn a_review_profile_opting_into_ready_gets_it_in_its_light_tree() {
        let dir = tempfile::tempdir().unwrap();
        let (co, wt, sha) = review_checkout(dir.path());
        let d = co.join(".agent-fleet");
        let cfg = std::fs::read_to_string(d.join("fleet.toml")).unwrap();
        std::fs::write(
            d.join("fleet.toml"),
            cfg.replacen(
                "[profiles.devin]",
                "[profiles.devin]\nreview_ready = true",
                1,
            ),
        )
        .unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(review_req(&sha)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        assert!(
            wt.join("ready-ran").exists(),
            "review_ready = true: the review must build, so the hook runs"
        );
        assert_eq!(tgit(&wt, &["rev-parse", "HEAD"]), sha);
    }

    #[tokio::test]
    async fn an_implementers_fresh_tree_still_runs_ready_and_keeps_its_branch() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, wt, _sha) = review_checkout(dir.path());
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        assert!(
            wt.join("ready-ran").exists(),
            "an implementer's tree is provisioned as before"
        );
    }

    /// #590: with no `ready` in fleet.toml, the new tree's `.agent-fleet/ready.sh`, as committed
    /// on origin/HEAD, runs in it.
    #[tokio::test]
    async fn with_no_ready_key_the_tree_s_committed_ready_sh_runs() {
        let dir = tempfile::tempdir().unwrap();
        checkout(dir.path());
        let wt = clone_with_ready(dir.path());
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        assert!(
            wt.join("ready-ran").exists(),
            "the tree's committed ready.sh ran"
        );
    }

    fn retire_cfg(co: &Path, script: &str) {
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            HOST_CFG.replacen(
                "brief = \"b.md\"",
                "brief = \"b.md\"\nretire = \"x.sh\"\nready = \"r.sh\"",
                1,
            ),
        )
        .unwrap();
        crate::write_script(&co.join("x.sh"), script);
        crate::write_script(&co.join("r.sh"), "#!/bin/sh\nexit 1\n");
    }
    #[tokio::test]
    async fn retire_in_runs_the_host_checkouts_script_and_is_quiet_without_one() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let a = "agent:h/s/a";
        // No `retire` in fleet.toml: a close leaves the tree, though `agent-fleet retire` would not.
        let kept = dir.path().join("kept");
        std::fs::create_dir(&kept).unwrap();
        retire_in(&host, "o/r", kept.to_str().unwrap(), a, false)
            .await
            .unwrap();
        assert!(kept.exists());
        retire_cfg(
            &co,
            "#!/bin/sh\ntouch \"$(dirname \"$0\")/retired-$(basename \"$1\")\"\n",
        );
        let wt = dir.path().join("wt");
        std::fs::create_dir(&wt).unwrap();
        let wt = wt.to_str().unwrap();
        retire_in(&host, "o/r", wt, a, false).await.unwrap();
        assert!(co.join("retired-wt").exists());
        retire_cfg(&co, "#!/bin/sh\necho dirty >&2\nexit 1\n");
        let e = retire_in(&host, "o/r", wt, a, false)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("dirty"), "{e}");
    }
    /// A `retire` key of `co` whose script notes that it ran in `<root>/hook-ran`, and refuses.
    pub(crate) fn refusing_hook(co: &Path, root: &Path) {
        fleet_toml(co);
        retire_cfg(
            co,
            &format!(
                "#!/bin/sh\necho \"$@\" >> '{}/hook-ran'\necho no merged PR names this HEAD >&2\nexit 1\n",
                root.display()
            ),
        );
    }
    /// #2882: a closed pane's tree of another repository is left to the sweep: the clone's hook
    /// is asked about the clone's own pull requests alone.
    #[tokio::test]
    async fn a_closed_pane_of_a_foreign_tree_runs_no_hook_of_its_clone() {
        for (slug, asked) in [("other/lib", false), ("o/r", true)] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let (host, _stub) = run(dir.path(), &[]).await;
            refusing_hook(&co, dir.path());
            let wt = dir.path().join("wt");
            let wt = wt.to_str().unwrap();
            crate::worktree::git(&co, &["worktree", "add", "-q", "--detach", wt]).unwrap();
            let mut request = req(None);
            request.why =
                crate::retire::reviewed::tests::elsewhere(dir.path(), Path::new(wt), slug);
            let a = request.agent.clone();
            let by = crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            };
            let request = Known::SpawnRequested(Box::new(request));
            let request = crate::event::Envelope::new(by, "p", request);
            (host.replica.lock().unwrap())
                .append(&request.into_event())
                .unwrap();
            let got = retire_in(&host, "o/r", wt, &a, false).await;
            assert_eq!(got.is_err(), asked, "{slug}: {got:?}");
            assert_eq!(dir.path().join("hook-ran").exists(), asked, "{slug}");
            assert!(Path::new(wt).exists());
        }
    }
    /// #1897: nobody asked for a retire, so a `retire.sh` found by its place starts none.
    #[tokio::test]
    async fn a_closed_pane_keeps_the_tree_of_a_repository_with_its_own_retire_script() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let script = co.join(crate::retire::REPO_RETIRE);
        crate::write_script(&script, "#!/bin/sh\nrm -rf \"$1\"\n");
        assert_eq!(
            crate::retire::script_of(None, &co),
            Some(crate::retire::REPO_RETIRE),
            "a retire would find it"
        );
        let kept = dir.path().join("kept");
        std::fs::create_dir(&kept).unwrap();
        retire_in(&host, "o/r", kept.to_str().unwrap(), "agent:h/s/a", false)
            .await
            .unwrap();
        assert!(kept.exists());
        // A failed spawn asks the script: uncommitted here, so it refuses and the tree stays.
        let e = retire_in(&host, "o/r", kept.to_str().unwrap(), "agent:h/s/a", true)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("not committed"), "{e:#}");
        assert!(kept.exists());
    }
    #[tokio::test]
    async fn a_failed_spawn_runs_retire_on_its_new_worktree_before_removing_it() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(
            &co,
            "#!/bin/sh\ntouch \"$(dirname \"$0\")/retired-$(basename \"$1\")\"\n",
        );
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let scratch = crate::tmpdir::dir(&req(None).agent).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await; // ready exits 1
        assert!(!result(&host).unwrap().ok);
        assert!(!scratch.exists(), "a failed spawn's scratch goes with it");
        assert!(
            co.join("retired-wt").exists(),
            "retire ran for the failed spawn"
        );
    }
    #[tokio::test]
    async fn closing_a_spawned_agents_pane_retires_its_worktree_once_its_last_one_goes() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(
            &co,
            "#!/bin/sh\ntouch \"$(dirname \"$0\")/retired-$(basename \"$1\")\"\n",
        );
        std::fs::write(co.join("r.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let rq =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        host.replica.lock().unwrap().append(&rq).unwrap();
        execute(
            &host,
            &rq.id,
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        let info = json!({ "name": "dv-7", "agent": "devin", "agent_status": "idle" });
        host.agent_up("w:1", &info).await;
        host.agent_up("w:2", &info).await; // alive in another pane: not closed yet
        host.agent_down("w:1", "pane closed").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!co.join("retired-wt").exists());
        host.agent_down("w:2", "pane closed").await;
        for _ in 0..50 {
            if co.join("retired-wt").exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("retire never ran");
    }

    /// #536: the close retire owns the tree while it runs — a `worktree.retiring` claim,
    /// ended `done` when the tree is gone — so a spawn landing meanwhile is refused by the
    /// claim, and its success never folds under the retire.
    #[tokio::test]
    async fn a_close_retire_claims_the_tree_then_runs_the_hook() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(&co, "#!/bin/sh\nrm -rf \"$1\"\n");
        std::fs::write(co.join("r.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let rq =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        host.replica.lock().unwrap().append(&rq).unwrap();
        execute(
            &host,
            &rq.id,
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        host.agent_up(
            "w:1",
            &json!({ "name": "dv-7", "agent": "devin", "agent_status": "idle" }),
        )
        .await;
        host.agent_down("w:1", "pane closed").await;
        let t = crate::scan::real(wt.to_str().unwrap());
        let ends = |h: &Host| -> Vec<bool> {
            h.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::WorktreeRetireEnded(d)) if d.path == t => Some(d.done),
                    _ => None,
                })
                .collect()
        };
        for _ in 0..50 {
            if !ends(&host).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            ends(&host),
            [true],
            "the claim ends done once the tree is gone"
        );
        assert!(!wt.exists(), "the hook ran and removed the tree");
        let order: Vec<String> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::WorktreeRetiring(d)) if d.path == t => Some("claim".into()),
                Body::Known(Known::WorktreeRetireEnded(d)) if d.path == t => {
                    Some(format!("ended-done:{}", d.done))
                }
                _ => None,
            })
            .collect();
        assert_eq!(order, ["claim", "ended-done:true"], "{order:?}");
    }

    /// #536: the close's `retire_target` decided on a snapshot; a spawn request standing on
    /// the tree when the retire claims it refuses the retire — the hook never runs under it
    /// and the claim ends not done. (Too old for `held_by_another` to have stopped the
    /// decision: it counts only a newer spawn's handover.)
    #[tokio::test]
    async fn a_close_retire_leaves_a_tree_another_spawn_claims() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(&co, "#!/bin/sh\nrm -rf \"$1\"\n");
        std::fs::write(co.join("r.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let rq =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        host.replica.lock().unwrap().append(&rq).unwrap();
        execute(
            &host,
            &rq.id,
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        host.agent_up(
            "w:1",
            &json!({ "name": "dv-7", "agent": "devin", "agent_status": "idle" }),
        )
        .await;
        // A request claiming the same tree stands, unanswered: registered before dv-7's own,
        // so the close's `retire_target` does not count it a newer handover.
        let repl: SpawnRequested = serde_json::from_value(json!({
            "name": "r-2", "agent": "agent:h/s/r-2", "host": "h", "session": "s",
            "repo": "o/r", "branch": "r-2", "profile": "devin", "brief": "x", "why": "t",
            "worktree": wt.to_str().unwrap()
        }))
        .unwrap();
        let mut rq2 =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(repl))).into_event();
        rq2.ts = rq.ts - chrono::Duration::minutes(1);
        host.replica.lock().unwrap().append(&rq2).unwrap();
        host.agent_down("w:1", "pane closed").await;
        let t = crate::scan::real(wt.to_str().unwrap());
        let mut ends = Vec::new();
        for _ in 0..50 {
            ends = host
                .replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::WorktreeRetireEnded(d)) if d.path == t => Some(d.done),
                    _ => None,
                })
                .collect();
            if !ends.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(ends, [false], "the claim ends not done: {ends:?}");
        assert!(
            wt.exists(),
            "the hook never ran; the tree stays for the claim"
        );
    }
    fn blockers(h: &Host) -> Vec<String> {
        h.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::BlockerRaised(b)) => Some(b.what.clone()),
                _ => None,
            })
            .collect()
    }
    #[tokio::test]
    async fn a_refused_retire_on_a_failed_spawn_keeps_the_tree_and_raises_a_blocker() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(&co, "#!/bin/sh\necho 'has unpushed commits' >&2\nexit 1\n");
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        assert!(!result(&host).unwrap().ok);
        assert!(
            !stub
                .calls()
                .iter()
                .any(|c| c.starts_with("worktree.remove")),
            "{:?}",
            stub.calls()
        );
        let b = blockers(&host);
        assert!(b.len() == 1 && b[0].contains("unpushed"), "{b:?}");
        // and the lead is told, with the same words, so a refusal never waits on a board read
        let told: Vec<(String, String)> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind != "SPAWN-FAILED" => {
                    Some((m.kind.clone(), m.text.clone()))
                }
                _ => None,
            })
            .collect();
        assert!(
            told.len() == 1 && told[0].0 == "BLOCKED" && told[0].1.contains("unpushed"),
            "{told:?}"
        );
    }
    #[tokio::test]
    async fn a_pane_left_by_its_agent_or_a_herdr_gap_retires_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(
            &co,
            "#!/bin/sh\ntouch \"$(dirname \"$0\")/retired-$(basename \"$1\")\"\n",
        );
        std::fs::write(co.join("r.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let rq =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        host.replica.lock().unwrap().append(&rq).unwrap();
        execute(
            &host,
            &rq.id,
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let info = json!({ "name": "dv-7", "agent": "devin", "agent_status": "idle" });
        for why in ["gone from herdr", "agent left the pane"] {
            host.agent_up("w:1", &info).await;
            host.agent_down("w:1", why).await;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!co.join("retired-wt").exists());
    }
    #[tokio::test]
    async fn a_refused_retire_after_a_close_raises_a_blocker_and_forces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(&co, "#!/bin/sh\necho 'dirty tree' >&2\nexit 1\n");
        std::fs::write(co.join("r.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let rq =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        host.replica.lock().unwrap().append(&rq).unwrap();
        execute(
            &host,
            &rq.id,
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        host.agent_up(
            "w:1",
            &json!({ "name": "dv-7", "agent": "devin", "agent_status": "idle" }),
        )
        .await;
        host.agent_down("w:1", "pane closed").await;
        for _ in 0..50 {
            if let [b] = &blockers(&host)[..] {
                // The blocker names the tree resolved.
                let real = crate::scan::real(wt.to_str().unwrap());
                assert!(b.contains("dirty tree") && b.contains(&real), "{b}");
                assert!(wt.is_dir(), "a refusal removes nothing");
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no blocker: {:?}", blockers(&host));
    }
    #[tokio::test]
    async fn worktree_create_uses_the_host_checkouts_base() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let (host, stub) = run(
            dir.path(),
            &[(
                "worktree.create",
                vec![created(co.join("wt").to_str().unwrap())],
            )],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let got = stub.calls.lock().unwrap().clone();
        let create = got
            .iter()
            .find(|(m, _)| m == "worktree.create")
            .unwrap()
            .1
            .clone();
        assert_eq!(create["base"], "origin/main", "{create}");
    }

    /// #3033: a fetch that hangs ends the start with an answer, before any tree is made.
    #[tokio::test]
    async fn a_fetch_past_its_limit_answers_the_spawn_failed() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let hang = dir.path().join("hang");
        crate::write_script(&hang, "#!/bin/sh\nexec sleep 60\n");
        for (k, v) in [
            ("remote.origin.url", "ssh://nowhere.invalid/o/r"),
            ("core.sshCommand", hang.to_str().unwrap()),
        ] {
            git(&co, &["config", k, v]).await.unwrap();
        }
        let (host, stub) = run(dir.path(), &[]).await;
        SHORT_FETCH.set(Some(Duration::from_millis(300)));
        let sp = spawn_of(req(None));
        execute(
            &host,
            "req1",
            &sp,
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        SHORT_FETCH.set(None);
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        let got = evs.iter().find_map(|e| match &e.body {
            Body::Known(Known::SpawnResult(r)) => Some(r.clone()),
            _ => None,
        });
        let got = got.expect("an answer");
        assert!(!got.ok);
        let why = got.error.unwrap();
        assert!(
            why.contains("git fetch origin") && why.contains("timed out"),
            "{why}"
        );
        assert!(!stub.calls().contains(&"worktree.create".to_string()));
    }

    #[tokio::test]
    async fn a_branch_origin_already_holds_is_not_reused() {
        // #1155: an earlier agent of the same name left `dv-7` on the remote (maybe squash-merged).
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        for b in ["dv-7", "dv-7-2"] {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(["update-ref", &format!("refs/remotes/origin/{b}"), "HEAD"])
                .status()
                .unwrap();
            assert!(st.success());
        }
        let (host, stub) = run(
            dir.path(),
            &[(
                "worktree.create",
                vec![created(co.join("wt").to_str().unwrap())],
            )],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let got = stub.calls.lock().unwrap().clone();
        let create = &got.iter().find(|(m, _)| m == "worktree.create").unwrap().1;
        assert_eq!(create["branch"], "dv-7-3", "{create}");
        assert_eq!(create["base"], "origin/main", "{create}");
    }

    #[tokio::test]
    async fn a_local_branch_holding_unpushed_work_is_not_reused() {
        // #1155: retire keeps the earlier agent's local branch.
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        for args in [
            vec!["branch", "dv-7"],
            vec!["checkout", "-q", "dv-7"],
            vec![
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "old work",
            ],
            vec!["checkout", "-q", "main"],
        ] {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(&args)
                .status()
                .unwrap();
            assert!(st.success());
        }
        std::fs::create_dir(co.join("wt")).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[(
                "worktree.create",
                vec![created(co.join("wt").to_str().unwrap())],
            )],
        )
        .await;
        let mut sp = spawn_of(req(None));
        execute(
            &host,
            "req1",
            &sp,
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let got = stub.calls.lock().unwrap().clone();
        let create = &got.iter().find(|(m, _)| m == "worktree.create").unwrap().1;
        assert_eq!(create["branch"], "dv-7-2", "{create}");
        // #1219: the answer names it, so a handoff of this agent takes it, not the older one's.
        let answer = result(&host).unwrap();
        assert!(answer.ok, "{:?}", answer.error);
        assert_eq!(answer.branch.as_deref(), Some("dv-7-2"));
        sp.set_result_for_test(Some(answer));
        std::fs::write(dir.path().join("b.md"), "@@BRANCH@@").unwrap();
        let next = crate::handoff::handoff_request(
            &State::default(),
            &cfg(CFG).unwrap(),
            dir.path(),
            &sp,
            "devin",
            "",
            "",
            None,
        )
        .unwrap();
        assert_eq!(next.branch, "dv-7-2");
    }

    #[tokio::test]
    async fn the_first_seen_deadline_stands_while_the_cause_does() {
        let t0 = Utc::now() + chrono::Duration::minutes(12);
        // rate_limit: the signal's wait is recomputed every pass; the recorded until wins and
        // agent.stuck is not republished for a moved until.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        // The folded shape of signal → classified record: a program-provenanced stop.
        let mut stop = crate::state::recorded(
            crate::event::StuckCause::RateLimit,
            "d",
            Some(t0),
            Utc::now() - chrono::Duration::minutes(5),
        );
        stop.program = crate::state::signalled("rate_limit", None, "claude", stop.since)
            .unwrap()
            .program;
        s.episodes.insert("agent:h/s/a".into(), stop);
        let a = s.agents["agent:h/s/a"].clone();
        let got = crate::stuck::check(
            &host,
            &s,
            &[],
            &mut Default::default(),
            "agent:h/s/a",
            &a,
            Utc::now(),
        )
        .await
        .unwrap();
        assert_eq!(got.0.until, Some(t0), "the first-seen deadline is kept");
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            !evs.iter()
                .any(|e| matches!(&e.body, Body::Known(Known::AgentStuck(_)))),
            "a moved until alone never republishes"
        );
        // quota: a near reset recorded earlier is not lost to a fresh read without one —
        // losing it would make `until` unknown and a restart would hand the agent off.
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\non_quota = \"sonnet\"\nprefix = \"dv-\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        r.issue = None;
        r.worktree = Some(co.to_string_lossy().into_owned()); // live: a gone tree is refused (#779)
        s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
        let mut stop = crate::state::recorded(
            crate::event::StuckCause::Quota,
            "d",
            Some(t0),
            Utc::now() - chrono::Duration::minutes(5),
        );
        stop.program = crate::state::signalled("quota", None, "claude", stop.since)
            .unwrap()
            .program;
        s.episodes.insert("agent:h/s/a".into(), stop);
        let a = s.agents["agent:h/s/a"].clone();
        let got = crate::stuck::check(
            &host,
            &s,
            &[],
            &mut Default::default(),
            "agent:h/s/a",
            &a,
            Utc::now(),
        )
        .await
        .unwrap();
        assert_eq!(got.0.until, Some(t0));
        let evs2 = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            !evs2
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_)))),
            "a near reset waits; it does not hand off"
        );
    }

    pub(crate) fn kinds(host: &Host) -> Vec<String> {
        msgs(host).into_iter().map(|m| m.kind).collect()
    }

    /// The retry writes its claim before the child runs, and a child that fails closes the
    /// entry; the tell is the next pass's, from the folded state.
    #[tokio::test]
    async fn a_queue_retry_claims_before_its_child_and_closes_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let exe = dir.path().join("fleet");
        crate::write_script(&exe, "#!/bin/sh\necho boom >&2\nexit 1\n");
        let mut s = State::default();
        s.queued.insert(
            "Q1".into(),
            crate::queued::Queued {
                request: crate::event::SpawnQueued {
                    target: "o/r#1".into(),
                    args: vec!["spawn".into(), "o/r#1".into()],
                    host: host.cfg.host.clone(),
                    dir: dir.path().display().to_string(),
                    reason: "load".into(),
                },
                by: "agent:h/s/me".into(),
                project: "p".into(),
                since: Utc::now(),
                phase: crate::queued::Phase::default(),
                tell_sent: false,
            },
        );
        crate::queued::serve_with(&host, &s, &mut Default::default(), &exe).await;
        let written: Vec<&str> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(k) => Some(k.type_name()),
                _ => None,
            })
            .filter(|t| t.starts_with("spawn.") || *t == "msg.sent")
            .collect();
        assert_eq!(written, ["spawn.retry", "spawn.unqueued"]);
    }

    /// #2823: the retry of a spawn whose class is held exits as one that cannot start, and the
    /// younger one, of another class, starts in the same pass.
    #[tokio::test]
    async fn a_queued_spawn_held_by_its_class_lets_the_one_behind_it_start() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let exe = dir.path().join("fleet");
        let ran = dir.path().join("ran");
        crate::write_script(
            &exe,
            &format!(
                "#!/bin/sh\ncase \"$*\" in *o/r#1*) exit 69;; esac\necho \"$*\" >> {}\n",
                ran.display()
            ),
        );
        let mut s = State::default();
        for (id, n, estimate) in [("Q1", 1, "hard"), ("Q2", 2, "ordinary")] {
            s.queued.insert(
                id.into(),
                crate::queued::Queued {
                    request: crate::event::SpawnQueued {
                        target: format!("o/r#{n}"),
                        args: ["spawn", &format!("o/r#{n}"), "--estimate", estimate]
                            .map(String::from)
                            .to_vec(),
                        host: host.cfg.host.clone(),
                        dir: dir.path().display().to_string(),
                        reason: "class".into(),
                    },
                    by: "agent:h/s/me".into(),
                    project: "p".into(),
                    since: Utc::now() - chrono::Duration::minutes(10 - n),
                    phase: crate::queued::Phase::default(),
                    tell_sent: false,
                },
            );
        }
        crate::queued::serve_with(&host, &s, &mut Default::default(), &exe).await;
        let ran = std::fs::read_to_string(&ran).unwrap();
        assert!(ran.contains("o/r#2"), "{ran}");
    }

    /// #1644: a retry whose target cannot start an agent stays queued, and holds up no
    /// younger one.
    #[tokio::test]
    async fn a_queue_retry_waits_for_a_host_that_cannot_start_one() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let exe = dir.path().join("fleet");
        crate::write_script(&exe, "#!/bin/sh\necho no agent can start >&2\nexit 69\n");
        let mut s = State::default();
        for (id, n) in [("Q1", 1), ("Q2", 2)] {
            s.queued.insert(
                id.into(),
                crate::queued::Queued {
                    request: crate::event::SpawnQueued {
                        target: format!("o/r#{n}"),
                        args: vec!["spawn".into(), format!("o/r#{n}")],
                        host: host.cfg.host.clone(),
                        dir: dir.path().display().to_string(),
                        reason: "load".into(),
                    },
                    by: "agent:h/s/me".into(),
                    project: "p".into(),
                    since: Utc::now(),
                    phase: crate::queued::Phase::default(),
                    tell_sent: false,
                },
            );
        }
        crate::queued::serve_with(&host, &s, &mut Default::default(), &exe).await;
        let written: Vec<&str> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(k) => Some(k.type_name()),
                _ => None,
            })
            .filter(|t| t.starts_with("spawn.") || *t == "msg.sent")
            .collect();
        assert_eq!(written, ["spawn.retry", "spawn.retry"]);
    }

    /// #716: the host service has no pane environment; its retry still runs in the host's
    /// session, so fleet.toml can default `session` from `HERDR_SESSION` as a pane spawn does.
    #[tokio::test]
    async fn a_queue_retry_runs_in_the_hosts_session() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let exe = dir.path().join("fleet");
        crate::write_script(
            &exe,
            "#!/bin/sh\nprintf %s \"${HERDR_SESSION-}\" > retry-session\nexit 1\n",
        );
        let mut s = State::default();
        s.queued.insert(
            "Q1".into(),
            crate::queued::Queued {
                request: crate::event::SpawnQueued {
                    target: "o/r#1".into(),
                    args: vec!["spawn".into(), "o/r#1".into()],
                    host: host.cfg.host.clone(),
                    dir: dir.path().display().to_string(),
                    reason: "load".into(),
                },
                by: "agent:h/s/me".into(),
                project: "p".into(),
                since: Utc::now(),
                phase: crate::queued::Phase::default(),
                tell_sent: false,
            },
        );
        crate::queued::serve_with(&host, &s, &mut Default::default(), &exe).await;
        assert_eq!(
            std::fs::read_to_string(dir.path().join("retry-session")).unwrap(),
            host.cfg.session
        );
    }

    #[tokio::test]
    async fn a_failed_spawn_rings_the_requester_and_the_lead_once_each() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[("worktree.create", vec![err("boom")])]).await;
        // lead and requester differ: both are told
        let mut sp = spawn_of(req(None));
        sp.by = "agent:h/s/boss".into();
        execute(
            &host,
            "req1",
            &sp,
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let got: Vec<_> = msgs(&host)
            .into_iter()
            .filter(|m| m.kind == "SPAWN-FAILED")
            .collect();
        let mut to: Vec<&str> = got.iter().map(|m| m.to.as_str()).collect();
        to.sort();
        assert_eq!(to, ["agent:h/s/boss", "agent:h/s/me"], "{got:?}");
        assert!(
            got.iter()
                .all(|m| m.reference == "dv-7" && !m.text.is_empty())
        );
        // lead == requester: one ring, not two
        let dir2 = tempfile::tempdir().unwrap();
        let _co2 = checkout(dir2.path());
        let (host, _stub) = run(dir2.path(), &[("worktree.create", vec![err("boom")])]).await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let n = msgs(&host)
            .iter()
            .filter(|m| m.kind == "SPAWN-FAILED")
            .count();
        assert_eq!(n, 1);
    }

    #[tokio::test]
    async fn a_failed_spawn_with_no_agent_behind_it_rings_the_coordinator() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[("worktree.create", vec![err("boom")])]).await;
        let mut sp = spawn_of(req(None));
        sp.by = "human:me".into();
        sp.request.lead = None;
        execute(
            &host,
            "req1",
            &sp,
            &State::default(),
            busy(&host),
            &mut Default::default(),
        )
        .await;
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.to == "coordinator"),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn a_hub_refusal_ends_a_reject_answers_retries() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        // The shared test token may post as anyone except a host that has its own token. This
        // host writes as that host anyway: the hub's 403 is a definitive actor verdict.
        let table = dir.path().join("tokens");
        std::fs::write(&table, "host:h scoped-test-token\n").unwrap();
        let tokens = crate::hub::Tokens::load("t".into(), &table).unwrap();
        let (host, _stub) = run_hubbed_tokens(dir.path(), &[], tokens, "t").await;
        let sp = spawn_of(req(None));
        reject(&host, "req1", &sp, SPAWN_EXPIRED, &State::default()).await;
        assert!(
            matches!(
                host.rejects.lock().unwrap().inner.get("req1"),
                Some(RejectPhase::Refused { .. })
            ),
            "the hub's own verdict is terminal: {:?}",
            host.rejects.lock().unwrap().inner.get("req1")
        );
        let results_in_hub = || {
            Store::open_readonly(&dir.path().join("hub.db"))
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnResult(_))))
                .count()
        };
        assert_eq!(results_in_hub(), 0, "the reject itself was refused");
        reject(&host, "req1", &sp, SPAWN_EXPIRED, &State::default()).await;
        assert_eq!(results_in_hub(), 0, "a refused answer is not posted again");
    }

    #[tokio::test]
    async fn a_retried_reject_answer_does_not_ring_again() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let sp = spawn_of(req(None));
        let answer_ids = || {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnResult(_))))
                .map(|e| e.id.clone())
                .collect::<Vec<_>>()
        };
        let recorded_event = || {
            let rejects = host.rejects.lock().unwrap();
            let Some(RejectPhase::Cooling { event, .. }) = rejects.inner.get("req1") else {
                panic!("the answer is cooling");
            };
            event.clone()
        };
        reject(&host, "req1", &sp, "expired", &State::default()).await;
        let first_event = recorded_event();
        assert_eq!(
            answer_ids(),
            vec![first_event.clone()],
            "the publish carries the event id the attempt chose"
        );
        let rings = msgs(&host)
            .iter()
            .filter(|m| m.kind == "SPAWN-FAILED")
            .count();
        assert!(rings > 0);
        {
            let mut rejects = host.rejects.lock().unwrap();
            let Some(RejectPhase::Cooling { at, .. }) = rejects.inner.get_mut("req1") else {
                panic!("the first answer is cooling");
            };
            *at -= chrono::Duration::minutes(2);
        }
        let answers = results(&host).len();
        reject(&host, "req1", &sp, "a newer failure", &State::default()).await;
        let second_event = recorded_event();
        assert_ne!(first_event, second_event, "each send is its own event");
        assert_eq!(
            answer_ids().last(),
            Some(&second_event),
            "the retry publishes the event id its new attempt chose"
        );
        assert_eq!(
            results(&host).len(),
            answers + 1,
            "the due answer is retried"
        );
        assert_eq!(
            results(&host).last().and_then(|r| r.error.as_deref()),
            Some("expired"),
            "the retry re-sends the first answer's text, not the caller's new one"
        );
        assert_eq!(
            msgs(&host)
                .iter()
                .filter(|m| m.kind == "SPAWN-FAILED")
                .count(),
            rings,
            "the retry does not page the requester or lead again"
        );
    }

    #[tokio::test]
    async fn an_expired_spawn_request_rings_the_requester() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        reject(
            &host,
            "req1",
            &spawn_of(req(None)),
            "expired",
            &State::default(),
        )
        .await;
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.text.contains("expired")),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn a_rejected_spawn_never_rings_an_outside_tree_requester() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        // The requester is `agent.up` only — no spawn record, no role, outside the tree.
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/stray".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mut sp = spawn_of(req(None));
        sp.by = "agent:h/s/stray".into();
        sp.request.lead = None;
        reject(&host, "req1", &sp, "expired", &s).await;
        let got = msgs(&host);
        assert!(
            got.iter().all(|m| m.to != "agent:h/s/stray"),
            "the pane is never rung on the fleet's own initiative: {got:?}"
        );
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.to == "coordinator"),
            "the coordinator hears instead: {got:?}"
        );
    }
}
