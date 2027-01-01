//! A handoff's request and its tree, as the CLI and a host build them: what the replacement
//! takes over, the `spawn.requested` it is, and which worktree it may take.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};

use crate::agent_id::short;
use crate::brief::{brief_body, current_tasks, render, spawn_task, task_title};
use crate::event::*;
use crate::fleet_config::no_checkout;
use crate::fleet_config::{FleetConfig, load_in};
use crate::host::Host;
use crate::program::start::{Fit, coordinates};
use crate::state::name_problem;
use crate::state::{Spawn, State};

/// What a handoff can move, and what it must not mistake for a clean empty list.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HandoffMoves {
    /// Open work proved to be the replaced incarnation's, plus the spawn's own unowned task.
    pub tasks: Vec<String>,
    /// Open orphans whose last owner is the replaced agent, but whose release time neither
    /// proves they were released by this incarnation nor rules that out (writer clock skew
    /// inside the skew window, or a pre-`released_at` state file). They fail closed: the old
    /// agent stays up and the lead is told their names. Older orphans are provably earlier
    /// same-id work and neither move nor hold the old agent open.
    pub unknown: Vec<String>,
}

/// #474: what a handoff's replacement takes over, judged on `s` as it is once the spawn is
/// done (a spawn takes minutes; a task finished meanwhile stays so): the open tasks the
/// replaced agent owns or last owned as an orphan during this incarnation, and the spawn's own
/// task when it is open and unowned. The handoff state proves this spawn succeeded (#553). An
/// orphan that names the replaced agent but falls just outside the incarnation window is
/// unknown, never silently absent; one provably released before it neither moves nor blocks.
pub fn handoff_moves(s: &State, r: &SpawnRequested) -> HandoffMoves {
    if r.replaces.is_none() {
        return HandoffMoves::default();
    }
    let Some((_, target)) = s.current_handoff_target_of_request(r) else {
        return HandoffMoves::default();
    };
    let old = target.request.agent.as_str();
    let mut out = HandoffMoves::default();
    for (id, t) in &s.tasks {
        if t.state().is_terminal() {
            continue;
        }
        if t.owner() == Some(old) || t.orphaned_during(old, target.since) {
            out.tasks.push(id.clone());
        } else if t.owner().is_none()
            && t.owner_or_last_owner() == Some(old)
            && !t.orphaned_during(old, target.since)
        {
            let skew_start = target.since - chrono::Duration::minutes(5);
            let unknown = t.orphan_released_at(old).is_some_and(|released_at| {
                released_at == DateTime::<Utc>::default() || released_at >= skew_start
            });
            if unknown {
                out.unknown.push(id.clone());
            }
        }
    }
    if let Some(own) = spawn_task(r)
        && !out.tasks.contains(&own)
        && !out.unknown.contains(&own)
        && s.tasks.get(&own).is_some_and(|t| {
            !t.state().is_terminal()
                && t.owner().is_none()
                // A handoff usually carries the old issue, so the spawn's own id can also be
                // an earlier same-id incarnation's orphan. That history is not this handoff's
                // work merely because the issue id is the same.
                && !(t.owner_or_last_owner() == Some(old) && !t.orphaned_during(old, target.since))
        })
    {
        out.tasks.push(own);
    }
    out
}

/// The handoff moves with the ownership attempt each names. The assignment event carries it in
/// `re`, so a takeover computed before the old owner released and reclaimed its task is refused.
pub(crate) fn handoff_attempts(s: &State, tasks: &[String]) -> Vec<(String, Option<String>)> {
    tasks
        .iter()
        .map(|task| {
            let attempt = s
                .tasks
                .get(task)
                .and_then(|t| t.attempt().map(str::to_string));
            (task.clone(), attempt)
        })
        .collect()
}

/// #474: the tell to `lead` that a handoff's replacement is up: both names, so review tells and
/// FIX requests go to the new one.
pub(crate) fn handoff_tell_result(
    r: &SpawnRequested,
    lead: &str,
    untransferred: &[String],
    unknown: &[String],
    tasks_known: bool,
    landed: bool,
    old_agent: &str,
) -> Option<MsgSent> {
    r.replaces.as_deref()?;
    let old = old_agent.rsplit('/').next().unwrap_or(old_agent);
    // The successor has the name already (#1356): nobody addresses anything anew.
    if crate::state::is_prev_of(old_agent, &r.agent) {
        let how = r.why.strip_prefix("handoff: ").unwrap_or(&r.why);
        return Some(MsgSent {
            to: lead.to_string(),
            kind: "HANDOFF".into(),
            reference: r.name.clone(),
            text: format!(
                "{} runs in a fresh session ({how}). Its name, tasks, tells and agents are the same; address it as before.",
                r.name
            ),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
    }
    // A handoff's why is `handoff: <old> → <profile> (<extra>)`: say the old name once.
    let how = match r.why.strip_prefix(&format!("handoff: {old} → ")) {
        Some(rest) => format!(", profile {rest}"),
        None => format!(": {}", r.why),
    };
    let what = if !unknown.is_empty() {
        let mut what = format!(
            "These tasks may still be {old}'s work, but their release time does not prove this incarnation: {}. {old} was left running; move or release them before closing it.",
            unknown.join(", ")
        );
        if !untransferred.is_empty() {
            what.push_str(&format!(
                " These tasks did not transfer either: {}.",
                untransferred.join(", ")
            ));
        }
        what
    } else if !tasks_known {
        format!(
            "Its task list or handoff state could not be read, so no task was moved. {old} was left running; move or release its tasks before closing it."
        )
    } else if !untransferred.is_empty() {
        format!(
            "These tasks did not transfer: {}. {old} was left running; move or release them before closing it.",
            untransferred.join(", ")
        )
    } else if !landed {
        format!(
            "Its start could not be verified, so {old} was left running; its tasks moved to {}. Once {} is confirmed up, close {old} (`agent-fleet retire {old_agent} --pane-only` closes its pane without its worktree).",
            r.name, r.name
        )
    } else {
        format!("It took over {old}'s work and tasks; send it what was {old}'s.")
    };
    Some(MsgSent {
        to: lead.to_string(),
        kind: "HANDOFF".into(),
        reference: r.name.clone(),
        text: format!("{old} → {}{how}. {what}", r.name),
        closes: Vec::new(),
        group: None,
        answer_by: None,
    })
}

/// The tell to `lead` about a successor that is up and has still to take the name `name`: it is
/// addressed by that name all along, and the old session is `prev` from then on.
/// `left` says the old session still runs.
pub(crate) fn name_pending_tell(
    r: &SpawnRequested,
    lead: &str,
    name: &str,
    prev: &str,
    left: bool,
) -> MsgSent {
    let how = r.why.strip_prefix("handoff: ").unwrap_or(&r.why);
    let mut text = format!(
        "{} goes on in a fresh session ({how}), which is up as {} and takes the name within minutes. Address it as {} all along.",
        short(name),
        r.name,
        short(name)
    );
    if left {
        text.push_str(&format!(
            " Its old session still runs. Once `agent-fleet ps` shows that one as {}, `agent-fleet retire {prev} --pane-only` closes its pane without its worktree.",
            short(prev)
        ));
    }
    MsgSent {
        to: lead.to_string(),
        kind: "HANDOFF".into(),
        reference: short(name).to_string(),
        text,
        closes: Vec::new(),
        group: None,
        answer_by: None,
    }
}

/// The profile a handoff goes to: `--to`, else the fallback of the agent's own, else, for a
/// domain lead (the `ROTATE` it gets names none it must), its own again.
pub fn handoff_to(cfg: &FleetConfig, own: &str, to: Option<&str>, lead: bool) -> Option<String> {
    to.map(str::to_string)
        .or_else(|| {
            // A fallback keeps the class of the role (#2823).
            let next = cfg.profiles.get(own).and_then(|p| p.fallback.clone());
            next.filter(|f| cfg.same_class(own, f))
        })
        .or_else(|| lead.then(|| own.to_string()))
}

/// The HANDOFF paragraph a takeover brief opens with. `checkout`: the successor's tree, when it
/// is the repository's main checkout and no worktree of its own; empty where its path is not known.
pub fn handoff_note(old: &str, extra: &str, checkout: Option<&str>) -> String {
    let held = match checkout {
        None => "this worktree already holds its work".to_string(),
        Some(path) => format!(
            "you run where it did, in {}the repository's main checkout, not a fresh worktree on a branch of your own, whatever the brief says of one. Others use this checkout too; its work is there",
            match path {
                "" => String::new(),
                path => format!("`{path}`: "),
            }
        ),
    };
    let mut s = format!(
        "HANDOFF from {old}: it stopped with the issue unfinished and {held} — `git status`, `git log` and any open PR show where it stands. Continue it; do not restart.\n"
    );
    if !extra.is_empty() {
        s.push_str(&format!("\n{extra}\n"));
    }
    s
}

/// What the brief's LEAD renders for the lead `id`: `coordinator` for the root coordinator, a
/// role `tell` resolves to whoever holds it then, else the agent id itself.
pub fn lead_name(state: &State, id: &str) -> String {
    match state.roles.get(id) {
        Some(r) if r.level == Level::RootCoordinator => COORDINATOR.into(),
        _ => id.into(),
    }
}

/// Canonicalize the worktree of a request whose writer is on the host the path belongs to.
/// A writer on another host cannot resolve that filesystem, so it must leave the spelling it
/// inherited; the fold's mixed-spelling handling covers those legacy and cross-host records.
pub fn canonicalize_worktree_at_writer(r: &mut SpawnRequested, writer_host: &str) {
    if r.host == writer_host
        && let Some(w) = &r.worktree
    {
        r.worktree = Some(crate::scan::real(w));
    }
}

/// The host `to` is pinned to, where that keeps an agent of profile `own` on `host` from being
/// handed over to it. A profile's `host` says where a new agent of it starts; a handoff to the
/// agent's own profile moves nothing, so it does not ask (#2791).
pub fn pinned_away<'a>(cfg: &'a FleetConfig, own: &str, to: &str, host: &str) -> Option<&'a str> {
    if own == to {
        return None;
    }
    let pin = cfg.profiles.get(to)?.host.as_deref()?;
    (pin != host).then_some(pin)
}

/// Whether two profiles start their program with the same environment. Another one can point it
/// to other settings (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`), and so to other permissions.
fn same_env(a: &crate::fleet_config::Profile, b: &crate::fleet_config::Profile) -> bool {
    let names = |p: &crate::fleet_config::Profile| {
        p.unset_env
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
    };
    a.env == b.env && a.env_file == b.env_file && names(a) == names(b)
}

/// #3075: at the first handover of an agent somebody started by hand, another profile than the
/// one it was taken in with may ask a person less. That is a person's to choose. Its successor's
/// record is a spawn's, so a later handover is like any other.
fn may_change_profile(
    cfg: &FleetConfig,
    sp: &Spawn,
    to: &str,
    person: impl FnOnce() -> Result<(), String>,
) -> Result<()> {
    let own = sp.request.profile.as_str();
    if !sp.adopted || own == to {
        return Ok(());
    }
    let as_much = match (cfg.profiles.get(own), cfg.profiles.get(to)) {
        (Some(a), Some(b)) if a.kind == b.kind && same_env(a, b) => {
            crate::program::Program::of(&a.kind)
                .is_some_and(|p| !p.asking.asks_less(&a.args, &b.args))
        }
        _ => false,
    };
    if as_much {
        return Ok(());
    }
    person().map_err(|why| {
        anyhow!(
            "{} was started by hand and taken in with profile {own:?}, and {to:?} may ask a person less: only a person hands it over to that one ({why}). `--to {own}` goes",
            short(&sp.request.agent)
        )
    })
}

/// The `spawn.requested` a handoff writes: the agent's repo, issue, branch and EXISTING
/// worktree to a new agent of `to`, with `replaces` naming the agent to close.
#[allow(clippy::too_many_arguments)] // ponytail: bundle into a struct if it grows again
pub fn handoff_request(
    state: &State,
    cfg: &FleetConfig,
    cfg_dir: &Path,
    sp: &Spawn,
    to: &str,
    extra: &str,
    title: &str,
    machine: Option<&Path>,
) -> Result<SpawnRequested> {
    let old = &sp.request;
    let Some(p) = cfg.profiles.get(to) else {
        bail!("no profile {to:?} in fleet.toml");
    };
    // The fleet neither closes a chat of T3 Code nor starts one in its place (#2193).
    let pane = state.agents.get(&old.agent).and_then(|a| a.pane.as_deref());
    if pane.is_some_and(crate::mux::taken_pane) {
        bail!(
            "{} is a chat of T3 Code, which the fleet does not close",
            old.name
        );
    }
    may_change_profile(cfg, sp, to, || match cfg!(test) {
        true => Err("a test".into()),
        false => crate::kill::person_here(),
    })?;
    if let Some(pin) = pinned_away(cfg, &old.profile, to, &old.host) {
        bail!(
            "profile {to:?} is pinned to host {pin}; a handoff cannot move {}'s worktree from {}",
            old.name,
            old.host
        );
    }
    // Without an issue the old name is the suffix, less its own profile's prefix: a handoff
    // from `dv-` to `s-` names `s-<slug>`, not `s-dv-<slug>`, which herdr's 32 may not fit.
    let old_prefix = cfg
        .profiles
        .get(&old.profile)
        .map_or("", |q| q.prefix.as_str());
    let suffix = old.issue.map_or_else(
        || {
            old.name
                .strip_prefix(old_prefix)
                .unwrap_or(&old.name)
                .to_string()
        },
        |i| i.to_string(),
    );
    // A longer prefix than the old one pushes a 32-character name over herdr's limit: cut the
    // suffix (not an issue number) to fit.
    let mut name = format!("{}{}", p.prefix, suffix);
    let cut = name.len() > 32 && name.is_ascii();
    if cut {
        name.truncate(32);
        name.truncate(name.trim_end_matches(['-', '_']).len());
    }
    // Every handoff (CLI, quota, stuck) comes through here: a name herdr would refuse fails
    // now, not at the host after `spawn.requested` (#338).
    if let Some(why) = name_problem(&name) {
        bail!("handoff of {}: {why}", old.name);
    }
    // A handoff to the agent's own profile is a fresh session of it (#457): the next free
    // `<name>-N`, never the agent it replaces nor one up, down or spawned under that name, and
    // never a name the hub refuses as a running agent's scratch dir (#1634).
    let id_of = |n: &str| format!("agent:{}/{}/{n}", old.host, cfg.session);
    let in_use = |id: &str| state.scratch_in_use(id, None).is_some();
    let taken = |id: &str| {
        id == old.agent
            || in_use(id)
            || state.life(id, Utc::now()) != crate::presence::Life::Unknown
            || state.spawns.values().any(|s| s.request.agent == id)
    };
    // A cut name can equal another agent's: two long names sharing their first 30 characters.
    if old.name == name
        || old.name.starts_with(&format!("{name}-"))
        || in_use(&id_of(&name))
        || (cut && taken(&id_of(&name)))
    {
        // Cut so `<base>-N` fits herdr's 32. Without an issue the base is the old name itself
        // (`cl-a-2` → `cl-a-2-2`): a name cannot tell a generation from an issue number.
        let base = name.as_str();
        name = (2..)
            .map(|n| {
                let suffix = format!("-{n}");
                let cut = &base[..base.len().min(32 - suffix.len())];
                format!("{}{suffix}", cut.trim_end_matches(['-', '_']))
            })
            .find(|c| !taken(&id_of(c)))
            .expect("some generation is free");
        if let Some(why) = name_problem(&name) {
            bail!("handoff of {}: {why}", old.name);
        }
    }
    let mut level = old.level.unwrap_or(Level::Implementer);
    // A domain lead has one name for as long as its job exists (#1356): its successor works
    // under `<name>-next` and takes the name once it is up. Its brief names it by that name.
    let role = state.roles.get(&old.agent).map(|r| r.level);
    let mut called = name.clone();
    let mut takes_name = None;
    if role.unwrap_or(level) == Level::DomainLead
        && let Some(next) = state.next_id(&old.agent, &old.host, Utc::now(), taken)
    {
        called = crate::agent_id::short(&old.agent).to_string();
        name = crate::agent_id::short(&next).to_string();
        takes_name = Some(true);
        // The role stays with the name, also one declared after the spawn: the successor's own
        // would replace it there.
        level = Level::DomainLead;
    }
    // The lead it reports to now: a handoff of its own lead repoints its role (#743).
    let lead = state
        .roles
        .get(&old.agent)
        .and_then(|r| r.lead.clone())
        .or_else(|| old.lead.clone())
        .filter(|l| is_agent_id(l))
        .or_else(|| is_agent_id(&sp.by).then(|| sp.by.clone()));
    let worktree = sp
        .result()
        .and_then(|r| r.worktree.clone())
        .or_else(|| old.worktree.clone());
    // One taken in from the main checkout names no tree (#3075): its host starts the successor
    // in its own checkout of the repository.
    if worktree.is_none() && !(sp.adopted && old.in_place) {
        bail!("the agent has no worktree to hand over");
    }
    // The id's name: after a rename the record still has the old one.
    let known_as = crate::agent_id::short(&old.agent);
    // One taken in from the main checkout, or on no branch, names none (#3075), and a host starts
    // nothing on an empty one: its name, as for a spawn in place.
    let branch = match sp.branch() {
        "" => known_as,
        branch => branch,
    };
    // A linked worktree has a `.git` file; a main checkout has the folder.
    let checkout = match &worktree {
        None => Some(""),
        Some(tree) => {
            let main = Path::new(tree).join(".git").is_dir();
            main.then_some(tree.as_str())
        }
    };
    let src = std::fs::read_to_string(cfg_dir.join(&cfg.brief))
        .with_context(|| format!("read {}", cfg_dir.join(&cfg.brief).display()))?;
    let src = crate::shipped::in_force(&cfg_dir.join(&cfg.brief), src);
    // REF and TASK as `spawn` gives them (#743), unless `[vars]` or `handoff --set` does.
    let tasks = current_tasks(state, sp);
    let mut vals = cfg.vars.clone();
    let target_ref = old
        .issue
        .map_or_else(|| old.repo.clone(), |i| format!("{}#{i}", old.repo));
    vals.entry("REF".into()).or_insert(target_ref);
    if let Some(t) = tasks.first() {
        vals.entry("TASK".into()).or_insert(t.clone());
    }
    let note = match &tasks[..] {
        [_, rest @ ..] if !rest.is_empty() => {
            let also = format!("Its other tasks move to you too: {}.", rest.join(", "));
            if extra.is_empty() {
                also
            } else {
                format!("{extra}\n\n{also}")
            }
        }
        _ => extra.to_string(),
    };
    for (k, v) in [
        ("NAME", called.as_str()),
        ("KIND", to),
        ("PROGRAM", p.kind.as_str()),
        ("SLUG", old.repo.as_str()),
        ("ISSUE", &old.issue.map_or(String::new(), |i| i.to_string())),
        ("TITLE", title),
        ("BRANCH", branch),
        ("SCOPE", ""),
        ("HOST", old.host.as_str()),
        ("LEVEL", &level.to_string()),
        (
            "LEAD",
            &lead
                .as_deref()
                .map_or(String::new(), |l| lead_name(state, l)),
        ),
        ("HANDOFF", &handoff_note(known_as, &note, checkout)),
    ] {
        vals.insert(k.into(), v.to_string());
    }
    let mut brief = render(brief_body(&src), &vals)
        .map_err(|e| anyhow!("{e}: pass each with `--set KEY=VALUE`"))?;
    // Said before anything is asked of the host; the host asks again for its own multiplexer.
    if level == Level::RootCoordinator
        && let Fit::Refused(why) = coordinates(&p.kind, true)
    {
        bail!("profile {to:?}: {why}");
    }
    if let (Level::RootCoordinator, Some(m)) = (level, machine) {
        // A replacement coordinator is briefed as one: the handoff note, then the coordinator prompt.
        brief = format!(
            "{}\n\n{}",
            handoff_note(known_as, &note, checkout),
            crate::setup::coordinator_prompt(m)?
        );
    }
    let why = match extra.is_empty() {
        true => format!("handoff: {} → {to}", old.name),
        false => format!("handoff: {} → {to} ({extra})", old.name),
    };
    let agent = id_of(&name);
    Ok(SpawnRequested {
        // The successor does the same work in the same role (#2823), by another profile's
        // class where it takes one.
        class: (old.class.is_some() || crate::writers::WRITERS_ON)
            .then(|| cfg.successors_class(old.class.as_deref(), to))
            .flatten(),
        estimate: old.estimate.clone(),
        role: old.role.clone().or_else(|| {
            let role = crate::fleet_config::Role::of(level, false);
            crate::writers::WRITERS_ON.then(|| crate::fleet_config::word(role))
        }),
        expect: old.expect,
        name: name.clone(),
        agent,
        host: old.host.clone(),
        session: cfg.session.clone(),
        repo: old.repo.clone(),
        issue: old.issue,
        branch: branch.to_string(),
        profile: to.to_string(),
        brief,
        level: Some(level),
        lead,
        worktree,
        // Wire phase 1 (#640): write the old shape. An old peer refuses a spawn id here and
        // the new `handoff` field; the next release writes both.
        replaces: Some(old.agent.clone()),
        handoff: None,
        takes_name,
        in_place: old.in_place,
        // The work still needs them; another program cannot take them by name.
        mcp: if crate::program::start::claude_setup(&p.kind) {
            old.mcp.clone()
        } else {
            Vec::new()
        },
        why,
    })
}

/// The tree a handoff gives its replacement (#779).
#[derive(Debug, Clone, PartialEq)]
pub enum Tree {
    /// The agent's recorded worktree.
    Recorded,
    /// Another tree of the agent's repo (`handoff --worktree`).
    At(String),
    /// A new worktree on the agent's branch, as `spawn` makes one (`handoff --fresh`).
    Fresh,
}

/// Whether two spellings name one tree: the scan publishes git's spelling, a spawn answers the
/// canonical one. Elsewhere than the tree's host `real` keeps a path as it is.
fn same_tree(a: &str, b: &str) -> bool {
    a == b || crate::scan::real(a) == crate::scan::real(b)
}

/// The scanned tree `tree` on `host`, in whichever spelling the scan has it.
pub(crate) fn scanned_tree<'a>(
    state: &'a State,
    host: &str,
    tree: &str,
) -> Option<&'a crate::state::Worktree> {
    state
        .worktrees
        .get(&crate::state::worktree_key(host, tree))
        .or_else(|| {
            state
                .worktrees
                .values()
                .find(|w| w.state.host == host && same_tree(&w.state.path, tree))
        })
}

/// Whether `dir`, in either spelling, is `tree` or inside it.
fn within(dir: &str, tree: &str) -> bool {
    let dir = dir.trim_end_matches(" (deleted)");
    crate::scan::inside(dir, tree) || crate::scan::inside(dir, &crate::scan::real(tree))
}

/// Whether `tree` on `host` is live: on the host itself the disk says; elsewhere the host's
/// scan does. A host that reports its scan time (`host.health.scanned_at`, #801) is judged by
/// it: gone once a scan began after `landed` and the tree is not in it. An older host cannot
/// say, so two scan periods since `landed` stand in. Before either: `None`, it cannot tell.
fn tree_live(
    state: &State,
    host: &str,
    tree: &str,
    local: bool,
    landed: DateTime<Utc>,
) -> Option<bool> {
    if local {
        return Some(Path::new(tree).is_dir());
    }
    if scanned_tree(state, host, tree).is_some() {
        return Some(true);
    }
    if let Some(at) = state.hosts.get(host).and_then(|h| h.scanned_at) {
        return (at > landed).then_some(false);
    }
    let scanned = chrono::Duration::from_std(2 * crate::host::SCAN_EVERY)
        .is_ok_and(|d| Utc::now() - landed > d);
    (scanned && state.worktrees.values().any(|w| w.state.host == host)).then_some(false)
}

/// The scanned tree on `old`'s host its pane's cwd is in, if any.
fn pane_tree(state: &State, old: &SpawnRequested) -> Option<String> {
    let cwd = state.agents.get(&old.agent)?.usage.as_ref()?.cwd.clone()?;
    state
        .worktrees
        .values()
        .filter(|w| {
            w.state.host == old.host && !cwd.ends_with(" (deleted)") && within(&cwd, &w.state.path)
        })
        .map(|w| w.state.path.clone())
        .max_by_key(String::len)
}

/// Why the fold says `tree` cannot go to the replacement of `old` (#779). Only a live tree on
/// `old`'s host that a fleet spawn of its repo made (so the replacement can retire it), that no
/// other agent works in and no newer spawn holds, and that is clean unless `old` works in it.
/// `me` is the replacement, whose own pending request names the tree on the host.
pub fn handed_tree_problem(
    state: &State,
    old: &SpawnRequested,
    me: &str,
    tree: &str,
) -> Option<String> {
    let host = &old.host;
    if !Path::new(tree).is_absolute() {
        return Some(format!("{tree} is no absolute path"));
    }
    let Some(w) = scanned_tree(state, host, tree) else {
        return Some(format!("{tree} is no live worktree on {host}"));
    };
    let Some(maker) = state
        .spawns
        .values()
        .filter(|s| {
            s.request.host == *host
                && s.request.repo == old.repo
                && s.stands()
                && s.fleet_made().is_some_and(|t| same_tree(t, tree))
        })
        .max_by_key(|s| s.since)
    else {
        return Some(format!(
            "no fleet spawn of {} made {tree}, so its replacement could not retire it",
            old.repo
        ));
    };
    let works_in = |id: &str| {
        state
            .agents
            .get(id)
            .and_then(|a| a.usage.as_ref()?.cwd.as_deref())
            .is_some_and(|c| within(c, tree))
    };
    if let Some(other) = state
        .agents
        .iter()
        .find(|(id, a)| *id != &old.agent && a.host == *host && works_in(id))
    {
        return Some(format!("{} works in {tree}", short(other.0)));
    }
    // `held_by_another`'s rule, less the replacement: the maker while up, or a newer spawn
    // answered ok or not answered yet.
    let holder = state.spawns.values().find(|s| {
        let a = s.request.agent.as_str();
        let up = state.agents.contains_key(a) && state.superseded(a).is_none();
        a != old.agent
            && a != me
            && s.stands()
            && s.trees().any(|t| same_tree(t, tree))
            && (s.since > maker.since || up)
    });
    if let Some(h) = holder {
        return Some(format!("{}'s spawn holds {tree}", h.request.name));
    }
    if w.state.dirty > 0 && !works_in(&old.agent) {
        return Some(format!(
            "{tree} has {} uncommitted files and {} does not work in it",
            w.state.dirty, old.name
        ));
    }
    None
}

/// The main checkout of `repo` on `host`, as the scan names it for a tree a spawn of `repo`
/// landed in; `None` when the fold has none.
fn checkout_of(state: &State, host: &str, repo: &str) -> Option<String> {
    state
        .spawns
        .values()
        .filter(|s| s.request.host == host && s.request.repo == repo)
        .filter_map(|s| s.result().filter(|r| r.ok)?.worktree.as_deref())
        .find_map(|t| scanned_tree(state, host, t))
        .map(|w| w.state.repo.clone())
}

/// Points the handoff `req` that `handoff_request` built from `sp` at `tree`, or refuses before
/// any `spawn.requested` (#779). `local`: this runs on the agent's host, so the disk answers
/// for the recorded tree; elsewhere the host's last scan in the fold does. A gone recorded tree
/// is refused naming `--worktree` (with the pane's own tree when it may go) and `--fresh`; the
/// flags are refused while the recorded tree is live, so no tree is left without an owner.
pub fn handoff_tree(
    state: &State,
    sp: &Spawn,
    req: &mut SpawnRequested,
    tree: &Tree,
    local: bool,
) -> Result<()> {
    let old = &sp.request;
    // Taken in from the main checkout (#3075): there is no tree to look for, or to change.
    if req.in_place && req.worktree.is_none() {
        if *tree != Tree::Recorded {
            bail!(
                "{} works in the repository's main checkout: hand it over without `--worktree` or `--fresh`",
                old.name
            );
        }
        return Ok(());
    }
    let recorded = req.worktree.clone().unwrap_or_default();
    let landed = sp.answered().unwrap_or(sp.since);
    let live = tree_live(state, &old.host, &recorded, local, landed);
    match tree {
        Tree::Recorded if live == Some(false) => {
            let pane = pane_tree(state, old)
                .filter(|t| handed_tree_problem(state, old, &req.agent, t).is_none())
                .map(|t| format!(" (its pane works in {t}: `--worktree {t}`)"))
                .unwrap_or_default();
            bail!(
                "{}'s worktree {recorded} is gone, so nothing was requested: pass `--worktree <path>` for another live tree of {}{pane}, or `--fresh` for a new worktree on {}",
                old.name,
                old.repo,
                sp.branch()
            );
        }
        Tree::Recorded => return Ok(()),
        _ if live == Some(true) => bail!(
            "{}'s worktree {recorded} is live: hand it over without `--worktree` or `--fresh`",
            old.name
        ),
        Tree::At(p) => {
            if let Some(why) = handed_tree_problem(state, old, &req.agent, p) {
                bail!("--worktree: {why}");
            }
            req.worktree = Some(p.clone());
        }
        Tree::Fresh => {
            if let Some(p) = fresh_path(&recorded, &req.name)
                .filter(|p| scanned_tree(state, &old.host, p).is_some())
            {
                bail!(
                    "--fresh: {p}, where the new tree goes, is a live tree on {}",
                    old.host
                );
            }
            let checkout = checkout_of(state, &old.host, &old.repo);
            if let Some(w) = state.worktrees.values().find(|w| {
                w.state.host == old.host
                    && w.state.branch.as_deref() == Some(sp.branch())
                    && checkout.as_deref().is_none_or(|c| w.state.repo == c)
            }) {
                bail!(
                    "--fresh: {} is checked out in {}; hand that tree over with `--worktree {}` instead",
                    sp.branch(),
                    w.state.path,
                    w.state.path
                );
            }
            req.worktree = None;
        }
    }
    req.in_place = false;
    Ok(())
}

/// Where a fresh handoff's tree goes (#779): beside the replaced agent's gone tree, named for
/// the replacement. herdr's default path for the branch is the gone tree's own, and herdr
/// answers a create there with the workspace still open on it: the replaced agent's.
pub(crate) fn fresh_handoff_path(target: &Spawn, r: &SpawnRequested) -> Option<String> {
    let gone = target
        .result()
        .and_then(|x| x.worktree.as_deref())
        .or(target.request.worktree.as_deref())?;
    fresh_path(gone, &r.name)
}

/// `name`'s tree beside the gone tree `gone`.
fn fresh_path(gone: &str, name: &str) -> Option<String> {
    let path = Path::new(gone).parent()?.join(name);
    Some(path.to_string_lossy().into_owned())
}

/// The request a host's handoff of `sp` to `to` writes, built from the repo's own checkout;
/// also the HANDOFF? ring's proof that the command it suggests will work (#743).
pub async fn host_handoff_request(
    host: &Host,
    state: &State,
    sp: &Spawn,
    to: &str,
    extra: &str,
) -> Result<SpawnRequested> {
    let here = Here {
        host: &host.cfg.host,
        session: &host.cfg.session,
        checkouts: &host.cfg.checkouts_now()?,
        config_dir: host.cfg.config_dir.as_deref(),
    };
    here.request(state, sp, to, extra, &task_title(state, sp).await)
}

/// What a machine answers a handoff request with: its checkouts and its own config.
pub(crate) struct Here<'a> {
    pub host: &'a str,
    /// For a fleet.toml that takes its session from the environment.
    pub session: &'a str,
    pub checkouts: &'a std::collections::BTreeMap<String, std::path::PathBuf>,
    pub config_dir: Option<&'a Path>,
}

impl Here<'_> {
    /// Why a handover of the lead `agent` to its own profile would be refused here: the one
    /// check behind a `ROTATE` ring and `doctor`'s line (#2791). No task title: it only goes
    /// into the brief, and the host asks this at every pass, so GitHub is not asked for it.
    pub(crate) fn own_handover_refusal(&self, state: &State, agent: &str) -> Option<String> {
        let Some(sp) = state.spawn_of(agent) else {
            return Some(format!(
                "it has no spawn record; its lead, the coordinator or a person gives it one with `agent-fleet take-in {} --profile <profile>`",
                short(agent)
            ));
        };
        let built = self.request(state, sp, &sp.request.profile, "", "");
        built.err().map(|e| format!("{e:#}"))
    }

    /// The request of a handoff of `sp` to `to` made on this machine, or why it is refused.
    /// `title` only goes into the brief.
    pub(crate) fn request(
        &self,
        state: &State,
        sp: &Spawn,
        to: &str,
        extra: &str,
        title: &str,
    ) -> Result<SpawnRequested> {
        let checkout = self
            .checkouts
            .get(&sp.request.repo)
            .ok_or_else(|| no_checkout(&sp.request.repo))?;
        let (mut cfg, cfg_dir) = load_in(checkout, self.config_dir)?;
        // A host told its session by flag has none in its environment for fleet.toml to take.
        if cfg.session.is_empty() {
            self.session.clone_into(&mut cfg.session);
        }
        let mut req =
            handoff_request(state, &cfg, &cfg_dir, sp, to, extra, title, self.config_dir)?;
        canonicalize_worktree_at_writer(&mut req, self.host);
        if let Some(level) = req.level {
            // Its predecessor's lead goes over to it, so the predecessor is who is asked about.
            let standing = crate::roles::standing(state, &req.repo, &sp.request.agent);
            req.brief = crate::roles::with_role(
                req.brief,
                level,
                standing,
                self.config_dir,
                Some(checkout.as_path()),
            )?;
        }
        // This host holds the tree: a gone one fails here, so the HANDOFF? ring names the way
        // through instead of a plain `handoff` that would fail (#779).
        handoff_tree(state, sp, &mut req, &Tree::Recorded, true)?;
        if state.agents.contains_key(&req.agent) {
            bail!("{} is already up", req.agent);
        }
        Ok(req)
    }
}

/// The `spawn.requested` handing `sp`'s agent over to profile `to`: the agent's repo, issue,
/// branch and existing worktree, with `replaces` naming it. Profiles and the brief come from
/// the repo's OWN checkout, like every handoff.
pub async fn hand_off(
    host: &Host,
    state: &State,
    old_spawn: &str,
    sp: &Spawn,
    to: &str,
    extra: &str,
    cause: crate::handoff::Why,
) -> Result<()> {
    hand_off_noting(
        host,
        state,
        old_spawn,
        sp,
        to,
        extra,
        cause,
        |_| Ok(()),
        |_| {},
    )
    .await
}

/// [`hand_off`] with `note` told the request's id before the request is written, so that what
/// it records is there when the request is carried out. Its error writes nothing. `refused` is
/// told the id of a request the hub refused, which is then not written.
#[allow(clippy::too_many_arguments)]
pub async fn hand_off_noting(
    host: &Host,
    state: &State,
    old_spawn: &str,
    sp: &Spawn,
    to: &str,
    extra: &str,
    cause: crate::handoff::Why,
    note: impl FnOnce(&str) -> Result<()>,
    refused: impl FnOnce(&str),
) -> Result<()> {
    // `state` is the pass's snapshot; an earlier initiator of the same pass may have written
    // since. The replica has that write.
    if let Ok(v) = host.view()
        && let Some(old) = v.state.spawns.get(old_spawn)
        && !crate::handoff::may_request(&old.handoff, cause)
    {
        if matches!(old.handoff, crate::handoff::Handoff::Suggested { .. }) {
            bail!("its lead was already asked to hand it off");
        }
        return Ok(());
    }
    let mut req = host_handoff_request(host, state, sp, to, extra).await?;
    // Only the release handoff names its cause on the wire (#566); the others keep the old
    // shape, which an older peer reads (wire phase 1).
    if cause == crate::handoff::Why::Release {
        req.handoff = Some(cause);
    }
    // The envelope's project is the original request's, so the task id it feeds is the same
    // convention the requester used.
    let envelope = Envelope::new(
        host.actor(),
        &sp.project,
        Known::SpawnRequested(Box::new(req)),
    );
    note(&envelope.id)?;
    let id = envelope.id.clone();
    match host.publish_outcome(envelope).await {
        crate::host::PublishOutcome::Written { .. } => Ok(()),
        // The hub's status and text, or the transport error: the HANDOFF? ring and log name it.
        crate::host::PublishOutcome::Refused(why) => {
            refused(&id);
            bail!("the handoff spawn.requested was not written: {why}")
        }
        // The answer may be what was lost: the request may be in the log.
        crate::host::PublishOutcome::Unwritten(why) => {
            bail!("the handoff spawn.requested was not written: {why}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn::tests::{
        CFG, OLD_SPAWN, actor, cfg, checkout, fold_replacement_success, gone_tree, handed,
        host_actor, replacement_answered, req, run_act, scanned, spawn_of, spawned_old, up_in,
    };

    /// #2791: a profile's pin says where a new agent of it starts.
    #[test]
    fn a_pin_keeps_only_another_profile_from_a_handover() {
        let pinned =
            cfg(&CFG.replace("[profiles.sonnet]", "[profiles.sonnet]\nhost = \"other\"")).unwrap();
        assert_eq!(pinned_away(&pinned, "sonnet", "sonnet", "h"), None);
        assert_eq!(pinned_away(&pinned, "devin", "sonnet", "h"), Some("other"));
        assert_eq!(pinned_away(&pinned, "devin", "sonnet", "other"), None);
    }

    /// #3075: the first handover of a taken-in agent to another profile, by `--to` or by the
    /// fallback, is a person's where that profile may ask less.
    #[test]
    fn a_first_handover_to_a_profile_that_asks_less_is_a_persons() {
        let toml = r#"
            session = "s"
            brief = "b.md"
            [profiles.careful]
            kind = "claude"
            args = ["--permission-mode", "acceptEdits"]
            prefix = "c-"
            fallback = "free"
            [profiles.same]
            kind = "claude"
            args = ["--model", "opus", "--permission-mode", "acceptEdits"]
            prefix = "m-"
            [profiles.free]
            kind = "claude"
            args = ["--dangerously-skip-permissions"]
            prefix = "f-"
            [profiles.env]
            kind = "claude"
            args = ["--permission-mode", "acceptEdits"]
            prefix = "e-"
            env = { CLAUDE_CONFIG_DIR = "~/.claude-b" }
            [profiles.file]
            kind = "claude"
            args = ["--permission-mode", "acceptEdits"]
            prefix = "k-"
            env_file = { KEY = "/k" }
            [profiles.unset]
            kind = "claude"
            args = ["--permission-mode", "acceptEdits"]
            prefix = "u-"
            unset_env = ["CLAUDE_CONFIG_DIR"]
            [profiles.other]
            kind = "codex"
            prefix = "o-"
            [[rules]]
            profile = "careful"
        "#;
        let c = cfg(toml).unwrap();
        let mut r = req(Some("/w".into()));
        r.profile = "careful".into();
        let mut sp = spawn_of(r);
        sp.adopted = true;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "x").unwrap();
        let ask = |sp: &Spawn, to: Option<&str>| {
            let to = handoff_to(&c, "careful", to, false).unwrap();
            handoff_request(&State::default(), &c, dir.path(), sp, &to, "", "", None)
        };
        for (to, refused) in [
            (Some("careful"), false),
            (Some("same"), false),
            (Some("free"), true),
            (Some("other"), true),
            (Some("env"), true),
            (Some("file"), true),
            (Some("unset"), true),
            // The fallback, which is `free`.
            (None, true),
        ] {
            let got = ask(&sp, to);
            assert_eq!(got.is_err(), refused, "{to:?}: {got:?}");
            if let Err(e) = got {
                assert!(e.to_string().contains("only a person"), "{e:#}");
            }
        }
        may_change_profile(&c, &sp, "free", || Ok(())).unwrap();
        // Its successor's record is a spawn's.
        sp.adopted = false;
        ask(&sp, None).unwrap();
    }

    /// #3075: an agent taken in from the main checkout has no tree of its own to hand over, and
    /// is told of none; a chat of T3 Code is not handed over at all.
    #[test]
    fn a_handover_from_the_main_checkout_names_no_tree_and_a_chat_is_refused() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "@@HANDOFF@@").unwrap();
        let mut r = req(None);
        r.in_place = true;
        r.profile = "sonnet".into();
        let mut sp = spawn_of(r);
        let ask =
            |s: &State, sp: &Spawn| handoff_request(s, &c, dir.path(), sp, "sonnet", "", "", None);
        let mut s = State::default();
        let why = ask(&s, &sp).unwrap_err().to_string();
        assert!(why.contains("no worktree to hand over"), "{why}");
        sp.adopted = true;
        let mut out = ask(&s, &sp).unwrap();
        assert_eq!((out.in_place, &out.worktree), (true, &None));
        let mut none = sp.clone();
        none.request.branch = String::new();
        assert_eq!(ask(&s, &none).unwrap().branch, sp.request.name);
        let said = "you run where it did, in the repository's main checkout, not a fresh worktree";
        assert!(out.brief.contains(said), "{}", out.brief);
        handoff_tree(&s, &sp, &mut out, &Tree::Recorded, true).unwrap();
        for tree in [Tree::Fresh, Tree::At("/w".into())] {
            let e = handoff_tree(&s, &sp, &mut out, &tree, true).unwrap_err();
            assert!(e.to_string().contains("main checkout"), "{e:#}");
        }
        let mut chat = crate::spawn::tests::live_agent();
        chat.pane = Some("t3chat-x".into());
        s.agents.insert(sp.request.agent.clone(), chat);
        let why = ask(&s, &sp).unwrap_err().to_string();
        assert!(why.contains("a chat of T3 Code"), "{why}");
    }

    /// #545: the replacement still inherits open work the replaced agent owned when its own
    /// `agent.down` folded first: the release makes it an orphan of that owner, not free work.
    #[test]
    fn a_handoff_moves_tasks_released_when_the_replaced_agent_went_down() {
        let old_agent = "agent:h/s/dv-7";
        let task = "task:r/7";
        let mut s = State::default();
        for e in spawned_old(old_agent) {
            s.apply(&e);
        }
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::AgentUp(crate::event::AgentUp {
                    agent: old_agent.into(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    state: AgentState::Working,
                    pane: Some("w9:p1".into()),
                }),
            )
            .into_event(),
        );
        s.apply(
            &Envelope::new(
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
            .into_event(),
        );
        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.issue = None;
        r.replaces = Some(old_agent.into());
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        s.apply(&asked);
        // The down lands while the replacement is still spawning: exactly the order that
        // releases the task before `handoff_moves` reads the state.
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::AgentDown(AgentDown {
                    agent: old_agent.into(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        );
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
                }),
            )
            .re(&asked.id)
            .into_event(),
        );
        assert_eq!(s.tasks[task].owner(), None, "agent.down released it");
        assert_eq!(handoff_moves(&s, &r).tasks, [task]);
    }

    /// A release still names the replaced agent as the orphan's last owner: it is part of the
    /// work the replacement inherits, however the release came about.
    #[test]
    fn a_handoff_takes_an_orphan_whose_last_owner_is_the_replaced_agent() {
        let old_agent = "agent:h/s/dv-7";
        let task = "task:r/7";
        let mut s = State::default();
        for e in spawned_old(old_agent) {
            s.apply(&e);
        }
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::AgentUp(crate::event::AgentUp {
                    agent: old_agent.into(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    state: AgentState::Working,
                    pane: Some("w9:p1".into()),
                }),
            )
            .into_event(),
        );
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
        fold_replacement_success(&mut s, &r);
        assert_eq!(s.tasks[task].owner(), None);
        assert_eq!(handoff_moves(&s, &r).tasks, [task]);
    }

    /// #746: the skew window is five minutes before the incarnation: an orphan released
    /// exactly at its edge is unknown work; one second earlier is provably earlier.
    #[test]
    fn the_skew_window_boundary_is_unknown_inside_and_absent_outside() {
        let (s, r, task) = crate::spawn::tests::earlier_orphan_state(300);
        assert_eq!(handoff_moves(&s, &r).unknown, [task]);
        let (s, r, _) = crate::spawn::tests::earlier_orphan_state(301);
        assert!(handoff_moves(&s, &r).unknown.is_empty());
    }

    /// An orphan belongs to the incarnation that released it. A same-id later incarnation's
    /// handoff does not gather work an earlier one left behind.
    #[test]
    fn a_handoff_does_not_move_an_orphan_released_before_the_replaced_incarnation() {
        let old_agent = "agent:h/s/dv-7";
        let task = "task:r/7";
        let t0 = Utc::now();
        let mut first = spawned_old(old_agent);
        first[0].ts = t0;
        first[1].ts = t0 + chrono::Duration::seconds(1);
        let mut second = spawned_old(old_agent);
        second[0].ts = t0 + chrono::Duration::seconds(10);
        second[1].ts = t0 + chrono::Duration::seconds(11);
        let up = Envelope::new(
            host_actor(),
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: old_agent.into(),
                host: "h".into(),
                kind: Some("devin".into()),
                state: AgentState::Working,
                pane: Some("w9:p1".into()),
            }),
        )
        .into_event();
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
        let mut release = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old_agent.into(),
            },
            "p",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .task(task)
        .re(&assigned.id)
        .into_event();
        release.ts = t0 + chrono::Duration::seconds(3);
        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.issue = None;
        r.replaces = Some(old_agent.into());
        let mut asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        asked.ts = t0 + chrono::Duration::seconds(12);
        let mut answered = replacement_answered(&asked, &r);
        answered.ts = t0 + chrono::Duration::seconds(13);

        let mut s = State::default();
        for e in first
            .into_iter()
            .chain([up, assigned, release])
            .chain(second)
            .chain([asked, answered])
        {
            s.apply(&e);
        }
        assert_eq!(s.tasks[task].owner(), None);
        let scan = handoff_moves(&s, &r);
        assert!(
            scan.tasks.is_empty(),
            "the orphan was released before the incarnation being replaced"
        );
        assert_eq!(
            scan.unknown,
            [task],
            "the same shape clock skew can produce is unknown work, not a clean empty list"
        );
    }

    #[test]
    fn a_handoff_does_not_move_an_orphan_whose_last_owner_is_someone_else() {
        let old_agent = "agent:h/s/dv-7";
        let other = "agent:h/s/other";
        let task = "task:r/7";
        let mut s = State::default();
        for e in spawned_old(old_agent) {
            s.apply(&e);
        }
        let assigned = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: other.into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: other.into(),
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
                    id: other.into(),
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
        fold_replacement_success(&mut s, &r);
        assert!(handoff_moves(&s, &r).tasks.is_empty());
    }

    /// A handoff of `old` (spawned as `name`) to `to`, with `old` up and each of `renamed`
    /// (scratch name, agent now) folded: the new agent's id, and the hub's answer to it.
    fn handed_over(
        old: &str,
        name: &str,
        to: &str,
        level: Level,
        renamed: &[(&str, &str)],
    ) -> (String, Option<String>) {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "@@HANDOFF@@").unwrap();
        let mut r = req(Some("/w/x".into()));
        (r.name, r.agent, r.level) = (name.into(), old.into(), Some(level));
        r.issue = Some(5);
        let mut s = State::default();
        s.follows_successions("h", true);
        for agent in std::iter::once(old).chain(renamed.iter().map(|(_, now)| *now)) {
            up_in(&mut s, agent, "w1:p1", Path::new("/w/x"));
        }
        for (was, now) in renamed {
            s.renamed.insert((*was).into(), (*now).into());
        }
        let out = handoff_request(&s, &c, dir.path(), &spawn_of(r), to, "", "t", None).unwrap();
        let agent = out.agent.clone();
        let asked = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(out))).into_event();
        (agent, s.refuses_old_name(&asked))
    }

    /// #1634: a lead's successor is spawned as `<name>-next` and renamed, so its scratch keeps
    /// that name. The next handoff takes another.
    #[test]
    fn a_leads_second_handoff_takes_a_name_the_hub_accepts() {
        let lead = "agent:h/s/ui-lead";
        let renamed = [("agent:h/s/ui-lead-next", lead)];
        let (agent, refused) = handed_over(lead, "ui-lead", "sonnet", Level::DomainLead, &renamed);
        assert_eq!(refused, None, "{agent}");
        assert_eq!(agent, "agent:h/s/ui-lead-next-2");
    }

    /// #1634: the name made from the issue is the one the renamed agent itself was spawned with.
    #[test]
    fn a_renamed_implementers_handoff_takes_a_name_the_hub_accepts() {
        let foo = "agent:h/s/foo";
        let level = Level::Implementer;
        let (agent, refused) = handed_over(foo, "s-5", "sonnet", level, &[("agent:h/s/s-5", foo)]);
        assert_eq!(refused, None, "{agent}");
    }

    /// #1634: handed to another profile, the name made from the issue can be the scratch name
    /// of a renamed agent that is still up; `taken` is asked of it too.
    #[test]
    fn a_handoffs_first_name_is_not_a_running_agents_scratch_name() {
        let level = Level::Implementer;
        let renamed = [("agent:h/s/s-5", "agent:h/s/foo")];
        let (agent, refused) = handed_over("agent:h/s/dv-5", "dv-5", "sonnet", level, &renamed);
        assert_eq!(refused, None, "{agent}");
    }

    /// #743: an agent spawned with `--title`, whose work is now two tasks of another project,
    /// is handed off: REF and TASK come from its repo and its tasks, the note names the other
    /// task, its lead is the one its role names now, and a token nothing gives names `--set`.
    #[test]
    fn a_title_agents_handoff_fills_ref_and_task_from_its_tasks() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let brief = "@@REF@@ | @@TASK@@ | @@TITLE@@ | @@LEAD@@\n@@HANDOFF@@";
        std::fs::write(dir.path().join("b.md"), brief).unwrap();
        let mut r = req(Some("/w/dv-demo".into()));
        r.issue = None;
        r.name = "dv-demo".into();
        r.agent = "agent:h/s/dv-demo".into();
        let mut s = State::default();
        for (id, title) in [("task:default/b", "label"), ("task:default/a", "demo")] {
            s.tasks.insert(
                id.into(),
                crate::state::task_for_test(
                    "default",
                    title,
                    crate::event::TaskState::Working,
                    Some(r.agent.clone()),
                    Utc::now(),
                ),
            );
        }
        s.roles.insert(
            r.agent.clone(),
            crate::state::Role {
                level: Level::Implementer,
                lead: Some("agent:h/s/new-lead".into()),
                domain: None,
                by: "host:h".into(),
                since: Utc::now(),
            },
        );
        let sp = spawn_of(r);
        let out = handoff_request(&s, &c, dir.path(), &sp, "sonnet", "", "demo", None).unwrap();
        let first = out.brief.lines().next().unwrap();
        assert_eq!(first, "o/r | task:default/a | demo | agent:h/s/new-lead");
        assert!(
            out.brief
                .contains("Its other tasks move to you too: task:default/b."),
            "{}",
            out.brief
        );
        assert_eq!(out.lead.as_deref(), Some("agent:h/s/new-lead"));
        assert_eq!(out.why, "handoff: dv-demo → sonnet");
        // `--set` wins over what the tasks give.
        let mut c2 = cfg(CFG).unwrap();
        c2.vars.insert("TASK".into(), "task:default/other".into());
        let out = handoff_request(&s, &c2, dir.path(), &sp, "sonnet", "", "", None).unwrap();
        assert!(
            out.brief.contains("| task:default/other |"),
            "{}",
            out.brief
        );
        // A token nothing gives names the flag that would.
        std::fs::write(dir.path().join("b.md"), "@@FOO@@").unwrap();
        let e = handoff_request(&s, &c, dir.path(), &sp, "sonnet", "", "", None).unwrap_err();
        assert!(
            format!("{e:#}").contains("no value for FOO: pass each with `--set KEY=VALUE`"),
            "{e:#}"
        );
    }

    /// #474: a handoff's replacement takes over the replaced agent's open tasks, also one an
    /// issue-less spawn names none of, and its lead is told `<old> → <new>`.
    #[test]
    fn a_handoff_moves_the_old_agents_tasks_and_tells_the_lead_both_names() {
        let mut s = State::default();
        let by = |id: &str, task: &str, body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: id.into(),
                },
                "p",
                body,
            )
            .task(task)
            .into_event()
        };
        let assign = |to: &str| {
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: to.into(),
                lead: None,
            })
        };
        for (t, owner) in [
            ("task:r/7", "agent:h/s/dv-7"),
            ("task:r/8", "agent:h/s/dv-7"),
            ("task:r/9", "agent:h/s/other"),
        ] {
            s.apply(&by(owner, t, assign(owner)));
        }
        s.apply(&by(
            "agent:h/s/dv-7",
            "task:r/8",
            Known::TaskState(crate::event::TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        ));
        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.issue = None;
        r.replaces = Some("agent:h/s/dv-7".into());
        r.why = "3 compactions".into();
        for e in spawned_old("agent:h/s/dv-7") {
            s.apply(&e);
        }
        fold_replacement_success(&mut s, &r);
        assert_eq!(handoff_moves(&s, &r).tasks, ["task:r/7"]);
        assert_eq!(
            handoff_attempts(&s, &handoff_moves(&s, &r).tasks),
            [(
                "task:r/7".to_string(),
                s.tasks["task:r/7"].attempt().map(str::to_string)
            )]
        );
        // The spawn's own task: taken when open and unowned; never reopened when finished
        // or someone else's.
        r.issue = Some(10);
        s.apply(&by("agent:h/s/x", "task:r/10", assign("agent:h/s/x")));
        assert_eq!(handoff_moves(&s, &r).tasks, ["task:r/7"], "someone else's");
        s.apply(&by(
            "agent:h/s/x",
            "task:r/10",
            Known::TaskUnassigned(crate::event::TaskUnassigned { reason: None }),
        ));
        assert_eq!(handoff_moves(&s, &r).tasks, ["task:r/7", "task:r/10"]);
        s.apply(&by(
            "agent:h/s/x",
            "task:r/10",
            Known::TaskState(crate::event::TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        ));
        assert_eq!(
            handoff_moves(&s, &r).tasks,
            ["task:r/7"],
            "finished, unowned"
        );
        r.issue = Some(8);
        assert_eq!(handoff_moves(&s, &r).tasks, ["task:r/7"], "finished");
        r.issue = None;
        assert!(handoff_moves(&s, &req(None)).tasks.is_empty(), "no handoff");
        let m = handoff_tell_result(&r, "agent:h/s/me", &[], &[], true, true, "agent:h/s/dv-7")
            .unwrap();
        assert_eq!(
            (m.to.as_str(), m.kind.as_str()),
            ("agent:h/s/me", "HANDOFF")
        );
        assert!(m.text.contains("dv-7 → dv-7-2"), "{}", m.text);
        assert!(m.text.contains("3 compactions"), "{}", m.text);
        // #477: a real handoff's why starts with the old name again: said once.
        r.why = "handoff: dv-7 → claude (3 compactions)".into();
        let m = handoff_tell_result(&r, "agent:h/s/me", &[], &[], true, true, "agent:h/s/dv-7")
            .unwrap();
        assert!(
            m.text
                .starts_with("dv-7 → dv-7-2, profile claude (3 compactions). "),
            "{}",
            m.text
        );
        assert!(
            handoff_tell_result(
                &req(None),
                "agent:h/s/me",
                &[],
                &[],
                true,
                true,
                "agent:h/s/dv-7"
            )
            .is_none()
        );
        // An unverified start: the tasks moved, the old agent stays, and the tell says both.
        let m = handoff_tell_result(&r, "agent:h/s/me", &[], &[], true, false, "agent:h/s/dv-7")
            .unwrap();
        assert!(
            m.text.contains("could not be verified")
                && m.text.contains("tasks moved to dv-7-2")
                && m.text.contains("retire agent:h/s/dv-7 --pane-only")
                && !m.text.contains("no task was moved"),
            "{}",
            m.text
        );
    }

    /// #1356: a successor that has the name is addressed as the agent before it was.
    #[test]
    fn a_lead_that_kept_its_name_is_announced_as_the_same_agent() {
        let mut r = req(None);
        r.name = "ui-lead".into();
        r.agent = "agent:h/s/ui-lead".into();
        r.replaces = Some("agent:h/s/ui-lead-prev".into());
        r.why = "handoff: ui-lead → claude".into();
        let old = "agent:h/s/ui-lead-prev";
        let m = handoff_tell_result(&r, "agent:h/s/me", &[], &[], true, true, old).unwrap();
        assert_eq!(
            m.text,
            "ui-lead runs in a fresh session (ui-lead → claude). Its name, tasks, tells and agents are the same; address it as before."
        );
    }

    /// #1381: the retire it advises names the old session's id to come, never the lead's.
    #[test]
    fn a_lead_whose_name_is_still_moving_is_never_advised_to_be_retired() {
        let mut r = req(None);
        r.name = "ui-lead-next".into();
        r.why = "handoff: ui-lead → claude".into();
        let (name, prev) = ("agent:h/s/ui-lead", "agent:h/s/ui-lead-prev");
        let m = name_pending_tell(&r, "agent:h/s/me", name, prev, true);
        assert!(m.text.contains("Address it as ui-lead all along"));
        let retire = "`agent-fleet retire agent:h/s/ui-lead-prev --pane-only`";
        assert!(m.text.contains(retire), "{}", m.text);
        assert_eq!(m.text.matches("retire").count(), 1, "{}", m.text);
        let m = name_pending_tell(&r, "agent:h/s/me", name, prev, false);
        assert!(!m.text.contains("retire"), "{}", m.text);
    }

    #[test]
    fn a_spawn_request_written_on_its_host_canonicalizes_its_tree() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let spelling = link.to_str().unwrap().to_string();
        let canonical = crate::scan::real(&spelling);
        assert_ne!(spelling, canonical, "control: the link is another spelling");

        let mut r = req(Some(spelling.clone()));
        canonicalize_worktree_at_writer(&mut r, "h");

        assert_eq!(r.worktree.as_deref(), Some(canonical.as_str()));
    }

    /// #912: the request the host writes for an agent in a borrowed worktree is one the hub's
    /// handoff table accepts, as it accepts the CLI's.
    #[test]
    fn the_hub_accepts_the_hosts_handoff_of_an_agent_in_a_borrowed_tree() {
        let old_agent = "agent:h/s/dv-7";
        let mut s = State::default();
        for e in spawned_old(old_agent) {
            s.apply(&e);
        }
        let mut sp = s.spawns.values().next().unwrap().clone();
        sp.request.worktree = Some("/borrowed/tree".into());
        let mut r = handed(&s, &sp);
        r.replaces = Some(old_agent.into());
        let e = Envelope::new(host_actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        assert_eq!(s.refuses_handoff_request(&e), None);
    }

    #[tokio::test]
    async fn a_hand_off_written_by_its_host_canonicalizes_the_tree_it_hands_on() {
        let dir = tempfile::tempdir().unwrap();
        checkout(dir.path());
        std::fs::write(dir.path().join("co/.agent-fleet/b.md"), "do @@NAME@@").unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let spelling = link.to_str().unwrap().to_string();
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut old = req(Some(spelling));
        old.issue = None;
        let mut sp = spawn_of(old.clone());
        sp.set_result_for_test(Some(SpawnResult {
            branch: None,
            agent: old.agent.clone(),
            ok: true,
            pane: Some("w:1".into()),
            worktree: old.worktree.clone(),
            error: None,
        }));

        hand_off(
            &host,
            &State::default(),
            OLD_SPAWN,
            &sp,
            "sonnet",
            "",
            crate::handoff::Why::Manual,
        )
        .await
        .unwrap();

        let got = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::SpawnRequested(r)) => Some(r.worktree.clone()),
                _ => None,
            })
            .flatten()
            .unwrap();
        assert_eq!(got, crate::scan::real(&link.to_string_lossy()));
    }

    /// #779: the holding host refuses a handoff to a gone tree before any `spawn.requested`,
    /// naming `--worktree` (with the pane's live tree) and `--fresh`.
    #[tokio::test]
    async fn a_handoff_whose_tree_is_gone_is_refused_before_any_request() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, live, _gone, sp, s) = gone_tree(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;

        let e = hand_off(
            &host,
            &s,
            OLD_SPAWN,
            &sp,
            "sonnet",
            "",
            crate::handoff::Why::Manual,
        )
        .await
        .unwrap_err();

        let e = format!("{e:#}");
        assert!(e.contains("is gone, so nothing was requested"), "{e}");
        assert!(e.contains("`--fresh`"), "{e}");
        assert!(
            e.contains(&format!("`--worktree {}`", live.display())),
            "{e}"
        );
        let requested = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .any(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_))));
        assert!(!requested, "no spawn.requested was written");
    }

    /// #779 C1: away from the agent's host the fold's scan proves the tree gone, once the host
    /// has scanned since the spawn landed; before that it cannot tell and the host decides.
    #[test]
    fn a_handoff_from_another_host_reads_the_gone_tree_from_the_hosts_scan() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, _live, _gone, sp, s) = gone_tree(dir.path());
        let mut r = handed(&s, &sp);
        let e = handoff_tree(&s, &sp, &mut r, &Tree::Recorded, false).unwrap_err();
        assert!(
            format!("{e:#}").contains("is gone, so nothing was requested"),
            "{e:#}"
        );

        let mut young = sp.clone();
        young.set_answered_for_test(Some(Utc::now()));
        handoff_tree(&s, &young, &mut r, &Tree::Recorded, false).unwrap();
    }

    /// #801: a host that reports its scan time proves the tree gone as soon as a scan began after
    /// the spawn landed, inside the first scan window; a scan from before cannot tell.
    #[test]
    fn a_reported_scan_time_closes_the_first_scan_window() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, _live, _gone, sp, mut s) = gone_tree(dir.path());
        let mut young = sp.clone();
        let landed = Utc::now() - chrono::Duration::seconds(30);
        young.set_answered_for_test(Some(landed));
        let mut r = handed(&s, &young);
        let mut host = crate::spawn::tests::machine_host(0.0);
        host.scanned_at = Some(landed - chrono::Duration::seconds(5));
        s.hosts.insert("h".into(), host.clone());
        handoff_tree(&s, &young, &mut r, &Tree::Recorded, false).unwrap();

        host.scanned_at = Some(landed + chrono::Duration::seconds(5));
        s.hosts.insert("h".into(), host);
        let e = handoff_tree(&s, &young, &mut r, &Tree::Recorded, false).unwrap_err();
        assert!(
            format!("{e:#}").contains("is gone, so nothing was requested"),
            "{e:#}"
        );
    }

    /// #779 I2/I3: `--worktree` takes only a live tree a fleet spawn of the repo made, that no
    /// other agent works in or a newer spawn holds, and that is clean unless the agent works in
    /// it; the pane suggestion obeys the same rule. Any host can tell: the fold answers.
    #[test]
    fn handoff_worktree_takes_only_a_fleet_tree_nobody_else_holds() {
        let dir = tempfile::tempdir().unwrap();
        let (co, live, _gone, sp, s) = gone_tree(dir.path());
        let at = |s: &State, p: &Path| {
            let mut r = handed(s, &sp);
            handoff_tree(s, &sp, &mut r, &Tree::At(p.to_string_lossy().into()), false)
                .map(|()| r.worktree.clone())
                .map_err(|e| format!("{e:#}"))
        };
        assert_eq!(at(&s, &live), Ok(Some(live.to_string_lossy().into())));
        // Another spelling of the same tree (a symlink) is the same tree on its host.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&live, &link).unwrap();
        assert!(at(&s, &link).is_ok(), "{:?}", at(&s, &link));
        // `live` dirty is still the agent's own; elsewhere it would not be.
        let mut dirty = s.clone();
        scanned(&mut dirty, &co, &live, "other", 3);
        assert!(at(&dirty, &live).is_ok());
        up_in(&mut dirty, "agent:h/s/dv-7", "w:9", &co);
        let e = at(&dirty, &live).unwrap_err();
        assert!(
            e.contains("3 uncommitted files and dv-7 does not work in it"),
            "{e}"
        );

        let refused = |s: &State, p: &Path, why: &str| {
            let e = at(s, p).unwrap_err();
            assert!(e.contains(why), "{p:?}: {e}");
        };
        refused(&s, Path::new("live"), "is no absolute path");
        refused(&s, &dir.path().join("nowhere"), "is no live worktree on h");
        // The main checkout, a hand-made tree, another clone: no fleet spawn made them.
        refused(&s, &co, "no fleet spawn of o/r made");
        let mut other = s.clone();
        up_in(&mut other, "agent:h/s/x", "w:5", &live.join("src"));
        refused(&other, &live, "x works in");
        let mut newer = s.clone();
        let mut n = req(Some(live.to_string_lossy().into()));
        n.name = "s-9".into();
        n.agent = "agent:h/s/s-9".into();
        newer.spawns.insert("01NEWER".into(), spawn_of(n));
        refused(&newer, &live, "s-9's spawn holds");
        // The pane suggestion drops a tree `--worktree` would refuse.
        let mut r = handed(&other, &sp);
        let e = handoff_tree(&other, &sp, &mut r, &Tree::Recorded, true).unwrap_err();
        assert!(!format!("{e:#}").contains("its pane works in"), "{e:#}");
    }

    /// #779 minor: the flags are refused while the recorded tree is live, so neither leaves it
    /// without an owner.
    #[test]
    fn handoff_flags_are_refused_while_the_recorded_tree_is_live() {
        let dir = tempfile::tempdir().unwrap();
        let (co, live, gone, sp, mut s) = gone_tree(dir.path());
        scanned(&mut s, &co, &gone, "dv-7", 0);
        for tree in [Tree::Fresh, Tree::At(live.to_string_lossy().into())] {
            let mut r = handed(&s, &sp);
            let e = handoff_tree(&s, &sp, &mut r, &tree, false).unwrap_err();
            assert!(
                format!("{e:#}").contains("is live: hand it over without"),
                "{e:#}"
            );
        }
    }

    /// #779 I4: `--fresh` is refused while the agent's branch is checked out in a live tree.
    #[test]
    fn handoff_fresh_is_refused_while_the_branch_is_checked_out() {
        let dir = tempfile::tempdir().unwrap();
        let (co, live, _gone, sp, mut s) = gone_tree(dir.path());
        // The same branch name in another repo's tree on the host is no hold.
        let other = dir.path().join("other-repo");
        scanned(&mut s, &other, &other.join("dv-7"), "dv-7", 0);
        let mut r = handed(&s, &sp);
        handoff_tree(&s, &sp, &mut r, &Tree::Fresh, false).unwrap();
        assert_eq!((r.worktree, r.in_place), (None, false));
        scanned(&mut s, &co, &live, "dv-7", 0);
        let mut r = handed(&s, &sp);
        let e = handoff_tree(&s, &sp, &mut r, &Tree::Fresh, false).unwrap_err();
        assert!(
            format!("{e:#}").contains("--fresh: dv-7 is checked out in"),
            "{e:#}"
        );
    }

    #[test]
    fn a_spawn_request_written_elsewhere_keeps_its_tree_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let spelling = link.to_str().unwrap().to_string();

        let mut r = req(Some(spelling.clone()));
        canonicalize_worktree_at_writer(&mut r, "elsewhere");

        assert_eq!(r.worktree.as_deref(), Some(spelling.as_str()));
    }

    #[test]
    fn a_handed_off_root_coordinator_is_briefed_as_one() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "implementer brief").unwrap();
        let machine = tempfile::tempdir().unwrap();
        crate::setup::init(machine.path(), &["claude"]).unwrap();
        let mut r = req(Some("/w".into()));
        r.level = Some(Level::RootCoordinator);
        let sp = spawn_of(r);
        let go = |m: Option<&Path>| {
            handoff_request(&State::default(), &c, dir.path(), &sp, "sonnet", "", "", m)
                .unwrap()
                .brief
        };
        let b = go(Some(machine.path()));
        assert!(
            b.contains("name: coordinator") && !b.contains("implementer brief"),
            "{b}"
        );
        assert_eq!(
            go(None),
            "implementer brief",
            "no machine dir: the brief as before"
        );
        // The role goes to no program that could not take it at a start.
        let no = handoff_request(
            &State::default(),
            &c,
            dir.path(),
            &sp,
            "devin",
            "",
            "",
            None,
        );
        let no = no.unwrap_err().to_string();
        assert!(no.contains("`devin` cannot be it yet"), "{no}");
        let mut r = req(Some("/w".into()));
        r.level = Some(Level::Implementer);
        let sp = spawn_of(r);
        let b = handoff_request(
            &State::default(),
            &c,
            dir.path(),
            &sp,
            "sonnet",
            "",
            "",
            Some(machine.path()),
        )
        .unwrap()
        .brief;
        assert_eq!(b, "implementer brief", "only a root-coordinator changes");
    }

    #[test]
    fn a_handoff_of_an_in_place_spawn_carries_the_checkout_home() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "implementer brief").unwrap();
        let mut r = req(None);
        r.in_place = true;
        let mut sp = spawn_of(r);
        sp.set_result_for_test(Some(SpawnResult {
            branch: None,
            agent: sp.request.agent.clone(),
            ok: true,
            pane: Some("w:1".into()),
            worktree: Some("/main".into()),
            error: None,
        }));
        let out = handoff_request(
            &State::default(),
            &c,
            dir.path(),
            &sp,
            "sonnet",
            "",
            "",
            None,
        )
        .unwrap();
        assert!(
            out.in_place,
            "the replacement inherits the checkout as home"
        );
        assert_eq!(out.worktree.as_deref(), Some("/main"));
        assert_eq!(out.replaces.as_deref(), Some("agent:h/s/dv-7"));
    }

    #[test]
    fn a_lead_spawn_handed_off_in_place_keeps_its_level_place_and_checkout() {
        // The level default (#702) writes `in_place` on the request; the handoff carries it,
        // the level and the checkout home forward.
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "implementer brief").unwrap();
        let mut r = req(None);
        r.in_place = true;
        r.level = Some(Level::DomainLead);
        let mut sp = spawn_of(r);
        sp.set_result_for_test(Some(SpawnResult {
            branch: None,
            agent: sp.request.agent.clone(),
            ok: true,
            pane: Some("w:1".into()),
            worktree: Some("/main".into()),
            error: None,
        }));
        let out = handoff_request(
            &State::default(),
            &c,
            dir.path(),
            &sp,
            "sonnet",
            "",
            "",
            None,
        )
        .unwrap();
        assert!(out.in_place, "a default in-place lead stays in place");
        assert_eq!(out.worktree.as_deref(), Some("/main"));
        assert_eq!(out.level, Some(Level::DomainLead));
    }

    /// #2506: a lead that runs in the main checkout has no worktree of its own, and is told so.
    #[test]
    fn a_lead_without_a_worktree_is_told_it_runs_in_the_main_checkout() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "@@HANDOFF@@").unwrap();
        let tree = tempfile::tempdir().unwrap();
        let brief = || {
            let path = tree.path().to_str().unwrap().to_string();
            let sp = spawn_of(req(Some(path)));
            let state = State::default();
            handoff_request(&state, &c, dir.path(), &sp, "sonnet", "", "", None)
                .unwrap()
                .brief
        };
        // A linked worktree has a file of that name.
        std::fs::write(tree.path().join(".git"), "gitdir: x").unwrap();
        assert!(brief().contains("this worktree already holds its work"));
        std::fs::remove_file(tree.path().join(".git")).unwrap();
        std::fs::create_dir(tree.path().join(".git")).unwrap();
        let told = brief();
        let main = format!(
            "`{}`: the repository's main checkout",
            tree.path().display()
        );
        assert!(told.contains(&main), "{told}");
        assert!(!told.contains("this worktree already holds"), "{told}");
        // #2506: a renamed agent is named by its id, not by its record.
        let mut r = req(Some(tree.path().to_str().unwrap().to_string()));
        r.agent = "agent:h/s/renamed".into();
        let out = handoff_request(
            &State::default(),
            &c,
            dir.path(),
            &spawn_of(r),
            "sonnet",
            "",
            "",
            None,
        )
        .unwrap();
        assert!(out.brief.contains("HANDOFF from renamed:"), "{}", out.brief);
    }

    /// #2823: without `--to` a fallback is taken only within the class of the role.
    #[test]
    fn a_handoffs_fallback_keeps_the_class() {
        let toml = |classes: &str| {
            FleetConfig::parse(&format!(
                "brief = \"b.md\"\n[profiles.big]\nkind = \"claude\"\nfallback = \"mid\"\n[profiles.mid]\nkind = \"claude\"\n[[rules]]\nprofile = \"big\"\n{classes}"
            ))
            .unwrap()
        };
        let to = |c: &FleetConfig, lead| handoff_to(c, "big", None, lead);
        assert_eq!(to(&toml(""), false).as_deref(), Some("mid"));
        let within = toml("[classes]\nstrong = [\"big\", \"mid\"]\n");
        assert_eq!(to(&within, false).as_deref(), Some("mid"));
        let out = toml("[classes]\nstrong = [\"big\"]\nmedium = [\"mid\"]\n");
        assert_eq!(to(&out, false), None);
        assert_eq!(
            to(&out, true).as_deref(),
            Some("big"),
            "a lead keeps its own"
        );
    }

    /// #2506: the ask a lead gets leads nowhere if a handoff without `--to` refuses it.
    #[test]
    fn a_leads_handoff_without_to_keeps_its_profile_where_it_has_no_fallback() {
        let c = cfg(CFG).unwrap();
        let own = "sonnet";
        assert!(c.profiles[own].fallback.is_none());
        assert_eq!(handoff_to(&c, own, None, true).as_deref(), Some(own));
        assert_eq!(handoff_to(&c, own, None, false), None);
        assert_eq!(handoff_to(&c, own, Some("x"), true).as_deref(), Some("x"));
    }

    #[test]
    fn lead_renders_coordinator_for_the_root_coordinator_and_the_id_otherwise() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "lead: @@LEAD@@").unwrap();
        let sp = spawn_of(req(Some("/w".into())));
        let mut s = State::default();
        let brief = |s: &State| {
            handoff_request(s, &c, dir.path(), &sp, "sonnet", "", "", None)
                .unwrap()
                .brief
        };
        assert_eq!(lead_name(&s, "agent:h/s/me"), "agent:h/s/me", "no role");
        assert_eq!(brief(&s), "lead: agent:h/s/me");
        let role = |level| crate::state::Role {
            level,
            lead: None,
            domain: None,
            by: "agent:h/s/me".into(),
            since: Utc::now(),
        };
        s.roles
            .insert("agent:h/s/me".into(), role(Level::DomainLead));
        assert_eq!(lead_name(&s, "agent:h/s/me"), "agent:h/s/me");
        s.roles
            .insert("agent:h/s/me".into(), role(Level::RootCoordinator));
        assert_eq!(lead_name(&s, "agent:h/s/me"), COORDINATOR);
        assert_eq!(brief(&s), "lead: coordinator");
    }

    #[test]
    fn a_handoff_without_an_issue_swaps_the_prefix_and_refuses_a_name_herdr_would() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "@@NAME@@").unwrap();
        let mut r = req(None);
        r.issue = None;
        // 32 characters: the longest name a titled spawn derives.
        r.name = "dv-directory-sort-new-options-an".into();
        let mut sp = spawn_of(r);
        sp.set_result_for_test(Some(SpawnResult {
            branch: None,
            agent: sp.request.agent.clone(),
            ok: true,
            pane: Some("w:1".into()),
            worktree: Some("/w".into()),
            error: None,
        }));
        let to = |sp: &Spawn| {
            handoff_request(
                &State::default(),
                &c,
                dir.path(),
                sp,
                "sonnet",
                "",
                "",
                None,
            )
        };
        assert_eq!(to(&sp).unwrap().name, "s-directory-sort-new-options-an");
        sp.request.name = "dv-1.2".into();
        let e = to(&sp).unwrap_err().to_string();
        assert!(e.contains("herdr wants a lowercase letter first"), "{e}");
        // A longer new prefix (#1036): the derived name is cut to 32, not refused.
        sp.request.name = "s-directory-sort-new-options-and".into();
        sp.request.profile = "sonnet".into();
        let n = handoff_request(
            &State::default(),
            &c,
            dir.path(),
            &sp,
            "devin",
            "",
            "",
            None,
        )
        .unwrap()
        .name;
        assert_eq!(n, "dv-directory-sort-new-options-an");
        // Another long name cutting to the same value: its agent holds the cut name, so take -2.
        let mut other = sp.request.clone();
        other.name = n.clone();
        other.agent = format!("agent:{}/{}/{n}", other.host, c.session);
        let mut st = State::default();
        st.spawns.insert("x".into(), spawn_of(other));
        let n2 = handoff_request(&st, &c, dir.path(), &sp, "devin", "", "", None)
            .unwrap()
            .name;
        assert_eq!(n2, "dv-directory-sort-new-options-2");
    }

    /// #1271: the successor does the same work, so it needs the servers named for it. A program
    /// that cannot keep them by name gets none: its spawn would be refused.
    #[test]
    fn a_handoff_carries_the_named_mcp_servers_to_a_claude_successor() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "@@NAME@@").unwrap();
        let mut r = req(Some("/w".into()));
        r.profile = "opus".into();
        r.mcp = vec!["db".into(), "logs".into()];
        let sp = spawn_of(r);
        let to = |profile: &str| {
            let s = State::default();
            handoff_request(&s, &c, dir.path(), &sp, profile, "", "", None)
                .unwrap()
                .mcp
        };
        assert_eq!(to("sonnet"), ["db", "logs"]);
        assert!(to("devin").is_empty());
    }

    #[test]
    fn a_handoff_never_targets_the_same_id() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "@@NAME@@").unwrap();
        let mut r = req(None);
        r.profile = "devin".into();
        let sp = crate::state::Spawn::requested(r, "agent:h/s/me".into(), "p".into(), Utc::now())
            .with_answer_for_test(
                Some(SpawnResult {
                    branch: None,
                    agent: "agent:h/s/dv-7".into(),
                    ok: true,
                    pane: Some("w:1".into()),
                    worktree: Some("/w".into()),
                    error: None,
                }),
                Some(Utc::now()),
            );
        // --to devin would regenerate dv-7, the very agent being replaced: a handoff to its own
        // profile is a fresh session of it under the next free generation (#457).
        let to_own = |state: &State, sp: &Spawn| {
            handoff_request(state, &c, dir.path(), sp, "devin", "", "", None).unwrap()
        };
        let r = to_own(&State::default(), &sp);
        assert_eq!(
            (r.name.as_str(), r.agent.as_str()),
            ("dv-7-2", "agent:h/s/dv-7-2")
        );
        assert_eq!(r.replaces.as_deref(), Some("agent:h/s/dv-7"));
        assert!(r.brief.contains("dv-7-2"), "the brief names the new agent");
        // A generation already used (down, or spawned) is skipped.
        let mut st = State::default();
        st.agents.insert_away("agent:h/s/dv-7-2".into(), Utc::now());
        assert_eq!(to_own(&st, &sp).name, "dv-7-3");
        // Retired is used too, though nothing else remembers it.
        let mut st = State::default();
        st.retires.insert(
            "r".into(),
            crate::state::Retire::requested(
                crate::event::RetireRequested {
                    agent: "agent:h/s/dv-7-2".into(),
                    host: "h".into(),
                    decide: None,
                    rule: None,
                    replace_lead: None,
                },
                "agent:h/s/me".into(),
                "p".into(),
                Utc::now(),
                None,
            )
            .answered(crate::event::RetireOutcome::Retired),
        );
        assert_eq!(to_own(&st, &sp).name, "dv-7-3");
        // The fresh session's own handoff counts on from the base name.
        let mut next = sp.clone();
        next.request.name = "dv-7-2".into();
        next.request.agent = "agent:h/s/dv-7-2".into();
        assert_eq!(to_own(&State::default(), &next).name, "dv-7-3");
        // Without an issue the base is the old name, cut so `<base>-N` fits herdr's 32.
        let mut bare = sp.clone();
        bare.request.issue = None;
        bare.request.name = "dv-a-2".into();
        bare.request.agent = "agent:h/s/dv-a-2".into();
        assert_eq!(to_own(&State::default(), &bare).name, "dv-a-2-2");
        let long = format!("dv-{}", "x".repeat(29));
        bare.request.name = long.clone();
        bare.request.agent = format!("agent:h/s/{long}");
        let r = to_own(&State::default(), &bare);
        assert_eq!(r.name, format!("dv-{}-2", "x".repeat(27)));
        assert!(name_problem(&r.name).is_none());
        // A profile pinned elsewhere cannot take a handoff: the worktree stays on the old host.
        let pinned =
            cfg(&CFG.replace("[profiles.sonnet]", "[profiles.sonnet]\nhost = \"other\"")).unwrap();
        let e = handoff_request(
            &State::default(),
            &pinned,
            dir.path(),
            &sp,
            "sonnet",
            "",
            "",
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("pinned to host other"), "{e}");
        let pinned_here =
            cfg(&CFG.replace("[profiles.sonnet]", "[profiles.sonnet]\nhost = \"h\"")).unwrap();
        assert!(
            handoff_request(
                &State::default(),
                &pinned_here,
                dir.path(),
                &sp,
                "sonnet",
                "",
                "",
                None,
            )
            .is_ok()
        );
    }
}
