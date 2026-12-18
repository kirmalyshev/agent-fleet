//! `agent-fleet host`: one per machine and herdr session. Presence from herdr, disk health, a local replica of the log,
//! and doorbell delivery into herdr agents (`host/delivery.rs`).

use crate::presence::older;
use crate::tell::{Delivery, Key, Mail, Move, next_delivery};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::Notify;

use crate::client::{Client, Refused, Sent};
use crate::event::*;
pub use crate::mux::Mux;
use crate::mux::herdr_subscribe;
pub(crate) use crate::mux::{HERDR_PROTOCOL, NotTaken, herdr_call, mux_gone, running_agent};
use crate::pane::{Local, Pane, PaneMove, PaneStore, PaneWrite};
use crate::scan;
use crate::state::State;
use crate::store::{Standing, Store, UnknownCursor};

mod delivery;
mod disk;
mod presence;
mod retire;

pub(crate) use delivery::*;
use disk::*;
pub(crate) use presence::*;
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
    /// The machine's config dir (`spawn::machine_dir`): its fleet.toml, brief and `[repos]`.
    pub config_dir: Option<PathBuf>,
    /// Lock directories to report as resources: (name, directory).
    pub locks: Vec<(String, PathBuf)>,
    /// Minutes an agent may idle/block after working before its lead is told it's stalled.
    pub stall_min: u64,
    /// Minutes an agent's BLOCKED/QUESTION may go unanswered while it idles before the lead is re-rung.
    pub waiting_min: u64,
    /// `host --stuck-act`: let the host act on a stuck cause itself — keystrokes and
    /// handoffs. Off (the default) it only classifies, records `agent.stuck`, and tells.
    pub stuck_act: bool,
}

impl Config {
    /// The checkouts this host serves now: the machine's `[repos]`, re-read at each call so a
    /// repo connected after the host started is served without a restart, under the `--repo`
    /// flags, which win on a conflict.
    pub fn checkouts_now(&self) -> Result<BTreeMap<String, PathBuf>> {
        let mut all = match &self.config_dir {
            Some(d) => crate::setup::registered(d)?,
            None => BTreeMap::new(),
        };
        all.extend(self.checkouts.clone());
        Ok(all)
    }

    /// The `ios` check preset is on: a repo this host serves turns it on (`spawn::ios_on`).
    /// Re-read at each call, like the checkouts.
    pub fn ios(&self) -> bool {
        self.checkouts_now()
            .is_ok_and(|c| crate::spawn::ios_on(&c, self.config_dir.as_deref()))
    }
}

/// One consistent read of the replica: `state` is the fold of the whole log, both frozen at
/// the same instant. The per-tick loops share snapshots through `Host::view` instead of each
/// re-reading and re-folding the whole log.
#[derive(Clone, Default)]
pub(crate) struct View {
    /// The share of the log the loops' dedupe scans read (`dedupe_worthy`'s kinds), in
    /// arrival order, capped at `VIEW_EVENTS_MAX`. The whole log is in the replica; holding
    /// all of it here is what grew the host without bound (#228).
    pub(crate) events: Vec<Event>,
    pub(crate) state: State,
}

/// The most events `View.events` holds. Its scans dedupe over an episode, a report's life or
/// `orphanpr::RETELL` and this fleet's mail is hundreds of events a day, so the tail still
/// reaches weeks back — while a hard cap is what bounds the host's RSS (#228).
const VIEW_EVENTS_MAX: usize = if cfg!(test) { 64 } else { 32_768 };

/// What the dedupe scans keep from the log (`View.events`): `msg.sent` and `msg.delivered`
/// (`unsent`, `stuck`'s escalation index), `agent.renamed` (`adopt::serve`), `agent.up` /
/// `agent.state` sightings of `working` (`reached_working`), `agent.signal` `prompt`
/// (`Host::took_turn`) and `turn_end` (`stuck::account_resumes`). The rest — health, usage,
/// other signals — is the bulk of the log and none of the scans'.
fn dedupe_worthy(e: &Event) -> bool {
    match &e.body {
        Body::Known(Known::MsgSent(_) | Known::MsgDelivered(_) | Known::AgentRenamed(_)) => true,
        Body::Known(Known::AgentState(d)) => d.state == AgentState::Working,
        Body::Known(Known::AgentUp(u)) => u.state == AgentState::Working,
        Body::Known(Known::AgentSeen(u)) => u.state == AgentState::Working,
        // A program's own `prompt` proves a ring started its turn (#349).
        Body::Known(Known::AgentSignal(d)) => matches!(d.signal.as_str(), "prompt" | "turn_end"),
        _ => false,
    }
}

pub(crate) struct Host {
    pub(crate) cfg: Config,
    pub(crate) client: Client,
    pub(crate) replica: Mutex<Store>,
    /// `view()`'s latest snapshot; swapped only when the log grew.
    view: Mutex<Arc<View>>,
    /// The retires this process runs now, by `<host>:<path>` and attempt: one not here is
    /// nobody's (`LiveRetire`).
    retiring_live: Mutex<HashSet<(String, DateTime<Utc>)>>,
    /// What is in each herdr pane. `PaneStore` hands out one ordered write permit at a time:
    /// a report is applied whole before the next one moves a pane (#535).
    panes: PaneStore,
    /// Agent id → the herdr session it last ran (`sessions.json` in the data dir), so a pane
    /// herdr restores unnamed on that session is the agent again (#404).
    sessions: Mutex<BTreeMap<String, Session>>,
    next_epoch: AtomicU64,
    /// Sequences herdr reports. Every row of one inventory carries its sequence; a detection
    /// applied after it carries a newer one, so the older list cannot remove it.
    next_report: AtomicU64,
    /// Agents that left their pane since the delivery loop's last pass.
    incarnations: Mutex<Incarnations>,
    /// Reads a filesystem's free space (#577): `real_fs`; a test's never short.
    pub(crate) fs: crate::sweep::FsReader,
    /// Wakes the delivery loop.
    pub(crate) wake: Notify,
    /// Fires after an `agent.state` is recorded.
    seen: Notify,
    started: Instant,
    n: Counters,
    /// The run mode (serving, draining for a replaced binary, exiting) with the work in flight
    /// behind its one lock, so a mode change and a guard's registration cannot slip apart.
    run: Mutex<crate::run_mode::Run>,
    /// The rotation attempt whose dead-child incarnation wait was already logged.
    rotation_wait_logged: Mutex<Option<u32>>,
    /// Failed spawn answers this process owes, keyed by request: the retry state every reject
    /// writer checks before publishing again.
    pub(crate) rejects: Mutex<crate::spawn::Rejects>,
    /// Requests whose failure notices this process already sent, so an answer retry does not
    /// ring the requester or lead again.
    pub(crate) reject_rings: Mutex<HashSet<String>>,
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
}

fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

/// How often the host reads the locks it watches.
const LOCKS_EVERY: Duration = Duration::from_secs(5);

/// A hold or queue seat on the wire, pinned to its process attempt.
fn hold_wire(host: &str, resource: &str, h: &scan::Seat) -> ResourceHold {
    ResourceHold {
        host: host.to_string(),
        resource: resource.to_string(),
        pid: h.pid(),
        started: h.started(),
        cwd: h
            .cwd()
            .map(str::to_string)
            .or_else(|| scan::cwd_of(h.pid())),
        scope: h.scope().map(str::to_string),
        since: h.since(),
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
pub(crate) const SCAN_EVERY: Duration = Duration::from_secs(300);

/// How often the host reads each agent program's usage quota.
const QUOTA_EVERY: Duration = Duration::from_secs(60);

/// `devin auth status` refreshes devin's cached quota; run at most this often.
const DEVIN_STATUS_EVERY: Duration = Duration::from_secs(15 * 60);

/// agy's `/usage` probe starts a CLI process; five minutes is fresh enough for the ten-minute
/// spawn gate without multiplying its logs or process churn. The probe's own log goes to the
/// null device, so it does not write one `cli-*.log` per read.
const AGY_PROBE_EVERY: Duration = Duration::from_secs(5 * 60);
#[cfg(not(windows))]
const NULL_DEVICE: &str = "/dev/null";
#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";

fn backoff(d: Duration) -> Duration {
    (d * 2).min(Duration::from_secs(60))
}

/// What the quota sampler remembers between reads.
#[derive(Default)]
struct Quotas {
    /// The last published read per program, for change detection (`read_at` aside).
    published: HashMap<String, AgentQuota>,
    /// Sources already reported missing this run.
    missing: HashSet<String>,
    /// When `devin auth status` last ran.
    devin_status: Option<Instant>,
    /// The asynchronous `agy /usage` probe; joining it never blocks the scan loop.
    agy_probe: Job<Option<AgentQuota>>,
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
    if !cfg!(target_os = "macos") {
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

struct ProbeOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Collect a child process's output, keeping what it already wrote when `stop` (the probe's
/// timer; a test's own signal, so no wall clock decides it) resolves first and it is killed.
/// `Command::output` would drop the partial output with the future; a logged-out agy prints its
/// authentication failure and then stays alive waiting for a code.
async fn command_output_partial(
    mut command: tokio::process::Command,
    stop: impl std::future::Future<Output = ()>,
) -> Option<ProbeOutput> {
    async fn read_pipe<R>(mut pipe: R, into: Arc<Mutex<Vec<u8>>>)
    where
        R: AsyncRead + Unpin,
    {
        let mut chunk = [0; 8192];
        loop {
            match pipe.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => into.lock().unwrap().extend_from_slice(&chunk[..n]),
            }
        }
    }

    command.process_group(0);
    let mut child = command.spawn().ok()?;
    // Now, not after: tokio's `Child::id` is `None` once the child is reaped, and both the
    // wait and the kill below reap it (#342).
    let pgid = child.id();
    let stdout_pipe = child.stdout.take()?;
    let stderr_pipe = child.stderr.take()?;
    let stdout_bytes = Arc::new(Mutex::new(Vec::new()));
    let stderr_bytes = Arc::new(Mutex::new(Vec::new()));
    let mut stdout = tokio::spawn(read_pipe(stdout_pipe, stdout_bytes.clone()));
    let mut stderr = tokio::spawn(read_pipe(stderr_pipe, stderr_bytes.clone()));
    let killed = tokio::select! {
        _ = child.wait() => false,
        () = stop => true,
    };
    if killed {
        let _ = child.kill().await;
    }
    // A killed shell can leave a child behind holding the pipes open. Give the readers a short
    // grace to drain what is already there, but never let that descendant outwait the probe:
    // the child's own process group catches what the shell left running. A group that died
    // cleanly (child out, every pipe at EOF) is not signalled — its pgid may already be
    // another family's.
    let collect = futures_util::future::join(&mut stdout, &mut stderr);
    let drained = tokio::time::timeout(Duration::from_millis(200), collect)
        .await
        .is_ok();
    stdout.abort();
    stderr.abort();
    if (killed || !drained)
        && let Some(pgid) = pgid
    {
        // SAFETY: kill only sends a signal; the negative pid is the child's own group.
        unsafe { libc::kill(-(pgid as i32), libc::SIGKILL) };
    }
    Some(ProbeOutput {
        stdout: std::mem::take(&mut *stdout_bytes.lock().unwrap()),
        stderr: std::mem::take(&mut *stderr_bytes.lock().unwrap()),
    })
}

/// One `agy -p "/usage"` probe. stdin is /dev/null because a logged-out CLI otherwise waits for
/// an authentication code; the timeout kills the process rather than letting it hold the host's
/// quota loop.
async fn agy_probe(host: String) -> Option<AgentQuota> {
    agy_probe_cmd(
        Path::new("agy"),
        host,
        tokio::time::sleep(Duration::from_secs(20)),
    )
    .await
}

async fn agy_probe_cmd(
    program: &Path,
    host: String,
    stop: impl std::future::Future<Output = ()>,
) -> Option<AgentQuota> {
    // Stamp the read when the probe starts, not when the process exits: a cap line written while
    // the probe was in flight is newer evidence than the answer that probe had already received.
    let read_at = Utc::now();
    let mut command = tokio::process::Command::new(program);
    command
        .args([
            "-p",
            "/usage",
            "--output-format",
            "json",
            "--log-file",
            NULL_DEVICE,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let out = command_output_partial(command, stop).await?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    crate::quota::agy_output(&host, &stdout, read_at)
        .or_else(|| crate::quota::agy_output(&host, &stderr, read_at))
}

/// How one publish ended, beyond the boolean most writers need.
pub(crate) enum PublishOutcome {
    /// Accepted by the hub or safe in the spool, and appended to the replica.
    Written,
    /// The hub gave a verdict: retrying the same fact cannot help.
    Refused(String),
    /// Not written for a reason that may repair itself.
    Unwritten,
}

impl Host {
    pub(crate) fn new(cfg: Config, client: Client, replica: Store) -> Self {
        let sessions = Mutex::new(load_sessions(&cfg.data_dir));
        Self {
            cfg,
            client,
            replica: Mutex::new(replica),
            view: Mutex::default(),
            retiring_live: Mutex::default(),
            panes: PaneStore::default(),
            sessions,
            next_epoch: AtomicU64::new(1),
            next_report: AtomicU64::new(1),
            incarnations: Default::default(),
            fs: if cfg!(test) {
                crate::sweep::roomy_fs
            } else {
                crate::sweep::real_fs
            },
            wake: Notify::new(),
            seen: Notify::new(),
            started: Instant::now(),
            n: Counters::default(),
            run: Mutex::default(),
            rotation_wait_logged: Mutex::default(),
            rejects: Mutex::default(),
            reject_rings: Mutex::default(),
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

    /// Counts a failed herdr call, reported in `host.health`.
    pub(crate) fn herdr_error(&self) {
        bump(&self.n.herdr_errors);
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

    /// The replica as one (events, state) snapshot. The first call folds the whole log; each
    /// later call reads only the rows that arrived since — the loops never scan the table again.
    pub(crate) fn view(&self) -> Result<Arc<View>> {
        let mut cur = self.view.lock().unwrap();
        let new = {
            let replica = self.replica.lock().unwrap();
            // A refused row may already be folded: start over without it.
            // ponytail: reads every verdict each call; the file only grows on a refusal.
            for v in self.client.apply_verdicts(&replica)? {
                eprintln!(
                    "agent-fleet host: the hub refused {} ({} {}); dropped from this host's state",
                    v.id, v.status, v.why
                );
                *cur = Arc::new(View::default());
            }
            let last = cur.state.last.clone();
            match replica.after(last.as_deref(), usize::MAX >> 1) {
                Ok(new) => new,
                // The replica was replaced under this connection: fold its new log from scratch.
                Err(err) if err.downcast_ref::<UnknownCursor>().is_some() => {
                    *cur = Arc::new(View::default());
                    replica.all()?
                }
                Err(err) => return Err(err),
            }
        };
        if new.is_empty() {
            return Ok(cur.clone());
        }
        let mut next = (**cur).clone();
        for e in new {
            next.state.apply(&e);
            if dedupe_worthy(&e) {
                next.events.push(e);
            }
        }
        if next.events.len() > VIEW_EVENTS_MAX {
            next.events.drain(..next.events.len() - VIEW_EVENTS_MAX);
        }
        *cur = Arc::new(next);
        Ok(cur.clone())
    }

    fn stats(&self) -> HostStats {
        let (max_rss_kb, cpu_ms) = crate::stats::self_usage();
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        HostStats {
            uptime_s: self.started.elapsed().as_secs(),
            max_rss_kb,
            cpu_ms,
            rings: get(&self.n.rings),
            ring_failures: get(&self.n.ring_failures),
            herdr_errors: get(&self.n.herdr_errors),
            write_failures: get(&self.n.write_failures),
            spooled: get(&self.n.spooled),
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

    fn agent_id(&self, name: &str) -> String {
        format!("agent:{}/{}/{}", self.cfg.host, self.cfg.session, name)
    }

    /// Writes to the hub (or the spool) and to the local replica, so this host sees its own
    /// writes even while the hub is down. Copies merge by id, so the later echo is a no-op.
    /// Returns whether the event was written. One that was not stays out of the replica.
    /// `task.assigned` is exclusive: it goes through the sequencer, never the spool.
    pub(crate) async fn publish(&self, e: Envelope<Known>) -> bool {
        matches!(self.publish_outcome(e).await, PublishOutcome::Written)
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
            Known::TaskUnassigned(_) | Known::TaskState(_) => self
                .client
                .write_unspooled(&e)
                .await
                .map(|()| Sent::Accepted { duplicate: false }),
            _ => self.client.write(&e).await,
        };
        let spooled = match sent {
            Ok(Sent::Spooled(why)) => {
                bump(&self.n.spooled);
                eprintln!("agent-fleet host: {ty} spooled ({why})");
                true
            }
            Ok(Sent::Accepted { .. }) => false,
            Err(err) => {
                bump(&self.n.write_failures);
                let refused = err.downcast_ref::<Refused>().is_some();
                let text = format!("{err:#}");
                eprintln!("agent-fleet host: {ty} NOT written: {text}");
                return if refused {
                    PublishOutcome::Refused(text)
                } else {
                    PublishOutcome::Unwritten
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
        PublishOutcome::Written
    }

    /// Each herdr pane the fleet knows: its agent and the pane's shell pid. A pane herdr cannot
    /// describe is skipped.
    pub(crate) async fn pane_shells(&self) -> Result<Vec<(String, u32)>> {
        let asked = Instant::now();
        let list = herdr_call(&self.cfg.mux, "agent.list", json!({})).await?;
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
            let target = json!({ "pane_id": pane });
            let info = match herdr_call(&self.cfg.mux, "pane.process_info", target).await {
                Ok(info) => info,
                Err(err) => {
                    bump(&self.n.herdr_errors);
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
        let lead = self.view().ok().and_then(|v| {
            crate::spawn::find_spawn(&v.state, agent).map(|sp| crate::spawn::lead_now(&v.state, sp))
        });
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
        });
        if !self
            .publish(Envelope::new(
                self.actor(),
                crate::spawn::task_project(repo),
                m,
            ))
            .await
        {
            eprintln!("agent-fleet host: the lead was not told about {agent}'s retire");
        }
    }

    /// One tell from the host (#424): `to` is an agent id or the coordinator.
    async fn tell_ref(&self, to: String, kind: &str, reference: &str, text: String) -> bool {
        let m = Known::MsgSent(crate::event::MsgSent {
            to,
            kind: kind.into(),
            reference: reference.into(),
            text,
            closes: Vec::new(),
            group: None,
        });
        let sent = self.publish(self.presence(m)).await;
        if !sent {
            eprintln!("agent-fleet host: the {reference} {kind} tell was not sent");
        }
        sent
    }

    async fn health_loop(self: Arc<Self>) {
        // First report once the inventory has had a moment, then every minute.
        let start = tokio::time::Instant::now() + Duration::from_secs(5);
        let every = Duration::from_secs(crate::stats::HEALTH_EVERY_S as u64);
        let mut tick = tokio::time::interval_at(start, every);
        let worktree_volume = crate::scan::herdr_worktrees()
            .and_then(|p| p.ancestors().find(|a| a.exists()).map(Path::to_path_buf))
            .unwrap_or_else(|| self.cfg.data_dir.clone());
        let mut disk: Option<(u64, u64, DateTime<Utc>)> = None;
        let breakdown = Arc::new(Mutex::new(None::<(DateTime<Utc>, Vec<DiskEntry>)>));
        let sizes = Arc::new(Mutex::new(Sizes::new()));
        // One breakdown at a time; a panicked task is collected as the job's `Err` and the
        // job goes `Idle` — never a flag stuck running (the bug the `Job` replaced).
        let mut dust: Job<()> = Job::default();
        loop {
            tick.tick().await;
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
            let Some((disk_free, disk_total, sampled_at)) = disk else {
                continue;
            };
            let cached = breakdown.lock().unwrap().clone();
            let agents = self.panes.read().agents().count() as u32;
            let behind_since = self.behind_since();
            let checkouts = self.cfg.checkouts_now().ok();
            let repos = checkouts.iter().flat_map(|c| c.keys().cloned()).collect();
            // Unread repositories prove nothing either way: the field stays absent (#489).
            let claude_untrusted = checkouts.as_ref().and_then(|checkouts| {
                directories::BaseDirs::new().map(|b| {
                    crate::spawn::claude_untrusted(
                        checkouts,
                        self.cfg.config_dir.as_deref(),
                        b.home_dir(),
                        |v| std::env::var_os(v),
                    )
                })
            });
            self.publish(self.presence(Known::HostHealth(Box::new(HostHealth {
                host: self.cfg.host.clone(),
                disk_free,
                disk_total,
                agents,
                machine: Some(crate::stats::machine_usage()),
                disk: Some(DiskReport {
                    sampled_at,
                    breakdown_at: cached.as_ref().map(|(ts, _)| *ts),
                    breakdown: cached.map(|(_, entries)| entries).unwrap_or_default(),
                }),
                repos,
                claude_untrusted,
                stats: Some(self.stats()),
                commit: crate::update::COMMIT.map(str::to_string),
                behind_since,
                renames: Some(true),
            }))))
            .await;
        }
    }

    /// Every `SCAN_EVERY`: each agent's process tree cost, and every worktree of the repositories
    /// agents work in, sent when it changed.
    async fn scan_loop(self: Arc<Self>) {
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
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    if let Err(err) = self.scan_once(&mut prev, &mut hogwatch, &mut clones, &mut sweeps).await {
                        bump(&self.n.herdr_errors);
                        eprintln!("agent-fleet host: scan: {err:#}");
                    }
                }
                _ = qt.tick() => {
                    self.quota_once(&mut quotas).await;
                    self.rotate_once(&mut rotate_cfg_warned).await;
                }
            }
        }
    }

    /// Publish one program's quota when it changed (or always, for a probe whose `read_at` is
    /// itself the freshness signal), and track sources missing once per host run.
    async fn publish_quota(
        &self,
        q: &mut Quotas,
        kind: &str,
        quota: Option<AgentQuota>,
        always: bool,
    ) {
        match quota {
            Some(quota) => {
                q.missing.remove(kind);
                let new = always
                    || q.published
                        .get(kind)
                        .is_none_or(|was| crate::quota::changed(was, &quota));
                if new
                    && self
                        .publish(self.presence(Known::AgentQuota(quota.clone())))
                        .await
                {
                    q.published.insert(kind.to_string(), quota);
                }
            }
            None => {
                if q.missing.insert(kind.to_string()) {
                    eprintln!("agent-fleet host: no {kind} quota source on this machine");
                }
            }
        }
    }

    /// A `Failed` file whose attempt the fleet record still holds as `Rotating` lost its
    /// `rotate.failed` (refused, lost, or a crash before the report). Until it folds, `doctor`
    /// never shows the failure, so the host says it again; a repeat folds to nothing. The
    /// record's `Rotating` names the agent, so a role move never misattributes it.
    async fn republish_unheard_failure(&self, local: &crate::rotate::Rotation) {
        let crate::rotate::Rotation::Failed {
            attempt,
            session,
            reason,
            at_shell,
            ..
        } = local
        else {
            return;
        };
        let Ok(view) = self.view() else {
            return;
        };
        let Some(agent) = view.state.rotations.iter().find_map(|(agent, r)| {
            matches!(r, crate::state::Rotation::Rotating { session: s, attempt: a, .. }
                if s == session && a <= attempt)
            .then(|| agent.clone())
        }) else {
            return;
        };
        let fact = self.presence(Known::RotateFailed(crate::event::RotateFailed {
            agent: agent.clone(),
            reason: reason.clone(),
            session: Some(session.clone()),
            attempt: Some(*attempt),
            at_shell: Some(*at_shell),
        }));
        if !self.publish(fact).await {
            eprintln!("agent-fleet host: publish the unheard rotate.failed again failed");
            return;
        }
        // Its tells may have been lost with it: a duplicate tell is better than none.
        let text = format!(
            "coordinator rotation of {agent} attempt {attempt} failed: {reason}; the failure was not on the fleet record until now"
        );
        for to in crate::rotate::failure_recipients(&view.state, *at_shell) {
            if !self
                .tell_ref(to, "BLOCKED", "coordinator-rotate", text.clone())
                .await
            {
                eprintln!("agent-fleet host: the unheard rotation failure was not told");
            }
        }
    }

    /// Every `QUOTA_EVERY`: nudge the root coordinator on this host to rotate when it is due
    /// (`rotate::due`): its claude context snapshot reached the machine fleet.toml's
    /// `[coordinator] rotate_at_tokens`, or it was compacted 3 times this incarnation and its turn
    /// is over (#458). Never while a rotation is in flight.
    async fn rotate_once(&self, cfg_warned: &mut bool) {
        let Some(dir) = self.cfg.config_dir.as_deref() else {
            return;
        };
        let threshold = match crate::setup::coordinator_rotate_at_tokens(dir) {
            Ok(t) => t,
            Err(err) => {
                if !*cfg_warned {
                    eprintln!("agent-fleet host: [coordinator] rotate_at_tokens: {err:#}");
                    *cfg_warned = true;
                }
                None
            }
        };
        let mut local = match crate::rotate::read_rotation(dir).await {
            Ok(local) => local,
            Err(err) => {
                eprintln!("agent-fleet host: read the coordinator rotation: {err:#}");
                return;
            }
        };
        self.republish_unheard_failure(&local).await;
        if let crate::rotate::Rotation::Rotating {
            attempt,
            pid,
            pid_started,
            started,
            pane,
            session,
            step,
            ..
        } = &local
        {
            if let Ok(view) = self.view()
                && let Some(current) = self.local_coordinator_session(&view)
                && crate::rotate::is_replacement_incarnation(&local, &current)
            {
                let event = crate::rotate::RotationEvent::NewIncarnation { session: current };
                match crate::rotate::update_rotation(dir, &event).await {
                    Ok(_) => crate::rotate::mark_handover_used(dir),
                    Err(err) => {
                        eprintln!("agent-fleet host: record the rotated coordinator: {err:#}")
                    }
                }
                return;
            }
            if crate::rotate::rotation_holder_alive(*pid, *pid_started, *started) {
                return;
            }
            // `OldGone` is durable before the replacement may start. Once it is recorded, an
            // agent in that pane is the replacement even when its `agent.up` has not folded yet.
            if matches!(
                step,
                crate::rotate::Step::OldGone | crate::rotate::Step::Starting { .. }
            ) && matches!(
                crate::rotate::holds_agent(&self.cfg.mux, pane).await,
                Ok(true)
            ) {
                let event = crate::rotate::RotationEvent::Finish {
                    attempt: *attempt,
                    session: session.clone(),
                    new_session: None,
                };
                match crate::rotate::update_rotation(dir, &event).await {
                    Ok(_) => crate::rotate::mark_handover_used(dir),
                    Err(err) => eprintln!(
                        "agent-fleet host: record the finished coordinator rotation: {err:#}"
                    ),
                }
                return;
            }
            let at_shell = crate::rotate::pane_at_shell(&self.cfg.mux, pane).await;
            // Past the old session's exit with the pane unreadable, the dead child's work
            // may already be the new session starting in it: the NewIncarnation observation
            // completes the rotation, and a failure declared now would punish a success.
            // That wait is bounded by the file's last step write; after it, a pane that
            // never proved itself the coordinator is a dead rotation, not a silent wedge.
            let last_step = std::fs::metadata(crate::rotate::rotation_path(dir))
                .and_then(|m| m.modified())
                .ok();
            let grace_over = last_step.is_some_and(|at| {
                at.elapsed().unwrap_or_default() > crate::rotate::INCARNATION_GRACE
            });
            if matches!(
                step,
                crate::rotate::Step::OldGone | crate::rotate::Step::Starting { .. }
            ) && !at_shell
                && !grace_over
            {
                let mut logged = self.rotation_wait_logged.lock().unwrap();
                if *logged != Some(*attempt) {
                    eprintln!(
                        "agent-fleet host: coordinator rotation attempt {attempt} waits for its new incarnation: finish process {pid} is gone and {pane} cannot be read"
                    );
                    *logged = Some(*attempt);
                }
                return;
            }
            match crate::rotate::recover_dead_rotation(dir, at_shell).await {
                Ok(Some(recovered)) => {
                    let reason = recovered.reason.clone();
                    eprintln!("agent-fleet host: coordinator rotation recovery: {reason}");
                    // Files written before the attempt carried its agent id fall back to the
                    // current holder; new files never misattribute a role that moved meanwhile.
                    let agent = match recovered.agent.as_str() {
                        "" => self
                            .view()
                            .ok()
                            .and_then(|v| v.state.root_coordinator_holder().map(str::to_string)),
                        _ => Some(recovered.agent.clone()),
                    };
                    if let Some(agent) = agent {
                        let fact = self.presence(Known::RotateFailed(crate::event::RotateFailed {
                            agent: agent.clone(),
                            reason: reason.clone(),
                            session: Some(recovered.session.clone()),
                            attempt: Some(recovered.attempt),
                            at_shell: Some(recovered.at_shell),
                        }));
                        if !self.publish(fact).await {
                            eprintln!("agent-fleet host: write rotate.failed failed");
                        }
                        let how = if recovered.at_shell {
                            format!(
                                "start it with: agent-fleet coordinator claude --pane {}",
                                recovered.pane
                            )
                        } else {
                            "inspect the rotation and start it again".into()
                        };
                        let text = format!(
                            "coordinator rotation of {agent} attempt {} failed: {reason}; {how}",
                            recovered.attempt
                        );
                        let leads = self
                            .view()
                            .map(|v| {
                                crate::rotate::failure_recipients(&v.state, recovered.at_shell)
                            })
                            .unwrap_or_else(|_| vec![COORDINATOR.into()]);
                        for to in leads {
                            if !self
                                .tell_ref(to, "BLOCKED", "coordinator-rotate", text.clone())
                                .await
                            {
                                eprintln!("agent-fleet host: the rotation failure was not told");
                            }
                        }
                    } else {
                        eprintln!(
                            "agent-fleet host: coordinator rotation attempt {} failed, but no agent is known to report it as: {reason}",
                            recovered.attempt
                        );
                    }
                    return;
                }
                Ok(None) => return,
                Err(err) => {
                    eprintln!("agent-fleet host: recover the coordinator rotation: {err:#}");
                    return;
                }
            }
        }
        let stale_incarnation = match &local {
            crate::rotate::Rotation::Nudged { session, .. }
            | crate::rotate::Rotation::Failed { session, .. }
            | crate::rotate::Rotation::Done {
                session,
                new_session: None,
                ..
            } => Some(session.clone()),
            _ => None,
        };
        if let Some(rotated) = stale_incarnation
            && let Ok(view) = self.view()
            && let Some(current) = self.local_coordinator_session(&view)
            && current != *rotated
        {
            let event = crate::rotate::RotationEvent::NewIncarnation { session: current };
            match crate::rotate::update_rotation(dir, &event).await {
                Ok(new) => local = new,
                Err(err) => {
                    eprintln!("agent-fleet host: reset the stale coordinator rotation: {err:#}");
                    return;
                }
            }
        }
        let Ok(view) = self.view() else { return };
        let Some(due) = crate::rotate::due(
            &view.state,
            &self.cfg.host,
            &self.cfg.data_dir,
            &local,
            threshold,
            Utc::now(),
        ) else {
            return;
        };
        if let Some(session) = view.state.session_of(&due.agent) {
            // The file is the gate against a duplicate nudge, so it moves first. A crash after
            // it delays the nudge until RENUDGE; the inverse order can ring the next session.
            let event = crate::rotate::RotationEvent::Nudge {
                session: session.clone(),
                at: Utc::now(),
                why: due.why.clone(),
            };
            if let Err(err) = crate::rotate::update_rotation(dir, &event).await {
                eprintln!("agent-fleet host: record the rotation nudge: {err:#}");
                return;
            }
            let fact = self.presence(Known::RotateNudged(crate::event::RotateNudged {
                agent: due.agent.clone(),
                session,
                why: due.why.clone(),
            }));
            if !self.publish(fact).await {
                eprintln!("agent-fleet host: write rotate.nudged failed");
            }
            if self
                .publish(self.presence(Known::MsgSent(crate::rotate::nudge_tell(&due))))
                .await
            {
                eprintln!(
                    "agent-fleet host: coordinator nudged to rotate: {}",
                    due.why
                );
            }
        }
    }

    /// The claude accounts this host's profiles can start beyond the stock one: quota key and
    /// locally expanded config dir. The key uses the profile's raw configured value, matching
    /// what the routing CLI can compute without knowing this host's home directory.
    /// The flag is false when a checkout's profiles could not be read, so which files are claimed is
    /// unknown.
    fn claude_account_sources(&self) -> (Vec<(String, PathBuf)>, bool) {
        let Some(home) = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()) else {
            return (Vec::new(), false);
        };
        let mut out = BTreeMap::new();
        let mut complete = true;
        let Ok(checkouts) = self.cfg.checkouts_now() else {
            return (Vec::new(), false);
        };
        for checkout in checkouts.values() {
            let cfg = match crate::spawn::load_in(checkout, self.cfg.config_dir.as_deref()) {
                Ok((cfg, _)) => cfg,
                Err(e) => {
                    eprintln!("quota: claude accounts unknown, reading the stock file only: {e:#}");
                    complete = false;
                    continue;
                }
            };
            for profile in cfg.profiles.values() {
                if profile.kind != "claude" || crate::spawn::quota_kind(profile) == "claude" {
                    continue;
                }
                let raw = &profile.env["CLAUDE_CONFIG_DIR"];
                out.insert(
                    crate::spawn::quota_kind(profile),
                    PathBuf::from(crate::spawn::expand_tilde(raw, &home)),
                );
            }
        }
        (out.into_iter().collect(), complete)
    }

    /// Every `QUOTA_EVERY`: each agent program's usage quota on this machine, sent when
    /// anything but `read_at` changed — and once at start. A source that is not there is
    /// skipped; each is logged as missing at most once per host start.
    async fn quota_once(&self, q: &mut Quotas) {
        // The devin CLI refreshes its own cache when a Devin starts; nudge it otherwise.
        if q.devin_status
            .is_none_or(|t| t.elapsed() >= DEVIN_STATUS_EVERY)
            && on_path("devin")
        {
            q.devin_status = Some(Instant::now());
            tokio::spawn(async {
                let mut c = tokio::process::Command::new("devin");
                c.args(["auth", "status"]);
                let _ = crate::kill::limited(c, Duration::from_secs(30)).await;
            });
        }
        let host = &self.cfg.host;
        for (kind, read) in [
            (
                "codex",
                crate::quota::codex_sessions().map(|d| crate::quota::codex(host, &d)),
            ),
            (
                "devin",
                crate::quota::devin_cache().map(|d| crate::quota::devin(host, &d)),
            ),
        ] {
            self.publish_quota(q, kind, read.flatten(), false).await;
        }
        let home = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf());
        let (sources, complete) = self.claude_account_sources();
        let accounts: Vec<(String, PathBuf)> = sources
            .into_iter()
            .filter_map(|(kind, dir)| {
                Some((kind, crate::quota::claude_file_for(&dir, home.as_deref()?)?))
            })
            .collect();
        let claimed: Vec<PathBuf> = accounts.iter().map(|(_, f)| f.clone()).collect();
        let stock = crate::client::Paths::base().ok().and_then(|d| {
            crate::quota::newest_unclaimed_claude(&d, complete.then_some(&claimed[..]))
        });
        let mut claude = vec![(
            "claude".to_string(),
            stock.map(|f| crate::quota::claude(host, &f)),
        )];
        for (kind, file) in accounts {
            let read = crate::quota::claude_account(host, &kind, &file);
            claude.push((kind, Some(read)));
        }
        for (kind, read) in claude {
            self.publish_quota(q, &kind, read.flatten(), false).await;
        }
        if !q.agy_probe.running()
            && q.agy_probe
                .last()
                .is_none_or(|t| t.elapsed() >= AGY_PROBE_EVERY)
            && on_path("agy")
        {
            q.agy_probe.start(agy_probe(host.clone()));
        }
        if let Some(res) = q.agy_probe.take_finished().await {
            let read = res.ok().flatten();
            // Unlike the file/cache readers, this probe's `read_at` is the only freshness fact
            // the fleet has. Publish it even when the buckets are unchanged; a suppressed
            // heartbeat would look exactly like a dead probe ten minutes later.
            self.publish_quota(q, "agy", read, true).await;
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
        let mut repos: BTreeSet<String> = self.cfg.repos.iter().cloned().collect();
        match self.cfg.checkouts_now() {
            Ok(c) => repos.extend(c.values().map(|d| d.to_string_lossy().into_owned())),
            Err(e) => eprintln!("agent-fleet host: connected repos: {e:#}"),
        }
        let mut agent_pids: HashSet<u32> = HashSet::new();
        let mut sampled = HashSet::new();
        // Each agent's process cwds' git toplevels, for the extra-tree attribution (#424).
        let mut tops: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for a in list["agents"].as_array().into_iter().flatten() {
            let pane = a["pane_id"].as_str().unwrap_or_default();
            let cwd = a["foreground_cwd"]
                .as_str()
                .or(a["cwd"].as_str())
                .map(str::to_string);
            let target = json!({ "pane_id": pane });
            let info = match herdr_call(&self.cfg.mux, "pane.process_info", target).await {
                Ok(info) => info,
                Err(err) => {
                    bump(&self.n.herdr_errors);
                    eprintln!("agent-fleet host: processes of {pane}: {err:#}");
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
                None => procs.cpu_pct(&before, &tree, gap),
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
            })))
            .await;
        }
        prev.retain(|a, _| sampled.contains(a));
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
        repos.extend(known.values().filter(mine).map(|w| w.state.repo.clone()));
        // A gate run here over ssh leaves an agent-named linked tree of a second clone under
        // /tmp or the cache root: its clone joins, so doctor and a retire's sweep see the tree.
        repos.extend(clones.get(state, &agent_tree_roots()).await.iter().cloned());
        let repo_list: Vec<String> = repos.iter().cloned().collect();
        let mut all = Vec::new();
        // Every linked worktree of a scanned repo, for the name-claiming attribution (#442).
        let mut named: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut unanswered: HashSet<String> = HashSet::new();
        let herdr = herdr_ground(&self.cfg.mux);
        for repo in repos {
            let found = scan::worktrees(&self.cfg.host, &repo, herdr.as_deref()).await;
            let ours = known
                .values()
                .filter(mine)
                .filter(|k| k.state.repo == repo)
                .map(|k| k.state.path.as_str());
            let listed: Option<Vec<&str>> = found
                .as_ref()
                .map(|f| f.iter().map(|w| w.path.as_str()).collect());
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
                unanswered.insert(repo);
                continue;
            };
            for w in &found {
                let key = crate::state::worktree_key(&w.host, &w.path);
                if known.get(&key).map(|k| &k.state) != Some(w) {
                    self.publish(self.presence(Known::WorktreeState(w.clone())))
                        .await;
                }
            }
            all.extend(found.iter().map(worktree_ground));
            for w in &found {
                let (p, linked) = worktree_ground(w);
                if linked {
                    named.insert(p, w.branch.clone());
                }
            }
        }
        let mut groups = scan::by_worktree(&procs, &agent_pids, &all, |d| {
            Path::new(d).try_exists().ok()
        });
        // Agent programs outside every herdr pane tree: every agent runs in herdr. Managed =
        // any ancestor is `herdr`; the host's own tree (its `devin auth status` refresh) is
        // out, and so is a program's own infrastructure — an `app-server`/`daemon`
        // subcommand process and everything under it.
        let own: HashSet<u32> = procs.tree(std::process::id()).into_iter().collect();
        let infra: HashSet<u32> = procs
            .0
            .iter()
            .filter(|(_, p)| crate::kill::AGENTS.contains(&p.name.as_str()))
            .filter(|&(&pid, _)| crate::scan::daemonish(pid))
            .map(|(&pid, _)| pid)
            .collect();
        let mut seen = HashSet::new();
        for (&pid, p) in &procs.0 {
            if !crate::kill::AGENTS.contains(&p.name.as_str())
                || own.contains(&pid)
                || procs.under(pid, "herdr")
                || self.cfg.mux.holds(&procs, pid)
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
        let all = instance_ground(
            all,
            &under_root,
            &scan::marked_agent,
            &|a| instance_agent(state, &prefix, a),
            &recorded_here,
        );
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
                if let Some(why) = scan::stray(&procs, pid, live.as_ref(), chrono::Utc::now()) {
                    proved.insert(pid, why.to_string());
                }
            }
        }
        for (name, dir) in &self.cfg.locks {
            for pid in scan::lock_orphan(dir, &procs) {
                proved
                    .entry(pid)
                    .or_insert_with(|| format!("{name} lock owner dead"));
            }
        }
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
            spawn_claims(state, &self.cfg.host, &up, &all, now, &scan::marked_agent);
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
                &all,
                root,
                &names,
                &owners,
                &scan::fleet_marked,
            ));
            claimed.extend(up_named_claims(
                &all,
                root,
                state,
                &owners,
                &scan::fleet_marked,
            ));
        }
        let trees = ground_trees(state, &self.cfg.host, &all, now);
        let (retired, gone, live, unheld) = {
            let ground = Ground {
                trees: &trees,
                now,
                all: &all,
                assigned: &assigned,
                owners: &owners,
                claimed: &claimed,
                up: &up,
                recorded: &recorded,
                on_disk: &on_disk,
                unanswered: &unanswered,
                marked: &crate::scan::fleet_marked,
            };
            let (retired, gone, live) = dead_worktrees(&ground);
            (
                retired,
                gone,
                live,
                unheld_worktrees(&ground, herdr_root.as_deref()),
            )
        };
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
                if let Some(a) = scan::marked_agent(path) {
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
                cpu_pct: procs.cpu_pct(&before, &g.pids, gap),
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
        // The dead-owner half of attribution: a reparented process a marker, a `run
        // --detach` group or an own-tree cwd still names a retired agent's is proved
        // like a dead worktree's — "its agent <name> gone". Runs before `descendants`
        // so the proof carries the whole subtree under the attributed root.
        for (pid, why) in scan::attributed_strays(
            &procs,
            &before,
            &attrib,
            &up,
            &exclude,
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
                .filter(|&pid| attrib.owner(&procs, pid).is_some_and(|a| up.contains(&a))),
        );
        for (pid, why) in scan::worktree_orphans(
            &procs,
            &before,
            &scan::Graves {
                retired: &retired,
                gone: &gone,
                live: &live,
                in_deleted: &in_deleted,
            },
            &exclude,
            chrono::Utc::now(),
            scan::ORPHAN_MIN,
        ) {
            proved.entry(pid).or_insert_with(|| why.to_string());
        }
        // A linked worktree under herdr's root that nothing holds — no live agent assigned, no
        // spawn in flight, no up agent or lead it is named for — can no longer clean up after
        // itself. The same proof there is killable, once a stray is `UNHELD_MIN` old,
        // idle or not.
        for (pid, why) in
            scan::unheld_strays(&procs, &before, &unheld, &exclude, chrono::Utc::now())
        {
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
        for (pid, why) in scan::live_strays(
            &procs,
            &before,
            &linked_assigned,
            &exclude,
            chrono::Utc::now(),
            scan::ORPHAN_MIN,
        ) {
            proved.entry(pid).or_insert_with(|| why.to_string());
        }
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
        let mut seen_services = HashSet::new();
        for (&pid, unit) in &serviced {
            let started = procs.0.get(&pid).and_then(|p| p.started);
            seen_services.insert(pid);
            // A standing keep refuses a service report of its pid: it would be refused again.
            if started.is_none() || state.keep(&self.cfg.host, pid).is_some() {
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
            if !alive && !scan::after_read(d.started, read_at) {
                self.publish(self.presence(Known::ProcessDetached(ProcessDetached {
                    host: self.cfg.host.clone(),
                    pid: d.pid,
                    agent: d.agent.clone(),
                    cmd: None,
                    started: None,
                    sid: None,
                })))
                .await;
            }
        }
        // A detached job's session ends when no live process holds it: from then on its number
        // may be reused, so the record must not outlive it (#470).
        for (sid, agent) in scan::ended_sessions(state, &self.cfg.host, &procs, read_at) {
            self.publish(self.presence(Known::ProcessDetached(ProcessDetached {
                host: self.cfg.host.clone(),
                pid: sid,
                agent,
                cmd: None,
                started: None,
                sid: Some(sid),
            })))
            .await;
        }
        // Only now, with the orphan proofs in hand, judge hot groups. Three scans and fifteen
        // minutes make a report; automatic stopping stays narrower than the report — every
        // member must carry a proof, then the same identity-checked TERM/KILL path as a
        // worktree sweep stops exactly those processes.
        let hot = crate::hog::hot_groups(&procs, &before, gap, &hog_owned);
        let qualified = hogwatch.scan(&hot, now);
        let mut active: HashSet<u32> = HashSet::new();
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
            };
            self.publish(self.presence(Known::ProcessHog(report))).await;
            // A member still named by a `proc.kept` record is never stopped: a keep
            // lapsed only by its owner going down — the owner may return — is no
            // license to kill what it covered.
            if !crate::hog::orphan_group(&hog, &proved)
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
                })))
                .await;
            }
        }
        for (id, pid) in gone_blockers(state, &self.cfg.host, &procs) {
            let note = Some(format!("pid {pid} is gone"));
            self.publish(
                self.presence(Known::BlockerResolved(BlockerResolved { note }))
                    .re(id),
            )
            .await;
        }
        self.sweep_once(sweeps, &tops, &repo_list, &named, state)
            .await;
        Ok(())
    }

    /// Keeps the replica current: pull from the cursor, then follow the SSE feed. Reconnects forever.
    /// Every `LOCKS_EVERY`: each watched lock's holder and queue, sent as they change. A change
    /// that could not be written is sent again on the next read.
    async fn lock_loop(self: Arc<Self>) {
        let mut seen: HashMap<String, scan::Lock> = HashMap::new();
        let mut tick = tokio::time::interval(LOCKS_EVERY);
        loop {
            tick.tick().await;
            for (name, dir) in &self.cfg.locks {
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
                    seen.insert(name.clone(), now);
                }
            }
        }
    }

    /// `[[locks]] notify` in fleet.toml: INFO to the holders and waiters of the listed resources
    /// and the agents of its `repo:` entries, one `msg.sent` each, sharing one group id.
    async fn notify_grant(&self, name: &str, hold: &ResourceHold) {
        let Some(dir) = self.cfg.config_dir.as_deref() else {
            return;
        };
        let notify = match crate::setup::lock_notify(dir) {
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
        let checkouts = match crate::setup::registered(dir) {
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
        self.client
            .follow(cursor.as_deref(), |e| {
                let id = e.id.clone();
                self.ingest(&[e], Some(&id))?;
                self.wake.notify_one();
                Ok(())
            })
            .await?;
        bail!("hub closed the event stream")
    }

    fn ingest(&self, events: &[Event], cursor: Option<&str>) -> Result<()> {
        let replica = self.replica.lock().unwrap();
        for e in events {
            // Already here: an own write the hub echoes back, so it has it.
            if !replica.append(e)? {
                replica.advance(&e.id, Standing::Accepted)?;
            }
        }
        if let Some(c) = cursor {
            replica.set_meta("cursor", c)?;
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
    /// herdr's status for some programs does not follow their screen: a Devin pane stays
    /// `working` (or turns `done`) after a rate-limit notice (#310), a Codex pane turns `done` at
    /// its usage-limit notice (#335). Each pass reads every pane whose program has a screen
    /// classifier (`stuck::screen_reader`) and records what the screen shows: `blocked` while
    /// the notice stands before its reset (with the `agent.signal` it stands for, `rate_limit`
    /// or `quota`, naming the reset, once per episode), `idle` at the box, `working` while it
    /// works. A pane with a dialog open is left to herdr.
    pub(crate) async fn program_screens(&self, s: &State) {
        let now = chrono::Utc::now();
        let tz = *chrono::Local::now().offset();
        let panes: Vec<(String, String, u64, AgentState, String)> = self
            .panes
            .read()
            .agents()
            .filter_map(|(p, l)| {
                let kind = s.agents.get(&l.agent)?.kind.clone()?;
                crate::stuck::screen_reader(&kind)?;
                Some((p.clone(), l.agent.clone(), l.epoch, l.state, kind))
            })
            .collect();
        for (pane, agent, epoch, was, kind) in panes {
            let Some(reader) = crate::stuck::screen_reader(&kind) else {
                continue;
            };
            let worked = s.agents.get(&agent).and_then(|a| a.worked);
            let read = crate::stuck::screen_of(self, &pane)
                .await
                .filter(|t| !crate::stuck::dialog_open(t));
            let screen = read.as_deref().and_then(|t| reader(t, now, tz));
            // This episode's signalled stop and reset, fixed when first seen: a countdown
            // re-read each pass would move with the clock and never lift.
            let episode = |signal: &str| {
                let kind = match signal {
                    "rate_limit" => StuckCause::RateLimit,
                    _ => StuckCause::Quota,
                };
                s.episodes
                    .get(&agent)
                    .and_then(|e| e.program.as_ref())
                    .filter(|g| g.cause.kind() == kind && worked.is_none_or(|w| g.since >= w))
            };
            let Some(crate::stuck::Screen {
                mut state,
                until,
                fixed,
                signal,
            }) = screen
            else {
                // Unreadable or unclassified: a block this loop set ends at its own reset.
                let recorded = ["rate_limit", "quota"]
                    .iter()
                    .find_map(|g| episode(g))
                    .map(crate::stuck::recorded_reset);
                if was == AgentState::Blocked && recorded.is_some_and(|r| now >= r) {
                    eprintln!("agent-fleet host: {agent}: limit over, screen unread; idle");
                    self.observe_from(&pane, epoch, Some(was), AgentState::Idle)
                        .await;
                }
                continue;
            };
            if state == AgentState::Blocked {
                let mine = episode(signal);
                let recorded = mine.map(crate::stuck::recorded_reset);
                // The same limit as recorded keeps the recorded reset; only a clock time past
                // it, and not that reset again a day on, proves a new one.
                let new = mine.is_none()
                    || (fixed
                        && until.zip(recorded).is_some_and(|(u, r)| {
                            u > r + chrono::Duration::minutes(1) && !crate::stuck::same_reset(u, r)
                        }));
                if new {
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
                } else if recorded.is_some_and(|r| now >= r) {
                    state = AgentState::Idle;
                }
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

pub(crate) fn short(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

/// The agy log `spawn` gives the program and `stuck::agy_logs` watches. One file per agent name
/// under the host's data dir, truncated at spawn so its contents belong to that agent's run.
pub(crate) fn agy_log_path(data_dir: &Path, name: &str) -> PathBuf {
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
    data_dir.join("agy").join(format!("{file}.log"))
}

/// Runs until one of its loops stops. They are meant to run forever, so any stop (a panic, a
/// poisoned lock) ends the process, for a supervisor to restart, instead of leaving a host that
/// looks healthy and no longer syncs or delivers.
pub async fn run(cfg: Config, client: Client) -> Result<()> {
    // Every hook this host spawns (ready, retire, the merge gate) inherits this PATH, so one place
    // covers them all (#353). Runs before any task is spawned below.
    let path = path_with_system_dirs(&std::env::var_os("PATH").unwrap_or_default());
    // SAFETY: called once at the top of the host run, before the sync, scan and spawn tasks start,
    // so no other thread reads or writes the environment concurrently.
    unsafe { std::env::set_var("PATH", path) };
    let replica = Store::open(&cfg.replica)?;
    eprintln!(
        "agent-fleet host: host={} session={} {} replica={} ({} events)",
        cfg.host,
        cfg.session,
        cfg.mux.describe(),
        cfg.replica.display(),
        replica.len()?
    );
    let host = Arc::new(Host::new(cfg, client, replica));
    tokio::select! {
        r = tokio::spawn(host.clone().sync_loop()) => bail!("replica sync stopped: {r:?}"),
        r = tokio::spawn(host.clone().health_loop()) => bail!("health reports stopped: {r:?}"),
        r = tokio::spawn(host.clone().delivery_loop()) => bail!("doorbell delivery stopped: {r:?}"),
        r = tokio::spawn(host.clone().presence_loop()) => bail!("presence stopped: {r:?}"),
        r = tokio::spawn(host.clone().scan_loop()) => bail!("scans stopped: {r:?}"),
        r = tokio::spawn(host.clone().lock_loop()) => bail!("lock reads stopped: {r:?}"),
        r = tokio::spawn(crate::watch::watch_loop(host.clone())) => bail!("the watch tick stopped: {r:?}"),
        r = tokio::spawn(crate::spawn::spawn_loop(host.clone())) => bail!("spawning stopped: {r:?}"),
        r = tokio::spawn(crate::update::update_loop(host.clone())) => bail!("self-update stopped: {r:?}"),
    }
}

/// The system dirs a host's hooks need (`lsof` lives in `/usr/sbin`), appended to `PATH` once.
const SYSTEM_DIRS: [&str; 5] = ["/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"];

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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;
    use tokio::net::unix::OwnedWriteHalf;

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

    #[cfg(unix)]
    #[tokio::test]
    async fn an_agy_probe_keeps_output_when_the_login_wait_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("agy");
        let printed = dir.path().join("printed");
        // It prints, says so through `printed`, then waits for a code that never comes. The
        // probe is stopped only once it has printed: no wall-clock budget to lose under load
        // (#289, #323).
        crate::write_script(
            &program,
            &format!(
                "#!/bin/sh\nprintf '%s' '{{\"status\":\"ERROR\",\"response\":\"\",\"error\":\"authentication failed or timed out\"}}'\n: > '{}'\nexec sleep 30\n",
                printed.display()
            ),
        );
        let stop = async {
            while !printed.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let q = agy_probe_cmd(&program, "h".into(), stop).await.unwrap();
        assert!(
            q.exhausted && q.windows.is_empty(),
            "the partial output still proves the host is logged out"
        );
    }

    #[tokio::test]
    async fn a_killed_probe_takes_its_process_group_with_it() {
        // #342: a helper the probed program started, holding its stdout open, dies with it.
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("agy");
        let helper = dir.path().join("helper");
        let printed = dir.path().join("printed");
        crate::write_script(
            &program,
            &format!(
                "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nprintf '%s' '{{\"status\":\"ERROR\",\"response\":\"\",\"error\":\"authentication failed or timed out\"}}'\n: > '{}'\nexec sleep 30\n",
                helper.display(),
                printed.display()
            ),
        );
        let stop = async {
            while !printed.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        assert!(agy_probe_cmd(&program, "h".into(), stop).await.is_some());
        let pid: i32 = std::fs::read_to_string(&helper)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SIGKILL is sent before the probe returns; init reaps the helper soon after. The
        // ceiling only bounds a failure: the helper's own sleep is 30 s.
        let gone = |pid: i32| {
            // SAFETY: signal 0 only checks that the pid exists.
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            let zombie = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .is_ok_and(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .trim_start()
                        .starts_with('Z')
                });
            !alive || zombie
        };
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while !gone(pid) && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(gone(pid), "helper {pid} outlived the probe");
    }

    /// herdr 0.9.5's `agent.get` for a named pane back at its shell, verbatim from #402 (paths
    /// and titles elided).
    pub(crate) const AT_SHELL: &str = r#"{"agent":{"agent_status":"idle","cwd":"…","focused":false,"foreground_cwd":"…","name":"coordinator","pane_id":"w51:p1","revision":9,"terminal_title":"…","workspace_id":"w51"},"type":"agent_info"}"#;

    /// A herdr stand-in: one pane `w:1` with one agent `a`, speaking the same NDJSON socket API.
    #[derive(Default)]
    pub(super) struct FakeHerdr {
        status: Mutex<String>,
        pub(super) prompts: Mutex<Vec<String>>,
        /// The `target` of each `agent.read`.
        pub(super) reads: Mutex<Vec<String>>,
        /// How long `agent.read` and `pane.process_info` take to answer, in ms.
        pub(super) delay: Mutex<u64>,
        /// `agent.prompt` takes the text and hangs up without answering.
        pub(super) hangup: Mutex<bool>,
        /// `agent.prompt` answers with an error.
        pub(super) refuse: Mutex<bool>,
        /// `agent.read` answers with an error.
        pub(super) unreadable: Mutex<bool>,
        /// What `agent.read` shows; a prompt is appended to it when `echo` is set.
        pub(super) screen: Mutex<String>,
        pub(super) echo: Mutex<bool>,
        subs: tokio::sync::Mutex<Vec<OwnedWriteHalf>>,
        /// The `(target, name)` of each `agent.rename`.
        pub(super) renames: Mutex<Vec<(String, String)>>,
        /// The `(target, keys)` of each `agent.send_keys`.
        pub(super) keys: Mutex<Vec<(String, Value)>>,
        /// `agent.rename` answers with an error.
        pub(super) refuse_rename: Mutex<bool>,
        /// `workspace.get`: id -> (label, pane count); absent answers `workspace_not_found`.
        pub(super) workspaces: Mutex<HashMap<String, (String, u64)>>,
        /// The `(workspace_id, label)` of each `workspace.rename`.
        pub(super) ws_renames: Mutex<Vec<(String, String)>>,
        /// What `agent.list` lists.
        pub(super) list: Mutex<Vec<Value>>,
        /// How long `agent.list` takes to answer, in ms; its rows are already chosen.
        pub(super) list_delay: Mutex<u64>,
        /// How many `agent.list` calls arrived.
        pub(super) list_calls: Mutex<usize>,
        /// The agent left: `agent.get` describes the named pane at its shell, as herdr 0.9.5
        /// does (#402).
        pub(super) left: Mutex<bool>,
        /// `agent.get` fails, as when herdr cannot read the pane.
        blind: Mutex<bool>,
        /// pane → `shell_pid` for `pane.process_info`.
        pub(super) shell_pids: Mutex<HashMap<String, u64>>,
        /// What `worktree.list` lists.
        pub(super) worktrees: Mutex<Vec<Value>>,
        /// Each `pane.close` target.
        pub(super) closed: Mutex<Vec<String>>,
    }

    impl FakeHerdr {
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
                    match req["method"].as_str().unwrap() {
                        "events.subscribe" => {
                            wr.write_all(
                                reply(json!({ "type": "subscription_started" })).as_bytes(),
                            )
                            .await
                            .unwrap();
                            fake.subs.lock().await.push(wr);
                        }
                        "agent.get" if *fake.blind.lock().unwrap() => {
                            wr.write_all(
                                format!(
                                    "{}\n",
                                    json!({ "id": "fleet", "error": {
                                        "code": "unreadable", "message": "the pane cannot be read" } })
                                )
                                .as_bytes(),
                            )
                            .await
                            .unwrap();
                        }
                        "agent.get" if *fake.left.lock().unwrap() => {
                            wr.write_all(reply(serde_json::from_str(AT_SHELL).unwrap()).as_bytes())
                                .await
                                .unwrap();
                        }
                        "agent.get" => {
                            let status = fake.status.lock().unwrap().clone();
                            let agent = json!({ "name": "a", "agent": "claude", "agent_status": status, "pane_id": "w:1" });
                            wr.write_all(reply(json!({ "agent": agent })).as_bytes())
                                .await
                                .unwrap();
                        }
                        "agent.read" => {
                            fake.reads
                                .lock()
                                .unwrap()
                                .push(req["params"]["target"].as_str().unwrap().into());
                            let text = fake.screen.lock().unwrap().clone();
                            let delay = *fake.delay.lock().unwrap();
                            tokio::time::sleep(Duration::from_millis(delay)).await;
                            let answer = if *fake.unreadable.lock().unwrap() {
                                format!(
                                    "{}\n",
                                    json!({ "id": req["id"], "error": { "code": "x", "message": "no" } })
                                )
                            } else {
                                reply(json!({ "type": "pane_read", "read": { "text": text } }))
                            };
                            wr.write_all(answer.as_bytes()).await.unwrap();
                        }
                        "agent.prompt" => {
                            let text: String = req["params"]["text"].as_str().unwrap().into();
                            if *fake.echo.lock().unwrap() {
                                fake.screen.lock().unwrap().push_str(&format!("\n> {text}"));
                            }
                            fake.prompts.lock().unwrap().push(text);
                            if *fake.hangup.lock().unwrap() {
                                return;
                            }
                            let answer = if *fake.refuse.lock().unwrap() {
                                format!(
                                    "{}\n",
                                    json!({ "id": req["id"], "error": { "code": "x", "message": "no" } })
                                )
                            } else {
                                reply(json!({ "agent": { "agent_status": "working" } }))
                            };
                            wr.write_all(answer.as_bytes()).await.unwrap();
                        }
                        "agent.send_keys" => {
                            let p = &req["params"];
                            fake.keys
                                .lock()
                                .unwrap()
                                .push((p["target"].as_str().unwrap().into(), p["keys"].clone()));
                            wr.write_all(reply(json!({})).as_bytes()).await.unwrap();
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
                                reply(json!({ "type": "ok" }))
                            };
                            wr.write_all(answer.as_bytes()).await.unwrap();
                        }
                        "workspace.get" => {
                            let id = req["params"]["workspace_id"].as_str().unwrap_or("");
                            let got = fake.workspaces.lock().unwrap().get(id).cloned();
                            let answer = match got {
                                Some((label, panes)) => reply(json!({
                                    "type": "workspace_info",
                                    "workspace": { "workspace_id": id, "label": label, "pane_count": panes }
                                })),
                                None => format!(
                                    "{}\n",
                                    json!({ "id": req["id"], "error": { "code": "workspace_not_found", "message": "no" } })
                                ),
                            };
                            wr.write_all(answer.as_bytes()).await.unwrap();
                        }
                        "workspace.rename" => {
                            let p = &req["params"];
                            let id = p["workspace_id"].as_str().unwrap().to_string();
                            let label = p["label"].as_str().unwrap().to_string();
                            if let Some(w) = fake.workspaces.lock().unwrap().get_mut(&id) {
                                w.0 = label.clone();
                            }
                            fake.ws_renames.lock().unwrap().push((id, label));
                            wr.write_all(reply(json!({ "type": "workspace_info" })).as_bytes())
                                .await
                                .unwrap();
                        }
                        "agent.list" => {
                            *fake.list_calls.lock().unwrap() += 1;
                            let agents = fake.list.lock().unwrap().clone();
                            let delay = *fake.list_delay.lock().unwrap();
                            tokio::time::sleep(Duration::from_millis(delay)).await;
                            let list = json!({ "type": "agent_list", "agents": agents });
                            wr.write_all(reply(list).as_bytes()).await.unwrap();
                        }
                        "pane.process_info" => {
                            let pane = req["params"]["pane_id"].as_str().unwrap_or_default();
                            let pid = fake.shell_pids.lock().unwrap().get(pane).copied();
                            let delay = *fake.delay.lock().unwrap();
                            tokio::time::sleep(Duration::from_millis(delay)).await;
                            wr.write_all(
                                reply(json!({ "type": "pane_process_info",
                                        "process_info": { "shell_pid": pid } }))
                                .as_bytes(),
                            )
                            .await
                            .unwrap();
                        }
                        "pane.close" => {
                            let pane = req["params"]["pane_id"].as_str().unwrap_or_default();
                            fake.closed.lock().unwrap().push(pane.into());
                            wr.write_all(reply(json!({ "type": "ok" })).as_bytes())
                                .await
                                .unwrap();
                        }
                        "worktree.list" => {
                            let wts = fake.worktrees.lock().unwrap().clone();
                            wr.write_all(
                                reply(json!({ "type": "worktree_list", "worktrees": wts }))
                                    .as_bytes(),
                            )
                            .await
                            .unwrap();
                        }
                        m => panic!("unexpected herdr call {m}"),
                    }
                });
            }
        }
    }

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
        let mut msg = tell(kind).into_event();
        msg.ts -= chrono::Duration::hours(age_h);
        host.replica.lock().unwrap().append(&msg).unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        (host, fake, epoch)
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
        (screen, echo): (&str, bool),
        config_dir: Option<PathBuf>,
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
            mux: crate::mux::Mux::herdr(sock),
            replica: dir.join("replica.db"),
            data_dir: dir.to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir,
            locks: Vec::new(),
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
        };
        let client = Client::new("http://127.0.0.1:1", "t".into(), dir.join("spool.jsonl"));
        let host = Arc::new(Host::new(
            cfg,
            client,
            Store::open(&dir.join("replica.db")).unwrap(),
        ));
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

    pub(super) const DIALOG: &str = "Bash command\n  rm -rf build\n\nDo you want to proceed?\n❯ 1. Yes\n  2. No, and tell Claude what to do differently\n\nEsc to cancel";

    #[test]
    fn dialog_open_sees_a_permission_menu_and_not_prose() {
        assert!(crate::stuck::dialog_open(DIALOG));
        assert!(crate::stuck::dialog_open("Which?\n❯ 1. A\n  2. B"));
        assert!(!crate::stuck::dialog_open(
            "⏺ I will ask: Do you want to proceed? later\n\n────────────\n❯ \n────────────"
        ));
        // A turn that ends on its own question, indented as a message's later lines are.
        assert!(!crate::stuck::dialog_open(
            "⏺ Done, PR #12 is up.\n\n  Do you want to merge it now, or wait for review?\n\n────────────\n❯ \n────────────\n  ? for shortcuts"
        ));
        assert!(crate::stuck::dialog_open(
            "│ Do you want to proceed?\n│ ❯ 1. Yes\n│   2. No\n│ Esc to cancel"
        ));
        // An agent's own numbered list, then its question.
        assert!(!crate::stuck::dialog_open(
            "⏺ Two ways on:\n\n  1. Merge now.\n  2. Wait for review.\n\n  Do you want to merge it now?\n\n────────────\n❯ \n────────────\n  ? for shortcuts"
        ));
        assert!(!crate::stuck::dialog_open("────────────\n❯ \n────────────"));
        // A past human prompt that starts with a number, the input line below it.
        assert!(!crate::stuck::dialog_open(
            "❯ 0.9.5 broke the ring, look\n\n⏺ Looking.\n\n────────────\n❯ \n────────────\n  ? for shortcuts"
        ));
        assert!(!crate::stuck::dialog_open(
            "› 1. Fix the ring\n\n• Fixing.\n\n› Ask Codex to do anything\n\n  gpt medium · Ready"
        ));
        // The footer alone, its cursor's option out of the tail.
        assert!(crate::stuck::dialog_open(&format!(
            "❯ 1. main{}\n\nEnter to select · ↑/↓ to navigate · Esc to cancel",
            "\n    preview".repeat(30)
        )));
        // Fixtures from rotate.rs (`/exit`), spawn.rs (claude's select, codex's switch picker and
        // hooks dialog).
        for screen in [
            "  Background work is running\n  ❯ 1. Exit and stop tasks\n    2. Move to background and exit\n    3. Stay\n  Enter to confirm · Esc to cancel\n",
            " Do you want to proceed?\n ❯ 1. Yes, and don't ask again\n   2. No, tell Claude what to do\n enter to confirm · esc to cancel\n",
            "\n  Approaching rate limits\n  Switch to gpt-5.4-mini for lower credit usage?\n\n› 1. Switch to gpt-5.4-mini   Uses fewer credits for upcoming turns\n  2. Keep current model\n\n  Press enter to confirm or esc to go back\n",
            "  Hooks need review\n\n  1 hook is new or changed.\n\n› 1. Review hooks\n  2. Trust all and continue\n\n  enter confirm · esc skip\n",
        ] {
            assert!(crate::stuck::dialog_open(screen), "{screen}");
        }
        // A tall question with the cursor moved to option 2 and option 1 out of the tail: the
        // cursor alone, and the footer alone, each show it.
        let tall = format!(
            "  1. main{}\n❯ 2. dev\n  3. Type something.",
            "\n    preview".repeat(30)
        );
        assert!(crate::stuck::dialog_open(&tall));
        assert!(crate::stuck::dialog_open(&format!(
            "{tall}\n\nEnter to select · ↑/↓ to navigate · Esc to cancel"
        )));
        let old = format!("{DIALOG}{}", "\nfiller".repeat(40));
        assert!(
            !crate::stuck::dialog_open(&old),
            "a dialog scrolled far up is history"
        );
    }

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
            crate::stuck::retry_in(detail).map(|d| d.num_minutes() / 10),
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
        let mut s = host.view().unwrap().state.clone();
        let ago = |m| chrono::Utc::now() - chrono::Duration::minutes(m);
        s.agents.get_mut("agent:h/s/a").unwrap().worked = Some(ago(20));
        s.episodes.insert(
            "agent:h/s/a".into(),
            crate::state::signalled(
                "rate_limit",
                Some("rate limit resets in 10 minutes"),
                "devin",
                ago(11),
            )
            .unwrap(),
        );
        host.program_screens(&s).await;
        let v = host.view().unwrap();
        assert_eq!(v.state.agents["agent:h/s/a"].state, AgentState::Idle);
        assert_eq!(
            types(&host).iter().filter(|t| *t == "agent.signal").count(),
            0 // the recorded one stands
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
                <crate::Cli as clap::Parser>::try_parse_from(argv).is_ok(),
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
    pub(super) fn repo_tree(root: &Path, name: &str) -> (PathBuf, PathBuf) {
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
        (co, wt)
    }

    /// The nudges one host wrote, as `rotate_once` writes them.
    fn rotate_nudges(host: &Host) -> Vec<MsgSent> {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == crate::rotate::NUDGE_KIND => Some(m),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_coordinator_over_the_threshold_is_nudged_once_per_session() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(
            cfgdir.join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 150000\n",
        )
        .unwrap();
        let (host, _fake, _) =
            fake_host_cfg(dir.path(), "working", "claude", ("> ", true), Some(cfgdir)).await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": "sess-1",
                "context_window": { "current_usage": { "cache_read_input_tokens": 149000 } }
            }),
        );
        let mut warned = false;
        host.rotate_once(&mut warned).await;
        assert!(rotate_nudges(&host).is_empty(), "under the threshold");
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": "sess-1",
                "context_window": { "current_usage": { "cache_read_input_tokens": 151000 } }
            }),
        );
        host.rotate_once(&mut warned).await;
        let nudges = rotate_nudges(&host);
        assert_eq!(nudges.len(), 1, "{nudges:?}");
        assert_eq!(nudges[0].to, root);
        host.rotate_once(&mut warned).await;
        assert_eq!(
            rotate_nudges(&host).len(),
            1,
            "the same session is not nudged twice"
        );
        // The rotation: the old session leaves the pane, the fresh one comes up under the name.
        let by_host = |body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                body,
            )
            .into_event()
        };
        for e in [
            by_host(Known::AgentDown(crate::event::AgentDown {
                agent: root.into(),
                reason: Some("agent left the pane".into()),
                session: None,
            })),
            by_host(Known::AgentUp(crate::event::AgentUp {
                agent: root.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Working,
                pane: Some("w:1".into()),
            })),
            coordinator_role(root).into_event(),
        ] {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": "sess-2",
                "context_window": { "current_usage": { "cache_read_input_tokens": 152000 } }
            }),
        );
        host.rotate_once(&mut warned).await;
        assert_eq!(
            rotate_nudges(&host).len(),
            2,
            "the rotated session may trigger anew"
        );
    }

    /// #414: a session that rotated on its own, never nudged, leaves its snapshot over the
    /// threshold behind; the host must not nudge the fresh session from it.
    #[tokio::test]
    async fn a_rotated_session_is_never_nudged_from_its_leftover_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(
            cfgdir.join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 150000\n",
        )
        .unwrap();
        let (host, _fake, _) =
            fake_host_cfg(dir.path(), "working", "claude", ("> ", true), Some(cfgdir)).await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let at = |session: &str, pct: f64| {
            crate::rotate::store_context(
                dir.path(),
                root,
                &json!({
                    "session_id": session,
                    "context_window": { "current_usage": { "cache_read_input_tokens": (pct * 2000.0) as u64 } }
                }),
            )
        };
        at("sess-old", 85.0);
        crate::rotate::retire_session(dir.path(), root);
        let mut warned = false;
        host.rotate_once(&mut warned).await;
        assert!(
            rotate_nudges(&host).is_empty(),
            "the rotated session's snapshot"
        );
        at("sess-new", 76.0);
        host.rotate_once(&mut warned).await;
        assert_eq!(
            rotate_nudges(&host).len(),
            1,
            "the fresh session may trigger"
        );
    }

    /// A nudge belongs to the incarnation it named. When a fresh coordinator is already up,
    /// the host moves the stale local nudge through `NewIncarnation` before it ever acts on it.
    #[tokio::test]
    async fn a_new_incarnation_resets_a_stale_rotation_nudge() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Nudge {
                session: "the-old-incarnation".into(),
                at: Utc::now(),
                why: "context".into(),
            },
        )
        .await
        .unwrap();
        host.rotate_once(&mut false).await;
        assert_eq!(
            crate::rotate::read_rotation(&cfgdir).await.unwrap(),
            crate::rotate::Rotation::Idle { last_attempt: 0 }
        );
    }

    /// The rotation file is machine-local. A coordinator now up on another host is not the new
    /// incarnation of this machine's nudge or swap, however new its fleet session is.
    #[tokio::test]
    async fn a_remote_coordinator_never_completes_this_machines_rotation_file() {
        for rotating in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let cfgdir = dir.path().join("cfg");
            std::fs::create_dir_all(&cfgdir).unwrap();
            std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
            let (host, _fake, _) = fake_host_cfg(
                dir.path(),
                "working",
                "claude",
                ("> ", true),
                Some(cfgdir.clone()),
            )
            .await;
            let remote = "agent:remote/s/coordinator";
            host.replica
                .lock()
                .unwrap()
                .append(
                    &Envelope::new(
                        Actor {
                            kind: ActorKind::Host,
                            id: "host:remote".into(),
                        },
                        "p",
                        Known::AgentUp(crate::event::AgentUp {
                            agent: remote.into(),
                            host: "remote".into(),
                            kind: Some("claude".into()),
                            state: crate::event::AgentState::Idle,
                            pane: Some("w:1".into()),
                        }),
                    )
                    .into_event(),
                )
                .unwrap();
            host.replica
                .lock()
                .unwrap()
                .append(&coordinator_role(remote).into_event())
                .unwrap();
            let old = "the-old-local-incarnation";
            if rotating {
                let pid = std::process::id();
                crate::rotate::update_rotation(
                    &cfgdir,
                    &crate::rotate::RotationEvent::Start {
                        session: old.into(),
                        attempt: 1,
                        agent: "agent:h/s/a".into(),
                        pid,
                        pid_started: crate::rotate::process_started(pid),
                        started: Utc::now(),
                        handover: "handover".into(),
                        pane: "w:1".into(),
                    },
                )
                .await
                .unwrap();
                for step in [
                    crate::rotate::Step::ExitSent {
                        dialog_answered: false,
                    },
                    crate::rotate::Step::OldGone,
                ] {
                    crate::rotate::update_rotation(
                        &cfgdir,
                        &crate::rotate::RotationEvent::Step {
                            attempt: 1,
                            session: old.into(),
                            step,
                        },
                    )
                    .await
                    .unwrap();
                }
            } else {
                crate::rotate::update_rotation(
                    &cfgdir,
                    &crate::rotate::RotationEvent::Nudge {
                        session: old.into(),
                        at: Utc::now(),
                        why: "context".into(),
                    },
                )
                .await
                .unwrap();
            }
            host.rotate_once(&mut false).await;
            let file = crate::rotate::read_rotation(&cfgdir).await.unwrap();
            assert!(
                matches!(
                    file,
                    crate::rotate::Rotation::Nudged { .. } if !rotating
                ) || matches!(
                    file,
                    crate::rotate::Rotation::Rotating { .. } if rotating
                ),
                "the remote incarnation changed the local file: {file:?}"
            );
        }
    }

    /// The host's `agent.down` of `agent`'s session `session`: the old incarnation left.
    fn down_of(agent: &str, session: &str) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentDown(crate::event::AgentDown {
                agent: agent.into(),
                reason: Some("agent left the pane".into()),
                session: Some(session.into()),
            }),
        )
    }

    /// The recovery that proves a dead finish child did its work: a fresh local incarnation
    /// after `OldGone` completes the attempt instead of publishing a false failure.
    #[tokio::test]
    async fn a_local_new_incarnation_completes_a_dead_childs_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let old_session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: old_session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: 4242,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        for step in [
            crate::rotate::Step::ExitSent {
                dialog_answered: false,
            },
            crate::rotate::Step::OldGone,
        ] {
            crate::rotate::update_rotation(
                &cfgdir,
                &crate::rotate::RotationEvent::Step {
                    attempt: 1,
                    session: old_session.clone(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        let up = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: root.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: crate::event::AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        )
        .into_event();
        let new_session = up.id.clone();
        // No `agent.down` of the old session first: a lost down must not wedge the rotation.
        host.replica.lock().unwrap().append(&up).unwrap();
        std::fs::write(crate::rotate::rotating_path(&cfgdir), "handover").unwrap();
        host.rotate_once(&mut false).await;
        assert!(
            matches!(
                crate::rotate::read_rotation(&cfgdir).await.unwrap(),
                crate::rotate::Rotation::Done {
                    attempt: 1,
                    new_session: Some(got),
                    ..
                } if got == new_session
            ),
            "the local incarnation completes the rotation"
        );
        assert!(
            !crate::rotate::rotating_path(&cfgdir).exists()
                && cfgdir.join("coordinator-handover.md.used").exists(),
            "the dead child's handover is marked used"
        );
        assert!(
            !host
                .replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::RotateFailed(_)))),
            "no false rotate.failed"
        );
    }

    /// `OldGone` is proof the agent now in the pane is not the session being rotated away. A
    /// dead child whose replacement herdr already sees is a success even before that agent's
    /// `agent.up` has folded into the fleet replica.
    #[tokio::test]
    async fn a_dead_childs_agent_in_the_pane_completes_without_waiting_for_fleet_up() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let old_session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: old_session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: 4242,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        for step in [
            crate::rotate::Step::ExitSent {
                dialog_answered: false,
            },
            crate::rotate::Step::OldGone,
        ] {
            crate::rotate::update_rotation(
                &cfgdir,
                &crate::rotate::RotationEvent::Step {
                    attempt: 1,
                    session: old_session.clone(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        std::fs::write(crate::rotate::rotating_path(&cfgdir), "handover").unwrap();
        host.rotate_once(&mut false).await;
        assert!(
            matches!(
                crate::rotate::read_rotation(&cfgdir).await.unwrap(),
                crate::rotate::Rotation::Done {
                    attempt: 1,
                    new_session: None,
                    ..
                }
            ),
            "herdr's agent in the pane is the success proof"
        );
        assert!(
            !crate::rotate::rotating_path(&cfgdir).exists()
                && cfgdir.join("coordinator-handover.md.used").exists(),
            "the dead child's handover is marked used"
        );
        assert!(
            !host
                .replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::RotateFailed(_)))),
            "no false rotate.failed"
        );
    }

    /// A dead finish child is not a silent lock: the host fails the attempt through the file,
    /// puts the session-and-attempt failure on the fleet record, and tells the coordinator.
    #[tokio::test]
    async fn a_dead_finish_child_is_recovered_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: 4242,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: root.into(),
                    },
                    "p",
                    Known::RotateStarted(crate::event::RotateStarted {
                        agent: root.into(),
                        session: session.clone(),
                        attempt: 1,
                    }),
                )
                .into_event(),
            )
            .unwrap();
        host.rotate_once(&mut false).await;
        assert!(matches!(
            crate::rotate::read_rotation(&cfgdir).await.unwrap(),
            crate::rotate::Rotation::Failed { attempt: 1, .. }
        ));
        let events = host.replica.lock().unwrap().all().unwrap();
        let failed = events.iter().find_map(|e| match &e.body {
            Body::Known(Known::RotateFailed(f)) => Some(f),
            _ => None,
        });
        let failed = failed.expect("rotate.failed is on the record");
        assert_eq!(failed.agent, root);
        assert_eq!(failed.session.as_deref(), Some(session.as_str()));
        assert_eq!(failed.attempt, Some(1));
        assert_eq!(failed.at_shell, Some(false));
        assert!(
            events.iter().any(|e| matches!(
                &e.body,
                Body::Known(Known::MsgSent(m))
                    if m.kind == "BLOCKED" && m.text.contains("attempt 1") && m.to == COORDINATOR
            )),
            "the coordinator is told"
        );
        assert!(
            matches!(
                crate::state::State::fold(&events).rotations[root],
                crate::state::Rotation::Failed { attempt: 1, .. }
            ),
            "the host-written failure folds"
        );
    }

    /// The file failed an attempt whose `rotate.failed` never reached the record (refused,
    /// lost, or a crash between the write and the report): the record still says `Rotating`
    /// and would drop every later rotation fact. The host says the failure again, once.
    #[tokio::test]
    async fn a_failure_the_record_never_heard_is_published_again_once() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: std::process::id(),
                pid_started: crate::rotate::process_started(std::process::id()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        crate::rotate::fail_rotation(
            &cfgdir,
            1,
            &session,
            "the prompt did not write".into(),
            false,
        )
        .await
        .unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: root.into(),
                    },
                    "p",
                    Known::RotateStarted(crate::event::RotateStarted {
                        agent: root.into(),
                        session: session.clone(),
                        attempt: 1,
                    }),
                )
                .into_event(),
            )
            .unwrap();
        let failures = |host: &Host| {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::RotateFailed(_))))
                .count()
        };
        host.rotate_once(&mut false).await;
        assert_eq!(failures(&host), 1, "the lost failure is published again");
        let events = host.replica.lock().unwrap().all().unwrap();
        assert!(
            matches!(
                crate::state::State::fold(&events).rotations[root],
                crate::state::Rotation::Failed { attempt: 1, .. }
            ),
            "the record now knows the failure"
        );
        host.rotate_once(&mut false).await;
        assert_eq!(
            failures(&host),
            1,
            "once the record knows, it is not said again"
        );
        let tells = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter(|e| {
                matches!(&e.body, Body::Known(Known::MsgSent(m))
                if m.kind == "BLOCKED" && m.reference == "coordinator-rotate")
            })
            .count();
        assert_eq!(
            tells, 1,
            "the coordinator is told once with the republished failure"
        );
    }

    /// The swap's step is the witness of how far a dead finish child got. Past the old
    /// session's exit with the pane unreadable, the new session may be starting in it:
    /// the host waits for the new incarnation instead of punishing a success. At a proved
    /// shell the seat is empty and the failure is real.
    #[tokio::test]
    async fn a_dead_finish_past_the_exit_is_failed_only_at_a_shell() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        *fake.blind.lock().unwrap() = true;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: 4242,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        for step in [
            crate::rotate::Step::ExitSent {
                dialog_answered: false,
            },
            crate::rotate::Step::OldGone,
            crate::rotate::Step::Starting { tries: 1 },
        ] {
            crate::rotate::update_rotation(
                &cfgdir,
                &crate::rotate::RotationEvent::Step {
                    attempt: 1,
                    session: session.clone(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        host.rotate_once(&mut false).await;
        assert!(
            matches!(
                crate::rotate::read_rotation(&cfgdir).await.unwrap(),
                crate::rotate::Rotation::Rotating { attempt: 1, .. }
            ),
            "the pane is busy past the exit: the new session may be starting, no failure yet"
        );
        assert!(
            !host
                .replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::RotateFailed(_)))),
            "no rotate.failed for a rotation that may have succeeded"
        );
        *fake.left.lock().unwrap() = true;
        *fake.blind.lock().unwrap() = false;
        host.rotate_once(&mut false).await;
        assert!(
            matches!(
                crate::rotate::read_rotation(&cfgdir).await.unwrap(),
                crate::rotate::Rotation::Failed { attempt: 1, .. }
            ),
            "at a proved shell the seat is empty: the failure is real"
        );
        assert!(
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(
                    &e.body,
                    Body::Known(Known::MsgSent(m))
                        if m.kind == "BLOCKED"
                            && m.to == COORDINATOR
                            && m.text.contains("agent-fleet coordinator claude --pane w:1")
                )),
            "the coordinator copy carries the start command and waits for the next holder"
        );
    }

    /// A dead finish child past the exit with an unreadable pane gets a bounded grace for
    /// the new incarnation to appear. Past it the silence is a failed rotation recovery,
    /// not a wedge.
    #[tokio::test]
    async fn a_dead_finish_unreadable_past_the_exit_is_failed_after_the_incarnation_grace() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        *fake.blind.lock().unwrap() = true;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: 4242,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        for step in [
            crate::rotate::Step::ExitSent {
                dialog_answered: false,
            },
            crate::rotate::Step::OldGone,
            crate::rotate::Step::Starting { tries: 1 },
        ] {
            crate::rotate::update_rotation(
                &cfgdir,
                &crate::rotate::RotationEvent::Step {
                    attempt: 1,
                    session: session.clone(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(crate::rotate::rotation_path(&cfgdir))
            .unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(
            std::time::SystemTime::now()
                - crate::rotate::INCARNATION_GRACE
                - Duration::from_secs(1),
        ))
        .unwrap();
        host.rotate_once(&mut false).await;
        assert!(
            matches!(
                crate::rotate::read_rotation(&cfgdir).await.unwrap(),
                crate::rotate::Rotation::Failed { attempt: 1, .. }
            ),
            "past the grace a dead child is recovered even though the pane is unreadable"
        );
        assert!(
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::RotateFailed(_)))),
            "the recovery is on the fleet record"
        );
    }

    /// Recovery reports the agent whose attempt died, not whoever holds the coordinator role
    /// when the host notices. Even a role move in between does not lose the failure's fold:
    /// the already accepted start is the proof that attempt was the coordinator's.
    #[tokio::test]
    async fn a_dead_finish_is_reported_for_the_rotating_agent_after_a_role_move() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        let other = "agent:h/s/other";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: 4242,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: root.into(),
                    },
                    "p",
                    Known::RotateStarted(crate::event::RotateStarted {
                        agent: root.into(),
                        session: session.clone(),
                        attempt: 1,
                    }),
                )
                .into_event(),
            )
            .unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(other).into_event())
            .unwrap();
        host.rotate_once(&mut false).await;
        let events = host.replica.lock().unwrap().all().unwrap();
        let failed = events.iter().find_map(|e| match &e.body {
            Body::Known(Known::RotateFailed(f)) => Some(f),
            _ => None,
        });
        let failed = failed.expect("rotate.failed is on the record");
        assert_eq!(
            failed.agent, root,
            "the attempt's agent, not the new holder"
        );
        assert!(
            matches!(
                crate::state::State::fold(&events).rotations[root],
                crate::state::Rotation::Failed { attempt: 1, .. }
            ),
            "the correct attribution also folds after the role move"
        );
    }

    /// The rotation file is the nudge authority: a nudge already recorded there holds even
    /// before its fleet event has folded, and a failure recorded there holds the retry until a
    /// compaction even when the fleet projection has not seen the failure.
    #[tokio::test]
    async fn the_rotation_file_not_its_fleet_projection_gates_a_nudge() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(
            cfgdir.join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 150000\n",
        )
        .unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": session.clone(),
                "context_window": { "current_usage": { "cache_read_input_tokens": 190000 } }
            }),
        );
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Nudge {
                session: session.clone(),
                at: Utc::now(),
                why: "context".into(),
            },
        )
        .await
        .unwrap();
        host.rotate_once(&mut false).await;
        assert!(
            rotate_nudges(&host).is_empty(),
            "the file's nudged state holds even without a folded rotate.nudged"
        );

        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: 1,
                pid_started: None,
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Fail {
                attempt: 1,
                session: session.clone(),
                reason: "the old session stayed".into(),
                at_shell: false,
                at: Utc::now() - chrono::Duration::minutes(1),
            },
        )
        .await
        .unwrap();
        crate::rotate::retire_session(dir.path(), root);
        host.rotate_once(&mut false).await;
        assert!(
            rotate_nudges(&host).is_empty(),
            "the file's failed state holds the same session back until a compaction or 6 h"
        );
        host.replica
            .lock()
            .unwrap()
            .append(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: root.into(),
                    },
                    "p",
                    Known::AgentSignal(AgentSignal {
                        agent: root.into(),
                        program: "claude".into(),
                        signal: "compacting".into(),
                        detail: None,
                    }),
                )
                .into_event(),
            )
            .unwrap();
        host.rotate_once(&mut false).await;
        assert_eq!(
            rotate_nudges(&host).len(),
            1,
            "a compaction after the failure re-arms the same session even without a folded rotate.failed"
        );
    }

    /// #458: a rotation in flight is never nudged again.
    #[tokio::test]
    async fn no_rotation_nudge_while_a_rotation_is_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(
            cfgdir.join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 150000\n",
        )
        .unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": session,
                "context_window": { "current_usage": { "cache_read_input_tokens": 190000 } }
            }),
        );
        let pid = std::process::id();
        let start = crate::rotate::RotationEvent::Start {
            session: session.clone(),
            attempt: 1,
            agent: root.into(),
            pid,
            pid_started: crate::rotate::process_started(pid),
            started: Utc::now(),
            handover: "handover".into(),
            pane: "w:1".into(),
        };
        crate::rotate::update_rotation(&cfgdir, &start)
            .await
            .unwrap();
        host.rotate_once(&mut false).await;
        assert!(rotate_nudges(&host).is_empty(), "a rotation is in flight");
        for step in [
            crate::rotate::Step::ExitSent {
                dialog_answered: false,
            },
            crate::rotate::Step::OldGone,
        ] {
            crate::rotate::update_rotation(
                &cfgdir,
                &crate::rotate::RotationEvent::Step {
                    attempt: 1,
                    session: session.clone(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Finish {
                attempt: 1,
                session: session.clone(),
                new_session: Some("sess-2".into()),
            },
        )
        .await
        .unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(&down_of(root, &session).into_event())
            .unwrap();
        host.agent_up(
            "w:1",
            &json!({ "name": "a", "agent": "claude", "agent_status": "working" }),
        )
        .await;
        let fresh = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": fresh,
                "context_window": { "current_usage": { "cache_read_input_tokens": 190000 } }
            }),
        );
        host.rotate_once(&mut false).await;
        assert_eq!(
            rotate_nudges(&host).len(),
            1,
            "the fresh session may be due on its own context"
        );
    }

    #[tokio::test]
    async fn no_rotation_nudge_without_the_fleet_toml_switch() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) =
            fake_host_cfg(dir.path(), "working", "claude", ("> ", true), Some(cfgdir)).await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": "sess-1",
                "context_window": { "current_usage": { "cache_read_input_tokens": 190000 } }
            }),
        );
        host.rotate_once(&mut false).await;
        assert!(
            rotate_nudges(&host).is_empty(),
            "off unless fleet.toml sets it"
        );
    }

    /// A hub that is down (503) until `verdict` is set, then refuses every event with a 409.
    async fn refusing_hub(verdict: Arc<std::sync::atomic::AtomicBool>) -> String {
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
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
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
        }));
        let landed = echoed.id.clone();
        assert!(host.publish(echoed.clone()).await);
        host.ingest(&[echoed.into_event()], None).unwrap();

        verdict.store(true, Ordering::Relaxed);
        // Another process on the machine drains the shared spool.
        let other = Client::new(&base, "t".into(), spool);
        assert_eq!(other.flush_spool().await.unwrap().rejected, 2);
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

    #[test]
    fn the_host_reads_each_profiles_claude_account() {
        let dir = tempfile::tempdir().unwrap();
        let machine = dir.path().join("machine");
        std::fs::create_dir(&machine).unwrap();
        std::fs::write(
            machine.join("fleet.toml"),
            r#"session = "s"
brief = "b.md"
[profiles.work]
kind = "claude"
env = { CLAUDE_CONFIG_DIR = "~/.claude-work" }
[profiles.elsewhere]
kind = "claude"
env = { CLAUDE_CONFIG_DIR = "~/.claude-elsewhere" }
host = "other"
[[rules]]
profile = "work"
"#,
        )
        .unwrap();
        let checkout = dir.path().join("co");
        std::fs::create_dir(&checkout).unwrap();
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: [("o/r".to_string(), checkout)].into_iter().collect(),
            config_dir: Some(machine),
            locks: Vec::new(),
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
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
        let (accounts, complete) = host.claude_account_sources();
        assert!(complete);
        assert_eq!(
            accounts
                .iter()
                .map(|(kind, _)| kind.as_str())
                .collect::<Vec<_>>(),
            ["claude@~/.claude-elsewhere", "claude@~/.claude-work"],
            "an explicit --host can start even a pinned profile here"
        );
        assert!(
            accounts
                .iter()
                .all(|(_, dir)| dir.starts_with(directories::BaseDirs::new().unwrap().home_dir())),
            "{accounts:?}"
        );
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
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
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
    /// `VIEW_EVENTS_MAX` of them: the replica grows, this does not (#228).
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
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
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
        for n in 0..VIEW_EVENTS_MAX + 16 {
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
                    claude_untrusted: None,
                    stats: None,
                    commit: None,
                    behind_since: None,
                    renames: None,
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
                }),
            )
            .into_event();
            tell_ids.push(tell.id.clone());
            host.replica.lock().unwrap().append(&tell).unwrap();
        }
        let v = host.view().unwrap();
        assert_eq!(
            v.events.len(),
            VIEW_EVENTS_MAX,
            "capped, however the log grows"
        );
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
                    what: format!("b{n}"),
                    owner: None,
                    unblocks_when: None,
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
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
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
                    what: format!("b{n}"),
                    owner: None,
                    unblocks_when: None,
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
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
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
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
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
                    task: None,
                    what: "sim lock".into(),
                    owner: None,
                    unblocks_when: None,
                    pid,
                    started: pid.map(|_| t0),
                    by: by.into(),
                    since: t0,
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
}
