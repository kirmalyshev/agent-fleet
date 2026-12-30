//! Whose a process is: the job and pane marks in its environment, the agents and panes they
//! name, and attribution of a stray or a retiring agent's leftovers to an owner.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};

use super::{
    Group, Leftover, Proc, Procs, idle_same_attempt, inside, nosignal_pids, real, reparented,
};

/// The fleet's mark in a process's environment, inherited by every child however it
/// detaches: the job id `AGENT_FLEET_JOB` (`run --detach` sets it on the job it leads),
/// and the herdr pane pair `HERDR_SESSION` + `HERDR_PANE_ID` every pane's child carries, or
/// on Orca the terminal handle `ORCA_TERMINAL_HANDLE` with the session of the spawn's
/// `AGENT_FLEET_AGENT`. That id is a CLI identity (the human's, or an Orca pane's) — anyone
/// may export it, so on its own it attributes nobody. A `None` field means the variable is absent; an environment that
/// cannot be read at all (`env_mark` gives `None`) is unknown — never "not owned".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    /// `AGENT_FLEET_JOB`: a full `agent:<host>/<session>/<name>` id.
    pub agent: Option<String>,
    /// `(HERDR_SESSION, HERDR_PANE_ID)` — both, or no pane marker.
    pub pane: Option<(String, String)>,
}

/// The markers in a NUL-separated `KEY=VALUE` environment blob (`/proc/*/environ` on
/// Linux, the `kern.procargs2` tail on macOS).
pub fn marks_of_env(blob: &[u8]) -> Marks {
    let (mut agent, mut pane, mut session) = (None, None, None);
    let (mut handle, mut identity) = (None, None);
    for e in blob.split(|&b| b == 0) {
        let Ok(e) = std::str::from_utf8(e) else {
            continue;
        };
        let Some((k, v)) = e.split_once('=') else {
            continue;
        };
        match k {
            "AGENT_FLEET_JOB" => agent = Some(v.to_string()),
            "HERDR_PANE_ID" => pane = Some(v.to_string()),
            "HERDR_SESSION" => session = Some(v.to_string()),
            "ORCA_TERMINAL_HANDLE" => handle = Some(v.to_string()),
            "AGENT_FLEET_AGENT" => identity = Some(v.to_string()),
            _ => {}
        }
    }
    let mut m = Marks {
        agent: agent.filter(|a| a.starts_with("agent:")),
        pane: None,
    };
    if let (Some(s), Some(p)) = (session, pane)
        && !s.is_empty()
        && !p.is_empty()
    {
        m.pane = Some((s, p));
    }
    // An Orca pane (#727): Orca's terminal handle is the fleet's pane id there, and the
    // session is the one the spawn's `AGENT_FLEET_AGENT` names. That id alone still
    // attributes nobody: it only says which session's pane the handle is.
    if m.pane.is_none()
        && let (Some(h), Some(s)) = (
            handle.filter(|h| !h.is_empty()),
            identity
                .as_deref()
                .and_then(|a| a.strip_prefix("agent:")?.split('/').nth(1))
                .filter(|s| !s.is_empty()),
        )
    {
        m.pane = Some((s.to_string(), h));
    }
    m
}

/// `pid`'s markers, or `None` when its environment cannot be read (another uid, a hardened
/// or non-dumpable process, a system's own program on macOS, or it is gone): unknown, never "no
/// marker".
pub fn env_mark(pid: u32) -> Option<Marks> {
    let env = crate::platform::environ(pid)?;
    // Nothing in it: held back, where the system does that (#3083).
    if crate::platform::hides_environments() && env.iter().all(|&b| b == 0) {
        return None;
    }
    Some(marks_of_env(&env))
}

/// `key`'s value in `pid`'s environment, `None` when it is unset or the environment cannot
/// be read: unknown, never "empty".
pub fn env_value(pid: u32, key: &str) -> Option<String> {
    let want = format!("{key}=");
    crate::platform::environ(pid)?
        .split(|&b| b == 0)
        .filter_map(|e| std::str::from_utf8(e).ok())
        .find_map(|e| e.strip_prefix(want.as_str()).map(str::to_string))
}

/// `pid`'s [`FleetEnv`](super::FleetEnv), `None` when its environment cannot be read.
pub fn fleet_env(pid: u32) -> Option<super::FleetEnv> {
    crate::platform::environ(pid).map(|b| super::fleet_env_of(&b))
}

/// Who a marker names: the `AGENT_FLEET_JOB` id itself, else the pane — resolved by time
/// first: the spawn whose `[since, until)` holds the marked process's `started` (a pane is
/// reused; a process belongs to the tenant its start lands under). `panes` — the live
/// holder — is the fallback: for a pane no spawn recorded, or a start at or after the live
/// holder's own spawn. `None` — no marker, a pane no spawn recorded and nobody live, or a
/// start before every tenant.
pub fn mark_owner(
    m: &Marks,
    panes: &PaneOwners,
    spawned: &PaneSpawns,
    started: Option<DateTime<Utc>>,
) -> Option<String> {
    if let Some(a) = &m.agent {
        return Some(a.clone());
    }
    let (sess, pane) = m.pane.as_ref()?;
    let recorded: Vec<_> = spawned
        .iter()
        .filter(|(s, p, ..)| s == sess && p == pane)
        .collect();
    if recorded.is_empty() {
        return panes.get(&(sess.clone(), pane.clone())).cloned();
    }
    if let Some(a) = recorded
        .iter()
        .filter(|(.., since, until)| {
            Some(*since) <= started && until.is_none_or(|u| started < Some(u))
        })
        .max_by_key(|(.., since, _)| *since)
        .map(|(.., a, _, _)| a.clone())
    {
        return Some(a);
    }
    // No recorded tenancy holds the start: only the pane's live holder can still be right,
    // and only for a start at or after its own spawn — a start in an earlier tenant's
    // window that record kept belongs to nobody live.
    let holder = panes.get(&(sess.clone(), pane.clone()))?;
    let holder_since = recorded
        .iter()
        .filter(|(.., a, _, _)| a == holder)
        .map(|(.., since, _)| *since)
        .max();
    match (started, holder_since) {
        (Some(t), Some(s)) if t >= s => Some(holder.clone()),
        (Some(_), Some(_)) => None,
        (None, _) | (Some(_), None) => Some(holder.clone()),
    }
}

/// `(session, pane)` → the agent holding it.
pub type PaneOwners = HashMap<(String, String), String>;

/// `(session, pane, agent, since, until)` per spawn that recorded a pane: `until` is when
/// the tenancy ended — the next spawn on the same pane, or the agent's down time —
/// `None` while it holds.
pub type PaneSpawns = Vec<(String, String, String, DateTime<Utc>, Option<DateTime<Utc>>)>;

/// Every agent id the state ever named — live or not — on `host`: the `agents` map, the
/// `gone` graveyard, spawn requests and `proc.detached` owners, and role holders. A mark
/// naming an id outside it is no attribution an orphan proof may use (#449: a value any
/// human could have set is nobody's proof).
pub fn known_agents(s: &crate::state::State, host: &str) -> HashSet<String> {
    let mut out: HashSet<String> = s
        .agents
        .iter()
        .filter(|(_, a)| a.host == host)
        .map(|(id, _)| id.clone())
        .collect();
    out.extend(s.agents.away_ids().cloned());
    out.extend(
        s.spawns
            .values()
            .filter(|s| s.request.host == host)
            .map(|s| s.request.agent.clone()),
    );
    out.extend(
        s.detached
            .values()
            .filter(|d| d.host == host)
            .map(|d| d.agent.clone()),
    );
    out.extend(s.roles.keys().cloned());
    out
}

/// The pane-mark resolution tables a state's host gives: `(session, pane)` → the live agent
/// holding it, and `(session, pane, agent, since, until)` for every pane a spawn on the
/// host recorded. Shared by `Attrib::of` and `doctor`'s invariant self-check (#449).
pub fn marks_context(s: &crate::state::State, host: &str) -> (PaneOwners, PaneSpawns) {
    let session = |id: &str| {
        id.strip_prefix("agent:")
            .and_then(|r| r.split('/').nth(1))
            .map(str::to_string)
    };
    let panes = s
        .agents
        .iter()
        .filter(|(_, a)| a.host == host)
        .filter_map(|(id, a)| Some(((session(id)?, a.pane.clone()?), id.clone())))
        .collect();
    let mut spawned: PaneSpawns = s
        .spawns
        .values()
        .filter(|sp| sp.request.host == host)
        .filter_map(|sp| {
            Some((
                session(&sp.request.agent)?,
                sp.result()?.pane.clone()?,
                sp.request.agent.clone(),
                sp.since,
                s.agents.away_since(&sp.request.agent),
            ))
        })
        .collect();
    // A tenancy also ends when the pane's next tenant lands: sort by start, then each
    // spawn's `until` is the next one's on the same pane, or its own down — whichever first.
    spawned.sort_by_key(|(.., since, _)| *since);
    for i in 0..spawned.len() {
        let next = spawned[i + 1..]
            .iter()
            .filter(|(s2, p2, ..)| s2 == &spawned[i].0 && p2 == &spawned[i].1)
            .map(|(.., since, _)| *since)
            .min();
        let down = spawned[i].4;
        spawned[i].4 = [next, down].into_iter().flatten().min();
    }
    (panes, spawned)
}

/// Whose a process is by its marks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Whose {
    /// The id on the mark: `now_named` says who has that agent's work now.
    Agent(String),
    /// Its environment was read and names no agent the state knows.
    Nobody,
    /// Its environment cannot be read: it may carry a mark.
    Unread,
}

/// Who has the work of the agent a mark names: a job outlives a rename and a handover, and
/// keeps the id it was started with.
pub fn now_named(s: &crate::state::State, id: &str) -> String {
    match s.agents.contains_key(id) {
        true => id.into(),
        false => s.running_now(id),
    }
}

/// One host's attribution context (#449). `env` reads a pid's `Marks` — `env_mark` in
/// production, a fixture in tests. `owner` answers broadly — a live owner's mark, group
/// record or tree cwd spares the process everywhere. `signal_owner` answers narrowly —
/// what a retire may stop and an orphan proof may name: a fleet-issued mark only
/// (`AGENT_FLEET_JOB`, an env-verified `proc.detached` record, or a pane marker whose
/// reparented root's cwd is inside a tree the agent ran).
pub struct Attrib<'a> {
    /// `(session, pane)` → the live agent holding that pane.
    pub panes: PaneOwners,
    /// `(session, pane, agent, since, until)` per spawn on the host that recorded a pane:
    /// a down agent's pane marker still names it through these.
    pub spawned: PaneSpawns,
    /// `run --detach` group id (the leader's pid) → its owner: only records whose leader
    /// is still the recorded process AND whose environment reads `AGENT_FLEET_JOB` of
    /// that agent; an unreadable environment honors nothing.
    pub detached: HashMap<u32, String>,
    /// The group ids in `detached` whose record the host has not confirmed (#483): they spare
    /// (`own`) but never signal.
    pub unconfirmed: HashSet<u32>,
    /// Linked worktree path → the agent it is assigned, spawned or marked to. A main
    /// checkout is never here: its cwd attributes nobody — a shared checkout's processes
    /// may be the human's.
    pub trees: Vec<(String, String)>,
    /// Every tree a spawn's result names on this host → the agent that ran there: the
    /// pane marker's signal rule checks the leaked root's cwd against it (a linked
    /// worktree, or the shared main checkout of an in-place agent — `spawn` writes the
    /// checkout as `result.worktree` for those).
    pub ran: Vec<(String, String)>,
    /// Every agent id the state named on this host: a mark outside it proves nothing.
    pub known: HashSet<String>,
    /// A pid's `Marks`; injected.
    pub env: Box<dyn Fn(u32) -> Option<Marks> + Send + Sync + 'a>,
    /// `owner`/`signal_owner` answers memoized: a scan asks of every pid, and each answer
    /// walks the ancestors — reading every `/proc/*/environ` on the way more than once is
    /// waste.
    cache: std::cell::RefCell<HashMap<u32, Vec<String>>>,
    signal_cache: std::cell::RefCell<HashMap<u32, Option<String>>>,
}

impl<'a> Attrib<'a> {
    /// The context `s` gives for `host` over `procs`: live panes, every pane a spawn
    /// recorded, the `run --detach` groups whose leader still is the recorded process,
    /// and `trees` (the caller knows which linked trees count).
    pub fn of(
        s: &crate::state::State,
        host: &str,
        procs: &Procs,
        trees: Vec<(String, String)>,
        env: impl Fn(u32) -> Option<Marks> + Send + Sync + 'a,
    ) -> Self {
        let (panes, spawned) = marks_context(s, host);
        let mut ran: Vec<(String, String)> = Vec::new();
        for sp in s.spawns.values() {
            if sp.request.host != host {
                continue;
            }
            let Some(w) = sp.result().and_then(|r| r.worktree.as_deref()) else {
                continue;
            };
            let w = real(w);
            if !ran.iter().any(|(p, _)| p == &w) {
                ran.push((w, sp.request.agent.clone()));
            }
        }
        let detached_recs: Vec<&crate::state::Detached> = s
            .detached
            .values()
            .filter(|d| d.host == host)
            .filter(|d| {
                // The record is honored only while the leader is still the recorded
                // process and its environment reads `AGENT_FLEET_JOB` of that agent —
                // an unreadable environment honors nothing.
                procs
                    .0
                    .get(&d.pid)
                    .is_some_and(|p| p.started == Some(d.started))
                    && env(d.pid).as_ref().and_then(|m| m.agent.as_deref())
                        == Some(d.agent.as_str())
            })
            .collect();
        let detached = detached_recs
            .iter()
            .map(|d| (d.pid, d.agent.clone()))
            .collect();
        let unconfirmed = detached_recs
            .iter()
            .filter(|d| !d.owns())
            .map(|d| d.pid)
            .collect();
        Attrib {
            panes,
            spawned,
            detached,
            unconfirmed,
            trees,
            ran,
            known: known_agents(s, host),
            env: Box::new(env),
            cache: std::cell::RefCell::new(HashMap::new()),
            signal_cache: std::cell::RefCell::new(HashMap::new()),
        }
    }

    /// Who `pid`'s own marks name: its marker, else its `run --detach` group.
    fn mark_of(&self, pid: u32, p: &Proc) -> Option<String> {
        (self.env)(pid)
            .and_then(|m| mark_owner(&m, &self.panes, &self.spawned, p.started))
            .or_else(|| p.pgid.and_then(|g| self.detached.get(&g)).cloned())
    }

    /// `pid` and what is above it, below init.
    fn chain(procs: &Procs, pid: u32) -> impl Iterator<Item = (u32, &Proc)> {
        let mut at = Some(pid);
        std::iter::from_fn(move || {
            let pid = at?;
            let p = procs.0.get(&pid)?;
            at = (p.ppid != pid && p.ppid > 1).then_some(p.ppid);
            Some((pid, p))
        })
        .take(512)
    }

    /// Whose `pid` is by its marks (#3083): those of the process or of the nearest one above it
    /// that has any. Its folder is not asked: two agents can share one, and a person works in a
    /// main checkout too. It names an owner and gives no right to signal (`signal_owner`).
    pub fn whose(&self, procs: &Procs, pid: u32) -> Whose {
        match Self::chain(procs, pid).find_map(|(at, p)| self.mark_of(at, p)) {
            Some(a) if self.known.contains(&a) => Whose::Agent(a),
            Some(_) => Whose::Nobody,
            None if (self.env)(pid).is_none() => Whose::Unread,
            None => Whose::Nobody,
        }
    }

    /// The owner `pid`'s own evidence may SIGNAL for: a `AGENT_FLEET_JOB` mark, a
    /// `proc.detached` group record, or a pane marker whose reparented root's cwd is
    /// inside a tree the agent ran in. A pane mark alone never signals a daemon or a
    /// human's app started from the pane — it spares, no more.
    fn signal_own(&self, procs: &Procs, pid: u32, p: &Proc) -> Option<String> {
        // A leaked root's cwd inside a tree the agent ran backs an inherited mark's
        // claim: a helper that escaped the recorded group — gpg-agent from `git
        // commit -S`, an sccache/gradle daemon a job started — signals only when it
        // also ran where the agent ran.
        let root_in_ran = |a: &str| {
            reparented_root(procs, pid)
                .and_then(|r| procs.0.get(&r))
                .and_then(|r| r.cwd.as_deref())
                .is_some_and(|c| self.ran.iter().any(|(t, o)| o == a && inside(c, t)))
        };
        if let Some(m) = (self.env)(pid) {
            // The job mark signals a member of the recorded `run --detach` group, or a
            // still-parented process — the mark names its own job. A reparented root
            // outside the group needs the root-cwd check like a pane mark does.
            if let Some(a) = m.agent
                && (p.pgid.is_some_and(|g| self.signal_group(g) == Some(&a))
                    || !reparented(procs, pid)
                    || root_in_ran(&a))
            {
                return Some(a);
            }
            if let Some(a) = mark_owner(
                &Marks {
                    agent: None,
                    pane: m.pane,
                },
                &self.panes,
                &self.spawned,
                p.started,
            ) && root_in_ran(&a)
            {
                return Some(a);
            }
        }
        p.pgid.and_then(|g| self.signal_group(g)).cloned()
    }

    /// The owner of group `g` for signalling: its record must be confirmed (#483).
    fn signal_group(&self, g: u32) -> Option<&String> {
        self.detached
            .get(&g)
            .filter(|_| !self.unconfirmed.contains(&g))
    }

    /// Everybody `pid` can be of: attribution covers the whole subtree, so whom it or any
    /// process above it names, by marker, by `run --detach` group or by a cwd inside an agent's
    /// tree, the nearest first. Broad: any of them that is up spares it (`spared_by`).
    pub fn owners(&self, procs: &Procs, pid: u32) -> Vec<String> {
        if let Some(hit) = self.cache.borrow().get(&pid) {
            return hit.clone();
        }
        let mut found: Vec<String> = Vec::new();
        for (at, p) in Self::chain(procs, pid) {
            let inside = |c: &str| {
                let of = self.trees.iter().filter(|(t, _)| inside(c, t));
                let deepest = of.clone().map(|(t, _)| t.len()).max();
                of.filter(|(t, _)| Some(t.len()) == deepest)
                    .map(|(_, a)| a.clone())
                    .collect::<Vec<_>>()
            };
            let trees = p.cwd.as_deref().map(inside).unwrap_or_default();
            for a in self.mark_of(at, p).into_iter().chain(trees) {
                if !found.contains(&a) {
                    found.push(a);
                }
            }
        }
        self.cache.borrow_mut().insert(pid, found.clone());
        found
    }

    /// The nearest of `owners` that is up.
    pub fn spared_by(&self, procs: &Procs, pid: u32, up: &HashSet<String>) -> Option<String> {
        let owners = self.owners(procs, pid);
        owners.into_iter().find(|a| up.contains(a))
    }

    /// The nearest of `owners`, for a count that gives each process to one agent.
    pub fn owner(&self, procs: &Procs, pid: u32) -> Option<String> {
        self.owners(procs, pid).into_iter().next()
    }

    /// `owner` narrowed to what a retire may stop and an orphan proof may name: `pid` or
    /// the nearest ancestor carrying a fleet-issued attribution. Everything `owner` gives
    /// that this does not is spared — never stopped, never proved.
    pub fn signal_owner(&self, procs: &Procs, pid: u32) -> Option<String> {
        if let Some(hit) = self.signal_cache.borrow().get(&pid) {
            return hit.clone();
        }
        let mut at = pid;
        let mut found = None;
        for _ in 0..512 {
            let Some(p) = procs.0.get(&at) else {
                break;
            };
            if let Some(a) = self.signal_own(procs, at, p) {
                found = Some(a);
                break;
            }
            if p.ppid == at || p.ppid <= 1 {
                break;
            }
            at = p.ppid;
        }
        self.signal_cache.borrow_mut().insert(pid, found.clone());
        found
    }
}

/// The `worktree.procs` publish filter (#449): in any group whose path no live agent
/// holds — an `orphaned` deleted worktree's leftovers, or a forgotten tree's — anything
/// `attrib`'s broad `owner` still gives to a live agent (`up`) drops out: the record is
/// what `doctor::killable`, the hub, the tui and `kill`'s `still_orphaned` proof all
/// read as "the pids the fleet may act on", and a live owner's process is nobody's to
/// signal. A live agent's own tree (`held`) keeps its counts — the record is
/// informational there. An orphaned group left empty is not orphaned.
pub fn drop_live_owned(
    groups: &mut BTreeMap<String, Group>,
    procs: &Procs,
    attrib: &Attrib<'_>,
    up: &HashSet<String>,
    held: &HashSet<String>,
) {
    for (path, g) in groups.iter_mut() {
        if !g.orphaned && held.contains(path) {
            continue;
        }
        g.pids
            .retain(|&pid| attrib.spared_by(procs, pid, up).is_none());
        g.orphaned = g.orphaned && !g.pids.is_empty();
    }
}

/// The reparented roots `by` attributes to live agents (`up`), sorted — the shape `ps`
/// and the watch's detached walk both publish. Zombies list nothing.
fn live_roots(
    procs: &Procs,
    attrib: &Attrib<'_>,
    up: &HashSet<String>,
    by: impl Fn(&Attrib<'_>, &Procs, u32) -> Option<String>,
) -> Vec<(u32, String)> {
    let mut out: Vec<(u32, String)> = procs
        .0
        .iter()
        .filter(|(_, p)| !p.zombie)
        .filter(|(pid, _)| reparented(procs, **pid))
        .filter_map(|(pid, _)| {
            by(attrib, procs, *pid)
                .filter(|a| up.contains(a))
                .map(|a| (*pid, a))
        })
        .collect();
    out.sort();
    out
}

/// The reparented roots attribution still gives to live agents (`up`): each is its
/// owner's detached job wherever it leaked — `ps` lists them under the owner and the
/// hog scan never blames them (#449). Broad like every other spare.
pub fn live_owned_roots(
    procs: &Procs,
    attrib: &Attrib<'_>,
    up: &HashSet<String>,
) -> Vec<(u32, String)> {
    live_roots(procs, attrib, up, |a, p, pid| a.spared_by(p, pid, up))
}

/// The reparented roots a live agent may be SIGNALLED about (#449): only a
/// fleet-issued mark or verified `proc.detached` record names them — a pane mark
/// alone never makes a helper daemon part of the owner's walk (the watch uses this;
/// `ps`'s coverage stays broad).
pub fn live_signaled_roots(
    procs: &Procs,
    attrib: &Attrib<'_>,
    up: &HashSet<String>,
) -> Vec<(u32, String)> {
    live_roots(procs, attrib, up, |a, p, pid| a.signal_owner(p, pid))
}

/// The nearest ancestor-or-self of `pid` whose process is reparented (its launcher gone):
/// the root of the leaked subtree every orphan judgment runs against. `None` when the
/// parent chain leaves the table unproven.
pub fn reparented_root(procs: &Procs, pid: u32) -> Option<u32> {
    let mut at = pid;
    for _ in 0..512 {
        let x = procs.0.get(&at)?;
        if reparented(procs, at) {
            return Some(at);
        }
        if x.ppid == at || x.ppid <= 1 {
            return Some(at);
        }
        at = x.ppid;
    }
    None
}

/// The `proc.orphaned` proof a dead owner's attribution adds: `reparented` (or
/// leader-dead), idle or `min` old, nobody else's — the bar `worktree_orphans` applies —
/// and `attrib` names an agent no longer up (`up` is the live ids). `why` names it:
/// `"its agent <name> gone"`.
pub fn attributed_strays(
    procs: &Procs,
    before: &Procs,
    attrib: &Attrib<'_>,
    up: &HashSet<String>,
    exclude: &HashSet<u32>,
    now: DateTime<Utc>,
    min: chrono::Duration,
) -> HashMap<u32, String> {
    let guarded = nosignal_pids(procs);
    let mut out = HashMap::new();
    for (&pid, p) in &procs.0 {
        if p.zombie
            || exclude.contains(&pid)
            || guarded.contains(&pid)
            || procs.under_any(pid, &guarded)
            || !reparented(procs, pid)
        {
            continue;
        }
        let Some(owner) = attrib.signal_owner(procs, pid) else {
            continue;
        };
        // Signals stay narrow: a mark naming an id the state never minted is nobody's
        // proof, and a live owner's never proves.
        if !attrib.known.contains(&owner) || up.contains(&owner) {
            continue;
        }
        let idle = idle_same_attempt(before, pid, p);
        let old = p.started.is_some_and(|s| now - s >= min);
        if idle || old {
            out.insert(
                pid,
                format!("its agent {} gone", crate::agent_id::short(&owner)),
            );
        }
    }
    out
}

/// The live half of attribution as a veto over the proofs the scans produced: a process a
/// live agent owns — it or any ancestor marked, group-recorded or rooted in its tree —
/// keeps no proof (#449). The one invariant, not per-case patches.
pub fn spare_live(
    proved: &mut HashMap<u32, String>,
    procs: &Procs,
    attrib: &Attrib<'_>,
    up: &HashSet<String>,
) {
    proved.retain(|pid, _| attrib.spared_by(procs, *pid, up).is_none());
}

/// Whether `pid` is `agent`'s own job by its own environment: an `AGENT_FLEET_JOB` mark that
/// only `run --detach` issues. For an explicit `kill` by that agent: a server that set its own
/// process group and was reparented to init has left the recorded group, yet it is the job
/// the agent started. What attribution never signals (`nosignal_pids`, a service manager's
/// own) stays out, and the retire and orphan sweeps keep their narrower rule.
pub fn own_job(procs: &Procs, pid: u32, agent: &str, env: impl Fn(u32) -> Option<Marks>) -> bool {
    let guarded = nosignal_pids(procs);
    procs.0.get(&pid).is_some_and(|p| {
        !p.zombie
            && p.service.is_none()
            && !guarded.contains(&pid)
            && !procs.under_any(pid, &guarded)
            && env(pid).and_then(|m| m.agent).as_deref() == Some(agent)
    })
}

/// #483: the host's check of a `proc.detached` record before it counts for ownership: the
/// leader is alive with the recorded start, and where its environment reads it carries the
/// job mark of the agent the record names. An unreadable environment is unknown, not a miss:
/// `unread` answers for it.
pub fn detached_confirmable(
    procs: &Procs,
    d: &crate::state::Detached,
    env: impl Fn(u32) -> Option<Marks>,
    unread: impl FnOnce() -> bool,
) -> bool {
    procs
        .0
        .get(&d.pid)
        .is_some_and(|p| !p.zombie && p.started == Some(d.started))
        && match env(d.pid) {
            Some(m) => m.agent.as_deref() == Some(d.agent.as_str()),
            None => unread(),
        }
}

/// How long after its start a job's record may come in.
const RECORDED_WITHIN: chrono::Duration = chrono::Duration::seconds(10);

/// What the host itself sees of a recorded leader whose environment is hidden.
#[derive(Debug, Clone)]
pub struct Sight {
    /// When the record came in on the hub's live stream, by this host's clock: the event's own
    /// time is the writer's word.
    pub arrived: Option<DateTime<Utc>>,
    pub terminal: Option<bool>,
    /// Every process the service manager started.
    pub services: Option<HashSet<u32>>,
    /// The login shells.
    pub logins: Option<Vec<u32>>,
}

/// #3083: where the system hides the environment of its own programs, a record is an agent's
/// word alone, and it could name a person's shell. It is confirmed only for what `run --detach`
/// starts, as the host sees it: a leader of its own session, just started when the record came,
/// with no terminal, no login shell, and no job of the service manager nor under one. What
/// cannot be told is a no.
pub fn seen_detached(procs: &Procs, d: &crate::state::Detached, seen: &Sight) -> bool {
    begun_with_record(procs, d, seen.arrived)
        && seen.terminal == Some(false)
        && (seen.logins.as_ref()).is_some_and(|l| !l.contains(&d.pid))
        && (seen.services.as_ref()).is_some_and(|s| !procs.under_any(d.pid, s))
}

/// The part of `seen_detached` that the process table answers, before any program is asked.
pub fn begun_with_record(
    procs: &Procs,
    d: &crate::state::Detached,
    arrived: Option<DateTime<Utc>>,
) -> bool {
    let fresh = arrived.is_some_and(|at| {
        let age = at - d.started;
        age >= chrono::Duration::zero() && age <= RECORDED_WITHIN
    });
    fresh
        && d.sid == Some(d.pid)
        && procs.0.get(&d.pid).is_some_and(|p| {
            p.started == Some(d.started) && p.sid == Some(d.pid) && p.service.is_none()
        })
}

/// Whether a job that `started` may be missing from a process table read at `read_at`: it
/// started after the read, or within a clock tick of it.
pub fn after_read(started: DateTime<Utc>, read_at: DateTime<Utc>) -> bool {
    started >= read_at - chrono::Duration::seconds(1)
}

/// #470: the job sessions on `host` (`State::job_sessions`) no live process holds any more, with
/// their agents: their numbers may be reused, so the host ends them. Also one whose number
/// already was (#477): its pid leads a process newer than the job, so a missed empty window
/// heals. One whose job started after the table was read (`read_at`) is not judged: its
/// processes are not in `procs` yet.
pub fn ended_sessions(
    s: &crate::state::State,
    host: &str,
    procs: &Procs,
    read_at: DateTime<Utc>,
) -> Vec<(u32, String)> {
    s.job_sessions
        .iter()
        .filter_map(|(key, j)| {
            let sid: u32 = key.strip_prefix(&format!("{host}:"))?.parse().ok()?;
            let reused = procs
                .0
                .get(&sid)
                .is_some_and(|l| l.started.is_some_and(|t| t > j.started));
            let held = procs.0.values().any(|p| p.sid == Some(sid));
            (!after_read(j.started, read_at) && (reused || !held)).then(|| (sid, j.agent.clone()))
        })
        .collect()
}

/// #470: `pid` is `agent`'s `run --detach` job by its session, for an explicit `kill` by that
/// agent: one whose environment is unreadable (`PR_SET_DUMPABLE=0`) and that left its recorded
/// group. `run --detach` gives each job its own session, so the session is the job's subtree.
/// Its session is one a job of `agent` on `host` started (`sessions`), it started no earlier
/// than that job, the session is no person's (`logins`, the login shells), and no live process
/// holds the session's pid as a newer leader (a reused session). Zombies, a service manager's
/// own and what attribution never signals stay out.
pub fn own_session_job(
    procs: &Procs,
    pid: u32,
    agent: &str,
    host: &str,
    sessions: &BTreeMap<String, crate::state::JobSession>,
    logins: &[u32],
) -> bool {
    let guarded = nosignal_pids(procs);
    let Some(p) = procs.0.get(&pid) else {
        return false;
    };
    let Some(s) = p.sid else { return false };
    let Some(j) = sessions.get(&format!("{host}:{s}")) else {
        return false;
    };
    let reused = procs
        .0
        .get(&s)
        .is_some_and(|l| l.started.is_none_or(|t| t > j.started));
    j.agent == agent
        && !p.zombie
        && p.service.is_none()
        && !guarded.contains(&pid)
        && !procs.under_any(pid, &guarded)
        && p.started.is_some_and(|t| t >= j.started)
        && !logins.contains(&s)
        && !reused
}

/// The leftovers `attrib` proves `agent`'s anywhere — its fleet-marked or group-recorded
/// processes and the subtrees under them — that a retire stops like the tree's own
/// (`occupants` covers the in-tree ones). Only `signal_owner` names them: a pane marker's
/// leaked daemon the mark alone names stays the human's. Same bar as `occupants`:
/// reparented, or under a reparented root `attrib` gives to `agent`; the fleet's, a
/// service manager's, `me`'s own chain and zombies stay out — a process with a live
/// unattributed parent chain is somebody's shell, never stopped.
pub fn attributed(
    procs: &Procs,
    attrib: &Attrib<'_>,
    agent: &str,
    me: &HashSet<u32>,
) -> Vec<Leftover> {
    let mut guarded = nosignal_pids(procs);
    // A service manager's own is foreign too: a retire must not signal it.
    guarded.extend(
        procs
            .0
            .iter()
            .filter(|(_, p)| p.service.is_some())
            .map(|(&pid, _)| pid),
    );
    let mut out = Vec::new();
    for (&pid, p) in &procs.0 {
        if p.zombie
            || me.contains(&pid)
            || guarded.contains(&pid)
            || procs.under_any(pid, &guarded)
            || attrib.signal_owner(procs, pid).as_deref() != Some(agent)
        {
            continue;
        }
        // Under a reparented attributed root, or reparented itself: a live unattributed
        // parent chain makes it somebody else's.
        let mut at = pid;
        let proved = loop {
            let Some(x) = procs.0.get(&at) else {
                break false;
            };
            if reparented(procs, at) {
                break attrib.signal_owner(procs, at).as_deref() == Some(agent);
            }
            if x.ppid == at || x.ppid <= 1 {
                break false;
            }
            at = x.ppid;
        };
        if proved {
            out.push(Leftover {
                pid,
                started: p.started,
                command: p.args.clone().unwrap_or_else(|| p.name.clone()),
            });
        }
    }
    out.sort_by_key(|l| l.pid);
    out
}

#[cfg(test)]
mod tests {
    /// #3083: where the environment is hidden, a record is confirmed only for what `run --detach`
    /// starts, by what the host itself sees; each doubt alone is a no.
    #[test]
    fn a_hidden_leader_is_confirmed_only_by_what_the_host_sees() {
        let now = Utc::now();
        let d = crate::state::Detached {
            host: "h".into(),
            pid: 30,
            agent: "agent:h/s/a".into(),
            cmd: None,
            started: now,
            // The writer's word: nothing asks it.
            since: now,
            confirmed: false,
            sid: Some(30),
        };
        let mut p = reparented(30, now);
        p.started = Some(now);
        p.sid = Some(30);
        let good = Sight {
            arrived: Some(now + chrono::Duration::seconds(2)),
            terminal: Some(false),
            services: Some(HashSet::from([77])),
            logins: Some(vec![88]),
        };
        let table = |p: &Proc| Procs(HashMap::from([(30, p.clone())]));
        assert!(seen_detached(&table(&p), &d, &good), "the real job");

        let refused = |why: &str, change: &dyn Fn(&mut Sight)| {
            let mut s = good.clone();
            change(&mut s);
            assert!(!seen_detached(&table(&p), &d, &s), "{why}");
        };
        let at = |secs| Some(now + chrono::Duration::seconds(secs));
        refused("it ran a minute before its record", &|s| s.arrived = at(60));
        refused("a record before its process", &|s| s.arrived = at(-1));
        refused("no live arrival", &|s| s.arrived = None);
        refused("a shell on a terminal", &|s| s.terminal = Some(true));
        refused("terminal not told", &|s| s.terminal = None);
        refused("a job of launchd", &|s| {
            s.services = Some(HashSet::from([30]))
        });
        refused("launchd not read", &|s| s.services = None);
        refused("a login shell", &|s| s.logins = Some(vec![30]));
        refused("login shells not read", &|s| s.logins = None);

        let other = |change: &dyn Fn(&mut Proc)| {
            let mut p = p.clone();
            change(&mut p);
            seen_detached(&table(&p), &d, &good)
        };
        assert!(!other(&|p| p.started = None), "start not told");
        assert!(!other(&|p| p.sid = Some(29)), "in another's session");
        assert!(!other(&|p| p.sid = None), "session not told");
        assert!(!other(&|p| p.service = Some("com.example.x".into())));
        let mut under = table(&p);
        under.0.get_mut(&30).unwrap().ppid = 77;
        under.0.insert(77, reparented(77, now));
        assert!(!seen_detached(&under, &d, &good), "under a launchd job");
        let mut unsaid = d.clone();
        unsaid.sid = None;
        assert!(
            !seen_detached(&table(&p), &unsaid, &good),
            "no session on record"
        );
    }

    /// Starts `run` with `args`, which writes the pid to look at into the file `$1`, and waits
    /// for it.
    fn pid_of(dir: &std::path::Path, run: &str, args: &[&str]) -> (std::process::Child, u32) {
        let file = dir.join("pid");
        let mut child = std::process::Command::new(run)
            .args(args)
            .arg(&file)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let said = (0..3000).find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let said = std::fs::read_to_string(&file).ok()?;
            said.strip_suffix('\n')?.parse().ok()
        });
        let Some(pid) = said else {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("no pid from {run}");
        };
        (child, pid)
    }

    /// The record an agent writes for `pid`, and what this host sees when it comes in now.
    fn recorded(pid: u32) -> (Procs, crate::state::Detached, Sight) {
        let procs = Procs::read();
        let p = &procs.0[&pid];
        let started = p.started.unwrap();
        let d = crate::state::Detached {
            host: "h".into(),
            pid,
            agent: "agent:h/s/a".into(),
            cmd: None,
            started,
            since: started,
            confirmed: false,
            sid: Some(pid),
        };
        let seen = Sight {
            arrived: Some(started + chrono::Duration::seconds(1)),
            terminal: crate::platform::has_terminal(pid),
            services: crate::platform::service_pids(),
            logins: crate::kill::login_shells().ok(),
        };
        (procs, d, seen)
    }

    /// What `run --detach` leaves: its own session, its parent gone, the job mark set.
    const DETACHED: &str = "exit if fork; POSIX::setsid(); $ENV{AGENT_FLEET_JOB} = 'agent:h/s/a'; \
                            exec '/bin/sh', '-c', 'echo $$ > \"$0\"; sleep 60; :', $ARGV[0]";

    /// A process a test started and the leader of a session below it: both end with the test,
    /// also where an assert fails.
    struct Started {
        child: std::process::Child,
        leader: u32,
    }

    impl Drop for Started {
        fn drop(&mut self) {
            // SAFETY: started by this test, the leader of a session of its own.
            unsafe { libc::kill(-(self.leader as i32), libc::SIGKILL) };
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// #3083, with real processes, where the system can hide the environment of its own programs:
    /// a Mac does so only with System Integrity Protection on, and GitHub's may have it off. The
    /// mark reads there; what the host sees itself has to hold in both cases.
    #[test]
    fn a_real_detached_system_shell_is_its_agents_and_one_on_a_terminal_is_not() {
        if !crate::platform::hides_environments() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (child, job) = pid_of(dir.path(), "/usr/bin/perl", &["-MPOSIX", "-e", DETACHED]);
        let _job = Started { child, leader: job };
        let said = std::process::Command::new("/usr/bin/csrutil")
            .arg("status")
            .output()
            .map(|o| [o.stdout, o.stderr].concat())
            .unwrap_or_else(|e| e.to_string().into_bytes());
        let said = String::from_utf8_lossy(&said).trim().to_string();
        let mark = env_mark(job).map(|m| m.agent);
        // Not by `eprintln!`, whose words a green test keeps to itself.
        let line = format!("csrutil status: {said:?}; the mark of /bin/sh: {mark:?}\n");
        std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes()).unwrap();
        let want = if said.ends_with("status: enabled.") {
            None
        } else if said.ends_with("status: disabled.") {
            Some(Some("agent:h/s/a".to_string()))
        } else {
            panic!("neither on nor off: {line}");
        };
        assert_eq!(mark, want, "{line}");
        let (procs, d, seen) = recorded(job);
        assert_eq!(procs.0[&job].sid, Some(job));
        assert!(seen_detached(&procs, &d, &seen), "{seen:?}");
        let sessions = BTreeMap::from([(
            format!("h:{job}"),
            crate::state::JobSession {
                agent: d.agent.clone(),
                started: d.started,
            },
        )]);
        let own = |who| own_session_job(&procs, job, who, "h", &sessions, &[]);
        assert!(own("agent:h/s/a"));
        assert!(!own("agent:h/s/b"), "the other lead's");

        let dir = tempfile::tempdir().unwrap();
        let line = "echo $$ > \"$0\"; sleep 60; :";
        let args = ["-q", "/dev/null", "/bin/sh", "-c", line];
        let (child, shell) = pid_of(dir.path(), "/usr/bin/script", &args);
        let _shell = Started {
            child,
            leader: shell,
        };
        let (procs, d, seen) = recorded(shell);
        assert_eq!(seen.terminal, Some(true));
        assert!(!seen_detached(&procs, &d, &seen), "{seen:?}");
    }

    /// #483: a record is confirmable only for a live leader with its start and, where the
    /// environment reads, its agent's job mark.
    #[test]
    fn a_detached_record_is_confirmable_only_for_its_live_leader() {
        let now = Utc::now();
        let d = crate::state::Detached {
            host: "h".into(),
            pid: 30,
            agent: "agent:h/s/a".into(),
            cmd: None,
            started: now,
            since: now,
            confirmed: true,
            sid: None,
        };
        let live = |started| {
            let mut p = reparented(30, now);
            p.started = started;
            Procs(HashMap::from([(30, p)]))
        };
        let mark = |a: Option<&str>| {
            Some(Marks {
                agent: a.map(Into::into),
                pane: None,
            })
        };
        let ok = |t: &Procs, m: Option<Marks>| detached_confirmable(t, &d, |_| m.clone(), || true);
        assert!(ok(&live(Some(now)), mark(Some("agent:h/s/a"))));
        assert!(ok(&live(Some(now)), None), "unreadable env is unknown");
        assert!(!ok(&live(Some(now)), mark(Some("agent:h/s/b"))));
        assert!(!ok(&live(Some(now)), mark(None)));
        assert!(
            !ok(&live(Some(now - chrono::Duration::hours(1))), None),
            "start differs"
        );
        assert!(!ok(&Procs(HashMap::new()), None), "leader dead");
        let mut z = reparented(30, now);
        z.started = Some(now);
        z.zombie = true;
        assert!(!ok(&Procs(HashMap::from([(30, z)])), None), "zombie leader");
    }

    use super::*;
    use crate::platform::procfs::parse_stat;
    use crate::scan::tests::{proc, reparented};
    use crate::scan::{ORPHAN_MIN, descendants};

    /// `(session, pane, agent, since, until)` — a `PaneSpawns` row with borrowed strings.
    type SpawnFixture<'a> = Vec<(
        &'a str,
        &'a str,
        &'a str,
        DateTime<Utc>,
        Option<DateTime<Utc>>,
    )>;

    /// An `Attrib` with a fixed per-pid marker fixture; `ran` is every tree a spawn
    /// recorded for an agent (linked worktree or an in-place main checkout). Every agent
    /// id the fixture names counts as known to the state.
    fn attrib_of(
        panes: Vec<(&str, &str, &str)>,
        spawned: SpawnFixture<'_>,
        detached: Vec<(u32, &str)>,
        ran: Vec<(&str, &str)>,
        marks: HashMap<u32, Option<Marks>>,
    ) -> Attrib<'static> {
        let mut known: HashSet<String> = HashSet::new();
        for (_, _, a) in &panes {
            known.insert(a.to_string());
        }
        for (_, _, a, ..) in &spawned {
            known.insert(a.to_string());
        }
        for (_, a) in &detached {
            known.insert(a.to_string());
        }
        for (_, a) in &ran {
            known.insert(a.to_string());
        }
        for m in marks.values().flatten() {
            if let Some(a) = &m.agent {
                known.insert(a.clone());
            }
        }
        Attrib {
            panes: panes
                .into_iter()
                .map(|(s, p, a)| ((s.to_string(), p.to_string()), a.to_string()))
                .collect(),
            spawned: spawned
                .into_iter()
                .map(|(s, p, a, t, u)| (s.to_string(), p.to_string(), a.to_string(), t, u))
                .collect(),
            detached: detached
                .into_iter()
                .map(|(g, a)| (g, a.to_string()))
                .collect(),
            unconfirmed: HashSet::new(),
            trees: Vec::new(),
            ran: ran
                .into_iter()
                .map(|(t, a)| (t.to_string(), a.to_string()))
                .collect(),
            known,
            env: Box::new(move |pid| marks.get(&pid).cloned().flatten()),
            cache: std::cell::RefCell::new(HashMap::new()),
            signal_cache: std::cell::RefCell::new(HashMap::new()),
        }
    }

    #[test]
    fn marks_of_env_reads_the_job_and_pane_markers() {
        let blob = b"PATH=/bin\0AGENT_FLEET_JOB=agent:h/s/a-1\0HERDR_SESSION=s\0HERDR_PANE_ID=w:1\0OTHER=1\0";
        let m = marks_of_env(blob);
        assert_eq!(m.agent.as_deref(), Some("agent:h/s/a-1"));
        assert_eq!(m.pane, Some(("s".to_string(), "w:1".to_string())));
        // The pane marker needs both halves.
        assert_eq!(marks_of_env(b"HERDR_PANE_ID=w:1\0").pane, None);
        // A non-agent value is no marker.
        assert_eq!(marks_of_env(b"AGENT_FLEET_JOB=x\0").agent, None);
        // `AGENT_FLEET_AGENT` is a CLI identity: it attributes nobody, whoever sets it.
        assert_eq!(
            marks_of_env(b"AGENT_FLEET_AGENT=agent:h/s/a-1\0").agent,
            None
        );
    }

    #[test]
    fn an_orca_panes_terminal_handle_is_its_pane_marker() {
        // #727: an Orca pane's child carries Orca's terminal handle (the fleet's pane id
        // there) and the spawn's AGENT_FLEET_AGENT, never HERDR_*.
        let blob = b"ORCA_TERMINAL_HANDLE=term_1\0AGENT_FLEET_AGENT=agent:h/s/a-1\0";
        let m = marks_of_env(blob);
        assert_eq!(m.pane, Some(("s".to_string(), "term_1".to_string())));
        assert_eq!(m.agent, None, "the CLI identity still names nobody");
        // The handle needs the session the agent id gives; the id alone is no pane.
        assert_eq!(marks_of_env(b"ORCA_TERMINAL_HANDLE=term_1\0").pane, None);
        assert_eq!(
            marks_of_env(b"AGENT_FLEET_AGENT=agent:h/s/a-1\0").pane,
            None
        );
        // herdr's pair wins where both are set.
        let both = b"HERDR_SESSION=s\0HERDR_PANE_ID=w:1\0ORCA_TERMINAL_HANDLE=term_1\0AGENT_FLEET_AGENT=agent:h/t/a\0";
        assert_eq!(
            marks_of_env(both).pane,
            Some(("s".to_string(), "w:1".to_string()))
        );
        // Resolved like herdr's: the live holder of that pane in that session.
        let panes: PaneOwners = HashMap::from([(
            ("s".to_string(), "term_1".to_string()),
            "agent:h/s/a-1".to_string(),
        )]);
        assert_eq!(
            mark_owner(&m, &panes, &Vec::new(), None).as_deref(),
            Some("agent:h/s/a-1")
        );
    }

    /// #483: a `run --detach` record the host has not confirmed spares its group (`owner`) but
    /// never signals it (`signal_owner`); the confirmed one does both.
    #[test]
    fn an_unconfirmed_detached_record_spares_but_never_signals() {
        let now = Utc::now();
        let a = "agent:h/s/a";
        let mut leader = reparented(30, now);
        leader.pgid = Some(30);
        let t = Procs(HashMap::from([(30, leader)]));
        let mut attrib = attrib_of(
            Vec::new(),
            Vec::new(),
            vec![(30, a)],
            Vec::new(),
            HashMap::new(),
        );
        attrib.unconfirmed.insert(30);
        assert_eq!(attrib.owner(&t, 30).as_deref(), Some(a));
        assert_eq!(attrib.signal_owner(&t, 30), None);
        attrib.unconfirmed.clear();
        attrib.signal_cache.borrow_mut().clear();
        assert_eq!(attrib.signal_owner(&t, 30).as_deref(), Some(a));
    }

    #[test]
    fn a_live_agents_marked_detached_child_is_its_owners_never_an_orphan() {
        // The #449 incident: a live in-place agent's detached job, reparented in the main
        // checkout, marked by the pane env it inherited. Attributed to its agent — never
        // ORPHAN while the agent is up.
        let now = Utc::now();
        let t = Procs(HashMap::from([(30, {
            let mut p = reparented(30, now);
            p.cwd = Some("/repo/main".into());
            p
        })]));
        let before = t.0.iter().map(|(&k, v)| (k, v.clone())).collect();
        let before = Procs(before);
        let marks = HashMap::from([(
            30,
            Some(Marks {
                agent: None,
                pane: Some(("s".into(), "w:1".into())),
            }),
        )]);
        let attrib = attrib_of(
            vec![("s", "w:1", "agent:h/s/r-1")],
            Vec::new(),
            Vec::new(),
            vec![("/repo/main", "agent:h/s/r-1")],
            marks,
        );
        assert_eq!(attrib.owner(&t, 30).as_deref(), Some("agent:h/s/r-1"));
        // The pane mark spares broadly and signals narrowly: the root's cwd is inside a
        // tree the agent ran, so a retire may signal it — but while the agent is up no
        // orphan proof ever lands.
        assert_eq!(
            attrib.signal_owner(&t, 30).as_deref(),
            Some("agent:h/s/r-1")
        );
        let up: HashSet<String> = ["agent:h/s/r-1".to_string()].into_iter().collect();
        let found = attributed_strays(&t, &before, &attrib, &up, &HashSet::new(), now, ORPHAN_MIN);
        assert!(found.is_empty(), "a live agent's own is never an orphan");
    }

    #[test]
    fn after_its_agent_retires_the_marked_leftover_is_an_orphan() {
        // The same process, its agent gone: the pane marker resolves through the spawn
        // record (the pane is no longer held by anyone live), and the orphan proof lands.
        let now = Utc::now();
        let t = Procs(HashMap::from([(30, {
            let mut p = reparented(30, now);
            p.cwd = Some("/repo/main".into());
            p
        })]));
        let before = Procs(t.0.iter().map(|(&k, v)| (k, v.clone())).collect());
        let marks = HashMap::from([(
            30,
            Some(Marks {
                agent: None,
                pane: Some(("s".into(), "w:1".into())),
            }),
        )]);
        let attrib = attrib_of(
            Vec::new(),
            vec![(
                "s",
                "w:1",
                "agent:h/s/r-1",
                now - chrono::Duration::hours(3),
                None,
            )],
            Vec::new(),
            vec![("/repo/main", "agent:h/s/r-1")],
            marks,
        );
        let up: HashSet<String> = HashSet::new();
        let found = attributed_strays(&t, &before, &attrib, &up, &HashSet::new(), now, ORPHAN_MIN);
        assert_eq!(
            found,
            HashMap::from([(30, "its agent r-1 gone".to_string())])
        );
    }

    #[test]
    fn attributed_idle_evidence_dies_with_the_process_attempt_it_measured() {
        let now = Utc::now();
        let mut p = reparented(30, now);
        p.started = Some(now - chrono::Duration::seconds(2));
        p.cwd = Some("/repo/main".into());
        let t = Procs(HashMap::from([(30, p.clone())]));
        let mut old = p.clone();
        old.started = Some(now - chrono::Duration::seconds(30));
        let before = Procs(HashMap::from([(30, old)]));
        let marks = HashMap::from([(
            30,
            Some(Marks {
                agent: None,
                pane: Some(("s".into(), "w:1".into())),
            }),
        )]);
        let attrib = attrib_of(
            Vec::new(),
            vec![(
                "s",
                "w:1",
                "agent:h/s/r-1",
                now - chrono::Duration::hours(3),
                None,
            )],
            Vec::new(),
            vec![("/repo/main", "agent:h/s/r-1")],
            marks,
        );
        assert!(
            attributed_strays(
                &t,
                &before,
                &attrib,
                &HashSet::new(),
                &HashSet::new(),
                now,
                ORPHAN_MIN
            )
            .is_empty(),
            "a reused pid must not inherit the prior process's idle evidence"
        );
        let same = Procs(HashMap::from([(30, p)]));
        assert_eq!(
            attributed_strays(
                &t,
                &same,
                &attrib,
                &HashSet::new(),
                &HashSet::new(),
                now,
                ORPHAN_MIN
            ),
            HashMap::from([(30, "its agent r-1 gone".to_string())])
        );
    }

    #[test]
    fn a_job_marked_root_outside_the_recorded_group_signals_only_where_the_agent_ran() {
        // A daemon that inherited `AGENT_FLEET_JOB` but escaped the recorded group —
        // gpg-agent from `git commit -S`, an sccache/gradle daemon the job started: the
        // mark spares it broadly, and signals it only when its leaked root also ran in
        // a tree the agent ran.
        let now = Utc::now();
        let root_at = |cwd: &str| {
            Procs(HashMap::from([(30, {
                let mut p = reparented(30, now);
                p.cwd = Some(cwd.into());
                p
            })]))
        };
        let marks = HashMap::from([(
            30,
            Some(Marks {
                agent: Some("agent:h/s/r-1".into()),
                pane: None,
            }),
        )]);
        let attrib = attrib_of(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![("/repo/wt-1", "agent:h/s/r-1")],
            marks.clone(),
        );
        let t = root_at("/var/lib/daemon");
        // Broadly the job's — spared while it lives.
        assert_eq!(attrib.owner(&t, 30).as_deref(), Some("agent:h/s/r-1"));
        // Narrowly nobody's: the mark alone, out of the group and out of its trees.
        assert_eq!(attrib.signal_owner(&t, 30), None);
        // A member of the recorded group signals — it IS the job.
        let grouped = attrib_of(
            Vec::new(),
            Vec::new(),
            vec![(30, "agent:h/s/r-1")],
            vec![("/repo/wt-1", "agent:h/s/r-1")],
            marks.clone(),
        );
        assert_eq!(
            grouped.signal_owner(&t, 30).as_deref(),
            Some("agent:h/s/r-1")
        );
        // So does a leaked root cwd'd inside a tree the agent ran.
        let t = root_at("/repo/wt-1/target");
        let attrib = attrib_of(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![("/repo/wt-1", "agent:h/s/r-1")],
            marks,
        );
        assert_eq!(
            attrib.signal_owner(&t, 30).as_deref(),
            Some("agent:h/s/r-1")
        );
    }

    #[test]
    fn the_orphan_record_drops_a_live_owners_pids() {
        // (#449): the `worktree.procs` record is what `doctor::killable` and `kill`'s
        // `still_orphaned` read as actionable — a pid a live agent still owns must not
        // be in a deleted worktree's published group.
        let now = Utc::now();
        let in_gone = |pid| {
            let mut p = reparented(pid, now);
            p.cwd = Some("/w/gone".into());
            p
        };
        let t = Procs(HashMap::from([
            (30, in_gone(30)),
            (31, in_gone(31)),
            (32, in_gone(32)),
        ]));
        let marks = HashMap::from([
            (
                30,
                Some(Marks {
                    agent: Some("agent:h/s/r-1".into()),
                    pane: None,
                }),
            ),
            (
                32,
                Some(Marks {
                    agent: Some("agent:h/s/r-1".into()),
                    pane: None,
                }),
            ),
        ]);
        let attrib = attrib_of(Vec::new(), Vec::new(), Vec::new(), Vec::new(), marks);
        let up: HashSet<String> = ["agent:h/s/r-1".to_string()].into_iter().collect();
        let mut groups = BTreeMap::from([
            (
                "/w/mixed".to_string(),
                Group {
                    pids: vec![30, 31],
                    orphaned: true,
                },
            ),
            (
                "/w/all-owned".to_string(),
                Group {
                    pids: vec![32],
                    orphaned: true,
                },
            ),
            (
                "/w/live".to_string(),
                Group {
                    pids: vec![30],
                    orphaned: false,
                },
            ),
            (
                "/w/forgotten".to_string(),
                Group {
                    pids: vec![30, 31],
                    orphaned: false,
                },
            ),
        ]);
        let held: HashSet<String> = ["/w/live".to_string()].into_iter().collect();
        drop_live_owned(&mut groups, &t, &attrib, &up, &held);
        assert_eq!(groups["/w/mixed"].pids, vec![31]);
        assert!(groups["/w/mixed"].orphaned, "somebody's stray still there");
        assert!(
            groups["/w/all-owned"].pids.is_empty() && !groups["/w/all-owned"].orphaned,
            "nothing left to act on — not orphaned"
        );
        assert_eq!(
            groups["/w/forgotten"].pids,
            vec![31],
            "no live agent holds the forgotten tree — the owner's pid drops like an orphan's"
        );
        assert_eq!(
            groups["/w/live"].pids,
            vec![30],
            "a live tree's record keeps its agent's own processes"
        );
    }

    #[test]
    fn a_pane_marked_daemon_out_of_the_agents_trees_is_spared_never_signalled() {
        // A shared daemon the pane's tenant started somewhere else (a build daemon, an
        // editor service): the mark spares it from every orphan proof, but its leaked
        // root's cwd is in no tree the agent ran — a retire must not signal it, and a
        // dead owner never proves it.
        let now = Utc::now();
        let t = Procs(HashMap::from([(30, {
            let mut p = reparented(30, now);
            p.cwd = Some("/var/lib/daemon".into());
            p
        })]));
        let before = Procs(t.0.iter().map(|(&k, v)| (k, v.clone())).collect());
        let marks = HashMap::from([(
            30,
            Some(Marks {
                agent: None,
                pane: Some(("s".into(), "w:1".into())),
            }),
        )]);
        let attrib = attrib_of(
            vec![("s", "w:1", "agent:h/s/r-1")],
            Vec::new(),
            Vec::new(),
            vec![("/repo/wt-1", "agent:h/s/r-1")],
            marks,
        );
        // Broadly the pane tenant's: spared while it lives, covered like its own.
        assert_eq!(attrib.owner(&t, 30).as_deref(), Some("agent:h/s/r-1"));
        // Narrowly nobody's: no fleet-issued mark reaches it.
        assert_eq!(attrib.signal_owner(&t, 30), None);
        assert!(
            attributed(&t, &attrib, "agent:h/s/r-1", &HashSet::new()).is_empty(),
            "a retire signals it never"
        );
        // And with the tenant down it still proves nothing — the mark alone is no proof.
        let found = attributed_strays(
            &t,
            &before,
            &attrib,
            &HashSet::new(),
            &HashSet::new(),
            now,
            ORPHAN_MIN,
        );
        assert!(
            found.is_empty(),
            "a pane-marked out-of-tree daemon is never proved"
        );
    }

    #[test]
    fn a_mark_with_an_unknown_agent_id_proves_nothing() {
        // An env any process may carry names nobody the state knows: the reparented
        // process is not proved on it.
        let now = Utc::now();
        let t = Procs(HashMap::from([(30, reparented(30, now))]));
        let before = Procs(t.0.iter().map(|(&k, v)| (k, v.clone())).collect());
        let marks = HashMap::from([(
            30,
            Some(Marks {
                agent: Some("agent:h/s/ghost".into()),
                pane: None,
            }),
        )]);
        let mut attrib = attrib_of(Vec::new(), Vec::new(), Vec::new(), Vec::new(), marks);
        attrib.known.clear();
        assert_eq!(attrib.owner(&t, 30).as_deref(), Some("agent:h/s/ghost"));
        let found = attributed_strays(
            &t,
            &before,
            &attrib,
            &HashSet::new(),
            &HashSet::new(),
            now,
            ORPHAN_MIN,
        );
        assert!(found.is_empty(), "an unknown id is nobody's proof");
    }

    #[test]
    fn a_pane_marker_names_the_tenant_the_process_started_under() {
        // Pane reuse: `w:1` held r-old in `[t0, t1)`, then r-new from `t1`. A process
        // started inside a tenancy names its holder — the live pane map is only a
        // fallback.
        let now = Utc::now();
        let t0 = now - chrono::Duration::hours(5);
        let t1 = now - chrono::Duration::hours(3);
        let m = Marks {
            agent: None,
            pane: Some(("s".into(), "w:1".into())),
        };
        let spawned: PaneSpawns = vec![
            (
                "s".into(),
                "w:1".into(),
                "agent:h/s/r-old".into(),
                t0,
                Some(t1),
            ),
            ("s".into(), "w:1".into(), "agent:h/s/r-new".into(), t1, None),
        ];
        let panes: PaneOwners =
            HashMap::from([(("s".into(), "w:1".into()), "agent:h/s/r-new".into())]);
        assert_eq!(
            mark_owner(&m, &panes, &spawned, Some(now - chrono::Duration::hours(4))),
            Some("agent:h/s/r-old".to_string())
        );
        assert_eq!(
            mark_owner(&m, &panes, &spawned, Some(now - chrono::Duration::hours(2))),
            Some("agent:h/s/r-new".to_string())
        );
        // A start before every recorded tenancy names nobody — not the live holder.
        assert_eq!(
            mark_owner(&m, &panes, &spawned, Some(now - chrono::Duration::hours(9))),
            None
        );
        // No start time: the live holder is the only defensible tenant.
        assert_eq!(
            mark_owner(&m, &panes, &spawned, None),
            Some("agent:h/s/r-new".to_string())
        );
        // A pane no spawn recorded resolves to its live holder, or nobody.
        assert_eq!(
            mark_owner(
                &Marks {
                    agent: None,
                    pane: Some(("s".into(), "w:9".into())),
                },
                &panes,
                &spawned,
                Some(now),
            ),
            None
        );
    }

    #[test]
    fn a_detach_group_record_attributes_its_members() {
        // `run --detach` recorded pgid 40 for the agent: a member of that group is its
        // owner's without any env read; the group outlives the CLI that spawned it.
        let now = Utc::now();
        let t = Procs(HashMap::from([
            (40, {
                let mut p = reparented(40, now);
                p.cwd = None;
                p
            }),
            (41, {
                let mut p = reparented(41, now);
                p.pgid = Some(40);
                p.cwd = None;
                p
            }),
        ]));
        let before = Procs(t.0.iter().map(|(&k, v)| (k, v.clone())).collect());
        let attrib = attrib_of(
            Vec::new(),
            Vec::new(),
            vec![(40, "agent:h/s/d-1")],
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(attrib.owner(&t, 41).as_deref(), Some("agent:h/s/d-1"));
        let up = HashSet::new();
        let found = attributed_strays(&t, &before, &attrib, &up, &HashSet::new(), now, ORPHAN_MIN);
        assert_eq!(
            found,
            HashMap::from([
                (40, "its agent d-1 gone".to_string()),
                (41, "its agent d-1 gone".to_string())
            ])
        );
    }

    /// A `run --detach` server that set its own process group and was reparented to init is
    /// its agent's own job by its mark, for that agent alone.
    #[test]
    fn a_job_that_left_its_group_is_still_its_agents_own() {
        let now = Utc::now();
        let t = Procs(HashMap::from([(41, reparented(41, now))]));
        let env = |pid: u32| {
            (pid == 41).then(|| Marks {
                agent: Some("agent:h/s/d-1".into()),
                pane: None,
            })
        };
        assert!(own_job(&t, 41, "agent:h/s/d-1", env));
        assert!(!own_job(&t, 41, "agent:h/s/x-2", env), "another agent's");
        assert!(!own_job(&t, 41, "agent:h/s/d-1", |_| None), "no mark");
        let mut svc = t.0[&41].clone();
        svc.service = Some("unit".into());
        let t = Procs(HashMap::from([(41, svc)]));
        assert!(
            !own_job(&t, 41, "agent:h/s/d-1", env),
            "a service manager's own"
        );
    }

    /// #470: a job that hides its environment (`PR_SET_DUMPABLE=0`) and left its group is its
    /// agent's by the session it started in; never another agent's, a person's login session,
    /// a reused session, or a process older than the job.
    #[test]
    fn a_job_that_hides_its_environment_is_its_agents_by_its_session() {
        let now = Utc::now();
        let job = now - chrono::Duration::minutes(30);
        let mut p = reparented(41, now);
        p.started = Some(job + chrono::Duration::seconds(1));
        p.sid = Some(500);
        let t = Procs(HashMap::from([(41, p.clone())]));
        let sessions = BTreeMap::from([(
            "h:500".to_string(),
            crate::state::JobSession {
                agent: "agent:h/s/b-1".into(),
                started: job,
            },
        )]);
        let own = |t: &Procs, agent: &str, logins: &[u32]| {
            own_session_job(t, 41, agent, "h", &sessions, logins)
        };
        assert!(own(&t, "agent:h/s/b-1", &[]));
        assert!(!own(&t, "agent:h/s/x-2", &[]), "another agent's");
        assert!(
            !own(&t, "agent:h/s/b-1", &[500]),
            "a person's login session"
        );
        assert!(
            !own_session_job(&t, 41, "agent:h/s/b-1", "h2", &sessions, &[]),
            "another host's session"
        );
        let mut nosid = p.clone();
        nosid.sid = None;
        let t1 = Procs(HashMap::from([(41, nosid)]));
        assert!(!own(&t1, "agent:h/s/b-1", &[]), "no session read");
        let mut other = p.clone();
        other.sid = Some(501);
        let t1 = Procs(HashMap::from([(41, other)]));
        assert!(!own(&t1, "agent:h/s/b-1", &[]), "another session");
        let mut old = p.clone();
        old.started = Some(job - chrono::Duration::seconds(1));
        let t2 = Procs(HashMap::from([(41, old)]));
        assert!(!own(&t2, "agent:h/s/b-1", &[]), "older than the job");
        // The session's pid now leads a newer process: a reused session.
        let mut leader = reparented(500, now);
        leader.started = Some(now);
        let t3 = Procs(HashMap::from([(41, p.clone()), (500, leader)]));
        assert!(!own(&t3, "agent:h/s/b-1", &[]), "a reused session");
        let mut zombie = p.clone();
        zombie.zombie = true;
        let t4 = Procs(HashMap::from([(41, zombie)]));
        assert!(!own(&t4, "agent:h/s/b-1", &[]), "a zombie");
        let mut svc = p.clone();
        svc.service = Some("unit".into());
        let t5 = Procs(HashMap::from([(41, svc)]));
        assert!(!own(&t5, "agent:h/s/b-1", &[]), "a service manager's own");
        // A session no live process holds has ended: its host ends the record.
        let mut st = crate::state::State::default();
        st.job_sessions = sessions.clone();
        st.job_sessions.insert(
            "h:600".into(),
            crate::state::JobSession {
                agent: "agent:h/s/c-1".into(),
                started: job,
            },
        );
        st.job_sessions.insert(
            "h2:700".into(),
            crate::state::JobSession {
                agent: "agent:h2/s/d-1".into(),
                started: job,
            },
        );
        assert_eq!(
            ended_sessions(&st, "h", &t, now),
            [(600, "agent:h/s/c-1".to_string())],
            "500 is held by pid 41; h2's is its own host's to end"
        );
        // A job started after the table was read is not in it yet: not ended.
        assert!(ended_sessions(&st, "h", &t, job).is_empty());
        // #477: a session whose pid now leads a newer process was reused: the old one ended,
        // even though a process holds the number. Its own leader holds it as itself.
        let mut newer = reparented(500, now);
        newer.started = Some(now);
        newer.sid = Some(500);
        let mut own_leader = newer.clone();
        own_leader.started = Some(job);
        let reused = Procs(HashMap::from([(41, p.clone()), (500, newer)]));
        let mut ended = ended_sessions(&st, "h", &reused, now);
        ended.sort();
        assert_eq!(
            ended,
            [
                (500, "agent:h/s/b-1".to_string()),
                (600, "agent:h/s/c-1".to_string())
            ]
        );
        let led = Procs(HashMap::from([(41, p.clone()), (500, own_leader)]));
        assert_eq!(
            ended_sessions(&st, "h", &led, now),
            [(600, "agent:h/s/c-1".to_string())]
        );
        let stat =
            "1031523 (brain) S 1 1031523 1031511 0 -1 4194560 1 0 0 0 1 2 3 4 20 0 1 0 99 5 6";
        assert_eq!(parse_stat(stat).map(|t| t.5), Some(1031511));
    }

    /// #481 review: once a job's leader exits and its group record clears, another agent's
    /// record claiming the session (a later `started` of its own say) takes nothing: the job
    /// that still holds it stays its owner's to kill, never the claimant's.
    #[test]
    fn another_agent_cannot_take_over_a_live_job_session() {
        use crate::event::{Actor, ActorKind, Envelope, Known, ProcessDetached};
        let now = Utc::now();
        let t0 = now - chrono::Duration::hours(1);
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let rec = |by: &str, agent: &str, started: Option<DateTime<Utc>>, sid| {
            Envelope::new(
                Actor {
                    kind: if by.starts_with("host:") {
                        ActorKind::Host
                    } else {
                        ActorKind::Agent
                    },
                    id: by.into(),
                },
                "p",
                Known::ProcessDetached(ProcessDetached {
                    host: "h".into(),
                    pid: 600,
                    agent: agent.into(),
                    cmd: None,
                    started,
                    sid,
                    confirmed: false,
                }),
            )
            .into_event()
        };
        let mut s = crate::state::State::default();
        s.apply(&rec(a, a, Some(t0), Some(600)));
        let mut confirm = rec("host:h", a, Some(t0), None);
        if let crate::event::Body::Known(Known::ProcessDetached(d)) = &mut confirm.body {
            d.confirmed = true;
        }
        s.apply(&confirm);
        // The leader exits: the host clears the group record; the session stays a's.
        s.apply(&rec("host:h", a, None, None));
        s.apply(&rec(
            b,
            b,
            Some(t0 + chrono::Duration::minutes(1)),
            Some(600),
        ));
        assert_eq!(s.job_sessions["h:600"].agent, a);
        // a's child still holds the session, its leader pid is gone.
        let mut child = reparented(41, now);
        child.started = Some(t0 + chrono::Duration::minutes(10));
        child.sid = Some(600);
        let procs = Procs(HashMap::from([(41, child)]));
        assert!(ended_sessions(&s, "h", &procs, now).is_empty());
        let own = |agent| own_session_job(&procs, 41, agent, "h", &s.job_sessions, &[]);
        assert!(own(a), "still a's job");
        assert!(!own(b), "never b's");
    }

    #[test]
    fn a_subtree_under_an_attributed_root_is_the_owners() {
        // Live case 2: a heartbeat four levels under a detached release gate. The leaf's
        // own env and cwd show nothing — the attributed root above it owns it.
        let now = Utc::now();
        let mut root = reparented(50, now);
        root.cwd = Some("/repo/main".into());
        let mut mid = proc(50, 0, "/repo/main", false);
        mid.pgid = Some(50);
        mid.started = Some(now - chrono::Duration::hours(1));
        let mut leaf = proc(51, 0, "/tmp", false);
        leaf.pgid = Some(50);
        leaf.started = Some(now - chrono::Duration::hours(1));
        let t = Procs(HashMap::from([(50, root), (51, mid), (52, leaf)]));
        let marks = HashMap::from([(
            50,
            Some(Marks {
                agent: Some("agent:h/s/r-9".into()),
                pane: None,
            }),
        )]);
        let attrib = attrib_of(Vec::new(), Vec::new(), Vec::new(), Vec::new(), marks);
        assert_eq!(attrib.owner(&t, 52).as_deref(), Some("agent:h/s/r-9"));
        assert_eq!(attrib.owner(&t, 51).as_deref(), Some("agent:h/s/r-9"));
    }

    /// #3083: marks come first over the whole way up, then nothing: a folder never names. For
    /// sparing, whoever of all of them is up counts.
    #[test]
    fn a_mark_above_beats_the_folder_and_any_owner_that_is_up_spares() {
        let now = Utc::now();
        let mut root = reparented(50, now);
        root.cwd = Some("/elsewhere".into());
        let mut leaf = proc(50, 0, "/w/b", false);
        leaf.started = Some(now);
        let t = Procs(HashMap::from([
            (50, root),
            (51, leaf),
            (60, reparented(60, now)),
            (61, reparented(61, now)),
        ]));
        let mark = |a: Option<&str>| {
            Some(Marks {
                agent: a.map(Into::into),
                pane: None,
            })
        };
        let marks = HashMap::from([
            (50, mark(Some("agent:h/s/a"))),
            (51, mark(None)),
            (60, mark(None)),
            (61, None),
        ]);
        let mut attrib = attrib_of(Vec::new(), Vec::new(), Vec::new(), Vec::new(), marks);
        attrib.trees = vec![
            ("/w/b".to_string(), "agent:h/s/b".to_string()),
            ("/w/b".to_string(), "agent:h/s/c".to_string()),
        ];
        attrib.known = HashSet::from(["agent:h/s/a".to_string()]);
        assert_eq!(attrib.whose(&t, 51), Whose::Agent("agent:h/s/a".into()));
        assert_eq!(attrib.whose(&t, 60), Whose::Nobody);
        assert_eq!(attrib.whose(&t, 61), Whose::Unread);
        for up in ["agent:h/s/a", "agent:h/s/b", "agent:h/s/c"] {
            let up = HashSet::from([up.to_string()]);
            assert_eq!(attrib.spared_by(&t, 51, &up).as_ref(), up.iter().next());
        }
        let nobody = HashSet::from(["agent:h/s/d".to_string()]);
        assert_eq!(attrib.spared_by(&t, 51, &nobody), None);
        attrib.known.clear();
        assert_eq!(attrib.whose(&t, 51), Whose::Nobody, "an id nobody had");
    }

    /// #3083: a job started before a handover or a rename carries the older id.
    #[test]
    fn a_mark_of_a_handed_over_name_is_its_successors() {
        let mut s = crate::state::State::default();
        let (old, new) = ("agent:h/s/lead", "agent:h/s/lead-next");
        assert_eq!(now_named(&s, old), old, "gone, and nobody took over");
        s.successors.insert(old.into(), new.into());
        assert_eq!(now_named(&s, old), new);
        assert_eq!(now_named(&s, "agent:h/s/other"), "agent:h/s/other");
    }

    #[test]
    fn a_main_checkout_cwd_attributes_to_nobody() {
        // The shared main checkout holds nobody's processes by cwd alone: the in-place
        // agent may leave them to the human — "unattributed, kept", never a proof.
        let now = Utc::now();
        let t = Procs(HashMap::from([(30, {
            let mut p = reparented(30, now);
            p.cwd = Some("/repo/main".into());
            p
        })]));
        let before = Procs(t.0.iter().map(|(&k, v)| (k, v.clone())).collect());
        let mut attrib = attrib_of(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            HashMap::new(),
        );
        // Only LINKED trees attribute; the main checkout is not among them.
        attrib.trees = vec![("/repo/wt-1".to_string(), "agent:h/s/a-1".to_string())];
        assert_eq!(attrib.owner(&t, 30), None);
        let up = HashSet::new();
        let found = attributed_strays(&t, &before, &attrib, &up, &HashSet::new(), now, ORPHAN_MIN);
        assert!(found.is_empty());
    }

    #[test]
    fn an_unreadable_environment_is_unknown_never_an_orphan() {
        // env_mark's None is unknown, not "not owned": no marker attribution fires, and
        // the process proves nothing on that strength.
        let now = Utc::now();
        let t = Procs(HashMap::from([(30, {
            let mut p = reparented(30, now);
            p.cwd = Some("/anywhere".into());
            p
        })]));
        let before = Procs(t.0.iter().map(|(&k, v)| (k, v.clone())).collect());
        let attrib = attrib_of(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(attrib.owner(&t, 30), None);
        let up = HashSet::new();
        assert!(
            attributed_strays(&t, &before, &attrib, &up, &HashSet::new(), now, ORPHAN_MIN)
                .is_empty()
        );
    }

    #[test]
    fn attributed_collects_only_the_retiring_agents_leftovers() {
        // Retire's share: the retiring agent's marked procs and what runs under them —
        // reparented roots and their descendants — never another agent's, never a service's.
        let now = Utc::now();
        let mut root = reparented(60, now);
        root.cwd = Some("/repo/main".into());
        let mut kid = proc(60, 0, "/repo/main", false);
        kid.pgid = Some(60);
        kid.started = Some(now - chrono::Duration::hours(1));
        let mut other = reparented(70, now);
        other.cwd = Some("/repo/main".into());
        // pid 81: itself marked, also under the attributed reparented root.
        let mut marked_kid = proc(60, 0, "/repo/main", false);
        marked_kid.pgid = Some(90);
        marked_kid.started = Some(now - chrono::Duration::hours(1));
        let mut svc = reparented(80, now);
        svc.service = Some("x.service".into());
        svc.cwd = Some("/repo/main".into());
        let t = Procs(HashMap::from([
            (60, root),
            (61, kid),
            (70, other),
            (80, svc),
            (81, marked_kid),
        ]));
        let marks = HashMap::from([
            (
                60,
                Some(Marks {
                    agent: Some("agent:h/s/a-1".into()),
                    pane: None,
                }),
            ),
            (
                70,
                Some(Marks {
                    agent: Some("agent:h/s/b-2".into()),
                    pane: None,
                }),
            ),
            (
                80,
                Some(Marks {
                    agent: Some("agent:h/s/a-1".into()),
                    pane: None,
                }),
            ),
            (
                81,
                Some(Marks {
                    agent: Some("agent:h/s/a-1".into()),
                    pane: None,
                }),
            ),
        ]);
        // The marked reparented roots' cwd sits in the checkout each agent ran in —
        // the mark alone, out of it, would never signal.
        let attrib = attrib_of(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![
                ("/repo/main", "agent:h/s/a-1"),
                ("/repo/main", "agent:h/s/b-2"),
            ],
            marks,
        );
        let got: Vec<u32> = attributed(&t, &attrib, "agent:h/s/a-1", &HashSet::new())
            .iter()
            .map(|l| l.pid)
            .collect();
        assert_eq!(got, vec![60, 61, 81]);
    }

    #[test]
    fn a_child_of_a_marked_root_outside_the_ran_trees_is_not_attributed() {
        // The kill-side gap (#449): gpg-agent escapes the job's tree and scdaemon
        // spawns under it still parented, inheriting AGENT_FLEET_JOB. kill's `marked`
        // set is `attributed`, so the child is no more the agent's own than its
        // correctly-spared parent — the mark alone, out of the agent's `ran` trees,
        // signals nobody.
        let now = Utc::now();
        let mut root = reparented(50, now);
        root.cwd = Some("/var/lib/daemon".into());
        let mut kid = proc(50, 0, "/var/lib/daemon", false);
        kid.pgid = Some(50);
        kid.started = Some(now - chrono::Duration::minutes(5));
        let t = Procs(HashMap::from([(50, root), (51, kid)]));
        let marks = HashMap::from([
            (
                50,
                Some(Marks {
                    agent: Some("agent:h/s/a".into()),
                    pane: None,
                }),
            ),
            (
                51,
                Some(Marks {
                    agent: Some("agent:h/s/a".into()),
                    pane: None,
                }),
            ),
        ]);
        // The agent ran /repo/wt-1 — the escaped helper's cwd is nowhere near it.
        let attrib = attrib_of(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![("/repo/wt-1", "agent:h/s/a")],
            marks,
        );
        assert!(
            attributed(&t, &attrib, "agent:h/s/a", &HashSet::new()).is_empty(),
            "inheriting the mark under an unproved root signals nobody"
        );
    }

    #[test]
    fn a_chain_under_a_detached_root_is_the_owners_while_it_lives_and_orphan_after() {
        // The live incident's shape (af-lead's case 2): heartbeat <- e2e.sh <- bun <-
        // gate.sh, the gate reparented and marked. Owner up: no member is ORPHAN. Owner
        // retired: the root is ORPHAN, `descendants` spreads the proof down, and retire's
        // `attributed` takes the whole subtree.
        let now = Utc::now();
        let mut gate = reparented(70, now);
        gate.cwd = Some("/repo/main".into());
        gate.args = Some("bash release-gate.sh".into());
        let mut bun = proc(70, 0, "/repo/main", false);
        bun.pgid = Some(70);
        bun.args = Some("bun run e2e".into());
        bun.started = Some(now - chrono::Duration::hours(1));
        let mut e2e = proc(71, 0, "/repo/main", false);
        e2e.pgid = Some(70);
        e2e.args = Some("e2e.sh".into());
        e2e.started = Some(now - chrono::Duration::hours(1));
        let mut beat = proc(72, 0, "/tmp", false);
        beat.pgid = Some(70);
        beat.args = Some("sim-heartbeat".into());
        beat.started = Some(now - chrono::Duration::hours(1));
        let t = Procs(HashMap::from([
            (70, gate),
            (71, bun),
            (72, e2e),
            (73, beat),
        ]));
        let before = Procs(t.0.iter().map(|(&k, v)| (k, v.clone())).collect());
        let marks = HashMap::from([(
            70,
            Some(Marks {
                agent: Some("agent:h/s/r-9".into()),
                pane: None,
            }),
        )]);
        // The reparented gate's cwd is the checkout r-9 ran in — the mark then signals
        // its whole leaked subtree.
        let attrib = attrib_of(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![("/repo/main", "agent:h/s/r-9")],
            marks,
        );
        // Owner up: every member attributes to it and nothing is ORPHAN.
        for pid in [70, 71, 72, 73] {
            assert_eq!(
                attrib.owner(&t, pid).as_deref(),
                Some("agent:h/s/r-9"),
                "{pid}"
            );
        }
        let up: HashSet<String> = ["agent:h/s/r-9".to_string()].into_iter().collect();
        let mut proved =
            attributed_strays(&t, &before, &attrib, &up, &HashSet::new(), now, ORPHAN_MIN);
        // The veto stands over a maximal proof set — no leaf is orphaned on its own.
        for &pid in t.0.keys() {
            proved.entry(pid).or_insert_with(|| "other proof".into());
        }
        spare_live(&mut proved, &t, &attrib, &up);
        assert!(
            proved.is_empty(),
            "a live owner's subtree is never an orphan"
        );
        // Owner retired: the root is proved, the proof descends, retire takes all four.
        let found = attributed_strays(
            &t,
            &before,
            &attrib,
            &HashSet::new(),
            &HashSet::new(),
            now,
            ORPHAN_MIN,
        );
        assert_eq!(
            found,
            HashMap::from([(70, "its agent r-9 gone".to_string())])
        );
        let mut proved = found;
        descendants(&t, &mut proved);
        assert_eq!(proved.len(), 4, "the whole subtree proves with the root");
        let got: HashSet<u32> = attributed(&t, &attrib, "agent:h/s/r-9", &HashSet::new())
            .into_iter()
            .map(|l| l.pid)
            .collect();
        assert_eq!(got, [70, 71, 72, 73].into_iter().collect());
    }

    #[test]
    fn the_invariant_holds_over_generated_forests() {
        // The one rule, generated: ownership inherits down the process tree — broad to
        // SPARE (any mark, record or linked-tree cwd names an owner through any ancestor),
        // narrow to SIGNAL (a fleet-issued mark only: the job env, a group record, or a
        // pane mark whose leaked root sits in a tree the agent ran). ORPHAN names a
        // reparented root whose signal-owner is a known agent not up. Both owners are
        // mirrored below straight from the generated structure, and the flagged set is
        // asserted exactly — in both directions.
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                x
            }
            fn below(&mut self, n: usize) -> usize {
                (self.next() % n as u64) as usize
            }
        }
        for seed in 1..400u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) + 1);
            let now = Utc::now();
            let agents = ["agent:h/s/a", "agent:h/s/b", "agent:h/s/c"];
            // What each agent ran in: its linked tree, and the shared main checkout for
            // the in-place one — the pane mark signals only through these.
            let ran: Vec<(&str, &str)> = vec![
                ("/wt/a", "agent:h/s/a"),
                ("/repo/main", "agent:h/s/a"),
                ("/wt/b", "agent:h/s/b"),
                ("/wt/c", "agent:h/s/c"),
            ];
            let cwds = [
                "/wt/a",
                "/wt/b",
                "/wt/c",
                "/repo/main",
                "/var/lib/daemon",
                "/tmp",
            ];
            let n = 1 + rng.below(30);
            // Forest: pids 10..10+n; each roots at init or hangs under an earlier pid.
            let mut t = Procs::default();
            let mut marks: HashMap<u32, Option<Marks>> = HashMap::new();
            let mut detached: Vec<(u32, &str)> = Vec::new();
            for i in 0..n {
                let pid = 10 + i as u32;
                let ppid = if i == 0 || rng.below(4) == 0 {
                    1
                } else {
                    10 + rng.below(i) as u32
                };
                let mut p = proc(
                    ppid,
                    rng.below(10) as u64,
                    cwds[rng.below(cwds.len())],
                    false,
                );
                if rng.below(8) == 0 {
                    p.cwd = None;
                }
                if rng.below(10) == 0 {
                    p.zombie = true;
                }
                // Fleet's own and the people's sessions show up in the table too.
                match rng.below(12) {
                    0 => p.name = "agent-fleet".into(),
                    1 => p.name = "tmux".into(),
                    2 => p.args = Some("-zsh".into()),
                    _ => {}
                }
                p.started = Some(now - chrono::Duration::minutes(1 + rng.below(400) as i64));
                // One leader per ~7 processes; members share its group id.
                p.pgid = match rng.below(8) {
                    0 => {
                        detached.push((pid, agents[rng.below(agents.len())]));
                        Some(pid)
                    }
                    1 if !detached.is_empty() => Some(detached[rng.below(detached.len())].0),
                    _ => Some(pid),
                };
                match rng.below(5) {
                    0 => {
                        // A fleet job mark — one draw in five names an id the state never
                        // minted: spared from nothing, a proof of nobody.
                        let id = if rng.below(5) == 0 {
                            "agent:h/s/ghost"
                        } else {
                            agents[rng.below(agents.len())]
                        };
                        marks.insert(
                            pid,
                            Some(Marks {
                                agent: Some(id.to_string()),
                                pane: None,
                            }),
                        );
                    }
                    1 => {
                        marks.insert(
                            pid,
                            Some(Marks {
                                agent: None,
                                pane: Some(("s".into(), "w:1".into())),
                            }),
                        );
                    }
                    2 => {
                        marks.insert(pid, Some(Marks::default()));
                    }
                    _ => {}
                }
                t.0.insert(pid, p);
            }
            let trees: Vec<(String, String)> = ["/wt/a", "/wt/b", "/wt/c"]
                .iter()
                .zip(agents.iter())
                .map(|(t, a)| (t.to_string(), a.to_string()))
                .collect();
            let pane_holder = agents[rng.below(agents.len())];
            let mut attrib = attrib_of(
                vec![("s", "w:1", pane_holder)],
                Vec::new(),
                detached.clone(),
                ran.clone(),
                marks.clone(),
            );
            attrib.trees = trees.clone();
            // The state knows the three agents — never a drawn ghost.
            attrib.known = agents.iter().map(|a| a.to_string()).collect();
            let up: HashSet<String> = agents
                .iter()
                .filter(|_| rng.below(3) > 0)
                .map(|a| a.to_string())
                .collect();

            // --- the mirrors: the owners recomputed from the generated inputs ---

            let detached_map: HashMap<u32, String> =
                detached.iter().map(|(g, a)| (*g, a.to_string())).collect();
            // The mark `pid` carries, broad: its job id, else the pane's live holder.
            let mark_at = |at: u32| -> Option<String> {
                let m = marks.get(&at).cloned().flatten()?;
                m.agent.or(m
                    .pane
                    .filter(|p| p == &("s".to_string(), "w:1".to_string()))
                    .map(|_| pane_holder.to_string()))
            };
            let tree_owner = |cwd: Option<&str>| -> Option<String> {
                let c = cwd?;
                trees
                    .iter()
                    .filter(|(t, _)| inside(c, t))
                    .max_by_key(|(t, _)| t.len())
                    .map(|(_, a)| a.clone())
            };
            // Broad: nearest ancestor-or-self with a mark, record or linked-tree cwd;
            // the walk stops at ppid 1.
            let owner_mirror = |pid: u32| -> Option<String> {
                let mut at = pid;
                for _ in 0..512 {
                    let x = t.0.get(&at)?;
                    if let Some(a) = mark_at(at)
                        .or_else(|| x.pgid.and_then(|g| detached_map.get(&g)).cloned())
                        .or_else(|| tree_owner(x.cwd.as_deref()))
                    {
                        return Some(a);
                    }
                    if x.ppid == at || x.ppid <= 1 {
                        return None;
                    }
                    at = x.ppid;
                }
                None
            };
            // The reparented root `at` belongs to, for the pane-mark signal rule.
            let root_of = |mut at: u32| -> Option<u32> {
                for _ in 0..512 {
                    let x = t.0.get(&at)?;
                    if super::reparented(&t, at) || x.ppid == at || x.ppid <= 1 {
                        return Some(at);
                    }
                    at = x.ppid;
                }
                None
            };
            // Narrow: the same walk, but only fleet-issued evidence counts — the job
            // mark (group member, still parented, or the leaked root cwd'd in a tree
            // its agent ran), the pane mark under the same root-cwd rule, or a group
            // record.
            let signal_mirror = |pid: u32| -> Option<String> {
                let root_in_ran = |at: u32, a: &str| {
                    root_of(at)
                        .and_then(|r| t.0.get(&r))
                        .and_then(|r| r.cwd.as_deref())
                        .is_some_and(|c| ran.iter().any(|(t, o)| *o == a && inside(c, t)))
                };
                let mut at = pid;
                for _ in 0..512 {
                    let x = t.0.get(&at)?;
                    let m = marks.get(&at).cloned().flatten();
                    if let Some(id) = m.as_ref().and_then(|m| m.agent.clone())
                        && (x.pgid.is_some_and(|g| detached_map.get(&g) == Some(&id))
                            || !super::reparented(&t, at)
                            || root_in_ran(at, &id))
                    {
                        return Some(id);
                    }
                    if m.as_ref().and_then(|m| m.pane.clone())
                        == Some(("s".to_string(), "w:1".to_string()))
                        && root_in_ran(at, pane_holder)
                    {
                        return Some(pane_holder.to_string());
                    }
                    if let Some(a) = x.pgid.and_then(|g| detached_map.get(&g)) {
                        return Some(a.clone());
                    }
                    if x.ppid == at || x.ppid <= 1 {
                        return None;
                    }
                    at = x.ppid;
                }
                None
            };

            // 1. Both owners equal their mirror — the attribution itself, at every pid.
            for &pid in t.0.keys() {
                assert_eq!(
                    attrib.owner(&t, pid),
                    owner_mirror(pid),
                    "seed {seed}: owner({pid})"
                );
                let (want, got) = (signal_mirror(pid), attrib.signal_owner(&t, pid));
                if want != got {
                    eprintln!("--- seed {seed} pid {pid}: want {want:?} got {got:?}");
                    for (&k, p) in &t.0 {
                        eprintln!(
                            "  {k}: ppid={} pgid={:?} cwd={:?} name={} args={:?} marks={:?}",
                            p.ppid,
                            p.pgid,
                            p.cwd,
                            p.name,
                            p.args,
                            marks.get(&k)
                        );
                    }
                    panic!("seed {seed}: signal_owner({pid})");
                }
            }

            // 2. The flagged set, exactly: reparented ∧ known signal-owner not up ∧
            //    not in or under what the fleet never signals — no zombie. (Every fixture
            //    is idle and old.)
            let fleet = nosignal_pids(&t);
            let before = Procs(t.0.iter().map(|(&k, v)| (k, v.clone())).collect());
            let found =
                attributed_strays(&t, &before, &attrib, &up, &HashSet::new(), now, ORPHAN_MIN);
            let expected: HashMap<u32, String> =
                t.0.iter()
                    .filter(|(pid, p)| {
                        !p.zombie
                            && !t.under_any(**pid, &fleet)
                            && super::reparented(&t, **pid)
                            && signal_mirror(**pid)
                                .is_some_and(|o| attrib.known.contains(&o) && !up.contains(&o))
                    })
                    .map(|(pid, _)| {
                        let o = signal_mirror(*pid).unwrap();
                        (
                            *pid,
                            format!("its agent {} gone", crate::agent_id::short(&o)),
                        )
                    })
                    .collect();
            assert_eq!(found, expected, "seed {seed}: flagged set");

            // 3. The veto is the host's own production path: nothing broadly owned by a
            //    live agent keeps any proof.
            let mut proved: HashMap<u32, String> =
                t.0.keys().map(|&p| (p, "any proof".into())).collect();
            spare_live(&mut proved, &t, &attrib, &up);
            for &pid in proved.keys() {
                let owned = attrib.owner(&t, pid);
                assert!(
                    owned.as_deref().is_none_or(|a| !up.contains(a)),
                    "seed {seed}: veto kept {pid} though {owned:?} is live"
                );
            }

            // 4. A retired owner's signal-attributed reparented subtrees are taken
            //    whole; nobody else's is.
            for a in agents.iter().copied() {
                let got: HashSet<u32> = attributed(&t, &attrib, a, &HashSet::new())
                    .into_iter()
                    .map(|l| l.pid)
                    .collect();
                let expected: HashSet<u32> =
                    t.0.iter()
                        .filter(|(pid, p)| {
                            if p.zombie || t.under_any(**pid, &fleet) || p.service.is_some() {
                                return false;
                            }
                            if signal_mirror(**pid).as_deref() != Some(a) {
                                return false;
                            }
                            let mut at = **pid;
                            loop {
                                let Some(x) = t.0.get(&at) else { break false };
                                if super::reparented(&t, at) {
                                    break signal_mirror(at).as_deref() == Some(a);
                                }
                                if x.ppid == at || x.ppid <= 1 {
                                    break false;
                                }
                                at = x.ppid;
                            }
                        })
                        .map(|(pid, _)| *pid)
                        .collect();
                assert_eq!(got, expected, "seed {seed}: retire set for {a}");
            }
        }
    }
}
