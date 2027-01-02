//! The host's side of retiring a tree: who claims a tree (a spawn, a marker, a name), the ground
//! a process may stand in, a retire's own claim and its end, the recovery of a retire nothing
//! runs, a closed pane's retire, the dead-tree retire and its report to each lead, and the reap
//! of a retired agent's extra trees.

use super::*;
use crate::retire::bare::{BarePane, Proof};
use crate::retire::{LATE_CREATE, ended_at};
use crate::sweep::Keep;

/// Whether `w`, canonicalized, is canonical tree `real_t` or inside it. Removing the tree removes either.
fn inside_tree(w: &str, real_t: &str) -> bool {
    Path::new(&scan::real(w)).starts_with(Path::new(real_t))
}

/// The spawns with no result yet that claim tree `t` on this host: by their request's
/// worktree — inside `t` counts, since removing the outer tree removes it too — or as the
/// `marked` agent. Returns `(spawn id, agent)`.
fn claims_on(state: &State, host: &str, t: &str, marked: Option<&str>) -> Vec<(String, String)> {
    let real_t = scan::real(t);
    state
        .spawns
        .iter()
        .filter(|(_, s)| s.result().is_none() && s.request.host == host)
        .filter(|(_, s)| {
            s.trees().any(|w| inside_tree(w, &real_t)) || marked == Some(s.request.agent.as_str())
        })
        .map(|(id, s)| (id.clone(), s.request.agent.clone()))
        .collect()
}

/// The spawns whose claim on tree `t` is stale: `claims_on` whose agent is dead for `after`.
/// None while a retire other than attempt `mine` owns the tree: its table state, not this
/// writer, decides (#505). The retire that wrote `mine` resolves them after its claim.
fn stale_claims(
    state: &State,
    host: &str,
    t: &str,
    marked: Option<&str>,
    after: Duration,
    now: DateTime<Utc>,
    mine: Option<DateTime<Utc>>,
) -> Vec<(String, String)> {
    if state
        .retiring
        .get(&crate::state::worktree_key(host, t))
        .is_some_and(|r| Some(r.at) != mine)
    {
        return Vec::new();
    }
    claims_on(state, host, t, marked)
        .into_iter()
        .filter(|(_, agent)| crate::sweep::dead_for(state, agent, now).is_some_and(|d| d >= after))
        .collect()
}

/// How long a retire this host started may stay unended before a pass writes its end for it.
// ponytail: keyed by host name, so a second host process on the machine may end a retire that
// runs longer than this; store the session on the claim if one tree's retire ever nears it.
const RETIRE_STUCK: chrono::Duration = chrono::Duration::minutes(10);

/// The retires `host` started that no running task owns any more: a restart cut them off, or
/// their end was never written. Each is `(path, attempt)`; its end is `done: false`, so the
/// tree is never left owned by a retire nothing runs (#505).
fn orphaned_retires(
    state: &State,
    host: &str,
    live: &HashSet<(String, DateTime<Utc>)>,
    now: DateTime<Utc>,
) -> Vec<(String, DateTime<Utc>)> {
    let prefix = format!("{host}:");
    state
        .retiring
        .iter()
        .filter(|(k, r)| {
            r.by == host && now - r.at >= RETIRE_STUCK && !live.contains(&((*k).clone(), r.at))
        })
        .filter_map(|(k, r)| k.strip_prefix(&prefix).map(|p| (p.to_string(), r.at)))
        .collect()
}

/// Whether something came alive on tree `t` since a retire judged it dead: an owner (`os`, or
/// the `marked` agent) is up, or a spawn naming `t` has its agent up, claims it or boots in it
/// (`live_claim`). The tree is not judged again: a clock a stale-claim resolution restarted, or
/// an extra dead by decree (`reap_extras`), is not refused (#505 review D).
fn came_alive(
    state: &State,
    host: &str,
    t: &str,
    os: &[String],
    marked: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    let up = |a: &str| state.agents.contains_key(a);
    let real_t = scan::real(t);
    os.iter().map(String::as_str).chain(marked).any(up)
        || state
            .spawns
            .values()
            .filter(|s| s.request.host == host)
            .filter(|s| s.trees().any(|w| inside_tree(w, &real_t)))
            .any(|s| up(&s.request.agent) || live_claim(state, &s.request.agent, now))
}

/// A retire this process runs, keyed by its tree and attempt (`retiring_live`): the entry goes
/// when this is dropped, on every return and on a panic, and never takes another attempt's
/// (#505 review E).
pub(super) struct LiveRetire<'a> {
    set: &'a Mutex<HashSet<(String, DateTime<Utc>)>>,
    key: (String, DateTime<Utc>),
}

impl<'a> LiveRetire<'a> {
    fn new(
        set: &'a Mutex<HashSet<(String, DateTime<Utc>)>>,
        key: String,
        at: DateTime<Utc>,
    ) -> Self {
        set.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((key.clone(), at));
        Self {
            set,
            key: (key, at),
        }
    }
}

impl Drop for LiveRetire<'_> {
    fn drop(&mut self) {
        // A poisoned lock still holds the set: the entry goes either way.
        let mut set = self.set.lock().unwrap_or_else(|p| p.into_inner());
        set.remove(&self.key);
    }
}

/// Everything the sweep knows of the ground a process may stand in: the worktrees the scan
/// found, who claims them, and the fleet's proof it made each one.
pub(super) struct Ground<'a> {
    /// `(path, linked)` per worktree the scan knows — main checkouts and trees alike.
    pub(super) all: &'a [(String, bool)],
    /// The worktrees live agents are assigned (contain or are contained by the judged path).
    pub(super) assigned: &'a [String],
    /// Worktree → the agents ever spawned on it, from the spawn records.
    pub(super) owners: &'a HashMap<String, Vec<String>>,
    /// Worktrees a spawn still claims — the handoff gap: an unanswered spawn's request
    /// worktree, a marked tree whose agent has an unanswered spawn, and an answered spawn's
    /// tree while its agent is not up yet, and a tree named for a live agent here
    /// (`scan::named_worktrees`). A failed spawn claims nothing.
    pub(super) claimed: &'a HashSet<String>,
    /// Agents that are up.
    pub(super) up: &'a HashSet<String>,
    /// `(path, repo)` per recorded worktree — includes ones already gone from disk.
    pub(super) recorded: &'a [(String, String)],
    /// Worktrees that are on disk (a member of `recorded` missing here is `gone`).
    pub(super) on_disk: &'a HashSet<String>,
    /// Repos whose `worktree list` did not answer — their trees are never `gone`.
    pub(super) unanswered: &'a HashSet<String>,
    /// `scan::fleet_marked` — a test can stub the filesystem check.
    pub(super) marked: &'a dyn Fn(&str, Option<&str>) -> bool,
    /// Each fleet-made tree as retirement reads it (`ground_trees`): the same table state, with
    /// the time its owner died or its spawn answered.
    pub(super) trees: &'a HashMap<String, crate::tree::Tree>,
    /// When the ground is read: a tree is a grave once it has been dead as long as a retire waits.
    pub(super) now: DateTime<Utc>,
}

/// Whether `agent`'s spawn still holds its tree as the ownership table reads it: claimed, or
/// booting, and not yet gone stale (`tree_of`). The kill scan and the retire ask this one way.
fn live_claim(state: &State, agent: &str, now: DateTime<Utc>) -> bool {
    matches!(
        crate::tree::tree_of(state, &[agent.to_string()], now),
        crate::tree::Tree::Claimed { .. } | crate::tree::Tree::Booting { .. }
    )
}

/// The kill scan's view of this host's spawn records: the trees each names (`owners`), and the
/// ones a spawn still holds (`claimed`) — an unanswered or booting spawn whose claim is live
/// (`live_claim`), by the tree it names or the marker (`marked_agent`) it left in one.
pub(super) fn spawn_claims(
    state: &State,
    host: &str,
    up: &HashSet<String>,
    all: &[(String, bool)],
    now: DateTime<Utc>,
    marked_agent: &dyn Fn(&str) -> Option<String>,
) -> (HashMap<String, Vec<String>>, HashSet<String>) {
    let mut owners: HashMap<String, Vec<String>> = HashMap::new();
    let mut claimed: HashSet<String> = HashSet::new();
    // The agents of the spawns that hold a tree. A fresh spawn's tree is not in its request:
    // the marker it leaves there names the agent before the answer lands.
    let mut pending: HashSet<&str> = HashSet::new();
    // Another host's spawn claims trees on its own machine.
    for s in state.spawns.values().filter(|s| s.request.host == host) {
        let agent = s.request.agent.as_str();
        let up = up.contains(agent);
        // An adopted agent's tree is a person's (#1382): the fleet did not make it, so once
        // the agent is gone the record proves nothing about what runs there.
        let landed = s.landed().filter(|_| !s.adopted || up).map(scan::real);
        // Unanswered, or answered while its agent still boots: claimed, never a grave. A failed
        // spawn keeps no claim: its tree's uncommitted work is for a retire's --decide, not for
        // holding the ground hostage.
        let waits = s.result().is_none();
        if s.stands() && (waits || !up) && live_claim(state, agent, now) {
            pending.insert(agent);
            // Unanswered: a handoff's request names the tree it lands in.
            let asked = s.request.worktree.as_deref().map(scan::real);
            claimed.extend(if waits { asked } else { landed.clone() });
        }
        if let Some(w) = landed {
            owners.entry(w).or_default().push(agent.to_string());
        }
    }
    if !pending.is_empty() {
        for (path, linked) in all {
            if *linked
                && let Some(agent) = marked_agent(path)
                && pending.contains(agent.as_str())
            {
                claimed.insert(path.clone());
            }
        }
    }
    (owners, claimed)
}

/// The trees a sweep may remove by `host`'s spawn records: each with whether the fleet made it,
/// and the agents whose death must be proved, one still in flight too. Narrower than
/// `tree::owners`: an in-place spawn's checkout is a person's, and a failed answer's tree is
/// left to its marker.
fn spawned_trees(state: &State, host: &str) -> BTreeMap<String, (bool, Vec<String>)> {
    let mut trees: BTreeMap<String, (bool, Vec<String>)> = BTreeMap::new();
    for s in state.spawns.values() {
        if s.request.host != host || s.request.in_place {
            continue;
        }
        for w in s.request.worktree.as_deref().into_iter().chain(s.landed()) {
            let (made, agents) = trees.entry(scan::real(w)).or_default();
            // `retire_target`'s rule: only a spawn that pinned no path made the tree.
            *made |= s.fleet_made().is_some();
            if !agents.contains(&s.request.agent) {
                agents.push(s.request.agent.clone());
            }
        }
    }
    trees
}

/// The ownership state of each tree the fleet's spawn records or markers name on `host`: what
/// `retire_dead` reads (`tree_of`, then `owned`), so the kill scan cannot disagree with it.
pub(super) fn ground_trees(
    state: &State,
    host: &str,
    all: &[(String, bool)],
    now: DateTime<Utc>,
) -> HashMap<String, crate::tree::Tree> {
    let marks = all
        .iter()
        .filter(|(_, linked)| *linked)
        .filter_map(|(path, _)| Some((path.clone(), scan::marked_agent(path)?)));
    crate::tree::owners(state, host, &scan::real, marks)
        .into_iter()
        .map(|(path, os)| {
            let t = crate::tree::owned(state, host, &path, crate::tree::tree_of(state, &os, now));
            (path, t)
        })
        .collect()
}

/// A scanned worktree as orphan ground: its canonical path, and whether it is linked rather
/// than the repository's main checkout. Git canonicalizes the paths it prints while a configured
/// repo path may pass through a symlink, so both sides are canonicalized before the comparison.
pub(super) fn worktree_ground(w: &WorktreeState) -> (String, bool) {
    tree_ground(&w.path, &w.repo)
}

/// `worktree_ground` of the tree at `path` of `repo`.
pub(super) fn tree_ground(path: &str, repo: &str) -> (String, bool) {
    let path = crate::scan::real(path);
    let linked = path != crate::scan::real(repo);
    (path, linked)
}

/// This instance's orphan ground (#721): `all` (the served repos' trees) plus the linked trees
/// under herdr's root this instance's spawn marked, less every tree another instance's spawn
/// marked. Instances on one machine share herdr's worktree dir; a host knows only its own
/// agents, so another instance's live tree would read as unheld and its processes as strays.
/// A spawn's mark is its agent id; `ours` says whether it is this instance's
/// (`instance_agent`). A tree this host recorded stays whatever its mark says. An unmarked
/// tree of a served repo stays; an unmarked tree of an unserved repo is nobody's proof.
pub(super) fn instance_ground(
    mut all: Vec<(String, bool)>,
    under_root: &[String],
    mark: &dyn Fn(&str) -> Option<String>,
    ours: &dyn Fn(&str) -> bool,
    recorded: &HashSet<String>,
) -> Vec<(String, bool)> {
    for path in under_root {
        if !all.iter().any(|(p, _)| p == path) && mark(path).is_some_and(|a| ours(&a)) {
            all.push((path.clone(), true));
        }
    }
    all.retain(|(path, _)| recorded.contains(path) || mark(path).is_none_or(|a| ours(&a)));
    all
}

/// Whether a spawn marker's agent is this instance's (#721): it has this host and session's
/// prefix (`own`, `agent:<host>/<session>/`) and this instance's log still holds it, as a spawn
/// record or a presence. Two instances on one machine may use the same session name, so the
/// prefix alone proves nothing. An agent the log has forgotten is out: at worst a missed
/// orphan, never another instance's live tree.
pub(super) fn instance_agent(state: &State, own: &str, agent: &str) -> bool {
    agent.starts_with(own)
        && (state.agents.remembers(agent)
            || state.spawns.values().any(|s| s.request.agent == agent))
}

/// herdr's worktree dir, when it is this host's ground at all (`Mux::reads_herdr_ground`).
pub(super) fn herdr_ground(mux: &Mux) -> Option<PathBuf> {
    scan::herdr_worktrees().filter(|_| mux.reads_herdr_ground())
}

/// The linked worktrees under herdr's worktree directory that no live agent holds and no
/// spawn claims. `assigned` containment runs both ways, as it does for a grave: a pane first
/// seen in a subdirectory still holds its tree, and a held nested tree protects the root
/// around it. A main checkout never appears here — `all` marks it unlinked — because its
/// processes may be the operator's own. Without herdr's root there is no unheld ground at
/// all: a person's own linked tree, wherever it sits, is never kill ground this way.
pub(super) fn unheld_worktrees(g: &Ground, herdr_root: Option<&str>) -> Vec<String> {
    let Some(root) = herdr_root.map(crate::scan::real) else {
        return Vec::new();
    };
    let held = |path: &str| {
        g.assigned
            .iter()
            .any(|a| crate::scan::inside(path, a) || crate::scan::inside(a, path))
            || g.claimed
                .iter()
                .any(|c| crate::scan::inside(path, c) || crate::scan::inside(c, path))
    };
    let mut out: Vec<String> = g
        .all
        .iter()
        .filter(|(_, linked)| *linked)
        .map(|(path, _)| path.clone())
        .filter(|path| crate::scan::inside(path, &root) && !held(path))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The trees under `root` a live agent here made for itself, named for it (`scan::named_worktrees`).
/// A tree the fleet made (a spawn record in `owners`, or its marker) has its owner on record:
/// a name match never overrules that, so a retired `dv-12-review` stays a grave while `dv-12`
/// lives.
pub(super) fn named_claims(
    all: &[(String, bool)],
    root: &str,
    names: &[&str],
    owners: &HashMap<String, Vec<String>>,
    marked: &dyn Fn(&str, Option<&str>) -> bool,
) -> Vec<String> {
    crate::scan::named_worktrees(all, root, names)
        .into_iter()
        .filter(|p| !owners.contains_key(p) && !marked(p, None))
        .collect()
}

/// The trees under `root` the fleet did not make (no spawn record in `owners`, no marker) whose
/// directory name `cache::tree_owner` gives to an agent that is up on any host, or whose direct
/// lead is up: a tree an agent or its worker made by hand, over ssh too, is held while either
/// lives (#366). The root coordinator holds nothing this way: it leads every worker it spawned
/// and runs for days, so its leftovers would never be proved.
pub(super) fn up_named_claims(
    all: &[(String, bool)],
    root: &str,
    state: &State,
    owners: &HashMap<String, Vec<String>>,
    marked: &dyn Fn(&str, Option<&str>) -> bool,
) -> Vec<String> {
    all.iter()
        .filter(|(path, linked)| *linked && path != root && crate::scan::inside(path, root))
        .filter(|(path, _)| !owners.contains_key(path) && !marked(path, None))
        .filter(|(path, _)| {
            Path::new(path)
                .file_name()
                .and_then(|f| f.to_str())
                .and_then(|dir| crate::cache::tree_owner(state, dir))
                .is_some_and(|id| {
                    let up = |a: &str| state.agents.contains_key(a);
                    let lead = state.roles.get(&id).and_then(|r| r.lead.as_deref());
                    up(&id)
                        || lead.is_some_and(|l| {
                            up(l)
                                && state
                                    .roles
                                    .get(l)
                                    .is_none_or(|r| r.level != Level::RootCoordinator)
                        })
                })
        })
        .map(|(path, _)| path.clone())
        .collect()
}

/// The worktrees dead to the fleet, split from the live ones: `retired` — linked (`all`'s
/// flag) worktrees on disk — and `gone` — `recorded` worktrees no longer on disk. Either is a
/// grave only when the fleet provably made it — a spawn record names it (`owners`), or the
/// marker a spawn left in the tree's git admin dir is there (`fleet_marked` — the record is
/// pruned 24 h after its answer; the marker is not) — every agent that ever spawned into it
/// is down, nobody is assigned it, and no unanswered spawn claims it (the gap between a
/// handoff's old agent closing and its new one landing). A worktree nobody spawned — the
/// user's own, even under herdr's directory — is `live` ground for these grave proofs, as is
/// every other worktree the scan knows. An `assigned` path can sit inside its worktree (a
/// hand-started agent's first cwd is the pane's, not the root), so `inside` in either direction
/// claims it.
pub(super) fn dead_worktrees(g: &Ground) -> (Vec<String>, Vec<String>, Vec<String>) {
    let is_assigned = |path: &str| {
        g.assigned
            .iter()
            .any(|a| crate::scan::inside(path, a) || crate::scan::inside(a, path))
    };
    let repo_of = |path: &str| {
        g.recorded
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, r)| r.as_str())
    };
    let fleet_made = |path: &str| g.owners.contains_key(path) || (g.marked)(path, repo_of(path));
    // The ground's tree (`tree.rs`): a kill is on `Dead` ground only. The ground has no clock,
    // so a dead tree carries the earliest time: it is asked "dead?", never "dead for how long?".
    let tree_of = |path: &str| {
        use crate::tree::{Event, Tree};
        if !fleet_made(path) {
            Tree::Foreign
        } else if g.claimed.contains(path) {
            Tree::Claimed { spawn: path.into() }
        } else if is_assigned(path) {
            // A live pane's cwd is in it.
            Tree::Held {
                owners: std::collections::BTreeSet::from([path.to_string()]),
            }
        } else {
            // The tree retirement reads, when the scan has one; else the earliest time: asked
            // "dead?", with nothing to say for how long.
            let mut t = g.trees.get(path).cloned().unwrap_or(Tree::Dead {
                since: chrono::DateTime::<Utc>::MIN_UTC,
            });
            for a in g.owners.get(path).into_iter().flatten() {
                if g.up.contains(a) {
                    let up = Event::AgentUp { agent: a.clone() };
                    t = crate::tree::next(&t, &up).unwrap_or(t);
                }
            }
            t
        }
    };
    let dead = |path: &str| crate::tree::may_retire(&tree_of(path), g.now, crate::tree::DEAD_AFTER);
    let retired: Vec<String> = g
        .all
        .iter()
        .filter(|(_, linked)| *linked)
        .map(|(path, _)| path.clone())
        .filter(|path| dead(path))
        .collect();
    let gone: Vec<String> = g
        .recorded
        .iter()
        .filter(|(path, repo)| {
            !g.on_disk.contains(path) && !g.unanswered.contains(repo) && dead(path)
        })
        .map(|(path, _)| path.clone())
        .collect();
    let graves: HashSet<&str> = retired.iter().chain(&gone).map(String::as_str).collect();
    let live: Vec<String> = g
        .all
        .iter()
        .map(|(p, _)| p.clone())
        .filter(|p| !graves.contains(p.as_str()))
        .collect();
    (retired, gone, live)
}

/// A pane `agent.list` shows no agent in — a bare restored shell — with the workspace it
/// sits in, so a dead owner can be tied to it (#438).
struct ShellPane {
    pane: String,
    workspace: String,
}

/// Once for all candidates of a dead-tree pass: the state fold, herdr's bare panes, the
/// pane→agent-name memory, the /proc table `unseen` and `idle_shell` checks take, and the
/// per-repo `worktree.list` and PR caches every candidate shares.
struct DeadScan<'a> {
    state: &'a crate::state::State,
    now: chrono::DateTime<chrono::Utc>,
    shells: HashMap<u32, ShellPane>,
    names: HashMap<String, String>,
    wtl: HashMap<String, Vec<Value>>,
    /// `window_labels`.
    windows: HashMap<String, String>,
    procs: scan::Procs,
    prs: HashMap<String, Result<Vec<crate::worktree::Pr>, String>>,
}

/// The PRs of `slug` that may prove `tree`'s commits. The list is the name's, asked once a pass;
/// whether it says anything of a tree is that tree's own answer (`forge::for_proof`), never cached.
async fn proving_prs<'a>(
    cache: &'a mut HashMap<String, Result<Vec<crate::worktree::Pr>, String>>,
    slug: &str,
    tree: &Path,
    ask: impl FnOnce(&str) -> anyhow::Result<Vec<crate::worktree::Pr>> + Send + 'static,
) -> Result<&'a [crate::worktree::Pr], &'a String> {
    if crate::forge::for_proof(slug, tree) != crate::forge::Forge::GitHub {
        return Ok(&[]);
    }
    if !cache.contains_key(slug) {
        // `gh` blocks for up to a minute: off the executor (#925).
        let s = slug.to_string();
        let got = tokio::task::spawn_blocking(move || ask(&s))
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")))
            .map_err(|e| format!("{e:#}"));
        cache.insert(slug.to_string(), got);
    }
    cache[slug].as_deref()
}

/// How one tree is claimed for a guarded retire (`retire_dead`'s own trees, `reap_extras`'s
/// attributed ones, #442): the agents owning it, the marker's name when there is one, how long
/// the tree's state (`tree::tree_of`; `Dead` only once every owner is down) against the `after` the caller requires, the earliest
/// provable existence the `unseen` check needs, whether its name-matched sibling trees retire
/// with it, and whether a keep still writes its work out as patches.
struct Candidacy {
    os: Vec<String>,
    marked: Option<String>,
    tree: crate::tree::Tree,
    after: Duration,
    born: Option<chrono::DateTime<chrono::Utc>>,
    siblings: bool,
    stash_kept: bool,
    /// The retire's `decide` (a stash retires dirty work); `None` keeps the plain guards —
    /// a dirty tree stops and is reported, nothing decided for it (#903).
    decide: Option<crate::retire::Decide>,
    /// A sweep under the disk floor (#577): an unreadable process keeps no tree.
    floor: bool,
}

/// The dead-tree report per lead (#456). The coordinator's share (trees with no lead)
/// joins the host-wide report raw; each other lead's full share is its own tell through
/// `select_told`, while every full share stays in the report kept on disk.
pub(super) struct DeadSplit {
    pub(super) own: crate::sweep::Report,
    pub(super) leads: Vec<(String, crate::sweep::Report)>,
    /// Every lead-owned share, whether its tell has anything to say: the stored report
    /// loses no line, though the coordinator hears only its own share.
    pub(super) lead_full: crate::sweep::Report,
}

pub(super) fn split_dead(by_lead: BTreeMap<String, crate::sweep::Report>) -> DeadSplit {
    let mut out = DeadSplit {
        own: crate::sweep::Report::default(),
        leads: Vec::new(),
        lead_full: crate::sweep::Report::default(),
    };
    for (lead, report) in by_lead {
        if lead == crate::event::COORDINATOR {
            out.own = report;
        } else {
            out.lead_full.absorb(report.clone());
            out.leads.push((lead, report));
        }
    }
    out
}

/// Each lead's dead-tree share through the same selection and send rules as every sweep
/// report; the told keys of what went out, so a lead whose tell failed hears its kept
/// trees next time.
pub(super) async fn tell_leads<F, Fut>(
    leads: Vec<(String, crate::sweep::Report)>,
    why: &str,
    told: &HashSet<String>,
    mut send: F,
) -> Vec<String>
where
    F: FnMut(String, String, String) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let mut sent = Vec::new();
    for (lead, report) in leads {
        sent.extend(
            crate::sweep::send_selected(&report, why, told, |kind, text| {
                let lead = lead.clone();
                send(lead, kind, text)
            })
            .await,
        );
    }
    sent
}

/// Whether `tree` is herdr's own (under its worktree directory) or some spawn's worktree.
pub(super) fn is_herdr_tree(
    tree: &str,
    herdr_root: Option<&str>,
    spawned: &HashSet<String>,
) -> bool {
    herdr_root.is_some_and(|r| Path::new(tree).starts_with(r)) || spawned.contains(tree)
}

/// The second-clone scan's cached result. The walk of /tmp, the temp dir and the cache root
/// is a steady syscall cost on a busy machine (#365), so it runs on the first scan and every
/// tenth after; between walks the cached clones stand in, and the repos they name are still
/// scanned every tick.
#[derive(Default)]
pub(super) struct CloneScan {
    scans: u64,
    repos: BTreeSet<String>,
}

impl CloneScan {
    pub(super) async fn get(
        &mut self,
        state: &crate::state::State,
        roots: &[PathBuf],
    ) -> &BTreeSet<String> {
        if self.scans.is_multiple_of(10) {
            self.repos = agent_clones(state, roots).await;
        }
        self.scans += 1;
        &self.repos
    }
}

/// The clones (main checkouts) of the linked worktrees under `roots` whose directory name is an
/// agent's (`cache::tree_owner`): a second clone a gate ran in, which no config names.
async fn agent_clones(state: &crate::state::State, roots: &[PathBuf]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for root in roots {
        for path in scan::linked_worktrees_under(root) {
            let named = Path::new(&path)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|d| crate::cache::tree_owner(state, d).is_some());
            if named && let Some(repo) = scan::repo_of(&path).await {
                out.insert(repo);
            }
        }
    }
    out
}

pub(super) use crate::sweep::agent_tree_roots;

impl Host {
    /// fleet.toml's `retire` for a closed agent's worktree, off the event loop: the script can
    /// take minutes. A refusal (dirty tree, unpushed commits) becomes a blocker naming the
    /// agent, never a forced retire.
    pub(super) fn retire_target(&self, agent: &str) -> Option<(String, String, Option<u64>)> {
        match self.view() {
            Ok(v) => v
                .state
                .retire_target(agent, &self.cfg.host)
                // Already gone (retired by hand or by a sweep): nothing to retire or report.
                .filter(|(_, wt, _)| Path::new(wt).exists()),
            Err(e) => {
                eprintln!("agent-fleet host: retire for {agent} skipped, no view: {e:#}");
                None
            }
        }
    }
    pub(super) fn retire_closed(
        self: &Arc<Self>,
        agent: String,
        repo: String,
        wt: String,
        issue: Option<u64>,
    ) {
        let host = self.clone();
        tokio::spawn(async move {
            // A restart that cuts the retire short leaves a half-removed tree. Refused in
            // `Draining`: the pane is not closed again, so the tree waits for the restarted
            // host's dead-tree sweep.
            let Some(_busy) = host.busy_guard(format!("retire of {wt}")) else {
                eprintln!("agent-fleet host: draining: retire of {wt} left for the restarted host");
                return;
            };
            // The tree is claimed before the retire runs it (#536): the `worktree.retiring`
            // claim refuses a spawn's success on the path while the locks and checks take
            // their minutes, and `claim_tree` itself refuses when the log holds a live claim —
            // a replacement or respawn that registered since the pane closed. `after` is zero:
            // a close is fresh proof only that its agent went down, so any live claim stands.
            let t = crate::scan::real(&wt);
            let marked = crate::scan::marked_agent(&t);
            let attempt = Utc::now();
            let live = match host
                .claim_tree(
                    &t,
                    attempt,
                    marked.as_deref(),
                    std::slice::from_ref(&agent),
                    Duration::ZERO,
                )
                .await
            {
                Ok(live) => live,
                Err(why) => {
                    eprintln!("agent-fleet host: retire of {wt} skipped: {why}");
                    return;
                }
            };
            let done = match crate::retire::retire_in(&host, &repo, &wt, &agent, false).await {
                Ok(()) => !Path::new(&wt).exists(),
                Err(e) => {
                    host.retire_refused(&agent, &repo, issue, &wt, &e).await;
                    false
                }
            };
            if done {
                match host.view() {
                    Ok(v) => {
                        let note = crate::retire::delete_held_scratch(
                            &v.state,
                            &host.cfg.host,
                            &agent,
                            &wt,
                        )
                        .await;
                        if let Some(note) = note {
                            eprintln!("agent-fleet host: retire {wt}: {note}");
                        }
                    }
                    Err(_) => crate::tmpdir::retired_tree(&agent, &wt),
                }
            }
            host.end_retire(&t, attempt, done).await;
            drop(live);
        });
    }

    /// Say a retire did not happen: stderr, a `BLOCKED` message to the agent's lead, and a
    /// blocker on the spawn's issue naming the agent (a blocker needs a task, so a spawn with no
    /// issue gets the message only).
    pub(crate) async fn retire_refused(
        &self,
        agent: &str,
        repo: &str,
        issue: Option<u64>,
        wt: &str,
        e: &anyhow::Error,
    ) {
        eprintln!("agent-fleet host: retire {wt}: {e:#}");
        self.tell_lead(
            agent,
            repo,
            issue,
            &format!("retire of {wt} not done: {e:#}"),
        )
        .await;
        let Some(issue) = issue else { return };
        let b = Known::BlockerRaised(BlockerRaised {
            agent: None,
            what: format!(
                "retire of {wt} not done: {}",
                crate::cmdline::tail(&format!("{e:#}"))
            ),
            owner: Some(agent.to_string()),
            unblocks_when: Some("the worktree is retired by hand".into()),
            wake_at: None,
            pid: None,
            started: None,
        });
        let env = Envelope::new(self.actor(), crate::state::task_project(repo), b)
            .task(crate::state::task_id(repo, issue));
        if !self.publish(env).await {
            eprintln!("agent-fleet host: the blocker for {wt} was not written");
        }
    }

    /// Takes tree `t` for retire attempt `attempt` (#505): publishes the claim, checks the fold
    /// of the log gives it to this attempt, resolves the stale spawn claims on it, and checks
    /// nothing came alive meanwhile. `Ok` holds the tree live here until dropped; `Err` says
    /// why not, after ending the claim if one was written.
    pub(super) async fn claim_tree(
        &self,
        t: &str,
        attempt: DateTime<Utc>,
        marked: Option<&str>,
        os: &[String],
        after: Duration,
    ) -> Result<LiveRetire<'_>, &'static str> {
        let key = crate::state::worktree_key(&self.cfg.host, t);
        let live = LiveRetire::new(&self.retiring_live, key.clone(), attempt);
        let wrote = self
            .publish(self.presence(Known::WorktreeRetiring(WorktreeRetiring {
                host: self.cfg.host.clone(),
                path: t.to_string(),
                by: self.cfg.host.clone(),
                at: attempt,
                agent: marked.map(str::to_string),
            })))
            .await;
        let mine = |s: &State| {
            s.retiring
                .get(&key)
                .is_some_and(|r| r.by == self.cfg.host && r.at == attempt)
        };
        let view = |what: &str| {
            self.view()
                .inspect_err(|e| eprintln!("agent-fleet host: retire of {t}: {what}: {e:#}"))
        };
        if !(wrote && view("its claim is unread").is_ok_and(|v| mine(&v.state))) {
            // An end names its attempt: one that is not current changes nothing.
            if wrote {
                self.end_retire(t, attempt, false).await;
            }
            return Err("its retire claim was not taken");
        }
        // A stale spawn record of an agent that is gone stops claiming the path: written now,
        // from the log as it is after the claim. A spawn still in flight keeps the tree.
        let stale = view("its stale claims are unread").map_or_else(
            |_| Vec::new(),
            |v| {
                stale_claims(
                    &v.state,
                    &self.cfg.host,
                    t,
                    marked,
                    after,
                    attempt,
                    Some(attempt),
                )
            },
        );
        for (id, agent) in stale {
            self.publish(
                self.presence(Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent,
                    ok: false,
                    pane: None,
                    worktree: None,
                    error: Some("the agent is gone; its stale claim is resolved".into()),
                    model: None,
                }))
                .re(&id),
            )
            .await;
        }
        let clear = view("its claims are unread").is_ok_and(|v| {
            mine(&v.state)
                && claims_on(&v.state, &self.cfg.host, t, marked).is_empty()
                && !came_alive(&v.state, &self.cfg.host, t, os, marked, attempt)
        });
        if !clear {
            self.end_retire(t, attempt, false).await;
            return Err("a spawn claims it, or its owner is not dead");
        }
        Ok(live)
    }

    /// Writes the end of this process's retire of `t` (attempt `at`), trying a few times: a
    /// write that fails is not left unnoticed. When all fail, the retire is no longer live here
    /// and `recover_retires` ends it on a later pass.
    pub(super) async fn end_retire(&self, t: &str, at: DateTime<Utc>, done: bool) {
        for _ in 0..3 {
            let sent = self
                .publish(
                    self.presence(Known::WorktreeRetireEnded(WorktreeRetireEnded {
                        host: self.cfg.host.clone(),
                        path: t.to_string(),
                        done,
                        at,
                    })),
                )
                .await;
            if sent {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        eprintln!(
            "agent-fleet host: the end of the retire of {t} was not written; a later pass ends it"
        );
    }

    /// The scan's recovery pass: ends the retires nothing runs (#505 review, B).
    async fn recover_pass(&self) {
        if let Ok(v) = self.view() {
            self.recover_retires(&v.state, Utc::now()).await;
        }
    }

    /// The view a scan reads: taken after its recovery pass, so the scan never reads a retire
    /// nothing runs.
    pub(super) async fn scan_view(&self) -> Result<Arc<View>> {
        self.recover_pass().await;
        self.view()
    }

    /// Ends every retire this host started that nothing runs (`orphaned_retires`).
    async fn recover_retires(&self, state: &State, now: DateTime<Utc>) {
        let live = self
            .retiring_live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for (path, at) in orphaned_retires(state, &self.cfg.host, &live, now) {
            self.end_retire(&path, at, false).await;
        }
    }

    /// The bare panes herdr keeps — restored shells with no agent in them — as shell pid →
    /// pane. A failure means none are proved: every tree a holder sits in is kept.
    async fn shell_panes(&self) -> HashMap<u32, ShellPane> {
        let mut out = HashMap::new();
        // herdr's `agent.list` names only panes an agent runs in.
        for a in crate::retire::pane_rows(&self.cfg.mux)
            .await
            .into_iter()
            .flatten()
        {
            if !a["agent"].is_null() {
                continue;
            }
            let Some(pane) = a["pane_id"].as_str() else {
                continue;
            };
            let info = herdr_call(
                &self.cfg.mux,
                "pane.process_info",
                json!({ "pane_id": pane }),
            )
            .await;
            if let Some(pid) = info
                .ok()
                .and_then(|i| i["process_info"]["shell_pid"].as_u64())
            {
                out.insert(
                    pid as u32,
                    ShellPane {
                        pane: pane.to_string(),
                        workspace: a["workspace_id"].as_str().unwrap_or_default().to_string(),
                    },
                );
            }
        }
        out
    }

    /// Workspace id → its label. Empty where the mux lists no workspaces.
    async fn window_labels(&self) -> HashMap<String, String> {
        let list = herdr_call(&self.cfg.mux, "workspace.list", json!({})).await;
        list.ok()
            .and_then(|l| l["workspaces"].as_array().cloned())
            .into_iter()
            .flatten()
            .filter_map(|w| {
                Some((
                    w["workspace_id"].as_str()?.to_string(),
                    w["label"].as_str()?.to_string(),
                ))
            })
            .collect()
    }

    /// The mux's `worktree.list` of `repo`, read once a pass.
    async fn mux_trees<'c>(
        &self,
        wtl: &'c mut HashMap<String, Vec<Value>>,
        repo: &str,
    ) -> &'c [Value] {
        if !wtl.contains_key(repo) {
            let v = herdr_call(&self.cfg.mux, "worktree.list", json!({ "cwd": repo }))
                .await
                .ok()
                .and_then(|w| w["worktrees"].as_array().cloned())
                .unwrap_or_default();
            wtl.insert(repo.to_string(), v);
        }
        &wtl[repo]
    }

    /// The shared read a guarded dead-tree retire takes once for all candidates (#438, #442).
    async fn dead_scan<'a>(&self, state: &'a crate::state::State) -> DeadScan<'a> {
        let names = self.panes.read().names();
        DeadScan {
            state,
            now: Utc::now(),
            shells: self.shell_panes().await,
            names,
            wtl: HashMap::new(),
            windows: self.window_labels().await,
            procs: tokio::task::spawn_blocking(scan::Procs::read)
                .await
                .unwrap_or_default(),
            prs: HashMap::new(),
        }
    }

    /// Record one kept tree, its work stashed first when the claim asks for that; the size
    /// walk stays off the async executor. An always-quiet keep skips it except under the
    /// floor, where the decision card needs the real size.
    async fn keep_retired_tree(
        &self,
        rep: &mut crate::sweep::Report,
        tree: &Path,
        repo: &str,
        claim: &Candidacy,
        ahead: Option<u64>,
        mut why: Keep,
    ) {
        if claim.stash_kept {
            let (notes, secret) = self.kept_patches(tree, repo, ahead);
            if let Some(secret) = secret
                && !why.reason().contains(secret.reason())
            {
                use crate::sweep::Class;
                why = match why.class() {
                    Class::Work | Class::Plain => why.and(secret),
                    // Its own way of being told stays.
                    _ => why.then(&format!("; {secret}")),
                };
            }
            if let Some(notes) = notes {
                why = why.saved_in(&notes);
            }
        }
        let b = if why.class() == crate::sweep::Class::Quiet && !claim.floor {
            0
        } else {
            crate::sweep::measured_size(tree).await
        };
        rep.keep(crate::scan::real(&tree.to_string_lossy()), b, why);
    }

    /// One claimed tree's guarded retire (#438, #442): `claim` proves it dead-owned, then
    /// commits must sit on a remote or a merged or closed PR's tip, `open_in` may find only
    /// idle shells of panes tied to an owner — closed first — and the same `assess`/`finish`
    /// a `retire --worktree` runs removes it, `stash` writing the uncommitted work. A kept
    /// tree's reason lands in `rep.kept`; with `claim.stash_kept` its work leaves as patches
    /// first, so a kept tree is never the only copy.
    async fn retire_tree(
        &self,
        rep: &mut crate::sweep::Report,
        cx: &mut DeadScan<'_>,
        tree: &Path,
        t: &str,
        repo: &str,
        claim: &Candidacy,
    ) {
        // Every pass that takes a tree ends here: a person's `keep` holds it (#1402).
        if crate::sweep::kept_by_name(tree) {
            let why = Keep::quiet(crate::sweep::Phrase::KeptByName.text());
            rep.keep(t, 0, why);
            return;
        }
        // A kept extra tree's work leaves as patches before its reason lands (#442): every
        // refusal goes through `keep_retired_tree`, so the tree is never the only copy.
        let tip = crate::worktree::git(tree, &["rev-parse", "HEAD"]);
        let ahead =
            crate::worktree::git(tree, &["rev-list", "--count", "HEAD", "--not", "--remotes"])
                .and_then(|a| a.trim().parse::<u64>().ok());
        let (tip, ahead) = match (tip, ahead) {
            (Some(t), Some(a)) => (t, a),
            _ => {
                self.keep_retired_tree(
                    rep,
                    tree,
                    repo,
                    claim,
                    None,
                    Keep::unproven("its HEAD is unreadable"),
                )
                .await;
                return;
            }
        };
        let branch = crate::worktree::git(tree, &["symbolic-ref", "-q", "--short", "HEAD"])
            .filter(|b| !b.is_empty());
        // #2882: a reviewer's tree is judged against the repository it reviewed first.
        let slug = crate::fleet_config::slug_of(Path::new(repo));
        let who = claim.marked.as_ref().or_else(|| claim.os.first()).cloned();
        let asked = match ahead {
            0 => Ok(false),
            _ => {
                let prs = cx.state.reviewed_prs(who.as_deref(), &tip);
                let of = slug.as_deref().unwrap_or_default();
                crate::retire::reviewed::proves(tree, of, prs, &tip).await
            }
        };
        let in_reviewed = asked == Ok(true);
        let mut list: &[crate::worktree::Pr] = &[];
        if ahead > 0 && !in_reviewed {
            let Some(slug) = slug.clone() else {
                self.keep_retired_tree(
                    rep,
                    tree,
                    repo,
                    claim,
                    Some(ahead),
                    Keep::work(format!(
                        "unproven: commits {} and its repo's slug is unknown",
                        crate::sweep::Phrase::NoRemote
                    )),
                )
                .await;
                return;
            };
            match proving_prs(&mut cx.prs, &slug, tree, crate::worktree::prs).await {
                Ok(l) => list = l,
                Err(e) => {
                    self.keep_retired_tree(
                        rep,
                        tree,
                        repo,
                        claim,
                        Some(ahead),
                        Keep::prs_unreadable(e),
                    )
                    .await;
                    return;
                }
            }
        }
        let ask = self.dead_probe.get().copied();
        let probe = match ask.unwrap_or(crate::sweep::real_probe)(tree).await {
            Ok(p) => p,
            Err(e) => {
                self.keep_retired_tree(rep, tree, repo, claim, Some(ahead), Keep::unproven(e))
                    .await;
                return;
            }
        };
        // `unseen` counts only same-uid processes the probe could not read — other
        // uids' hardened daemons never land in it, as the orphan `judge` ignores.
        self.mux_trees(&mut cx.wtl, repo).await;
        let shorts: HashSet<&str> = claim.os.iter().map(|o| crate::agent_id::short(o)).collect();
        // herdr's `worktree.list` may label a tree with its repo's name, so the label of the
        // window it is open in counts too.
        let owned_ws = cx.wtl[repo]
            .iter()
            .find(|w| w["path"].as_str().is_some_and(|p| scan::real(p) == t))
            .and_then(|w| {
                let ws = w["open_workspace_id"].as_str()?;
                [w["label"].as_str(), cx.windows.get(ws).map(String::as_str)]
                    .into_iter()
                    .flatten()
                    .any(|l| crate::sweep::owner_window(l, &shorts, tree))
                    .then_some(ws)
            });
        // An idle shell counts only in a pane tied to a dead owner — the pane-name
        // memory, or the worktree's label on the workspace it sits in. A shell in any
        // other pane is a stranger's: the tree stays. So does one a person typed into
        // after the owners ended.
        let ended = claim
            .os
            .iter()
            .map(|o| ended_at(cx.state, o, branch.as_deref(), cx.now))
            .max()
            .unwrap_or(cx.now - crate::presence::AWAY_KEPT);
        let tied: HashMap<u32, &ShellPane> = cx
            .shells
            .iter()
            .filter(|(_, p)| {
                cx.names
                    .get(&p.pane)
                    .is_some_and(|n| shorts.contains(n.as_str()))
                    || owned_ws.is_some_and(|ws| !p.workspace.is_empty() && ws == p.workspace)
            })
            .filter(|(pid, _)| {
                crate::sweep::untyped_since(crate::platform::terminal_input(**pid), ended)
            })
            .map(|(pid, p)| (*pid, p))
            .collect();
        let shell_panes: BTreeSet<u32> = tied.keys().copied().collect();
        // A same-uid unreadable pid keeps the tree only when it started at or
        // after its birth — session daemons older than it cannot have entered.
        // Under the floor (#577) an unreadable process keeps no tree whose
        // commits are safe: the tree is then regenerable.
        let unseen = if claim.floor {
            0
        } else {
            claim.born.map_or(probe.unseen.len(), |b| {
                crate::sweep::unseen_after(&cx.procs, &probe.unseen, b)
            })
        };
        let in_pr = match branch.as_deref() {
            Some(b) if ahead > 0 => {
                let (t, b, tip, prs) = (
                    tree.to_path_buf(),
                    b.to_string(),
                    tip.clone(),
                    list.to_vec(),
                );
                // A head it may have to fetch: off the executor.
                tokio::task::spawn_blocking(move || {
                    crate::worktree::in_merged_pr(&t, &b, &tip, &prs) == Ok(true)
                })
                .await
                .unwrap_or(false)
            }
            _ => false,
        } || in_reviewed;
        // The tree's own dev services hold nothing back: the retire below stops them, once
        // every other check has passed (#2014).
        let protect = crate::retire::protect_for(cx.state, &self.cfg.host, None);
        let served = crate::retire::own_services(Some(&*protect), t);
        let mut holders = probe.holders.clone();
        holders.retain(|p| !served.iter().any(|s| s.pids.contains(p)));
        if let Err(why) = crate::sweep::dead_tree(
            &crate::sweep::Dead {
                tree: &claim.tree,
                now: cx.now,
                branch: branch.as_deref(),
                tip: &tip,
                prs: list,
                ahead,
                in_pr,
                holders: &holders,
                shell_panes: &shell_panes,
                unseen,
            },
            &cx.procs,
            claim.after,
        ) {
            let why = match asked {
                Err(silent) if why.class() == crate::sweep::Class::Work => why.seen_now(silent),
                _ => why,
            };
            self.keep_retired_tree(rep, tree, repo, claim, Some(ahead), why)
                .await;
            return;
        }
        // A tree an agent took over may be the person's from before the fleet (#2968).
        let made = |s: &crate::state::Spawn| crate::retire::made_here(s, &self.cfg.host, t);
        if !cx.state.spawns.values().any(made)
            && let Some(why) = crate::sweep::before_fleet(t)
        {
            self.keep_retired_tree(rep, tree, repo, claim, Some(ahead), why)
                .await;
            return;
        }
        // The plan `retire --worktree` builds: a repo with no fleet.toml retires with the
        // defaults (`git worktree remove`, base origin/main); one that does not parse is
        // an error, not silently skipped. `stash` so nothing left uncommitted is lost.
        let cfg = if Path::new(repo).join(".agent-fleet/fleet.toml").exists()
            || self
                .cfg
                .config_dir
                .as_deref()
                .is_some_and(|m| m.join("fleet.toml").exists())
        {
            match crate::fleet_config::load_in(Path::new(repo), self.cfg.config_dir.as_deref()) {
                Ok((c, _)) => Some(c),
                Err(e) => {
                    self.keep_retired_tree(
                        rep,
                        tree,
                        repo,
                        claim,
                        Some(ahead),
                        Keep::unproven(format!("its fleet.toml: {e:#}")),
                    )
                    .await;
                    return;
                }
            }
        } else {
            None
        };
        let agent = claim
            .marked
            .clone()
            .or_else(|| claim.os.first().cloned())
            .unwrap_or_default();
        let base = cfg
            .as_ref()
            .map_or_else(|| "origin/main".to_string(), |c| c.base.clone());
        let home = crate::tmpdir::home();
        let patches = match crate::retire::patches_dir(
            cfg.as_ref().and_then(|c| c.retire_patches.as_deref()),
            home.as_deref(),
            &self.cfg.data_dir,
        ) {
            Ok(p) => p,
            Err(e) => {
                self.keep_retired_tree(
                    rep,
                    tree,
                    repo,
                    claim,
                    Some(ahead),
                    Keep::unproven(format!("{e:#}")),
                )
                .await;
                return;
            }
        };
        let cache = crate::cache::root()
            .map(|r| crate::cache::owned_by(cx.state, &self.cfg.host, &r, &agent, false))
            .unwrap_or_default();
        // An own tree takes its name-matched sibling trees with it; an attributed extra
        // tree's siblings each retire on their own attribution instead.
        let extra = if claim.siblings {
            crate::retire::extras(
                cx.state,
                &crate::retire::clones(cx.state, &self.cfg.host, Path::new(repo)),
                t,
                &agent,
            )
        } else {
            Default::default()
        };
        let merged = |tree: &Path, sha: &str| {
            let of = slug.as_deref().unwrap_or_default();
            slug.as_deref()
                .is_some_and(|r| crate::retire::merged_head(tree, r, sha))
                || crate::retire::reviewed::saved(cx.state, who.as_deref(), of, tree, sha)
                    == Some(true)
        };
        let reviewer = cx
            .state
            .spawns
            .values()
            .filter(|s| {
                !crate::state::borrowed(cx.state, s)
                    && s.result()
                        .and_then(|r| r.worktree.as_deref())
                        .is_some_and(|w| scan::real(w) == t)
            })
            .max_by_key(|s| s.since)
            .or_else(|| {
                claim
                    .marked
                    .as_deref()
                    .and_then(|a| crate::state::find_spawn(cx.state, a))
            })
            .is_some_and(|m| cx.state.reviewer_record(m))
            || in_reviewed;
        let own = crate::retire::script_of(cfg.as_ref(), Path::new(repo));
        let of = slug.as_deref().unwrap_or_default();
        let (script, unhooked) =
            crate::retire::judged_by(own, &self.containers, cx.state, who.as_deref(), of, tree)
                .await;
        let decide_cmd = format!("agent-fleet retire --worktree {t}");
        // The tree's owner's claude leftovers (#443): the profile its spawn record names.
        let transcripts = cfg.as_ref().map_or_else(Vec::new, |c| {
            crate::transcripts::for_agent_here(
                c,
                crate::state::find_spawn(cx.state, &agent).map(|s| s.request.profile.as_str()),
                t,
            )
        });
        let devin = cfg.as_ref().map_or_else(Vec::new, |c| {
            crate::devin::sessions_of(c, crate::state::find_spawn(cx.state, &agent), t)
        });
        let plan = crate::retire::Plan {
            checkout: Path::new(repo),
            script,
            unhooked,
            base: &base,
            patches: &patches,
            decide_cmd: &decide_cmd,
            cache: &cache,
            extra: &extra.take,
            unproven: &extra.kept,
            merged: &merged,
            reviewer,
            own: false,
            transcripts: &transcripts,
            devin: &devin,
            protect: Some(crate::retire::protect_for(cx.state, &self.cfg.host, None)),
            agent: (!agent.is_empty()).then_some(agent.as_str()),
        };
        // Nothing is resolved or closed unless the read itself says the retire goes.
        match crate::retire::assess(&plan, t, claim.decide) {
            crate::retire::Ready::Refused(why) => {
                self.keep_retired_tree(rep, tree, repo, claim, Some(ahead), why)
                    .await;
                return;
            }
            crate::retire::Ready::Go => {}
            _ => return,
        }
        // Each with the proof it was tied by, asked again right before it closes (#2864).
        let panes: Vec<BarePane> = probe
            .holders
            .iter()
            .filter_map(|pid| {
                let p = tied.get(pid)?;
                Some(BarePane {
                    pane: p.pane.clone(),
                    workspace: p.workspace.clone(),
                    shell: *pid,
                    proof: Proof::Owned {
                        since: ended,
                        checkout: PathBuf::from(repo),
                        owners: shorts.iter().map(|s| s.to_string()).collect(),
                    },
                })
            })
            .collect();
        // The table owns the move: a retire starts only on a dead tree, and ends in one of
        // its two listed exits.
        let start = crate::tree::Event::RetireStart {
            by: self.cfg.host.clone(),
            at: cx.now,
            after: chrono::Duration::from_std(claim.after).unwrap_or(chrono::Duration::MAX),
        };
        let tree_state = crate::tree::owned(cx.state, &self.cfg.host, t, claim.tree.clone());
        let Some(retiring) = crate::tree::next(&tree_state, &start) else {
            self.keep_retired_tree(
                rep,
                tree,
                repo,
                claim,
                Some(ahead),
                Keep::plain("its owner is not dead, or a retire owns it"),
            )
            .await;
            return;
        };
        // Nothing below runs unless this retire owns the tree: the claim is published and the
        // fold of the log says it is this attempt's. The probes above ran on a snapshot; the
        // claim is what stops a spawn from landing during the retire.
        // The attempt is when the claim is made, not when the pass began: a tree reached late in
        // a long pass would otherwise be claimed already old enough to recover (#505 review).
        let attempt = Utc::now();
        let live = match self
            .claim_tree(t, attempt, claim.marked.as_deref(), &claim.os, claim.after)
            .await
        {
            Ok(live) => live,
            Err(why) => {
                self.keep_retired_tree(rep, tree, repo, claim, Some(ahead), Keep::plain(why))
                    .await;
                return;
            }
        };
        let outcome = crate::retire::guarded_panes(
            &plan,
            t,
            claim.decide,
            crate::retire::WAIT,
            &panes,
            &self.cfg.mux,
            &|| self.panes.read().names(),
        )
        .await;
        let ended = match &outcome {
            Ok((
                crate::retire::Outcome::Retired
                | crate::retire::Outcome::Stashed(_)
                | crate::retire::Outcome::Gone,
                _,
            )) => crate::tree::Event::RetireDone { at: Utc::now() },
            Ok((crate::retire::Outcome::Refused(why), _)) => crate::tree::Event::RetireRefused {
                reason: why.to_string(),
            },
            Ok((crate::retire::Outcome::Kept, _)) => crate::tree::Event::RetireRefused {
                reason: "kept".into(),
            },
            Err(e) => crate::tree::Event::RetireRefused {
                reason: format!("{e:#}"),
            },
        };
        // The end goes through the table: `Retiring` lists both ends, so it is never refused.
        let done = matches!(
            crate::tree::end(&retiring, &ended),
            Ok(crate::tree::Tree::Retired { .. })
        );
        self.end_retire(t, attempt, done).await;
        drop(live);
        match outcome {
            Ok((
                o @ (crate::retire::Outcome::Retired | crate::retire::Outcome::Stashed(_)),
                clean,
            )) => {
                let stash = match &o {
                    crate::retire::Outcome::Stashed(f) => {
                        format!("; changes stashed in {f}")
                    }
                    _ => String::new(),
                };
                let freed = clean.freed.unwrap_or(0) + clean.extra_freed + clean.cache_freed;
                rep.freed += freed;
                rep.measured += clean.measured + clean.extra_measured + clean.cache_measured;
                rep.cleared.absorb(&clean.cleared);
                // A second tree that stays over unsaved work is a kept tree like any other.
                for (x, why) in &clean.for_lead {
                    let size = crate::sweep::measured_size(x).await;
                    rep.keep(scan::real(&x.to_string_lossy()), size, Keep::work(why));
                }
                let tail = clean.text();
                rep.removed.push(format!(
                    "{t} ({:.1} GB){stash}{}",
                    freed as f64 / 1e9,
                    if tail.is_empty() {
                        tail
                    } else {
                        format!(" ({tail})")
                    }
                ));
                eprintln!(
                    "agent-fleet host: dead worktree {t} retired ({:.1} GB){stash}",
                    freed as f64 / 1e9
                );
            }
            Ok((crate::retire::Outcome::Refused(why), _)) => {
                self.keep_retired_tree(rep, tree, repo, claim, Some(ahead), why)
                    .await;
            }
            Ok((crate::retire::Outcome::Kept | crate::retire::Outcome::Gone, _)) => {}
            Err(e) => {
                let why = Keep::of_error(&e);
                self.keep_retired_tree(rep, tree, repo, claim, Some(ahead), why)
                    .await;
            }
        }
    }

    /// What a kept extra tree still leaves behind (#442): its unpushed commits as a `git am`
    /// patch and its uncommitted work as a `git apply` one, under the stash root — the tree
    /// is never the only copy of either. The same two fixed filenames are rewritten each scan,
    /// so a long-kept tree never piles patches up. The first is what was written, if anything;
    /// the second why the changes were not: nobody let a patch hold a secret (#2567).
    fn kept_patches(
        &self,
        tree: &Path,
        repo: &str,
        ahead: Option<u64>,
    ) -> (Option<String>, Option<Keep>) {
        let ahead = ahead.or_else(|| {
            crate::worktree::git(tree, &["rev-list", "--count", "HEAD", "--not", "--remotes"])
                .and_then(|a| a.trim().parse::<u64>().ok())
        });
        let Some(ahead) = ahead else {
            return (None, None);
        };
        let cfg = (Path::new(repo).join(".agent-fleet/fleet.toml").exists()
            || self
                .cfg
                .config_dir
                .as_deref()
                .is_some_and(|m| m.join("fleet.toml").exists()))
        .then(|| crate::fleet_config::load_in(Path::new(repo), self.cfg.config_dir.as_deref()))
        .and_then(|r| r.ok().map(|(c, _)| c));
        let home = crate::tmpdir::home();
        let Ok(patches) = crate::retire::patches_dir(
            cfg.as_ref().and_then(|c| c.retire_patches.as_deref()),
            home.as_deref(),
            &self.cfg.data_dir,
        ) else {
            return (None, None);
        };
        let b = crate::retire::branch_of(tree);
        let name = if b.is_empty() {
            tree.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        } else {
            b.clone()
        };
        let mut wrote = Vec::new();
        if ahead > 0
            && let Ok(f) = crate::retire::stash_commits(tree, ahead, &patches, &name)
        {
            wrote.push(format!("{ahead} commit(s) in {}", f.display()));
        }
        let base = cfg.as_ref().map_or("origin/main", |c| c.base.as_str());
        let found = crate::retire::changes(tree, base, &b, false).unwrap_or_default();
        let secret = match found.is_empty() {
            true => None,
            false => crate::retire::kept_for_secret(tree).unwrap_or_else(Some),
        };
        if !found.is_empty()
            && secret.is_none()
            && let Ok(f) = crate::retire::save_patch(tree, &patches, &name, &found)
        {
            let fix = |f: PathBuf, what: &str| {
                let fixed = patches.join(format!("{}-{what}.patch", name.replace('/', "-")));
                match std::fs::rename(&f, &fixed) {
                    Ok(()) => fixed,
                    Err(_) => f,
                }
            };
            let fixed = crate::retire::Saved {
                file: fix(f.file, "uncommitted"),
                staged: f.staged.map(|f| fix(f, "staged")),
            };
            wrote.push(format!("changes in {fixed}"));
        }
        ((!wrote.is_empty()).then(|| wrote.join(" and ")), secret)
    }

    /// A due sweep's retire of dead agents' own worktrees (#438), one `removed`/`kept` line
    /// per candidate in `made` (linked worktree → its repo). A tree goes only when the fleet
    /// made it — a spawn record or the marker names an owner — every owner is provably down
    /// past `after`, its commits are safe (`sweep::dead_tree`), and `open_in` finds only
    /// idle pane shells inside; those panes are then closed, uncommitted changes stashed as
    /// a patch under the data dir, and the tree removed. A stale spawn record of a gone
    /// agent still claiming the tree is resolved failed first, so it stops naming the path.
    /// `prs` is the caller's answer to "the repo's PRs as `gh` knows them" —
    /// `retire::gh_prs` in the binary, a stub in tests. One `gh pr list` serves a whole
    /// sweep: the repo's answer is cached for the run (#903).
    pub(super) async fn retire_dead(
        &self,
        reps: &mut BTreeMap<String, crate::sweep::Report>,
        made: &[(PathBuf, String)],
        after: Duration,
        floor: bool,
        prs: impl Fn(&str) -> Vec<crate::worktree::Pr> + Send + Sync + 'static,
    ) {
        let state = match self.view() {
            Ok(v) => v.state.clone(),
            Err(e) => {
                eprintln!("agent-fleet host: dead worktrees skipped, no view: {e:#}");
                return;
            }
        };
        // `gh pr list` is a repo's answer, not a tree's: one call serves every candidate
        // the sweep asks the record proof about (#903).
        let prs_cache: std::sync::Mutex<BTreeMap<String, Vec<crate::worktree::Pr>>> =
            std::sync::Mutex::new(BTreeMap::new());
        // `'static` so `attributed`, whose `gh` read blocks for up to a minute, runs on the
        // blocking pool, not a tokio worker (#925).
        type PrsOf = dyn Fn(&str) -> Vec<crate::worktree::Pr> + Send + Sync;
        let prs: Arc<PrsOf> = Arc::new(move |slug: &str| {
            prs_cache
                .lock()
                .unwrap()
                .entry(slug.to_string())
                .or_insert_with(|| prs(slug))
                .clone()
        });
        let state = Arc::new(state);
        let owned = spawned_trees(&state, &self.cfg.host);
        let mut cx = self.dead_scan(&state).await;
        let now = cx.now;
        let lost: Vec<&crate::state::Spawn> = state
            .spawns
            .values()
            .filter(|s| {
                s.request.host == self.cfg.host
                    && s.request.session == self.cfg.session
                    && s.lost_tree(&s.request.branch)
            })
            .collect();
        let mut seen = HashSet::new();
        // Under the floor a lost agent's trees go last, after every other candidate.
        let mut made = made.to_vec();
        made.sort_by_key(|(tree, _)| {
            owned
                .get(&scan::real(&tree.to_string_lossy()))
                .is_some_and(|os| {
                    os.1.iter()
                        .any(|o| state.agents.lost_until(o, now).is_some())
                })
        });
        for (tree, repo) in &made {
            let t = scan::real(&tree.to_string_lossy());
            if !seen.insert(t.clone()) || !tree.exists() || self.not_ours(&t).is_some() {
                continue;
            }
            let marked = scan::marked_agent(&t);
            // The marker answers only for this instance's own agents —
            // `agent:<host>/<session>/`. Another instance's spawn on this machine, or a
            // mark a reset log forgot, names an owner this log can never prove dead:
            // the tree is never this sweep's (#903).
            if marked.as_deref().is_some_and(|a| {
                !a.starts_with(&crate::agent_id::agent_prefix(
                    &self.cfg.host,
                    &self.cfg.session,
                ))
            }) {
                continue;
            }
            let (mut spawned, mut os) = owned.get(&t).cloned().unwrap_or_default();
            // A tree an unanswered create left (#1390): of the spawn's repo, on its branch,
            // made after it asked, open in a window of its label. No record or marker names
            // it, so all must agree.
            let branch = crate::retire::branch_of(tree);
            let mut asked: Vec<_> = lost.iter().filter(|s| s.lost_tree(&branch)).collect();
            if !asked.is_empty() {
                let slug = crate::fleet_config::slug_of(Path::new(repo));
                let made_at = crate::sweep::made_at(&t).map(chrono::DateTime::<chrono::Utc>::from);
                asked.retain(|s| {
                    slug.as_deref()
                        .is_some_and(|r| r.eq_ignore_ascii_case(&s.request.repo))
                        && made_at.is_some_and(|at| {
                            at >= s.since && at <= s.answered().unwrap_or(s.since) + LATE_CREATE
                        })
                });
            }
            if !asked.is_empty() {
                let ws = self
                    .mux_trees(&mut cx.wtl, repo)
                    .await
                    .iter()
                    .find(|w| w["path"].as_str().is_some_and(|p| scan::real(p) == t))
                    .and_then(|w| w["open_workspace_id"].as_str())
                    .map(str::to_string);
                let label = ws.and_then(|ws| cx.windows.get(&ws));
                for s in asked {
                    if label.is_some_and(|l| *l == crate::state::label_of(&s.request)) {
                        spawned = true;
                        if !os.contains(&s.request.agent) {
                            os.push(s.request.agent.clone());
                        }
                    }
                }
            }
            if let Some(a) = &marked
                && !os.contains(a)
            {
                os.push(a.clone());
            }
            // #903: the records themselves can prove a tree the fleet made with nobody left to
            // down — the scan's `worktree.state` names it, under herdr's dir on the branch a
            // fleet PR ended on — and name a pane still up in one its owners all left.
            let att = {
                let (state, host, t, prs) =
                    (state.clone(), self.cfg.host.clone(), t.clone(), prs.clone());
                tokio::task::spawn_blocking(move || {
                    crate::retire::attributed(&state, &host, &t, &*prs)
                })
                .await
                .expect("attributed panicked")
            };
            if (!spawned
                && marked.is_none()
                && !scan::fleet_marked(&t, Some(repo))
                && att.record.is_none())
                || (os.is_empty() && att.record.is_none())
            {
                continue; // not the fleet's, or nobody it can prove dead
            }
            if !att.holders.is_empty() {
                // A pane up in it is a live holder, whoever the records name: the tree stays
                // and the report says why (#903).
                let lead = os
                    .iter()
                    .find_map(|o| {
                        crate::state::find_spawn(&state, o)
                            .map(|sp| crate::state::lead_now(&state, sp))
                    })
                    .unwrap_or_else(|| crate::event::COORDINATOR.into());
                let why = format!("{}{}", att.holders.join(", "), crate::sweep::Phrase::UpInIt);
                reps.entry(lead).or_default().keep(&t, 0, Keep::quiet(why));
                continue;
            }
            // A lead's tree is never the sweep's: leads retire only with --replace-lead.
            if os.iter().any(|o| {
                matches!(
                    state.roles.get(o).map(|r| r.level),
                    Some(crate::event::Level::DomainLead | crate::event::Level::RootCoordinator)
                )
            }) {
                continue;
            }
            // A record names a path, not the tree that stands there now (#2795).
            let orphaned = att.record.as_ref().and_then(|w| w.orphaned);
            if let Some(why) = crate::retire::not_theirs(&state, &os, &t, orphaned) {
                let lead = os
                    .iter()
                    .find_map(|o| {
                        crate::state::find_spawn(&state, o)
                            .map(|sp| crate::state::lead_now(&state, sp))
                    })
                    .unwrap_or_else(|| crate::event::COORDINATOR.into());
                reps.entry(lead).or_default().keep(&t, 0, Keep::quiet(why));
                continue;
            }
            // The earliest moment the tree provably existed — the oldest claiming
            // spawn's landing (its request while in flight), or the spawn marker's
            // mtime when no spawn claims it.
            let born = state
                .spawns
                .values()
                .filter(|s| {
                    os.contains(&s.request.agent)
                        && (s.trees().any(|w| scan::real(w) == t) || s.lost_tree(&branch))
                })
                // A failed spawn's tree may have landed any time after the request.
                .map(|s| {
                    if s.lost_tree(&branch) {
                        s.since
                    } else {
                        s.answered().unwrap_or(s.since)
                    }
                })
                .min()
                .or_else(|| {
                    scan::worktree_gitdir(&t)
                        .and_then(|g| std::fs::metadata(g.join(scan::SPAWN_MARK)).ok())
                        .and_then(|m| m.modified().ok())
                        .map(chrono::DateTime::<chrono::Utc>::from)
                })
                // No spawn and no marker: the record itself proves the tree existed at
                // `since` — its scan wrote it (#903).
                .or_else(|| att.record.as_ref().map(|w| w.since));
            // An owner is answered for when the log proves it dead or forgot it entirely
            // — a marker may name an agent the log no longer knows (#903).
            let answered = |o: &String| {
                !state.knows_agent(o, now)
                    || matches!(
                        crate::tree::tree_of(&state, std::slice::from_ref(o), now),
                        crate::tree::Tree::Dead { .. }
                    )
            };
            // An owner still up — or whose death nothing proves — keeps its tree silently:
            // no git, no lsof, no du on a live tree.
            let state_of = match crate::tree::tree_of(&state, &os, now) {
                t @ crate::tree::Tree::Dead { .. } => t,
                // With every owner proven dead or forgotten the records' own clock is the
                // dead-since proof: the state machine's Orphaned step reads it off the
                // `worktree.state` — else the marker's mtime is the bound — but never
                // earlier than a known owner's own down: the tree was lived in until the
                // latest of the two (#903).
                crate::tree::Tree::Foreign if os.iter().all(&answered) => att
                    .record
                    .as_ref()
                    .map(|w| w.agentless_since())
                    .or(born)
                    .into_iter()
                    .chain(os.iter().filter_map(|o| {
                        match crate::tree::tree_of(&state, std::slice::from_ref(o), now) {
                            crate::tree::Tree::Dead { since } => Some(since),
                            _ => None,
                        }
                    }))
                    .max()
                    .and_then(|at| {
                        crate::tree::next(
                            &crate::tree::Tree::Foreign,
                            &crate::tree::Event::Orphaned { at },
                        )
                    })
                    .unwrap_or(crate::tree::Tree::Foreign),
                _ => continue,
            };
            // No record's clock starts before the tree that stands there.
            let state_of = match (state_of, crate::sweep::made_at(&t)) {
                (crate::tree::Tree::Dead { since }, Some(made)) => crate::tree::Tree::Dead {
                    since: since.max(made.into()),
                },
                (other, _) => other,
            };
            // The floor's 10 minutes and its unseen-process pass hold only for a tree whose own
            // filesystem is still short (#577): one with room keeps `dead_tree_after`.
            let floor = floor && crate::sweep::short_here(self.fs, tree);
            // A tree the records alone prove (#903): dirty work in it is nobody's to stash —
            // it stops and is reported with its work written out — while an owned one still
            // stashes and goes. An owner the log forgot entirely is nobody's too.
            let ownerless = os.is_empty() || os.iter().all(|o| !state.knows_agent(o, now));
            // A lost agent's tree waits the day out (#2215), but under the floor, where it goes
            // only clean and pushed: nothing of it is stashed.
            let wait = crate::tree::dead_after(&state, &os, now);
            let lost = wait > crate::tree::DEAD_AFTER;
            let after = if lost {
                after.max(wait.to_std().unwrap_or(after))
            } else {
                after
            };
            let claim = Candidacy {
                os,
                marked,
                tree: state_of,
                after: if floor {
                    crate::sweep::FLOOR_DOWN
                } else {
                    after
                },
                born,
                siblings: !ownerless,
                stash_kept: ownerless,
                decide: (!ownerless && !lost).then_some(crate::retire::Decide::Sweep),
                floor,
            };
            // Its lines are its owner's lead's (#456): the first owner a spawn record names.
            let lead = claim
                .os
                .iter()
                .find_map(|o| {
                    crate::state::find_spawn(&state, o).map(|sp| crate::state::lead_now(&state, sp))
                })
                .unwrap_or_else(|| crate::event::COORDINATOR.into());
            let rep = reps.entry(lead).or_default();
            self.retire_tree(rep, &mut cx, tree, &t, repo, &claim).await;
        }
    }

    /// The extra worktrees `agent-trees.json` attributes to a retiring agent (#442): each one
    /// provably fleet-made — the marker names it, or it sits under the scratch roots an
    /// agent's own `git worktree add` lands in — retires under its own tree's guards
    /// (`retire_tree`): a tied idle pane shell is no holder, its commits must sit on a remote
    /// or a merged or closed PR's tip, uncommitted work is stashed. What still cannot go keeps
    /// its work in patches and is reported, never silently dropped.
    pub(super) async fn reap_extras(
        &self,
        rep: &mut crate::sweep::Report,
        attr: &crate::sweep::Attribution,
        live: &BTreeSet<String>,
        agent: &str,
    ) {
        let Some(trees) = attr.get(agent).filter(|t| !t.is_empty()) else {
            return;
        };
        let state = match self.view() {
            Ok(v) => v.state.clone(),
            Err(e) => {
                eprintln!("agent-fleet host: extra worktrees skipped, no view: {e:#}");
                return;
            }
        };
        // A lead's trees are never the sweep's, extras included: leads retire only with
        // --replace-lead, and that retire then takes them.
        if matches!(
            state.roles.get(agent).map(|r| r.level),
            Some(crate::event::Level::DomainLead | crate::event::Level::RootCoordinator)
        ) {
            return;
        }
        self.containers.begin();
        let mut cx = self.dead_scan(&state).await;
        // A spawn's own tree is its own retire's, never an extra's.
        let spawned: HashSet<String> = state
            .spawns
            .values()
            .filter_map(|s| s.result()?.worktree.as_deref().map(scan::real))
            .collect();
        for p in trees {
            let tree = std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
            let t = tree.to_string_lossy().into_owned();
            if !tree.exists() || self.not_ours(&t).is_some() {
                continue;
            }
            let marked = scan::marked_agent(&t);
            // Another agent's marked tree is its own retire's to take.
            if marked.as_deref().is_some_and(|a| a != agent) {
                continue;
            }
            if attr
                .iter()
                .any(|(a, s)| a != agent && live.contains(a) && s.contains(p))
            {
                rep.keep(t, 0, Keep::quiet(crate::sweep::Phrase::LiveUses.text()));
                continue;
            }
            if spawned.contains(&t) {
                continue;
            }
            // Only a proven fleet-made extra goes (`sweep::fleet_made`). Anything else stays.
            if !crate::sweep::fleet_made(&state, agent, &t, cx.now) {
                let why = crate::sweep::unproven_why(&tree);
                rep.keep(
                    t,
                    crate::sweep::measured_size(&tree).await,
                    Keep::plain(why),
                );
                continue;
            }
            let born = crate::sweep::made_at(&t).map(chrono::DateTime::<chrono::Utc>::from);
            let repo = crate::retire::main_of(&tree).unwrap_or_else(|| tree.clone());
            let repo = repo.to_string_lossy().into_owned();
            // The retire itself is the down proof: `gone` already filtered the agent as
            // gone for good, so the tree's own guards alone decide.
            let state_of = match crate::tree::tree_of(&state, &[agent.to_string()], cx.now) {
                t @ crate::tree::Tree::Dead { .. } => t,
                // Nothing proves a down: the retire record is the proof, dead as of now.
                _ => crate::tree::Tree::Dead { since: cx.now },
            };
            let claim = Candidacy {
                os: vec![agent.to_string()],
                marked,
                tree: state_of,
                after: Duration::ZERO,
                born,
                siblings: false,
                stash_kept: true,
                decide: Some(crate::retire::Decide::Sweep),
                floor: false,
            };
            self.retire_tree(rep, &mut cx, &tree, &t, &repo, &claim)
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::{fake_host_fs, host_on_fake, logged, put, put_at, repo_tree, role_of};

    /// A spawn of an agent that never came up, claiming `/w/a`, then `after` events of the host.
    fn stale_state(after: Vec<Known>) -> (State, DateTime<Utc>) {
        let req: SpawnRequested = serde_json::from_value(json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t", "worktree": "/w/a"
        }))
        .unwrap();
        let mut evs = vec![Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::SpawnRequested(Box::new(req)),
        )];
        evs.extend(after.into_iter().map(|b| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                b,
            )
        }));
        let evs: Vec<Event> = evs.into_iter().map(Envelope::into_event).collect();
        (State::fold(&evs), Utc::now() + chrono::Duration::hours(3))
    }

    fn retiring() -> Known {
        Known::WorktreeRetiring(WorktreeRetiring {
            host: "h".into(),
            path: "/w/a".into(),
            by: "h".into(),
            at: t_retire(),
            agent: None,
        })
    }

    fn t_retire() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-14T00:00:00Z")
            .unwrap()
            .into()
    }

    fn retire_ended(done: bool) -> Known {
        Known::WorktreeRetireEnded(WorktreeRetireEnded {
            host: "h".into(),
            path: "/w/a".into(),
            done,
            at: t_retire(),
        })
    }

    #[test]
    fn a_stale_claim_is_resolved_only_while_no_retire_owns_the_tree() {
        let after = Duration::from_secs(3600);
        let ids = |after_events: Vec<Known>| {
            let (s, now) = stale_state(after_events);
            stale_claims(&s, "h", "/w/a", None, after, now, None).len()
        };
        assert_eq!(ids(vec![]), 1, "control: a stale claim is resolved");
        assert_eq!(ids(vec![retiring()]), 0, "a retire owns the tree");
        assert_eq!(ids(vec![retiring(), retire_ended(true)]), 1, "after done");
        assert_eq!(
            ids(vec![retiring(), retire_ended(false)]),
            1,
            "after refused"
        );
    }

    #[test]
    fn the_retire_that_owns_the_tree_resolves_stale_claims_after_its_claim() {
        let after = Duration::from_secs(3600);
        let (s, now) = stale_state(vec![retiring()]);
        let n = |mine| stale_claims(&s, "h", "/w/a", None, after, now, mine).len();
        assert_eq!(n(None), 0, "a stranger writes nothing under a retire");
        assert_eq!(n(Some(t_retire() + chrono::Duration::minutes(1))), 0);
        assert_eq!(n(Some(t_retire())), 1, "the owning attempt does");
        let (s, now) = stale_state(vec![]);
        assert_eq!(claims_on(&s, "h", "/w/a", None).len(), 1);
        assert_eq!(claims_on(&s, "other", "/w/a", None).len(), 0);
        let _ = now;
    }

    /// #505 review E: a live retire's entry goes with its guard, on a return or a panic, and
    /// never takes another attempt's entry for the same tree.
    #[test]
    fn a_live_retire_leaves_with_its_guard_and_only_its_own_entry() {
        let set: Mutex<HashSet<(String, DateTime<Utc>)>> = Mutex::default();
        let (a, b) = (t_retire(), t_retire() + chrono::Duration::minutes(1));
        let first = LiveRetire::new(&set, "h:/w/a".into(), a);
        let second = LiveRetire::new(&set, "h:/w/a".into(), b);
        drop(second);
        assert_eq!(
            *set.lock().unwrap(),
            HashSet::from([("h:/w/a".to_string(), a)]),
            "the second attempt took only its own entry"
        );
        drop(first);
        assert!(set.lock().unwrap().is_empty());
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _live = LiveRetire::new(&set, "h:/w/a".into(), a);
            panic!("in guarded_panes");
        }));
        assert!(panicked.is_err());
        assert!(
            set.lock().unwrap().is_empty(),
            "a panic does not leave it live"
        );
    }

    #[test]
    fn a_retire_nothing_runs_is_ended_by_its_host_once_old_enough() {
        let (s, _) = stale_state(vec![retiring()]);
        let key = crate::state::worktree_key("h", "/w/a");
        let live: HashSet<(String, DateTime<Utc>)> = HashSet::new();
        let at = t_retire();
        let found = |host: &str, live: &HashSet<(String, DateTime<Utc>)>, now| {
            orphaned_retires(&s, host, live, now)
        };
        assert_eq!(
            found("h", &live, at + chrono::Duration::minutes(30)),
            [("/w/a".to_string(), at)],
            "after a restart nothing is live"
        );
        assert!(found("h", &live, at + chrono::Duration::minutes(1)).is_empty());
        assert!(
            found(
                "h",
                &HashSet::from([(key.clone(), at)]),
                at + chrono::Duration::minutes(30)
            )
            .is_empty(),
            "a retire this process runs is left alone"
        );
        assert_eq!(
            found(
                "h",
                &HashSet::from([(key, at + chrono::Duration::minutes(1))]),
                at + chrono::Duration::minutes(30)
            )
            .len(),
            1,
            "another attempt of the same tree being live does not shield this one"
        );
        assert!(found("other", &live, at + chrono::Duration::minutes(30)).is_empty());
        let (s, _) = stale_state(vec![retiring(), retire_ended(false)]);
        assert!(
            orphaned_retires(&s, "h", &live, at + chrono::Duration::minutes(30)).is_empty(),
            "an ended retire needs nothing"
        );
    }

    /// A spawn of `agent:h/s/a` in `/w/a` that answered (`ok`), then `after` events of the host.
    fn answered_state(ok: bool, after: Vec<Known>) -> State {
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
        let req: SpawnRequested = serde_json::from_value(json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t", "worktree": "/w/a"
        }))
        .unwrap();
        let request = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::SpawnRequested(Box::new(req)),
        );
        let result = host(Known::SpawnResult(SpawnResult {
            branch: None,
            agent: "agent:h/s/a".into(),
            ok,
            pane: ok.then(|| "p".into()),
            worktree: ok.then(|| "/w/a".into()),
            error: (!ok).then(|| "x".into()),
            model: None,
        }))
        .re(&request.id);
        let mut evs = vec![request, result];
        evs.extend(after.into_iter().map(host));
        let evs: Vec<Event> = evs.into_iter().map(Envelope::into_event).collect();
        State::fold(&evs)
    }

    #[test]
    fn the_kill_scan_and_retirement_agree_on_a_spawn_whose_agent_went_down() {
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
        let now = Utc::now() + chrono::Duration::minutes(5);
        let a = "agent:h/s/a";
        let booting = answered_state(true, vec![]);
        assert!(live_claim(&booting, a, now), "booting holds its tree");
        let went = answered_state(true, vec![up, down]);
        let owners = [a.to_string()];
        assert!(matches!(
            crate::tree::tree_of(&went, &owners, now),
            crate::tree::Tree::Dead { .. }
        ));
        assert!(
            !live_claim(&went, a, now),
            "the kill scan no longer claims what retirement calls dead"
        );
        let failed = answered_state(false, vec![]);
        assert!(!live_claim(&failed, a, now), "a failed spawn holds nothing");
    }

    /// A spawn of `agent:h/s/a` asked into `worktree` (none: a fresh tree), not answered.
    fn asked_state(worktree: Option<&str>) -> State {
        let mut req = json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        });
        if let Some(w) = worktree {
            req["worktree"] = w.into();
        }
        let req: SpawnRequested = serde_json::from_value(req).unwrap();
        let request = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::SpawnRequested(Box::new(req)),
        );
        State::fold(&[request.into_event()])
    }

    #[test]
    fn the_kill_scan_claims_a_tree_only_for_a_live_spawn() {
        let a = "agent:h/s/a";
        let all = vec![("/w/a".to_string(), true), ("/w/m".to_string(), true)];
        let up = HashSet::new();
        let none = |_: &str| None;
        let marked = |p: &str| (p == "/w/m").then(|| a.to_string());
        let fresh = Utc::now() + chrono::Duration::minutes(5);
        let stale = Utc::now() + crate::tree::DEAD_AFTER + chrono::Duration::minutes(5);
        let claimed = |s: &State, now, marks: &dyn Fn(&str) -> Option<String>| {
            let mut c: Vec<String> = spawn_claims(s, "h", &up, &all, now, marks)
                .1
                .into_iter()
                .collect();
            c.sort();
            c
        };
        let booting = answered_state(true, vec![]);
        assert_eq!(
            claimed(&booting, fresh, &none),
            ["/w/a"],
            "booting holds its tree"
        );
        assert!(
            claimed(&booting, stale, &none).is_empty(),
            "a stale boot holds nothing"
        );
        let (owners, _) = spawn_claims(&booting, "h", &up, &all, stale, &none);
        assert_eq!(owners["/w/a"], [a], "a stale boot still owns its tree");
        // #1430: an adopted agent's tree is its own while it is up, and never a grave after.
        let mut adopted = booting.clone();
        for sp in adopted.spawns.values_mut() {
            sp.adopted = true;
        }
        let is_up = HashSet::from([a.to_string()]);
        let (owners, _) = spawn_claims(&adopted, "h", &is_up, &all, stale, &none);
        assert_eq!(owners["/w/a"], [a]);
        let (owners, claims) = spawn_claims(&adopted, "h", &up, &all, fresh, &none);
        assert!(
            owners.is_empty() && claims.is_empty(),
            "{owners:?} {claims:?}"
        );
        let failed = answered_state(false, vec![]);
        assert!(
            claimed(&failed, fresh, &marked).is_empty(),
            "a failed spawn holds nothing"
        );
        let asked = asked_state(Some("/w/a"));
        assert_eq!(
            claimed(&asked, fresh, &none),
            ["/w/a"],
            "a fresh claim holds its tree"
        );
        assert!(
            claimed(&asked, stale, &none).is_empty(),
            "a stale claim holds nothing"
        );
        let fresh_tree = asked_state(None);
        assert_eq!(
            claimed(&fresh_tree, fresh, &marked),
            ["/w/m"],
            "its marker claims"
        );
        assert!(
            claimed(&fresh_tree, stale, &marked).is_empty(),
            "a stale marker claims nothing"
        );
    }

    #[test]
    fn a_failed_spawns_tree_is_a_grave_only_once_it_has_been_dead_as_long_as_a_retire_waits() {
        let s = answered_state(false, vec![]);
        let answered = s.spawns.values().next().unwrap().answered().unwrap();
        let all = vec![("/w/a".to_string(), true)];
        let trees = ground_trees(&s, "h", &all, answered + chrono::Duration::minutes(10));
        assert_eq!(
            trees["/w/a"],
            crate::tree::Tree::Dead { since: answered },
            "dead since the answer, not since the epoch"
        );
        let owners = HashMap::new();
        let (claimed, up, on_disk, unanswered) = (
            HashSet::new(),
            HashSet::new(),
            HashSet::new(),
            HashSet::new(),
        );
        let recorded = vec![];
        let assigned: Vec<String> = vec![];
        let split = |now: DateTime<Utc>| {
            let trees = ground_trees(&s, "h", &all, now);
            dead_worktrees(&Ground {
                all: &all,
                assigned: &assigned,
                owners: &owners,
                claimed: &claimed,
                up: &up,
                recorded: &recorded,
                on_disk: &on_disk,
                unanswered: &unanswered,
                marked: &|_, _| true,
                trees: &trees,
                now,
            })
            .0
        };
        assert!(split(answered + chrono::Duration::minutes(10)).is_empty());
        assert_eq!(split(answered + chrono::Duration::hours(2)), ["/w/a"]);
    }

    #[test]
    fn a_tree_a_retire_owns_is_not_kill_ground() {
        let s = answered_state(false, vec![retiring()]);
        let answered = s.spawns.values().next().unwrap().answered().unwrap();
        let now = answered + chrono::Duration::hours(2);
        let all = vec![("/w/a".to_string(), true)];
        let trees = ground_trees(&s, "h", &all, now);
        assert!(matches!(trees["/w/a"], crate::tree::Tree::Retiring { .. }));
        let owners = HashMap::new();
        let (claimed, up, on_disk, unanswered) = (
            HashSet::new(),
            HashSet::new(),
            HashSet::new(),
            HashSet::new(),
        );
        let (recorded, assigned): (Vec<(String, String)>, Vec<String>) = (vec![], vec![]);
        let kill_ground = |trees: &HashMap<String, crate::tree::Tree>| {
            dead_worktrees(&Ground {
                all: &all,
                assigned: &assigned,
                owners: &owners,
                claimed: &claimed,
                up: &up,
                recorded: &recorded,
                on_disk: &on_disk,
                unanswered: &unanswered,
                marked: &|_, _| true,
                trees,
                now,
            })
            .0
        };
        assert!(
            kill_ground(&trees).is_empty(),
            "a retire's tree is kill ground"
        );
        let dead = HashMap::from([(
            "/w/a".to_string(),
            crate::tree::Tree::Dead {
                since: now - chrono::Duration::hours(2),
            },
        )]);
        assert_eq!(kill_ground(&dead), ["/w/a"], "control: the dead tree is");
    }

    #[cfg(unix)]
    #[test]
    fn a_main_checkout_reached_through_a_symlink_is_not_linked_ground() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("real/repo");
        std::fs::create_dir_all(&repo).unwrap();
        let link = tmp.path().join("link/repo");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        let w = WorktreeState {
            host: "h".into(),
            herdr: false,
            path: repo.canonicalize().unwrap().to_string_lossy().into(),
            repo: link.to_string_lossy().into(),
            branch: Some("main".into()),
            head: "0".repeat(40),
            unpushed: 0,
            dirty: 0,
            dirty_submodules: 0,
            files: Vec::new(),
            last_commit: Utc::now(),
            in_main: true,
        };
        let (path, linked) = worktree_ground(&w);
        assert_eq!(path, repo.canonicalize().unwrap().to_string_lossy());
        assert!(!linked, "a main checkout is never unheld-worktree ground");
    }

    #[test]
    fn a_linked_tree_outside_herdr_worktrees_is_never_unheld_kill_ground() {
        let now = Utc::now();
        let stray = scan::Proc {
            start: None,
            ppid: 1,
            cpu_ms: 0,
            rss_kb: 10,
            name: "node".into(),
            cwd: Some("/repo/main/.claude/worktrees/x/x".into()),
            deleted: false,
            args: None,
            started: Some(now - chrono::Duration::hours(1)),
            pgid: Some(41),
            sid: None,
            zombie: false,
            service: None,
        };
        let procs = scan::Procs(HashMap::from([(41, stray.clone())]));
        let before = scan::Procs(HashMap::from([(41, stray)]));
        let all = vec![
            ("/herdr/repo/free".to_string(), true),
            ("/repo/main/.claude/worktrees/x".to_string(), true),
        ];
        let owners = HashMap::new();
        let claimed = HashSet::new();
        let up = HashSet::new();
        let assigned = Vec::new();
        let recorded = Vec::new();
        let on_disk: HashSet<String> = all.iter().map(|(p, _)| p.clone()).collect();
        let unanswered = HashSet::new();
        let marked = |_: &str, _: Option<&str>| false;
        let ground = Ground {
            trees: &HashMap::new(),
            now: Utc::now(),
            all: &all,
            assigned: &assigned,
            owners: &owners,
            claimed: &claimed,
            up: &up,
            recorded: &recorded,
            on_disk: &on_disk,
            unanswered: &unanswered,
            marked: &marked,
        };
        let unheld = unheld_worktrees(&ground, Some("/herdr"));
        assert_eq!(unheld, vec!["/herdr/repo/free"]);
        assert!(
            scan::unheld_strays(&procs, &before, &unheld, &HashSet::new(), now).is_empty(),
            "a person's own tree outside herdr's root is never kill ground"
        );
        assert!(
            unheld_worktrees(&ground, None).is_empty(),
            "without herdr's root there is no unheld ground"
        );
    }

    #[test]
    fn another_instances_tree_under_herdrs_root_is_never_this_hosts_ground() {
        // #721: two instances share one herdr worktree dir. Each spawn marks its tree with its
        // agent id, whose session names the instance.
        let marks = |p: &str| match p {
            "/herdr/app/mine" => Some("agent:h/s/dv-1".to_string()),
            "/herdr/app/theirs" | "/herdr/served/theirs" | "/herdr/served/kept" => {
                Some("agent:h/other/dv-2".to_string())
            }
            _ => None,
        };
        // The served repo's trees come from its own worktree list; one of them is another
        // instance's, one this host recorded before that instance's marker could matter.
        let all = vec![
            ("/herdr/served".to_string(), false),
            ("/herdr/served/theirs".to_string(), true),
            ("/herdr/served/kept".to_string(), true),
            ("/herdr/served/unmarked".to_string(), true),
        ];
        let under_root = [
            "/herdr/served/theirs",
            "/herdr/app/mine",
            "/herdr/app/theirs",
            "/herdr/app/by-hand",
        ]
        .map(String::from);
        let recorded = HashSet::from(["/herdr/served/kept".to_string()]);
        let ours = |a: &str| a.starts_with("agent:h/s/");
        let got = instance_ground(all, &under_root, &marks, &ours, &recorded);
        let paths: Vec<&str> = got.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/herdr/served",
                "/herdr/served/kept",
                "/herdr/served/unmarked",
                "/herdr/app/mine"
            ],
            "another session's tree is out, served or not; an unserved tree joins only on this \
             session's own mark; a recorded tree stays"
        );
        assert!(
            got.iter()
                .all(|(p, linked)| *linked == (p != "/herdr/served"))
        );
    }

    #[test]
    fn a_tree_another_instance_with_the_same_session_name_marked_is_not_ground() {
        // #731 review: two instances on one machine, both on herdr session `s`. Their markers
        // share `agent:h/s/`; only the agent this instance's log holds makes a tree its own.
        let marks = |p: &str| match p {
            "/herdr/app/mine" | "/herdr/served/mine" => Some("agent:h/s/dv-1".to_string()),
            "/herdr/app/twin" | "/herdr/served/twin" => Some("agent:h/s/dv-2".to_string()),
            _ => None,
        };
        let all = vec![
            ("/herdr/served".to_string(), false),
            ("/herdr/served/mine".to_string(), true),
            ("/herdr/served/twin".to_string(), true),
            ("/herdr/served/by-hand".to_string(), true),
        ];
        let under_root =
            ["/herdr/app/mine", "/herdr/app/twin", "/herdr/app/by-hand"].map(String::from);
        let ours = |a: &str| a == "agent:h/s/dv-1";
        let got = instance_ground(all, &under_root, &marks, &ours, &HashSet::new());
        let paths: Vec<&str> = got.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/herdr/served",
                "/herdr/served/mine",
                "/herdr/served/by-hand",
                "/herdr/app/mine"
            ],
            "the twin's trees are out, served or not; an unmarked tree of a served repo stays"
        );
    }

    #[test]
    fn a_marker_agent_is_this_instances_only_if_its_log_holds_it() {
        let mut s = State::default();
        let up = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/dv-1".into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        );
        s.apply(&up.into_event());
        assert!(instance_agent(&s, "agent:h/s/", "agent:h/s/dv-1"));
        assert!(
            !instance_agent(&s, "agent:h/s/", "agent:h/s/dv-2"),
            "same prefix, another instance's agent"
        );
        assert!(!instance_agent(&s, "agent:h/x/", "agent:h/s/dv-1"));
    }

    #[test]
    fn herdr_and_tmux_hosts_read_herdrs_worktree_dir_as_ground_an_orca_host_does_not() {
        assert!(Mux::herdr("/tmp/herdr.sock").reads_herdr_ground());
        // tmux makes its trees under herdr's root (`Tmux::worktree_create_in`): a stray there
        // must be provable as an orphan.
        let tmux = Mux::Tmux(std::sync::Arc::new(
            crate::mux::Tmux::new("i", "s").unwrap(),
        ));
        assert!(tmux.reads_herdr_ground());
        assert!(herdr_ground(&tmux).is_some());
        let orca = Mux::orca("orca-ide", "i");
        assert!(!orca.reads_herdr_ground());
        assert_eq!(
            herdr_ground(&orca),
            None,
            "an Orca host scans no herdr root"
        );
        assert!(herdr_ground(&Mux::herdr("/tmp/herdr.sock")).is_some());
    }

    #[test]
    fn a_scratch_worktree_named_for_a_live_agent_is_held_until_it_is_gone() {
        // #317: `<agent>-check`, made by the agent itself, not by spawn.
        let now = Utc::now();
        let stray = scan::Proc {
            start: None,
            ppid: 1,
            cpu_ms: 0,
            rss_kb: 10,
            name: "cargo".into(),
            cwd: Some("/herdr/repo/dv-3976-check/gen".into()),
            deleted: false,
            args: None,
            started: Some(now - chrono::Duration::hours(1)),
            pgid: Some(41),
            sid: None,
            zombie: false,
            service: None,
        };
        let procs = scan::Procs(HashMap::from([(41, stray.clone())]));
        let before = scan::Procs(HashMap::from([(41, stray)]));
        let all = vec![("/herdr/repo/dv-3976-check".to_string(), true)];
        let proved = |names: &[&str]| {
            let (owners, up, assigned, recorded) =
                (HashMap::new(), HashSet::new(), Vec::new(), Vec::new());
            let no_marker = |_: &str, _: Option<&str>| false;
            let claimed: HashSet<String> = named_claims(&all, "/herdr", names, &owners, &no_marker)
                .into_iter()
                .collect();
            let on_disk: HashSet<String> = all.iter().map(|(p, _)| p.clone()).collect();
            let unanswered = HashSet::new();
            let marked = |_: &str, _: Option<&str>| false;
            let ground = Ground {
                trees: &HashMap::new(),
                now: Utc::now(),
                all: &all,
                assigned: &assigned,
                owners: &owners,
                claimed: &claimed,
                up: &up,
                recorded: &recorded,
                on_disk: &on_disk,
                unanswered: &unanswered,
                marked: &marked,
            };
            let unheld = unheld_worktrees(&ground, Some("/herdr"));
            scan::unheld_strays(&procs, &before, &unheld, &HashSet::new(), now)
        };
        assert!(proved(&["dv-3976", "s-1"]).is_empty(), "held by dv-3976");
        assert!(!proved(&["dv-39761"]).is_empty(), "dv-39761 is no claimant");
        assert_eq!(
            proved(&[]),
            HashMap::from([(41, scan::UNHELD_WHY)]),
            "its agent gone: an orphan"
        );
        // A tree the fleet spawned keeps its recorded owner: no name match claims it.
        let owners = HashMap::from([(all[0].0.clone(), vec!["agent:h/s/gone".to_string()])]);
        let no_marker = |_: &str, _: Option<&str>| false;
        assert!(named_claims(&all, "/herdr", &["dv-3976"], &owners, &no_marker).is_empty());
        let marker = |_: &str, _: Option<&str>| true;
        assert!(named_claims(&all, "/herdr", &["dv-3976"], &HashMap::new(), &marker).is_empty());
    }

    #[test]
    fn a_tree_named_for_an_up_agent_or_its_up_lead_is_held_on_any_host() {
        // #366: a worker on host a made `book-<lead>` over ssh on host h: no spawn record.
        let all = vec![
            ("/herdr/repo/af-lead-review".to_string(), true), // fleet-made, recorded owner gone
            ("/herdr/repo/book-af-lead".to_string(), true),
            ("/herdr/repo/s-366-check".to_string(), true),
            ("/herdr/repo/s-366-marked".to_string(), true), // fleet-made, marker only
        ];
        let ev = |known: Known| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:a".into(),
                },
                "p",
                known,
            )
            .into_event()
        };
        let up = |agent: &str| {
            ev(Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "a".into(),
                kind: Some("claude".into()),
                state: AgentState::Working,
                pane: Some("w:1".into()),
            }))
        };
        let down = |agent: &str| {
            ev(Known::AgentDown(AgentDown {
                agent: agent.into(),
                reason: None,
                session: None,
            }))
        };
        let role = |agent: &str, level: Level, lead: Option<&str>| {
            ev(Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(Into::into),
                domain: None,
            }))
        };
        let (coord, lead, worker) = ("agent:a/s/coord", "agent:a/s/af-lead", "agent:a/s/s-366");
        let roles = [
            role(coord, Level::RootCoordinator, None),
            role(lead, Level::ImplementationLead, Some(coord)),
            role(worker, Level::Implementer, Some(lead)),
        ];
        let owners = HashMap::from([(
            "/herdr/repo/af-lead-review".to_string(),
            vec!["agent:a/s/gone".to_string()],
        )]);
        let marker = |p: &str, _: Option<&str>| p.ends_with("-marked");
        let held = |events: &[Event]| {
            let mut s = State::default();
            for e in roles.iter().chain(events) {
                s.apply(e);
            }
            up_named_claims(&all, "/herdr", &s, &owners, &marker)
        };
        let both = vec!["/herdr/repo/book-af-lead", "/herdr/repo/s-366-check"];
        // a tree the fleet made keeps its recorded owner: no name match claims it
        assert_eq!(held(&[up(coord), up(lead), up(worker)]), both);
        // the worker down, its direct lead up: the worker's tree is still held
        assert_eq!(held(&[up(coord), up(lead), up(worker), down(worker)]), both);
        // its lead down too: the root coordinator above them holds nothing, or every
        // hand-made tree of every worker it ever spawned would stay held while it runs
        assert_eq!(
            held(&[up(coord), up(lead), up(worker), down(worker), down(lead)]),
            Vec::<String>::new()
        );
        // and a worker the root coordinator leads directly holds nothing once it is down
        let direct = role(worker, Level::Implementer, Some(coord));
        assert!(held(&[up(coord), up(worker), direct, down(worker)]).is_empty());
    }

    #[test]
    fn an_unheld_worktree_stray_is_proved_until_a_live_agent_holds_it() {
        let now = Utc::now();
        let stray = scan::Proc {
            start: None,
            ppid: 1,
            cpu_ms: 0,
            rss_kb: 10,
            name: "node".into(),
            cwd: Some("/wt/free/x".into()),
            deleted: false,
            args: None,
            started: Some(now - chrono::Duration::hours(1)),
            pgid: Some(40),
            sid: None,
            zombie: false,
            service: None,
        };
        let procs = scan::Procs(HashMap::from([(40, stray.clone())]));
        let before = scan::Procs(HashMap::from([(40, stray.clone())]));
        let all = vec![
            ("/wt/free".to_string(), true),
            ("/wt/main".to_string(), false),
        ];
        let owners = HashMap::new();
        let claimed = HashSet::new();
        let up = HashSet::new();
        let recorded = Vec::new();
        let on_disk: HashSet<String> = all.iter().map(|(p, _)| p.clone()).collect();
        let unanswered = HashSet::new();
        let marked = |_: &str, _: Option<&str>| false;
        let no_one = State::default();
        let assigned: Vec<String> = no_one
            .assigned_worktrees("h")
            .into_iter()
            .filter_map(|(_, t)| t)
            .collect();
        let ground = Ground {
            trees: &HashMap::new(),
            now: Utc::now(),
            all: &all,
            assigned: &assigned,
            owners: &owners,
            claimed: &claimed,
            up: &up,
            recorded: &recorded,
            on_disk: &on_disk,
            unanswered: &unanswered,
            marked: &marked,
        };
        let unheld = unheld_worktrees(&ground, Some("/wt"));
        assert_eq!(unheld, vec!["/wt/free"], "a main checkout is never unheld");
        let claimed_one: HashSet<String> = ["/wt/free".to_string()].into_iter().collect();
        let ground = Ground {
            trees: &HashMap::new(),
            now: Utc::now(),
            claimed: &claimed_one,
            ..ground
        };
        assert!(
            unheld_worktrees(&ground, Some("/wt")).is_empty(),
            "a spawn in flight claims the tree"
        );
        let exclude = HashSet::new();
        assert_eq!(
            scan::unheld_strays(&procs, &before, &unheld, &exclude, now),
            HashMap::from([(40, scan::UNHELD_WHY)]),
            "a folded state with no agent for the tree proves the stray"
        );

        // The same process once a live agent's answered spawn assigns the tree: visible, not
        // killable, as `LIVE_WHY`.
        let agent = "agent:h/s/a";
        let req: SpawnRequested = serde_json::from_value(json!({
            "name": "a", "agent": agent, "host": "h", "session": "s", "repo": "owner/repo",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let ask = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/coord".into(),
            },
            "p",
            Known::SpawnRequested(Box::new(req)),
        );
        let answer = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: agent.into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/wt/free".into()),
                error: None,
                model: None,
            }),
        )
        .re(ask.id.clone());
        let up_event = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Working,
                pane: Some("w:1".into()),
            }),
        );
        let mut state = State::default();
        for e in [ask, answer, up_event] {
            state.apply(&e.into_event());
        }
        let assigned: Vec<String> = state
            .assigned_worktrees("h")
            .into_iter()
            .filter_map(|(_, t)| t)
            .collect();
        let ground = Ground {
            trees: &HashMap::new(),
            now: Utc::now(),
            all: &all,
            assigned: &assigned,
            owners: &owners,
            claimed: &claimed,
            up: &up,
            recorded: &recorded,
            on_disk: &on_disk,
            unanswered: &unanswered,
            marked: &marked,
        };
        assert!(unheld_worktrees(&ground, Some("/wt")).is_empty());
        assert_eq!(
            scan::live_strays(&procs, &before, &assigned, &exclude, now, scan::ORPHAN_MIN),
            HashMap::from([(40, scan::LIVE_WHY)])
        );
    }

    #[test]
    fn dead_worktrees_split_the_fleets_graves_from_live_ground() {
        let all = vec![
            ("/r/main".to_string(), false),      // a main checkout: live always
            ("/hd/w/a".to_string(), true),       // record, owner down: retired
            ("/hd/w/b".to_string(), true),       // record, but assigned: live
            ("/else/c".to_string(), true),       // record, owner down: retired
            ("/else/d".to_string(), true),       // record, owner up: live
            ("/else/h".to_string(), true),       // human's herdr tree, no record: live
            ("/hd/w/a/inner".to_string(), true), // live nested inside a retired root
            ("/hd/w/next".to_string(), true),    // a pending spawn's claim: live
            ("/hd/w/marked".to_string(), true),  // no record, spawn's marker: retired
        ];
        // first cwd inside the tree claims it; an assigned cwd also claims an off-disk record
        let assigned = vec!["/hd/w/b/sub".to_string(), "/hd/w/assigned/x".to_string()];
        let owners = HashMap::from([
            ("/hd/w/a".to_string(), vec!["gone-agent".to_string()]),
            ("/hd/w/b".to_string(), vec!["up-agent".to_string()]),
            ("/else/c".to_string(), vec!["gone-agent".to_string()]),
            ("/else/d".to_string(), vec!["up-agent".to_string()]),
            ("/hd/w/a/inner".to_string(), vec!["up-agent".to_string()]),
        ]);
        let claimed = HashSet::from(["/hd/w/next".to_string()]);
        let up = HashSet::from(["up-agent".to_string()]);
        let recorded = vec![
            ("/hd/w/old".to_string(), "/r/main".to_string()), // gone, unmarked: live ground
            ("/hd/w/old-f".to_string(), "/r/main".to_string()), // gone, marked: a grave
            ("/hd/w/b".to_string(), "/r/main".to_string()),   // on disk: not gone
            ("/hd/w/assigned".to_string(), "/r/main".to_string()), // off disk, assigned
            ("/hd/w/silent".to_string(), "/r/mum".to_string()), // repo did not answer: never gone
        ];
        let on_disk: HashSet<String> = all.iter().map(|(p, _)| p.clone()).collect();
        let unanswered: HashSet<String> = ["/r/mum".to_string()].into_iter().collect();
        let marked = |p: &str, _repo: Option<&str>| matches!(p, "/hd/w/marked" | "/hd/w/old-f");
        let (retired, gone, live) = dead_worktrees(&Ground {
            trees: &HashMap::new(),
            now: Utc::now(),
            all: &all,
            assigned: &assigned,
            owners: &owners,
            claimed: &claimed,
            up: &up,
            recorded: &recorded,
            on_disk: &on_disk,
            unanswered: &unanswered,
            marked: &marked,
        });
        assert_eq!(retired, vec!["/hd/w/a", "/else/c", "/hd/w/marked"]);
        assert_eq!(gone, vec!["/hd/w/old-f"]);
        assert!(live.contains(&"/hd/w/a/inner".to_string()));
        assert!(live.contains(&"/else/h".to_string()));
        assert!(live.contains(&"/r/main".to_string()));
        assert!(!live.iter().any(|p| retired.contains(p) || gone.contains(p)));
    }

    /// A spawn request of `agent:h/s/b` naming tree `/w/b`, made at `ts`, unanswered; returns
    /// its id.
    fn spawn_b(host: &Host, ts: DateTime<Utc>) -> String {
        let req: SpawnRequested = serde_json::from_value(json!({
            "name": "b", "agent": "agent:h/s/b", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t", "worktree": "/w/b"
        }))
        .unwrap();
        let actor = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/b".into(),
        };
        put_at(host, actor, Known::SpawnRequested(Box::new(req)), ts)
    }

    fn retire_ends(host: &Host) -> Vec<WorktreeRetireEnded> {
        logged(host, |e| match &e.body {
            Body::Known(Known::WorktreeRetireEnded(d)) => Some(d.clone()),
            _ => None,
        })
    }

    const HOUR: Duration = Duration::from_secs(3600);

    /// #505 review T1, D: a retire takes a dead tree. Its claim is written, the stale spawn claim
    /// on the tree is resolved failed, no end is written while it runs, and the tree is live
    /// here until the guard is dropped. The resolution restarts the owner's dead clock; the
    /// claim does not judge the tree again, so that does not refuse it.
    #[tokio::test]
    async fn a_retire_claims_a_dead_tree_and_resolves_its_stale_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let attempt = Utc::now();
        let id = spawn_b(&host, attempt - chrono::Duration::hours(3));
        let os = ["agent:h/s/b".to_string()];
        let live = host
            .claim_tree("/w/b", attempt, None, &os, HOUR)
            .await
            .expect("the tree is taken");
        let claims = logged(&host, |e| match &e.body {
            Body::Known(Known::WorktreeRetiring(d)) => Some(d.at),
            _ => None,
        });
        assert_eq!(claims, [attempt], "one claim, of this attempt");
        let resolved = logged(&host, |e| match &e.body {
            Body::Known(Known::SpawnResult(r)) => Some((e.re.clone(), r.ok)),
            _ => None,
        });
        assert_eq!(resolved, [(Some(id), false)], "the stale claim is resolved");
        assert!(retire_ends(&host).is_empty(), "no end while it runs");
        let key = (crate::state::worktree_key("h", "/w/b"), attempt);
        assert!(host.retiring_live.lock().unwrap().contains(&key));
        drop(live);
        assert!(host.retiring_live.lock().unwrap().is_empty());
    }

    /// #505 review T1: a spawn still in flight on the tree refuses the retire after its claim:
    /// the claim is ended, not done, and nothing stays live.
    #[tokio::test]
    async fn a_retire_ends_its_claim_when_a_spawn_claims_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let attempt = Utc::now();
        spawn_b(&host, attempt - chrono::Duration::minutes(1));
        let os = ["agent:h/s/b".to_string()];
        let got = host.claim_tree("/w/b", attempt, None, &os, HOUR).await;
        assert!(got.is_err_and(|why| why.contains("a spawn claims it")));
        let ends = retire_ends(&host);
        assert_eq!(ends.len(), 1);
        assert!(ends[0].at == attempt && !ends[0].done);
        let v = host.view().unwrap();
        assert!(
            !v.state
                .retiring
                .contains_key(&crate::state::worktree_key("h", "/w/b"))
        );
        assert!(host.retiring_live.lock().unwrap().is_empty());
    }

    /// #617 review: a pending spawn in a checkout nested inside the tree is a claim on the
    /// outer tree too: removing the outer tree would remove its workplace with it.
    #[tokio::test]
    async fn a_retire_ends_its_claim_when_a_spawn_claims_a_tree_inside_it() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        spawn_of_agent(&host, "agent:h/s/rv", Some("/w/b/src/platform"));
        let got = host.claim_tree("/w/b", Utc::now(), None, &[], HOUR).await;
        assert!(got.is_err_and(|why| why.contains("a spawn claims it")));
        let ends = retire_ends(&host);
        assert_eq!(ends.len(), 1);
        assert!(!ends[0].done);
    }

    /// #505 review T1: a tree another attempt holds is not taken, and that attempt keeps it.
    #[tokio::test]
    async fn a_retire_does_not_take_a_tree_another_attempt_holds() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let first = Utc::now();
        let host_actor = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let claim = |at| {
            Known::WorktreeRetiring(WorktreeRetiring {
                host: "h".into(),
                path: "/w/b".into(),
                by: "h".into(),
                at,
                agent: None,
            })
        };
        put(&host, host_actor, claim(first));
        let attempt = first + chrono::Duration::minutes(1);
        let got = host.claim_tree("/w/b", attempt, None, &[], HOUR).await;
        assert!(got.is_err_and(|why| why.contains("not taken")));
        let v = host.view().unwrap();
        let key = crate::state::worktree_key("h", "/w/b");
        assert_eq!(v.state.retiring.get(&key).map(|r| r.at), Some(first));
        assert!(host.retiring_live.lock().unwrap().is_empty());
    }

    /// A spawn request of `agent` on host `h` naming `worktree`, if any; returns its id.
    fn spawn_of_agent(host: &Host, agent: &str, worktree: Option<&str>) -> String {
        let req: SpawnRequested = serde_json::from_value(json!({
            "name": "n", "agent": agent, "host": "h", "session": "s", "repo": "r",
            "branch": "n", "profile": "p", "brief": "x", "why": "t", "worktree": worktree
        }))
        .unwrap();
        let actor = Actor {
            kind: ActorKind::Agent,
            id: agent.into(),
        };
        put(host, actor, Known::SpawnRequested(Box::new(req)))
    }

    /// #505 review: a fresh spawn of the agent that marked the tree names no worktree, and only
    /// `claims_on` sees it: it refuses the retire.
    #[tokio::test]
    async fn a_retire_is_refused_by_a_spawn_of_the_agent_that_marked_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        spawn_of_agent(&host, "agent:h/s/m", None);
        let got = host
            .claim_tree("/w/m", Utc::now(), Some("agent:h/s/m"), &[], HOUR)
            .await;
        assert!(got.is_err_and(|why| why.contains("a spawn claims it")));
    }

    /// #505 review: a spawn answered into the tree whose agent is not up yet is booting there;
    /// only its result names the tree, and it refuses the retire.
    #[tokio::test]
    async fn a_retire_is_refused_by_a_spawn_booting_into_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let id = spawn_of_agent(&host, "agent:h/s/d", None);
        let ok = Known::SpawnResult(SpawnResult {
            branch: None,
            agent: "agent:h/s/d".into(),
            ok: true,
            pane: Some("w:9".into()),
            worktree: Some("/w/d".into()),
            error: None,
            model: None,
        });
        let ev = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            ok,
        )
        .re(&id)
        .into_event();
        host.replica.lock().unwrap().append(&ev).unwrap();
        let v = host.view().unwrap();
        assert!(v.state.spawns[&id].result().is_some_and(|r| r.ok));
        let got = host.claim_tree("/w/d", Utc::now(), None, &[], HOUR).await;
        assert!(got.is_err_and(|why| why.contains("not dead")));
    }

    /// #505 review D: an extra `reap_extras` decreed dead, whose owner nothing records, is
    /// taken; an owner that is up refuses the claim.
    #[tokio::test]
    async fn a_retire_claim_asks_only_whether_something_came_alive() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let now = Utc::now();
        let extra = ["agent:h/s/c".to_string()];
        let live = host.claim_tree("/w/c", now, None, &extra, HOUR).await;
        assert!(live.is_ok(), "an unrecorded owner is not alive");
        drop(live);
        let up = ["agent:h/s/a".to_string()];
        assert!(host.view().unwrap().state.agents.contains_key(&up[0]));
        let got = host.claim_tree("/w/a", now, None, &up, HOUR).await;
        assert!(got.is_err_and(|why| why.contains("not dead")));
    }

    /// An unended retire is ended by the scan itself, not only by a due sweep: a sweep that
    /// never runs must not leave the tree `Retiring` for good (#505 review, B).
    #[tokio::test]
    async fn the_scan_ends_an_unended_retire_without_a_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let at = chrono::Utc::now() - chrono::Duration::hours(2);
        let start = host.presence(Known::WorktreeRetiring(WorktreeRetiring {
            host: "h".into(),
            path: "/w/a".into(),
            by: "h".into(),
            at,
            agent: None,
        }));
        host.replica
            .lock()
            .unwrap()
            .append(&start.into_event())
            .unwrap();
        host.recover_pass().await;
        let v = host.view().unwrap();
        assert!(
            !v.state
                .retiring
                .contains_key(&crate::state::worktree_key("h", "/w/a")),
            "the scan ended no retire"
        );
    }

    #[tokio::test]
    async fn the_view_a_scan_reads_has_its_unended_retires_ended() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let at = chrono::Utc::now() - RETIRE_STUCK - chrono::Duration::minutes(1);
        let start = host.presence(Known::WorktreeRetiring(WorktreeRetiring {
            host: "h".into(),
            path: "/w/a".into(),
            by: "h".into(),
            at,
            agent: None,
        }));
        host.replica
            .lock()
            .unwrap()
            .append(&start.into_event())
            .unwrap();
        let key = crate::state::worktree_key("h", "/w/a");
        assert!(host.view().unwrap().state.retiring.contains_key(&key));
        let v = host.scan_view().await.unwrap();
        assert!(
            !v.state.retiring.contains_key(&key),
            "the scan read an unended retire"
        );
    }

    /// #456: the dead-tree sweep's lines go per lead; the coordinator keeps only what has no
    /// lead, and every lead's full share stays whole for selection when it is sent.
    #[test]
    fn the_dead_tree_report_is_split_per_lead() {
        let report = |removed: &[&str], kept: &[&str]| crate::sweep::Report {
            freed: 200_000_000,
            removed: removed.iter().map(|r| r.to_string()).collect(),
            kept: kept
                .iter()
                .map(|k| {
                    (
                        k.to_string(),
                        crate::sweep::KEPT_TELL_FLOOR + 1,
                        Keep::plain("w"),
                    )
                })
                .collect(),
            ..Default::default()
        };
        let by_lead = BTreeMap::from([
            (COORDINATOR.to_string(), report(&["/w/c"], &["/w/ck"])),
            ("agent:h/s/l1".to_string(), report(&["/w/a"], &["/w/ak"])),
            ("agent:h/s/l2".to_string(), report(&[], &["/w/told"])),
        ]);
        let split = split_dead(by_lead);
        let (own, leads) = (split.own, split.leads);
        assert_eq!(own.removed, ["/w/c"]);
        assert_eq!(
            own.kept.len(),
            1,
            "the raw coordinator share is selected later"
        );
        assert_eq!(leads.len(), 2, "both lead shares stay whole: {leads:?}");
        let (lead, d) = &leads[0];
        assert_eq!(lead, "agent:h/s/l1");
        assert_eq!(d.removed, ["/w/a"]);
        assert_eq!(d.kept.len(), 1);
        assert_eq!(
            split.lead_full.removed,
            ["/w/a"],
            "the stored report keeps it"
        );
        assert!(
            !split.lead_full.removed.contains(&"/w/c".to_string()),
            "the coordinator's own share is already in the host report"
        );
    }

    /// #456: selection shapes only the tell; the full share keeps every line for
    /// `sweep-last.json` and an ask's answer.
    #[test]
    fn the_dead_tree_full_share_keeps_what_its_info_filters() {
        let report = crate::sweep::Report {
            kept: vec![
                ("/w/live".into(), 0, Keep::plain("in use")),
                ("/w/small".into(), 5, Keep::work("dirty")),
                (
                    "/w/db".into(),
                    0,
                    Keep::hook_said(
                        "unproven: unreadable /w/db/data (owner uid 999): Permission denied",
                    ),
                ),
            ],
            ..Default::default()
        };
        let by_lead = BTreeMap::from([(crate::event::COORDINATOR.to_string(), report)]);
        let split = split_dead(by_lead);
        let (own, leads) = (split.own, split.leads);
        assert!(leads.is_empty());
        assert_eq!(own.kept.len(), 3, "the report on disk loses nothing");
    }

    /// #476: each lead's share goes out as its own tell, and only a share whose tell went out
    /// counts its kept trees as told; a failed one is told again next time.
    #[tokio::test]
    async fn only_a_dead_tree_share_that_was_sent_counts_as_told() {
        let share = |kept: &str| crate::sweep::Report {
            freed: 200_000_000,
            kept: vec![(
                kept.to_string(),
                crate::sweep::KEPT_TELL_FLOOR + 1,
                Keep::plain("w"),
            )],
            ..Default::default()
        };
        let leads = vec![
            ("agent:h/s/l1".to_string(), share("/w/a")),
            ("agent:h/s/l2".to_string(), share("/w/b")),
        ];
        let sent = std::cell::RefCell::new(Vec::new());
        let told = tell_leads(leads, "sweep", &HashSet::new(), |lead, kind, text| {
            let ok = lead != "agent:h/s/l2";
            sent.borrow_mut().push((lead, kind, text));
            async move { ok }
        })
        .await;
        let sent = sent.into_inner();
        assert_eq!(sent.len(), 2, "one tell per lead");
        assert_eq!(sent[0].0, "agent:h/s/l1");
        assert!(
            sent[0].2.contains("/w/a") && !sent[0].2.contains("/w/b"),
            "{sent:?}"
        );
        assert!(sent[1].2.contains("/w/b"), "{sent:?}");
        assert_eq!(told, ["kept /w/a w"], "l2's tell failed: told again later");
    }

    /// #456: a share that freed 0.0 GB still sends the INFO its fresh kept work earns;
    /// an unreadable-path keep leaves as its one BLOCKED ask beside it.
    #[tokio::test]
    async fn a_zero_freed_dead_share_sends_fresh_work_info_and_its_unreadable_ask() {
        let unreadable = "unproven: unreadable /w/db/data (owner uid 999): Permission denied";
        let share = crate::sweep::Report {
            kept: vec![
                (
                    "/w/big".into(),
                    crate::sweep::KEPT_TELL_FLOOR + 1,
                    Keep::work("dirty"),
                ),
                ("/w/db".into(), 0, Keep::hook_said(unreadable)),
            ],
            ..Default::default()
        };
        let sent = std::cell::RefCell::new(Vec::new());
        let told = tell_leads(
            vec![("agent:h/s/l1".into(), share)],
            "sweep",
            &HashSet::new(),
            |lead, kind, text| {
                sent.borrow_mut().push((lead, kind, text));
                async move { true }
            },
        )
        .await;
        let sent = sent.into_inner();
        assert_eq!(
            sent.len(),
            2,
            "the ask and the fresh-work INFO go out: {sent:?}"
        );
        assert_eq!(sent[0].1, "BLOCKED");
        assert!(sent[0].2.contains("/w/db"), "{sent:?}");
        assert_eq!(sent[1].1, "INFO");
        assert!(sent[1].2.contains("/w/big"), "{sent:?}");
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(told.contains(&format!("kept /w/db {unreadable}")));
        assert!(told.contains(&"kept /w/big dirty".to_string()));
    }

    /// #1390: herdr finished a `worktree.create` it never answered, so no record names the
    /// tree and its pane's shell is bare. Repo, branch, time made and window label tie it to
    /// that spawn. A tree stays when the window has another label, the create was refused, the
    /// tree is older than the request, or the spawn is of another repo.
    #[tokio::test]
    async fn the_sweep_removes_the_tree_a_failed_spawn_left() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        // The runner's own unreadable processes are not this test's: one would keep the tree
        // (#2875). `an_unreadable_process_keeps_a_dead_agents_tree` holds that rule.
        host.dead_probe
            .set(crate::sweep::holders_only_probe)
            .unwrap();
        let old = chrono::Utc::now() - chrono::Duration::minutes(3);
        let failed = |name: &str, repo: &str, error: &str| {
            let agent = format!("agent:h/s/{name}");
            let req: SpawnRequested = serde_json::from_value(json!({
                "name": name, "agent": agent, "host": "h", "session": "s", "repo": repo,
                "branch": "feat", "profile": "p", "brief": "x", "why": "t"
            }))
            .unwrap();
            let lead = Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/lead".into(),
            };
            let by = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let mut ask = Envelope::new(lead, "p", Known::SpawnRequested(Box::new(req)));
            ask.ts = old;
            let mut res = Envelope::new(
                by,
                "p",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent,
                    ok: false,
                    pane: None,
                    worktree: None,
                    error: Some(format!("worktree.create: {error}")),
                    model: None,
                }),
            )
            .re(&ask.id);
            res.ts = old;
            for ev in [ask.into_event(), res.into_event()] {
                host.replica.lock().unwrap().append(&ev).unwrap();
            }
        };
        // A tree of `o/r`, made a minute after the spawns asked unless `made` says else.
        let tree = |name: &str, made: chrono::TimeDelta| {
            let (co, wt) = repo_tree(&root, name);
            let ok = std::process::Command::new("git")
                .args(["remote", "add", "origin", "https://github.com/o/r.git"])
                .current_dir(&co)
                .status();
            assert!(ok.unwrap().success());
            crate::sweep::made_then(&wt, (old + made).into());
            (wt, co.to_string_lossy().into_owned())
        };
        let soon = chrono::TimeDelta::minutes(1);
        let (wt1, co1) = tree("lost", soon);
        let (wt2, co2) = tree("other", soon);
        let (wt3, co3) = tree("refused", soon);
        let (wt4, co4) = tree("early", -soon);
        let (wt5, co5) = tree("elsewhere", soon);
        let silent = "herdr did not reply to worktree.create within 30s";
        failed("rv", "o/r", silent);
        failed("refused", "o/r", "branch feat is already checked out");
        failed("early", "o/r", silent);
        failed("elsewhere", "o/other", silent);
        // A pane shell as herdr starts it on Linux: no login dash, no argument. It reads a
        // terminal nobody types into, so it has no child, and it is reparented like a pane's.
        // Its stderr is no terminal, so it stays non-interactive and reads no rc file.
        let shell = |wt: &Path, tty: &Path| -> u32 {
            let out = std::process::Command::new("bash")
                .args([
                    "-c",
                    "bash -c 'exec -a /usr/bin/zsh bash <>\"$0\"' \"$0\" >/dev/null 2>&1 & echo -n $!",
                ])
                .arg(tty)
                .current_dir(wt)
                .output()
                .unwrap();
            let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
            for _ in 0..500 {
                let argv = scan::args_of(pid).ok().flatten().unwrap_or_default();
                if argv.trim() == "/usr/bin/zsh" {
                    return pid;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the fake pane shell {pid} never became zsh");
        };
        let pty = crate::platform::pty::Pty::open();
        let sh1 = shell(&wt1, &pty.path);
        // Last read when the tree was made: a terminal's time starts at its creation.
        pty.read_at((old + soon).into());
        let pane = json!({ "pane_id": "w9", "workspace_id": "ws9", "agent": null,
            "agent_status": "unknown" });
        *fake.bare.lock().unwrap() = vec![pane];
        *fake.shell_pids.lock().unwrap() = HashMap::from([("w9".into(), sh1 as u64)]);
        // herdr labels every tree with the repo's name; the window carries the spawn's label.
        let windows = [
            (&wt1, "ws9", "rv"),
            (&wt2, "ws10", "mine"),
            (&wt3, "ws11", "refused"),
            (&wt4, "ws12", "early"),
            (&wt5, "ws13", "elsewhere"),
        ];
        *fake.worktrees.lock().unwrap() = windows
            .map(|(wt, ws, _)| json!({ "path": wt, "label": "repo", "open_workspace_id": ws }))
            .into();
        *fake.workspaces.lock().unwrap() = windows
            .map(|(_, ws, label)| (ws.to_string(), label.to_string()))
            .into();
        let made: Vec<(PathBuf, String)> = [
            (&wt1, co1),
            (&wt2, co2),
            (&wt3, co3),
            (&wt4, co4),
            (&wt5, co5),
        ]
        .map(|(w, c)| (w.clone(), c))
        .into();
        let mut by_lead = BTreeMap::new();
        host.retire_dead(
            &mut by_lead,
            &made,
            Duration::from_secs(60),
            false,
            |_: &str| vec![],
        )
        .await;
        unsafe {
            libc::kill(sh1 as i32, libc::SIGKILL);
        }
        for wt in [&wt2, &wt3, &wt4, &wt5] {
            assert!(wt.exists(), "{}: {by_lead:?}", wt.display());
        }
        assert!(!wt1.exists(), "{by_lead:?}");
        assert_eq!(*fake.closed.lock().unwrap(), ["w9"]);
    }

    /// #1452: a real retire of a dead Devin agent's tree runs `devin rm` for its session.
    #[tokio::test]
    async fn a_retired_devin_agents_session_is_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let old = chrono::Utc::now() - chrono::Duration::hours(8);
        let (co, wt) = repo_tree(&root, "devin");
        std::fs::create_dir(co.join(".agent-fleet")).unwrap();
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.d]\nkind = \"devin\"\n\
             [[rules]]\nprofile = \"d\"\n",
        )
        .unwrap();
        let cli = crate::devin::cli_dir().unwrap();
        let bin = cli.join("_versions/current/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log = bin.join("asked");
        std::fs::write(
            bin.join("devin"),
            format!("#!/bin/sh\necho \"$@\" >> {}\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(bin.join("devin"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let db = crate::devin::tests::test_db(&cli);
        db.execute(
            "insert or replace into sessions values ('cord-bistro', ?1, ?2, ?2)",
            rusqlite::params![wt.to_string_lossy(), old.timestamp() + 60],
        )
        .unwrap();
        let agent = "agent:h/s/dv";
        let req: SpawnRequested = serde_json::from_value(json!({
            "name": "dv", "agent": agent, "host": "h", "session": "s", "repo": "o/r",
            "branch": "feat", "profile": "d", "brief": "x", "why": "t"
        }))
        .unwrap();
        let lead = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/lead".into(),
        };
        let by = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let mut ask = Envelope::new(lead, "p", Known::SpawnRequested(Box::new(req)));
        ask.ts = old;
        let mut res = Envelope::new(
            by,
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: agent.into(),
                ok: true,
                pane: None,
                worktree: Some(wt.to_string_lossy().into_owned()),
                error: None,
                model: None,
            }),
        )
        .re(&ask.id);
        res.ts = old;
        for ev in [ask.into_event(), res.into_event()] {
            host.replica.lock().unwrap().append(&ev).unwrap();
        }
        let made = vec![(wt.clone(), co.to_string_lossy().into_owned())];
        let mut by_lead = BTreeMap::new();
        host.retire_dead(
            &mut by_lead,
            &made,
            Duration::from_secs(3600),
            false,
            |_: &str| vec![],
        )
        .await;
        // As in the dead-tree test below: an unreadable process younger than the tree keeps it.
        let procs = scan::Procs::read();
        let ambient = scan::open_in(&root)
            .await
            .map(|p| p.unseen)
            .unwrap_or_default();
        if crate::sweep::unseen_after(&procs, &ambient, old) > 0 {
            return;
        }
        assert!(!wt.exists(), "{by_lead:?}");
        for _ in 0..1000 {
            if std::fs::read_to_string(&log).is_ok_and(|s| s.contains("cord-bistro\n")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let asked = std::fs::read_to_string(&log).unwrap();
        assert!(asked.contains("rm --force cord-bistro\n"), "{asked}");
    }

    /// #438 end to end on a fake herdr: the proved dead tree's pane is closed and the tree
    /// removed; a lead's, an in-place spawn's, a stranger's-shell and a live owner's stay.
    #[tokio::test]
    async fn the_sweep_retires_only_a_proved_dead_agents_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "working").await;
        let old = chrono::Utc::now() - chrono::Duration::hours(8);
        let host_actor = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let put = |e: Envelope<Known>| {
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        };
        let spawned = |agent: &str, name: &str, wt: &Path, in_place: bool, claim: bool| {
            let req: SpawnRequested = serde_json::from_value(json!({
                "name": name, "agent": agent, "host": "h", "session": "s", "repo": "o/r",
                "issue": 1, "branch": "feat", "profile": "p", "brief": "x", "why": "t",
                "worktree": claim.then(|| wt.to_string_lossy()),
                "in_place": in_place
            }))
            .unwrap();
            let mut ask = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/lead".into(),
                },
                "p",
                Known::SpawnRequested(Box::new(req)),
            );
            ask.ts = old;
            let mut res = Envelope::new(
                host_actor(),
                "p",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: agent.into(),
                    ok: true,
                    pane: Some("w:9".into()),
                    worktree: Some(wt.to_string_lossy().into_owned()),
                    error: None,
                    model: None,
                }),
            )
            .re(&ask.id);
            res.ts = old;
            put(ask);
            put(res);
        };
        let down = |agent: &str| {
            let mut u = Envelope::new(
                host_actor(),
                "p",
                Known::AgentUp(AgentUp {
                    agent: agent.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Working,
                    pane: Some("w:9".into()),
                }),
            );
            u.ts = old - chrono::Duration::hours(1);
            put(u);
            let mut d = Envelope::new(
                host_actor(),
                "p",
                Known::AgentDown(AgentDown {
                    agent: agent.into(),
                    reason: Some("gone".into()),
                    session: None,
                }),
            );
            d.ts = old;
            put(d);
        };
        // w9: dv's tree, dead 8 h, its shell tied by the worktree's label. w10: a shell in
        // fx's dead tree, but the pane is remembered as someone else's. A lead, an in-place
        // spawn and a live owner each hold a tree too.
        let (co1, wt1) = repo_tree(&root, "ret");
        let (_co2, wt2) = repo_tree(&root, "lead");
        let (_co3, wt3) = repo_tree(&root, "inplace");
        let (co4, wt4) = repo_tree(&root, "foreign");
        let (_co5, wt5) = repo_tree(&root, "live");
        let (co6, wt6) = repo_tree(&root, "typed");
        // Forgotten by the log: the spawn mark, three days old, is all that is left of its
        // agent. Its shell was read after the mark was written, over a day ago.
        let (co7, wt7) = repo_tree(&root, "forgot");
        let mark = scan::worktree_gitdir(&wt7.to_string_lossy())
            .unwrap()
            .join(scan::SPAWN_MARK);
        std::fs::write(&mark, "agent:h/s/gone").unwrap();
        let days = |n: u64| std::time::SystemTime::now() - Duration::from_secs(n * 24 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&mark)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(days(3)))
            .unwrap();
        spawned("agent:h/s/dv", "dv", &wt1, false, false);
        down("agent:h/s/dv");
        spawned("agent:h/s/ty", "ty", &wt6, false, false);
        down("agent:h/s/ty");
        spawned("agent:h/s/lead2", "lead2", &wt2, false, false);
        down("agent:h/s/lead2");
        host.replica
            .lock()
            .unwrap()
            .append(&role_of("agent:h/s/lead2", Level::DomainLead, None))
            .unwrap();
        // The handoff shape: an in-place spawn carrying a pinned checkout — it owns no tree.
        spawned("agent:h/s/ip", "ip", &wt3, true, true);
        down("agent:h/s/ip");
        spawned("agent:h/s/fx", "fx", &wt4, false, false);
        down("agent:h/s/fx");
        spawned("agent:h/s/lv", "lv", &wt5, false, false);
        host.agent_up(
            "w:11",
            &json!({ "name": "lv", "agent": "claude", "agent_status": "working" }),
        )
        .await;
        // A bare pane's shell: argv[0] `-<shell>`, no children, and reparented — its pane's
        // launcher gone — so `finish` counts it the dead agent's own and stops it.
        let shell = |wt: &Path, stdin: &Path| -> u32 {
            let out = std::process::Command::new("bash")
                .args([
                    "-c",
                    "bash -c 'exec -a -zsh sleep 600' <\"$0\" &>/dev/null & echo -n $!",
                ])
                .arg(stdin)
                .current_dir(wt)
                .output()
                .unwrap();
            let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
            // #661: the background `bash -c` execs into the fake shell a moment later; under
            // load the sweep could read it still as `bash` and stop it as a stranger's process.
            for _ in 0..500 {
                let argv = scan::args_of(pid).ok().flatten().unwrap_or_default();
                if argv.starts_with("-zsh") {
                    return pid;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the fake pane shell {pid} never became -zsh");
        };
        // Real terminals: one read last before its agent ended, one typed into since.
        let (quiet, used) = (
            crate::platform::pty::Pty::open(),
            crate::platform::pty::Pty::open(),
        );
        let sh1 = shell(&wt1, &quiet.path);
        let sh4 = shell(&wt4, Path::new("/dev/null"));
        let sh6 = shell(&wt6, &used.path);
        let left = crate::platform::pty::Pty::open();
        let sh7 = shell(&wt7, &left.path);
        left.read_at(days(2));
        quiet.read_at(std::time::SystemTime::from(old) - Duration::from_secs(60));
        used.read_at(std::time::SystemTime::now());
        // #2014: a `dev up` service of dv's tree still runs; it keeps nothing back.
        use crate::retire::dev_service_tests::{Service, claims, record};
        let dev = claims();
        let service = Service::start(&wt1);
        record(&dev, 1, &wt1.to_string_lossy(), &service);
        *fake.bare.lock().unwrap() = vec![
            json!({ "pane_id": "w9", "workspace_id": "w9ws", "agent": null,
                "agent_status": "unknown" }),
            json!({ "pane_id": "w10", "workspace_id": "w10ws", "agent": null,
                "agent_status": "unknown" }),
            json!({ "pane_id": "w11b", "workspace_id": "w11bws", "agent": null,
                "agent_status": "unknown" }),
            json!({ "pane_id": "w12", "workspace_id": "w12ws", "agent": null,
                "agent_status": "unknown" }),
        ];
        *fake.shell_pids.lock().unwrap() = HashMap::from([
            ("w9".into(), sh1 as u64),
            ("w10".into(), sh4 as u64),
            ("w11b".into(), sh6 as u64),
            ("w12".into(), sh7 as u64),
        ]);
        // Neither label is one a spawn record gives (`dv #1`, `ty #1`): the windows are tied by
        // the tree's own directory, as once that record is pruned.
        *fake.worktrees.lock().unwrap() = vec![
            json!({ "path": wt1, "label": "ret-wt", "open_workspace_id": "w9ws" }),
            json!({ "path": wt6, "label": "typed-wt", "open_workspace_id": "w11bws" }),
            json!({ "path": wt7, "label": "forgot-wt", "open_workspace_id": "w12ws" }),
        ];
        host.panes.lock().unwrap().set_name("w10", "someone-else");
        let made: Vec<(PathBuf, String)> = [&wt1, &wt2, &wt3, &wt4, &wt5, &wt6, &wt7]
            .into_iter()
            .zip([&co1, &_co2, &_co3, &co4, &_co5, &co6, &co7])
            .map(|(w, c)| (w.clone(), c.to_string_lossy().into_owned()))
            .collect();
        // A close that lands during a drain retires nothing; the dead-tree sweep below takes
        // the tree, as the restarted host's would.
        host.drain("test".into(), tokio::time::Instant::now());
        host.retire_closed(
            "agent:h/s/dv".into(),
            "o/r".into(),
            wt1.to_string_lossy().into_owned(),
            Some(1),
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(wt1.exists(), "refused while draining");
        let mut by_lead = BTreeMap::new();
        host.retire_dead(
            &mut by_lead,
            &made,
            Duration::from_secs(3600),
            false,
            |_: &str| vec![],
        )
        .await;
        // #456: the dead agent's tree is its lead's to hear about (its spawn's writer here).
        let ret = |r: &crate::sweep::Report| {
            r.removed.iter().any(|l| l.contains("ret-wt"))
                || r.kept.iter().any(|(p, ..)| p.contains("ret-wt"))
        };
        assert_eq!(
            by_lead
                .iter()
                .filter(|(_, r)| ret(r))
                .map(|(l, _)| l.as_str())
                .collect::<Vec<_>>(),
            ["agent:h/s/lead"],
            "{by_lead:?}"
        );
        let mut rep = crate::sweep::Report::default();
        for r in by_lead.into_values() {
            rep.removed.extend(r.removed);
            rep.kept.extend(r.kept);
        }
        unsafe {
            libc::kill(sh4 as i32, libc::SIGKILL);
            libc::kill(sh6 as i32, libc::SIGKILL);
            libc::kill(sh7 as i32, libc::SIGKILL);
        }
        // Taken; or, where this machine hides a process younger than the tree, kept for that
        // and never for its shell.
        let why = rep.kept.iter().find(|(p, ..)| p.contains("forgot-wt"));
        match why {
            None => assert!(!wt7.exists(), "{rep:?}"),
            Some((.., why)) => assert!(why.contains("unreadable"), "{why}"),
        }
        assert!(wt6.exists(), "typed into after its agent ended: {rep:?}");
        assert!(
            !fake.closed.lock().unwrap().contains(&"w11b".to_string()),
            "{rep:?}"
        );
        // A same-uid process /proc hides keeps the tree only when it started after the
        // spawn landed: session daemons older than it cannot have entered it. The retire
        // case runs wherever nothing unreadable postdates it; the keep asserts either way.
        let procs = scan::Procs::read();
        let ambient = scan::open_in(&root)
            .await
            .map(|p| p.unseen)
            .unwrap_or_default();
        if crate::sweep::unseen_after(&procs, &ambient, old) > 0 {
            unsafe {
                libc::kill(sh1 as i32, libc::SIGKILL);
            }
            assert!(wt1.exists(), "{:?}", rep.removed);
            assert!(service.up(), "a kept tree stops nothing");
            assert!(
                rep.kept
                    .iter()
                    .any(|(p, _, w)| p.contains("ret-wt") && w.contains("unreadable")),
                "{:?}",
                rep
            );
        } else {
            assert!(!wt1.exists(), "{:?}", rep.removed);
            assert!(!service.up(), "{rep:?}");
            assert!(
                rep.removed.iter().any(|l| l.contains("ret-wt")),
                "{:?}",
                rep
            );
            assert!(fake.closed.lock().unwrap().contains(&"w9".to_string()));
        }
        for keep in [&wt2, &wt3, &wt4, &wt5] {
            assert!(keep.exists(), "{keep:?}");
        }
        let kept: Vec<&str> = rep.kept.iter().map(|(p, _, _)| p.as_str()).collect();
        assert!(
            kept.iter().any(|p| p.contains("foreign-wt")),
            "the stranger's shell keeps it: {rep:?}"
        );
        assert!(
            !kept
                .iter()
                .any(|p| p.contains("live-wt") || p.contains("lead-wt")),
            "a live owner or a lead is skipped without a line: {rep:?}"
        );
    }

    /// #2141: the cached list is the name's; a tree whose origin is elsewhere gets none of it,
    /// whichever tree of that name was asked about first.
    #[tokio::test]
    async fn a_cached_pr_list_proves_only_a_tree_whose_own_origin_is_github() {
        let dir = tempfile::tempdir().unwrap();
        let (there, here) = (dir.path().join("there"), dir.path().join("here"));
        for (tree, url) in [
            (&there, "https://github.com/o/r"),
            (&here, "/srv/git/o/r.git"),
        ] {
            std::fs::create_dir(tree).unwrap();
            crate::forge::tests::checkout(tree, url);
        }
        let ask = |_: &str| {
            Ok(vec![crate::worktree::Pr {
                branch: "feat".into(),
                state: "MERGED".into(),
                tip: "a".repeat(40),
                number: 7,
            }])
        };
        for order in [[&there, &here], [&here, &there]] {
            let mut cache = Default::default();
            for tree in order {
                let got = super::proving_prs(&mut cache, "o/r", tree, ask).await;
                assert_eq!(got.unwrap().len(), usize::from(tree == &there), "{tree:?}");
            }
        }
    }

    /// #903: a dead tree no spawn record owns still retires on the fleet's own records — the
    /// scan's `worktree.state` heads at a sha a fleet PR ended on. Dirty work in one stops
    /// and is reported with its work written out; a pane still up in it keeps it silently.
    #[tokio::test]
    async fn the_sweep_retires_an_ownerless_tree_a_merged_fleet_pr_proves() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let old = chrono::Utc::now() - chrono::Duration::hours(8);
        let host_actor = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let put = |e: Envelope<Known>| {
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        };
        let head = |wt: &Path| -> String {
            let out = std::process::Command::new("git")
                .args(["-C"])
                .arg(wt)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        // The records' own fleet-made proof (#903): the scan's `worktree.state` of a tree
        // whose head a fleet PR ended on. The record's slug is the checkout's `origin`.
        let record = |wt: &Path, co: &Path, pr: u64| {
            let ok = std::process::Command::new("git")
                .args(["-C"])
                .arg(co)
                .args(["remote", "add", "origin", "https://github.com/o/r"])
                .status()
                .unwrap()
                .success();
            assert!(ok);
            // A remote-tracking ref at the tree's head: zero commits on no remote, so the
            // sweep's commit-safety needs no `gh` call and nothing here is flaky.
            let ok = std::process::Command::new("git")
                .args(["-C"])
                .arg(co)
                .args(["update-ref", "refs/remotes/origin/feat", &head(wt)])
                .status()
                .unwrap()
                .success();
            assert!(ok);
            let mut w = Envelope::new(
                host_actor(),
                "p",
                Known::WorktreeState(crate::event::WorktreeState {
                    host: "h".into(),
                    path: wt.to_string_lossy().into_owned(),
                    repo: co.to_string_lossy().into_owned(),
                    branch: Some("feat".into()),
                    head: head(wt),
                    unpushed: 0,
                    dirty: 0,
                    dirty_submodules: 0,
                    files: Vec::new(),
                    last_commit: old,
                    in_main: false,
                    herdr: true,
                }),
            );
            // `since` is the tree's birth for the unreadable-process check and its dead-since
            // for the retire: fresh, and `after = 0` still lets it go.
            w.ts = chrono::Utc::now();
            put(w);
            let mut done = Envelope::new(
                host_actor(),
                "p",
                Known::MergeDone(crate::event::MergeDone {
                    repo: "o/r".into(),
                    pr,
                    sha: head(wt),
                    commit: Some("m".into()),
                    skip_review: None,
                }),
            );
            done.ts = old;
            put(done);
        };
        let (co1, wt1) = repo_tree(&root, "ownless");
        let (co2, wt2) = repo_tree(&root, "dirty");
        let (co3, wt3) = repo_tree(&root, "held");
        let (co4, wt4) = repo_tree(&root, "given");
        let (co5, wt5) = repo_tree(&root, "forgotten");
        let (co6, wt6) = repo_tree(&root, "cleanmain");
        record(&wt1, &co1, 7);
        record(&wt2, &co2, 8);
        record(&wt3, &co3, 9);
        record(&wt4, &co4, 10);
        // wt6: a clean herdr tree, every commit in main, no marker, no ended PR — doctor's
        // "remove it" (#242). Only an explicit `retire --worktree` takes it; the sweep cannot
        // tell it from a person's or another instance's tree and leaves it.
        let mut w6 = Envelope::new(
            host_actor(),
            "p",
            Known::WorktreeState(crate::event::WorktreeState {
                host: "h".into(),
                path: wt6.to_string_lossy().into_owned(),
                repo: co6.to_string_lossy().into_owned(),
                branch: Some("feat".into()),
                head: head(&wt6),
                unpushed: 0,
                dirty: 0,
                dirty_submodules: 0,
                files: Vec::new(),
                last_commit: old,
                in_main: true,
                herdr: true,
            }),
        );
        w6.ts = chrono::Utc::now();
        put(w6);
        // wt5's spawn marker names an agent the log forgot — down so long its records
        // pruned — and no `worktree.state` covers it. Nobody inside, clean and pushed: the
        // marker's own mtime orphans it and the sweep takes it (#903).
        let ok = std::process::Command::new("git")
            .args(["-C"])
            .arg(&co5)
            .args(["remote", "add", "origin", "https://github.com/o/r"])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let ok = std::process::Command::new("git")
            .args(["-C"])
            .arg(&co5)
            .args(["update-ref", "refs/remotes/origin/feat", &head(&wt5)])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let gd = scan::worktree_gitdir(&scan::real(&wt5.to_string_lossy())).unwrap();
        std::fs::write(gd.join(scan::SPAWN_MARK), "agent:h/s/old-1").unwrap();
        // wt4 a spawn was GIVEN (`--worktree`): the record may say what it says — the fleet
        // borrowed, never made it.
        let mut given = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnRequested(Box::new(crate::event::SpawnRequested {
                class: None,
                estimate: None,
                role: None,
                name: "t-9".into(),
                agent: "agent:h/s/t-9".into(),
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: None,
                branch: "feat".into(),
                profile: "p".into(),
                brief: "x".into(),
                mcp: Vec::new(),
                needs: None,
                why: "t".into(),
                level: None,
                lead: None,
                worktree: Some(wt4.to_string_lossy().into_owned()),
                in_place: false,
                replaces: None,
                handoff: None,
                takes_name: None,
                expect: None,
            })),
        );
        // Two days old: its spawn record is pruned on the next fold, and `State.given`
        // keeps the tree borrowed anyway — the guard is durable (#903).
        given.ts = old - chrono::Duration::hours(40);
        put(given);
        // wt2's work is uncommitted: nobody's to stash, it stops and is reported.
        std::fs::write(wt2.join("new.txt"), "dirty\n").unwrap();
        // wt3's pane is still up in it: a holder keeps it silently.
        let mut u = Envelope::new(
            host_actor(),
            "p",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/held".into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w:7".into()),
            }),
        );
        u.ts = old;
        put(u);
        let mut usage = Envelope::new(
            host_actor(),
            "p",
            Known::AgentUsage(crate::event::AgentUsage {
                agent: "agent:h/s/held".into(),
                session: None,
                context_tokens: None,
                context_session: None,
                rss_kb: None,
                cpu_pct: None,
                procs: None,
                cwd: Some(wt3.to_string_lossy().into_owned()),
                behind: None,
            }),
        );
        usage.ts = old + chrono::Duration::seconds(1);
        put(usage);
        let made: Vec<(PathBuf, String)> = [&wt1, &wt2, &wt3, &wt4, &wt5, &wt6]
            .into_iter()
            .zip([&co1, &co2, &co3, &co4, &co5, &co6])
            .map(|(w, c)| (w.clone(), c.to_string_lossy().into_owned()))
            .collect();
        let mut by_lead = BTreeMap::new();
        // `gh pr list` names each ended PR's head branch — `gh pr checkout` shape: the
        // local branch is the PR's `headRefName`, and the PR its own number (#903).
        let wts = [wt1.clone(), wt2.clone(), wt3.clone(), wt4.clone()];
        host.retire_dead(
            &mut by_lead,
            &made,
            Duration::ZERO,
            false,
            move |_: &str| {
                [(&wts[0], 7), (&wts[1], 8), (&wts[2], 9), (&wts[3], 10)]
                    .into_iter()
                    .map(|(wt, n)| crate::worktree::Pr {
                        branch: "feat".into(),
                        state: "MERGED".into(),
                        tip: head(wt),
                        number: n,
                    })
                    .collect()
            },
        )
        .await;
        let mut rep = crate::sweep::Report::default();
        for r in by_lead.into_values() {
            rep.removed.extend(r.removed);
            rep.kept.extend(r.kept);
        }
        // The records alone prove wt1 the fleet's: the sweep takes it and says so.
        // A keep that fails closed (an unreadable same-uid process, a tree read as dirty
        // for a moment) can stop the removal under load (#748, #1121): the sweep then says
        // so and the tree must still be there. Only an unkept tree must be gone.
        if let Some((_, _, why)) = rep.kept.iter().find(|(p, ..)| p.contains("ownless-wt")) {
            // Only the two fail-closed keeps, in the sweep's own words: a keep on any other
            // check is the regression this test exists for.
            assert!(
                why.contains("unreadable process") || why.contains("uncommitted change"),
                "kept on a check that should not apply: {rep:?}"
            );
            assert!(wt1.exists(), "kept ({why}) yet gone: {rep:?}");
            assert!(
                rep.removed.iter().all(|l| !l.contains("ownless-wt")),
                "{rep:?}"
            );
        } else {
            assert!(
                rep.removed.iter().any(|l| l.contains("ownless-wt")),
                "the records prove it the fleet's, and it goes: {rep:?}"
            );
            assert!(!wt1.exists(), "{rep:?}");
        }
        assert!(wt2.exists(), "dirty ownerless tree stops and asks: {rep:?}");
        assert!(wt3.exists(), "a pane up in it keeps it: {rep:?}");
        assert!(
            rep.kept.iter().any(|(p, ..)| p.contains("dirty-wt")),
            "{rep:?}"
        );
        assert!(
            rep.kept
                .iter()
                .any(|(p, _, w)| p.contains("held-wt") && w.contains("up")),
            "a holder's skip is reported too: {rep:?}"
        );
        assert!(
            wt4.exists() && rep.removed.iter().all(|l| !l.contains("given-wt")),
            "a tree a spawn was given is borrowed, never the fleet's to sweep: {rep:?}"
        );
        assert!(
            wt6.exists() && rep.removed.iter().all(|l| !l.contains("cleanmain-wt")),
            "a clean in-main herdr tree proves no maker: the sweep leaves it: {rep:?}"
        );
        // wt5: the marker's forgotten agent leaves it orphaned; clean and pushed, it goes.
        // A same-uid process /proc hides keeps it, fail closed and said (#438). Whether one
        // existed during the sweep cannot be redone afterwards: another test's short-lived
        // process comes and goes (#748, #1121). So the sweep's own report decides: kept, the
        // tree stays and the keep names the unreadable process; unkept, it is swept.
        if let Some((_, _, why)) = rep.kept.iter().find(|(p, ..)| p.contains("forgotten-wt")) {
            assert!(wt5.exists() && why.contains("unreadable"), "{rep:?}");
        } else {
            assert!(
                !wt5.exists() && rep.removed.iter().any(|l| l.contains("forgotten-wt")),
                "a marked tree whose agent the log forgot is orphaned and swept: {rep:?}"
            );
        }
    }

    /// The keep a sweep reports when the open-file probe itself fails (a loaded runner's
    /// `lsof` outlasting its bound): fail closed, in the sweep's own words (#1121).
    const PROBE_FAILED: &str = "unproven: open-file probe of ";

    /// #903 review: one tree's owners split between the forgotten (the marker's agent) and
    /// the known-but-dead (a reviewer the tree was handed to). `tree_of` reads Foreign for
    /// the mix, and the orphan clock must still wait for the latest known death: a minute
    /// dead is not `dead_tree_after` dead, however old the records make the tree.
    #[tokio::test]
    async fn a_mixed_owner_tree_waits_for_the_latest_known_death() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let host_actor = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let put = |e: Envelope<Known>| {
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        };
        let (co, wt) = repo_tree(&root, "mixed");
        let head = {
            let out = std::process::Command::new("git")
                .args(["-C"])
                .arg(&wt)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        for args in [
            vec!["remote", "add", "origin", "https://github.com/o/r"],
            vec!["update-ref", "refs/remotes/origin/feat", head.as_str()],
        ] {
            let ok = std::process::Command::new("git")
                .args(["-C"])
                .arg(&co)
                .args(&args)
                .status()
                .unwrap()
                .success();
            assert!(ok);
        }
        // The marked owner is forgotten — down and pruned; the reviewer the tree was
        // given to came up 7 h ago and went down a minute ago.
        let gd = scan::worktree_gitdir(&scan::real(&wt.to_string_lossy())).unwrap();
        std::fs::write(gd.join(scan::SPAWN_MARK), "agent:h/s/old-1").unwrap();
        let mut req = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnRequested(Box::new(crate::event::SpawnRequested {
                class: None,
                estimate: None,
                role: None,
                name: "rev".into(),
                agent: "agent:h/s/rev".into(),
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: None,
                branch: "feat".into(),
                profile: "p".into(),
                brief: "x".into(),
                mcp: Vec::new(),
                needs: None,
                why: "t".into(),
                level: None,
                lead: None,
                worktree: Some(wt.to_string_lossy().into_owned()),
                in_place: false,
                replaces: None,
                handoff: None,
                takes_name: None,
                expect: None,
            })),
        );
        let born = chrono::Utc::now() - chrono::Duration::hours(7);
        req.ts = born;
        let mut result = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/rev".into(),
                ok: true,
                pane: Some("w:9".into()),
                worktree: Some(wt.to_string_lossy().into_owned()),
                error: None,
                model: None,
            }),
        )
        .re(&req.id);
        result.ts = born;
        put(req);
        put(result);
        let mut up = Envelope::new(
            host_actor(),
            "p",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/rev".into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Working,
                pane: Some("w:9".into()),
            }),
        );
        up.ts = born;
        put(up);
        let mut down = Envelope::new(
            host_actor(),
            "p",
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/rev".into(),
                reason: Some("done".into()),
                session: None,
            }),
        );
        down.ts = chrono::Utc::now() - chrono::Duration::minutes(1);
        put(down);
        // `git worktree list` can hand the sweep a symlinked spelling; the report and
        // its dedupe keys still use the canonical tree.
        let alias = root.join("mixed-wt-alias");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&wt, &alias).unwrap();
        #[cfg(not(unix))]
        let alias = wt.clone();
        let made: Vec<(PathBuf, String)> = vec![(alias, co.to_string_lossy().into_owned())];
        let mut by_lead = BTreeMap::new();
        // 6 h dead_tree_after against a 7 h record: the known owner died a minute ago —
        // the tree may not go yet.
        host.retire_dead(
            &mut by_lead,
            &made,
            Duration::from_secs(6 * 3600),
            false,
            |_: &str| vec![],
        )
        .await;
        let kept: Vec<String> = by_lead
            .values()
            .flat_map(|r| r.kept.iter().map(|(_, _, w)| w.to_string()))
            .collect();
        let real_wt = scan::real(&wt.to_string_lossy());
        assert!(
            by_lead
                .values()
                .flat_map(|r| r.kept.iter().map(|(p, ..)| p.as_str()))
                .any(|p| p == real_wt),
            "the kept line names the canonical tree: {by_lead:?}"
        );
        assert!(
            wt.exists() && kept.iter().any(|w| w.contains("down only")),
            "a minute dead is not the dwell: {kept:?}"
        );
        // The dwell over, the same mix still goes — forgotten and known-dead are both
        // answered, and the orphan clock then reads the latest death.
        host.retire_dead(&mut by_lead, &made, Duration::ZERO, false, |_: &str| vec![])
            .await;
        // Another test's process may be unreadable for a moment: the sweep then keeps the
        // tree, fail closed, and says so.
        let unproven = by_lead
            .values()
            .flat_map(|r| r.kept.iter())
            .any(|(_, _, w)| w.contains("unreadable process") || w.starts_with(PROBE_FAILED));
        assert!(
            !wt.exists() || unproven,
            "the dwell over, the tree goes: {by_lead:?}"
        );
    }

    /// #2215: a disk that is full, one that has room, and one that has room again once the
    /// tree named in `FULL_WHILE` is gone.
    fn full_fs(p: &Path) -> Option<(u64, u64, u64)> {
        let (dev, _, _) = crate::sweep::real_fs(p)?;
        Some((dev, 0, u64::MAX / 2))
    }
    static FULL_WHILE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    fn full_while_fs(p: &Path) -> Option<(u64, u64, u64)> {
        let (dev, _, total) = crate::sweep::real_fs(p)?;
        match FULL_WHILE.get().is_some_and(|t| t.exists()) {
            true => full_fs(p),
            false => Some((dev, total, total)),
        }
    }

    /// An agent's clean, pushed tree, spawned 30 h ago, and the agent down `down_h` hours ago
    /// with `reason`. `(co, wt)`.
    fn down_agents_tree(
        host: &Host,
        root: &Path,
        name: &str,
        reason: &str,
        down_h: i64,
    ) -> (PathBuf, PathBuf) {
        let (co, wt) = repo_tree(root, name);
        let agent = format!("agent:h/s/{name}");
        // As the host marks a tree it made: a closed agent's spawn record is not kept.
        let gitdir = scan::worktree_gitdir(&wt.to_string_lossy()).unwrap();
        std::fs::write(gitdir.join(scan::SPAWN_MARK), &agent).unwrap();
        let by = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let put = |mut e: Envelope<Known>, hours| {
            e.ts = chrono::Utc::now() - chrono::Duration::hours(hours);
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        };
        let tree = wt.to_string_lossy().into_owned();
        let req: SpawnRequested = serde_json::from_value(json!({
            "name": name, "agent": agent, "host": "h", "session": "s", "repo": "o/r",
            "branch": "feat", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let ask = Envelope::new(by(), "p", Known::SpawnRequested(Box::new(req)));
        let answer = Envelope::new(
            by(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: agent.clone(),
                ok: true,
                pane: None,
                worktree: Some(tree),
                error: None,
                model: None,
            }),
        )
        .re(&ask.id);
        put(ask, 30);
        put(answer, 30);
        let up = AgentUp {
            agent: agent.clone(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: Some(format!("w:{name}")),
        };
        put(Envelope::new(by(), "p", Known::AgentUp(up)), 30);
        let down = AgentDown {
            agent,
            reason: Some(reason.into()),
            session: None,
        };
        put(Envelope::new(by(), "p", Known::AgentDown(down)), down_h);
        (co, wt)
    }

    /// One dead-tree pass over `made`; what it said of each tree it kept.
    async fn dead_pass(host: &Host, made: &[(PathBuf, PathBuf)], floor: bool) -> Vec<String> {
        let made: Vec<(PathBuf, String)> = made
            .iter()
            .map(|(co, wt)| (wt.clone(), co.to_string_lossy().into_owned()))
            .collect();
        let mut by_lead = BTreeMap::new();
        let after = Duration::from_secs(3600);
        host.retire_dead(&mut by_lead, &made, after, floor, |_: &str| vec![])
            .await;
        by_lead
            .values()
            .flat_map(|r| r.kept.iter().map(|(_, _, why)| why.to_string()))
            .collect()
    }

    /// Whether `tree` went, or this machine hid a process from the proof (#1121).
    fn went(tree: &Path, kept: &[String]) -> bool {
        let unproven = |w: &String| w.contains("unreadable") || w.starts_with(PROBE_FAILED);
        !tree.exists() || kept.iter().any(unproven)
    }

    fn patches(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .flat_map(|p| match p.is_dir() && !p.is_symlink() {
                true => patches(&p),
                false if p.extension().is_some_and(|x| x == "patch") => vec![p],
                false => vec![],
            })
            .collect()
    }

    async fn dead_host(dir: &Path, fs: crate::sweep::FsReader) -> Arc<Host> {
        fake_host_fs(dir, "working", "claude", ("> ", true), None, fs)
            .await
            .0
    }

    /// #2795: a tree made by hand where a gone agent's once stood is not that agent's.
    #[tokio::test]
    async fn a_new_tree_at_a_gone_agents_path_is_left_alone_and_its_own_goes() {
        for dirty in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let host = dead_host(&root, full_fs).await;
            let (co, wt) = down_agents_tree(&host, &root, "gone", "gone from herdr", 25);
            let made = [(co.clone(), wt.clone())];
            // The tree that stands there now was made just now, long after the agent ended.
            let gd = scan::worktree_gitdir(&wt.to_string_lossy()).unwrap();
            std::fs::remove_file(gd.join("made-long-ago")).unwrap();
            std::fs::remove_file(gd.join(scan::SPAWN_MARK)).unwrap();
            if dirty {
                std::fs::write(wt.join("work.rs"), "fn main() {}\n").unwrap();
            }
            let kept = dead_pass(&host, &made, false).await;
            assert!(
                wt.exists()
                    && kept
                        .iter()
                        .any(|w| w.contains("made after its recorded owner")),
                "dirty {dirty}: {kept:?}"
            );
            assert!(!dirty || wt.join("work.rs").exists());
            if !dirty {
                crate::sweep::made_long_ago(&wt);
                let kept = dead_pass(&host, &made, false).await;
                assert!(went(&wt, &kept), "its own old tree: {kept:?}");
            }
        }
    }

    /// #2968: an agent took over a person's tree, and is gone.
    #[tokio::test]
    async fn a_tree_from_before_the_fleet_outlives_the_agent_that_claimed_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let host = dead_host(&root, full_fs).await;
        let (co, own) = down_agents_tree(&host, &root, "gone", "gone from herdr", 25);
        // The person's, which `worktree claim` marked for the agent.
        let wt = root.join("persons");
        let add = ["worktree", "add", "-q", "--detach", wt.to_str().unwrap()];
        assert!(crate::worktree::git(&own, &add).is_some());
        crate::sweep::mark(wt.to_str().unwrap(), "agent:h/s/gone");
        crate::sweep::made_long_ago(&wt);
        let made = [(co, wt.clone())];
        for line in crate::since::tests::sparing() {
            let _line = crate::since::tests::pretend(line);
            let kept = dead_pass(&host, &made, true).await;
            let before = |w: &String| w.contains("before the fleet");
            assert!(wt.exists() && kept.iter().any(before), "{kept:?}");
        }
        let kept = dead_pass(&host, &made, true).await;
        assert!(went(&wt, &kept), "{kept:?}");
    }

    /// #2968: a path is one place on one host. Another host's spawn at the same path does not make
    /// a person's tree the fleet's; this host's own does.
    #[tokio::test]
    async fn another_hosts_spawn_at_the_same_path_does_not_give_a_persons_tree_away() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let host = dead_host(&root, full_fs).await;
        let (co, own) = down_agents_tree(&host, &root, "gone", "gone from herdr", 25);
        // The person's, which `worktree claim` marked for the agent.
        let wt = root.join("persons");
        let add = ["worktree", "add", "-q", "--detach", wt.to_str().unwrap()];
        assert!(crate::worktree::git(&own, &add).is_some());
        crate::sweep::mark(wt.to_str().unwrap(), "agent:h/s/gone");
        crate::sweep::made_long_ago(&wt);
        let made = [(co, wt.clone())];
        let spawned = |from: &str| {
            for e in crate::retire::spawned_at(from, wt.to_str().unwrap()) {
                host.replica.lock().unwrap().append(&e).unwrap();
            }
        };
        spawned("other");
        for line in crate::since::tests::sparing() {
            let _line = crate::since::tests::pretend(line);
            let kept = dead_pass(&host, &made, true).await;
            let before = |w: &String| w.contains("before the fleet");
            assert!(wt.exists() && kept.iter().any(before), "{kept:?}");
        }
        spawned("h");
        let _line = crate::since::tests::fleet_comes_later();
        let kept = dead_pass(&host, &made, true).await;
        assert!(went(&wt, &kept), "{kept:?}");
    }

    /// A tree an agent made itself, long after its spawn's answer, its end forgotten: its own
    /// marker says it is theirs.
    #[tokio::test]
    async fn a_marked_tree_made_after_the_spawn_goes_once_its_maker_is_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let host = dead_host(&root, full_fs).await;
        let (co, wt) = repo_tree(&root, "own");
        // Born now, as far as the sweep can tell.
        let gd = scan::worktree_gitdir(&wt.to_string_lossy()).unwrap();
        std::fs::remove_file(gd.join("made-long-ago")).unwrap();
        let agent = "agent:h/s/maker";
        let req: SpawnRequested = serde_json::from_value(json!({
            "name": "maker", "agent": agent, "host": "h", "session": "s", "repo": "o/r",
            "branch": "feat", "profile": "p", "brief": "x", "why": "t",
        }))
        .unwrap();
        let by = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let mut ask = Envelope::new(by(), "p", Known::SpawnRequested(Box::new(req)));
        let answer = Known::SpawnResult(crate::event::SpawnResult {
            branch: None,
            agent: agent.into(),
            ok: true,
            pane: None,
            worktree: Some(wt.to_string_lossy().into_owned()),
            error: None,
            model: None,
        });
        let mut answer = Envelope::new(by(), "p", answer).re(&ask.id);
        let long_ago = chrono::Utc::now() - chrono::Duration::hours(30);
        (ask.ts, answer.ts) = (long_ago, long_ago);
        for e in [ask.into_event(), answer.into_event()] {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let made = vec![(wt.clone(), co.to_string_lossy().into_owned())];
        let pass = async || {
            let mut by_lead = BTreeMap::new();
            host.retire_dead(&mut by_lead, &made, Duration::ZERO, false, |_: &str| vec![])
                .await;
            by_lead
                .values()
                .flat_map(|r| r.kept.iter().map(|(_, _, why)| why.to_string()))
                .collect::<Vec<_>>()
        };
        let kept = pass().await;
        assert!(
            wt.exists()
                && kept
                    .iter()
                    .any(|w| w.contains("made after its recorded owner")),
            "no mark: {kept:?}"
        );
        std::fs::write(gd.join(scan::SPAWN_MARK), agent).unwrap();
        // The spawn's answer names it as the fleet's, whatever its times say.
        let _line = crate::since::tests::fleet_comes_later();
        let kept = pass().await;
        assert!(went(&wt, &kept), "its maker's own: {kept:?}");
    }

    /// #438: a process of this user nothing could be read of, not proved older than the tree,
    /// keeps it. The process is made up: pid `u32::MAX` is in no process table.
    #[tokio::test]
    async fn an_unreadable_process_keeps_a_dead_agents_tree() {
        fn unreadable(
            _: &Path,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<scan::Probe, String>> + Send + '_>>
        {
            Box::pin(async {
                Ok(scan::Probe {
                    holders: vec![],
                    unseen: vec![u32::MAX],
                })
            })
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let host = dead_host(dir.path(), crate::sweep::roomy_fs).await;
        host.dead_probe.set(unreadable).unwrap();
        let t = down_agents_tree(&host, &root, "gone", "pane closed", 25);
        let kept = dead_pass(&host, std::slice::from_ref(&t), false).await;
        assert!(t.1.exists(), "{kept:?}");
        assert_eq!(kept, ["unproven: 1 unreadable process of this uid"]);
    }

    /// #2957: `setup` says that an ended agent's uncommitted changes are saved as a patch first.
    /// New files are in it; with no patch written, or a person's own lock, the tree stays.
    #[tokio::test]
    async fn an_ended_agents_changes_are_saved_before_its_tree_goes_or_it_stays() {
        // Not this machine's processes: one of them would keep the tree before the rule does.
        fn nobody(
            _: &Path,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<scan::Probe, String>> + Send + '_>>
        {
            Box::pin(async { Ok(scan::Probe::default()) })
        }
        for case in ["saved", "patch fails", "locked"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let host = dead_host(dir.path(), crate::sweep::roomy_fs).await;
            host.dead_probe.set(nobody).unwrap();
            let (co, wt) = down_agents_tree(&host, &root, "ended", "pane closed", 7);
            std::fs::write(wt.join("new.txt"), "never added\n").unwrap();
            match case {
                // A file stands where the folder of the patches is made.
                "patch fails" => std::fs::write(root.join("retired-patches"), "").unwrap(),
                "locked" => {
                    let out = std::process::Command::new("git")
                        .arg("-C")
                        .arg(&wt)
                        .args(["worktree", "lock", "."])
                        .output()
                        .unwrap();
                    assert!(out.status.success(), "{out:?}");
                }
                _ => {}
            }
            let kept = dead_pass(&host, &[(co, wt.clone())], false).await;
            let new = wt.join("new.txt");
            let why = match case {
                "saved" => {
                    assert!(!wt.exists(), "{kept:?}");
                    let saved = patches(&root);
                    assert_eq!(saved.len(), 1, "{saved:?}");
                    let text = std::fs::read_to_string(&saved[0]).unwrap();
                    assert!(text.contains("+never added"), "{text}");
                    continue;
                }
                "patch fails" => "could not stash",
                _ => "locked",
            };
            assert_eq!(std::fs::read_to_string(new).unwrap(), "never added\n");
            assert!(kept.iter().any(|w| w.contains(why)), "{case}: {kept:?}");
        }
    }

    /// An ended agent's tree the sweep takes, in a checkout that ignores `.env`, notes and
    /// pictures and whose last commit has `app/.env` and `conf.txt`.
    /// `extra`: one it made beside its own, which no spawn names.
    async fn ended_tree(dir: &Path, extra: bool) -> (Arc<Host>, PathBuf, PathBuf) {
        fn nobody(
            _: &Path,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<scan::Probe, String>> + Send + '_>>
        {
            Box::pin(async { Ok(scan::Probe::default()) })
        }
        let host = dead_host(dir, crate::sweep::roomy_fs).await;
        host.dead_probe.set(nobody).unwrap();
        let (co, wt) = match extra {
            true => repo_tree(dir, "ended-1"),
            false => down_agents_tree(&host, dir, "ended-1", "pane closed", 7),
        };
        std::fs::create_dir(wt.join("app")).unwrap();
        std::fs::write(wt.join("app/.env"), "KEY=old\n").unwrap();
        std::fs::write(wt.join("conf.txt"), "old\n").unwrap();
        in_git(&wt, &["add", "."]);
        in_git(&wt, &["commit", "-qm", "files"]);
        in_git(&wt, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let exclude = co.join(".git/info/exclude");
        std::fs::write(exclude, "/.env\n*.md\n*.png\n").unwrap();
        crate::sweep::made_long_ago(&wt);
        (host, co, wt)
    }

    fn in_git(at: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .current_dir(at)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    /// What the dead pass says of `wt`, or, for an `extra` tree, the pass over the trees a
    /// retired agent leaves.
    async fn swept(
        host: &Host,
        co: &Path,
        wt: &Path,
        extra: bool,
        floor: bool,
    ) -> crate::sweep::Report {
        let tree = wt.to_string_lossy().into_owned();
        let mut rep = crate::sweep::Report::default();
        if extra {
            let dv = "agent:h/s/other";
            crate::sweep::mark(&tree, dv);
            let attr = BTreeMap::from([(dv.to_string(), BTreeSet::from([tree]))]);
            host.reap_extras(&mut rep, &attr, &BTreeSet::new(), dv)
                .await;
            return rep;
        }
        let made = [(wt.to_path_buf(), co.to_string_lossy().into_owned())];
        let mut by_lead = BTreeMap::new();
        let after = Duration::from_secs(3600);
        host.retire_dead(&mut by_lead, &made, after, floor, |_: &str| vec![])
            .await;
        by_lead.into_values().for_each(|r| rep.absorb(r));
        rep
    }

    /// #2567: the folder of an ended agent goes, and the report names what git ignored in it.
    #[tokio::test]
    async fn an_ended_agents_tree_goes_and_its_unlike_ignored_files_are_named() {
        for dirty in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let (host, co, wt) = ended_tree(&root, false).await;
            std::fs::write(co.join(".env"), "KEY=hers").unwrap();
            std::fs::write(co.join("same.md"), "KEY").unwrap();
            for f in [".env", "same.md", "told.md", "shot.png"] {
                std::fs::write(wt.join(f), "KEY").unwrap();
            }
            if dirty {
                std::fs::write(wt.join("conf.txt"), "new\n").unwrap();
            }
            let rep = swept(&host, &co, &wt, false, false).await;
            assert!(!wt.exists(), "dirty {dirty}: {rep:?}");
            assert_eq!(patches(&root).len(), usize::from(dirty), "{rep:?}");
            let said = rep.removed.join("\n");
            let named = r#"ignored files unlike the checkout's went with it: ".env" differs, "told.md" only there, "shot.png" only there"#;
            assert!(said.contains(named), "dirty {dirty}: {said}");
            assert!(!said.contains("KEY") && !said.contains("same.md"), "{said}");
        }
    }

    /// #2567: nobody decided, so no patch holds a new or changed secret: its folder stays, in
    /// either pass and whatever else keeps it. A deleted secret holds nothing new.
    #[tokio::test]
    async fn a_new_or_changed_secret_keeps_an_ended_agents_tree_and_is_in_no_patch() {
        type Make = fn(&Path);
        const MINE: &str = "KEY=mine\n";
        let cases: [(&str, Make, bool); 5] = [
            (
                "my.pem",
                |wt| std::fs::write(wt.join("my.pem"), MINE).unwrap(),
                true,
            ),
            (
                "app/.env",
                |wt| std::fs::write(wt.join("app/.env"), MINE).unwrap(),
                true,
            ),
            (
                // In the index alone.
                "app/.env",
                |wt| {
                    std::fs::write(wt.join("app/.env"), MINE).unwrap();
                    in_git(wt, &["add", "app/.env"]);
                    std::fs::write(wt.join("app/.env"), "KEY=old\n").unwrap();
                },
                true,
            ),
            (
                // Something else keeps it too.
                "my.pem",
                |wt| {
                    in_git(wt, &["commit", "-q", "--allow-empty", "-m", "unpushed"]);
                    std::fs::write(wt.join("my.pem"), MINE).unwrap();
                },
                true,
            ),
            (
                "deleted",
                |wt| std::fs::remove_file(wt.join("app/.env")).unwrap(),
                false,
            ),
        ];
        let mut wrong = Vec::new();
        for (n, (file, make, stays)) in cases.into_iter().enumerate() {
            for extra in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path().canonicalize().unwrap();
                let (host, co, wt) = ended_tree(&root, extra).await;
                make(&wt);
                let rep = swept(&host, &co, &wt, extra, false).await;
                let held = patches(&root)
                    .iter()
                    .any(|p| std::fs::read_to_string(p).unwrap().contains("KEY=mine"));
                let kept: String = rep.kept.iter().map(|(_, _, why)| why.to_string()).collect();
                let unpushed = kept.contains("no remote");
                let named = kept.contains(&format!("{file:?}")) || (unpushed && !extra);
                let right = match stays {
                    true => wt.exists() && !held && named && !kept.contains("KEY"),
                    false => !wt.exists() && patches(&root).len() == 1,
                };
                if !right {
                    wrong.push(format!(
                        "{n} {file} extra {extra}: stays {}, in a patch {held}, {rep:?}",
                        wt.exists()
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Under the disk floor too; told once, and by the command the text names it goes, with a
    /// spawn on record or the fleet's mark in the tree alone.
    #[tokio::test]
    async fn a_tree_kept_for_a_secret_is_told_once_and_its_lead_can_end_it() {
        for extra in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let (host, co, wt) = ended_tree(&root, extra).await;
            let t = wt.to_string_lossy().into_owned();
            std::fs::write(wt.join("conf.txt"), "new\n").unwrap();
            std::fs::write(wt.join("my.pem"), "KEY=mine\n").unwrap();
            let rep = swept(&host, &co, &wt, extra, false).await;
            let first = crate::sweep::select_told(&rep, &HashSet::new());
            let said = first.info.notice("due");
            let way = format!("agent-fleet retire --worktree {t} --decide=stash|keep");
            assert!(
                said.contains(r#""my.pem""#) && said.contains(&way),
                "{said}"
            );
            // One change more is no other reason.
            std::fs::write(wt.join("more.txt"), "new\n").unwrap();
            let rep = swept(&host, &co, &wt, extra, !extra).await;
            assert_eq!(rep.kept.len(), 1, "{rep:?}");
            let told = first.keys.into_iter().collect();
            let again = crate::sweep::select_told(&rep, &told);
            assert!(again.keys.is_empty() && again.asks.is_empty(), "{again:?}");

            let state = host.view().unwrap().state.clone();
            let data = root.join("data");
            let by_path = async |decide| {
                crate::retire::run_path(&crate::retire::PathArgs {
                    state: &state,
                    wt: &t,
                    host: "h",
                    decide: Some(decide),
                    machine: None,
                    data_dir: &data,
                    rule: false,
                    given_up: None,
                    persons_yes: false,
                    prs: &|_: &str| vec![],
                })
                .await
            };
            let kept = by_path(crate::retire::Decide::Keep).await;
            assert!(wt.exists(), "{}", kept.text);
            assert_eq!(
                kept.outcome,
                crate::event::RetireOutcome::Kept,
                "{}",
                kept.text
            );
            let gone = by_path(crate::retire::Decide::Stash).await;
            assert!(!wt.exists(), "extra {extra}: {}", gone.text);
            let held = patches(&data);
            let text = std::fs::read_to_string(&held[0]).unwrap();
            assert!(text.contains("+KEY=mine"), "the lead said so: {text}");
        }
    }

    /// The name-matched second tree that stays behind its agent's own is told as a kept one.
    #[tokio::test]
    async fn a_second_tree_kept_for_a_secret_is_a_kept_tree_of_the_report() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, co, wt) = ended_tree(&root, false).await;
        let two = root.join("ended-1-two");
        in_git(
            &co,
            &["worktree", "add", "-q", "-b", "two", two.to_str().unwrap()],
        );
        crate::sweep::mark(&two.to_string_lossy(), "agent:h/s/ended-1");
        crate::sweep::made_long_ago(&two);
        std::fs::write(two.join("my.pem"), "KEY=mine\n").unwrap();
        let rep = swept(&host, &co, &wt, false, false).await;
        assert!(!wt.exists() && two.join("my.pem").exists(), "{rep:?}");
        assert_eq!(rep.kept.len(), 1, "{rep:?}");
        let (path, _, why) = &rep.kept[0];
        assert!(
            path.ends_with("ended-1-two") && why.contains("my.pem"),
            "{rep:?}"
        );
        assert!(patches(&root).is_empty());
    }

    #[tokio::test]
    async fn a_lost_agents_clean_tree_waits_a_day_and_then_goes() {
        for (down_h, goes) in [(2, false), (25, true)] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let host = dead_host(dir.path(), crate::sweep::roomy_fs).await;
            let t = down_agents_tree(&host, &root, "gone", "gone from herdr", down_h);
            let kept = dead_pass(&host, std::slice::from_ref(&t), false).await;
            match goes {
                true => assert!(went(&t.1, &kept), "{down_h} h: {kept:?}"),
                false => assert!(t.1.exists(), "{down_h} h: {kept:?}"),
            }
        }
    }

    /// Under the floor nothing of a lost agent is stashed: a dirty tree stays as it is. The
    /// closed one is the control, whose work is written out.
    #[tokio::test]
    async fn under_the_floor_a_lost_agents_dirty_tree_stays_and_is_not_stashed() {
        for (reason, lost) in [("gone from herdr", true), ("pane closed", false)] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let host = dead_host(dir.path(), full_fs).await;
            let t = down_agents_tree(&host, &root, "dirty", reason, 2);
            std::fs::write(t.1.join("new.txt"), "uncommitted\n").unwrap();
            let kept = dead_pass(&host, std::slice::from_ref(&t), true).await;
            if lost {
                assert!(t.1.join("new.txt").exists(), "{kept:?}");
                assert_eq!(patches(&root), Vec::<PathBuf>::new(), "{kept:?}");
            } else {
                assert!(went(&t.1, &kept), "{kept:?}");
                assert!(!t.1.exists() == !patches(&root).is_empty(), "{kept:?}");
            }
        }
    }

    /// #2960: the end of an agent takes its tree and leaves a hidden change as a patch, under
    /// the disk floor too.
    #[tokio::test]
    async fn hidden_changes_of_an_ended_agent_leave_a_patch() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            for floor in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path().canonicalize().unwrap();
                let host = dead_host(dir.path(), full_fs).await;
                let t = down_agents_tree(&host, &root, "hid", "pane closed", 2);
                std::fs::write(t.1.join("a"), "x\n").unwrap();
                let run = |args: &[&str]| crate::worktree::git(&t.1, args).unwrap();
                run(&["add", "a"]);
                run(&[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "commit",
                    "-qm",
                    "a",
                ]);
                run(&["update-ref", "refs/remotes/origin/feat", "HEAD"]);
                run(&["update-index", flag, "a"]);
                std::fs::write(t.1.join("a"), "hidden\n").unwrap();
                // The commit just made is no sign of life after the agent's end.
                crate::sweep::made_long_ago(&t.1);
                let kept = dead_pass(&host, std::slice::from_ref(&t), floor).await;
                assert!(went(&t.1, &kept), "{flag} {floor}: {kept:?}");
                if t.1.exists() {
                    continue;
                }
                let saved = patches(&root);
                assert_eq!(saved.len(), 1, "{flag} {floor}: {kept:?}");
                let text = std::fs::read_to_string(&saved[0]).unwrap();
                assert!(text.contains("+hidden"), "{text}");
            }
        }
    }

    /// The lost agent's tree goes last: once the others made room, it stays.
    #[tokio::test]
    async fn under_the_floor_a_lost_agents_tree_goes_after_all_others() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let host = dead_host(dir.path(), full_while_fs).await;
        // Listed first, and by name first: only the order of the pass puts it last.
        let lost = down_agents_tree(&host, &root, "aaa", "gone from herdr", 2);
        let closed = down_agents_tree(&host, &root, "zzz", "pane closed", 2);
        FULL_WHILE.set(closed.1.clone()).unwrap();
        let kept = dead_pass(&host, &[lost.clone(), closed.clone()], true).await;
        assert!(went(&closed.1, &kept), "{kept:?}");
        assert!(lost.1.exists(), "{kept:?}");
    }

    /// Under the floor the decision card needs a real size even for a keep time alone
    /// will retire; elsewhere the always-quiet keep skips the walk.
    #[tokio::test]
    async fn a_quiet_keep_is_measured_only_under_the_floor() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join("blob"), vec![0u8; 10_000]).unwrap();
        let claim = |floor| Candidacy {
            os: vec![],
            marked: None,
            tree: crate::tree::Tree::Dead {
                since: chrono::Utc::now(),
            },
            after: Duration::ZERO,
            born: None,
            siblings: false,
            stash_kept: false,
            decide: None,
            floor,
        };
        let mut usual = crate::sweep::Report::default();
        host.keep_retired_tree(
            &mut usual,
            &tree,
            "repo",
            &claim(false),
            None,
            Keep::quiet("down only 4m"),
        )
        .await;
        assert_eq!(usual.kept[0].1, 0, "usual scans skip the walk");
        let mut under_floor = crate::sweep::Report::default();
        host.keep_retired_tree(
            &mut under_floor,
            &tree,
            "repo",
            &claim(true),
            None,
            Keep::quiet("down only 4m"),
        )
        .await;
        assert!(
            under_floor.kept[0].1 >= 10_000,
            "the floor card gets the tree's real size: {under_floor:?}"
        );
    }

    /// #903 review: a spawn marker only answers for this instance — `agent:<host>/<session>/`.
    /// Another session's marker on the same machine names an owner this log can never
    /// prove dead: its tree is kept, while this session's forgotten marker still orphans.
    #[tokio::test]
    async fn another_sessions_marker_never_orphans_its_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let head = |wt: &Path| -> String {
            let out = std::process::Command::new("git")
                .args(["-C"])
                .arg(wt)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let mark = |wt: &Path, agent: &str| {
            let gd = scan::worktree_gitdir(&scan::real(&wt.to_string_lossy())).unwrap();
            std::fs::write(gd.join(scan::SPAWN_MARK), agent).unwrap();
        };
        let (co1, wt1) = repo_tree(&root, "foreign");
        let (co2, wt2) = repo_tree(&root, "own");
        for co in [&co1, &co2] {
            let ok = std::process::Command::new("git")
                .args(["-C"])
                .arg(co)
                .args(["remote", "add", "origin", "https://github.com/o/r"])
                .status()
                .unwrap()
                .success();
            assert!(ok);
        }
        let ok = std::process::Command::new("git")
            .args(["-C"])
            .arg(&co1)
            .args(["update-ref", "refs/remotes/origin/feat", &head(&wt1)])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let ok = std::process::Command::new("git")
            .args(["-C"])
            .arg(&co2)
            .args(["update-ref", "refs/remotes/origin/feat", &head(&wt2)])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        // wt1's marker names another session's agent; wt2's names this session's,
        // forgotten by the log.
        mark(&wt1, "agent:h/x/dv");
        mark(&wt2, "agent:h/s/old-1");
        let made: Vec<(PathBuf, String)> = [
            (wt1.clone(), co1.to_string_lossy().into_owned()),
            (wt2.clone(), co2.to_string_lossy().into_owned()),
        ]
        .into();
        let mut by_lead = BTreeMap::new();
        host.retire_dead(&mut by_lead, &made, Duration::ZERO, false, |_: &str| vec![])
            .await;
        let mut rep = crate::sweep::Report::default();
        for r in by_lead.into_values() {
            rep.removed.extend(r.removed);
            rep.kept.extend(r.kept);
        }
        assert!(
            wt1.exists() && rep.removed.iter().all(|l| !l.contains("foreign-wt")),
            "another session's marker keeps its tree: {rep:?}"
        );
        // Another test's process may be unreadable for a moment: the sweep then keeps the
        // tree, fail closed, and says so.
        let unproven = rep
            .kept
            .iter()
            .any(|(_, _, w)| w.contains("unreadable process") || w.starts_with(PROBE_FAILED));
        assert!(
            (!wt2.exists() && rep.removed.iter().any(|l| l.contains("own-wt"))) || unproven,
            "this session's forgotten marker still orphans: {rep:?}"
        );
    }

    /// #442, the retire half: a retired agent's attributed extra trees go under the same
    /// guards as its own tree — the marker naming it, or a record under the scratch roots
    /// provably made while it was up. Another agent's marker, a live co-claimant, a
    /// spawn's own tree, and a record outside the up stretch are never its retire's to
    /// take.
    #[tokio::test]
    async fn a_retired_agents_extra_trees_go_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let dv = "agent:h/s/dv";
        // Marked for dv — wherever it sits, the marker makes it fleet-made.
        let (_co, wt) = repo_tree(&root, "extra");
        crate::sweep::mark(&wt.to_string_lossy(), dv);
        // An unmarked record from before the marker existed: under the scratch roots and
        // provably made while the agent was up, it still goes.
        let (_co2, wt2) = repo_tree(&root, "legacy");
        // Marked for another agent: its own retire's, not dv's.
        let (_co3, wt3) = repo_tree(&root, "other");
        crate::sweep::mark(&wt3.to_string_lossy(), "agent:h/s/fx");
        // A live agent is attributed to it too: kept, and said.
        let (_co4, wt4) = repo_tree(&root, "shared");
        crate::sweep::mark(&wt4.to_string_lossy(), dv);
        // A spawn's own tree: its own spawn's retire's, never an extra's.
        let (co5, wt5) = repo_tree(&root, "spawned");
        crate::sweep::mark(&wt5.to_string_lossy(), dv);
        // fx2's unmarked extra, under the roots but made after its stretch ended: kept.
        let (_co6, wt6) = repo_tree(&root, "stale");
        // Outside the scratch roots only the marker's proof takes a tree: `out` retires,
        // `bare` is kept.
        let out_root = tempfile::tempdir_in("/var/tmp").unwrap();
        let (_co7, wt7) = repo_tree(&out_root.path().canonicalize().unwrap(), "out");
        crate::sweep::mark(&wt7.to_string_lossy(), dv);
        let (_co8, wt8) = repo_tree(&out_root.path().canonicalize().unwrap(), "bare");
        // All made now, inside dv's stretch: an age read as 30 days would let any unreadable
        // process started since keep them, and the asserts below would not run.
        for t in [&wt, &wt2, &wt3, &wt4, &wt5, &wt6, &wt7, &wt8] {
            crate::sweep::made_then(t, std::time::SystemTime::now());
        }
        let old = chrono::Utc::now() - chrono::Duration::hours(8);
        let host_actor = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let put = |e: Envelope<Known>| {
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap()
        };
        // dv came up 9 h ago and went down just now — the trees above were made inside its
        // stretch. fx2 came up and went down 8 h ago — wt6, made now, is outside it.
        for (kind, ts) in [
            (
                Known::AgentUp(AgentUp {
                    agent: dv.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Working,
                    pane: Some("w:9".into()),
                }),
                old - chrono::Duration::hours(1),
            ),
            (
                Known::AgentDown(AgentDown {
                    agent: dv.into(),
                    reason: Some("gone".into()),
                    session: None,
                }),
                chrono::Utc::now(),
            ),
            (
                Known::AgentUp(AgentUp {
                    agent: "agent:h/s/fx2".into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Working,
                    pane: Some("w:8".into()),
                }),
                old - chrono::Duration::hours(1),
            ),
            (
                Known::AgentDown(AgentDown {
                    agent: "agent:h/s/fx2".into(),
                    reason: Some("gone".into()),
                    session: None,
                }),
                old,
            ),
        ] {
            let mut u = Envelope::new(host_actor(), "p", kind);
            u.ts = ts;
            put(u);
        }
        // Spawn records prove both agents' stretches; lv2's also ties wt5 to a live agent.
        for (name, agent, wt, ts) in [
            (
                "dv",
                dv,
                root.join("dv-own"),
                old - chrono::Duration::hours(1),
            ),
            ("lv2", "agent:h/s/lv2", wt5.clone(), old),
            (
                "fx2",
                "agent:h/s/fx2",
                root.join("fx2-own"),
                old - chrono::Duration::hours(1),
            ),
        ] {
            let req: SpawnRequested = serde_json::from_value(json!({
                "name": name, "agent": agent, "host": "h", "session": "s",
                "repo": "o/r", "issue": 1, "branch": "feat", "profile": "p", "brief": "x",
                "why": "t"
            }))
            .unwrap();
            let mut ask = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/lead".into(),
                },
                "p",
                Known::SpawnRequested(Box::new(req)),
            );
            ask.ts = ts;
            let mut res = Envelope::new(
                host_actor(),
                "p",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: agent.into(),
                    ok: true,
                    pane: Some("w:10".into()),
                    worktree: Some(wt.to_string_lossy().into_owned()),
                    error: None,
                    model: None,
                }),
            )
            .re(&ask.id);
            res.ts = ts;
            put(ask);
            put(res);
        }
        let mut attr: crate::sweep::Attribution = BTreeMap::new();
        for t in [&wt, &wt2, &wt3, &wt4, &wt5, &wt7, &wt8] {
            attr.entry(dv.into())
                .or_default()
                .insert(t.to_string_lossy().into_owned());
        }
        attr.entry("agent:h/s/fx2".into())
            .or_default()
            .insert(wt6.to_string_lossy().into_owned());
        attr.entry("agent:h/s/lv".into())
            .or_default()
            .insert(wt4.to_string_lossy().into_owned());
        let live = BTreeSet::from(["agent:h/s/lv".to_string()]);
        let mut rep = crate::sweep::Report::default();
        host.reap_extras(&mut rep, &attr, &live, dv).await;
        // A same-uid process /proc hides keeps a tree, fail closed and said (#438). Another
        // test's short-lived process can be unreadable for a moment (#748, #1121) and is gone
        // by the time the test looks again, so the proof cannot be redone here: the removals
        // are not asserted, the kept trees must still exist.
        let unreadable: Vec<_> = rep
            .kept
            .iter()
            .filter(|(p, _, w)| p.contains("-wt") && w.contains("unreadable"))
            .map(|(p, _, _)| p.clone())
            .collect();
        if !unreadable.is_empty() {
            for p in &unreadable {
                assert!(std::path::Path::new(p).exists(), "{rep:?}");
            }
            return;
        }
        assert!(!wt.exists(), "marked for it: {rep:?}");
        assert!(
            !wt2.exists(),
            "under the roots, made while it was up: {rep:?}"
        );
        assert!(wt3.exists(), "another agent's marker");
        assert!(wt4.exists(), "a live co-claimant: {rep:?}");
        assert!(wt5.exists(), "a spawn's own tree");
        assert!(
            !wt7.exists(),
            "marked, so outside the roots is fine: {rep:?}"
        );
        assert!(wt8.exists(), "unmarked and outside the roots: {rep:?}");
        assert!(
            rep.kept
                .iter()
                .any(|(p, _, w)| p.contains("bare-wt") && w.contains("outside the scratch roots")),
            "{rep:?}"
        );
        assert!(
            rep.removed.iter().any(|r| r.contains("extra-wt")),
            "{rep:?}"
        );
        assert!(
            rep.removed.iter().any(|r| r.contains("legacy-wt")),
            "{rep:?}"
        );
        assert!(
            rep.kept
                .iter()
                .any(|(p, _, w)| p.contains("shared-wt") && w.contains("live agent")),
            "{rep:?}"
        );
        assert!(
            !rep.kept.iter().any(|(p, _, _)| p.contains("other-wt")),
            "silently skipped, not a keep: {rep:?}"
        );
        assert!(co5.exists(), "the repo stays");
        // An unmarked record outside the agent's up stretch is nobody's: kept, and said.
        host.reap_extras(&mut rep, &attr, &live, "agent:h/s/fx2")
            .await;
        assert!(wt6.exists(), "made outside its stretch: {rep:?}");
        assert!(
            rep.kept
                .iter()
                .any(|(p, _, w)| p.contains("stale-wt") && w.contains("not made while it was up")),
            "{rep:?}"
        );
    }

    /// #2882: the sweep judges a reviewer's tree against the repository it reviewed: it goes,
    /// and stays once that repository cannot be asked or a commit of its own is on top.
    #[tokio::test]
    async fn the_sweep_takes_a_tree_on_a_head_its_reviewed_repository_holds() {
        for spoil in ["", "silent", "own commit"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
            // The runner's own unreadable processes are not this test's (#2875).
            host.dead_probe
                .set(crate::sweep::holders_only_probe)
                .unwrap();
            let dv = "agent:h/s/dv";
            let (_co, wt) = repo_tree(&root, "review");
            let git = |args: &[&str]| {
                let mut c = std::process::Command::new("git");
                c.args(["-c", "user.email=t@t", "-c", "user.name=t", "-C"]);
                assert!(
                    c.arg(&wt).args(args).status().unwrap().success(),
                    "{args:?}"
                );
            };
            let other = root.join("other.git");
            let to = other.to_str().unwrap();
            git(&["init", "-q", "--bare", to]);
            git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            git(&["checkout", "-q", "--detach"]);
            git(&["commit", "-q", "--allow-empty", "-m", "the PR"]);
            git(&["push", "-q", to, "HEAD:refs/pull/7/head"]);
            let key = format!("url.{to}.insteadOf");
            git(&["config", &key, "https://github.com/other/lib.git"]);
            let head = crate::worktree::git(&wt, &["rev-parse", "HEAD"]).unwrap();
            let why = format!(
                "agent:h/s/w READY other/lib#7 at {}; profile x has review = \"y\"",
                head.trim()
            );
            let request = serde_json::json!({
                "name": "rv", "agent": "agent:h/s/rv", "host": "h", "session": "s", "repo": "o/r",
                "branch": "rv", "profile": "y", "brief": "b", "why": why,
            });
            let asked = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::SpawnRequested(serde_json::from_value(request).unwrap()),
            );
            host.replica
                .lock()
                .unwrap()
                .append(&asked.into_event())
                .unwrap();
            match spoil {
                "silent" => std::fs::remove_dir_all(&other).unwrap(),
                "own commit" => git(&["commit", "-q", "--allow-empty", "-m", "mine"]),
                _ => {}
            }
            crate::sweep::mark(&wt.to_string_lossy(), dv);
            let mut attr: crate::sweep::Attribution = BTreeMap::new();
            attr.entry(dv.into())
                .or_default()
                .insert(wt.to_string_lossy().into_owned());
            let mut rep = crate::sweep::Report::default();
            host.reap_extras(&mut rep, &attr, &BTreeSet::new(), dv)
                .await;
            assert_eq!(wt.exists(), !spoil.is_empty(), "{spoil}: {rep:?}");
        }
    }

    /// #2882: the sweep takes such a tree past the retire hook of the clone it stands in, which
    /// refuses it; that hook still judges the clone's own pull requests.
    #[tokio::test]
    async fn the_sweep_does_not_ask_the_hook_of_the_clone_a_foreign_tree_stands_in() {
        use crate::retire::{containers::tests as docker, reviewed::tests::elsewhere};
        for (case, asked, goes) in [
            ("reviewed elsewhere", false, true),
            ("the clone's own pull request", true, false),
            ("a running container", false, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
            host.dead_probe
                .set(crate::sweep::holders_only_probe)
                .unwrap();
            let dv = "agent:h/s/dv";
            let (co, wt) = repo_tree(&root, "review");
            let slug = match case {
                "the clone's own pull request" => "o/r",
                _ => "other/lib",
            };
            let why = elsewhere(&root, &wt, slug);
            crate::spawn::tests::refusing_hook(&co, &root);
            let request = serde_json::json!({
                "name": "rv", "agent": "agent:h/s/rv", "host": "h", "session": "s", "repo": "o/r",
                "branch": "rv", "profile": "y", "brief": "b", "why": why,
            });
            let by = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let request = serde_json::from_value(request).unwrap();
            let request = Envelope::new(by, "p", Known::SpawnRequested(request));
            host.replica
                .lock()
                .unwrap()
                .append(&request.into_event())
                .unwrap();
            if case == "a running container" {
                let line = docker::container("db-1", "running", &wt.to_string_lossy(), "");
                docker::fake(&root, &[line]);
            }
            crate::sweep::mark(&wt.to_string_lossy(), dv);
            let trees = BTreeSet::from([wt.to_string_lossy().into_owned()]);
            let attr = crate::sweep::Attribution::from([(dv.to_string(), trees)]);
            let mut rep = crate::sweep::Report::default();
            host.reap_extras(&mut rep, &attr, &BTreeSet::new(), dv)
                .await;
            assert_eq!(root.join("hook-ran").exists(), asked, "{case}: {rep:?}");
            assert_eq!(!wt.exists(), goes, "{case}: {rep:?}");
            let said = format!("{rep:?}");
            let says = match case {
                "reviewed elsewhere" => "may remain",
                "a running container" => "docker stop db-1",
                _ => "no merged PR names this HEAD",
            };
            assert!(said.contains(says), "{case}: {said}");
        }
    }

    /// #442, the keep: an extra tree whose commits sit on no remote — and whose repo names
    /// no slug to check PRs against — is kept and reported, never silently dropped. Its
    /// unpushed commits and its uncommitted work leave as patches under the stash root
    /// first, so the kept tree is not their only copy.
    #[tokio::test]
    async fn an_extra_tree_with_unpushed_work_is_stashed_reported_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let dv = "agent:h/s/dv";
        let (_co, wt) = repo_tree(&root, "unpushed");
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(["-C", wt.to_str().unwrap()])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        };
        git(&["commit", "-q", "--allow-empty", "-m", "wip"]);
        std::fs::write(wt.join("notes.txt"), "wip\n").unwrap();
        crate::sweep::mark(&wt.to_string_lossy(), dv);
        let mut attr: crate::sweep::Attribution = BTreeMap::new();
        attr.entry(dv.into())
            .or_default()
            .insert(wt.to_string_lossy().into_owned());
        let mut rep = crate::sweep::Report::default();
        host.reap_extras(&mut rep, &attr, &BTreeSet::new(), dv)
            .await;
        assert!(wt.exists(), "nothing provably safe: {rep:?}");
        let kept = rep
            .kept
            .iter()
            .find(|(p, _, _)| p.contains("unpushed-wt"))
            .unwrap_or_else(|| panic!("{rep:?}"));
        assert!(kept.2.contains("no remote"), "{:?}", kept.2);
        let patches = dir.path().join("retired-patches");
        let names: Vec<String> = std::fs::read_dir(&patches)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(|n| n.ends_with("-commits.patch")),
            "the unpushed commit as a patch: {names:?}"
        );
        assert!(
            names.iter().any(|n| n.ends_with("-uncommitted.patch")),
            "the uncommitted work as a patch: {names:?}"
        );
        assert!(kept.2.contains("its work is in"), "{:?}", kept.2);
    }

    /// `retire_tree`'s other caller, `reap_extras`, is the next test.
    #[tokio::test]
    async fn a_dead_agents_tree_in_a_kept_scratchpad_stays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("scratchpad");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("keep"), "").unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let (co, wt) = repo_tree(&root, "dead");
        // This session's agent, forgotten by the log: nothing but `keep` holds the tree.
        crate::sweep::mark(&wt.to_string_lossy(), "agent:h/s/old-1");
        let made = vec![(wt.clone(), co.to_string_lossy().into_owned())];
        let mut by_lead = BTreeMap::new();
        host.retire_dead(&mut by_lead, &made, Duration::ZERO, false, |_: &str| vec![])
            .await;
        assert!(wt.exists(), "{by_lead:?}");
        let why = crate::sweep::Phrase::KeptByName.to_string();
        assert!(
            by_lead
                .values()
                .flat_map(|r| r.kept.iter())
                .any(|(_, _, w)| *w == why),
            "{by_lead:?}"
        );
    }

    /// #3060: a guessed mark takes nothing in a repository nobody connected.
    #[tokio::test]
    async fn a_marked_tree_goes_with_its_agent_in_a_connected_repository_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        host.dead_probe
            .set(crate::sweep::holders_only_probe)
            .unwrap();
        let dv = "agent:h/s/dv";
        for (name, extra) in [("dead", false), ("extra", true)] {
            let (co, wt) = repo_tree(&root, name);
            let path = wt.to_string_lossy().into_owned();
            crate::sweep::mark(&path, dv);
            let sweep = async || {
                let mut rep = crate::sweep::Report::default();
                if extra {
                    let attr = BTreeMap::from([(dv.to_string(), BTreeSet::from([path.clone()]))]);
                    host.reap_extras(&mut rep, &attr, &BTreeSet::new(), dv)
                        .await;
                    return format!("{rep:?}");
                }
                let made = vec![(wt.clone(), co.to_string_lossy().into_owned())];
                let mut by_lead = BTreeMap::new();
                host.retire_dead(&mut by_lead, &made, Duration::ZERO, false, |_: &str| vec![])
                    .await;
                format!("{by_lead:?}")
            };
            let list = crate::connected::tests::pretend(Ok(vec![]));
            let said = sweep().await;
            assert!(wt.exists(), "{name}: {said}");
            assert!(!said.contains(&path), "{name}: {said}");
            drop(list);
            let _list = crate::connected::tests::pretend(Ok(vec![co.clone()]));
            let said = sweep().await;
            assert!(!wt.exists(), "{name}: {said}");
        }
    }

    #[tokio::test]
    async fn an_extra_tree_in_a_kept_scratchpad_stays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("scratchpad");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("keep"), "").unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let dv = "agent:h/s/dv";
        let (_co, wt) = repo_tree(&root, "kept");
        crate::sweep::mark(&wt.to_string_lossy(), dv);
        let mut attr: crate::sweep::Attribution = BTreeMap::new();
        attr.entry(dv.into())
            .or_default()
            .insert(wt.to_string_lossy().into_owned());
        let mut rep = crate::sweep::Report::default();
        host.reap_extras(&mut rep, &attr, &BTreeSet::new(), dv)
            .await;
        assert!(wt.exists(), "{rep:?}");
        assert!(rep.removed.is_empty(), "{rep:?}");
        let why = crate::sweep::Phrase::KeptByName.to_string();
        assert!(rep.kept.iter().any(|(_, _, w)| *w == why), "{rep:?}");
    }

    #[tokio::test]
    async fn a_second_clone_is_learned_from_an_agent_named_tree_under_tmp() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .current_dir(dir)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        };
        let clone = root.join("clone2");
        std::fs::create_dir(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        git(&clone, &["config", "maintenance.auto", "false"]);
        git(&clone, &["commit", "-q", "--allow-empty", "-m", "i"]);
        let tmp = root.join("tmp");
        std::fs::create_dir(&tmp).unwrap();
        for dir in ["dv1050-check-1a2b3c4d", "someone-elses"] {
            let p = tmp.join(dir);
            git(
                &clone,
                &["worktree", "add", "-q", "--detach", p.to_str().unwrap()],
            );
        }
        let mut s = crate::state::State::default();
        assert!(
            agent_clones(&s, std::slice::from_ref(&tmp))
                .await
                .is_empty(),
            "no agent known"
        );
        s.spawned.insert("agent:a/s/dv-1050".into());
        let got = agent_clones(&s, &[tmp]).await;
        assert_eq!(
            got.into_iter().collect::<Vec<_>>(),
            [clone.to_string_lossy().into_owned()]
        );
    }

    #[tokio::test]
    async fn the_clone_scan_refreshes_every_tenth_scan_and_serves_the_cache_between() {
        // #365: the walk of the temp roots is a steady syscall cost on a busy machine, so it
        // runs every tenth scan; between scans the cached clones stand in.
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .current_dir(dir)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        };
        let clone = root.join("clone2");
        std::fs::create_dir(&clone).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        git(&clone, &["config", "maintenance.auto", "false"]);
        git(&clone, &["commit", "-q", "--allow-empty", "-m", "i"]);
        let tmp = root.join("tmp");
        std::fs::create_dir(&tmp).unwrap();
        let tree = tmp.join("dv1050-check-1a2b3c4d");
        git(
            &clone,
            &["worktree", "add", "-q", "--detach", tree.to_str().unwrap()],
        );
        let mut s = crate::state::State::default();
        s.spawned.insert("agent:a/s/dv-1050".into());
        let mut cs = CloneScan::default();
        let first = cs.get(&s, std::slice::from_ref(&tmp)).await.clone();
        assert_eq!(
            first.into_iter().collect::<Vec<_>>(),
            [clone.to_string_lossy().into_owned()],
            "the first scan walks"
        );
        git(
            &clone,
            &["worktree", "remove", "--force", tree.to_str().unwrap()],
        );
        for scan in 1..10 {
            assert!(
                !cs.get(&s, std::slice::from_ref(&tmp)).await.is_empty(),
                "scan {scan} serves the cache, not a fresh walk"
            );
        }
        assert!(
            cs.get(&s, std::slice::from_ref(&tmp)).await.is_empty(),
            "the tenth scan after walks again and sees the tree gone"
        );
    }
}
