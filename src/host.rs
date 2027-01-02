//! `agent-fleet host`: one per machine and herdr session. Presence from herdr, disk health, a local replica of the log,
//! and doorbell delivery into herdr agents (`host/delivery.rs`).

use crate::agent_id::short;
use crate::presence::older;
use crate::tell::{Delivery, Key, Mail, Move, next_delivery};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::Notify;

use crate::checkpoint::host::Kept;
use crate::client::{Client, Refused, Sent};
use crate::event::HostProgram;
use crate::event::*;
use crate::mux::Mux;
use crate::mux::herdr_subscribe;
use crate::mux::{HERDR_PROTOCOL, NotTaken, herdr_call, mux_gone, running_agent};
use crate::pane::{Local, Pane, PaneMove, PaneStore, PaneWrite};
use crate::scan;
use crate::state::State;
use crate::store::{Standing, Store, UnknownCursor};

mod behind_restart;
mod comeback;
pub(crate) use comeback::{still_coming, waits as comeback_waits, would_come_back_now};
mod delivery;
mod disk;
pub(crate) use disk::Freeing;
mod failures;
mod files;
mod force;
pub(crate) mod gate_green;
mod guards;
pub(crate) mod handover;
mod late;
pub(crate) mod orphans;
mod panes;
pub(crate) use panes::serve as panes_loop;
mod presence;
mod quota;
mod ran;
mod restart;
mod retire;
mod seat_move;
mod seat_note;
mod starts;
mod succession;
pub(crate) use succession::FINISH_HOLDS;
mod tokens;
mod typing;
pub(crate) mod unsure;
mod vacancy;

pub(crate) use delivery::*;
use disk::*;
pub(crate) use failures::Counted;
pub(crate) use presence::*;
use quota::*;
use retire::*;

// ---------- the host agent ----------

pub struct Config {
    pub host: String,
    pub session: String,
    /// The multiplexer this host runs its agents in.
    pub mux: Mux,
    pub replica: PathBuf,
    pub data_dir: PathBuf,
    /// Repositories whose worktrees to watch besides the ones agents work in.
    pub repos: Vec<String>,
    /// `owner/repo` → the local checkout a `spawn.requested` is executed against, from the
    /// `--repo` flags; `checkouts_now` adds the repos connected with `agent-fleet repo add`.
    pub checkouts: BTreeMap<String, PathBuf>,
    /// The machine's config dir (`crate::fleet_config::machine_dir`): its fleet.toml, brief and `[repos]`.
    pub config_dir: Option<PathBuf>,
    /// Lock directories to report as resources: (name, directory).
    pub locks: Vec<(String, PathBuf)>,
    /// The heavy queue's data root, when the machine's fleet.toml sets `[heavy]`: its running
    /// jobs are counted into `host.health` (#1646).
    pub heavy_root: Option<PathBuf>,
    /// Whether agent programs start below the person's own programs
    /// (`fleet_config::lower_priority`).
    pub lower: bool,
    /// Minutes an agent may idle/block after working before its lead is told it's stalled.
    pub stall_min: u64,
    /// Minutes an agent's BLOCKED/QUESTION may go unanswered while it idles before the lead is re-rung.
    pub waiting_min: u64,
    /// `host --stuck-act`: let the host act on a stuck cause itself — keystrokes and
    /// handoffs. Off (the default) it only classifies, records `agent.stuck`, and tells.
    pub stuck_act: bool,
    /// The disposable root the data dir is in: this is a scratch host (`scratch_host`).
    pub scratch: Option<PathBuf>,
}

impl Config {
    /// The checkouts this host serves now: the machine's `[repos]`, re-read at each call so a
    /// repo connected after the host started is served without a restart, under the `--repo`
    /// flags, which win on a conflict.
    pub fn checkouts_now(&self) -> Result<BTreeMap<String, PathBuf>> {
        let mut all = match &self.config_dir {
            Some(d) => crate::fleet_config::registered(d)?,
            None => BTreeMap::new(),
        };
        all.extend(self.checkouts.clone());
        // A scratch host writes in no checkout that outlives it (#1559).
        if self.scratch.is_some() {
            all.retain(|_, d| crate::scratch_host::disposable(d).is_some());
        }
        Ok(all)
    }

    /// The `ios` check preset is on: a repo this host serves turns it on (`crate::fleet_config::ios_on`).
    /// Re-read at each call, like the checkouts.
    pub fn ios(&self) -> bool {
        self.checkouts_now()
            .is_ok_and(|c| crate::fleet_config::ios_on(&c, self.config_dir.as_deref()))
    }
}

/// One consistent read of the replica: `state` is the fold of the whole log, both frozen at
/// the same instant. The per-tick loops share snapshots through `Host::view` instead of each
/// re-reading and re-folding the whole log.
#[derive(Clone, Default)]
pub(crate) struct View {
    /// The share of the log the loops' dedupe scans read (`dedupe_worthy`'s kinds), in
    /// arrival order, capped at `EVENTS_MAX`. The whole log is in the replica; holding
    /// all of it here is what grew the host without bound (#228).
    pub(crate) events: Vec<Event>,
    pub(crate) state: State,
    /// The ids of the refusals recorded when this view was folded, in the order of their file.
    refused: Vec<String>,
}

/// Rows `view` reads and folds at a time (#1245).
const VIEW_PAGE: usize = if cfg!(test) { 1_000 } else { 10_000 };

/// Whether a view that knew the refusals `before` holds nothing of those `now` has beside them
/// (#3019): none has a row in `replica`, or the hub accepted it. A row marked refused may have
/// been folded before. Any doubt is a no: a list that does not go on from `before`, a failed read.
fn left_out(replica: &Store, before: &[String], now: &[String]) -> bool {
    now.strip_prefix(before).is_some_and(|new| {
        new.iter()
            .all(|id| matches!(replica.standing_of(id), Ok(None | Some(Standing::Accepted))))
    })
}

/// What the instances on this machine say, for the idle-tree proof: the others' states and
/// every one's attributed trees and connected checkouts. A plain `fn` for the same reason `sweep::Prober` is one.
pub(crate) type OthersReader =
    fn(std::path::PathBuf) -> std::pin::Pin<Box<dyn std::future::Future<Output = Others> + Send>>;
pub(crate) type Others = (
    anyhow::Result<Vec<(String, anyhow::Result<crate::state::State>)>>,
    anyhow::Result<crate::sweep::Attribution>,
    anyhow::Result<Vec<std::path::PathBuf>>,
);

pub(crate) type OpenHeads =
    Arc<dyn Fn(&str) -> Result<Vec<crate::worktree::OpenHead>> + Send + Sync>;

/// What this host has said about a hub on another build (#1834): releases update by hand, so
/// the two can differ for days. One line each, not one for every event.
#[derive(Default)]
struct Versions {
    hub_newer: std::sync::atomic::AtomicBool,
    refused: AtomicU64,
}

impl Versions {
    /// An event in this host's log that it cannot read, so only a newer build wrote it.
    fn hub_is_newer(&self) {
        if !self.hub_newer.swap(true, Ordering::Relaxed) {
            let update = match crate::cmdline::homebrew() {
                Some(_) => "brew upgrade agent-fleet",
                None => "agent-fleet self-update",
            };
            eprintln!(
                "agent-fleet host: the hub is newer than this build can read: upgrade this host \
                 ({update}). Events it cannot read are skipped."
            );
        }
    }

    /// Whether the hub's 400 says it cannot read the event; then it is said here, not per event.
    fn host_is_newer(&self, why: &str) -> bool {
        if !unreadable(why) {
            return false;
        }
        let n = self.refused.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 {
            eprintln!(
                "agent-fleet host: this host is newer than the hub: upgrade the hub. It refuses \
                 the events it cannot read ({why})"
            );
        } else if n.is_power_of_two() {
            eprintln!("agent-fleet host: the hub has refused {n} events it cannot read");
        }
        true
    }
}

/// The hub's words (`event::parse_strict`) for an event a newer build wrote.
fn unreadable(why: &str) -> bool {
    ["unknown variant", "unknown field", "unknown envelope field"]
        .iter()
        .any(|w| why.starts_with(w))
        || why.contains("is not supported (this hub speaks")
}

/// A taken chat's adoption that the hub refuses, by this host's view or by its own word.
pub(crate) struct RefusedAdoption {
    pub(crate) chat: crate::mux::taken::Chat,
    pub(crate) why: String,
    pub(crate) by_hub: bool,
    pub(crate) at: DateTime<Utc>,
}

/// A record of a detached job: its leader's pid and start, and the agent it names.
type DetachedKey = (u32, DateTime<Utc>, String);

pub(crate) struct Host {
    pub(crate) cfg: Config,
    pub(crate) client: Client,
    pub(crate) replica: Mutex<Store>,
    /// `view()`'s latest snapshot; swapped only when the log grew.
    view: Mutex<Arc<View>>,
    /// The retires this process runs now, by `<host>:<path>` and attempt: one not here is
    /// nobody's (`LiveRetire`).
    retiring_live: Mutex<HashSet<(String, DateTime<Utc>)>>,
    /// The step of a coordinator's move that runs (#2227).
    moving: seat_move::Moving,
    /// A look for the note of the coordinator's session is under way.
    noting: std::sync::atomic::AtomicBool,
    /// Blockers whose job's end is being asked about, so that none is resolved twice.
    asking_jobs: Mutex<HashSet<String>>,
    /// When the last worktree scan that every repository answered began, set once that scan's
    /// `worktree.state` and `worktree.gone` events are published: `host.health` sends it, so
    /// a reader finds a tree missing from the fold gone (#801).
    scanned_at: Mutex<Option<DateTime<Utc>>>,
    /// What is in each herdr pane. `PaneStore` hands out one ordered write permit at a time:
    /// a report is applied whole before the next one moves a pane (#535).
    panes: PaneStore,
    refused_adoptions: Mutex<BTreeMap<String, RefusedAdoption>>,
    /// When each `proc.detached` of this host came in live, by this host's clock (#3083).
    detached_seen: Mutex<HashMap<DetachedKey, DateTime<Utc>>>,
    /// Agent id → the herdr session it last ran (`sessions.json` in the data dir), so a pane
    /// herdr restores unnamed on that session is the agent again (#404).
    sessions: Mutex<BTreeMap<String, Session>>,
    next_epoch: AtomicU64,
    /// Sequences herdr reports. Every row of one inventory carries its sequence; a detection
    /// applied after it carries a newer one, so the older list cannot remove it.
    next_report: AtomicU64,
    /// Whether this host has listed its panes: before that, a pane it does not know may be there.
    inventoried: std::sync::atomic::AtomicBool,
    /// The last `agent.list` a reader of the fleet's panes took, and when it was asked (#725).
    listed: Mutex<Option<(Instant, Value)>>,
    /// Agents that left their pane since the delivery loop's last pass.
    incarnations: Mutex<Incarnations>,
    /// Reads a filesystem's free space (#577): `real_fs`; a test's never short.
    pub(crate) fs: crate::sweep::FsReader,
    /// Finds who has a tree open: `real_probe`; a test's ignores unreadable processes (#1121).
    pub(crate) probe: crate::sweep::Prober,
    /// What a dead tree's retire asks instead of `real_probe`: set by a test only (#2875).
    pub(crate) dead_probe: std::sync::OnceLock<crate::sweep::Prober>,
    /// The looks at docker of the cleanup's pass (#2882).
    pub(crate) containers: crate::retire::containers::Looks,
    /// Reads the other instances on this machine, for the idle-tree proof; a test has none.
    pub(crate) others: OthersReader,
    /// The uploaded files not here yet (`files::Fetch`).
    fetches: Mutex<HashMap<String, files::Fetch>>,
    /// The events the hub has and this host's log holds as refused, by id.
    looks: Mutex<BTreeMap<String, late::Look>>,
    /// The letters that came back late and ring for nothing.
    late_muted: Mutex<BTreeSet<String>>,
    /// Wakes the delivery loop.
    pub(crate) wake: Notify,
    /// The restarts this host runs (`restart.rs`).
    pub(crate) restarts: Mutex<restart::Runs>,
    /// The forced handovers refused and said, so each reason is said once (#2506).
    force_said: Mutex<HashSet<(String, &'static str)>>,
    /// The agents a program was started for since the start records were last looked at.
    programs_started: Mutex<std::collections::BTreeSet<String>>,
    /// The agents whose guard the last scan did not find.
    guards_gone: Mutex<std::collections::BTreeSet<String>>,
    proofs: starts::Proofs,
    /// Guarded work a restart does not stop (a detached gate being followed, #1412).
    parked: Mutex<std::collections::BTreeSet<String>>,
    /// What each pane up for the task.ended retire showed, and since when (#1390).
    pub(crate) quiet: Mutex<crate::quiet::Quiet>,
    /// What was seen of a person at the window of each agent at a prompt (#2891).
    pub(crate) keys: Mutex<crate::quiet::Keys>,
    /// Lists a repository's open PRs for a rule's retire (#1444): `worktree::open_heads`; a
    /// test's says none.
    pub(crate) open_heads: Mutex<OpenHeads>,
    /// Lists the merged PRs of a branch (#2797): `retire::merged_prs`; a test's says none.
    pub(crate) merged_prs: Mutex<Arc<crate::retire::MergedPrs>>,
    /// Per task.ended candidate: when its PRs were last looked up, and whether one kept it.
    pub(crate) pr_looked: Mutex<BTreeMap<String, (DateTime<Utc>, bool)>>,
    /// The lookup a pass left running (#2830): a later pass takes its answer.
    pub(crate) pr_asking: Mutex<Option<crate::quiet::PrAsking>>,
    /// The handoffs a pass has finished, or tried to, since this process began: each once.
    pub(crate) handoffs_tried: Mutex<HashSet<String>>,
    /// Held to type a doorbell, and by a restart to look at a resting agent and send `/exit`.
    typing: tokio::sync::Mutex<()>,
    /// The panes whose agent is being briefed (`typing`).
    briefed: Mutex<std::collections::BTreeSet<String>>,
    /// The lock file of `typing` failed, and that was said.
    typing_file_said: std::sync::atomic::AtomicBool,
    /// Fires after an `agent.state` is recorded.
    seen: Notify,
    started: Instant,
    n: Counters,
    /// The run mode (serving, draining for a replaced binary, exiting) with the work in flight
    /// behind its one lock, so a mode change and a guard's registration cannot slip apart.
    run: Mutex<crate::run_mode::Run>,
    /// The `run_mode::update_lock`s held now (`sync_gate_holds`).
    gate_holds: tokio::sync::Mutex<BTreeMap<PathBuf, crate::lock::Held>>,
    /// The commit the due self-update is for (`update_target`).
    pub(crate) update_target: Mutex<Option<String>>,
    /// The rotation attempt whose dead-child incarnation wait was already logged.
    rotation_wait_logged: Mutex<Option<u32>>,
    /// When a `host.health` last went out or a health pass last finished (its report written,
    /// spooled or refused: a restart repairs no refusal). `health_watchdog` reads it for the
    /// whole life of the process (#1064, #1245); `health_step` is what it names.
    health_at: Mutex<Option<tokio::time::Instant>>,
    health_step: Mutex<&'static str>,
    /// Since when the hub's event stream is followed; `None` while it is not. A hub cannot be
    /// stopped, restored or changed for another without ending it (`disk::Listed`).
    stream: Mutex<Option<Instant>>,
    /// The server that last listed the agent of each pane: the only one whose close of that
    /// pane counts (#2215).
    pane_servers: Mutex<HashMap<String, crate::mux::ServerId>>,
    /// The server each pane's agent was last seen running under (`ran.rs`).
    ran: Mutex<ran::Ran>,
    /// The battery as `battery::watch_loop` last read it (#2472).
    pub(crate) power: Mutex<Option<crate::platform::Power>>,
    /// What the sweep and the machine watch know of each other's word on a full disk (#3161).
    pub(crate) freeing: Mutex<Freeing>,
    /// Held over each read and write of `mux-up.json` (`comeback.rs`).
    comeback_file: Mutex<()>,
    /// Set while one look of the return is at work.
    comeback_busy: std::sync::atomic::AtomicBool,
    /// Held while a try to start a coordinator where there is none runs (#3163).
    vacancy_try: Arc<tokio::sync::Mutex<()>>,
    /// One look at that card at a time: a pass and the end of a try each take one.
    vacancy_said: tokio::sync::Mutex<()>,
    /// When the list's open entries were last looked at.
    comeback_looked: Mutex<Option<chrono::DateTime<chrono::Utc>>>,
    /// The ids of the blockers the log resolved: the list of those to come back drops them.
    resolved: Mutex<HashSet<String>>,
    /// When this host started: a start of a return begun before is looked at anew.
    up_since: chrono::DateTime<chrono::Utc>,
    /// Test: how often the panes are re-read, when not `presence`'s own interval.
    #[cfg(test)]
    pub(crate) slow_reread: Mutex<Option<Duration>>,
    /// A test keeps a new coordinator from having been up long enough: how many looks saw it.
    #[cfg(test)]
    pub(crate) stay_held: Mutex<Option<usize>>,
    /// The time of a try to start a coordinator does not run: how many looks at the record it saw.
    /// `None` lets it run, which only a test about the limit does.
    #[cfg(test)]
    pub(crate) try_held: Mutex<Option<usize>>,
    /// Events folded into the view so far (#1245): the start's fold watchdog reads it, so a
    /// long fold that moves is never taken for a hang.
    folded: std::sync::atomic::AtomicU64,
    /// How long this start took, by its parts (#3019).
    pub(crate) start: crate::host_start::Start,
    versions: Versions,
    /// Failed spawn answers this process owes, keyed by request: the retry state every reject
    /// writer checks before publishing again.
    pub(crate) rejects: Mutex<crate::rejects::Rejects>,
    /// What told the session of an agent being replaced apart, before its replacement started
    /// (`ended::in_the_way`), by its id.
    pub(crate) noted: Mutex<HashMap<String, crate::ended::Held>>,
    /// Handoffs whose old pane was left up, and when each was last tried (`spawn.rs`).
    pub(crate) kept_panes: Mutex<HashMap<String, Option<Instant>>>,
    /// Requests whose failure notices this process already sent, so an answer retry does not
    /// ring the requester or lead again.
    pub(crate) reject_rings: Mutex<HashSet<String>>,
    /// Spawns whose adoption answer the hub refused for good: never offered again (#755).
    pub(crate) adopt_refused: Mutex<HashSet<String>>,
    /// Since when each adoption waits for a retire of its tree to end, so that wait ends too.
    pub(crate) adopt_waits: Mutex<HashMap<String, DateTime<Utc>>>,
    /// Spawns wait for tmux's unit to have its server, and that has been said.
    pub(crate) awaits_server: std::sync::atomic::AtomicBool,
}

/// While held, the drain does not wait for the guarded work named `what`.
pub(crate) struct Parked<'a> {
    parked: &'a Mutex<std::collections::BTreeSet<String>>,
    what: String,
}

impl Drop for Parked<'_> {
    fn drop(&mut self) {
        self.parked.lock().unwrap().remove(&self.what);
    }
}

/// Held while the host does work a restart would cut short.
pub(crate) struct Busy<'a> {
    run: &'a Mutex<crate::run_mode::Run>,
    id: u64,
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.run.lock().unwrap().unguard(self.id);
    }
}

/// Since start; reported in `host.health`.
#[derive(Default)]
struct Counters {
    rings: AtomicU64,
    ring_failures: AtomicU64,
    herdr_errors: AtomicU64,
    write_failures: AtomicU64,
    spooled: AtomicU64,
    /// What the three failure counts stand for (`failures`).
    recent: Mutex<Vec<HostError>>,
}

fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

/// What `HostStats.recent` says of a failed `pane.process_info`.
const PROCESSES_UNREAD: &str = "herdr did not list the processes of this pane.";

/// How often the host reads the locks it watches.
/// How long one `agent.list` answers the readers of the fleet's panes (`agent_list`): the
/// stuck, watch and delivery loops ask on their own timers, within one tick of each other. Zero
/// under test, so a test sees every change; the cache test passes its own.
const LIST_TTL: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 1_000 });
const LOCKS_EVERY: Duration = Duration::from_secs(5);

/// How long an orphan stays proven before the host stops it itself (`reap_orphans`).
const REAP_AFTER: chrono::Duration = chrono::Duration::minutes(10);

/// The orphans `reap_orphans` may stop: proved by this scan and offered by doctor, recorded
/// as the same process attempt (`seen`: its start and when it was first proven) and proven for
/// `REAP_AFTER`, no live keep (`kept`), not a zombie, and never what `kill::never_killable`
/// refuses.
fn reap_targets(
    proved: &HashMap<u32, String>,
    procs: &scan::Procs,
    table: &crate::kill::Table,
    now: DateTime<Utc>,
    offered: &dyn Fn(u32) -> bool,
    seen: &dyn Fn(u32) -> Option<(DateTime<Utc>, DateTime<Utc>)>,
    kept: &dyn Fn(u32) -> bool,
) -> Vec<scan::Leftover> {
    let mut pids: Vec<u32> = proved.keys().copied().collect();
    pids.sort_unstable();
    pids.into_iter()
        .filter(|&pid| offered(pid) && !kept(pid))
        .filter(|&pid| {
            let started = procs.0.get(&pid).and_then(|p| p.started);
            seen(pid).is_some_and(|(s, since)| Some(s) == started && now - since >= REAP_AFTER)
        })
        .filter(|&pid| crate::kill::never_killable(table, pid).is_none())
        .filter_map(|pid| {
            let p = procs.0.get(&pid).filter(|p| !p.zombie)?;
            Some(scan::Leftover {
                pid,
                started: p.started,
                command: p.args.clone().unwrap_or_else(|| p.name.clone()),
            })
        })
        .collect()
}

/// The agents of this host and session in whose scratch under `base` one of the `deleted` paths
/// lies, where that folder itself no longer exists and the agent is over at `now`: `Life` is
/// `Retired` or `Gone` (an agent only away for a moment is `Down`), and none is live under the
/// name or the one it was renamed to (#711). A folder that cannot be looked up proves nothing.
fn gone_scratch_owners(
    state: &State,
    fleet: &scan::Fleet<'_>,
    base: &str,
    deleted: impl Iterator<Item = String>,
    now: DateTime<Utc>,
) -> std::collections::BTreeSet<String> {
    let host = crate::agent_id::agent_host(&fleet.prefix);
    deleted
        .filter_map(|path| {
            let mut parts = path.strip_prefix(base)?.strip_prefix('/')?.split('/');
            let (session, name) = (parts.next()?, parts.next()?);
            let folder = Path::new(base).join(session).join(name);
            matches!(folder.try_exists(), Ok(false))
                .then(|| Some(format!("agent:{}/{session}/{name}", host?)))?
        })
        .filter(|a| a.starts_with(&fleet.prefix))
        .filter(|a| {
            let named = state.renamed.get(a).unwrap_or(a);
            !fleet.live.contains(a)
                && !fleet.live.contains(named)
                && matches!(
                    state.life(named, now),
                    crate::presence::Life::Retired | crate::presence::Life::Gone { .. }
                )
        })
        .collect()
}

/// `retire::stop_scratch` under the keeps as they are at each signal, its line logged.
async fn stop_scratch(view: Arc<View>, host: String, them: Vec<scan::Leftover>) {
    let protect = |table: &scan::Procs, pid: u32| {
        scan::keep_covers_for_automation(&view.state, table, &host, pid, Utc::now())
    };
    if let Some(line) = crate::retire::stop_scratch(&them, &protect).await {
        eprintln!("agent-fleet host: stopped {line}");
    }
}

/// A hold or queue seat on the wire, pinned to its process attempt.
fn hold_wire(host: &str, resource: &str, h: &scan::Seat) -> ResourceHold {
    ResourceHold {
        agent: None,
        host: host.to_string(),
        resource: resource.to_string(),
        pid: h.pid(),
        started: h.started(),
        cwd: h
            .cwd()
            .map(str::to_string)
            .or_else(|| scan::cwd_of(h.pid())),
        scope: h.scope().map(|s| said_scope(resource, s)),
        since: h.since(),
    }
}

/// A seat's scope as the log gets it (#2663). The heavy queue's is a command line, cut to what may
/// be shown; another lock's is its runner's own label, which `held`, an eta and the board read.
fn said_scope(resource: &str, scope: &str) -> String {
    if resource == crate::heavy::HEAVY {
        crate::short_cmd::ShortCmd::of(scope).to_string()
    } else {
        scope.to_string()
    }
}

/// The wire form of one `lock_changes` move. A release names its seat, and
/// `lock_changes` re-announces a pid's surviving seats right behind it.
pub(crate) fn lock_change_event(host: &str, resource: &str, c: &scan::LockChange<'_>) -> Known {
    match c {
        scan::LockChange::ReleasedAll => Known::ResourceReleased(ResourceReleased {
            host: host.to_string(),
            resource: resource.to_string(),
            pid: None,
            started: None,
            since: None,
        }),
        scan::LockChange::Released(s) => Known::ResourceReleased(ResourceReleased {
            host: host.to_string(),
            resource: resource.to_string(),
            pid: Some(s.pid()),
            started: s.started(),
            since: Some(s.since()),
        }),
        scan::LockChange::Taken(h) => Known::ResourceTaken(hold_wire(host, resource, h)),
        scan::LockChange::Waiting(h) => Known::ResourceWaiting(hold_wire(host, resource, h)),
    }
}

/// `agent.unmanaged` on the wire, set or clear, pinned to the process attempt.
fn unmanaged_wire(
    host: &str,
    pid: u32,
    program: Option<String>,
    cwd: Option<String>,
    since: Option<DateTime<Utc>>,
    started: Option<DateTime<Utc>>,
) -> AgentUnmanaged {
    AgentUnmanaged {
        host: host.to_string(),
        pid,
        program,
        cwd,
        since,
        started,
    }
}

/// How often the host samples agents' processes and the worktrees.
pub(crate) const SCAN_EVERY: Duration = scan::EVERY;
/// How often the limits are looked at, and how often they are set anew though nothing changed.
const LIMITS_EVERY: Duration = Duration::from_secs(2);
const LIMITS_AGAIN: Duration = Duration::from_secs(30);

/// An agent up here whose tree is gone from disk (#1544).
struct Vanished {
    agent: String,
    path: String,
    repo: String,
    issue: Option<u64>,
}

/// The scanned trees of `host` that are gone from disk under an agent that is up, and that no
/// retire of that agent or of the tree explains.
fn vanished_trees(s: &State, host: &str) -> Vec<Vanished> {
    let assigned = s.assigned_worktrees(host);
    let mut out = Vec::new();
    for (key, w) in &s.worktrees {
        let w = &w.state;
        if w.host != host
            || w.path == w.repo
            || s.retiring.contains_key(key)
            || !matches!(Path::new(&w.path).join(".git").try_exists(), Ok(false))
        {
            continue;
        }
        for (agent, tree) in &assigned {
            let here = tree.as_deref().is_some_and(|t| scan::inside(t, &w.path));
            let retired = s
                .retires
                .values()
                .any(|r| r.request.agent == *agent && (r.open() || r.removed()));
            if !here || retired || !s.agents.contains_key(agent) {
                continue;
            }
            let spawn = crate::state::find_spawn(s, agent);
            out.push(Vanished {
                agent: agent.clone(),
                path: w.path.clone(),
                repo: spawn.map_or_else(
                    || crate::fleet_config::slug_of(Path::new(&w.repo)).unwrap_or_default(),
                    |sp| sp.request.repo.clone(),
                ),
                issue: spawn.and_then(|sp| sp.request.issue),
            });
        }
    }
    out
}

/// How often the trees of the agents up here are looked for, so a lead hears of a vanished
/// one at once rather than at the next scan (#1544).
const VANISHED_EVERY: Duration = Duration::from_secs(15);

fn backoff(d: Duration) -> Duration {
    (d * 2).min(Duration::from_secs(60))
}

/// `name` is a runnable file on PATH.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// The UDIDs still usable by a device/test tool: anything `devicectl` sees connected plus
/// every booted simulator. `None` when the toolchain cannot answer — a list that may be
/// incomplete proves no device gone, so the whole stray pass skips rather than guesses.
async fn live_devices() -> Option<HashSet<String>> {
    if !crate::platform::FACTS.apple_devices {
        return Some(HashSet::new());
    }
    async fn out_of(args: &[&str]) -> Option<String> {
        let out = tokio::process::Command::new("xcrun")
            .args(args)
            .output()
            .await
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }
    let connected = out_of(&["devicectl", "list", "devices"]).await?;
    let booted = out_of(&["simctl", "list", "devices", "booted"]).await?;
    Some(
        scan::udids(&connected)
            .union(&scan::udids(&booted))
            .cloned()
            .collect(),
    )
}

/// What `Host::scan_worktrees` hands on: the repo list, the ground, the linked trees' names,
/// the repos that did not answer, and herdr's worktree root.
type ScannedTrees = (
    Vec<String>,
    Vec<(String, bool)>,
    BTreeMap<String, Option<String>>,
    HashSet<String>,
    Option<PathBuf>,
);

/// What `Host::dead_trees` hands on: the assigned trees, the agents up, each tree's spawned
/// agents, herdr's root, and the retired, gone, live and unheld trees.
type DeadTrees = (
    Vec<String>,
    HashSet<String>,
    HashMap<String, Vec<String>>,
    Option<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
);

/// How one publish ended, beyond the boolean most writers need.
pub(crate) enum PublishOutcome {
    /// Accepted by the hub or safe in the spool, and appended to the replica.
    Written { spooled: bool },
    /// The hub gave a verdict: retrying the same fact cannot help.
    Refused(String),
    /// Not written for a reason that may repair itself.
    Unwritten(String),
}

/// The trees `treelock::keep` locks, each with its agent: the assigned ones, and every one an
/// owner or a mark names, save a tree an agent made with its own command (#1830), which that
/// agent removes itself.
fn locked_trees(
    assigned: Vec<(String, Option<String>)>,
    all: &[(String, bool)],
    owners: &HashMap<String, Vec<String>>,
) -> Vec<(String, String)> {
    let mut named: Vec<(String, String)> = Vec::new();
    for (path, agents) in owners {
        named.extend(agents.iter().map(|a| (a.clone(), path.clone())));
    }
    for (path, _) in all.iter().filter(|(_, linked)| *linked) {
        named.extend(scan::marked_agent(path).map(|a| (a, path.clone())));
    }
    named.retain(|(_, path)| !crate::born::by_command(path));
    let assigned = assigned
        .into_iter()
        .filter_map(|(agent, t)| Some((agent, scan::real(&t?))));
    assigned.chain(named).collect()
}

/// How often the connected repositories are looked at for cleanup scripts (#1902): a merge is on
/// the board within this.
const CLEANUP_EVERY: Duration = Duration::from_secs(5 * 60);

/// The most bytes of one `why` of `host.health`'s `rotate_refused` (#2791).
const REFUSED_WHY_KEPT: usize = 500;

impl Host {
    pub(crate) fn new(cfg: Config, client: Client, replica: Store) -> Self {
        let sessions = Mutex::new(load_sessions(&cfg.data_dir));
        let restarts = Mutex::new(restart::Runs::load(&cfg.data_dir));
        let ran = Mutex::new(ran::load(&cfg.data_dir));
        let late_muted = Mutex::new(late::read_muted(&replica));
        Self {
            cfg,
            client,
            replica: Mutex::new(replica),
            view: Mutex::default(),
            retiring_live: Mutex::default(),
            moving: Default::default(),
            noting: Default::default(),
            asking_jobs: Mutex::default(),
            scanned_at: Mutex::default(),
            panes: PaneStore::default(),
            refused_adoptions: Mutex::default(),
            detached_seen: Mutex::default(),
            sessions,
            next_epoch: AtomicU64::new(1),
            next_report: AtomicU64::new(1),
            inventoried: Default::default(),
            listed: Mutex::default(),
            incarnations: Default::default(),
            fs: if cfg!(test) {
                crate::sweep::roomy_fs
            } else {
                crate::sweep::real_fs
            },
            probe: if cfg!(test) {
                crate::sweep::holders_only_probe
            } else {
                crate::sweep::real_probe
            },
            dead_probe: Default::default(),
            containers: Default::default(),
            others: if cfg!(test) {
                |_| Box::pin(async { (Ok(Vec::new()), Ok(Default::default()), Ok(Vec::new())) })
            } else {
                |dir| {
                    Box::pin(async move {
                        let own = crate::scan::real(&dir.to_string_lossy());
                        let others = crate::cli::ctx::other_instances(Some(own)).await;
                        // The host's own instance is among the listed ones.
                        let connected = crate::connected::list("default");
                        (others, crate::cli::ctx::attributions(&dir), connected)
                    })
                }
            },
            fetches: Default::default(),
            looks: Mutex::default(),
            late_muted,
            wake: Notify::new(),
            restarts,
            force_said: Default::default(),
            power: Mutex::default(),
            freeing: Mutex::default(),
            programs_started: Mutex::default(),
            guards_gone: Mutex::default(),
            proofs: Default::default(),
            parked: Mutex::default(),
            typing: Default::default(),
            briefed: Default::default(),
            typing_file_said: Default::default(),
            quiet: Default::default(),
            keys: Default::default(),
            open_heads: Mutex::new(Arc::new(if cfg!(test) {
                |_: &str| Ok(Vec::new())
            } else {
                crate::worktree::open_heads
            })),
            merged_prs: Mutex::new(if cfg!(test) {
                Arc::new(|_: &str, _: &str| Ok(Vec::new()))
            } else {
                Arc::new(crate::retire::merged_prs)
            }),
            pr_looked: Default::default(),
            pr_asking: Default::default(),
            handoffs_tried: Default::default(),
            seen: Notify::new(),
            started: Instant::now(),
            n: Counters::default(),
            run: Mutex::default(),
            gate_holds: Default::default(),
            update_target: Mutex::default(),
            rotation_wait_logged: Mutex::default(),
            health_at: Mutex::default(),
            health_step: Mutex::new("waiting for its first tick"),
            stream: Mutex::new(None),
            pane_servers: Mutex::default(),
            ran,
            comeback_file: Mutex::default(),
            comeback_busy: Default::default(),
            vacancy_try: Default::default(),
            vacancy_said: Default::default(),
            comeback_looked: Default::default(),
            resolved: Mutex::default(),
            up_since: chrono::Utc::now(),
            #[cfg(test)]
            slow_reread: Mutex::default(),
            #[cfg(test)]
            stay_held: Mutex::default(),
            #[cfg(test)]
            try_held: Mutex::new(Some(0)),
            folded: Default::default(),
            start: crate::host_start::Start::default(),
            versions: Default::default(),
            rejects: Mutex::default(),
            noted: Mutex::default(),
            kept_panes: Mutex::default(),
            reject_rings: Mutex::default(),
            adopt_refused: Mutex::default(),
            adopt_waits: Mutex::default(),
            awaits_server: Default::default(),
        }
    }

    /// A guard for work a restart would cut short (`what` names it), or `None` once the host
    /// left `Serving`: the mode check and the registration are one locked write, so the work
    /// either holds the guard the drain waits for or never starts.
    pub(crate) fn busy_guard(&self, what: impl Into<String>) -> Option<Busy<'_>> {
        let mut run = self.run.lock().unwrap();
        let id = run.guard(what.into())?;
        Some(Busy { run: &self.run, id })
    }

    /// `busy_guard` for a doorbell (`run_mode::Run::guard_ring`).
    pub(crate) fn ring_guard(&self, what: impl Into<String>) -> Option<Busy<'_>> {
        let now = tokio::time::Instant::now();
        let id = self.run.lock().unwrap().guard_ring(what.into(), now)?;
        Some(Busy { run: &self.run, id })
    }

    /// The commit the due self-update is for, when it names one.
    pub(crate) fn update_target(&self) -> Option<String> {
        self.update_target.lock().unwrap().clone()
    }

    /// Marks the guarded work `what` as one a restart does not stop.
    pub(crate) fn park(&self, what: String) -> Parked<'_> {
        self.parked.lock().unwrap().insert(what.clone());
        Parked {
            parked: &self.parked,
            what,
        }
    }

    /// What is in flight that a restart would cut short.
    pub(crate) fn unparked_work(&self) -> Vec<String> {
        let parked = self.parked.lock().unwrap().clone();
        let mut work = self.busy_work();
        work.retain(|w| !parked.contains(w));
        work
    }

    /// Moves who goes first, a due update or a new merge gate (`run_mode::MergeOrder`), and the
    /// gate locks with it.
    pub(crate) async fn order(&self, event: crate::run_mode::OrderEvent) {
        self.run.lock().unwrap().order(event);
        self.sync_gate_holds().await;
    }

    /// Holds each connected checkout's `run_mode::update_lock` while a due update goes first, and
    /// lets all go once it no longer does, its bound included.
    pub(crate) async fn sync_gate_holds(&self) {
        let mut held = self.gate_holds.lock().await;
        if !self.holds_merges() {
            held.clear();
            return;
        }
        for checkout in self.cfg.checkouts_now().unwrap_or_default().into_values() {
            let Ok(lock) = crate::run_mode::update_lock(&checkout).await else {
                continue;
            };
            if held.contains_key(&lock) {
                continue;
            }
            // A waiting gate's probe is momentary. One not taken now is tried again.
            let wait = Duration::from_secs(1);
            if let Ok(h) = crate::lock::lock_file(&lock, wait, "a self-update").await {
                held.insert(lock, h);
            }
        }
    }

    pub(crate) fn holds_merges(&self) -> bool {
        let now = tokio::time::Instant::now();
        self.run.lock().unwrap().holds_merges(now)
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.run.lock().unwrap().busy()
    }

    /// What is in flight.
    pub(crate) fn busy_work(&self) -> Vec<String> {
        self.run.lock().unwrap().busy_work()
    }

    /// `Replaced` moves `Serving` to `Draining`; a second drain or one after exit is refused.
    pub(crate) fn drain(&self, for_commit: String, deadline: tokio::time::Instant) -> bool {
        self.run
            .lock()
            .unwrap()
            .apply(crate::run_mode::ModeEvent::Replaced {
                at: Utc::now(),
                deadline,
                for_commit,
            })
    }

    /// `drain`, refused (false) while a merge a restart would cut short holds its guard (#1413):
    /// that look and the move are one locked write, so no merge starts between them.
    pub(crate) fn drain_unless_merging(
        &self,
        for_commit: String,
        deadline: tokio::time::Instant,
    ) -> bool {
        let parked = self.parked.lock().unwrap().clone();
        let mut run = self.run.lock().unwrap();
        let merging =
            |w: &String| w.starts_with(crate::run_mode::MERGE_WORK) && !parked.contains(w);
        if run.busy_work().iter().any(merging) {
            return false;
        }
        run.apply(crate::run_mode::ModeEvent::Replaced {
            at: Utc::now(),
            deadline,
            for_commit,
        });
        true
    }

    /// `BusyEmpty` or `Deadline` closes the drain. The update loop calls this only in `Draining`.
    pub(crate) fn finish_draining(&self) -> bool {
        self.run
            .lock()
            .unwrap()
            .finish_drain(tokio::time::Instant::now())
    }

    /// No new work once serving stops: both `Draining` and `Exiting` count.
    pub(crate) fn is_draining(&self) -> bool {
        !self.run.lock().unwrap().serving()
    }

    /// Record what the self-update timer last saw of `origin/main`; refused once draining.
    pub(crate) fn set_behind(&self, since: Option<chrono::DateTime<chrono::Utc>>) {
        let event = match since {
            Some(at) => crate::run_mode::ModeEvent::Ahead { at },
            None => crate::run_mode::ModeEvent::CaughtUp,
        };
        self.run.lock().unwrap().apply(event);
    }

    pub(crate) fn behind_since(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.run.lock().unwrap().behind_since()
    }

    /// The session (the `agent.up` id) the replica holds for `agent`: what its `agent.down` and
    /// `agent.state` carry, so the fold refuses them for any later session (#455).
    fn session_of(&self, agent: &str) -> Option<String> {
        let view = self.view().ok()?;
        let a = view.state.agents.get(agent)?;
        (!a.session.is_empty()).then(|| a.session.clone())
    }

    /// The current session of the root coordinator when that coordinator is on this host. A
    /// machine's rotation file must never be completed or reset by the coordinator of another.
    fn local_coordinator_session(&self, view: &View) -> Option<String> {
        let coord = view.state.coordinator()?;
        let agent = view.state.agents.get(coord)?;
        (agent.host == self.cfg.host).then(|| view.state.session_of(coord))?
    }

    /// Whether this host is caught up with the hub and follows its log now.
    pub(crate) fn following_hub(&self) -> bool {
        self.stream.lock().unwrap().is_some()
    }

    /// A test's hub, there or away.
    #[cfg(test)]
    pub(crate) fn pretend_hub(&self, there: bool) {
        *self.stream.lock().unwrap() = there.then(Instant::now);
    }

    /// The replica as one (events, state) snapshot. The first call folds the whole log; each
    /// later call reads only the rows that arrived since — the loops never scan the table again.
    pub(crate) fn view(&self) -> Result<Arc<View>> {
        let mut cur = self.view.lock().unwrap();
        self.start.begin(|| self.saved_view(&mut cur));
        // Read before they are marked: one that comes in between is new at the next look.
        let refused: Vec<String> = (self.client.verdicts()?.into_iter())
            .map(|v| v.id)
            .collect();
        let anew = || View {
            refused: refused.clone(),
            ..View::default()
        };
        // In pages (#1245): a first fold of a million rows never reads them all before it
        // folds one, so `folded` moves from the first page on, and the replica's lock is
        // free between pages for a `publish`.
        let mut next: Option<View> = None;
        loop {
            let page = {
                let replica = self.replica.lock().unwrap();
                // Under the lock of the read, before each: no refused row is folded, also one
                // that a `publish` puts in after its refusal was written.
                self.mark_refused(&replica)?;
                if next.is_none() && refused != cur.refused {
                    next = Some(if left_out(&replica, &cur.refused, &refused) {
                        View {
                            refused: refused.clone(),
                            ..(**cur).clone()
                        }
                    } else {
                        // A view with nothing in it has nothing to fold again.
                        if cur.state.last.is_some() {
                            self.start.again("an event in the state was refused since");
                        }
                        anew()
                    });
                }
                let last = next.as_ref().unwrap_or(&cur).state.last.clone();
                match replica.after(last.as_deref(), VIEW_PAGE) {
                    Ok(page) => page,
                    // The replica was replaced under this connection: fold its new log from scratch.
                    Err(err) if err.downcast_ref::<UnknownCursor>().is_some() => {
                        next = Some(anew());
                        replica.after(None, VIEW_PAGE)?
                    }
                    Err(err) => return Err(err),
                }
            };
            if page.is_empty() {
                break;
            }
            let full = page.len() == VIEW_PAGE;
            let n = next.get_or_insert_with(|| (**cur).clone());
            for e in page {
                n.state.apply(&e);
                crate::checkpoint::host::note(&e, &mut n.events, |id| {
                    self.resolved.lock().unwrap().insert(id);
                });
                self.folded
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            crate::checkpoint::host::trim(&mut n.events);
            if !full {
                break;
            }
        }
        if let Some(n) = next {
            if n.state.unknown > 0 {
                self.versions.hub_is_newer();
            }
            *cur = Arc::new(n);
        }
        Ok(cur.clone())
    }

    /// The first look of a start goes on from the state this build saved (#3019), as if this host
    /// had folded it itself: the look then drops what was refused since. The error says why there
    /// is none, and the whole log is folded.
    fn saved_view(&self, cur: &mut Arc<View>) -> Result<()> {
        let (state, kept) = crate::checkpoint::host::saved(&self.replica.lock().unwrap())?;
        if state.unknown > 0 {
            self.versions.hub_is_newer();
        }
        self.resolved.lock().unwrap().extend(kept.resolved);
        *cur = Arc::new(View {
            events: kept.events,
            state,
            refused: kept.refused,
        });
        Ok(())
    }

    /// Saves the state for the next start of this build.
    fn save_view(&self) -> Result<()> {
        let view = self.view()?;
        let kept = Kept {
            events: view.events.clone(),
            resolved: self.resolved.lock().unwrap().iter().cloned().collect(),
            refused: view.refused.clone(),
        };
        let (file, seq) = {
            let replica = self.replica.lock().unwrap();
            let last = view.state.last.as_deref().context("an empty log")?;
            let seq = replica.seq_of(last)?.context("the log is another now")?;
            let file = crate::checkpoint::host::file_of(&replica);
            (file.context("a log with no file")?, seq)
        };
        crate::checkpoint::host::keep(&file, seq, view.state.clone(), kept)
    }

    /// Marks what the hub refused in `replica`, and says so once. A CLI on this machine may have
    /// marked a row first, and the change is reported to one of them only (#1225).
    // ponytail: reads every verdict each call; the file only grows on a refusal.
    fn mark_refused(&self, replica: &Store) -> Result<()> {
        for v in self.client.apply_verdicts(replica)? {
            if v.status == 400 && self.versions.host_is_newer(&v.why) {
                continue;
            }
            eprintln!(
                "agent-fleet host: the hub refused {} ({} {}); dropped from this host's state",
                v.id, v.status, v.why
            );
        }
        Ok(())
    }

    fn stats(&self) -> HostStats {
        let (max_rss_kb, cpu_ms) = crate::stats::self_usage();
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        let mut recent = self.n.recent.lock().unwrap().clone();
        // Made for each report, not kept: it is no failure of a call, and ten others must not
        // push it out.
        if let Some(why) = self.cfg.mux.coordinator_away() {
            let text = match why {
                crate::mux::Away::Silent => crate::state::AWAY,
                crate::mux::Away::Refused => crate::state::AWAY_REFUSED,
                crate::mux::Away::Question => crate::state::AWAY_QUESTION,
                crate::mux::Away::NewChat => crate::state::AWAY_NEW_CHAT,
                crate::mux::Away::NewRefused => crate::state::AWAY_NEW_REFUSED,
                crate::mux::Away::Queued => crate::state::AWAY_QUEUED,
                crate::mux::Away::NoCommand => crate::state::AWAY_NO_T3,
            };
            recent.push(crate::event::HostError {
                at: Utc::now(),
                kind: crate::state::AWAY_KIND.into(),
                subject: "coordinator".into(),
                text: text.into(),
                recovered_at: None,
            });
        }
        recent.extend(self.refused_adoption_errors());
        HostStats {
            uptime_s: self.started.elapsed().as_secs(),
            max_rss_kb,
            cpu_ms,
            rings: get(&self.n.rings),
            ring_failures: get(&self.n.ring_failures),
            herdr_errors: get(&self.n.herdr_errors),
            write_failures: get(&self.n.write_failures),
            spooled: get(&self.n.spooled),
            recent,
        }
    }

    pub(crate) fn actor(&self) -> Actor {
        Actor {
            kind: ActorKind::Host,
            id: format!("host:{}", self.cfg.host),
        }
    }

    /// The herdr pane this host runs `agent` in. herdr is addressed by pane, never by the
    /// fleet's short name: herdr may call the pane otherwise (#760), or give that name to another.
    pub(crate) fn pane_of(&self, agent: &str) -> Option<String> {
        let panes = self.panes.read();
        let (pane, _) = panes.agents().find(|(_, l)| l.agent == agent)?;
        Some(pane.clone())
    }

    pub(crate) fn agent_id(&self, name: &str) -> String {
        format!("agent:{}/{}/{}", self.cfg.host, self.cfg.session, name)
    }

    /// Writes to the hub (or the spool) and to the local replica, so this host sees its own
    /// writes even while the hub is down. Copies merge by id, so the later echo is a no-op.
    /// Returns whether the event was written. One that was not stays out of the replica.
    /// `task.assigned` is exclusive: it goes through the sequencer, never the spool.
    pub(crate) async fn publish(&self, e: Envelope<Known>) -> bool {
        matches!(
            self.publish_outcome(e).await,
            PublishOutcome::Written { .. }
        )
    }

    /// `publish`, with a hub verdict told apart from a failure a retry may repair.
    pub(crate) async fn publish_outcome(&self, e: Envelope<Known>) -> PublishOutcome {
        let ty = e.body.type_name();
        let sent = match &e.body {
            Known::TaskAssigned(_) => self
                .client
                .write_exclusive(&e)
                .await
                .map(|duplicate| Sent::Accepted { duplicate }),
            // A handoff request moves the replaced incarnation's one state machine: decide it
            // against the hub now, never spool it into a later state (#640).
            Known::SpawnRequested(r) if r.replaces.is_some() => self
                .client
                .write_exclusive(&e)
                .await
                .map(|duplicate| Sent::Accepted { duplicate }),
            // The other exclusive writes: the host's own `task.state`/`task.unassigned`
            // (its GitHub check, a repo's disconnect) need the sequencer, never the spool.
            // An adoption is written again each pass until it is in the log (#2193), so
            // never spooled.
            Known::TaskUnassigned(_) | Known::TaskState(_) | Known::AgentAdopted(_) => self
                .client
                .write_unspooled(&e)
                .await
                .map(|()| Sent::Accepted { duplicate: false }),
            _ => self.client.write(&e).await,
        };
        let known = matches!(sent, Ok(Sent::Accepted { duplicate: true }));
        let spooled = match sent {
            Ok(Sent::Spooled(why)) => {
                bump(&self.n.spooled);
                eprintln!("agent-fleet host: {ty} spooled ({why})");
                true
            }
            Ok(Sent::Accepted { .. }) => false,
            Err(err) => {
                let refused = err.downcast_ref::<Refused>().is_some();
                // No fault: the operator has just pressed, and each pass asks again.
                if let Some(r) = err.downcast_ref::<Refused>()
                    && r.message.contains(crate::state::BEING_ANSWERED)
                {
                    eprintln!("agent-fleet host: {ty} {}: later: {}", e.id, r.message);
                    return PublishOutcome::Unwritten(r.message.clone());
                }
                // Never `recovered`: a later event of this type is not this one sent again.
                let what = if refused {
                    "The hub refused this event, so it is not in the record."
                } else {
                    "This event could neither be sent to the hub nor kept to send later."
                };
                self.failed(Counted::Write, ty, what);
                let text = format!("{err:#}");
                let newer = err
                    .downcast_ref::<Refused>()
                    .is_some_and(|r| self.versions.host_is_newer(&r.message));
                if !newer {
                    // A refused direct write is in no spool and no verdict file: this line is
                    // all there is of its reason.
                    let why = match err.downcast_ref::<Refused>() {
                        Some(r) => format!(
                            "the hub refused it ({}): {}",
                            r.status,
                            crate::cmdline::without_quoted(&r.message)
                        ),
                        None => format!(
                            "neither sent nor spooled: {}",
                            crate::cmdline::without_quoted(&text)
                        ),
                    };
                    eprintln!("agent-fleet host: {ty} {} NOT written: {why}", e.id);
                }
                return if refused {
                    PublishOutcome::Refused(text)
                } else {
                    PublishOutcome::Unwritten(text)
                };
            }
        };
        let e = e.into_event();
        let appended = {
            let replica = self.replica.lock().unwrap();
            if spooled {
                replica.append_local(&e)
            } else {
                replica.append(&e)
            }
        };
        if let Err(err) = appended {
            eprintln!("agent-fleet host: replica append: {err}");
        }
        if known {
            self.look_for(&e);
        }
        PublishOutcome::Written { spooled }
    }

    /// herdr's `agent.list`, and when it was asked: the last answer if it is under `ttl` old,
    /// else a new call. Presence's inventory never reads it: it decides absence and asks itself.
    async fn agent_list(&self, ttl: Duration) -> Result<(Instant, Value)> {
        if let Some((at, v)) = &*self.listed.lock().unwrap()
            && at.elapsed() < ttl
        {
            return Ok((*at, v.clone()));
        }
        let asked = Instant::now();
        let list = herdr_call(&self.cfg.mux, "agent.list", json!({})).await?;
        *self.listed.lock().unwrap() = Some((asked, list.clone()));
        Ok((asked, list))
    }

    /// Each herdr pane the fleet knows: its agent and the pane's shell pid. A pane herdr cannot
    /// describe is skipped.
    pub(crate) async fn pane_shells(&self) -> Result<Vec<(String, u32)>> {
        let (asked, list) = self.agent_list(LIST_TTL).await?;
        let Some(agents) = list["agents"].as_array() else {
            bail!("agent.list answered without agents");
        };
        let mut out = Vec::new();
        for a in agents {
            let pane = a["pane_id"].as_str().unwrap_or_default();
            let Some(agent) = self.panes.read().running(pane).map(|l| l.agent.clone()) else {
                continue;
            };
            // A session changes inside a running agent (`/clear`): keep the latest.
            self.note_session(&agent, pane, a, asked);
            if self.owes_up(&agent) {
                self.born_again(pane, a).await;
            }
            if !self.cfg.mux.has_processes(pane) {
                continue;
            }
            let target = json!({ "pane_id": pane });
            let info = match herdr_call(&self.cfg.mux, "pane.process_info", target).await {
                Ok(info) => {
                    self.answered(&self.subject_of(pane), PROCESSES_UNREAD);
                    info
                }
                Err(err) => {
                    self.failed(Counted::Herdr, self.subject_of(pane), PROCESSES_UNREAD);
                    eprintln!("agent-fleet host: watch: processes of {pane}: {err:#}");
                    continue;
                }
            };
            if let Some(shell) = info["process_info"]["shell_pid"].as_u64() {
                out.push((agent, shell as u32));
            }
        }
        Ok(out)
    }

    pub(crate) fn presence(&self, body: Known) -> Envelope<Known> {
        Envelope::new(self.actor(), self.cfg.session.clone(), body)
    }

    fn current(&self, pane: &str, epoch: u64) -> bool {
        self.panes
            .read()
            .running(pane)
            .is_some_and(|l| l.epoch == epoch)
    }

    /// A refused retire, told to the closed agent's lead (its role's, else its spawn's `lead`, else whoever
    /// spawned it, else the root coordinator): the changes it found and the command that decides
    /// are in `text`, so the lead can act on the message alone.
    async fn tell_lead(&self, agent: &str, repo: &str, issue: Option<u64>, text: &str) {
        let lead = self
            .view()
            .ok()
            .and_then(|v| crate::state::lead_of_agent(&v.state, agent));
        let reference = match issue {
            Some(n) => format!("{repo}#{n}"),
            None => repo.to_string(),
        };
        let m = Known::MsgSent(crate::event::MsgSent {
            to: lead.unwrap_or_else(|| crate::event::COORDINATOR.into()),
            kind: "BLOCKED".into(),
            reference,
            text: text.into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        if !self
            .publish(Envelope::new(
                self.actor(),
                crate::state::task_project(repo),
                m,
            ))
            .await
        {
            eprintln!("agent-fleet host: the lead was not told about {agent}");
        }
    }

    /// One tell from the host (#424): `to` is an agent id or the coordinator.
    pub(crate) async fn tell_ref(
        &self,
        to: String,
        kind: &str,
        reference: &str,
        text: String,
    ) -> bool {
        let m = Known::MsgSent(crate::event::MsgSent {
            to,
            kind: kind.into(),
            reference: reference.into(),
            text,
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let sent = self.publish(self.presence(m)).await;
        if !sent {
            eprintln!("agent-fleet host: the {reference} {kind} tell was not sent");
        }
        sent
    }

    /// The volume whose free space `host.health` reports: the worktrees' own, else the data dir's.
    pub(crate) fn worktree_volume(&self) -> PathBuf {
        crate::scan::herdr_worktrees()
            .and_then(|p| p.ancestors().find(|a| a.exists()).map(Path::to_path_buf))
            .unwrap_or_else(|| self.cfg.data_dir.clone())
    }

    /// This machine's numbers for `host.health`.
    fn machine(&self) -> crate::event::MachineStats {
        let power = *self.power.lock().unwrap_or_else(|e| e.into_inner());
        crate::event::MachineStats {
            power: power.map(|p| crate::event::PowerStats {
                on_battery: p.on_battery,
                percent: p.percent,
            }),
            ..crate::stats::machine_usage()
        }
    }

    /// The first `host.health`, sent as its own task beside the loops (#1245): one `statvfs` and the
    /// load, nothing the health loop samples (no disk breakdown, no checkouts, no stats). Under
    /// load that sampling took over 5 min, the watchdog stopped the host, and every restart
    /// began the sampling, and the replica's fold, again. It says nothing of the repositories, so
    /// the fold keeps the ones reported before (#1332). Returns whether it was written.
    async fn first_health(&self) -> bool {
        let s = match rustix::fs::statvfs(self.worktree_volume()) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("agent-fleet host: first host.health: statvfs: {err}");
                return false;
            }
        };
        let agents = self.panes.read().agents().count() as u32;
        let sent = self
            .publish(self.presence(Known::HostHealth(Box::new(HostHealth {
                host: self.cfg.host.clone(),
                disk_free: s.f_bavail * s.f_frsize,
                disk_total: s.f_blocks * s.f_frsize,
                agents,
                machine: Some(self.machine()),
                disk: None,
                repos: Vec::new(),
                numbers_apart: None,
                held: None,
                claude_untrusted: None,
                stats: None,
                commit: crate::cmdline::COMMIT.map(str::to_string),
                behind_since: None,
                // Free to read, and the hub replaces the whole record: without it `rename`
                // is refused until the first full report.
                renames: Some(self.cfg.mux.renames()),
                // This build folds a succession (#1356).
                succeeds: Some(true),
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: crate::cmdline::homebrew().map(|_| true),
                with_cleanup: None,
                rotate_refused: None,
                programs: Some(programs()),
            }))))
            .await;
        if sent {
            self.health_written();
        }
        sent
    }

    fn health_written(&self) {
        *self.health_at.lock().unwrap() = Some(tokio::time::Instant::now());
    }

    /// #2791: the leads here that are due and are not asked, for the full `host.health`. None:
    /// not looked, as this machine's state, fleet.toml or checkouts cannot be read.
    async fn rotate_refused(self: &Arc<Self>) -> Option<Vec<RotateRefused>> {
        let host = self.clone();
        // Off the runtime: it reads the checkout of every lead that is due.
        let look = tokio::task::spawn_blocking(move || {
            let machine = host.cfg.config_dir.as_deref()?;
            let view = host.view().ok()?;
            let refused = crate::rotate::refused_rotations(
                &view.state,
                &host.cfg.host,
                &host.cfg.data_dir,
                machine,
                Utc::now(),
            )?;
            let cut = |(agent, mut why): (String, String)| {
                if why.len() > REFUSED_WHY_KEPT {
                    why.truncate(why.floor_char_boundary(REFUSED_WHY_KEPT));
                    why.push('…');
                }
                RotateRefused { agent, why }
            };
            Some(refused.into_iter().map(cut).collect())
        });
        look.await.ok().flatten()
    }

    async fn health_loop(self: Arc<Self>) {
        // `first_health` reported at start; the full report once the inventory has had a
        // moment, then every minute.
        let start = tokio::time::Instant::now() + Duration::from_secs(5);
        let every = crate::stats::health_every();
        let mut tick = tokio::time::interval_at(start, every);
        let worktree_volume = self.worktree_volume();
        let mut disk: Option<(u64, u64, DateTime<Utc>)> = None;
        let breakdown = Arc::new(Mutex::new(None::<(DateTime<Utc>, Vec<DiskEntry>)>));
        let sizes = Arc::new(Mutex::new(Sizes::new()));
        // One breakdown at a time; a panicked task is collected as the job's `Err` and the
        // job goes `Idle` — never a flag stuck running (the bug the `Job` replaced).
        let mut dust: Job<()> = Job::default();
        // What `repo_scripts` last found; none until the first look ends.
        let cleanup = Arc::new(Mutex::new(None::<Vec<String>>));
        let failed = Arc::new(Mutex::new(crate::repo_scripts::FailedFetches::new()));
        let mut look: Job<()> = Job::default();
        let mut listed: Option<Listed> = None;
        let mut files_pruned: Option<Instant> = None;
        loop {
            *self.health_step.lock().unwrap() = "waiting for its tick";
            tokio::select! {
                _ = tick.tick() => {}
                _ = self.moving.report_now.notified() => {}
            }
            self.files_tick(&mut files_pruned).await;
            *self.health_step.lock().unwrap() = "sampling the disk";
            match rustix::fs::statvfs(&worktree_volume) {
                Ok(s) => {
                    disk = Some((s.f_bavail * s.f_frsize, s.f_blocks * s.f_frsize, Utc::now()));
                }
                Err(err) => eprintln!("agent-fleet host: statvfs: {err}"),
            }
            if let Some(res) = dust.take_finished().await
                && let Err(e) = res
            {
                eprintln!("agent-fleet host: disk breakdown task: {e}");
            }
            *self.health_step.lock().unwrap() = "starting the disk breakdown";
            if !dust.running() && dust.last().is_none_or(|t| t.elapsed() >= DUST_EVERY) {
                let cache = breakdown.clone();
                let volume = worktree_volume.clone();
                let checkouts = self
                    .cfg
                    .checkouts_now()
                    .map(|c| c.into_values().collect())
                    .unwrap_or_default();
                let ios = self.cfg.ios();
                let sizes = sizes.clone();
                let host = self.clone();
                dust.start(async move {
                    let cache_agents = host
                        .view()
                        .map(|v| crate::cache::spawn_names(&v.state, &host.cfg.host))
                        .unwrap_or_default();
                    let mut known = std::mem::take(&mut *sizes.lock().unwrap());
                    let entries =
                        dust_breakdown(volume, checkouts, ios, &cache_agents, &mut known).await;
                    *sizes.lock().unwrap() = known;
                    if !entries.is_empty() {
                        *cache.lock().unwrap() = Some((Utc::now(), entries));
                    }
                });
            }
            if let Some(Err(e)) = look.take_finished().await {
                eprintln!("agent-fleet host: cleanup scripts task: {e}");
            }
            if !look.running() && look.last().is_none_or(|t| t.elapsed() >= CLEANUP_EVERY) {
                // Off the loop: it fetches.
                let (found, failed, host) = (cleanup.clone(), failed.clone(), self.clone());
                look.start(async move {
                    let looked = tokio::task::spawn_blocking(move || {
                        let checkouts = host.cfg.checkouts_now().ok()?;
                        let now = std::time::Instant::now();
                        let mut failed = failed.lock().unwrap();
                        Some(crate::repo_scripts::with_cleanup(
                            &checkouts,
                            &mut failed,
                            now,
                        ))
                    });
                    if let Ok(Some(repos)) = looked.await {
                        *found.lock().unwrap() = Some(repos);
                    }
                });
            }
            let Some((disk_free, disk_total, sampled_at)) = disk else {
                continue;
            };
            *self.health_step.lock().unwrap() = "reading panes and checkouts";
            let cached = breakdown.lock().unwrap().clone();
            let agents = self.panes.read().agents().count() as u32;
            let behind_since = self.behind_since();
            let scanned_at = *self.scanned_at.lock().unwrap();
            let checkouts = self.cfg.checkouts_now().ok();
            *self.health_step.lock().unwrap() = "writing host.health";
            let repos: Vec<String> = checkouts.iter().flat_map(|c| c.keys().cloned()).collect();
            // Said where one is apart, or was and no longer is: a hub that knows nothing of
            // the field never gets it from a machine with no such repository (#2141).
            let numbers_apart = crate::forge::numbered_apart(&repos).filter(|apart| {
                !apart.is_empty()
                    || self
                        .view()
                        .is_ok_and(|v| repos.iter().any(|r| v.state.numbers_apart(r)))
            });
            // Unread repositories prove nothing either way: the field stays absent (#489).
            let claude_untrusted = checkouts.as_ref().and_then(|checkouts| {
                directories::BaseDirs::new().map(|b| {
                    crate::lean::claude_untrusted(
                        checkouts,
                        self.cfg.config_dir.as_deref(),
                        b.home_dir(),
                        |v| std::env::var_os(v),
                    )
                })
            });
            let report = Listing {
                measured: cached.as_ref().map(|(ts, _)| *ts),
                stream: *self.stream.lock().unwrap(),
                at: Instant::now(),
            };
            let leaves_out = report.leaves_out(listed);
            // Here and not in the report below: a lock read there is held across an await.
            let rotate_refused = self.rotate_refused().await;
            let health = self.presence(Known::HostHealth(Box::new(HostHealth {
                host: self.cfg.host.clone(),
                disk_free,
                disk_total,
                agents,
                machine: Some(self.machine()),
                disk: Some(DiskReport {
                    sampled_at,
                    breakdown_at: report.measured,
                    breakdown: cached
                        .filter(|_| !leaves_out)
                        .map(|(_, entries)| entries)
                        .unwrap_or_default(),
                }),
                repos,
                numbers_apart,
                held: None,
                claude_untrusted,
                stats: Some(self.stats()),
                commit: crate::cmdline::COMMIT.map(str::to_string),
                behind_since,
                renames: Some(self.cfg.mux.renames()),
                // This build folds a succession (#1356).
                succeeds: Some(true),
                scanned_at,
                heavy_running: self
                    .cfg
                    .heavy_root
                    .as_deref()
                    .and_then(crate::heavy::running_count),
                heavy: heavy_queue(self.cfg.heavy_root.clone()).await,
                homebrew: crate::cmdline::homebrew().map(|_| true),
                with_cleanup: cleanup.lock().unwrap().clone(),
                rotate_refused,
                programs: Some(programs()),
            })));
            let accepted = matches!(
                self.publish_outcome(health).await,
                PublishOutcome::Written { spooled: false }
            );
            listed = report.sent(listed, accepted);
            // `publish` logs a refusal. The loop runs, so the pass counts: only a hang, never a
            // refused write, ends the host (#1246).
            self.health_written();
        }
    }

    /// Every `SCAN_EVERY`: each agent's process tree cost, and every worktree of the repositories
    /// agents work in, sent when it changed.
    async fn scan_loop(self: Arc<Self>, _: crate::since::Settled) {
        // agent → (cpu ms so far, when sampled); CPU % needs two samples.
        let mut prev: HashMap<String, (u64, Instant)> = HashMap::new();
        let mut hogwatch = crate::hog::Watch::default();
        let mut clones = CloneScan::default();
        let mut sweeps = Sweeps::load(&self.cfg.data_dir);
        let mut quotas = Quotas::default();
        let mut rotate_cfg_warned = false;
        let start = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut tick = tokio::time::interval_at(start, SCAN_EVERY);
        let mut qt = tokio::time::interval_at(start, QUOTA_EVERY);
        let mut vt = tokio::time::interval_at(start, VANISHED_EVERY);
        let mut vanished = HashSet::new();
        let mut looked = Default::default();
        loop {
            tokio::select! {
                _ = vt.tick() => {
                    self.note_coordinator();
                    self.watch_trees(&mut vanished).await;
                }
                _ = tick.tick() => {
                    self.keep_starts(&mut looked).await;
                    for line in crate::shown::drain_log(&self.cfg.data_dir) {
                        eprintln!("agent-fleet host: {line}");
                    }
                    match self.scan_once(&mut prev, &mut hogwatch, &mut clones, &mut sweeps, &mut vanished).await {
                        Ok(()) => {
                            self.start.first(&self.cfg.data_dir, crate::host_start::First::Trees);
                            self.recovered(Counted::Herdr, "scan");
                        }
                        Err(err) => {
                            let what = "The scan of the panes and worktrees failed. It runs again.";
                            self.failed(Counted::Herdr, "scan", what);
                            eprintln!("agent-fleet host: scan: {err:#}");
                        }
                    }
                }
                _ = qt.tick() => {
                    if self.cfg.scratch.is_none() {
                        self.quota_once(&mut quotas).await;
                        self.rotate_once(&mut rotate_cfg_warned).await;
                    }
                    // A scratch host too: it acts on its own panes and disposable checkouts,
                    // and it is where the trials of this run.
                    self.force_handovers().await;
                }
            }
        }
    }

    /// Which worktrees are the fleet's to act on by itself, read now (#3060).
    pub(crate) fn ground(&self, state: &State) -> crate::connected::Ground {
        #[cfg(not(test))]
        let list = crate::connected_since::named("default");
        #[cfg(test)]
        let Some(list) = crate::connected::tests::pretended() else {
            return crate::connected::Ground::every();
        };
        #[cfg(test)]
        let list = list.map(|all| all.into_iter().map(|at| (None, at)).collect::<Vec<_>>());
        // And this host's own, a flag with no name for its repository too.
        let list = list.and_then(|mut all| {
            let own = self.cfg.checkouts_now()?;
            let named = |at: &PathBuf| own.values().any(|o| o == at);
            let flags = self.cfg.repos.iter().map(PathBuf::from);
            all.extend(flags.filter(|at| !named(at)).map(|at| (None, at)));
            all.extend(crate::connected_since::with_names(own));
            Ok(all)
        });
        // Before any pass uses it: none sees a project connected and not noted.
        #[cfg(not(test))]
        let list = list.map(|all| crate::connected::noted(all, &self.cfg.data_dir));
        #[cfg(test)]
        let list = list.map(|all| all.into_iter().map(|(_, at)| at).collect());
        let here = (state.spawns.values()).filter(|s| s.request.host == self.cfg.host);
        let spawned = here.filter_map(|s| Some(scan::real(s.fleet_made()?)));
        crate::connected::Ground::new(list, spawned.collect())
    }

    /// Why no pass takes the tree at `path`, asked right before it would.
    pub(crate) fn not_ours(&self, path: &str) -> Option<crate::sweep::Keep> {
        match self.view() {
            Ok(view) => self.ground(&view.state).keeps(path),
            Err(e) => Some(crate::sweep::Keep::unproven(format!("no view: {e:#}"))),
        }
    }

    /// The git lock on every tree an agent here has (`treelock::keep`, #1544). It reads a view
    /// of its own: the scan's is as old as its walk of the trees, and a retire asked since then
    /// lifts the lock and must find it stay off (#2028).
    async fn lock_trees(
        &self,
        repos: &[String],
        all: &[(String, bool)],
        owners: &HashMap<String, Vec<String>>,
        ground: &crate::connected::Ground,
    ) {
        let view = match self.view() {
            Ok(view) => view,
            Err(e) => return eprintln!("agent-fleet host: worktree locks: {e:#}"),
        };
        let host = self.cfg.host.clone();
        let mut trees = locked_trees(view.state.assigned_worktrees(&host), all, owners);
        trees.retain(|(_, tree)| ground.may_lock(tree));
        let repos = repos.to_vec();
        let done = tokio::task::spawn_blocking(move || {
            crate::treelock::keep(&view.state, &host, &repos, &trees, Utc::now())
        });
        if let Err(e) = done.await {
            eprintln!("agent-fleet host: worktree locks: {e}");
        }
    }

    /// Between scans: the lock on a new agent's tree, and the trees that vanished (#1544).
    async fn watch_trees(&self, told: &mut HashSet<String>) {
        if let Ok(view) = self.view() {
            let host = self.cfg.host.clone();
            let ground = self.ground(&view.state);
            let done = tokio::task::spawn_blocking(move || {
                let may = |tree: &str| ground.may_lock(tree);
                crate::treelock::take_new(&view.state, &host, &may, Utc::now())
            });
            if let Err(e) = done.await {
                eprintln!("agent-fleet host: worktree locks: {e}");
            }
        }
        self.tell_vanished(told).await;
    }

    /// A tree of an agent that is up here, gone from disk and not by a retire: its lead is told
    /// once, and `worktree.gone` written, which takes the tree out of the next round (#1544).
    async fn tell_vanished(&self, told: &mut HashSet<String>) {
        let Ok(view) = self.view() else { return };
        let gone = vanished_trees(&view.state, &self.cfg.host);
        let key = |v: &Vanished| format!("{}\n{}", v.agent, v.path);
        // One back on disk, or out of the state, may vanish and be told again.
        told.retain(|k| gone.iter().any(|v| key(v) == *k));
        for v in gone {
            if !told.insert(key(&v)) {
                continue;
            }
            let text = format!(
                "the worktree of {}, which is up, is gone from disk: {}. No retire of the fleet removed it.",
                v.agent, v.path
            );
            self.tell_lead(&v.agent, &v.repo, v.issue, &text).await;
            self.publish(self.presence(Known::WorktreeGone(WorktreeGone {
                host: self.cfg.host.clone(),
                path: v.path,
            })))
            .await;
        }
    }

    /// The `since` a scan proof keeps on republish: only the same process attempt's first
    /// proof. A reused pid's proof starts its own evidence window.
    fn orphan_since(
        known: Option<&crate::state::Orphan>,
        started: Option<chrono::DateTime<chrono::Utc>>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> chrono::DateTime<chrono::Utc> {
        known
            .filter(|o| Some(o.started) == started)
            .map_or(now, |o| o.since)
    }

    async fn scan_once(
        self: &Arc<Self>,
        prev: &mut HashMap<String, (u64, Instant)>,
        hogwatch: &mut crate::hog::Watch,
        clones: &mut CloneScan,
        sweeps: &mut Sweeps,
        vanished: &mut HashSet<String>,
    ) -> Result<()> {
        // The pane records before the list answers: a replacement meanwhile gets none of a
        // sample taken across it.
        let panes: HashMap<String, Local> = self
            .panes
            .read()
            .agents()
            .map(|(p, l)| (p.clone(), l.clone()))
            .collect();
        let list = herdr_call(&self.cfg.mux, "agent.list", json!({})).await?;
        // Two snapshots a second apart, so CPU is known from the first scan on. Both reads run
        // off the runtime (a /proc walk or lsof blocks); the second needs cwds — `table` fills
        // them from lsof where `ps` has none (macOS) — or the proofs below see nothing.
        let (before, t0) = (
            tokio::task::spawn_blocking(scan::Procs::read)
                .await
                .unwrap_or_default(),
            Instant::now(),
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
        // A process started after the table read begins may be missing from it: no clear
        // below may judge it gone, and legacy proof cannot name it the scan's process.
        let read_at = Utc::now();
        let procs = scan::table_wait().await.unwrap_or_else(scan::Procs::read);
        if !scan::clear_safe(&procs) {
            anyhow::bail!(
                "process table empty or without working directories: no scan fact is safe to clear"
            );
        }
        let gap = t0.elapsed().as_millis() as u64;
        let (repos, agent_pids, tops, listed) = self
            .scan_agents(&list, &panes, &procs, &before, gap, prev)
            .await;
        self.restart_dry(&procs).await;
        self.watch_guards(&procs).await;
        // Hogs are judged by ownership, never command names: every descendant of a herdr pane
        // shell is an agent's work; a merge/build gate is the tree of the lock holder. An
        // `agent-fleet` process itself holds the merge gate lock, so its tree is owned too.
        let lock_holders: Vec<u32> = self
            .cfg
            .locks
            .iter()
            .filter_map(|(_, dir)| scan::read_lock(dir).holder)
            .map(|h| h.pid())
            .collect();
        let mut hog_owned = crate::hog::owned_pids(&procs, &agent_pids, &lock_holders);
        let view = self.scan_view().await?;
        let state = &view.state;
        let known = &state.worktrees;
        let mine = |w: &&crate::state::Worktree| w.state.host == self.cfg.host;
        let scan_began = Utc::now();
        // Before the scan, whose own `worktree.gone` would take a vanished tree out of the state.
        self.tell_vanished(vanished).await;
        let (repo_list, all, named, unanswered, herdr) =
            self.scan_worktrees(repos, state, known, mine, clones).await;
        // A repo that did not answer proves none of its trees gone: the time stands still.
        if unanswered.is_empty() {
            *self.scanned_at.lock().unwrap() = Some(scan_began);
        }
        let ground = self.ground(state);
        let ours: Vec<(String, bool)> = (all.iter())
            .map(|(path, linked)| (path.clone(), *linked && ground.keeps(path).is_none()))
            .collect();
        let mut groups = scan::by_worktree(&procs, &agent_pids, &ours, |d| {
            Path::new(d).try_exists().ok()
        });
        let own = self.scan_unmanaged(&procs, state).await;
        let all = self.own_ground(all, &herdr, state, known, mine);
        let mut proved = self.host_proofs(&procs).await;
        let (assigned, up, owners, herdr_root, retired, gone, live, unheld) =
            self.dead_trees(state, known, mine, &all, &herdr, &unanswered, &ground);
        self.lock_trees(&repo_list, &all, &owners, &ground).await;
        let in_deleted: HashSet<u32> = groups
            .values()
            .filter(|g| g.orphaned)
            .flat_map(|g| g.pids.iter().copied())
            .collect();
        let mut exclude = agent_pids.clone();
        exclude.extend(&own);
        // Attribution (#449): the env markers a detached process inherited, a `run --detach`
        // group record, or a cwd inside the agent's own linked tree still name its owner.
        // While the owner is up that vetoes every orphan proof below; once it is gone the
        // attribution is itself the proof. Only linked trees attribute by cwd — a shared
        // main checkout is nobody's, so an in-place agent's unattributed leftovers stay
        // "unattributed, kept", never orphans.
        let mut attrib_trees: Vec<(String, String)> = Vec::new();
        // The trees a live agent holds: their `worktree.procs` records keep their counts,
        // while a forgotten or orphaned tree's published pids drop anything a live owner
        // still claims — `doctor::killable` offers a forgotten tree's record too (#449).
        let mut held: HashSet<String> = HashSet::new();
        {
            let mut add = |path: &str, agent: &str| {
                if up.contains(agent) {
                    held.insert(path.to_string());
                }
                if !attrib_trees.iter().any(|(p, _)| p == path) {
                    attrib_trees.push((path.to_string(), agent.to_string()));
                }
            };
            for (path, agents) in &owners {
                // A spawn's worktree names the shared main checkout for an in-place agent:
                // only linked trees attribute by cwd (#449).
                if !all.iter().any(|(p, l)| *l && crate::scan::inside(path, p)) {
                    continue;
                }
                for a in agents {
                    add(path, a);
                }
            }
            for (agent, t) in state.assigned_worktrees(&self.cfg.host) {
                if let Some(t) = t {
                    let t = crate::scan::real(&t);
                    if all.iter().any(|(p, l)| *l && crate::scan::inside(&t, p)) {
                        add(&t, &agent);
                    }
                }
            }
            // A scratch tree a live agent here named for itself is its own too (#317).
            let names: Vec<(&str, &str)> = state
                .agents
                .iter()
                .filter(|(_, a)| a.host == self.cfg.host)
                .map(|(id, _)| (short(id), id.as_str()))
                .collect();
            for (path, linked) in &all {
                if !linked {
                    continue;
                }
                // A guessed mark covers a live agent's programs and proves none a gone one's.
                if let Some(a) = scan::marked_agent(path)
                    && (up.contains(&a) || ground.keeps(path).is_none())
                {
                    add(path, &a);
                }
                if let Some(root) = &herdr_root
                    && crate::scan::inside(path, root)
                    && path != root
                    && let Some(n) = Path::new(path)
                        .file_name()
                        .and_then(|f| f.to_str())
                        .and_then(|d| scan::owner_name(d, names.iter().map(|(s, _)| *s)))
                    && let Some((_, id)) = names.iter().find(|(s, _)| *s == n)
                {
                    add(path, id);
                }
            }
        }
        let attrib = scan::Attrib::of(state, &self.cfg.host, &procs, attrib_trees, scan::env_mark);
        // The published `worktree.procs` record is also the kill line's source — every
        // consumer (doctor's findings and `killable`, the hub's json, the tui, `kill`'s
        // `still_orphaned` proof) reads it as "the pids the fleet may act on". A pid
        // attribution still gives to a live agent — its own detached job, however it
        // leaked into a deleted worktree — is nobody's to signal (#449).
        let group_now = chrono::Utc::now();
        // A keep's cover is kill evidence too: in a deleted-worktree group, a descendant
        // never joins the kill line merely because the keep was written after the group's
        // scan proof, whatever cwd that descendant moved to.
        for g in groups.values_mut().filter(|g| g.orphaned) {
            g.pids.retain(|pid| {
                !scan::keep_covers_for_automation(state, &procs, &self.cfg.host, *pid, group_now)
            });
        }
        scan::drop_live_owned(&mut groups, &procs, &attrib, &up, &held);
        self.publish_worktree_procs(groups, state, &procs, &before, gap, read_at)
            .await;
        self.prove_orphans(
            &mut proved,
            &mut hog_owned,
            &procs,
            &before,
            &attrib,
            &up,
            &exclude,
            &retired,
            &gone,
            &live,
            &in_deleted,
            &unheld,
            &assigned,
            &all,
        );
        self.prove_left_behind(&mut proved, state, &procs, &exclude, &all, &ground)
            .await;
        let now = chrono::Utc::now();
        // Proof descends before the keep cover is applied: a kept process can carry proof
        // down to a descendant its own cover does not prove. What a live keep covers is no
        // orphan, whatever its cwd; a stale record clears below.
        let serviced =
            scan::finalize_orphan_proofs(state, &procs, &self.cfg.host, &mut proved, now);
        // A live agent's own — by env marker, `run --detach` group, or a cwd inside its
        // tree, its own or any attributed ancestor's — is never an orphan, whatever the
        // scans above proved (#449).
        scan::spare_live(&mut proved, &procs, &attrib, &up);
        let mut seen_strays = HashSet::new();
        for (&pid, why) in &proved {
            let cwd = procs.0.get(&pid).and_then(|p| p.cwd.clone());
            let started = procs.0.get(&pid).and_then(|p| p.started);
            seen_strays.insert(pid);
            let known = state.orphan(&self.cfg.host, pid);
            if known
                .is_none_or(|o| o.why != why.as_str() || o.cwd != cwd || Some(o.started) != started)
            {
                self.publish(self.presence(Known::ProcessOrphaned(ProcessOrphaned {
                    host: self.cfg.host.clone(),
                    pid,
                    cwd,
                    why: Some(why.clone()),
                    since: Some(Self::orphan_since(known, started, now)),
                    started,
                })))
                .await;
            }
        }
        for o in state.orphans() {
            if o.host == self.cfg.host && !seen_strays.contains(&o.pid) {
                self.publish(self.presence(Known::ProcessOrphaned(ProcessOrphaned {
                    host: self.cfg.host.clone(),
                    pid: o.pid,
                    cwd: None,
                    why: None,
                    since: None,
                    started: Some(o.started),
                })))
                .await;
            }
        }
        // A scratch host knows too little of this machine to stop anything it did not start.
        if self.cfg.scratch.is_none() {
            self.reap_orphans(state, &procs, &proved, now).await;
            self.stop_scratch_left(view.clone(), &procs).await;
            let host = self.clone();
            tokio::spawn(async move {
                host.settle_held(false, &mut crate::sweep::Report::default())
                    .await;
            });
        }
        self.publish_services(serviced, &procs, state).await;
        self.clear_ended(state, &procs, read_at).await;
        // #262: a pane herdr could not list is missing from `hog_owned`, so its own build would
        // look like a hog. Judge nothing this scan: the watch's counts stay where they were.
        if listed {
            self.judge_hogs(
                &procs, &before, gap, hog_owned, hogwatch, now, &proved, state,
            )
            .await;
        }
        for (id, pid) in gone_blockers(state, &self.cfg.host, &procs) {
            // The journal is asked in a task of its own: it must not hold the scan.
            let job = state.blockers.get(&id).and_then(|b| {
                let started = b.started?;
                crate::limits::has_job(&self.cfg.data_dir, pid).then(|| (b.by.clone(), started))
            });
            let Some((waiter, started)) = job else {
                self.publish_gone(id, pid, None).await;
                continue;
            };
            if self.asking_jobs.lock().unwrap().insert(id.clone()) {
                let host = self.clone();
                tokio::spawn(async move {
                    let data_dir = host.cfg.data_dir.clone();
                    let memory = tokio::task::spawn_blocking(move || {
                        crate::limits::job_ended(&data_dir, &waiter, pid, started)
                    });
                    host.publish_gone(id, pid, memory.await.ok().flatten())
                        .await;
                });
            }
        }
        self.asking_jobs
            .lock()
            .unwrap()
            .retain(|id| state.blockers.contains_key(id));
        crate::limits::sweep_jobs(&self.cfg.data_dir, |pid| {
            procs.0.contains_key(&pid) || state.blockers.values().any(|b| b.pid == Some(pid))
        });
        self.sweep_once(sweeps, &tops, &repo_list, &named, state)
            .await;
        Ok(())
    }

    /// Resolve the blocker that waited on a process now gone; `memory` says what the limits
    /// know of its end (#2475).
    async fn publish_gone(&self, blocker: String, pid: u32, memory: Option<String>) {
        let mut note = format!("pid {pid} is gone");
        if let Some(memory) = memory {
            note = format!("{note}: {memory}");
        }
        let note = Some(note);
        self.publish(
            self.presence(Known::BlockerResolved(BlockerResolved { note }))
                .re(blocker),
        )
        .await;
    }

    /// The limits on this host's agents (`limits::tick`, #2216), in a loop of its own: a new
    /// agent, or a switch turned off, must not wait for a scan. A pass when the agents or the
    /// machine's fleet.toml changed, and every [`LIMITS_AGAIN`] for what was lost since.
    async fn limits_loop(self: Arc<Self>) {
        // A test sets no limit on the machine that runs it.
        if cfg!(test) {
            std::future::pending::<()>().await;
        }
        let mut said = HashSet::new();
        let (mut last, mut at) = (String::new(), Instant::now());
        let mut every = tokio::time::interval(LIMITS_EVERY);
        loop {
            every.tick().await;
            let view = match self.view() {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("agent-fleet host: limits: {e:#}");
                    continue;
                }
            };
            let (agents, kept) = self.limited_agents(&view.state);
            let file = self.cfg.config_dir.as_ref().map(|d| d.join("fleet.toml"));
            let toml = file.and_then(|f| std::fs::read_to_string(f).ok());
            let now = format!("{agents:?}{kept:?}{toml:?}");
            if now == last && at.elapsed() < LIMITS_AGAIN {
                continue;
            }
            (last, at) = (now, Instant::now());
            let (config_dir, data_dir) = (self.cfg.config_dir.clone(), self.cfg.data_dir.clone());
            let (session, scratch) = (self.cfg.session.clone(), self.cfg.scratch.is_some());
            let lines = tokio::task::spawn_blocking(move || {
                let host = crate::limits::Host {
                    config_dir: config_dir.as_deref(),
                    data_dir: &data_dir,
                    session: &session,
                    scratch,
                };
                crate::limits::tick(&host, &agents, &kept)
            })
            .await
            .unwrap_or_default();
            for (key, line) in lines {
                if said.insert(key) {
                    eprintln!("agent-fleet host: {line}");
                }
            }
        }
    }

    /// This host's agents as the limits tell them apart, and the ids whose slices stay: those
    /// up and those being spawned.
    fn limited_agents(&self, state: &State) -> (Vec<crate::limits::Agent>, Vec<String>) {
        let panes: HashMap<String, String> = self
            .panes
            .read()
            .agents()
            .map(|(pane, l)| (l.agent.clone(), pane.clone()))
            .collect();
        let here = |id: &str| crate::agent_id::agent_host(id) == Some(self.cfg.host.as_str());
        let agents: Vec<crate::limits::Agent> = state
            .agents
            .keys()
            .filter(|id| here(id))
            .map(|id| crate::limits::Agent {
                id: id.clone(),
                pane: panes.get(id).cloned(),
                profile: state.profile_of(id).map(str::to_string),
            })
            .collect();
        let spawning = state.spawns.values().filter(|s| s.result().is_none());
        let kept = agents
            .iter()
            .map(|a| a.id.clone())
            .chain(spawning.map(|s| s.request.agent.clone()))
            .collect();
        (agents, kept)
    }

    /// `scan_once`, in order: each herdr pane's agent: its process tree sampled and published, the
    /// repos its cwd names, its trees' git toplevels.
    async fn scan_agents(
        self: &Arc<Self>,
        list: &Value,
        panes: &HashMap<String, Local>,
        procs: &scan::Procs,
        before: &scan::Procs,
        gap: u64,
        prev: &mut HashMap<String, (u64, Instant)>,
    ) -> (
        BTreeSet<String>,
        HashSet<u32>,
        BTreeMap<String, BTreeSet<String>>,
        bool,
    ) {
        let mut listed = true;
        let mut repos: BTreeSet<String> = self.cfg.repos.iter().cloned().collect();
        match self.cfg.checkouts_now() {
            Ok(c) => repos.extend(c.values().map(|d| d.to_string_lossy().into_owned())),
            Err(e) => eprintln!("agent-fleet host: connected repos: {e:#}"),
        }
        let mut agent_pids: HashSet<u32> = HashSet::new();
        let mut sampled = HashSet::new();
        // #1968: which of this host's agents run an older program than the one installed.
        let looked = self.view().map_or_else(
            |_| BTreeMap::new(),
            |v| crate::behind::look(&v.state, &self.cfg.host, procs),
        );
        // Each agent's process cwds' git toplevels, for the extra-tree attribution (#424).
        let mut tops: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for a in list["agents"].as_array().into_iter().flatten() {
            let pane = a["pane_id"].as_str().unwrap_or_default();
            if !self.cfg.mux.has_processes(pane) {
                continue;
            }
            let cwd = a["foreground_cwd"]
                .as_str()
                .or(a["cwd"].as_str())
                .map(str::to_string);
            let target = json!({ "pane_id": pane });
            let info = match herdr_call(&self.cfg.mux, "pane.process_info", target).await {
                Ok(info) => {
                    self.answered(&self.subject_of(pane), PROCESSES_UNREAD);
                    info
                }
                Err(err) => {
                    self.failed(Counted::Herdr, self.subject_of(pane), PROCESSES_UNREAD);
                    eprintln!("agent-fleet host: processes of {pane}: {err:#}");
                    listed = false;
                    continue;
                }
            };
            let Some(shell) = info["process_info"]["shell_pid"].as_u64() else {
                continue;
            };
            let tree = procs.tree(shell as u32);
            // Every pane herdr reports is managed, whether or not the fleet knows its agent yet.
            agent_pids.extend(&tree);
            let Some(local) = panes.get(pane) else {
                continue;
            };
            if !self.panes.read().running(pane).is_some_and(|l| {
                l.epoch == local.epoch && l.agent == local.agent && l.session == local.session
            }) {
                continue;
            }
            let agent = local.agent.clone();
            let behind = looked.get(&agent).cloned().flatten();
            // #458: the context size goes on the wire, so every machine and the hub see it.
            let context = crate::rotate::fresh_context(&self.cfg.data_dir, &agent, Utc::now());
            let (context_tokens, context_session) = match context {
                Some(c) => (Some(c.tokens), Some(c.session)),
                None => (None, None),
            };
            for dir in tree
                .iter()
                .filter_map(|p| procs.0.get(p))
                .filter(|p| !p.deleted)
                .filter_map(|p| p.cwd.clone())
                .collect::<BTreeSet<_>>()
            {
                if let Some(t) = crate::sweep::toplevel(&dir).await {
                    tops.entry(agent.clone()).or_default().insert(t);
                }
            }
            if let Some(repo) = match &cwd {
                Some(c) => scan::repo_of(c).await,
                None => None,
            } {
                repos.insert(repo);
            }
            if tree.is_empty() {
                // No process tree: where the agent works still places it in a worktree.
                if cwd.is_some() {
                    self.publish(self.presence(Known::AgentUsage(AgentUsage {
                        agent,
                        rss_kb: None,
                        cpu_pct: None,
                        procs: None,
                        cwd,
                        session: Some(local.session.clone()),
                        context_tokens,
                        context_session,
                        behind,
                    })))
                    .await;
                }
                continue;
            }
            let (rss_kb, cpu_ms) = procs.sum(&tree);
            let now = Instant::now();
            // CPU over the whole interval since the last scan when there was one.
            let cpu_pct = match prev.insert(agent.clone(), (cpu_ms, now)) {
                Some((was, at)) => {
                    (cpu_ms.saturating_sub(was) * 100
                        / now.duration_since(at).as_millis().max(1) as u64)
                        as u32
                }
                None => procs.cpu_pct(before, &tree, gap),
            };
            sampled.insert(agent.clone());
            self.publish(self.presence(Known::AgentUsage(AgentUsage {
                agent,
                rss_kb: Some(rss_kb),
                cpu_pct: Some(cpu_pct),
                procs: Some(tree.len() as u32),
                cwd,
                session: Some(local.session.clone()),
                context_tokens,
                context_session,
                behind,
            })))
            .await;
        }
        prev.retain(|a, _| sampled.contains(a));
        (repos, agent_pids, tops, listed)
    }

    /// `scan_once`, in order: every served repo's worktrees: the gone and the changed published,
    /// and the ground and names the proofs below use.
    async fn scan_worktrees(
        self: &Arc<Self>,
        mut repos: BTreeSet<String>,
        state: &State,
        known: &BTreeMap<String, crate::state::Worktree>,
        mine: impl Fn(&&crate::state::Worktree) -> bool + Copy,
        clones: &mut CloneScan,
    ) -> ScannedTrees {
        repos.extend(known.values().filter(mine).map(|w| w.state.repo.clone()));
        // A gate run here over ssh leaves an agent-named linked tree of a second clone under
        // /tmp or the cache root: its clone joins, so doctor and a retire's sweep see the tree.
        repos.extend(clones.get(state, &agent_tree_roots()).await.iter().cloned());
        let repo_list: Vec<String> = repos.iter().cloned().collect();
        let mut all = Vec::new();
        // Every linked worktree of a scanned repo, for the name-claiming attribution (#442).
        let mut named: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut unanswered: HashSet<String> = HashSet::new();
        // What holds the scan time still: (repository, tree).
        let mut held = Vec::new();
        let herdr = herdr_ground(&self.cfg.mux);
        for repo in repos {
            let found = scan::worktrees(&self.cfg.host, &repo, herdr.as_deref()).await;
            let ours = known
                .values()
                .filter(mine)
                .filter(|k| k.state.repo == repo)
                .map(|k| k.state.path.as_str());
            let listed: Option<Vec<&str>> = found.as_ref().map(|f| f.paths().collect());
            for path in scan::gone_trees(ours, listed.as_deref()) {
                self.publish(self.presence(Known::WorktreeGone(WorktreeGone {
                    host: self.cfg.host.clone(),
                    path,
                })))
                .await;
            }
            let Some(found) = found else {
                // A repo that did not answer cannot prove its other trees gone: `gone` below
                // must not count them (a transient git error is not `rm -rf`).
                held.push((repo.clone(), None));
                unanswered.insert(repo);
                continue;
            };
            for w in &found.states {
                let key = crate::state::worktree_key(&w.host, &w.path);
                if known.get(&key).map(|k| &k.state) != Some(w) {
                    self.publish(self.presence(Known::WorktreeState(w.clone())))
                        .await;
                }
            }
            // A tree whose git did not answer is there all the same, for every proof below.
            let states = found.states.iter();
            let trees = states.map(|w| (worktree_ground(w), &w.branch)).chain(
                found
                    .stateless()
                    .map(|(path, branch)| (tree_ground(path, &repo), branch)),
            );
            for ((path, linked), branch) in trees {
                if linked {
                    named.insert(path.clone(), branch.clone());
                }
                all.push((path, linked));
            }
            // A silent tree nothing recorded is in no fold: this scan must not prove it gone.
            for (path, _) in &found.silent {
                let key = crate::state::worktree_key(&self.cfg.host, path);
                if !known.contains_key(&key) {
                    held.push((repo.clone(), Some(path.clone())));
                    unanswered.insert(repo.clone());
                }
            }
        }
        let scanned_at = state.hosts.get(&self.cfg.host).and_then(|h| h.scanned_at);
        let dir = &self.cfg.data_dir;
        if let Err(e) = crate::scan_held::write(dir, held, scanned_at, Utc::now()) {
            eprintln!("agent-fleet host: {}: {e}", crate::scan_held::FILE);
        }
        (repo_list, all, named, unanswered, herdr)
    }

    /// `scan_once`, in order: agent programs outside every herdr pane tree, published and cleared.
    /// Returns the host's own tree.
    async fn scan_unmanaged(self: &Arc<Self>, procs: &scan::Procs, state: &State) -> HashSet<u32> {
        // Agent programs outside every herdr pane tree: every agent runs in herdr. Managed =
        // any ancestor is `herdr`; the host's own tree (its `devin auth status` refresh) is
        // out, and so is a program's own infrastructure — an `app-server`/`daemon`
        // subcommand process and everything under it.
        let own: HashSet<u32> = procs.tree(std::process::id()).into_iter().collect();
        let infra: HashSet<u32> = procs
            .0
            .iter()
            .filter(|(_, p)| crate::kill::agents().contains(&p.name.as_str()))
            .filter(|&(&pid, _)| crate::scan::daemonish(pid))
            .map(|(&pid, _)| pid)
            .collect();
        // A taken chat's own program (#2193) is in the fleet already.
        let chats = self.cfg.mux.taken_chats();
        let taken = crate::mux::taken::own(
            &chats,
            procs.0.iter().map(|(&pid, p)| (pid, p.name.as_str())),
            scan::env_value,
        );
        let mut seen = HashSet::new();
        for (&pid, p) in &procs.0 {
            if taken.contains(&pid)
                || !crate::kill::agents().contains(&p.name.as_str())
                || own.contains(&pid)
                || procs.under(pid, "herdr")
                || self.cfg.mux.holds(procs, pid)
                || procs.under_any(pid, &infra)
            {
                continue;
            }
            seen.insert(pid);
            let key = format!("{}:{pid}", self.cfg.host);
            let known = state.unmanaged.get(&key);
            if known.is_none_or(|u| u.program != p.name || u.cwd != p.cwd || u.started != p.started)
            {
                self.publish(self.presence(Known::AgentUnmanaged(unmanaged_wire(
                    &self.cfg.host,
                    pid,
                    Some(p.name.clone()),
                    p.cwd.clone(),
                    Some(chrono::Utc::now()),
                    p.started,
                ))))
                .await;
            }
        }
        for u in state.unmanaged.values() {
            if u.host == self.cfg.host && !seen.contains(&u.pid) {
                self.publish(self.presence(Known::AgentUnmanaged(unmanaged_wire(
                    &self.cfg.host,
                    u.pid,
                    None,
                    None,
                    None,
                    u.started,
                ))))
                .await;
            }
        }
        own
    }

    /// `scan_once`, in order: the scanned ground plus the linked trees this instance's spawn made
    /// under herdr's root.
    fn own_ground(
        &self,
        all: Vec<(String, bool)>,
        herdr: &Option<PathBuf>,
        state: &State,
        known: &BTreeMap<String, crate::state::Worktree>,
        mine: impl Fn(&&crate::state::Worktree) -> bool + Copy,
    ) -> Vec<(String, bool)> {
        // A linked tree under herdr's worktree directory that this instance's spawn made is
        // orphan ground even when its repository is not served any more, and one another
        // instance's spawn made never is (#721). It joins only here, after `worktree.procs`:
        // an orphan proof must not make an unserved tree a reported worktree.
        let under_root = herdr
            .as_deref()
            .map(scan::linked_worktrees_under)
            .unwrap_or_default();
        let recorded_here: HashSet<String> = known
            .values()
            .filter(mine)
            .map(|k| crate::scan::real(&k.state.path))
            .collect();
        let prefix = format!("agent:{}/{}/", self.cfg.host, self.cfg.session);
        instance_ground(
            all,
            &under_root,
            &scan::marked_agent,
            &|a| instance_agent(state, &prefix, a),
            &recorded_here,
        )
    }

    /// `scan_once`, in order: the orphans only this host can prove: device tools and lock holders.
    async fn host_proofs(&self, procs: &scan::Procs) -> HashMap<u32, String> {
        // Orphans only this host can prove: a reparented device/test tool whose group
        // leader is dead (or, the older proof, whose device is gone), a lock's recorded
        // holder alive under init after its owner died, and every member of the dead
        // owner's group. A dead leader needs no device list, so a toolchain that cannot
        // answer narrows the proofs, never blocks them.
        // Device tools are the `ios` preset's: with it off, nothing is one.
        let mut proved: HashMap<u32, String> = HashMap::new();
        if self.cfg.ios() {
            let live = if procs.0.values().any(scan::may_be_stray) {
                live_devices().await
            } else {
                None
            };
            for &pid in procs.0.keys() {
                if let Some(why) = scan::stray(procs, pid, live.as_ref(), chrono::Utc::now()) {
                    proved.insert(pid, why.to_string());
                }
            }
        }
        for (name, dir) in &self.cfg.locks {
            for pid in scan::lock_orphan(dir, procs) {
                proved
                    .entry(pid)
                    .or_insert_with(|| format!("{name} lock owner dead"));
            }
        }
        proved
    }

    /// `scan_once`, in order: who holds which tree, and the retired, gone, live and unheld trees
    /// the orphan proofs stand on.
    #[allow(clippy::too_many_arguments)]
    fn dead_trees(
        &self,
        state: &State,
        known: &BTreeMap<String, crate::state::Worktree>,
        mine: impl Fn(&&crate::state::Worktree) -> bool + Copy,
        all: &[(String, bool)],
        herdr: &Option<PathBuf>,
        unanswered: &HashSet<String>,
        repos: &crate::connected::Ground,
    ) -> DeadTrees {
        // A worktree its agent retired, or that is gone from disk, can no longer stop what it
        // left: a reparented (or leader-dead) process rooted there, idle or ORPHAN_MIN old, is
        // an orphan the coordinator can kill. Below, the same proof in a linked worktree no
        // live agent holds is killable too; a main checkout and a live agent's tree never
        // prove one.
        let assigned: Vec<String> = state
            .assigned_worktrees(&self.cfg.host)
            .into_iter()
            .filter_map(|(_, t)| t)
            .map(|t| crate::scan::real(&t))
            .collect();
        let up: HashSet<String> = state.agents.keys().cloned().collect();
        let now = Utc::now();
        let (owners, mut claimed) =
            spawn_claims(state, &self.cfg.host, &up, all, now, &scan::marked_agent);
        let recorded: Vec<(String, String)> = known
            .values()
            .filter(mine)
            .map(|k| &k.state)
            .filter(|w| w.path != w.repo)
            .map(|w| (crate::scan::real(&w.path), w.repo.clone()))
            .collect();
        let on_disk: HashSet<String> = all.iter().map(|(p, _)| p.clone()).collect();
        let herdr_root = herdr
            .as_ref()
            .map(|root| crate::scan::real(&root.to_string_lossy()));
        // A scratch tree a live agent here made itself (`<name>-check`) is its own (#317).
        if let Some(root) = &herdr_root {
            let names: Vec<&str> = state
                .agents
                .iter()
                .filter(|(_, a)| a.host == self.cfg.host)
                .map(|(id, _)| short(id))
                .collect();
            claimed.extend(named_claims(
                all,
                root,
                &names,
                &owners,
                &scan::fleet_marked,
            ));
            claimed.extend(up_named_claims(
                all,
                root,
                state,
                &owners,
                &scan::fleet_marked,
            ));
        }
        let trees = ground_trees(state, &self.cfg.host, all, now);
        let (retired, gone, live, unheld) = {
            let ground = Ground {
                trees: &trees,
                now,
                all,
                assigned: &assigned,
                owners: &owners,
                claimed: &claimed,
                up: &up,
                recorded: &recorded,
                on_disk: &on_disk,
                unanswered,
                // Of a tree that is gone only its repository can be asked.
                marked: &|path, repo| {
                    crate::scan::fleet_marked(path, repo)
                        && (repos.keeps(path).is_none()
                            || repo.is_some_and(|r| repos.serves(Path::new(r))))
                },
            };
            let (retired, gone, live) = dead_worktrees(&ground);
            let mut unheld = unheld_worktrees(&ground, herdr_root.as_deref());
            unheld.retain(|path| repos.keeps(path).is_none());
            (retired, gone, live, unheld)
        };
        (
            assigned, up, owners, herdr_root, retired, gone, live, unheld,
        )
    }

    /// `scan_once`, in order: each worktree's process group published; a group gone is cleared.
    async fn publish_worktree_procs(
        self: &Arc<Self>,
        groups: BTreeMap<String, scan::Group>,
        state: &State,
        procs: &scan::Procs,
        before: &scan::Procs,
        gap: u64,
        read_at: DateTime<Utc>,
    ) {
        for (path, g) in &groups {
            let (rss_kb, _) = procs.sum(&g.pids);
            let names: BTreeSet<&str> = g
                .pids
                .iter()
                .filter_map(|p| Some(procs.0.get(p)?.name.as_str()))
                .collect();
            self.publish(self.presence(Known::WorktreeProcs(WorktreeProcs {
                host: self.cfg.host.clone(),
                path: path.clone(),
                procs: g.pids.len() as u32,
                rss_kb,
                cpu_pct: procs.cpu_pct(before, &g.pids, gap),
                names: names.into_iter().take(8).map(str::to_string).collect(),
                pids: g.pids.iter().take(20).copied().collect(),
                orphaned: g.orphaned,
                read_at: Some(read_at),
            })))
            .await;
        }
        for p in state.worktree_procs.values() {
            if p.procs.host == self.cfg.host && !groups.contains_key(&p.procs.path) {
                self.publish(self.presence(Known::WorktreeProcs(WorktreeProcs {
                    procs: 0,
                    rss_kb: 0,
                    cpu_pct: 0,
                    names: Vec::new(),
                    pids: Vec::new(),
                    ..p.procs.clone()
                })))
                .await;
            }
        }
    }

    /// `scan_once`, in order: the attributed, dead-tree, unheld and live-tree orphan proofs, added
    /// to `proved`.
    #[allow(clippy::too_many_arguments)]
    fn prove_orphans(
        &self,
        proved: &mut HashMap<u32, String>,
        hog_owned: &mut HashSet<u32>,
        procs: &scan::Procs,
        before: &scan::Procs,
        attrib: &scan::Attrib<'_>,
        up: &HashSet<String>,
        exclude: &HashSet<u32>,
        retired: &[String],
        gone: &[String],
        live: &[String],
        in_deleted: &HashSet<u32>,
        unheld: &[String],
        assigned: &[String],
        all: &[(String, bool)],
    ) {
        // The dead-owner half of attribution: a reparented process a marker, a `run
        // --detach` group or an own-tree cwd still names a retired agent's is proved
        // like a dead worktree's — "its agent <name> gone". Runs before `descendants`
        // so the proof carries the whole subtree under the attributed root.
        for (pid, why) in scan::attributed_strays(
            procs,
            before,
            attrib,
            up,
            exclude,
            chrono::Utc::now(),
            scan::ORPHAN_MIN,
        ) {
            proved.entry(pid).or_insert(why);
        }
        // A live agent's attributed processes — its detached jobs' — are its own work:
        // the hog scan never blames them, just as it never blames a pane's.
        hog_owned.extend(
            procs
                .0
                .keys()
                .copied()
                .filter(|&pid| attrib.spared_by(procs, pid, up).is_some()),
        );
        for (pid, why) in scan::worktree_orphans(
            procs,
            before,
            &scan::Graves {
                retired,
                gone,
                live,
                in_deleted,
            },
            exclude,
            chrono::Utc::now(),
            scan::ORPHAN_MIN,
        ) {
            proved.entry(pid).or_insert_with(|| why.to_string());
        }
        // A linked worktree under herdr's root that nothing holds — no live agent assigned, no
        // spawn in flight, no up agent or lead it is named for — can no longer clean up after
        // itself. The same proof there is killable, once a stray is `UNHELD_MIN` old,
        // idle or not.
        for (pid, why) in scan::unheld_strays(procs, before, unheld, exclude, chrono::Utc::now()) {
            proved.entry(pid).or_insert_with(|| why.to_string());
        }
        // The same leak inside a tree an agent still runs: reported (`LIVE_WHY`) so it is
        // visible, but `doctor::killable` skips it — a live agent's tree is its own business.
        // Only linked trees report: the shared main checkout is nobody's ground (#449).
        let linked_assigned: Vec<String> = assigned
            .iter()
            .filter(|a| {
                all.iter()
                    .any(|(p, l)| *l && (crate::scan::inside(a, p) || crate::scan::inside(p, a)))
            })
            .cloned()
            .collect();
        // A service `dev up` runs here is the tree's own dev server, not a stray: skipped, only
        // from this report-only scan.
        let mut quiet = exclude.clone();
        for t in &linked_assigned {
            quiet.extend(crate::dev::service_pids(Path::new(t), procs));
        }
        for (pid, why) in scan::live_strays(
            procs,
            before,
            &linked_assigned,
            &quiet,
            chrono::Utc::now(),
            scan::ORPHAN_MIN,
        ) {
            proved.entry(pid).or_insert_with(|| why.to_string());
        }
    }

    /// `scan_once`, in order: what a gone agent left running (#1371), added to `proved`. A
    /// deleted-file read that does not answer adds nothing.
    async fn prove_left_behind(
        &self,
        proved: &mut HashMap<u32, String>,
        state: &State,
        procs: &scan::Procs,
        exclude: &HashSet<u32>,
        all: &[(String, bool)],
        ground: &crate::connected::Ground,
    ) {
        let spawned: Vec<(String, String)> = all
            .iter()
            .filter(|(path, linked)| *linked && ground.keeps(path).is_none())
            .filter_map(|(path, _)| Some((path.clone(), scan::marked_agent(path)?)))
            .collect();
        let mut trees = scan::remember_trees(&self.cfg.data_dir, &spawned);
        trees.retain(|(t, _)| !Path::new(t).exists() || ground.keeps(t).is_none());
        let fleet = scan::Fleet::of(state, &self.cfg.host, &self.cfg.session, &trees);
        let now = Utc::now();
        let found = scan::candidates(procs, &fleet, &scan::fleet_env, exclude, now);
        if found.is_empty() {
            return;
        }
        let pids: Vec<u32> = found.iter().map(|c| c.pid).collect();
        let Some(deleted) = scan::deleted_files(&pids).await else {
            return;
        };
        let exists = |p: &Path| p.try_exists().ok();
        scan::merge(proved, scan::judge(procs, &found, &deleted, &exists, now));
    }

    /// `scan_once`, in order: a proven orphan the fleet has held proven for `REAP_AFTER` is
    /// stopped here, with `agent-fleet kill`'s safety: only what `doctor::killable` offers (a
    /// live proof, no keep) that this scan still proves, never an agent, pane, multiplexer or
    /// fleet daemon (`kill::never_killable`), by pid and start so a reused pid is no target.
    async fn reap_orphans(
        self: &Arc<Self>,
        state: &State,
        procs: &scan::Procs,
        proved: &HashMap<u32, String>,
        now: DateTime<Utc>,
    ) {
        let host = &self.cfg.host;
        let offered = crate::doctor::killable(state, now, host);
        let Ok(table) = crate::kill::table() else {
            return;
        };
        let targets = reap_targets(
            proved,
            procs,
            &table,
            now,
            // The second test holds against a hub too old to know a report-only `why`.
            &|pid| {
                offered.contains_key(&pid)
                    && !proved.get(&pid).is_some_and(|w| scan::report_only(w))
            },
            &|pid| state.orphan(host, pid).map(|o| (o.started, o.since)),
            &|pid| scan::keep_covers_for_automation(state, procs, host, pid, now),
        );
        if targets.is_empty() {
            return;
        }
        let protect = |table: &scan::Procs, pid: u32| {
            scan::keep_covers_for_automation(state, table, host, pid, Utc::now())
        };
        let names: Vec<String> = targets.iter().map(|t| t.pid.to_string()).collect();
        match scan::stop_identified_guarded(&targets, scan::GRACE, &protect).await {
            Ok(how) => eprintln!(
                "agent-fleet host: reaped orphans {} (proven over {} min): {how}",
                names.join(" "),
                REAP_AFTER.num_minutes()
            ),
            Err(err) => eprintln!(
                "agent-fleet host: orphans {} not reaped: {err}",
                names.join(" ")
            ),
        }
    }

    /// The processes `agent`, gone and its scratch about to be deleted, left in it (#1440):
    /// chosen now, stopped in a task of its own. A keep spares its process.
    async fn stop_scratch_leaks(self: &Arc<Self>, view: Arc<View>, agent: &str) {
        let host = self.cfg.host.clone();
        let Some(dir) = crate::tmpdir::base().and_then(|b| crate::kill::ScratchDir::of(&b, agent))
        else {
            return;
        };
        let Some(procs) = scan::table_wait().await else {
            return;
        };
        let live = scan::Fleet::of(&view.state, &host, "", &[]).live;
        let now = Utc::now();
        let kept = |pid| scan::keep_covers_for_automation(&view.state, &procs, &host, pid, now);
        let them = crate::retire::scratch_leaks(
            &procs,
            &dir,
            agent,
            &live,
            crate::retire::Scratch::Deleting,
            &kept,
        );
        if !them.is_empty() {
            tokio::spawn(stop_scratch(view, host, them));
        }
    }

    /// #2567: proves and empties the scratch dirs moved aside, and tells each agent's lead once
    /// what stays. With `again` the ones already said are asked once more.
    async fn settle_held(&self, again: bool, rep: &mut crate::sweep::Report) {
        static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let Some(base) = crate::tmpdir::base() else {
            return;
        };
        if !base.join(crate::tmpdir::repos::HELD).is_dir() {
            return;
        }
        // A pass already running sees what this one would.
        let Ok(_one) = ONE.try_lock() else {
            return;
        };
        let checkouts: Vec<PathBuf> = match self.cfg.checkouts_now() {
            Ok(c) => c.into_values().collect(),
            Err(e) => {
                eprintln!("agent-fleet host: held scratch not looked at: {e:#}");
                return;
            }
        };
        let tell = crate::sweep::proof::sweep_held(
            &base,
            &self.cfg.host,
            &checkouts,
            again,
            crate::sweep::real_probe,
            crate::sweep::real_pr_head,
            rep,
        )
        .await;
        for (agent, words) in tell {
            let repo = self.view().ok().and_then(|v| {
                crate::state::find_spawn(&v.state, &agent).map(|sp| sp.request.repo.clone())
            });
            let repo = repo.unwrap_or_else(|| agent.clone());
            self.tell_lead(&agent, &repo, None, &words).await;
        }
    }

    /// `scan_once`, in order: what an earlier retire left running in a scratch it deleted
    /// (#1440). The kernel's deleted mark on the cwd or program file, the folder gone and its
    /// agent retired or gone (`gone_scratch_owners`) are all needed; a keep spares its process.
    async fn stop_scratch_left(self: &Arc<Self>, view: Arc<View>, procs: &scan::Procs) {
        let (state, host) = (&view.state, &self.cfg.host);
        let Some(base) = crate::tmpdir::base() else {
            return;
        };
        crate::retire::mux_left::stop(view.clone(), host, &self.cfg.session, &base, procs).await;
        let fleet = scan::Fleet::of(state, host, &self.cfg.session, &[]);
        let paths = procs.0.iter().flat_map(|(&pid, p)| {
            let cwd = p.cwd.clone().filter(|_| p.deleted);
            let exe = scan::exe_of(pid).filter(|x| x.1).map(|x| x.0);
            cwd.into_iter().chain(exe)
        });
        let base_real = scan::real(&base.to_string_lossy());
        for agent in gone_scratch_owners(state, &fleet, &base_real, paths, Utc::now()) {
            let Some(dir) = crate::kill::ScratchDir::of(&base, &agent) else {
                continue;
            };
            let now = Utc::now();
            let kept = |pid| scan::keep_covers_for_automation(state, procs, host, pid, now);
            let them = crate::retire::scratch_leaks(
                procs,
                &dir,
                &agent,
                &fleet.live,
                crate::retire::Scratch::Deleted,
                &kept,
            );
            if !them.is_empty() {
                stop_scratch(view.clone(), host.clone(), them).await;
            }
        }
    }

    /// `scan_once`, in order: the processes a service manager runs, published and cleared.
    async fn publish_services(
        self: &Arc<Self>,
        serviced: HashMap<u32, String>,
        procs: &scan::Procs,
        state: &State,
    ) {
        let mut seen_services = HashSet::new();
        for (&pid, unit) in &serviced {
            let started = procs.0.get(&pid).and_then(|p| p.started);
            seen_services.insert(pid);
            // A standing keep refuses a service report of its pid: it would be refused again.
            if started.is_none()
                || state
                    .keep_unexpired(&self.cfg.host, pid, chrono::Utc::now())
                    .is_some()
            {
                continue;
            }
            if state
                .service(&self.cfg.host, pid)
                .is_none_or(|s| s.unit != *unit || Some(s.started) != started)
            {
                self.publish(self.presence(Known::ProcessService(ProcessService {
                    host: self.cfg.host.clone(),
                    pid,
                    unit: Some(unit.clone()),
                    started,
                })))
                .await;
            }
        }
        for s in state.services() {
            if s.host == self.cfg.host && !seen_services.contains(&s.pid) {
                self.publish(self.presence(Known::ProcessService(ProcessService {
                    host: self.cfg.host.clone(),
                    pid: s.pid,
                    unit: None,
                    started: Some(s.started),
                })))
                .await;
            }
        }
    }

    /// `scan_once`, in order: keeps, `run --detach` records and detached sessions whose process
    /// ended, cleared.
    async fn clear_ended(
        self: &Arc<Self>,
        state: &State,
        procs: &scan::Procs,
        read_at: DateTime<Utc>,
    ) {
        // A keep ends when its process is gone or a zombie. Another start on its pid is
        // not proof of an end: on Linux the start is boot time plus ticks, and a stepped
        // wall clock moves boot time, so the kept process itself reads another start. A
        // reused pid stays kept (fail closed) until that process exits too. A keep written
        // just after this table was read is not judged gone.
        for k in state.kepts().filter(|k| k.host == self.cfg.host) {
            let ended = procs.0.get(&k.pid).is_none_or(|p| p.zombie);
            if ended && !scan::after_read(k.started, read_at) {
                self.publish(self.presence(Known::ProcessUnkept(ProcessUnkept {
                    host: self.cfg.host.clone(),
                    pid: k.pid,
                    started: k.started,
                })))
                .await;
            }
        }
        // A `run --detach` record outlives the job it names: the leader gone — or its pid
        // reused by another process — clears it. Only this host may write the clear; the
        // group's surviving members stay attributed by the env marker they inherited.
        for d in state.detached.values() {
            if d.host != self.cfg.host {
                continue;
            }
            let alive = procs
                .0
                .get(&d.pid)
                .is_some_and(|p| p.started == Some(d.started));
            // The host's check of a new record (#483): the leader alive at its start and, where
            // its environment reads, marked for the record's agent. One not yet confirmable is
            // tried again next scan.
            let seen = match d.confirmed || scan::env_mark(d.pid).is_some() {
                true => false,
                false => self.saw_detached(procs, d).await,
            };
            if !d.confirmed && scan::detached_confirmable(procs, d, scan::env_mark, || seen) {
                self.publish(self.presence(Known::ProcessDetached(ProcessDetached {
                    host: self.cfg.host.clone(),
                    pid: d.pid,
                    agent: d.agent.clone(),
                    cmd: None,
                    started: Some(d.started),
                    sid: None,
                    confirmed: true,
                })))
                .await;
            }
            if !alive && !scan::after_read(d.started, read_at) {
                self.publish(self.presence(Known::ProcessDetached(ProcessDetached {
                    host: self.cfg.host.clone(),
                    pid: d.pid,
                    agent: d.agent.clone(),
                    cmd: None,
                    started: None,
                    sid: None,
                    confirmed: false,
                })))
                .await;
            }
        }
        // A detached job's session ends when no live process holds it: from then on its number
        // may be reused, so the record must not outlive it (#470).
        for (sid, agent) in scan::ended_sessions(state, &self.cfg.host, procs, read_at) {
            self.publish(self.presence(Known::ProcessDetached(ProcessDetached {
                host: self.cfg.host.clone(),
                pid: sid,
                agent,
                cmd: None,
                started: None,
                sid: Some(sid),
                confirmed: false,
            })))
            .await;
        }
    }

    /// Whether a record whose leader hides its environment is confirmed all the same.
    async fn saw_detached(&self, procs: &scan::Procs, d: &crate::state::Detached) -> bool {
        // Elsewhere only a process that hides itself is unread (#483).
        if !crate::platform::hides_environments() {
            return true;
        }
        let key = (d.pid, d.started, d.agent.clone());
        let arrived = self.detached_seen.lock().unwrap().get(&key).copied();
        if !scan::begun_with_record(procs, d, arrived) {
            return false;
        }
        let pid = d.pid;
        let look = tokio::task::spawn_blocking(move || scan::Sight {
            arrived,
            terminal: crate::platform::has_terminal(pid),
            services: crate::platform::service_pids(),
            logins: crate::kill::login_shells().ok(),
        });
        match tokio::time::timeout(Duration::from_secs(20), look).await {
            Ok(Ok(seen)) => scan::seen_detached(procs, d, &seen),
            _ => false,
        }
    }

    /// Notes when an agent's record of a detached job here came in on the live stream.
    fn note_detached(&self, e: &Event, now: DateTime<Utc>) {
        let Body::Known(Known::ProcessDetached(d)) = &e.body else {
            return;
        };
        let Some(started) = d.started.filter(|_| d.host == self.cfg.host) else {
            return;
        };
        if e.actor.kind != ActorKind::Agent {
            return;
        }
        let mut seen = self.detached_seen.lock().unwrap();
        // Some scans later it is confirmed or never will be.
        seen.retain(|_, at| now - *at < chrono::Duration::hours(1));
        seen.entry((d.pid, started, d.agent.clone())).or_insert(now);
    }

    /// `scan_once`, in order: hot groups judged, reported, and stopped when every member carries a
    /// proof; a group gone is cleared.
    #[allow(clippy::too_many_arguments)]
    async fn judge_hogs(
        self: &Arc<Self>,
        procs: &scan::Procs,
        before: &scan::Procs,
        gap: u64,
        hog_owned: HashSet<u32>,
        hogwatch: &mut crate::hog::Watch,
        now: DateTime<Utc>,
        proved: &HashMap<u32, String>,
        state: &State,
    ) {
        // Only now, with the orphan proofs in hand, judge hot groups. Three scans and fifteen
        // minutes make a report; automatic stopping stays narrower than the report — every
        // member must carry a proof, then the same identity-checked TERM/KILL path as a
        // worktree sweep stops exactly those processes.
        let hot = crate::hog::hot_groups(procs, before, gap, &hog_owned);
        // A foreign group is reported (one info line) but never told about or stopped.
        let foreign: HashSet<u32> = if hot.is_empty() {
            HashSet::new()
        } else {
            let uids = crate::hog::uids();
            // SAFETY: getuid only reads the process's real user id.
            let own = unsafe { libc::getuid() };
            hot.iter()
                .filter(|h| crate::hog::foreign_group(h, procs, &uids, own))
                .map(|h| h.pgid)
                .collect()
        };
        let qualified = hogwatch.scan(&hot, now);
        let mut active: HashSet<u32> = HashSet::new();
        let homes: Vec<(String, String)> = state
            .assigned_worktrees(&self.cfg.host)
            .into_iter()
            .filter_map(|(a, t)| Some((a, scan::real(&t?))))
            .collect();
        for hog in qualified {
            active.insert(hog.pgid);
            let report = ProcessHog {
                host: self.cfg.host.clone(),
                pgid: hog.pgid,
                procs: hog.pids.len() as u32,
                pids: crate::hog::report_pids(&hog.pids),
                cpu_pct: Some(hog.cpu_pct),
                chain: hog.chain.clone(),
                started: hog.started,
                since: Some(hog.since),
                stopped: None,
                stopped_at: None,
                foreign: foreign.contains(&hog.pgid),
            };
            let skip = report.foreign;
            self.publish(self.presence(Known::ProcessHog(report))).await;
            if skip {
                continue;
            }
            // A hog that is all strays in one live agent's tree is its owner's to stop: tell
            // it once, with the line it may run. Nothing here widens what kill may do.
            if let Some(owner) = crate::hog::live_owner(&hog, procs, proved, &homes)
                && hogwatch.first_tell(&hog)
            {
                let pids: Vec<String> = hog.pids.iter().map(u32::to_string).collect();
                self.tell_ref(
                    owner.to_string(),
                    "ORPHAN",
                    &format!("pgid:{}", hog.pgid),
                    format!(
                        "your worktree has an orphaned process group at {}% CPU for over {} \
                         min (pids {}); stop it with: agent-fleet kill {}",
                        hog.cpu_pct,
                        crate::hog::MIN.num_minutes(),
                        pids.join(", "),
                        pids.join(" ")
                    ),
                )
                .await;
            }
            // A member still named by a `proc.kept` record is never stopped: a keep
            // lapsed only by its owner going down — the owner may return — is no
            // license to kill what it covered.
            if !crate::hog::orphan_group(&hog, proved)
                || hog.pids.iter().any(|pid| {
                    state
                        .kepts()
                        .any(|k| k.host == self.cfg.host && k.pid == *pid)
                })
            {
                continue;
            }
            let targets: Vec<scan::Leftover> = hog
                .pids
                .iter()
                .filter_map(|pid| {
                    procs.0.get(pid).map(|p| scan::Leftover {
                        pid: *pid,
                        started: p.started,
                        command: p.args.clone().unwrap_or_else(|| p.name.clone()),
                    })
                })
                .collect();
            if targets.len() != hog.pids.len() {
                continue;
            }
            let host = self.cfg.host.clone();
            let protect = |table: &scan::Procs, pid: u32| {
                let at = Utc::now();
                scan::keep_covers_for_automation(state, table, &host, pid, at)
            };
            match scan::stop_identified_guarded(&targets, scan::GRACE, &protect).await {
                Ok(how) => {
                    self.publish(self.presence(Known::ProcessHog(ProcessHog {
                        host: self.cfg.host.clone(),
                        pgid: hog.pgid,
                        procs: hog.pids.len() as u32,
                        pids: crate::hog::report_pids(&hog.pids),
                        cpu_pct: Some(hog.cpu_pct),
                        chain: hog.chain.clone(),
                        started: hog.started,
                        since: Some(hog.since),
                        stopped: Some(how),
                        stopped_at: Some(Utc::now()),
                        foreign: false,
                    })))
                    .await;
                }
                Err(err) => eprintln!(
                    "agent-fleet host: hog group {} not stopped: {err}",
                    hog.pgid
                ),
            }
        }
        for h in state.hogs.values() {
            if h.group.host == self.cfg.host
                && h.stopped().is_none()
                && !active.contains(&h.group.pgid)
            {
                self.publish(self.presence(Known::ProcessHog(ProcessHog {
                    host: self.cfg.host.clone(),
                    pgid: h.group.pgid,
                    procs: 0,
                    pids: Vec::new(),
                    cpu_pct: None,
                    chain: Vec::new(),
                    started: h.group.started,
                    since: None,
                    stopped: None,
                    stopped_at: None,
                    foreign: false,
                })))
                .await;
            }
        }
    }

    /// Keeps the replica current: pull from the cursor, then follow the SSE feed. Reconnects forever.
    /// Every `LOCKS_EVERY`: each watched lock's holder and queue, sent as they change. A change
    /// that could not be written is sent again on the next read.
    async fn lock_loop(self: Arc<Self>) {
        let mut seen: HashMap<String, scan::Lock> = HashMap::new();
        let mut told: HashSet<(String, u32, chrono::DateTime<chrono::Utc>)> = HashSet::new();
        let mut tick = tokio::time::interval(LOCKS_EVERY);
        loop {
            tick.tick().await;
            for (name, dir) in &self.cfg.locks {
                if self.cfg.scratch.is_none() && scan::release_dead(dir) {
                    eprintln!("agent-fleet host: lock {name}: holder and owner dead, released");
                }
                let now = scan::read_lock(dir);
                let had: BTreeSet<_> = seen
                    .get(name)
                    .map(|b| b.holder.iter().chain(&b.waiting).map(|s| s.key()).collect())
                    .unwrap_or_default();
                let mut ok = true;
                let mut grants = Vec::new();
                for c in scan::lock_changes(seen.get(name), &now) {
                    let body = lock_change_event(&self.cfg.host, name, &c);
                    // A re-announced standing seat (`key` already seen) is no grant.
                    let taken = match &c {
                        scan::LockChange::Taken(h) if !had.contains(&h.key()) => {
                            Some(hold_wire(&self.cfg.host, name, h))
                        }
                        _ => None,
                    };
                    ok &= self.publish(self.presence(body)).await;
                    grants.extend(taken);
                }
                // Silent on the first read after start (a lock already held is not a grant), and
                // until the whole batch is written: a retried batch would notify twice.
                if ok && seen.contains_key(name) {
                    for t in &grants {
                        self.notify_grant(name, t).await;
                    }
                }
                if ok {
                    self.tell_held(name, &now, &mut told).await;
                    seen.insert(name.clone(), now);
                }
            }
        }
    }

    /// #246: one tell to the root coordinator per admission hold (`crate::held`) older than
    /// `held::AFTER`, naming who is behind the load. Once per seat while this host runs; a tell
    /// still pending to the coordinator for the same seat is not repeated after a restart.
    async fn tell_held(
        &self,
        name: &str,
        lock: &scan::Lock,
        told: &mut HashSet<(String, u32, chrono::DateTime<chrono::Utc>)>,
    ) {
        let now = chrono::Utc::now();
        let due: Vec<_> = lock
            .waiting
            .iter()
            .map(|s| crate::state::Hold::from(&hold_wire(&self.cfg.host, name, s)))
            .filter(|h| crate::held::is_held(h) && now - h.since >= crate::held::AFTER)
            .filter(|h| !told.contains(&(name.to_string(), h.pid, h.since)))
            .collect();
        if due.is_empty() {
            return;
        }
        let Ok(view) = self.view() else { return };
        let Some(root) = crate::orphanpr::root_of(&view.state) else {
            return;
        };
        for h in due {
            let key = format!(
                "held:{}:{name}:{}:{}",
                self.cfg.host,
                h.pid,
                h.since.timestamp()
            );
            told.insert((name.to_string(), h.pid, h.since));
            if crate::orphanpr::already_told(&view.state, &root, &key) {
                continue;
            }
            let text = crate::held::text(&view.state, &self.cfg.host, name, &h, now);
            let group = ulid::Ulid::new().to_string();
            let by = self.actor().id;
            for m in crate::broadcast::letters(
                std::slice::from_ref(&root),
                "host load",
                &by,
                "INFO",
                &key,
                &text,
                &group,
            ) {
                self.publish(self.presence(Known::MsgSent(m))).await;
            }
        }
    }

    /// `[[locks]] notify` in fleet.toml: INFO to the holders and waiters of the listed resources
    /// and the agents of its `repo:` entries, one `msg.sent` each, sharing one group id.
    async fn notify_grant(&self, name: &str, hold: &ResourceHold) {
        let Some(dir) = self.cfg.config_dir.as_deref() else {
            return;
        };
        let notify = match crate::fleet_config::lock_notify(dir) {
            Ok(mut n) => n.remove(name).unwrap_or_default(),
            Err(err) => {
                eprintln!("agent-fleet host: [[locks]] notify: {err:#}");
                return;
            }
        };
        if notify.is_empty() {
            return;
        }
        let view = match self.view() {
            Ok(v) => v,
            Err(err) => {
                eprintln!("agent-fleet host: [[locks]] notify {name}: replica: {err:#}");
                return;
            }
        };
        let checkouts = match crate::fleet_config::registered(dir) {
            Ok(c) => c,
            Err(err) => {
                eprintln!("agent-fleet host: [[locks]] notify {name}: {err:#}");
                return;
            }
        };
        let h = crate::state::Hold::from(hold);
        let Some((to, text)) = crate::broadcast::lock_notice(
            &view.state,
            &self.cfg.host,
            name,
            &h,
            &notify,
            &checkouts,
        ) else {
            return;
        };
        let via = format!("lock {name}");
        let group = ulid::Ulid::new().to_string();
        let by = self.actor().id;
        for m in crate::broadcast::letters(&to, &via, &by, "INFO", name, &text, &group) {
            self.publish(self.presence(Known::MsgSent(m))).await;
        }
    }

    async fn sync_loop(self: Arc<Self>) {
        let mut wait = Duration::from_secs(1);
        loop {
            let started = Instant::now();
            let capped = match self.sync_once().await {
                Ok(capped) => capped,
                Err(err) => {
                    eprintln!("agent-fleet host: sync: {err:#}; again in {wait:?}");
                    false
                }
            };
            if capped || started.elapsed() > Duration::from_secs(60) {
                wait = Duration::from_secs(1);
            }
            tokio::time::sleep(wait).await;
            if !capped {
                wait = backoff(wait);
            }
        }
    }

    async fn sync_once(&self) -> Result<bool> {
        const SPOOL_DRAIN_PER_PASS: usize = 100;
        let f = self
            .client
            .flush_spool_limited(SPOOL_DRAIN_PER_PASS)
            .await?;
        if f.rejected > 0 {
            eprintln!(
                "agent-fleet host: {} spooled events were refused by the hub; see spool.rejected.jsonl",
                f.rejected
            );
        }
        let mut cursor = self
            .replica
            .lock()
            .unwrap()
            .meta("cursor")?
            .filter(|c| !c.is_empty());
        loop {
            let page = match self.client.events_after(cursor.as_deref()).await {
                Ok(page) => page,
                // The hub no longer has our cursor (its log was replaced): start over. Appends
                // are idempotent, so re-reading everything is safe.
                Err(err)
                    if err
                        .downcast_ref::<Refused>()
                        .is_some_and(|r| r.status == StatusCode::GONE) =>
                {
                    eprintln!(
                        "agent-fleet host: the hub does not know cursor {cursor:?}; re-reading its whole log"
                    );
                    self.replica.lock().unwrap().set_meta("cursor", "")?;
                    cursor = None;
                    continue;
                }
                Err(err) => return Err(err),
            };
            let Some(last) = page.last() else { break };
            cursor = Some(last.id.clone());
            self.ingest(&page, cursor.as_deref())?;
        }
        self.wake.notify_one();
        if f.capped {
            return Ok(true);
        }
        *self.stream.lock().unwrap() = Some(Instant::now());
        let followed = self
            .client
            .follow(cursor.as_deref(), |e| {
                let id = e.id.clone();
                self.note_detached(&e, Utc::now());
                self.ingest(&[e], Some(&id))?;
                self.wake.notify_one();
                Ok(())
            })
            .await;
        *self.stream.lock().unwrap() = None;
        followed?;
        bail!("hub closed the event stream")
    }

    fn ingest(&self, events: &[Event], cursor: Option<&str>) -> Result<()> {
        let mut late = Vec::new();
        {
            let replica = self.replica.lock().unwrap();
            for e in events {
                // Already here: an own write the hub echoes back, so it has it.
                if !replica.append(e)?
                    && !replica.advance(&e.id, Standing::Accepted)?
                    && replica.is_refused(&e.id)?
                {
                    late.push(e);
                }
            }
        }
        for e in late {
            self.take_back(e)?;
        }
        // Last: a stop before it reads the page again.
        if let Some(c) = cursor {
            self.replica.lock().unwrap().set_meta("cursor", c)?;
        }
        Ok(())
    }
}

/// What the host knows of which program each agent is, for `tell::Key`.
#[derive(Default)]
struct Incarnations {
    /// How many times the agent left its pane or changed session while this host ran.
    life: HashMap<String, u64>,
    /// (agent, life) → the herdr session said for it.
    session: HashMap<(String, u64), String>,
    /// agent → when the newest answer heard about its session was asked for.
    asked: HashMap<String, Instant>,
    /// Agents whose changed session still waits for its `agent.up`.
    owed_up: HashSet<String>,
}

impl Host {
    /// A multiplexer that runs the agents itself shows a failed run as an agent at rest (T3
    /// Code). Each pass records why as the `agent.signal` `error`, once while it stands, and
    /// takes it back with `resumed` once the latest run is no failed one.
    pub(crate) async fn run_failures(&self, s: &State) {
        // Each pane with its agent, program, and whether an error of this stretch is on record.
        let agents: Vec<(String, String, String, bool)> = self
            .panes
            .read()
            .agents()
            .filter_map(|(pane, l)| {
                let a = s.agents.get(&l.agent)?;
                let recorded = s
                    .episodes
                    .get(&l.agent)
                    .and_then(|e| e.program.as_ref())
                    .is_some_and(|p| {
                        p.cause.kind() == StuckCause::Error && a.worked.is_none_or(|w| p.since >= w)
                    });
                Some((pane.clone(), l.agent.clone(), a.kind.clone()?, recorded))
            })
            .collect();
        if agents.is_empty() {
            return;
        }
        let asked: Vec<(String, bool)> = agents
            .iter()
            .map(|(pane, _, _, recorded)| (pane.clone(), *recorded))
            .collect();
        let (found, ended) = self.cfg.mux.run_failures(&asked).await;
        if let Some(e) = ended {
            eprintln!("agent-fleet host: runs not read: {e:#}");
        }
        for (pane, why) in found {
            let Some((_, agent, program, recorded)) = agents.iter().find(|a| a.0 == pane) else {
                continue;
            };
            let (signal, detail) = match why {
                Some(why) => ("error", Some(why)),
                None if *recorded => ("resumed", None),
                None => continue,
            };
            let signal = AgentSignal {
                agent: agent.clone(),
                program: program.clone(),
                signal: signal.into(),
                detail,
            };
            if !self
                .publish(self.presence(Known::AgentSignal(signal)))
                .await
            {
                eprintln!("agent-fleet host: {agent}: run signal not written; will retry");
            }
        }
    }

    /// A program whose own prompt outranks herdr's status (`screen::prompt_reader`): `blocked`
    /// while the prompt stands, and what the screen shows once it is gone.
    async fn prompt_screens(&self, s: &State) {
        let panes: Vec<_> = self
            .panes
            .read()
            .agents()
            .filter_map(|(p, l)| {
                let kind = s.agents.get(&l.agent)?.kind.as_deref()?;
                let read = crate::program::screen::prompt_reader(kind)?;
                Some((p.clone(), l.epoch, l.state, read))
            })
            .collect();
        for (pane, epoch, was, read) in panes {
            let shown = crate::stuck::screen_of(self, &pane).await;
            let Some(state) = shown.and_then(|t| read(&t)) else {
                continue;
            };
            if state != was && (state == AgentState::Blocked || was == AgentState::Blocked) {
                self.observe_from(&pane, epoch, Some(was), state).await;
            }
        }
    }

    /// herdr's status for some programs does not follow their screen: a Devin pane stays
    /// `working` (or turns `done`) after a rate-limit notice (#310), a Codex pane turns `done` at
    /// its usage-limit notice (#335). Each pass reads every pane whose program has a screen
    /// classifier (`screen::screen_reader`) and records what the screen shows: `blocked` while
    /// the notice stands before its reset (with the `agent.signal` it stands for, `rate_limit`
    /// or `quota`, naming the reset, once per episode), `idle` at the box, `working` while it
    /// works. A pane with a dialog open is left to herdr.
    pub(crate) async fn program_screens(&self, s: &State) {
        self.prompt_screens(s).await;
        let now = chrono::Utc::now();
        let tz = *chrono::Local::now().offset();
        let panes: Vec<(String, String, u64, AgentState, String)> = self
            .panes
            .read()
            .agents()
            .filter_map(|(p, l)| {
                let kind = s.agents.get(&l.agent)?.kind.clone()?;
                crate::program::screen::screen_reader(&kind)?;
                Some((p.clone(), l.agent.clone(), l.epoch, l.state, kind))
            })
            .collect();
        for (pane, agent, epoch, was, kind) in panes {
            let Some(reader) = crate::program::screen::screen_reader(&kind) else {
                continue;
            };
            let read = crate::stuck::screen_of(self, &pane)
                .await
                .filter(|t| !crate::program::screen::dialog_open(t));
            let screen = read.as_deref().and_then(|t| reader(t, now, tz));
            let Some(screen) = screen else {
                // Unreadable or unclassified: a block this loop set ends at its own reset.
                let recorded = ["rate_limit", "quota"]
                    .iter()
                    .find_map(|g| crate::stuck::recorded_limit(s, &agent, g));
                if was == AgentState::Blocked && recorded.is_some_and(|r| now >= r) {
                    eprintln!("agent-fleet host: {agent}: limit over, screen unread; idle");
                    self.observe_from(&pane, epoch, Some(was), AgentState::Idle)
                        .await;
                }
                continue;
            };
            let limit = screen.limit(s, &agent, now);
            let crate::program::screen::Screen {
                mut state,
                until,
                signal,
                ..
            } = screen;
            match limit {
                Some(crate::stuck::Limit::New) => {
                    let what = if signal == "quota" {
                        "usage limit"
                    } else {
                        "rate limit"
                    };
                    let detail = match until {
                        Some(until) => {
                            let mins = ((until - now).num_seconds() + 59) / 60;
                            format!(
                                "{what} resets in {mins} minutes (at {} UTC)",
                                until.format("%H:%M")
                            )
                        }
                        None => format!("{what} reached; no reset time on screen"),
                    };
                    let signal = AgentSignal {
                        agent: agent.clone(),
                        program: kind.clone(),
                        signal: signal.into(),
                        detail: Some(detail),
                    };
                    // Blocked without its signal would read as a permission prompt: next pass.
                    if !self
                        .publish(self.presence(Known::AgentSignal(signal)))
                        .await
                    {
                        eprintln!(
                            "agent-fleet host: {agent}: {what} signal not written; will retry"
                        );
                        continue;
                    }
                }
                Some(crate::stuck::Limit::Over) => state = AgentState::Idle,
                Some(crate::stuck::Limit::Stands) | None => {}
            }
            if state != was {
                eprintln!("agent-fleet host: {agent}: herdr says {was:?}, its screen {state:?}");
                self.observe_from(&pane, epoch, Some(was), state).await;
            }
        }
    }
}

/// Open blockers raised on `host` whose pid is gone or now another process, as `(id, pid)`. An
/// empty table (a platform that reads none) proves nothing.
fn gone_blockers(s: &State, host: &str, procs: &scan::Procs) -> Vec<(String, u32)> {
    if procs.0.is_empty() {
        return Vec::new();
    }
    s.blockers
        .iter()
        .filter_map(|(id, b)| {
            let pid = b.pid?;
            // `agent:<host>/<session>/<name>` or `host:<host>`.
            let raiser = b.by.split_once(':')?.1.split('/').next()?;
            let gone = procs.0.get(&pid).is_none_or(
                |p| matches!((b.started, p.started), (Some(was), Some(now)) if was != now),
            );
            (raiser == host && gone).then(|| (id.clone(), pid))
        })
        .collect()
}

/// The log `spawn` gives a program that takes one (`Start::log_flag`); `stuck::agy_logs` watches
/// agy's. One file per agent name in the kind's folder of the host's data dir, truncated at spawn so its contents belong to that agent's run.
pub(crate) fn log_path(data_dir: &Path, kind: &str, name: &str) -> PathBuf {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut hash = 0xcbf29ce484222325u64;
    for b in name.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let file = if clean == name {
        clean
    } else {
        format!("{clean}-{hash:x}")
    };
    data_dir.join(kind).join(format!("{file}.log"))
}

/// Sets this process's PATH to the login shell's dirs, then its own, then the system dirs. Every
/// hook the host spawns (ready, retire, the merge gate) and every `gh` the hub runs inherits it,
/// so one place covers them all (#353, #634). Call it once at the top of `run`/`serve`, before any
/// task is spawned.
pub(crate) async fn init_path() {
    let mut path = std::env::var_os("PATH").unwrap_or_default();
    // The login shell's dirs go first: a system node must not shadow the user's (#142).
    if let Some(shell) = std::env::var_os("SHELL")
        && let Some(login) = login_shell_path(&shell).await
    {
        path = with_missing_dirs(&login, &path);
    }
    let path = path_with_system_dirs(&path);
    // SAFETY: called once at the top of the process, before the tasks that read the environment
    // start, so no other thread reads or writes it concurrently.
    unsafe { std::env::set_var("PATH", path) };
}

/// Runs until one of its loops stops. They are meant to run forever, so any stop (a panic, a
/// poisoned lock) ends the process, for a supervisor to restart, instead of leaving a host that
/// looks healthy and no longer syncs or delivers. `above` runs the loops of the modules built on
/// the host (`host_loops`); it starts with the host's own and ends when one of them stops.
///
/// `settled`: it is written down since when this machine has a fleet, before this host makes its
/// copy of the log or looks at a worktree (#2968).
pub async fn run<F>(
    cfg: Config,
    settled: crate::since::Settled,
    client: Client,
    above: impl FnOnce(Arc<Host>) -> F,
) -> Result<()>
where
    F: Future<Output = Result<()>>,
{
    init_path().await;
    let replica = Store::open(&cfg.replica)?;
    eprintln!(
        "agent-fleet host: host={} session={} {} replica={} ({} events)",
        cfg.host,
        cfg.session,
        cfg.mux.describe(),
        cfg.replica.display(),
        replica.len()?
    );
    let scratch = crate::transcripts::scratch_root();
    eprintln!("agent-fleet host: scratch root {}", scratch.display());
    crate::checkpoint::host::sweep(&cfg.replica);
    // No temp folder is looked in: a test, or a throwaway host with a scratch root of its own.
    if !crate::sweep::tmp_roots().is_empty() {
        tokio::task::spawn_blocking(|| {
            let base = std::env::temp_dir();
            // SAFETY: getuid only reads the process's real user id.
            let went = crate::hidden::remove_left(&base, unsafe { libc::getuid() });
            if went > 0 {
                let base = base.display();
                eprintln!("agent-fleet host: removed {went} old index copies from {base}");
            }
        });
    }
    let host = Arc::new(Host::new(cfg, client, replica));
    if let Err(why) = warm_up(&host, FOLD_STALL).await {
        // As the health watchdog: no `bail!`, which waits for the blocking fold (#1246).
        eprintln!("Error: {why}");
        crate::daemon_log::exit(1)
    }
    let folded = host.folded.load(Ordering::Relaxed);
    host.start.folded(&host.cfg.data_dir, folded);
    // A long fold is saved: the next start of this build, also after a crash, is short.
    if folded >= VIEW_PAGE as u64 {
        let h = host.clone();
        tokio::task::spawn_blocking(move || match h.save_view() {
            Ok(()) => eprintln!("agent-fleet host: folded {folded} events and saved the state"),
            Err(e) => eprintln!("agent-fleet host: folded {folded} events; not saved: {e:#}"),
        });
    }
    tokio::select! {
        r = tokio::spawn(host.clone().sync_loop()) => bail!("replica sync stopped: {r:?}"),
        r = tokio::spawn(host.clone().health_loop()) => bail!("health reports stopped: {r:?}"),
        r = tokio::spawn(host.clone().late_loop()) => bail!("the look for late events stopped: {r:?}"),
        r = tokio::spawn(host.clone().delivery_loop()) => bail!("doorbell delivery stopped: {r:?}"),
        r = tokio::spawn(host.clone().presence_loop()) => bail!("presence stopped: {r:?}"),
        r = tokio::spawn(host.clone().scan_loop(settled)) => bail!("scans stopped: {r:?}"),
        r = tokio::spawn(host.clone().ran_loop()) => bail!("the look at who runs stopped: {r:?}"),
        r = tokio::spawn(host.clone().handover_loop()) => bail!("hand-overs stopped: {r:?}"),
        r = tokio::spawn(host.clone().prove_loop()) => bail!("session proofs stopped: {r:?}"),
        r = tokio::spawn(host.clone().limits_loop()) => bail!("limits stopped: {r:?}"),
        r = tokio::spawn(host.clone().lock_loop()) => bail!("lock reads stopped: {r:?}"),
        r = tokio::spawn(host.clone().tokens_loop()) => bail!("token counts stopped: {r:?}"),
        r = above(host.clone()) => r,
        why = health_watchdog(START_LIMIT, QUIET_LIMIT, &host.health_at, &host.health_step) => {
            // Not `bail!`: returning drops the runtime, which waits for a thread stuck in a
            // blocking call (a `statvfs` that never returns), so the host would not end (#1246).
            eprintln!("Error: {why}");
            crate::daemon_log::exit(1)
        }
    }
}

/// How long the start's fold of the replica may go without folding one more event (#1245).
const FOLD_STALL: Duration = Duration::from_secs(5 * 60);

/// The start, before any loop runs (#1245): the small `host.health` goes out at once and each
/// minute after, and the replica is folded on a blocking thread, in pages. The loops all read the view; started first, each
/// waited on the fold's lock and pinned a runtime thread, the first report never got one, and
/// the watchdog stopped the host 5 min into a 10 min fold, on every restart. Here nothing waits
/// on the fold but this, and only a fold that stops moving for `stall` ends the host.
async fn warm_up(host: &Arc<Host>, stall: Duration) -> Result<(), String> {
    let warm = host.clone();
    let fold = tokio::task::spawn_blocking(move || warm.view().map(|_| ()));
    let h = host.clone();
    start_phase(fold, stall, &host.folded, move || {
        let h = h.clone();
        async move {
            if !h.first_health().await {
                eprintln!(
                    "agent-fleet host: a start host.health was not written; retried in a minute"
                );
            }
        }
    })
    .await
}

/// How often the small report goes out while the start folds (#1245): the health loop's minute,
/// so neither the hub (a host silent 3 min is down) nor the health watchdog, which starts after
/// the fold, finds the host quiet however long the fold took.
const START_REPORT_EVERY: Duration = Duration::from_secs(60);

/// `report` at once and every `START_REPORT_EVERY` until `fold` ends; `fold_watchdog` ends the
/// start when the fold stops moving.
async fn start_phase<F, Fut>(
    fold: tokio::task::JoinHandle<Result<()>>,
    stall: Duration,
    folded: &std::sync::atomic::AtomicU64,
    report: F,
) -> Result<(), String>
where
    F: Fn() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let reporter = tokio::spawn(async move {
        let mut every = tokio::time::interval(START_REPORT_EVERY);
        loop {
            every.tick().await;
            report().await;
        }
    });
    let r = tokio::select! {
        r = fold => match r {
            Ok(Ok(())) => Ok(()),
            // The loops read the view again and report what fails.
            Ok(Err(err)) => {
                eprintln!("agent-fleet host: the first fold of the replica: {err:#}");
                Ok(())
            }
            Err(err) => Err(format!("the first fold of the replica stopped: {err}")),
        },
        why = fold_watchdog(stall, folded) => Err(why),
    };
    reporter.abort();
    r
}

/// Pending while `folded` moves at least once per `stall`; then what it stopped at.
async fn fold_watchdog(stall: Duration, folded: &std::sync::atomic::AtomicU64) -> String {
    let load = || folded.load(std::sync::atomic::Ordering::Relaxed);
    let mut last = load();
    loop {
        tokio::time::sleep(stall).await;
        let now = load();
        if now == last {
            return format!(
                "the replica's fold made no progress for {} s, at event {now}",
                stall.as_secs()
            );
        }
        last = now;
    }
}

/// How long a started host may go without its first `host.health` before it exits (#1064).
const START_LIMIT: Duration = Duration::from_secs(5 * 60);

/// How long after a written `host.health` the next may take (#1245): a report is due each
/// minute, and a slow pass under load is tolerated; a hung loop still ends the host.
const QUIET_LIMIT: Duration = Duration::from_secs(15 * 60);

/// The machine's heavy queue, for the report (#2598); `None` without `[heavy]`, or when its
/// files cannot be read.
async fn heavy_queue(root: Option<PathBuf>) -> Option<crate::event::HeavyQueue> {
    let root = root?;
    let read = tokio::task::spawn_blocking(move || {
        let config = crate::fleet_config::machine_dir(crate::client::DEFAULT_INSTANCE)?;
        let rule = crate::fleet_config::heavy_config(&config).ok()??;
        let now = Utc::now().timestamp();
        crate::heavy::queue(&root, &rule, crate::heavy::measure, now)
    });
    read.await.ok()?
}

/// Pending while the host reports: `first` with no `host.health` since start, or `quiet` since
/// the last one written (`at`), and it returns what the health loop waits on, so `run` exits
/// non-zero and the supervisor restarts it. A host that hung silently after a self-update
/// restart stayed down for 12 minutes (#1064); one hung later must not stay up either (#1245).
async fn health_watchdog(
    first: Duration,
    quiet: Duration,
    at: &Mutex<Option<tokio::time::Instant>>,
    step: &Mutex<&'static str>,
) -> String {
    let start = tokio::time::Instant::now();
    loop {
        let last = *at.lock().unwrap();
        let due = match last {
            None => start + first,
            Some(t) => t + quiet,
        };
        if tokio::time::Instant::now() >= due {
            let step = *step.lock().unwrap();
            return match last {
                None => format!(
                    "no host.health {} s after start; the health loop is {step}",
                    first.as_secs()
                ),
                Some(_) => format!(
                    "no host.health for {} s; the health loop is {step}",
                    quiet.as_secs()
                ),
            };
        }
        tokio::time::sleep_until(due).await;
    }
}

/// The system dirs a host's hooks need (`lsof` lives in `/usr/sbin`), appended to `PATH` once.
const SYSTEM_DIRS: [&str; 5] = ["/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// The PATH a login shell of this user sets (`$SHELL -lc`), so a host started from a bare
/// supervisor (a systemd unit) still finds the user's tools (#142). None: no shell, no answer
/// in 10 s, or no output; the host then keeps the PATH it has.
async fn login_shell_path(shell: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    if shell.is_empty() {
        return None;
    }
    let mut cmd = tokio::process::Command::new(shell);
    // The last line, so a profile that prints a banner does not end up in the PATH.
    cmd.args(["-lc", "printf '\\n%s' \"$PATH\""])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output())
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let line = text.lines().last()?.trim();
    (out.status.success() && !line.is_empty()).then(|| line.into())
}

/// `path` with each dir of `extra` it lacks appended; existing entries keep their order.
/// Called as `with_missing_dirs(login, host)`: login dirs first, then the host's own.
fn with_missing_dirs(path: &std::ffi::OsStr, extra: &std::ffi::OsStr) -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = std::env::split_paths(path).collect();
    for d in std::env::split_paths(extra) {
        if !d.as_os_str().is_empty() && !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| path.to_owned())
}

/// `path` with each missing system dir appended, in `SYSTEM_DIRS` order. Existing entries keep
/// their order and are never dropped.
pub fn path_with_system_dirs(path: &std::ffi::OsStr) -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = if path.is_empty() {
        vec![]
    } else {
        std::env::split_paths(path).collect()
    };
    for dir in SYSTEM_DIRS {
        if !dirs.iter().any(|d| d == Path::new(dir)) {
            dirs.push(dir.into());
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| path.to_owned())
}

/// A background job of a scan or health loop, one value with named states: at most one task
/// runs at a time. `start` is refused while `Running`; `take_finished` collects the task
/// once — a panicked task's `JoinError` is its `Err` — and the job is `Idle` either way,
/// `last` the run's start, so a panic can never wedge a loop the way a flag left `true`
/// would (the disk breakdown once ran on such a flag).
pub(crate) enum Job<T> {
    /// Nothing runs; `last` is when the last run started, `None` when it never has.
    Idle { last: Option<Instant> },
    /// A task runs, since `started`.
    Running {
        handle: tokio::task::JoinHandle<T>,
        started: Instant,
    },
}

impl<T> Default for Job<T> {
    fn default() -> Self {
        Job::Idle { last: None }
    }
}

impl<T> Job<T> {
    /// A task is running.
    pub(crate) fn running(&self) -> bool {
        matches!(self, Job::Running { .. })
    }

    /// The running task finished (still `Running` until collected).
    #[cfg(test)]
    pub(crate) fn finished(&self) -> bool {
        matches!(self, Job::Running { handle, .. } if handle.is_finished())
    }

    /// When the last run started — while `Running`, the current run's.
    pub(crate) fn last(&self) -> Option<Instant> {
        match self {
            Job::Idle { last } => *last,
            Job::Running { started, .. } => Some(*started),
        }
    }

    /// Spawn `fut` as the job. Refused while a task runs.
    pub(crate) fn start(&mut self, fut: impl std::future::Future<Output = T> + Send + 'static)
    where
        T: Send + 'static,
    {
        if self.running() {
            return;
        }
        *self = Job::Running {
            handle: tokio::spawn(fut),
            started: Instant::now(),
        };
    }

    /// `Some(result)` once, when the running task finished — a panic is its `Err`. The job
    /// is `Idle` from then on, `last` the finished run's start.
    pub(crate) async fn take_finished(&mut self) -> Option<Result<T, tokio::task::JoinError>> {
        match self {
            Job::Running { handle, .. } if handle.is_finished() => {}
            _ => return None,
        }
        let Job::Running { handle, started } = std::mem::replace(self, Job::Idle { last: None })
        else {
            unreachable!("checked running")
        };
        *self = Job::Idle {
            last: Some(started),
        };
        Some(handle.await)
    }
}

/// The programs this host knows, for its report (#2007).
fn programs() -> Vec<HostProgram> {
    let listed = crate::program::listed().into_iter();
    listed
        .map(|(kind, source)| HostProgram {
            kind: kind.into(),
            source: source.into(),
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::checkpoint::host::{EVENTS_MAX, dedupe_worthy};

    /// #2028: the scan takes its view, walks the trees for minutes and locks after that. A
    /// retire asked in between lifts the lock, and the scan must not put it back.
    #[tokio::test]
    async fn a_scan_that_began_before_a_retire_does_not_lock_its_tree_again() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("none.sock");
        let host = crate::spawn::tests::host_at(dir.path(), sock, false);
        let co = dir.path().canonicalize().unwrap().join("co");
        std::fs::create_dir(&co).unwrap();
        let wt = co.with_file_name("wt");
        let git = |args: &[&str]| {
            let ran = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(["-c", "commit.gpgsign=false", "-c", "maintenance.auto=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(ran.status.success(), "git {args:?}: {ran:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        let tree = wt.to_string_lossy().into_owned();
        git(&["worktree", "add", "-q", &tree, "-b", "feat"]);
        let append = |e| host.replica.lock().unwrap().append(&e).unwrap();
        append(replacement(&host, "w:1"));
        let repos = [co.to_string_lossy().into_owned()];
        let owners = HashMap::from([(tree.clone(), vec!["agent:h/s/a".to_string()])]);

        let ground = host.ground(&host.view().unwrap().state);
        host.lock_trees(&repos, &[], &owners, &ground).await;
        assert!(crate::treelock::ours(&wt), "control: an up agent's tree");

        let lifted = crate::treelock::lift(&wt);
        let ask = Known::RetireRequested(crate::event::RetireRequested {
            agent: "agent:h/s/a".into(),
            host: "h".into(),
            decide: None,
            rule: None,
            replace_lead: None,
        });
        append(host.presence(ask).into_event());
        host.lock_trees(&repos, &[], &owners, &ground).await;
        assert!(!crate::treelock::ours(&wt), "locked again under the retire");
        drop(lifted);
    }

    #[test]
    fn a_tree_an_agent_made_itself_is_not_locked_by_its_mark() {
        let tmp = tempfile::tempdir().unwrap();
        let tree = |name: &str, command: Option<&str>| {
            let gd = tmp.path().join(format!("{name}.git"));
            let wt = tmp.path().join(name);
            std::fs::create_dir_all(&gd).unwrap();
            std::fs::create_dir_all(&wt).unwrap();
            std::fs::write(wt.join(".git"), format!("gitdir: {}", gd.display())).unwrap();
            let path = wt.to_string_lossy().into_owned();
            assert!(crate::born::record(&crate::born::Birth {
                path: path.clone(),
                agent: "a".into(),
                session: None,
                task: None,
                at: chrono::Utc::now(),
                command: command.map(str::to_string),
            }));
            path
        };
        let spawned = tree("spawned", None);
        let own = tree("own", Some("git worktree add ../own"));
        let all = [(spawned.clone(), true), (own.clone(), true)];
        let owners = std::collections::HashMap::from([(own.clone(), vec!["a".to_string()])]);
        let locked = super::locked_trees(vec![], &all, &owners);
        assert_eq!(locked, [("a".to_string(), spawned)]);
        // Assigned to an agent, it is that agent's tree like any other.
        let locked = super::locked_trees(vec![("b".into(), Some(own.clone()))], &[], &owners);
        assert_eq!(locked, [("b".to_string(), crate::scan::real(&own))]);
    }

    #[test]
    fn an_event_the_hub_cannot_read_is_told_apart_from_one_it_refuses() {
        let good = serde_json::json!({
            "id": "01ARZ3NDEKTSV4RRFFQ69G5FAV", "v": 1, "ts": "2026-01-01T00:00:00Z",
            "type": "host.health", "actor": {"kind": "host", "id": "host:h"}, "project": "p",
            "data": {"host": "h", "disk_free": 1, "disk_total": 2, "agents": 0},
        });
        assert!(crate::event::parse_strict(&good).is_ok());
        let why = |at: &str, key: &str, value: serde_json::Value| {
            let mut e = good.clone();
            e.pointer_mut(at).unwrap()[key] = value;
            match crate::event::parse_strict(&e) {
                Err(crate::event::Reject::BadRequest(m)) => m,
                other => panic!("{other:?}"),
            }
        };
        for newer in [
            why("/data", "a_later_field", 1.into()),
            why("", "type", "a.later_type".into()),
            why("", "a_later_key", 1.into()),
            why("", "v", 2.into()),
        ] {
            assert!(super::unreadable(&newer), "{newer}");
        }
        let other = why("", "project", "".into());
        assert!(!super::unreadable(&other), "{other}");
    }

    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;
    use tokio::net::unix::OwnedWriteHalf;

    /// #1064, #1245: with no first `host.health` the host exits at `first`, naming its step;
    /// after a report, a pass slower than a minute but under `quiet` stops nothing, and a loop
    /// that hangs after its report still exits at `quiet`.
    #[tokio::test(start_paused = true)]
    async fn the_health_watchdog_stops_a_hang_at_start_and_later_but_not_a_slow_pass() {
        use tokio::time::{Instant, advance};
        let (first, quiet) = (Duration::from_secs(300), Duration::from_secs(900));
        let step = Mutex::new("sampling the disk");
        let never: Mutex<Option<Instant>> = Mutex::default();
        let t0 = Instant::now();
        let why = health_watchdog(first, quiet, &never, &step).await;
        assert!(
            why.contains("after start") && why.contains("sampling the disk"),
            "{why}"
        );
        assert_eq!(Instant::now() - t0, first);

        let at = Arc::new(Mutex::new(Some(Instant::now())));
        let step = Arc::new(Mutex::new("reading panes and checkouts"));
        let (a, st) = (at.clone(), step.clone());
        let dog = tokio::spawn(async move { health_watchdog(first, quiet, &a, &st).await });
        // A slow pass: the next report comes 10 min later, under `quiet`.
        advance(Duration::from_secs(600)).await;
        *at.lock().unwrap() = Some(Instant::now());
        advance(Duration::from_secs(600)).await;
        tokio::task::yield_now().await;
        assert!(!dog.is_finished(), "a slow pass stops nothing");
        // Then the loop hangs: `quiet` after its last report, the host exits.
        let t1 = Instant::now();
        let why = dog.await.unwrap();
        assert!(why.contains("no host.health for 900 s"), "{why}");
        assert!(why.contains("reading panes and checkouts"), "{why}");
        assert_eq!(Instant::now() - t1, Duration::from_secs(300));
    }

    /// #1245: the start folds the whole replica (a million events with
    /// `AF_FOLD_EVENTS=1000000`) before any loop runs, and the first `host.health` is written
    /// meanwhile, not after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_start_reports_at_once_and_folds_a_large_replica_before_the_loops() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let n: u64 = std::env::var("AF_FOLD_EVENTS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(20_000);
        {
            let replica = host.replica.lock().unwrap();
            for i in 0..n {
                let e = Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: "agent:h/s/a".into(),
                    },
                    "s",
                    Known::AgentState(
                        serde_json::from_value(serde_json::json!({
                            "agent": "agent:h/s/a",
                            "state": if i % 2 == 0 { "working" } else { "idle" },
                        }))
                        .unwrap(),
                    ),
                );
                replica.append_local(&e.into_event()).unwrap();
            }
        }
        let t = std::time::Instant::now();
        warm_up(&host, Duration::from_secs(60)).await.unwrap();
        eprintln!("folded {n} events in {:?}", t.elapsed());
        assert!(host.folded.load(std::sync::atomic::Ordering::Relaxed) >= n);
        // The first report is a spawned task beside the fold: give it a moment if the fold won.
        for _ in 0..100 {
            if host.health_at.lock().unwrap().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            host.health_at.lock().unwrap().is_some(),
            "first report written"
        );
    }

    /// #1245: a start whose fold takes 16 or 25 min (moving) reports each minute meanwhile, so
    /// the health watchdog that starts after it is not already due.
    #[tokio::test(start_paused = true)]
    async fn a_long_moving_fold_reports_each_minute_and_the_watchdog_starts_fresh() {
        use std::sync::atomic::{AtomicU64, Ordering};
        for minutes in [16u64, 25] {
            let at = Arc::new(Mutex::new(None::<tokio::time::Instant>));
            let reports = Arc::new(AtomicU64::new(0));
            let folded = Arc::new(AtomicU64::new(0));
            let f = folded.clone();
            // A fold that moves every minute, slow loading included, and ends after `minutes`.
            let fold = tokio::spawn(async move {
                for _ in 0..minutes {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    f.fetch_add(10_000, Ordering::Relaxed);
                }
                Ok(())
            });
            let (a, r) = (at.clone(), reports.clone());
            let t0 = tokio::time::Instant::now();
            start_phase(fold, FOLD_STALL, &folded, move || {
                let (a, r) = (a.clone(), r.clone());
                async move {
                    *a.lock().unwrap() = Some(tokio::time::Instant::now());
                    r.fetch_add(1, Ordering::Relaxed);
                }
            })
            .await
            .unwrap();
            assert!(tokio::time::Instant::now() - t0 >= Duration::from_secs(minutes * 60));
            assert!(
                reports.load(Ordering::Relaxed) >= minutes,
                "one report a minute"
            );
            let since = tokio::time::Instant::now() - at.lock().unwrap().unwrap();
            assert!(
                since <= START_REPORT_EVERY,
                "{minutes} min: last report {since:?} ago"
            );
            // The health watchdog starts now, as in `run`: not due at once.
            let step = Mutex::new("waiting for its tick");
            let dog = health_watchdog(START_LIMIT, QUIET_LIMIT, &at, &step);
            tokio::pin!(dog);
            let early = tokio::time::timeout(Duration::from_secs(10 * 60), &mut dog).await;
            assert!(
                early.is_err(),
                "{minutes} min fold: the host is not stopped after it"
            );
        }
    }

    /// #1245: a fold reads the replica in pages and counts each event, so loading a large log
    /// is progress the fold watchdog sees; and the paged view folds the same as one pass.
    #[tokio::test]
    async fn the_view_folds_in_pages_and_counts_every_event() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let n = VIEW_PAGE as u64 * 2 + 7;
        {
            let replica = host.replica.lock().unwrap();
            for i in 0..n {
                let e = Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: "agent:h/s/a".into(),
                    },
                    "s",
                    Known::AgentState(
                        serde_json::from_value(serde_json::json!({
                            "agent": "agent:h/s/a",
                            "state": if i % 2 == 0 { "working" } else { "idle" },
                        }))
                        .unwrap(),
                    ),
                );
                replica.append_local(&e.into_event()).unwrap();
            }
        }
        let view = host.view().unwrap();
        let all = host.replica.lock().unwrap().all().unwrap();
        // The fixture's own `agent.up` is the one row more: over two pages either way.
        assert!(all.len() as u64 > n, "more than two pages");
        let mut one = State::default();
        for e in &all {
            one.apply(e);
        }
        assert_eq!(
            serde_json::to_value(&view.state).unwrap(),
            serde_json::to_value(&one).unwrap(),
            "paged fold = one pass"
        );
        assert_eq!(
            host.folded.load(std::sync::atomic::Ordering::Relaxed),
            all.len() as u64,
            "every row counted once"
        );
    }

    /// #1245: a fold that keeps moving is never stopped; one that stops is, after `stall`.
    #[tokio::test(start_paused = true)]
    async fn the_fold_watchdog_waits_while_the_fold_moves() {
        let folded = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let f = folded.clone();
        let dog = tokio::spawn(async move { fold_watchdog(Duration::from_secs(300), &f).await });
        for _ in 0..5 {
            folded.fetch_add(1000, std::sync::atomic::Ordering::Relaxed);
            tokio::time::advance(Duration::from_secs(299)).await;
            tokio::task::yield_now().await;
        }
        assert!(!dog.is_finished(), "a moving fold of 25 min is not a hang");
        let why = dog.await.unwrap();
        assert!(
            why.contains("no progress for 300 s, at event 5000"),
            "{why}"
        );
    }

    /// #2791: the full report lists the leads that are due and would be refused, not one that can
    /// be handed over, each `why` cut; empty when none is; absent when this machine's files
    /// cannot be read. The method alone: the health loop measures the machine's real worktrees.
    #[tokio::test]
    async fn the_report_lists_the_leads_whose_handover_would_be_refused() {
        use crate::spawn::tests::{actor, checkout, req};
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        // The brief a handover's request is built from.
        std::fs::write(co.join(".agent-fleet/b.md"), "go").unwrap();
        let machine = dir.path().join("machine");
        std::fs::create_dir(&machine).unwrap();
        let repos = format!("[repos]\n\"o/r\" = {:?}\n", co.display().to_string());
        std::fs::write(machine.join("fleet.toml"), &repos).unwrap();
        let config = Some(machine.clone());
        let (host, _fake, _) =
            fake_host_cfg(dir.path(), "idle", "claude", ("> ", true), config).await;
        assert_eq!(host.rotate_refused().await, Some(Vec::new()));

        // Two bytes each, so that a cut by bytes alone would split one.
        let long = "é".repeat(REFUSED_WHY_KEPT);
        let tree = co.display().to_string();
        for (name, profile, tree) in [
            ("a", "gone", None),
            ("b", "sonnet", Some(tree)),
            ("c", long.as_str(), None),
        ] {
            let agent = format!("agent:h/s/{name}");
            let mut spawn = req(tree);
            spawn.agent = agent.clone();
            spawn.name = name.into();
            spawn.profile = profile.into();
            spawn.issue = None;
            for body in [
                Known::SpawnRequested(Box::new(spawn)),
                Known::AgentUp(AgentUp {
                    agent: agent.clone(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: Some(format!("w:{name}")),
                }),
                Known::AgentRole(AgentRole {
                    agent: agent.clone(),
                    level: Some(Level::DomainLead),
                    lead: None,
                    domain: None,
                }),
                Known::AgentUsage(AgentUsage {
                    agent: agent.clone(),
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: None,
                    session: None,
                    context_tokens: Some(600_000),
                    context_session: Some("cs".into()),
                    behind: None,
                }),
            ] {
                // Only a host writes what is up on it, and how large it is.
                let event = match body {
                    Known::AgentUp(_) | Known::AgentUsage(_) => host.presence(body),
                    _ => Envelope::new(actor(), "p", body),
                };
                assert!(host.publish(event).await, "written");
            }
        }
        let said = host.rotate_refused().await.expect("the files can be read");
        let [a, c] = said.as_slice() else {
            panic!("the two refused leads, not the other: {said:?}");
        };
        assert_eq!(a.agent, "agent:h/s/a");
        assert!(a.why.contains("no profile \"gone\""), "{}", a.why);
        assert_eq!(c.agent, "agent:h/s/c");
        let kept = c.why.strip_suffix('…').expect("cut");
        assert!(kept.len() <= REFUSED_WHY_KEPT && kept.len() > REFUSED_WHY_KEPT - 2);

        std::fs::write(machine.join("fleet.toml"), "not toml [").unwrap();
        assert_eq!(host.rotate_refused().await, None, "fleet.toml");
        std::fs::write(machine.join("fleet.toml"), repos).unwrap();
        std::fs::write(dir.path().join("served-repos.json"), "not json").unwrap();
        assert_eq!(host.rotate_refused().await, None, "the checkouts");
    }

    /// #1245: the first `host.health` needs none of the health loop's sampling, carries the
    /// free renames, and is what the watchdog's clock counts from.
    #[tokio::test]
    async fn the_first_report_samples_nothing_and_starts_the_watchdog_clock() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        // The health loop is never started: its sampling never returns.
        assert!(host.health_at.lock().unwrap().is_none());
        assert!(host.first_health().await, "written at once");
        assert!(
            host.health_at.lock().unwrap().is_some(),
            "the watchdog counts from it"
        );
        let events = host.replica.lock().unwrap().all().unwrap();
        let first = events
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::HostHealth(h)) => Some(h.clone()),
                _ => None,
            })
            .expect("a host.health in the replica");
        assert!(
            first.disk.is_none() && first.stats.is_none(),
            "nothing sampled"
        );
        assert!(first.renames.is_some(), "renames sent at once");
        assert!(
            first.repos.is_empty() && first.claude_untrusted.is_none(),
            "its repositories are unknown, not none (#1332)"
        );
    }

    /// `Job`: at most one task runs, `take_finished` collects it once, and a panicked task
    /// returns the job to `Idle` with its `Err` — never stuck `Running`.
    #[tokio::test]
    async fn a_job_collects_once_and_a_panic_returns_it_to_idle() {
        let mut j: Job<u8> = Job::default();
        assert!(j.last().is_none() && !j.running());
        j.start(async { 1 });
        assert!(j.running());
        let out = loop {
            if let Some(r) = j.take_finished().await {
                break r;
            }
            tokio::task::yield_now().await;
        };
        assert!(matches!(out, Ok(1)));
        assert!(matches!(j, Job::Idle { last: Some(_) }));
        assert!(j.take_finished().await.is_none(), "collected once");
        // A panic is the task's `Err`, and the job is Idle for the next due.
        j.start(async { panic!("gone") });
        let out = loop {
            if let Some(r) = j.take_finished().await {
                break r;
            }
            tokio::task::yield_now().await;
        };
        assert!(out.unwrap_err().is_panic());
        assert!(!j.running(), "a panic must not hold Running forever");
        // Refused: start while running.
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        j.start(async move {
            rx.await.ok();
            2
        });
        j.start(async { 3 });
        assert!(j.running());
        tx.send(()).unwrap();
        let out = loop {
            if let Some(r) = j.take_finished().await {
                break r;
            }
            tokio::task::yield_now().await;
        };
        assert!(
            matches!(out, Ok(2)),
            "the refused spawn never replaced the job"
        );
    }

    /// The writers pin their seats on the wire: a reused pid or a re-take is a
    /// different seat to every reader, not just to the host that read the lock.
    #[test]
    fn lock_and_unmanaged_writers_send_the_seat_fields() {
        let started = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let since = DateTime::from_timestamp(1_700_000_100, 0).unwrap();
        let seat = scan::Seat::Holding {
            pid: 5,
            started: Some(started),
            cwd: Some("/w".into()),
            scope: None,
            since,
        };
        let waiting = scan::Seat::Waiting {
            pid: 5,
            started: Some(started),
            cwd: Some("/w".into()),
            scope: None,
            since,
        };
        for c in [
            scan::LockChange::Taken(&seat),
            scan::LockChange::Waiting(&waiting),
        ] {
            let v = serde_json::to_value(lock_change_event("h", "sim", &c)).unwrap();
            let d = &v["data"];
            assert_eq!(d["started"], serde_json::to_value(started).unwrap(), "{v}");
            assert_eq!(d["since"], serde_json::to_value(since).unwrap(), "{v}");
        }
        let v = serde_json::to_value(lock_change_event(
            "h",
            "sim",
            &scan::LockChange::Released(&seat),
        ))
        .unwrap();
        let d = &v["data"];
        assert_eq!(d["started"], serde_json::to_value(started).unwrap(), "{v}");
        assert_eq!(d["since"], serde_json::to_value(since).unwrap(), "{v}");
        let v = serde_json::to_value(lock_change_event(
            "h",
            "sim",
            &scan::LockChange::ReleasedAll,
        ))
        .unwrap();
        let d = &v["data"];
        assert!(
            d.get("started").is_none() && d.get("since").is_none(),
            "a full release names no seat: {v}"
        );

        // #2663: no argument of a heavy job's command line reaches the written event.
        let secret = scan::Seat::Holding {
            pid: 7,
            started: Some(started),
            cwd: Some("/w".into()),
            scope: Some("cargo test --token=s3cret /home/u/x".into()),
            since,
        };
        for c in [
            scan::LockChange::Taken(&secret),
            scan::LockChange::Waiting(&secret),
        ] {
            let said = |lock: &str| serde_json::to_value(lock_change_event("h", lock, &c)).unwrap();
            assert_eq!(said("heavy")["data"]["scope"], "cargo test");
            assert!(!said("heavy").to_string().contains("s3cret"));
            // Another lock's scope is a label, kept whole.
            assert_eq!(
                said("sim")["data"]["scope"],
                "cargo test --token=s3cret /home/u/x"
            );
        }

        let v = serde_json::to_value(unmanaged_wire(
            "h",
            5,
            Some("claude".into()),
            Some("/w".into()),
            Some(since),
            Some(started),
        ))
        .unwrap();
        assert_eq!(v["started"], serde_json::to_value(started).unwrap(), "{v}");
        let v =
            serde_json::to_value(unmanaged_wire("h", 5, None, None, None, Some(started))).unwrap();
        assert_eq!(v["started"], serde_json::to_value(started).unwrap(), "{v}");
    }

    #[test]
    fn an_orphan_since_belongs_to_its_process_attempt() {
        let t0 = "2026-01-01T00:00:00Z"
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap();
        let first = crate::state::Orphan {
            host: "h".into(),
            pid: 42,
            cwd: None,
            why: "worktree gone".into(),
            since: t0,
            started: t0,
        };
        let now = t0 + chrono::Duration::minutes(10);
        assert_eq!(Host::orphan_since(Some(&first), Some(t0), now), t0);
        assert_eq!(
            Host::orphan_since(Some(&first), Some(t0 + chrono::Duration::minutes(1)), now),
            now,
            "a reused pid starts a new evidence window"
        );
        assert_eq!(Host::orphan_since(Some(&first), None, now), now);
    }

    #[test]
    fn login_dirs_are_appended_once_after_the_hosts_own() {
        let got = with_missing_dirs(
            std::ffi::OsStr::new("/home/u/.local/bin:/usr/bin"),
            std::ffi::OsStr::new("/usr/bin:/a::/home/u/.local/bin"),
        );
        assert_eq!(got, std::ffi::OsStr::new("/home/u/.local/bin:/usr/bin:/a"));
    }

    #[tokio::test]
    async fn login_shell_path_reads_the_last_line_of_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let sh = dir.path().join("fakesh");
        crate::write_script(&sh, "#!/bin/sh\necho banner\nprintf '\\n/x/bin:/y/bin'\n");
        assert_eq!(
            login_shell_path(sh.as_os_str()).await,
            Some(std::ffi::OsString::from("/x/bin:/y/bin"))
        );
    }

    #[test]
    fn path_gains_missing_system_dirs_at_the_end() {
        let got = path_with_system_dirs(std::ffi::OsStr::new("/opt/x/bin:/usr/bin"));
        assert_eq!(
            got,
            std::ffi::OsStr::new("/opt/x/bin:/usr/bin:/usr/local/bin:/bin:/usr/sbin:/sbin")
        );
    }

    #[test]
    fn path_keeps_its_order_and_adds_each_dir_once() {
        let once = path_with_system_dirs(std::ffi::OsStr::new("/sbin:/a:/usr/sbin"));
        let twice = path_with_system_dirs(&once);
        assert_eq!(once, twice, "a second pass adds nothing");
        let s = once.to_string_lossy().to_string();
        assert!(s.starts_with("/sbin:/a:/usr/sbin:"), "{s}");
        assert_eq!(
            s.matches("/sbin").count(),
            2,
            "/sbin once, /usr/sbin once: {s}"
        );
    }

    #[test]
    fn unset_path_gets_the_system_dirs() {
        let got = path_with_system_dirs(std::ffi::OsStr::new(""));
        assert_eq!(
            got,
            std::ffi::OsStr::new("/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
        );
    }

    /// herdr 0.9.5's `agent.get` for a named pane back at its shell, verbatim from #402 (paths
    /// and titles elided).
    pub(crate) const AT_SHELL: &str = r#"{"agent":{"agent_status":"idle","cwd":"…","focused":false,"foreground_cwd":"…","name":"coordinator","pane_id":"w51:p1","revision":9,"terminal_title":"…","workspace_id":"w51"},"type":"agent_info"}"#;

    /// A herdr stand-in: one pane `w:1` with one agent `a`, speaking the same NDJSON socket API.
    #[derive(Default)]
    pub(crate) struct FakeHerdr {
        status: Mutex<String>,
        pub(super) prompts: Mutex<Vec<String>>,
        /// The `(target, text)` of each `agent.prompt`.
        pub(super) prompted: Mutex<Vec<(String, String)>>,
        /// The `target` of each `agent.read`.
        pub(super) reads: Mutex<Vec<String>>,
        /// How long `agent.read` and `pane.process_info` take to answer, in ms.
        pub(super) delay: Mutex<u64>,
        /// `agent.prompt` takes the text and hangs up without answering.
        pub(super) hangup: Mutex<bool>,
        /// `agent.prompt` answers with an error.
        pub(super) refuse: Mutex<bool>,
        /// How long `agent.prompt` takes to answer, in ms.
        pub(super) prompt_delay: Mutex<u64>,
        /// `agent.read` answers with an error.
        pub(super) unreadable: Mutex<bool>,
        /// The same for a read that asks for the styles, alone.
        pub(super) unstyled: Mutex<bool>,
        /// What `agent.read` shows; a prompt is appended to it when `echo` is set.
        pub(super) screen: Mutex<String>,
        pub(super) echo: Mutex<bool>,
        subs: tokio::sync::Mutex<Vec<OwnedWriteHalf>>,
        /// The `(target, name)` of each `agent.rename`.
        pub(super) renames: Mutex<Vec<(String, String)>>,
        /// pane -> the name `agent.get` gives it, which `agent.rename` changes; a pane not here
        /// is always `a`.
        pub(super) names: Mutex<HashMap<String, String>>,
        /// The `(target, keys)` of each `agent.send_keys`.
        pub(super) keys: Mutex<Vec<(String, Value)>>,
        /// `agent.rename` answers with an error.
        pub(super) refuse_rename: Mutex<bool>,
        /// The panes `pane.get` no longer has.
        pub(super) closed_panes: Mutex<HashSet<String>>,
        /// `workspace.get`: id -> label; absent answers `workspace_not_found`.
        pub(super) workspaces: Mutex<HashMap<String, String>>,
        /// The `(workspace_id, label)` of each `workspace.rename`.
        pub(super) ws_renames: Mutex<Vec<(String, String)>>,
        /// What `agent.list` lists.
        pub(super) list: Mutex<Vec<Value>>,
        /// How long `agent.list` takes to answer, in ms; its rows are already chosen.
        pub(super) list_delay: Mutex<u64>,
        /// `agent.list` answers `{}`, with no agents array.
        pub(super) list_bare: std::sync::Mutex<bool>,
        /// How many `agent.list` calls arrived.
        pub(super) list_calls: Mutex<usize>,
        /// The agent left: `agent.get` describes the named pane at its shell, as herdr 0.9.5
        /// does (#402).
        pub(super) left: Mutex<bool>,
        /// `agent.get` fails, as when herdr cannot read the pane.
        pub(super) blind: Mutex<bool>,
        /// `agent.get` finds no agent: a shell that names none.
        pub(super) no_agent: Mutex<bool>,
        /// `pane.process_info` fails, as when herdr cannot list the pane's processes.
        pub(super) info_fails: Mutex<bool>,
        /// Panes with no agent: `pane.list` names them and `agent.list` does not, as herdr.
        pub(super) bare: Mutex<Vec<Value>>,
        /// The pid of a `claude` in front of each pane's shell, for `pane.process_info`.
        pub(super) front: Mutex<Option<u64>>,
        /// The `claude` of `front` runs under another command, which leads the group.
        pub(super) wrapped: Mutex<bool>,
        /// pane → `shell_pid` for `pane.process_info`.
        pub(super) shell_pids: Mutex<HashMap<String, u64>>,
        /// What `worktree.list` lists.
        pub(super) worktrees: Mutex<Vec<Value>>,
        /// Each `pane.close` target.
        pub(super) closed: Mutex<Vec<String>>,
        /// The workspaces made and not closed: a workspace's pane, and whether an agent is in it.
        pub(super) rooms: Mutex<std::collections::BTreeMap<String, bool>>,
        pub(super) made: Mutex<usize>,
        /// What an `agent.start` does.
        pub(super) start: Mutex<FakeStart>,
        /// How long the answer to an `agent.start` takes.
        pub(super) start_takes: Mutex<Duration>,
        /// A call that is carried out and never answered.
        pub(super) unanswered: Mutex<Option<&'static str>>,
        /// The next call of this method is carried out, and hung up on without an answer.
        pub(super) dropped: Mutex<Option<&'static str>>,
        /// Panes that were closed, besides those of a workspace the host closed.
        pub(super) shut: Mutex<Vec<String>>,
        /// What `pane.get` says of a closed pane, instead of the code for it.
        pub(super) pane_get: Mutex<Option<FakePane>>,
        /// The parameters of each `agent.start`.
        pub(super) starts: Mutex<Vec<Value>>,
        /// Each pane something was typed into, by whatever call.
        pub(super) typed: Mutex<Vec<String>>,
        /// `agent.rename` with no name: the panes whose name was taken away.
        pub(super) freed: Mutex<Vec<String>>,
    }

    pub(super) type FakePane = std::result::Result<Value, &'static str>;

    #[derive(Default, Clone, Copy, PartialEq)]
    pub(super) enum FakeStart {
        #[default]
        Works,
        Fails,
        /// It is never answered, and nothing runs.
        Silent,
        /// The old pane still has the name, until it is taken away.
        Named,
        /// It works, and the program is gone again after the first look at it.
        Fleeting,
    }

    /// How the stand-in answers. The host gives a call up at its time limit and hangs up, so an
    /// answer may find nobody there: that is no failure of the stand-in. Any other error is.
    trait Answer {
        async fn answer(&mut self, said: &[u8]);
    }

    impl<W: tokio::io::AsyncWrite + Unpin> Answer for W {
        async fn answer(&mut self, said: &[u8]) {
            use std::io::ErrorKind::{BrokenPipe, ConnectionReset};
            match self.write_all(said).await {
                Err(e) if !matches!(e.kind(), BrokenPipe | ConnectionReset) => {
                    panic!("the stand-in cannot answer: {e}")
                }
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn the_stand_in_answers_one_who_hung_up_without_a_panic() {
        let (theirs, mut ours) = tokio::net::UnixStream::pair().unwrap();
        drop(theirs);
        ours.answer(b"{}\n").await;
    }

    impl FakeHerdr {
        /// The calls about a workspace the host makes, and its pane.
        fn room(&self, req: &Value) -> Option<std::result::Result<Value, &'static str>> {
            let p = &req["params"];
            let method = req["method"].as_str().unwrap();
            let pane = p["target"].as_str().or(p["pane_id"].as_str());
            let pane = pane.unwrap_or_default().to_string();
            let types = [
                "pane.send_input",
                "pane.send_keys",
                "agent.prompt",
                "agent.send_keys",
            ];
            if types.contains(&method) || method == "agent.start" {
                self.typed.lock().unwrap().push(pane.clone());
            }
            let mut rooms = self.rooms.lock().unwrap();
            Some(match method {
                "workspace.create" => {
                    let mut made = self.made.lock().unwrap();
                    *made += 1;
                    let (id, pane) = (format!("n{made}"), format!("n{made}:p1"));
                    rooms.insert(pane.clone(), false);
                    Ok(
                        json!({ "workspace": { "workspace_id": id }, "root_pane": { "pane_id": pane } }),
                    )
                }
                "workspace.close" => {
                    let id = p["workspace_id"].as_str().unwrap();
                    match rooms.remove(&format!("{id}:p1")) {
                        Some(_) => Ok(json!({})),
                        None => Err("workspace_not_found"),
                    }
                }
                "agent.rename" if p["name"].is_null() => {
                    self.freed.lock().unwrap().push(pane);
                    Ok(json!({}))
                }
                "agent.start" => {
                    self.starts.lock().unwrap().push(p.clone());
                    match *self.start.lock().unwrap() {
                        FakeStart::Named if self.freed.lock().unwrap().is_empty() => {
                            return Some(Err("agent_name_taken"));
                        }
                        FakeStart::Works | FakeStart::Named | FakeStart::Fleeting => {
                            rooms.insert(pane, true);
                            Ok(json!({}))
                        }
                        FakeStart::Fails | FakeStart::Silent => Err("no_such_program"),
                    }
                }
                _ => {
                    let made = pane.starts_with('n') && pane.ends_with(":p1");
                    let closed = made && !rooms.contains_key(&pane)
                        || self.shut.lock().unwrap().contains(&pane);
                    if closed {
                        // As herdr 0.9.5: `agent.get` says no more of it than of a shell.
                        let said = self.pane_get.lock().unwrap().clone();
                        return Some(match (method, said) {
                            ("agent.get", _) => Err("agent_not_found"),
                            ("pane.get", Some(said)) => said,
                            _ => Err("pane_not_found"),
                        });
                    }
                    let runs = *rooms.get(&pane)?;
                    match method {
                        "agent.get" if !runs => Err("agent_not_found"),
                        "agent.get" => Ok(json!({ "agent": { "pane_id": pane, "name": "a",
                            "agent_status": "idle", "agent": "claude" } })),
                        "pane.get" => Ok(json!({ "pane": { "pane_id": pane } })),
                        "pane.process_info" => {
                            let front = if runs { 999_999_998 } else { 999_999_997 };
                            if *self.start.lock().unwrap() == FakeStart::Fleeting {
                                rooms.insert(pane, false);
                            }
                            Ok(json!({ "process_info": { "shell_pid": 999_999_997,
                                "foreground_process_group_id": front } }))
                        }
                        "pane.send_input" | "pane.send_keys" | "pane.wait_for_output" => {
                            Ok(json!({}))
                        }
                        _ => return None,
                    }
                }
            })
        }

        pub(super) async fn set(&self, status: &str) {
            *self.status.lock().unwrap() = status.into();
            let ev = json!({ "event": "pane.agent_status_changed", "data": {
                "agent": "claude", "agent_status": status, "pane_id": "w:1", "workspace_id": "w" } });
            for w in self.subs.lock().await.iter_mut() {
                let _ = w.write_all(format!("{ev}\n").as_bytes()).await;
            }
        }

        async fn serve(self: Arc<Self>, listener: UnixListener) {
            loop {
                let (s, _) = listener.accept().await.unwrap();
                let fake = self.clone();
                tokio::spawn(async move {
                    let (rd, mut wr) = s.into_split();
                    let Ok(Some(line)) = BufReader::new(rd).lines().next_line().await else {
                        return;
                    };
                    let req: Value = serde_json::from_str(&line).unwrap();
                    let reply =
                        |result: Value| format!("{}\n", json!({ "id": "fleet", "result": result }));
                    if let Some(said) = fake.room(&req) {
                        let silent = *fake.start.lock().unwrap() == FakeStart::Silent;
                        let unanswered = *fake.unanswered.lock().unwrap();
                        if silent && req["method"] == "agent.start"
                            || unanswered.is_some_and(|m| req["method"] == m)
                        {
                            std::future::pending::<()>().await;
                        }
                        if req["method"] == "agent.start" {
                            let takes = *fake.start_takes.lock().unwrap();
                            tokio::time::sleep(takes).await;
                        }
                        let dropped = fake
                            .dropped
                            .lock()
                            .unwrap()
                            .take_if(|m| req["method"] == *m);
                        if dropped.is_some() {
                            return;
                        }
                        let said = match said {
                            Ok(result) => reply(result),
                            Err(code) => format!(
                                "{}\n",
                                json!({ "id": "fleet", "error": { "code": code,
                                    "message": "candidates: terminal_id=t pane_id=w:1 status=Idle" } })
                            ),
                        };
                        wr.answer(said.as_bytes()).await;
                        return;
                    }
                    match req["method"].as_str().unwrap() {
                        "events.subscribe" => {
                            wr.answer(reply(json!({ "type": "subscription_started" })).as_bytes())
                                .await;
                            fake.subs.lock().await.push(wr);
                        }
                        "agent.get" if *fake.blind.lock().unwrap() => {
                            wr.answer(
                                format!(
                                    "{}\n",
                                    json!({ "id": "fleet", "error": {
                                        "code": "unreadable", "message": "the pane cannot be read" } })
                                )
                                .as_bytes(),
                            ).await;
                        }
                        "agent.get" if *fake.no_agent.lock().unwrap() => {
                            wr.answer(
                                format!(
                                    "{}\n",
                                    json!({ "id": "fleet", "error": {
                                        "code": "agent_not_found", "message": "no agent" } })
                                )
                                .as_bytes(),
                            )
                            .await;
                        }
                        "agent.get" if *fake.left.lock().unwrap() => {
                            wr.answer(reply(serde_json::from_str(AT_SHELL).unwrap()).as_bytes())
                                .await;
                        }
                        "agent.get" => {
                            let status = fake.status.lock().unwrap().clone();
                            let target = req["params"]["target"].as_str().unwrap_or_default();
                            let name = fake.names.lock().unwrap().get(target).cloned();
                            let name = name.unwrap_or_else(|| "a".into());
                            let agent = json!({ "name": name, "agent": "claude", "agent_status": status, "pane_id": "w:1" });
                            wr.answer(reply(json!({ "agent": agent })).as_bytes()).await;
                        }
                        "agent.read" => {
                            fake.reads
                                .lock()
                                .unwrap()
                                .push(req["params"]["target"].as_str().unwrap().into());
                            let text = fake.screen.lock().unwrap().clone();
                            let delay = *fake.delay.lock().unwrap();
                            tokio::time::sleep(Duration::from_millis(delay)).await;
                            let styled = req["params"]["format"] == "ansi";
                            let answer = if *fake.unreadable.lock().unwrap()
                                || styled && *fake.unstyled.lock().unwrap()
                            {
                                format!(
                                    "{}\n",
                                    json!({ "id": req["id"], "error": { "code": "x", "message": ERROR_WORDS } })
                                )
                            } else {
                                // As herdr: only a styled read has the colours.
                                let text = if styled {
                                    text
                                } else {
                                    crate::program::screen::plain(&text)
                                };
                                reply(json!({ "type": "pane_read", "read": { "text": text } }))
                            };
                            wr.answer(answer.as_bytes()).await;
                        }
                        "agent.prompt" => {
                            let text: String = req["params"]["text"].as_str().unwrap().into();
                            if *fake.echo.lock().unwrap() {
                                fake.screen.lock().unwrap().push_str(&format!("\n> {text}"));
                            }
                            let to = req["params"]["target"].as_str().unwrap_or_default();
                            fake.prompted
                                .lock()
                                .unwrap()
                                .push((to.into(), text.clone()));
                            fake.prompts.lock().unwrap().push(text);
                            if *fake.hangup.lock().unwrap() {
                                return;
                            }
                            let slow = *fake.prompt_delay.lock().unwrap();
                            tokio::time::sleep(Duration::from_millis(slow)).await;
                            let answer = if *fake.refuse.lock().unwrap() {
                                format!(
                                    "{}\n",
                                    json!({ "id": req["id"], "error": { "code": "x", "message": ERROR_WORDS } })
                                )
                            } else {
                                reply(json!({ "agent": { "agent_status": "working" } }))
                            };
                            wr.answer(answer.as_bytes()).await;
                        }
                        "agent.send_keys" => {
                            let p = &req["params"];
                            fake.keys
                                .lock()
                                .unwrap()
                                .push((p["target"].as_str().unwrap().into(), p["keys"].clone()));
                            wr.answer(reply(json!({})).as_bytes()).await;
                        }
                        "agent.rename" => {
                            let p = &req["params"];
                            fake.renames.lock().unwrap().push((
                                p["target"].as_str().unwrap().into(),
                                p["name"].as_str().unwrap().into(),
                            ));
                            let answer = if *fake.refuse_rename.lock().unwrap() {
                                format!(
                                    "{}\n",
                                    json!({ "id": req["id"], "error": { "code": "x", "message": "no" } })
                                )
                            } else {
                                let mut names = fake.names.lock().unwrap();
                                if let Some(n) = names.get_mut(p["target"].as_str().unwrap()) {
                                    *n = p["name"].as_str().unwrap().into();
                                }
                                reply(json!({ "type": "ok" }))
                            };
                            wr.answer(answer.as_bytes()).await;
                        }
                        "workspace.get" => {
                            let id = req["params"]["workspace_id"].as_str().unwrap_or("");
                            let got = fake.workspaces.lock().unwrap().get(id).cloned();
                            let answer = match got {
                                Some(label) => reply(json!({
                                    "type": "workspace_info",
                                    "workspace": { "workspace_id": id, "label": label }
                                })),
                                None => format!(
                                    "{}\n",
                                    json!({ "id": req["id"], "error": { "code": "workspace_not_found", "message": "no" } })
                                ),
                            };
                            wr.answer(answer.as_bytes()).await;
                        }
                        "workspace.rename" => {
                            let p = &req["params"];
                            let id = p["workspace_id"].as_str().unwrap().to_string();
                            let label = p["label"].as_str().unwrap().to_string();
                            if let Some(w) = fake.workspaces.lock().unwrap().get_mut(&id) {
                                *w = label.clone();
                            }
                            fake.ws_renames.lock().unwrap().push((id, label));
                            wr.answer(reply(json!({ "type": "workspace_info" })).as_bytes())
                                .await;
                        }
                        "pane.list" => {
                            let mut panes = fake.list.lock().unwrap().clone();
                            panes.extend(fake.bare.lock().unwrap().clone());
                            wr.answer(
                                reply(json!({ "type": "pane_list", "panes": panes })).as_bytes(),
                            )
                            .await;
                        }
                        "agent.list" => {
                            *fake.list_calls.lock().unwrap() += 1;
                            let agents = fake.list.lock().unwrap().clone();
                            let delay = *fake.list_delay.lock().unwrap();
                            tokio::time::sleep(Duration::from_millis(delay)).await;
                            let list = if *fake.list_bare.lock().unwrap() {
                                json!({})
                            } else {
                                json!({ "type": "agent_list", "agents": agents })
                            };
                            wr.answer(reply(list).as_bytes()).await;
                        }
                        "ping" => {
                            let pong = json!({ "type": "pong", "protocol": HERDR_PROTOCOL });
                            wr.answer(reply(pong).as_bytes()).await;
                        }
                        "pane.process_info" => {
                            if *fake.info_fails.lock().unwrap() {
                                let e = json!({ "id": "fleet", "error": { "code": "x", "message": ERROR_WORDS } });
                                wr.answer(format!("{e}\n").as_bytes()).await;
                                return;
                            }
                            let pane = req["params"]["pane_id"].as_str().unwrap_or_default();
                            let pid = fake.shell_pids.lock().unwrap().get(pane).copied();
                            let delay = *fake.delay.lock().unwrap();
                            tokio::time::sleep(Duration::from_millis(delay)).await;
                            let mut info = json!({ "shell_pid": pid });
                            info["foreground_process_group_id"] = json!(pid);
                            if let Some(front) = *fake.front.lock().unwrap() {
                                info["foreground_process_group_id"] = json!(front);
                                info["foreground_processes"] = if *fake.wrapped.lock().unwrap() {
                                    json!([{ "pid": front, "argv": ["sh"] },
                                        { "pid": front + 1, "argv": ["claude"] }])
                                } else {
                                    json!([{ "pid": front, "argv": ["claude"] }])
                                };
                            }
                            wr.answer(
                                reply(json!({ "type": "pane_process_info",
                                        "process_info": info }))
                                .as_bytes(),
                            )
                            .await;
                        }
                        "pane.close" => {
                            let pane = req["params"]["pane_id"].as_str().unwrap_or_default();
                            fake.closed.lock().unwrap().push(pane.into());
                            wr.answer(reply(json!({ "type": "ok" })).as_bytes()).await;
                        }
                        "workspace.list" => {
                            let all: Vec<Value> = fake
                                .workspaces
                                .lock()
                                .unwrap()
                                .iter()
                                .map(|(id, label)| json!({ "workspace_id": id, "label": label }))
                                .collect();
                            wr.answer(
                                reply(json!({ "type": "workspace_list", "workspaces": all }))
                                    .as_bytes(),
                            )
                            .await;
                        }
                        "worktree.list" => {
                            let wts = fake.worktrees.lock().unwrap().clone();
                            wr.answer(
                                reply(json!({ "type": "worktree_list", "worktrees": wts }))
                                    .as_bytes(),
                            )
                            .await;
                        }
                        "pane.get" => {
                            let pane = req["params"]["pane_id"].as_str().unwrap_or_default();
                            let answer = if fake.closed_panes.lock().unwrap().contains(pane) {
                                json!({ "id": "fleet", "error": {
                                    "code": "pane_not_found", "message": "no such pane" } })
                            } else {
                                json!({ "id": "fleet", "result": { "pane": { "pane_id": pane } } })
                            };
                            wr.answer(format!("{answer}\n").as_bytes()).await;
                        }
                        m => panic!("unexpected herdr call {m}"),
                    }
                });
            }
        }
    }

    /// What the fake's refusals say: an error's words, which no report may quote.
    pub(super) const ERROR_WORDS: &str = "MARKER-from-the-error";

    /// A host on a fake herdr, with a hub that is down: its writes go to the spool and replica.
    pub(super) async fn host_on_fake(dir: &Path, status: &str) -> (Arc<Host>, Arc<FakeHerdr>, u64) {
        host_on_fake_msg(dir, status, "FYI", 0).await
    }
    /// As `host_on_fake`, the one queued message being a `kind` sent `age_h` hours ago.
    pub(super) async fn host_on_fake_msg(
        dir: &Path,
        status: &str,
        kind: &str,
        age_h: i64,
    ) -> (Arc<Host>, Arc<FakeHerdr>, u64) {
        host_on_fake_prog(dir, status, kind, age_h, "claude", ("> ", true)).await
    }
    /// As `host_on_fake_msg`, the agent being a `program` (`claude`, `devin`).
    pub(super) async fn host_on_fake_prog(
        dir: &Path,
        status: &str,
        kind: &str,
        age_h: i64,
        program: &str,
        (screen, echo): (&str, bool),
    ) -> (Arc<Host>, Arc<FakeHerdr>, u64) {
        let (host, fake, epoch) = fake_host(dir, status, program, (screen, echo)).await;
        // The sender is an agent of this hub.
        let lead = coordinator_role("agent:h/s/lead").into_event();
        host.replica.lock().unwrap().append(&lead).unwrap();
        let mut msg = tell(kind).into_event();
        msg.ts -= chrono::Duration::hours(age_h);
        host.replica.lock().unwrap().append(&msg).unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        (host, fake, epoch)
    }

    /// The watcher's catch-up read of herdr may still be on its way when `fake_host` returns,
    /// and lands as herdr's word over whatever the test has set since (#1603). It is behind once
    /// events sent after it are handled. By way of `blocked`, at which nothing is rung.
    pub(super) async fn caught_up(host: &Arc<Host>, fake: &FakeHerdr, status: (&str, AgentState)) {
        for (say, want) in [("blocked", AgentState::Blocked), status] {
            fake.set(say).await;
            assert!(
                until(|| host.view().unwrap().state.agents["agent:h/s/a"].state == want).await,
                "the watcher did not report {say}"
            );
        }
    }

    /// A tell from `lead` to `a`, as `agent-fleet tell` writes it.
    pub(super) fn tell(kind: &str) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/lead".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/a".into(),
                kind: kind.into(),
                reference: "x".into(),
                text: "hi".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        )
    }

    /// The root-coordinator role event for `root`.
    pub(super) fn coordinator_role(root: &str) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: root.into(),
            },
            "p",
            Known::AgentRole(AgentRole {
                agent: root.into(),
                level: Some(Level::RootCoordinator),
                lead: None,
                domain: None,
            }),
        )
    }

    /// A host on a fake herdr whose one pane `w:1` holds agent `a`, a `program`; no delivery loop yet.
    pub(super) async fn fake_host(
        dir: &Path,
        status: &str,
        program: &str,
        screen_echo: (&str, bool),
    ) -> (Arc<Host>, Arc<FakeHerdr>, u64) {
        fake_host_cfg(dir, status, program, screen_echo, None).await
    }

    /// As `fake_host`, with a machine config dir for fleet.toml-driven host behavior.
    pub(super) async fn fake_host_cfg(
        dir: &Path,
        status: &str,
        program: &str,
        screen_echo: (&str, bool),
        config_dir: Option<PathBuf>,
    ) -> (Arc<Host>, Arc<FakeHerdr>, u64) {
        let roomy = crate::sweep::roomy_fs;
        fake_host_fs(dir, status, program, screen_echo, config_dir, roomy).await
    }

    /// As `fake_host`, with a hub that answers.
    pub(crate) async fn fake_host_with_hub(dir: &Path) -> (Arc<Host>, Arc<FakeHerdr>) {
        let hub = crate::hub::Hub::new(Store::open(&dir.join("hub.db")).unwrap()).unwrap();
        let app = crate::hub::router(hub, "t".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let roomy = crate::sweep::roomy_fs;
        let at = (dir, url.as_str());
        let (host, fake, _) = fake_host_at(at, "idle", "claude", ("> ", true), None, roomy).await;
        (host, fake)
    }

    /// As `fake_host_cfg`, reading free space with `fs`.
    pub(super) async fn fake_host_fs(
        dir: &Path,
        status: &str,
        program: &str,
        screen_echo: (&str, bool),
        config_dir: Option<PathBuf>,
        fs: crate::sweep::FsReader,
    ) -> (Arc<Host>, Arc<FakeHerdr>, u64) {
        let nobody = (dir, "http://127.0.0.1:1");
        fake_host_at(nobody, status, program, screen_echo, config_dir, fs).await
    }

    pub(crate) async fn fake_host_at(
        (dir, hub): (&Path, &str),
        status: &str,
        program: &str,
        (screen, echo): (&str, bool),
        config_dir: Option<PathBuf>,
        fs: crate::sweep::FsReader,
    ) -> (Arc<Host>, Arc<FakeHerdr>, u64) {
        let sock = dir.join("herdr.sock");
        let fake = Arc::new(FakeHerdr::default());
        *fake.status.lock().unwrap() = status.into();
        *fake.screen.lock().unwrap() = screen.into();
        *fake.echo.lock().unwrap() = echo;
        tokio::spawn(fake.clone().serve(UnixListener::bind(&sock).unwrap()));
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            // As `agent-fleet host` builds it: a test that writes a seat file first gets both.
            mux: crate::mux::Mux::herdr(sock).with_seat(dir, "s", "i"),
            replica: dir.join("replica.db"),
            data_dir: dir.to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let client = Client::new(hub, "t".into(), dir.join("spool.jsonl"));
        let mut host = Host::new(cfg, client, Store::open(&dir.join("replica.db")).unwrap());
        host.fs = fs;
        let host = Arc::new(host);
        let info = json!({ "name": "a", "agent": program, "agent_status": status });
        let epoch = host.agent_up("w:1", &info).await;
        host.watch_pane("w:1".into(), epoch);
        for _ in 0..100 {
            if !fake.subs.lock().await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (host, fake, epoch)
    }

    /// A host whose replica holds a tell sent 1 h ago and delivered `ago_min` minutes ago after
    /// `rings` deliveries, then `read` by `a` if set; the delivery loop runs.
    pub(super) async fn host_with_delivered(
        dir: &Path,
        status: &str,
        ago_min: i64,
        rings: u32,
        read: bool,
    ) -> (Arc<Host>, Arc<FakeHerdr>) {
        host_with_delivered_kind(dir, status, ago_min, rings, read, "claude", true, "ASK").await
    }
    /// As `host_with_delivered`, the agent being a `program` and the tell a `kind`; `managed`
    /// gives it a role chained to a root (without one the pane is outside the fleet tree).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn host_with_delivered_kind(
        dir: &Path,
        status: &str,
        ago_min: i64,
        rings: u32,
        read: bool,
        program: &str,
        managed: bool,
        kind: &str,
    ) -> (Arc<Host>, Arc<FakeHerdr>) {
        let (host, fake, _) = fake_host(dir, status, program, ("> ", true)).await;
        let now = chrono::Utc::now();
        let mut sent = tell(kind).into_event();
        sent.ts = now - chrono::Duration::hours(1);
        // The first ring is still in the scrollback: that is no proof it was read.
        *fake.screen.lock().unwrap() = format!("{} (event {})\n> ", "old ring", sent.id);
        let mut log = vec![sent.clone()];
        let actor = |id: &str, kind| Actor {
            kind,
            id: id.into(),
        };
        if managed {
            for (agent, level, lead) in [
                ("agent:h/s/a", Level::Implementer, Some("agent:h/s/lead")),
                ("agent:h/s/lead", Level::RootCoordinator, None),
            ] {
                log.push(
                    Envelope::new(
                        actor(agent, ActorKind::Agent),
                        "p",
                        Known::AgentRole(AgentRole {
                            agent: agent.into(),
                            level: Some(level),
                            lead: lead.map(Into::into),
                            domain: None,
                        }),
                    )
                    .into_event(),
                );
            }
        }
        for _ in 0..rings {
            let mut d = Envelope::new(
                actor("host:h", ActorKind::Host),
                "p",
                Known::MsgDelivered(MsgDelivered {
                    to: "agent:h/s/a".into(),
                    observed: AgentState::Working,
                    rung: None,
                    attempts: Some(1),
                    ack: true,
                    session: None,
                    taken: false,
                }),
            )
            .re(&sent.id)
            .into_event();
            d.ts = now - chrono::Duration::minutes(ago_min);
            log.push(d);
        }
        if read {
            let mut r = Envelope::new(
                actor("agent:h/s/a", ActorKind::Agent),
                "p",
                Known::MsgRead(MsgRead {}),
            )
            .re(&sent.id)
            .into_event();
            r.ts = now - chrono::Duration::minutes(ago_min - 1);
            log.push(r);
        }
        for e in &log {
            host.replica.lock().unwrap().append(e).unwrap();
        }
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        (host, fake)
    }

    pub(super) fn agent_info(name: &str, status: &str, session: &str) -> Value {
        json!({ "name": name, "agent": "claude", "agent_status": status,
            "agent_session": { "value": session } })
    }

    /// Makes every write of this host fail (no hub, no spool), or stops doing so.
    pub(super) fn break_writes(dir: &Path, broken: bool) {
        let spool = dir.join("spool.jsonl");
        if broken {
            let _ = std::fs::remove_file(&spool);
            std::fs::create_dir(&spool).unwrap();
        } else {
            std::fs::remove_dir(&spool).unwrap();
        }
    }

    pub(super) fn types(host: &Host) -> Vec<String> {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .map(|e| match &e.body {
                Body::Known(k) => k.type_name().to_string(),
                Body::Unknown(_) => "?".into(),
            })
            .collect()
    }

    pub(super) fn observed(host: &Host) -> Vec<AgentState> {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgDelivered(d)) => Some(d.observed),
                _ => None,
            })
            .collect()
    }

    pub(crate) const DIALOG: &str = "Bash command\n  rm -rf build\n\nDo you want to proceed?\n❯ 1. Yes\n  2. No, and tell Claude what to do differently\n\nEsc to cancel";

    #[tokio::test]
    async fn a_screen_verdict_from_a_state_herdr_has_left_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "devin", ("", false)).await;
        let state = |h: &Arc<Host>| h.view().unwrap().state.agents["agent:h/s/a"].state;
        let (pane, epoch) = {
            let panes = host.panes.read();
            let (p, l) = panes.agents().next().unwrap();
            (p.clone(), l.epoch)
        };
        host.observe_from(&pane, epoch, Some(AgentState::Idle), AgentState::Blocked)
            .await;
        assert_eq!(state(&host), AgentState::Working);
        host.observe_from(&pane, epoch, Some(AgentState::Working), AgentState::Blocked)
            .await;
        assert_eq!(state(&host), AgentState::Blocked);
    }

    /// A Devin screen with `above` over its input box holding `input`.
    pub(super) fn devin_screen(above: &str, input: &str) -> String {
        let r = "─".repeat(60);
        format!(
            "{above}\n{r}\n❭ {input}\n{r}\nSWE-2.1 Medium · bypass   Context: 1k / 262k tokens (1%)\n"
        )
    }

    /// #2173: the coordinator in a T3 Code chat hears of a card once, and not while its thread
    /// waits for an answer.
    #[tokio::test]
    async fn a_card_reaches_a_t3code_coordinator_once_and_never_over_an_open_question() {
        let dir = tempfile::tempdir().unwrap();
        let (t3, status, seen) = crate::mux::signed_out(dir.path()).await;
        let host = Arc::new(Host::new(
            Config {
                host: "h".into(),
                session: "s".into(),
                // As every host has it: behind the joined port.
                mux: crate::mux::Mux::T3Code(t3.clone()).with_seat(dir.path(), "s", "i"),
                replica: dir.path().join("replica.db"),
                data_dir: dir.path().to_path_buf(),
                repos: Vec::new(),
                checkouts: Default::default(),
                config_dir: None,
                locks: Vec::new(),
                heavy_root: None,
                lower: false,
                stall_min: 15,
                waiting_min: 10,
                stuck_act: false,
                scratch: None,
            },
            Client::new(
                "http://127.0.0.1:1",
                "t".into(),
                dir.path().join("spool.jsonl"),
            ),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        let made = t3
            .call("workspace.create", json!({"cwd": "/trees/a"}))
            .await
            .unwrap();
        let pane = made["root_pane"]["pane_id"].as_str().unwrap().to_string();
        let start =
            json!({"pane_id": pane, "name": "a", "kind": "claude", "args": ["--model", "m"]});
        t3.call("agent.start", start).await.unwrap();
        t3.call("agent.prompt", json!({"target": "a", "text": "brief"}))
            .await
            .unwrap();
        *status.lock().unwrap() = "waiting";
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "blocked" });
        host.agent_up(&pane, &info).await;
        let root = host
            .view()
            .unwrap()
            .state
            .agents
            .keys()
            .next()
            .unwrap()
            .clone();
        let actor = |id: &str| Actor {
            kind: ActorKind::Agent,
            id: id.into(),
        };
        let role = Known::AgentRole(crate::event::AgentRole {
            agent: root.clone(),
            level: Some(crate::event::Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        tests::put(&host, actor(&root), role);
        // An asker with a role: its question is the person's, and the coordinator is shown it.
        let role = Known::AgentRole(crate::event::AgentRole {
            agent: "agent:h/s/dev".into(),
            level: Some(crate::event::Level::ImplementationLead),
            lead: None,
            domain: None,
        });
        tests::put(&host, actor("agent:h/s/dev"), role);
        let card = serde_json::from_value(json!({"question": "ship it?"})).unwrap();
        let ago = chrono::Utc::now() - chrono::Duration::minutes(1);
        tests::put_at(&host, actor("agent:h/s/dev"), Known::AskRaised(card), ago);
        let sends = || {
            let seen = seen.lock().unwrap();
            let texts = seen.iter().filter(|(n, _)| n == "t3_thread_send");
            texts
                .map(|(_, a)| a["message"].as_str().unwrap_or_default().to_string())
                .filter(|t| t.contains("ship it?"))
                .count()
        };
        let cards = || host.view().unwrap().state.cards.len();
        tokio::spawn(host.clone().delivery_loop());
        for _ in 0..3 {
            host.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        assert_eq!((cards(), sends()), (1, 0), "held over the question");
        let kinds = || {
            let all = host.replica.lock().unwrap().all().unwrap();
            let kind = |e: &crate::event::Event| match &e.body {
                Body::Known(Known::MsgSent(m)) => Some(m.kind.clone()),
                _ => None,
            };
            all.iter().filter_map(kind).collect::<Vec<_>>()
        };
        assert_eq!(kinds(), ["CARD"], "an open question is nobody's alarm");

        // A thread that does not say: held the same, and heard of once it lasts.
        *status.lock().unwrap() = "unsaid";
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "done" });
        host.agent_up(&pane, &info).await;
        for _ in 0..8 {
            host.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        assert_eq!(sends(), 0);
        // #2566: nobody stands above the coordinator, so the operator is asked, not told into
        // the chat that is held, and the card stays while it is.
        assert_eq!(kinds(), ["CARD"]);
        let held = || {
            let inbox = host.view().unwrap().state.inbox();
            let ours = |c: &str| c.starts_with("box:");
            inbox
                .iter()
                .filter(|c| c.ask.cause.as_deref().is_some_and(ours))
                .count()
        };
        assert_eq!(held(), 1);
        let view = host.view().unwrap();
        let now = chrono::Utc::now() + chrono::Duration::hours(1);
        let told = view.state.card_tell(now, "END").map(|m| m.text);
        assert!(
            !told.is_some_and(|t| t.contains("are held")),
            "the coordinator is not told of its own held box"
        );

        *status.lock().unwrap() = "completed";
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "done" });
        host.agent_up(&pane, &info).await;
        for _ in 0..20 {
            host.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        assert_eq!(sends(), 1, "{:?}", types(&host));
        // The loop may still be waiting for the card's turn to start: its next pass takes it.
        for _ in 0..100 {
            if held() == 0 {
                break;
            }
            host.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        assert_eq!(held(), 0, "the chat takes tells again");
        let cards = kinds().iter().filter(|k| *k == "CARD").count();
        assert_eq!(cards, 1, "written once");
    }

    /// #2157: a run that fails after the spawn leaves T3 Code's thread at rest with no screen.
    #[tokio::test]
    async fn a_t3code_run_that_fails_later_is_idle_with_an_error_that_says_why() {
        let other = tempfile::tempdir().unwrap();
        let (t3, status, _) = crate::mux::signed_out(other.path()).await;
        let mux = crate::mux::Mux::T3Code(t3.clone());
        let host = Arc::new(Host::new(
            Config {
                host: "h".into(),
                session: "s".into(),
                mux: mux.clone(),
                replica: other.path().join("replica.db"),
                data_dir: other.path().to_path_buf(),
                repos: Vec::new(),
                checkouts: Default::default(),
                config_dir: None,
                locks: Vec::new(),
                heavy_root: None,
                lower: false,
                stall_min: 15,
                waiting_min: 10,
                stuck_act: false,
                scratch: None,
            },
            Client::new(
                "http://127.0.0.1:1",
                "t".into(),
                other.path().join("spool.jsonl"),
            ),
            Store::open(&other.path().join("replica.db")).unwrap(),
        ));
        let made = t3
            .call("workspace.create", json!({"cwd": "/trees/a"}))
            .await
            .unwrap();
        let pane = made["root_pane"]["pane_id"].as_str().unwrap().to_string();
        let start =
            json!({"pane_id": pane, "name": "a", "kind": "claude", "args": ["--model", "m"]});
        t3.call("agent.start", start).await.unwrap();
        t3.call("agent.prompt", json!({"target": "a", "text": "brief"}))
            .await
            .unwrap();
        *status.lock().unwrap() = "completed";
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "done" });
        host.agent_up(&pane, &info).await;
        let state = || host.view().unwrap().state.clone();
        let pass = || async { host.run_failures(&state()).await };
        let signals = || types(&host).iter().filter(|t| *t == "agent.signal").count();
        pass().await;
        assert_eq!(signals(), 0, "a finished run is no failure");

        *status.lock().unwrap() = "failed";
        pass().await;
        pass().await;
        assert_eq!(signals(), 1, "once");
        let stop = state().episodes["agent:h/s/a"].clone();
        assert_eq!(stop.cause.kind(), crate::event::StuckCause::Error);
        assert_eq!(stop.detail, crate::mux::SIGNED_OUT);

        // A later run that ended well takes it back.
        *status.lock().unwrap() = "completed";
        pass().await;
        assert!(!state().episodes.contains_key("agent:h/s/a"));
    }

    /// #2891: herdr calls an agy at its file question `done`. The question on its screen
    /// blocks it, and herdr's next `done` does not end that.
    #[tokio::test]
    async fn an_agy_herdr_calls_done_at_its_question_is_blocked_and_stays_so() {
        let dir = tempfile::tempdir().unwrap();
        let asks = "Allow access to this file?\n> 1. Yes\n  2. No\nesc to cancel\n";
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "done", "OK", 0, "agy", (asks, false)).await;
        let state = || host.view().unwrap().state.agents["agent:h/s/a"].clone();
        assert!(until(|| state().state == AgentState::Done).await);
        host.program_screens(&host.view().unwrap().state).await;
        assert_eq!(state().state, AgentState::Blocked);
        let since = state().since;
        for status in ["idle", "done"] {
            fake.set(status).await;
        }
        let info = json!({ "name": "a", "agent": "agy", "agent_status": "done", "pane_id": "w:1" });
        host.agent_up("w:1", &info).await;
        host.program_screens(&host.view().unwrap().state).await;
        let now = state();
        assert_eq!((now.state, now.since), (AgentState::Blocked, since));
    }

    #[tokio::test]
    async fn a_devin_herdr_calls_working_is_blocked_at_a_rate_limit_then_rung_at_its_prompt() {
        // #310: herdr keeps a Devin pane `working` after a rate-limit notice. The screen decides.
        let dir = tempfile::tempdir().unwrap();
        let reset = (chrono::Utc::now() + chrono::Duration::minutes(10)).format("%H:%M");
        let limited = devin_screen(
            &format!(
                " ▲ Something went wrong\n   Reached free model rate limit. Your limit will reset in 10 minutes (at {reset} UTC). Send a message to retry\n"
            ),
            "Ask Devin to build features",
        );
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "devin", (&limited, false)).await;
        caught_up(&host, &fake, ("working", AgentState::Working)).await;
        let state = |h: &Arc<Host>| h.view().unwrap().state.agents["agent:h/s/a"].state;
        host.program_screens(&host.view().unwrap().state).await;
        assert_eq!(state(&host), AgentState::Blocked);
        let v = host.view().unwrap();
        let sig = &v.state.episodes["agent:h/s/a"];
        assert!(matches!(
            sig.cause,
            crate::state::EpisodeCause::RateLimit { .. }
        ));
        assert!(sig.detail.contains(&format!("at {reset} UTC")), "{sig:?}");
        // Once per episode: the next pass adds no second signal.
        host.program_screens(&host.view().unwrap().state).await;
        let n = |h: &Arc<Host>| types(h).iter().filter(|t| *t == "agent.signal").count();
        assert_eq!(n(&host), 1);
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "not typed while limited"
        );
        // The limit lifted: the pane waits at its prompt, herdr still says working.
        *fake.screen.lock().unwrap() = devin_screen(" ✓ Ran a.sh", "Ask Devin to build features");
        host.program_screens(&host.view().unwrap().state).await;
        assert_eq!(state(&host), AgentState::Idle);
        host.wake.notify_one();
        assert!(
            until(|| !fake.prompts.lock().unwrap().is_empty()).await,
            "rung at its prompt"
        );
    }

    #[tokio::test]
    async fn a_grok_at_its_usage_limit_stays_blocked_while_herdr_lists_it_done() {
        // #1693: herdr calls the pane `done`, and every listing says so again.
        let dir = tempfile::tempdir().unwrap();
        let limited = "  ┃  You've hit your usage limit\n  ┃\n  ┃  1 (○) View Usage\n  ┃  3 (○) Try Again\n  ┃\n";
        let (host, fake, _) = fake_host(dir.path(), "done", "grok", (limited, false)).await;
        caught_up(&host, &fake, ("done", AgentState::Done)).await;
        let state = |h: &Arc<Host>| h.view().unwrap().state.agents["agent:h/s/a"].state;
        host.program_screens(&host.view().unwrap().state).await;
        assert_eq!(state(&host), AgentState::Blocked);
        let v = host.view().unwrap();
        assert_eq!(
            v.state.episodes["agent:h/s/a"].cause.kind(),
            crate::event::StuckCause::Quota
        );
        let pane = host.panes.read().agents().next().unwrap().0.clone();
        let info = json!({ "name": "a", "agent": "grok", "agent_status": "done" });
        let list = || async {
            let hub = host.view().unwrap();
            host.agent_listed(&pane, &info, Some(&hub.state), Instant::now())
                .await;
        };
        list().await;
        assert_eq!(state(&host), AgentState::Blocked);
        // The box dismissed: herdr's word stands again.
        *fake.screen.lock().unwrap() = "  ╭──╮\n  │ ❯│\n  ╰──╯\n".into();
        list().await;
        assert_eq!(state(&host), AgentState::Done);
    }

    #[tokio::test]
    async fn a_codex_herdr_calls_done_is_blocked_on_quota_at_its_usage_limit() {
        // #335: herdr calls a Codex pane at its usage-limit notice `done`. The screen decides.
        let dir = tempfile::tempdir().unwrap();
        // A clock time drops the seconds: 5 minutes past 2 h keeps the countdown in 12x minutes
        // wherever in the minute the test runs and however long it takes (#387).
        let at = (chrono::Local::now() + chrono::Duration::minutes(125)).format("%-I:%M %p");
        let limited = format!(
            "› TASK 7: go\n\n\n■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at {at}.\n\n\n› Ask Codex to do anything\n\n  gpt medium · ~/w/x-1 · Ready · 5h 0% left\n  ← for agents · ? for shortcuts\n"
        );
        let (host, fake, _) = fake_host(dir.path(), "done", "codex", (&limited, false)).await;
        caught_up(&host, &fake, ("done", AgentState::Done)).await;
        let state = |h: &Arc<Host>| h.view().unwrap().state.agents["agent:h/s/a"].state;
        host.program_screens(&host.view().unwrap().state).await;
        assert_eq!(state(&host), AgentState::Blocked);
        let v = host.view().unwrap();
        let sig = &v.state.episodes["agent:h/s/a"];
        assert_eq!(
            (
                sig.cause.kind(),
                sig.program.as_ref().map(|p| p.name.as_str())
            ),
            (crate::event::StuckCause::Quota, Some("codex"))
        );
        let detail = sig.detail.as_str();
        assert!(detail.starts_with("usage limit resets in 12"), "{detail}");
        assert_eq!(
            crate::program::screen::retry_in(detail).map(|d| d.num_minutes() / 10),
            Some(12),
            "the quota cause reads its reset back: {detail}"
        );
        // Once per episode.
        host.program_screens(&host.view().unwrap().state).await;
        let n = types(&host).iter().filter(|t| *t == "agent.signal").count();
        assert_eq!(n, 1);
        // A tell that arrives now waits: the pane is blocked, not idle.
        host.replica
            .lock()
            .unwrap()
            .append(&tell("TASK").into_event())
            .unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "not typed at its limit"
        );
        // #1605: herdr's `done` again (a catch-up read after a lost watch) replaces the block
        // until the next screen pass. The notice is still on the screen.
        fake.set("done").await;
        assert!(until(|| state(&host) == AgentState::Done).await);
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "typed at its limit on herdr's word"
        );
        // The limit is over: rung without waiting for a screen pass.
        *fake.screen.lock().unwrap() = "› Ask Codex to do anything\n".into();
        let rung = || {
            host.wake.notify_one();
            !fake.prompts.lock().unwrap().is_empty()
        };
        assert!(until(rung).await, "rung at its prompt");
    }

    #[tokio::test]
    async fn a_devin_countdown_without_a_clock_time_lifts_at_the_recorded_reset() {
        // A countdown re-read each pass moves with the clock: the episode's signal fixes it.
        let dir = tempfile::tempdir().unwrap();
        let screen = devin_screen(
            " ▲ Something went wrong\n   Reached free model rate limit. Your limit will reset in 10 minutes. Send a message to retry\n",
            "Ask Devin to build features",
        );
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "devin", (&screen, false)).await;
        caught_up(&host, &fake, ("working", AgentState::Working)).await;
        // In the log, not in a copy of the state: the delivery reads the recorded reset too (#1605).
        let limit = Known::AgentSignal(AgentSignal {
            agent: "agent:h/s/a".into(),
            program: "devin".into(),
            signal: "rate_limit".into(),
            detail: Some("rate limit resets in 0 minutes".into()),
        });
        assert!(host.publish(host.presence(limit)).await);
        host.program_screens(&host.view().unwrap().state).await;
        let v = host.view().unwrap();
        assert_eq!(v.state.agents["agent:h/s/a"].state, AgentState::Idle);
        assert_eq!(
            types(&host).iter().filter(|t| *t == "agent.signal").count(),
            1 // the recorded one stands
        );
        host.wake.notify_one();
        assert!(
            until(|| !fake.prompts.lock().unwrap().is_empty()).await,
            "rung at its prompt"
        );
    }

    /// Polls `f` for up to 4 s.
    pub(super) async fn until(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..400 {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    #[test]
    fn this_repository_wires_the_agent_hooks_for_an_agent_working_in_it() {
        // Devin CLI and Claude Code read hooks from the project's .claude/settings.json:
        // without these, a devin here gets no tell until its turn ends (#561), a claude none
        // mid-turn, and neither has the kill and herdr guard (#583). docs/GUIDE.md's strings.
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/.claude/settings.json");
        let text = std::fs::read_to_string(path).expect(path);
        let v: Value = serde_json::from_str(&text).expect(path);
        for (event, matcher, command) in [
            ("PostToolUse", None, "agent-fleet hook mail || true"),
            ("PostToolUse", None, "agent-fleet hook unread || true"),
            (
                "PostToolUseFailure",
                None,
                "agent-fleet hook unread || true",
            ),
            (
                "PreToolUse",
                Some("Bash|exec"),
                "command -v agent-fleet >/dev/null 2>&1 || exit 0; agent-fleet hook bash",
            ),
        ] {
            let wired = v["hooks"][event]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| m["matcher"].as_str() == matcher)
                .flat_map(|m| m["hooks"].as_array().into_iter().flatten())
                .any(|h| h["type"] == "command" && h["command"] == command);
            assert!(wired, "{path}: no {event} {matcher:?} `{command}`");
            // A hook this binary cannot parse exits 2, and a PreToolUse exit 2 blocks the tool.
            let call = command
                .split([';', '|'])
                .find(|c| c.contains("agent-fleet hook"));
            let argv = call.expect(command).split_whitespace();
            assert!(
                crate::Cli::try_parse_from(argv).is_ok(),
                "`{command}` does not parse"
            );
        }
    }

    /// #455: the sweep's orphan step publishes the ORPHAN tell from the replica, once.
    #[tokio::test]
    async fn the_orphan_step_tells_the_coordinator_once() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "idle").await;
        let now = Utc::now();
        let mut tree = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::WorktreeState(WorktreeState {
                host: "h".into(),
                path: "/w/gone".into(),
                repo: "/r/main".into(),
                branch: Some("b".into()),
                head: "abc".into(),
                unpushed: 2,
                dirty: 0,
                dirty_submodules: 0,
                files: Vec::new(),
                last_commit: now,
                in_main: false,
                herdr: true,
            }),
        )
        .into_event();
        tree.ts = now - chrono::Duration::hours(25);
        host.replica.lock().unwrap().append(&tree).unwrap();
        let orphans = |host: &Host| {
            host.view()
                .unwrap()
                .events
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::MsgSent(m)) if m.kind == "ORPHAN"))
                .count()
        };
        crate::watch::tell_orphans(&host, now).await;
        assert_eq!(orphans(&host), 1);
        crate::watch::tell_orphans(&host, now).await;
        assert_eq!(orphans(&host), 1, "told once");
    }

    /// #2882: the hub takes the withdrawal of a card from its asker, not from a host: the pass
    /// tells the coordinator once, writes nothing the hub refuses, and the coordinator can do it.
    #[tokio::test]
    async fn a_settled_orphans_card_is_told_to_its_asker_once_and_nothing_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake) = fake_host_with_hub(dir.path()).await;
        let (co, wt) = repo_tree(&root, "review");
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
        let (head, path) = (head.trim(), wt.to_string_lossy().into_owned());
        let key = crate::state::worktree_key("h", &path);
        let coordinator = "agent:h/s/lead";
        let by = |kind, id: &str| Actor {
            kind,
            id: id.into(),
        };
        let of = |v: Value| serde_json::from_value(v);
        let tree = of(json!({
            "host": "h", "path": path, "repo": co, "branch": null, "head": head, "unpushed": 1,
            "dirty": 0, "files": [], "last_commit": "2026-01-01T00:00:00Z", "in_main": false,
            "herdr": true,
        }));
        let tree = Known::WorktreeState(tree.unwrap());
        let ask = serde_json::from_value(json!({
            "question": "What do we do with them?", "options": ["push", "keep"], "context": key,
            "rule": "deleting or irreversible", "why": "Only you decide.",
        }));
        let mut ask = Envelope::new(
            by(ActorKind::Agent, coordinator),
            "p",
            Known::AskRaised(ask.unwrap()),
        );
        ask.task = Some("orphan-h-review".into());
        let id = ask.id.clone();
        for e in [
            coordinator_role(coordinator),
            Envelope::new(by(ActorKind::Host, "host:h"), "p", tree),
            ask,
        ] {
            let sent = host.client.write(&e).await.unwrap();
            assert!(matches!(sent, Sent::Accepted { .. }), "the hub takes it");
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        }
        // The record that names the reviewed pull request.
        let request = serde_json::from_value(json!({
            "name": "rv", "agent": "agent:h/s/rv", "host": "h", "session": "s", "repo": "o/r",
            "branch": "rv", "profile": "y", "brief": "b",
            "why": format!("agent:h/s/w READY other/lib#7 at {head}; profile x has review = \"y\""),
        }));
        let request = Known::SpawnRequested(request.unwrap());
        let request = Envelope::new(by(ActorKind::Host, "host:h"), "p", request).into_event();
        host.replica.lock().unwrap().append(&request).unwrap();
        let told = || -> Vec<MsgSent> {
            let view = host.view().unwrap();
            let sent = view.events.iter().filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.reference == key => Some(m.clone()),
                _ => None,
            });
            sent.collect()
        };
        let before = host.stats();
        for _pass in 0..2 {
            crate::watch::tell_orphans(&host, Utc::now()).await;
            let told = told();
            assert_eq!(told.len(), 1, "once: {told:?}");
            assert_eq!((&*told[0].to, &*told[0].kind), ("coordinator", "INFO"));
            let run = format!("agent-fleet ask withdraw {id} --reason ");
            assert!(told[0].text.contains(&run), "{}", told[0].text);
        }
        let after = host.stats();
        assert_eq!(after.write_failures, before.write_failures);
        assert_eq!(after.spooled, before.spooled, "the hub answered");
        // Why the host does not write it itself, and that the one it told can.
        let withdrawn = |kind, who: &str| {
            let w = serde_json::from_value(json!({"reason": "nothing in it is unique"}));
            Envelope::new(by(kind, who), "p", Known::AskWithdrawn(w.unwrap())).re(&id)
        };
        let refused = host
            .client
            .write(&withdrawn(ActorKind::Host, "host:h"))
            .await;
        assert!(refused.unwrap_err().downcast_ref::<Refused>().is_some());
        let taken = host
            .client
            .write(&withdrawn(ActorKind::Agent, coordinator))
            .await;
        assert!(matches!(taken.unwrap(), Sent::Accepted { .. }));
    }

    /// #1544: a tree gone under an up agent is named; a tree on disk, a down agent's and one a
    /// retire owns are not.
    #[test]
    fn a_tree_gone_under_an_up_agent_is_vanished() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("wt");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join(".git"), "gitdir: x").unwrap();
        let path = tree.to_string_lossy().into_owned();
        let mut s = State::default();
        crate::spawn::tests::up_in(&mut s, "agent:h/s/a", "w:1", &tree);
        s.first_cwd.insert("agent:h/s/a".into(), path.clone());
        s.worktrees.insert(
            crate::state::worktree_key("h", &path),
            crate::state::Worktree {
                state: WorktreeState {
                    host: "h".into(),
                    path: path.clone(),
                    repo: "/r".into(),
                    branch: None,
                    head: "abc".into(),
                    unpushed: 0,
                    dirty: 0,
                    dirty_submodules: 0,
                    files: Vec::new(),
                    last_commit: Utc::now(),
                    in_main: true,
                    herdr: false,
                },
                since: Utc::now(),
                orphaned: None,
            },
        );
        assert!(vanished_trees(&s, "h").is_empty(), "on disk");
        std::fs::remove_dir_all(&tree).unwrap();
        let gone = vanished_trees(&s, "h");
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].agent, "agent:h/s/a");
        s.agents.clear();
        assert!(vanished_trees(&s, "h").is_empty(), "nobody up");
    }

    /// #455: a `working` heartbeat is a `working` sighting the dedupe scans keep.
    #[test]
    fn the_dedupe_scans_keep_a_working_agent_seen() {
        let seen = |state| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::AgentSeen(AgentSeen {
                    agent: "agent:h/s/a".into(),
                    session: "01S".into(),
                    state,
                }),
            )
            .into_event()
        };
        assert!(dedupe_worthy(&seen(AgentState::Working)));
        assert!(!dedupe_worthy(&seen(AgentState::Idle)));
        // #460: the resume cap reads an agent's own `turn_end` from the view.
        let signal = |signal: &str| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::AgentSignal(AgentSignal {
                    agent: "agent:h/s/a".into(),
                    program: "claude".into(),
                    signal: signal.into(),
                    detail: None,
                }),
            )
            .into_event()
        };
        assert!(dedupe_worthy(&signal("turn_end")));
        assert!(!dedupe_worthy(&signal("idle")));
    }

    /// An `agent.up` of `a` this host did not write, newer than any it will.
    pub(super) fn replacement(host: &Host, pane: &str) -> Event {
        let mut e = host
            .presence(Known::AgentUp(AgentUp {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some(pane.into()),
            }))
            .into_event();
        e.id = "7ZZZZZZZZZZZZZZZZZZZZZZZZZ".into();
        e
    }

    /// The sample names the pane's session: the hub folds it, and a late sample of an older
    /// session is refused (#502).
    #[tokio::test]
    async fn a_usage_sample_names_the_panes_session() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "idle").await;
        *fake.list.lock().unwrap() = vec![json!({ "pane_id": "w:1", "agent": "claude",
            "agent_status": "idle", "cwd": "/w/old" })];
        fake.shell_pids
            .lock()
            .unwrap()
            .insert("w:1".into(), u64::from(u32::MAX));
        let session = host.panes.read().running("w:1").unwrap().session.clone();
        host.scan_once(
            &mut HashMap::new(),
            &mut Default::default(),
            &mut Default::default(),
            &mut Sweeps::load(dir.path()),
            &mut Default::default(),
        )
        .await
        .unwrap();
        let events = host.replica.lock().unwrap().all().unwrap();
        let usage = events
            .iter()
            .rev()
            .find_map(|e| match &e.body {
                Body::Known(Known::AgentUsage(u)) => Some(u),
                _ => None,
            })
            .expect("a usage sample");
        assert_eq!(usage.session.as_deref(), Some(session.as_str()));
    }

    /// Moves agent `a` to a pane no other test and no other test run has, and names it.
    /// `behind::look` reads every process of the machine and says nothing where two claim one
    /// pane, so a program another test starts for the same pane takes the answer away (#2134).
    async fn own_pane(host: &Arc<Host>) -> String {
        static PANES: AtomicU64 = AtomicU64::new(0);
        let n = PANES.fetch_add(1, Ordering::Relaxed);
        let pane = format!("w:{}-{n}", std::process::id());
        host.agent_down("w:1", "agent left the pane").await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.agent_up(&pane, &info).await;
        pane
    }

    /// #1968: the sample says what the pane's program is behind.
    #[tokio::test]
    async fn a_usage_sample_says_what_the_panes_program_is_behind() {
        let root = tempfile::tempdir().unwrap();
        let (versions, bin) = crate::behind::tests::install(root.path(), &["2.0.0"], "2.0.0");
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "idle").await;
        let pane = own_pane(&host).await;
        let env = [
            ("HERDR_SESSION", "s"),
            ("HERDR_PANE_ID", pane.as_str()),
            ("PATH", bin.as_str()),
        ];
        let program = crate::platform::running::Running::copy(&versions.join("1.0.0"), &env);
        *fake.list.lock().unwrap() = vec![json!({ "pane_id": pane.as_str(), "agent": "claude",
            "agent_status": "idle", "cwd": "/w/old" })];
        fake.shell_pids
            .lock()
            .unwrap()
            .insert(pane.clone(), u64::from(program.0.id()));
        host.scan_once(
            &mut HashMap::new(),
            &mut Default::default(),
            &mut Default::default(),
            &mut Sweeps::load(dir.path()),
            &mut Default::default(),
        )
        .await
        .unwrap();
        let behind = host.view().unwrap().state.agents["agent:h/s/a"]
            .usage
            .as_ref()
            .and_then(|u| u.behind.clone());
        let want = crate::event::Behind {
            running: "1.0.0".into(),
            installed: "2.0.0".into(),
        };
        assert_eq!(behind, Some(want));
    }

    /// #1968: an agent behind gets a line that says why it is not restarted; nothing is asked.
    #[tokio::test]
    async fn a_scan_says_why_an_agent_behind_is_not_restarted() {
        let root = tempfile::tempdir().unwrap();
        let (versions, bin) = crate::behind::tests::install(root.path(), &["2.0.0"], "2.0.0");
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "idle").await;
        let pane = own_pane(&host).await;
        let env = [
            ("HERDR_SESSION", "s"),
            ("HERDR_PANE_ID", pane.as_str()),
            ("PATH", bin.as_str()),
        ];
        let program = crate::platform::running::Running::copy(&versions.join("1.0.0"), &env);
        let mut procs = scan::Procs::default();
        let p = crate::platform::Proc {
            ppid: 1,
            ..Default::default()
        };
        procs.0.insert(program.0.id(), p);
        host.restart_dry(&procs).await;
        let lines = crate::update_restart::read(dir.path());
        assert_eq!(
            lines["agent:h/s/a"],
            "no restart: the installed version is under 4 h old"
        );
        assert!(host.view().unwrap().state.restarts.is_empty());
    }

    /// #801: a scan that every repository answered leaves its start time for `host.health`.
    /// #3060: no program is stopped for the tree it runs in where nobody connected.
    #[tokio::test]
    async fn a_tree_of_a_repository_nobody_connected_proves_no_program_left_over() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("", false)).await;
        let (co, ours) = repo_tree(&root, "ours");
        let (_, theirs) = repo_tree(&root, "theirs");
        let [ours, theirs] = [ours, theirs].map(|t| t.display().to_string());
        for tree in [&ours, &theirs] {
            crate::sweep::mark(tree, "agent:h/s/gone");
        }
        let all = [(ours.clone(), true), (theirs.clone(), true)];
        let event = |id: &str, kind: &str, ts: &str, data: Value| {
            serde_json::from_value::<Event>(json!({
                "id": id, "v": 1, "project": "p", "type": kind, "data": data,
                "actor": {"kind": "host", "id": "host:h"}, "ts": ts,
            }))
            .unwrap()
        };
        // Its agent was up and went days ago.
        let up = json!({"agent": "agent:h/s/gone", "host": "h", "state": "idle"});
        let state = State::fold(&[
            event("e1", "agent.up", "2026-01-01T00:00:00Z", up),
            event(
                "e2",
                "agent.down",
                "2026-01-01T01:00:00Z",
                json!({"agent": "agent:h/s/gone"}),
            ),
        ]);
        let prove = |ground: &crate::connected::Ground| {
            let mine = |_: &&crate::state::Worktree| true;
            let (herdr, none) = (Some(root.clone()), HashSet::new());
            let known = &state.worktrees;
            let (.., retired, _, _, unheld) =
                host.dead_trees(&state, known, mine, &all, &herdr, &none, ground);
            (retired, unheld)
        };
        let _list = crate::connected::tests::pretend(Ok(vec![co]));
        let one = vec![ours.clone()];
        assert_eq!(prove(&host.ground(&state)), (one.clone(), one));
        let both = vec![ours, theirs];
        let every = crate::connected::Ground::every();
        assert_eq!(prove(&every), (both.clone(), both), "as it was");
    }

    #[tokio::test]
    async fn a_scan_records_when_it_began() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "idle").await;
        assert!(host.scanned_at.lock().unwrap().is_none());
        let before = Utc::now();
        host.scan_once(
            &mut HashMap::new(),
            &mut Default::default(),
            &mut Default::default(),
            &mut Sweeps::load(dir.path()),
            &mut Default::default(),
        )
        .await
        .unwrap();
        let at = host.scanned_at.lock().unwrap().expect("a scan time");
        assert!(at >= before && at <= Utc::now());
    }

    /// #2370: a listed tree whose git does not answer is there for every proof of the scan; one
    /// with no record holds the scan time back, since the fold does not have it.
    #[tokio::test]
    async fn a_tree_whose_git_does_not_answer_counts_for_the_scan() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().canonicalize().unwrap();
        // A broken index: `git worktree list` names the tree, `git status` there fails.
        let made = std::process::Command::new("sh")
            .args([
                "-c",
                "git init -q -b main r && cd r && git config maintenance.auto false && git -c user.name=t -c user.email=t@t commit -q \
                 --allow-empty -m base && git worktree add -q ../w -b wip && cd ../w \
                 && echo broken > ../r/.git/worktrees/w/index && git init -q -b main ../empty",
            ])
            .current_dir(&at)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(made.success());
        let repo = at.join("r").display().to_string();
        let tree = at.join("w").display().to_string();
        let (host, _fake, _) = host_on_fake(dir.path(), "idle").await;
        let mut state = State::default();
        for recorded in [false, true] {
            if recorded {
                let seen = WorktreeState {
                    host: "h".into(),
                    path: tree.clone(),
                    repo: repo.clone(),
                    branch: Some("wip".into()),
                    head: "0".repeat(40),
                    unpushed: 1,
                    dirty: 1,
                    dirty_submodules: 0,
                    files: Vec::new(),
                    last_commit: Utc::now(),
                    herdr: false,
                    in_main: false,
                };
                let by = Actor {
                    kind: ActorKind::Host,
                    id: "h".into(),
                };
                let event = Envelope::new(by, "p", Known::WorktreeState(seen));
                state.apply(&event.into_event());
            }
            let repos = BTreeSet::from([repo.clone()]);
            let mine = |k: &&crate::state::Worktree| k.state.host == "h";
            let (_, all, named, unanswered, _) = host
                .scan_worktrees(
                    repos,
                    &state,
                    &state.worktrees,
                    mine,
                    &mut Default::default(),
                )
                .await;
            assert!(all.contains(&(tree.clone(), true)), "{all:?}");
            assert_eq!(named[&tree].as_deref(), Some("wip"));
            assert_eq!(unanswered.contains(&repo), !recorded, "{recorded}");
            // Named in the file while it holds, and the file goes with the record.
            let file = dir.path().join(crate::scan_held::FILE);
            let named_there = std::fs::read_to_string(file).unwrap_or_default();
            assert_eq!(named_there.contains(&tree), !recorded, "{named_there}");
        }
        // No commit yet is an answer: listed, and the scan time moves.
        let empty = at.join("empty").display().to_string();
        let repos = BTreeSet::from([empty.clone()]);
        let mine = |_: &&crate::state::Worktree| true;
        let (_, all, _, unanswered, _) = host
            .scan_worktrees(
                repos,
                &State::default(),
                &BTreeMap::new(),
                mine,
                &mut Default::default(),
            )
            .await;
        assert!(all.contains(&(empty, false)), "{all:?}");
        assert!(unanswered.is_empty(), "{unanswered:?}");
    }

    /// #262: a scan where herdr could not list a pane's processes judges no hog, so a stale
    /// report is neither advanced nor cleared; the next full scan clears it.
    #[tokio::test]
    async fn a_scan_that_could_not_list_a_pane_judges_no_hog() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "idle").await;
        *fake.list.lock().unwrap() = vec![json!({ "pane_id": "w:1", "agent": "claude",
            "agent_status": "idle", "cwd": "/w/old" })];
        fake.shell_pids
            .lock()
            .unwrap()
            .insert("w:1".into(), u64::from(u32::MAX));
        let hog = |procs| {
            host.presence(Known::ProcessHog(ProcessHog {
                host: "h".into(),
                pgid: 4_000_000,
                procs,
                pids: Vec::new(),
                cpu_pct: Some(300),
                chain: Vec::new(),
                started: None,
                since: None,
                stopped: None,
                stopped_at: None,
                foreign: false,
            }))
        };
        assert!(host.publish(hog(2)).await);
        let clears = || {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::ProcessHog(h)) if h.procs == 0))
                .count()
        };
        let scan = || async {
            host.scan_once(
                &mut HashMap::new(),
                &mut Default::default(),
                &mut Default::default(),
                &mut Sweeps::load(dir.path()),
                &mut Default::default(),
            )
            .await
            .unwrap()
        };
        *fake.info_fails.lock().unwrap() = true;
        scan().await;
        assert_eq!(clears(), 0, "a blind scan clears nothing");
        *fake.info_fails.lock().unwrap() = false;
        scan().await;
        assert_eq!(clears(), 1, "a full scan judges the hog gone");
    }

    #[tokio::test]
    async fn a_replacement_during_a_scan_gets_none_of_the_old_sample() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "idle").await;
        *fake.list.lock().unwrap() = vec![json!({ "pane_id": "w:1", "agent": "claude",
            "agent_status": "idle", "cwd": "/w/old" })];
        fake.shell_pids
            .lock()
            .unwrap()
            .insert("w:1".into(), u64::from(u32::MAX));
        let h = host.clone();
        let path = dir.path().to_path_buf();
        let scan = tokio::spawn(async move {
            h.scan_once(
                &mut HashMap::new(),
                &mut Default::default(),
                &mut Default::default(),
                &mut Sweeps::load(&path),
                &mut Default::default(),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:1", &info).await;
        scan.await.unwrap().unwrap();
        let events = host.replica.lock().unwrap().all().unwrap();
        assert!(
            !events
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::AgentUsage(_)))),
            "a sample across the replacement is nobody's"
        );
    }

    pub(super) fn role_of(agent: &str, level: Level, lead: Option<&str>) -> Event {
        Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: agent.into(),
            },
            "p",
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(str::to_string),
                domain: None,
            }),
        )
        .into_event()
    }

    pub(super) fn told(host: &Host) -> Vec<(String, String)> {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                Body::Known(Known::MsgSent(m)) if m.text.contains("at its shell") => {
                    Some((m.to, m.text))
                }
                _ => None,
            })
            .collect()
    }

    /// The fixture's agent `a`, still running in `w:1`, as `agent.list` lists it.
    pub(super) fn a_listed() -> Value {
        json!({ "name": "a", "agent": "claude", "agent_status": "working", "pane_id": "w:1" })
    }

    /// A repo `co` with a commit also on `origin/main`, and a linked worktree `wt` at it on
    /// branch `feat`: nothing ahead, nothing uncommitted — a retire's clean candidate.
    pub(crate) fn repo_tree(root: &Path, name: &str) -> (PathBuf, PathBuf) {
        let co = root.join(format!("{name}-co"));
        let wt = root.join(format!("{name}-wt"));
        std::fs::create_dir(&co).unwrap();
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
        git(&co, &["init", "-q", "-b", "main"]);
        git(&co, &["config", "maintenance.auto", "false"]);
        git(&co, &["commit", "-q", "--allow-empty", "-m", "i"]);
        git(
            &co,
            &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "feat"],
        );
        let sha = std::process::Command::new("git")
            .args(["-C", co.to_str().unwrap(), "rev-parse", "HEAD"])
            .output()
            .unwrap();
        let sha = String::from_utf8_lossy(&sha.stdout).trim().to_string();
        git(&co, &["update-ref", "refs/remotes/origin/main", &sha]);
        crate::sweep::made_long_ago(&wt);
        (co, wt)
    }

    /// A hub that is down (503) until `verdict` is set, then refuses every event with a 409.
    pub(super) async fn refusing_hub(verdict: Arc<std::sync::atomic::AtomicBool>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/events",
            axum::routing::post(move || async move {
                let status = if verdict.load(Ordering::Relaxed) {
                    axum::http::StatusCode::CONFLICT
                } else {
                    axum::http::StatusCode::SERVICE_UNAVAILABLE
                };
                (status, axum::Json(json!({ "error": "a tightened rule" })))
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    /// What a refusal costs a running host (#3019): the whole log is folded again only for an
    /// event the view may hold. After each case the view is what a fold from nothing gives, and
    /// the next look folds nothing.
    #[tokio::test]
    async fn only_a_refusal_of_what_the_view_may_hold_folds_the_log_again() {
        let verdict = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let base = refusing_hub(verdict.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let replica = dir.path().join("replica.db");
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: replica.clone(),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let client = Client::new(&base, "t".into(), spool.clone());
        let host = Host::new(cfg, client, Store::open(&replica).unwrap());
        // The CLI of an agent on this machine shares the spool and reads the replica.
        let cli = Client::new(&base, "t".into(), spool.clone());
        let tell = || {
            host.presence(Known::MsgSent(MsgSent {
                to: "agent:h/s/b".into(),
                kind: "FYI".into(),
                reference: "x".into(),
                text: "hi".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }))
        };
        let rows = || host.replica.lock().unwrap().all().unwrap().len() as u64;
        // How many events a look folds, and which of `ids` it holds after it.
        let look = |ids: &[&String]| {
            let before = host.folded.load(Ordering::Relaxed);
            let v = host.view().unwrap();
            let folds = host.folded.load(Ordering::Relaxed) - before;
            host.view().unwrap();
            assert_eq!(host.folded.load(Ordering::Relaxed) - before, folds);
            let all = host.replica.lock().unwrap().all().unwrap();
            assert_eq!(v.state, State::fold(&all));
            let holds: Vec<bool> = (ids.iter())
                .map(|id| v.state.msgs().contains_key(*id))
                .collect();
            (folds, holds)
        };
        let refuse = async |lines: usize| {
            verdict.store(true, Ordering::Relaxed);
            assert_eq!(cli.flush_spool().await.unwrap().rejected, lines);
            verdict.store(false, Ordering::Relaxed);
        };
        for _ in 0..50 {
            let e = tell().into_event();
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        assert_eq!(look(&[]), (50, vec![]));

        // Sent at once and refused: in no spool.
        verdict.store(true, Ordering::Relaxed);
        assert!(!host.publish(tell()).await);
        assert_eq!(look(&[]), (0, vec![]));

        // A CLI's, never in this log.
        cli.queue(&tell()).unwrap();
        refuse(1).await;
        assert_eq!(look(&[]), (0, vec![]));

        // One the hub sent, so it has it.
        let e = tell();
        cli.queue(&e).unwrap();
        host.ingest(&[e.clone().into_event()], None).unwrap();
        assert_eq!(look(&[&e.id]), (1, vec![true]));
        refuse(1).await;
        assert_eq!(look(&[&e.id]), (0, vec![true]));

        // This host's own, folded while it waited; one of a CLI beside it.
        let own = tell();
        assert!(host.publish(own.clone()).await);
        assert_eq!(look(&[&own.id]), (1, vec![true]));
        cli.queue(&tell()).unwrap();
        refuse(2).await;
        assert_eq!(look(&[&own.id]), (rows(), vec![false]));

        // The same, and a CLI marks the row before this host looks.
        let own = tell();
        assert!(host.publish(own.clone()).await);
        assert_eq!(look(&[&own.id]), (1, vec![true]));
        refuse(1).await;
        let marked = cli.apply_verdicts(&Store::open(&replica).unwrap());
        assert_eq!(marked.unwrap().len(), 1);
        assert_eq!(look(&[&own.id]), (rows(), vec![false]));

        // Refused and looked at before its row is in: `publish` writes the row last.
        let late = tell();
        cli.queue(&late).unwrap();
        refuse(1).await;
        assert_eq!(look(&[&late.id]), (0, vec![false]));
        let row = late.clone().into_event();
        host.replica.lock().unwrap().append_local(&row).unwrap();
        assert_eq!(look(&[&late.id]), (0, vec![false]));

        // A file that lost its lines says nothing sure.
        std::fs::write(spool.with_extension("verdicts.jsonl"), "").unwrap();
        assert_eq!(look(&[]), (rows(), vec![]));
    }

    /// #3019: the first look of a start folds only what came after the saved state, and what was
    /// refused since is out of it.
    #[tokio::test]
    async fn a_start_goes_on_from_the_saved_state() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let replica = dir.path().join("replica.db");
        let start = || {
            let cfg = Config {
                host: "h".into(),
                session: "s".into(),
                mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
                replica: replica.clone(),
                data_dir: dir.path().to_path_buf(),
                repos: Vec::new(),
                checkouts: Default::default(),
                config_dir: None,
                locks: Vec::new(),
                heavy_root: None,
                lower: false,
                stall_min: 15,
                waiting_min: 10,
                stuck_act: false,
                scratch: None,
            };
            let client = Client::new("http://127.0.0.1:1", "t".into(), spool.clone());
            Host::new(cfg, client, Store::open(&replica).unwrap())
        };
        let tell = |host: &Host| {
            let e = host.presence(Known::MsgSent(MsgSent {
                to: "agent:h/s/b".into(),
                kind: "FYI".into(),
                reference: "x".into(),
                text: "hi".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }));
            let e = e.into_event();
            host.replica.lock().unwrap().append_local(&e).unwrap();
            e.id
        };
        let look = |host: &Host| {
            let v = host.view().unwrap();
            let all = host.replica.lock().unwrap().all().unwrap();
            assert_eq!(v.state, State::fold(&all));
            let mut kept = Kept::default();
            all.iter().for_each(|e| kept.apply(e));
            let from = kept.events.len().saturating_sub(EVENTS_MAX);
            assert_eq!(v.events, kept.events[from..]);
            host.folded.load(Ordering::Relaxed)
        };
        let old = start();
        let ids: Vec<String> = (0..100).map(|_| tell(&old)).collect();
        assert_eq!(look(&old), 100);
        old.resolved.lock().unwrap().insert("b1".into());
        old.save_view().unwrap();
        tell(&old);

        let new = start();
        assert_eq!(look(&new), 1, "the one after the saved state");
        assert!(new.resolved.lock().unwrap().contains("b1"));

        // Refused while no host ran: in the saved state, so it is folded anew without it.
        let verdict = json!({ "id": ids[99], "status": 409, "why": "no" });
        let file = spool.with_extension("verdicts.jsonl");
        std::fs::write(file, format!("{verdict}\n")).unwrap();
        let new = start();
        assert_eq!(look(&new), 100);
        assert!(!new.view().unwrap().state.msgs().contains_key(&ids[99]));
        // A file that cannot be read never stops a start.
        std::fs::write(replica.with_extension("state.json"), "{").unwrap();
        assert_eq!(look(&start()), 100);
    }

    /// A spooled write the hub later refuses leaves the host's State, whoever drained the spool,
    /// and stays out after a restart.
    #[tokio::test]
    async fn a_refused_replay_is_folded_out_of_the_view() {
        let dir = tempfile::tempdir().unwrap();
        let verdict = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let base = refusing_hub(verdict.clone()).await;
        let spool = dir.path().join("spool.jsonl");
        let replica = dir.path().join("replica.db");
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: replica.clone(),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let client = Client::new(&base, "t".into(), spool.clone());
        let host = Host::new(cfg, client, Store::open(&replica).unwrap());
        let tell = host.presence(Known::MsgSent(MsgSent {
            to: "agent:h/s/b".into(),
            kind: "FYI".into(),
            reference: "task:p/1".into(),
            text: "hi".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        }));
        let id = tell.id.clone();
        assert!(host.publish(tell).await);
        let seen = host.view().unwrap();
        assert!(seen.state.msgs().contains_key(&id), "local: folded");
        // A second write the hub got after all (its answer was lost): the stream echoes it.
        let echoed = host.presence(Known::MsgSent(MsgSent {
            to: "agent:h/s/b".into(),
            kind: "FYI".into(),
            reference: "task:p/2".into(),
            text: "landed".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        }));
        let landed = echoed.id.clone();
        assert!(host.publish(echoed.clone()).await);
        host.ingest(&[echoed.into_event()], None).unwrap();

        verdict.store(true, Ordering::Relaxed);
        // Another process on the machine drains the shared spool.
        let other = Client::new(&base, "t".into(), spool);
        assert_eq!(other.flush_spool().await.unwrap().rejected, 2);
        // And applies the verdicts first, as a CLI reading the replica does (#1225).
        let marked = other.apply_verdicts(&Store::open(&replica).unwrap());
        assert!(!marked.unwrap().is_empty());
        let after = host.view().unwrap();
        assert!(!after.state.msgs().contains_key(&id), "refused: unfolded");
        assert!(after.events.iter().all(|e| e.id != id));
        assert!(after.state.msgs().contains_key(&landed), "the hub has it");
        let kept: Vec<String> = Store::open(&replica)
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(kept, vec![landed], "a restart folds the same");
    }

    /// `view` folds the log once, then only applies what arrived: a quiet log hands back the
    /// same snapshot rather than re-reading and re-folding every row.
    #[test]
    fn the_view_is_kept_live_not_refolded() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let host = Host::new(
            cfg,
            Client::new(
                "http://127.0.0.1:1",
                "t".into(),
                dir.path().join("spool.jsonl"),
            ),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        );
        let first = host.view().unwrap();
        assert!(
            Arc::ptr_eq(&first, &host.view().unwrap()),
            "nothing new: the same snapshot, no re-read"
        );
        let e = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/b".into(),
                kind: "FYI".into(),
                reference: "task:p/1".into(),
                text: "hi".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        )
        .into_event();
        host.replica.lock().unwrap().append(&e).unwrap();
        let grown = host.view().unwrap();
        assert!(!Arc::ptr_eq(&first, &grown));
        assert_eq!(grown.events.last().map(|e| &e.id), Some(&e.id));
        let all = host.replica.lock().unwrap().all().unwrap();
        assert_eq!(grown.state, State::fold(&all));
        assert!(Arc::ptr_eq(&grown, &host.view().unwrap()));
    }

    /// `View.events` keeps only the kinds the dedupe scans read, and never more than
    /// `EVENTS_MAX` of them: the replica grows, this does not (#228).
    #[tokio::test]
    async fn the_view_keeps_a_bounded_dedupe_log() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let host = Host::new(
            cfg,
            Client::new(
                "http://127.0.0.1:1",
                "t".into(),
                dir.path().join("spool.jsonl"),
            ),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        );
        let actor = || Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/a".into(),
        };
        let mut tell_ids = Vec::new();
        for n in 0..EVENTS_MAX + 16 {
            let health = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::HostHealth(Box::new(HostHealth {
                    host: "h".into(),
                    disk_free: n as u64,
                    disk_total: 1,
                    agents: 0,
                    machine: None,
                    disk: None,
                    repos: Vec::new(),
                    numbers_apart: None,
                    held: None,
                    claude_untrusted: None,
                    stats: None,
                    commit: None,
                    behind_since: None,
                    renames: None,
                    succeeds: None,
                    scanned_at: None,
                    heavy_running: None,
                    heavy: None,
                    homebrew: None,
                    with_cleanup: None,
                    rotate_refused: None,
                    programs: None,
                })),
            )
            .into_event();
            host.replica.lock().unwrap().append(&health).unwrap();
            let tell = Envelope::new(
                actor(),
                "p",
                Known::MsgSent(MsgSent {
                    to: "agent:h/s/b".into(),
                    kind: "FYI".into(),
                    reference: format!("r{n}"),
                    text: "x".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
            .into_event();
            tell_ids.push(tell.id.clone());
            host.replica.lock().unwrap().append(&tell).unwrap();
        }
        let v = host.view().unwrap();
        assert_eq!(v.events.len(), EVENTS_MAX, "capped, however the log grows");
        assert!(v.events.iter().all(dedupe_worthy));
        assert_eq!(
            v.events.first().map(|e| &e.id),
            tell_ids.get(16),
            "the first 16 tells are evicted"
        );
        assert_eq!(
            v.state.last.as_deref(),
            tell_ids.last().map(String::as_str),
            "the fold still sees the newest event"
        );
    }

    #[tokio::test]
    async fn sync_caps_the_spool_drain_and_reports_more_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(
            crate::hub::Hub::new(Store::open(&dir.path().join("hub.db")).unwrap()).unwrap(),
            "t".into(),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let spool = dir.path().join("spool.jsonl");
        let client = Client::new(&base, "t".into(), spool.clone());
        for n in 0..101 {
            let e = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/a".into(),
                },
                "p",
                Known::BlockerRaised(BlockerRaised {
                    agent: None,
                    what: format!("b{n}"),
                    owner: None,
                    unblocks_when: None,
                    wake_at: None,
                    pid: None,
                    started: None,
                }),
            )
            .task("task:p/1");
            client.queue(&e).unwrap();
        }
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let replica = Store::open(&cfg.replica).unwrap();
        let host = Host::new(cfg, client, replica);

        let capped = tokio::time::timeout(Duration::from_secs(30), host.sync_once())
            .await
            .expect("a capped pass returns instead of entering the event stream")
            .unwrap();

        assert!(capped);
        assert_eq!(host.replica.lock().unwrap().len().unwrap(), 100);
        assert_eq!(std::fs::read_to_string(spool).unwrap().lines().count(), 1);
    }

    /// #1526: `stream` is set while the hub's events are followed and cleared when that ends.
    #[tokio::test]
    async fn the_hosts_stream_ends_with_the_hubs() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let gone = Arc::new(tokio::sync::Notify::new());
        let end = gone.clone();
        let app = axum::Router::new()
            .route("/events", axum::routing::get(async || "[]"))
            .route(
                "/events/stream",
                axum::routing::get(move || async move { end.notified().await }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: None,
            locks: Vec::new(),
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
            heavy_root: None,
            lower: false,
        };
        let client = Client::new(&base, "t".into(), dir.path().join("spool.jsonl"));
        let replica = Store::open(&cfg.replica).unwrap();
        let host = Arc::new(Host::new(cfg, client, replica));
        assert!(host.stream.lock().unwrap().is_none());
        let h = host.clone();
        let sync = tokio::spawn(async move { h.sync_once().await });
        assert!(until(|| host.stream.lock().unwrap().is_some()).await);
        gone.notify_one();
        assert!(sync.await.unwrap().is_err());
        assert!(host.stream.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn sync_starts_over_when_the_hub_forgot_the_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(
            crate::hub::Hub::new(Store::open(&dir.path().join("hub.db")).unwrap()).unwrap(),
            "t".into(),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::new(&base, "t".into(), dir.path().join("spool.jsonl"));
        for n in 0..2 {
            let e = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/a".into(),
                },
                "p",
                Known::BlockerRaised(BlockerRaised {
                    agent: None,
                    what: format!("b{n}"),
                    owner: None,
                    unblocks_when: None,
                    wake_at: None,
                    pid: None,
                    started: None,
                }),
            )
            .task("task:p/1");
            client.write(&e).await.unwrap();
        }
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let replica = Store::open(&cfg.replica).unwrap();
        replica
            .set_meta("cursor", "01J00000000000000000000000")
            .unwrap();
        let host = Host::new(cfg, client, replica);
        // `sync_once` follows the stream forever: stop it once both events are in, or at a
        // deadline a loaded runner cannot reach (#770).
        let synced = async {
            while host.replica.lock().unwrap().len().unwrap() < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::select! { _ = host.sync_once() => {}, () = synced => {} }
        })
        .await;
        assert_eq!(host.replica.lock().unwrap().len().unwrap(), 2);
    }

    /// A reviewer's task, as `review::serve` writes it: `task.created` then `task.assigned`
    /// through `publish`, against a real hub. A second assignment is the hub's 409, which proves
    /// the first one reached it.
    #[tokio::test]
    async fn publish_writes_a_task_assignment_to_a_real_hub() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(
            crate::hub::Hub::new(Store::open(&dir.path().join("hub.db")).unwrap()).unwrap(),
            "t".into(),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let client = Client::new(&base, "t".into(), dir.path().join("spool.jsonl"));
        let replica = Store::open(&cfg.replica).unwrap();
        let host = Host::new(cfg, client, replica);
        let task = "task:r/s-rv12-01234567";
        let ev = |body| Envelope::new(host.actor(), "r", body).task(task);
        let assign = |agent: &str| {
            ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: agent.into(),
                lead: Some("agent:h/s/lead".into()),
            }))
        };
        let created = ev(Known::TaskCreated(TaskCreated {
            title: "review".into(),
            url: None,
        }));
        assert!(host.publish(created).await);
        assert!(host.publish(assign("agent:h/s/s-rv12-01234567")).await);
        assert_eq!(
            host.replica.lock().unwrap().len().unwrap(),
            2,
            "both in the replica"
        );
        assert!(
            !host.publish(assign("agent:h/s/other")).await,
            "the hub holds the first assignment"
        );
    }

    #[test]
    fn a_blocker_whose_pid_is_gone_or_reused_is_resolved_by_its_host() {
        let t0 = chrono::Utc::now();
        let proc_at = |started| scan::Proc {
            start: None,
            ppid: 1,
            cpu_ms: 0,
            rss_kb: 0,
            name: "sim".into(),
            cwd: None,
            deleted: false,
            args: None,
            started,
            pgid: None,
            sid: None,
            zombie: false,
            service: None,
        };
        let procs = scan::Procs(HashMap::from([
            (10, proc_at(Some(t0))),
            (11, proc_at(Some(t0 + chrono::Duration::seconds(5)))),
            (12, proc_at(None)),
        ]));
        let mut s = State::default();
        for (id, by, pid) in [
            ("alive", "agent:h/s/a", Some(10)),
            ("reused", "agent:h/s/a", Some(11)),
            ("unreadable", "agent:h/s/a", Some(12)),
            ("dead", "host:h", Some(13)),
            ("elsewhere", "agent:other/s/a", Some(13)),
            ("no-pid", "agent:h/s/a", None),
        ] {
            s.blockers.insert(
                id.into(),
                crate::state::Blocker {
                    agent: None,
                    task: None,
                    what: "sim lock".into(),
                    owner: None,
                    unblocks_when: None,
                    wake_at: None,
                    pid,
                    started: pid.map(|_| t0),
                    by: by.into(),
                    since: t0,
                    woken: None,
                },
            );
        }
        let mut gone = gone_blockers(&s, "h", &procs);
        gone.sort();
        assert_eq!(gone, [("dead".into(), 13), ("reused".into(), 11)]);
        let empty = scan::Procs::default();
        assert_eq!(
            gone_blockers(&s, "h", &empty),
            [],
            "no table proves nothing"
        );
    }

    /// Appends `body` by `actor` to the host's replica; returns the event's id.
    pub(super) fn put(host: &Host, actor: Actor, body: Known) -> String {
        put_at(host, actor, body, Utc::now())
    }

    pub(super) fn put_at(host: &Host, actor: Actor, body: Known, ts: DateTime<Utc>) -> String {
        let mut ev = Envelope::new(actor, "p", body).into_event();
        ev.ts = ts;
        let id = ev.id.clone();
        host.replica.lock().unwrap().append(&ev).unwrap();
        id
    }

    /// The host's replica's events of one kind.
    pub(super) fn logged<T>(host: &Host, pick: impl Fn(&Event) -> Option<T>) -> Vec<T> {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(pick)
            .collect()
    }

    /// A host with an empty fake herdr, and one `ProcessKept` record for `pid` in its replica.
    async fn host_with_keep(
        dir: &Path,
        pid: u32,
        started: chrono::DateTime<chrono::Utc>,
        until: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Arc<Host> {
        let (host, _fake, _) = fake_host(dir, "idle", "claude", ("> ", true)).await;
        let kept = Known::ProcessKept(ProcessKept {
            host: "h".into(),
            pid,
            agent: "agent:h/s/a".into(),
            why: "serving the review build".into(),
            until,
            started,
            start: None,
            cwd: None,
        });
        // The agent declares a keep; a host may not.
        let actor = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/a".into(),
        };
        assert!(host.publish(Envelope::new(actor, "s", kept)).await);
        assert_eq!(host.view().unwrap().state.kepts().count(), 1, "keep folded");
        host
    }

    /// `reap_targets`: only an orphan proven for the grace, the same process attempt, with no
    /// keep and not one `never_killable` names, is a target.
    /// #1440: only a retired or gone agent of this host and session, whose scratch folder is
    /// itself deleted, owns a deleted path to clean up.
    #[test]
    fn a_deleted_scratch_path_is_a_gone_agents_only() {
        let mut s = State::default();
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Host,
            id: "host:h".into(),
        };
        let up = |name: &str| {
            Known::AgentUp(crate::event::AgentUp {
                agent: format!("agent:h/s/{name}"),
                host: "h".into(),
                kind: None,
                state: crate::event::AgentState::Idle,
                pane: None,
            })
        };
        let down = Known::AgentDown(AgentDown {
            agent: "agent:h/s/gone".into(),
            reason: None,
            session: None,
        });
        for body in [up("gone"), down, up("live")] {
            let e = crate::event::Envelope::new(actor.clone(), "p", body);
            s.apply(&e.into_event());
        }
        let t = tempfile::tempdir().unwrap();
        let base = t.path().to_str().unwrap();
        let fleet = scan::Fleet::of(&s, "h", "s", &[]);
        let owners = |at: DateTime<Utc>| -> Vec<String> {
            let paths = [
                format!("{base}/s/gone/x"),
                format!("{base}/s/live/x"),
                format!("{base}/s/never-seen/x"),
                format!("{base}/t/gone/x"),
                "/elsewhere/s/gone".into(),
            ];
            gone_scratch_owners(&s, &fleet, base, paths.into_iter(), at)
                .into_iter()
                .collect()
        };
        let past = Utc::now() + crate::tree::DEAD_AFTER + chrono::Duration::seconds(1);
        assert!(owners(Utc::now()).is_empty(), "away for a moment");
        assert_eq!(owners(past), ["agent:h/s/gone"]);
        std::fs::create_dir_all(t.path().join("s/gone")).unwrap();
        assert!(owners(past).is_empty(), "its folder is still there");
    }

    #[test]
    fn reap_targets_names_only_an_old_enough_unprotected_orphan() {
        let now = chrono::Utc::now();
        let t0 = now - chrono::Duration::hours(1);
        let old = now - REAP_AFTER - chrono::Duration::seconds(1);
        let young = now - REAP_AFTER + chrono::Duration::minutes(1);
        let procs = scan::Procs(
            [10, 11, 12, 13, 14]
                .into_iter()
                .map(|p| (p, test_proc(t0, false)))
                .collect(),
        );
        let proc_row = |name: &str, ppid: u32| crate::kill::Proc {
            ppid,
            name: name.into(),
            args: None,
            service: None,
        };
        // 14 is an agent's own process: `claude` is protected.
        let mut table = crate::kill::Table::new();
        for p in [10, 11, 12, 13] {
            table.insert(p, proc_row("sleep", 1));
        }
        table.insert(14, proc_row("claude", 1));
        let proved: HashMap<u32, String> = [10, 11, 12, 13, 14]
            .into_iter()
            .map(|p| (p, "x".into()))
            .collect();
        let seen = |pid: u32| match pid {
            10 | 13 | 14 => Some((t0, old)),
            11 => Some((t0, young)), // under the grace
            12 => Some((t0 + chrono::Duration::seconds(5), old)), // a reused pid
            _ => None,
        };
        let go = |kept: &dyn Fn(u32) -> bool| -> Vec<u32> {
            reap_targets(&proved, &procs, &table, now, &|_| true, &seen, kept)
                .into_iter()
                .map(|l| l.pid)
                .collect()
        };
        assert_eq!(go(&|_| false), vec![10, 13], "due, same attempt, killable");
        assert_eq!(go(&|p| p == 13), vec![10], "a keep spares it");
        let none = reap_targets(&proved, &procs, &table, now, &|_| false, &seen, &|_| false);
        assert!(none.is_empty(), "doctor must offer it too");
    }

    fn test_proc(started: chrono::DateTime<chrono::Utc>, zombie: bool) -> scan::Proc {
        scan::Proc {
            ppid: 1,
            cpu_ms: 0,
            rss_kb: 0,
            name: "sleep".into(),
            cwd: None,
            deleted: false,
            args: None,
            started: Some(started),
            start: None,
            pgid: None,
            sid: None,
            zombie,
            service: None,
        }
    }

    /// #3083: when a record came in is this host's own word: a time set back on the event changes
    /// nothing, a repeat neither, and only an agent's record of a job here is noted.
    #[tokio::test]
    async fn a_detached_record_is_noted_when_it_comes_in_live() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let now = chrono::Utc::now();
        let started = now - chrono::Duration::minutes(1);
        let record = |on: &str, kind: ActorKind, id: &str| {
            let actor = Actor {
                kind,
                id: id.into(),
            };
            let mut e = Envelope::new(
                actor,
                "s",
                Known::ProcessDetached(ProcessDetached {
                    host: on.into(),
                    pid: 4242,
                    agent: "agent:h/s/a".into(),
                    cmd: None,
                    started: Some(started),
                    sid: Some(4242),
                    confirmed: false,
                }),
            );
            // Set back to look as if it was written at once.
            e.ts = started;
            e.into_event()
        };
        let noted = || {
            host.detached_seen
                .lock()
                .unwrap()
                .values()
                .copied()
                .collect::<Vec<_>>()
        };
        host.note_detached(&record("h2", ActorKind::Agent, "agent:h/s/a"), now);
        host.note_detached(&record("h", ActorKind::Host, "host:h"), now);
        assert!(noted().is_empty());
        let e = record("h", ActorKind::Agent, "agent:h/s/a");
        host.ingest(std::slice::from_ref(&e), None).unwrap();
        assert!(
            noted().is_empty(),
            "a page read after a reconnect is not live"
        );
        host.note_detached(&e, now);
        host.note_detached(&e, now + chrono::Duration::seconds(5));
        assert_eq!(noted(), [now]);
    }

    /// The host side of `proc.unkept`: a keep whose process is gone or a zombie is ended; a
    /// live one, and one written after the table was read, stay.
    #[tokio::test]
    async fn clear_ended_unkeeps_a_gone_or_zombie_process_only() {
        let t0 = chrono::Utc::now() - chrono::Duration::hours(1);
        let kept = |h: &Arc<Host>| h.view().unwrap().state.kepts().count();
        let read_at = chrono::Utc::now();
        let table = |p: Option<scan::Proc>| scan::Procs(p.map(|p| (4242, p)).into_iter().collect());
        for (procs, left) in [
            (table(Some(test_proc(t0, false))), 1), // alive
            // another start on the pid is no end: a stepped clock moves the same process's start
            (
                table(Some(test_proc(t0 + chrono::Duration::minutes(5), false))),
                1,
            ),
            (table(Some(test_proc(t0, true))), 0), // zombie
            (table(None), 0),                      // gone
        ] {
            let dir = tempfile::tempdir().unwrap();
            let host = host_with_keep(dir.path(), 4242, t0, None).await;
            let view = host.view().unwrap();
            host.clear_ended(&view.state, &procs, read_at).await;
            assert_eq!(kept(&host), left);
        }
        // a keep started after the table was read is not judged gone from a table without it
        let dir = tempfile::tempdir().unwrap();
        let late = read_at + chrono::Duration::seconds(5);
        let host = host_with_keep(dir.path(), 4242, late, None).await;
        let view = host.view().unwrap();
        host.clear_ended(&view.state, &table(None), read_at).await;
        assert_eq!(kept(&host), 1);
    }

    /// A hot orphan group is stopped by the host; a member still named by a `proc.kept` record
    /// vetoes it, and the process lives on.
    /// The member is a real `sleep` in this test's own process group; nothing else is touched.
    #[tokio::test]
    async fn a_hot_orphan_group_is_stopped_unless_a_member_is_still_named_by_a_keep() {
        for kept in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            // Double-forked, as a leaked process is: a direct child of the test is fleet-owned
            // and never stoppable.
            let out = std::process::Command::new("sh")
                .args(["-c", "nohup sleep 600 >/dev/null 2>&1 & echo $!"])
                .output()
                .unwrap();
            let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            let live = scan::Procs::read();
            let mut mine = live.0.get(&pid).expect("child in the table").clone();
            let started = mine.started.expect("child start");
            mine.pgid = Some(pid);
            mine.cpu_ms = 900;
            let mut before = mine.clone();
            before.cpu_ms = 0;
            let procs = scan::Procs([(pid, mine)].into());
            let before = scan::Procs([(pid, before)].into());
            let host = if kept {
                host_with_keep(dir.path(), pid, started, None).await
            } else {
                fake_host(dir.path(), "idle", "claude", ("> ", true))
                    .await
                    .0
            };
            // Hot for two earlier scans and 20 min: this scan is the one that qualifies.
            let now = chrono::Utc::now();
            let mut watch = crate::hog::Watch::default();
            let hot = crate::hog::hot_groups(&procs, &before, 1000, &HashSet::new());
            assert_eq!(hot.len(), 1, "the group is hot");
            for ago in [20, 10] {
                watch.scan(&hot, now - chrono::Duration::minutes(ago));
            }
            let proved = HashMap::from([(pid, "worktree deleted".to_string())]);
            let view = host.view().unwrap();
            host.judge_hogs(
                &procs,
                &before,
                1000,
                HashSet::new(),
                &mut watch,
                now,
                &proved,
                &view.state,
            )
            .await;
            let hog = host
                .view()
                .unwrap()
                .state
                .hogs
                .values()
                .next()
                .map(|h| h.stopped().is_some());
            assert_eq!(hog, Some(!kept), "reported either way, stopped only unkept");
            let table = scan::Procs::read();
            let p = table.0.get(&pid);
            let alive = p.is_some_and(|p| !p.zombie);
            assert_eq!(alive, kept, "a vetoed member lives, a stopped one does not");
            if alive {
                let l = scan::Leftover {
                    pid,
                    started: Some(started),
                    command: "sleep 600".into(),
                };
                scan::stop_identified(&[l], scan::GRACE).await.unwrap();
            }
        }
    }

    /// A hot group run from an OS path is published with `foreign` set and never stopped, even
    /// with an orphan proof on its member. A real `sleep` in its own process group.
    #[tokio::test]
    async fn a_foreign_hot_group_is_reported_as_foreign_and_never_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", "nohup sleep 600 >/dev/null 2>&1 & echo $!"])
            .output()
            .unwrap();
        let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut mine = scan::Procs::read().0.get(&pid).expect("child").clone();
        let started = mine.started.expect("child start");
        mine.pgid = Some(pid);
        mine.cpu_ms = 900;
        mine.args = Some("/System/Library/CoreServices/daemon".into());
        let mut before = mine.clone();
        before.cpu_ms = 0;
        let procs = scan::Procs([(pid, mine)].into());
        let before = scan::Procs([(pid, before)].into());
        let (host, ..) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let now = chrono::Utc::now();
        let mut watch = crate::hog::Watch::default();
        let hot = crate::hog::hot_groups(&procs, &before, 1000, &HashSet::new());
        for ago in [20, 10] {
            watch.scan(&hot, now - chrono::Duration::minutes(ago));
        }
        let proved = HashMap::from([(pid, "worktree deleted".to_string())]);
        let view = host.view().unwrap();
        host.judge_hogs(
            &procs,
            &before,
            1000,
            HashSet::new(),
            &mut watch,
            now,
            &proved,
            &view.state,
        )
        .await;
        let view = host.view().unwrap();
        let state = &view.state;
        let h = state.hogs.values().next().expect("reported");
        assert!(h.group.foreign && h.stopped().is_none());
        let alive = scan::Procs::read().0.get(&pid).is_some_and(|p| !p.zombie);
        assert!(alive, "a foreign group is never stopped");
        let l = scan::Leftover {
            pid,
            started: Some(started),
            command: "sleep 600".into(),
        };
        scan::stop_identified(&[l], scan::GRACE).await.unwrap();
    }
}
