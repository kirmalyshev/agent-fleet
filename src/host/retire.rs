//! The host's side of retiring a tree: who claims a tree (a spawn, a marker, a name), the ground
//! a process may stand in, a retire's own claim and its end, the recovery of a retire nothing
//! runs, and a closed pane's retire.

use super::*;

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
            s.request
                .worktree
                .as_deref()
                .is_some_and(|w| inside_tree(w, &real_t))
                || marked == Some(s.request.agent.as_str())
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
            .filter(|s| {
                [
                    s.request.worktree.as_deref(),
                    s.result().and_then(|r| r.worktree.as_deref()),
                ]
                .into_iter()
                .flatten()
                .any(|w| inside_tree(w, &real_t))
            })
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
    for s in state.spawns.values() {
        if s.request.host != host {
            continue; // another host's spawn claims trees on its own machine
        }
        match s.result() {
            // Unanswered: a handoff's request names the tree it lands in.
            None => {
                if let Some(w) = s.request.worktree.as_deref()
                    && live_claim(state, &s.request.agent, now)
                {
                    claimed.insert(crate::scan::real(w));
                }
            }
            Some(r) if r.ok => {
                if let Some(w) = r.worktree.as_deref() {
                    owners
                        .entry(crate::scan::real(w))
                        .or_default()
                        .push(s.request.agent.clone());
                    // The result landed but the agent is not up yet — a tree its agent
                    // is still booting into is claimed, never a grave.
                    if !up.contains(&s.request.agent) && live_claim(state, &s.request.agent, now) {
                        claimed.insert(crate::scan::real(w));
                    }
                }
            }
            // A failed spawn keeps no claim — its tree's uncommitted work is for a
            // retire's --decide, not for holding the ground hostage.
            Some(_) => {}
        }
    }
    // A fresh spawn's worktree is not in its request — the spawn marks the tree before
    // the answer lands and the marker names the agent, so a marked tree a landing spawn
    // owns is claimed the same: unanswered, or answered while the agent is not up.
    let pending: HashSet<&str> = state
        .spawns
        .values()
        .filter(|s| {
            s.request.host == host
                && match s.result() {
                    None => true,
                    Some(r) => r.ok && !up.contains(&s.request.agent),
                }
                && live_claim(state, &s.request.agent, now)
        })
        .map(|s| s.request.agent.as_str())
        .collect();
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

/// The ownership state of each tree the fleet's spawn records or markers name on `host`: what
/// `retire_dead` reads (`tree_of`, then `owned`), so the kill scan cannot disagree with it.
pub(super) fn ground_trees(
    state: &State,
    host: &str,
    all: &[(String, bool)],
    now: DateTime<Utc>,
) -> HashMap<String, crate::tree::Tree> {
    let mut agents: HashMap<String, Vec<String>> = HashMap::new();
    let mut add = |path: String, agent: &str| {
        let e = agents.entry(path).or_default();
        if !e.iter().any(|a| a == agent) {
            e.push(agent.to_string());
        }
    };
    for s in state.spawns.values().filter(|s| s.request.host == host) {
        for w in [
            s.request.worktree.as_deref(),
            s.result().and_then(|r| r.worktree.as_deref()),
        ]
        .into_iter()
        .flatten()
        {
            add(scan::real(w), &s.request.agent);
        }
    }
    for (path, linked) in all {
        if *linked && let Some(a) = scan::marked_agent(path) {
            add(path.clone(), &a);
        }
    }
    agents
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
    let path = crate::scan::real(&w.path);
    let linked = path != crate::scan::real(&w.repo);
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
            let done = match crate::spawn::retire_in(&host, &repo, &wt, &agent).await {
                Ok(()) => !Path::new(&wt).exists(),
                Err(e) => {
                    host.retire_refused(&agent, &repo, issue, &wt, &e).await;
                    false
                }
            };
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
            what: format!(
                "retire of {wt} not done: {}",
                crate::spawn::tail(&format!("{e:#}"))
            ),
            owner: Some(agent.to_string()),
            unblocks_when: Some("the worktree is retired by hand".into()),
            pid: None,
            started: None,
        });
        let env = Envelope::new(self.actor(), crate::spawn::task_project(repo), b)
            .task(crate::spawn::task_id(repo, issue));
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
                    agent,
                    ok: false,
                    pane: None,
                    worktree: None,
                    error: Some("the agent is gone; its stale claim is resolved".into()),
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::{host_on_fake, logged, put, put_at};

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
            agent: "agent:h/s/a".into(),
            ok,
            pane: ok.then(|| "p".into()),
            worktree: ok.then(|| "/w/a".into()),
            error: (!ok).then(|| "x".into()),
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
                agent: agent.into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/wt/free".into()),
                error: None,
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
            agent: "agent:h/s/d".into(),
            ok: true,
            pane: Some("w:9".into()),
            worktree: Some("/w/d".into()),
            error: None,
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
}
