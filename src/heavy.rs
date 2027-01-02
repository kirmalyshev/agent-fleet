//! The machine-wide heavy-job queue (`agent-fleet run --heavy`): one directory per machine,
//! shared by every fleet instance on it, so the jobs it admits fit the machine's load and not
//! one fleet's. The directory is a lock dir in the format PROTOCOL's "Resources" reads — a
//! waiter queues in `heavy.waiting/<unix>.<pid>`, an admitted job is a mark in
//! `heavy/running/<pid>` under the held `heavy/` lock, whose `owner` names the oldest running
//! job — so a host watching `--lock heavy=<dir>` reports the queue with no wire change.
//!
//! Admission is local, never through the hub: each waiter re-runs the same rule under a flock
//! on `heavy.flock`. The waiter whose turn it is goes by the one order (`priority`, `next`): a
//! merge gate, then what waited long, reviewers and the order of goals, and with no ranks on disk
//! the oldest first, but for the merge gate. No job is admitted while the machine is
//! under the memory floor (little memory available, or swap nearly full), except one: a waiter
//! of 15 minutes goes while no heavy job runs. A job beyond the first also needs the 1-minute
//! load per core under `[heavy] max_load_per_core` (the merge gate: `GATE_OVER_LOAD` more) and the last admission 3 s old. A job
//! admitted less than 60 s ago counts as 3 more load and 4 GB less memory meanwhile. A dead ticket — its pid gone, or its recorded start no longer matching — is
//! pruned by whichever process next takes the lock.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

use crate::event::{HeavyJob, HeavyQueue};
use crate::priority::{self, Class, Rank, Ranks};
use crate::short_cmd::ShortCmd;

/// The resource name the queue reports as, on disk and on the wire.
pub const HEAVY: &str = "heavy";
/// The env var an admitted job's processes carry: its running mark's token (`inside`).
pub const ENV: &str = "AGENT_FLEET_HEAVY";
/// How often a waiter re-runs the admission rule.
const POLL: std::time::Duration = std::time::Duration::from_secs(5);
/// The wait between two things that are no queue jobs (`settle_secs`), so the load has had a
/// minute to show the last.
const ADMIT_EVERY_S: i64 = 60;
/// The same with at least half of the memory available (#2224).
const ADMIT_EVERY_ROOMY_S: i64 = 20;
/// The least between two admissions of the queue: two never read the same instant (#2224).
const QUEUE_GAP_S: i64 = 3;
/// How long a job admitted has not shown in the machine's load and memory, and what it counts
/// as meanwhile (#2224).
const FRESH_S: i64 = 60;
const FRESH_LOAD: f64 = 3.0;
const FRESH_BYTES: u64 = 5 << 30;
/// What a host's build needs on top of the memory floor before it starts (#2224).
const BUILD_BYTES: u64 = 5 << 30;
/// How long the oldest waiter, with room for it, leaves its turn to the one picked ahead of it.
const PASSED_OVER_S: i64 = 60;
/// How far over `max_load_per_core` the merge gate still starts, in load per core: it holds up
/// every merge behind it (#2224). The memory floor, the gap and one gate at a time stay.
const GATE_OVER_LOAD: f64 = 1.0;
/// Under this load per core a host's build long due starts beside one running job (#2374).
const BESIDE_LOAD: f64 = 1.0;
/// A waiter this old goes under the memory floor while no heavy job runs, so a machine that
/// stays short of memory still works through its queue.
const RELEASE_AFTER_S: i64 = 15 * 60;
/// Swap this full counts as under the memory floor, while little memory is available: old, idle
/// pages stay in swap long after the memory came free again (#2037).
const SWAP_FULL: f64 = 0.9;
/// Available memory under this part of the total is little enough for full swap to count.
const SWAP_MATTERS_UNDER: u64 = 4;
/// How long the ticket of a waiter that was stopped keeps its place: an agent's program cuts a
/// foreground command off after some minutes, and its next try is the same command (#2224).
const PLACE_KEPT_S: i64 = 5 * 60;
/// The same for a host's build: its next try waits for a merge under way, a gate's hour at most.
const BUILD_PLACE_KEPT_S: i64 = 60 * 60;
/// The ticket scope (the command line) is cut to this many chars.
const SCOPE_MAX: usize = 200;

/// The rule `admit` runs: the `[heavy]` ceiling plus the memory floor — the same floor the
/// machine report's `Limits::default` measures a host by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rule {
    pub max_load_per_core: f64,
    /// Bytes the machine must still have available for a job to be admitted.
    pub min_memory_free: u64,
    /// On battery under this charge, in percent, no job is admitted at all (#2472).
    pub min_battery: u8,
    /// `[heavy] update_last`: a host's self-update waits behind every job (`builds_last`).
    pub update_last: bool,
}

impl Rule {
    /// Whether a self-update's build goes only when no other job runs or waits, and gives way
    /// when memory runs short: a machine of one job at a time, or one that says so.
    pub(crate) fn builds_last(&self) -> bool {
        self.update_last || self.max_load_per_core == 0.0
    }

    /// The memory a build needs before it starts: the floor and `BUILD_BYTES`, or half of the
    /// machine where that is less, so a small machine is not shut out for good.
    pub(crate) fn build_needs(&self, m: &Measure) -> u64 {
        let want = self.min_memory_free.saturating_add(BUILD_BYTES);
        match m.memory_total / 2 {
            0 => want,
            half => want.min(half),
        }
    }

    /// Whether there is memory enough to start a build; what cannot be read holds none back.
    pub(crate) fn build_fits(&self, m: &Measure) -> bool {
        m.memory_free.is_none_or(|f| f >= self.build_needs(m))
    }
}

/// What one admission check measures of the machine: `measure` in production, a stub in tests.
#[derive(Debug, Clone, Copy)]
pub struct Measure {
    /// Online cores; 0 where the machine cannot say (`load_per_core` then reads as full).
    pub cores: u32,
    /// The 1-minute load average divided by online cores.
    pub load_per_core: f64,
    /// Bytes the machine still has available. `None` — the platform cannot say — never reads
    /// as critical.
    pub memory_free: Option<u64>,
    /// 0 where the machine cannot say: full swap then counts by itself.
    pub memory_total: u64,
    pub swap_used: u64,
    /// 0 where the machine has no swap, or cannot say.
    pub swap_total: u64,
    /// The platform's answer: `full_swap_is_a_shortage`.
    pub swap_counts: bool,
    /// The platform's answer: `memory_pressed`.
    pub pressed: bool,
    /// The charge in percent while the machine runs on its battery; `None` on AC, or where the
    /// platform cannot say.
    pub on_battery: Option<u8>,
}

impl Measure {
    /// Whether memory is short, by the rule no job is admitted under. The HIGH LOAD warning
    /// asks it too (`load_watch`).
    pub(crate) fn under_floor(&self, rule: &Rule) -> bool {
        let swap_full = self.swap_counts
            && self.swap_total > 0
            && self.swap_used as f64 >= SWAP_FULL * self.swap_total as f64;
        let little = self.memory_total == 0
            || self
                .memory_free
                .is_none_or(|f| f < self.memory_total / SWAP_MATTERS_UNDER);
        self.pressed
            || self.memory_free.is_some_and(|f| f < rule.min_memory_free)
            || (swap_full && little)
    }

    /// The charge, when it holds every job.
    fn battery_low(&self, rule: &Rule) -> Option<u8> {
        self.on_battery.filter(|&c| c < rule.min_battery)
    }

    /// Whether at least half of the memory is available.
    pub(crate) fn roomy(&self) -> bool {
        self.memory_total > 0 && self.memory_free.is_some_and(|f| f >= self.memory_total / 2)
    }

    fn gap(&self) -> i64 {
        if self.roomy() {
            ADMIT_EVERY_ROOMY_S
        } else {
            ADMIT_EVERY_S
        }
    }

    /// The machine as it will read once `fresh` jobs just admitted have shown themselves.
    fn with(&self, fresh: u32) -> Self {
        self.plus(fresh, FRESH_LOAD, FRESH_BYTES)
    }

    /// The machine with `n` more things on it, of `load` and `bytes` each.
    pub(crate) fn plus(&self, n: u32, load: f64, bytes: u64) -> Self {
        Self {
            load_per_core: self.load_per_core + f64::from(n) * load / f64::from(self.cores.max(1)),
            memory_free: self
                .memory_free
                .map(|f| f.saturating_sub(u64::from(n) * bytes)),
            ..*self
        }
    }

    /// Why a waiter that was not admitted waits, for its own stderr.
    fn why(&self, rule: &Rule) -> String {
        if let Some(charge) = self.battery_low(rule) {
            return format!(
                "it waits for power: on battery at {charge}%; it starts on AC, or at {}% and \
                 above ([heavy] min_battery_percent = 0 in the machine's fleet.toml turns this \
                 off)",
                rule.min_battery
            );
        }
        if !self.under_floor(rule) {
            return "it waits its turn: another heavy job runs or an older waiter is ahead".into();
        }
        const GIB: f64 = (1u64 << 30) as f64;
        let free = self
            .memory_free
            .map_or("unknown".into(), |f| format!("{:.1} GiB", f as f64 / GIB));
        let swap = match self.swap_total {
            0 => 0,
            t => self.swap_used * 100 / t,
        };
        let said = if self.pressed {
            ", and the system says memory is short"
        } else {
            ""
        };
        format!(
            "it waits for memory ({free} available, swap {swap}% full{said}); after {} minutes the \
             oldest waiter goes if no heavy job runs",
            RELEASE_AFTER_S / 60
        )
    }
}

/// Whether the machine has room for one more heavy thing, by the queue's own floor and load
/// ceiling; `Err` says what is short. For work that is no queue job, as a return after a crash.
pub(crate) fn room(rule: &Rule, m: &Measure) -> std::result::Result<(), String> {
    if m.under_floor(rule) {
        return Err(match m.memory_free {
            Some(free) => format!(
                "memory ({:.1} GiB available)",
                free as f64 / (1u64 << 30) as f64
            ),
            None => "memory (none known to be available)".into(),
        });
    }
    if m.load_per_core >= rule.max_load_per_core {
        return Err(format!(
            "load ({:.2} a core, ceiling {:.2})",
            m.load_per_core, rule.max_load_per_core
        ));
    }
    Ok(())
}

/// The least time between two such things: the load must have had time to show the last.
pub(crate) fn settle_secs(m: &Measure) -> i64 {
    m.gap()
}

/// How long one answer about the battery serves every waiter of the machine.
const POWER_EVERY_S: i64 = 30;

#[derive(serde::Serialize, serde::Deserialize)]
struct PowerSeen {
    at: i64,
    on_battery: Option<u8>,
}

/// The charge while the machine runs on its battery, kept in `file` for `POWER_EVERY_S`: each
/// waiter is a process of its own, and on macOS asking starts another program. An answer that
/// could not be had is kept too, and reads as on AC.
fn on_battery(
    file: &Path,
    now: i64,
    ask: impl Fn() -> Option<crate::platform::Power>,
) -> Option<u8> {
    let kept = std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice::<PowerSeen>(&b).ok())
        .filter(|s| (s.at..s.at + POWER_EVERY_S).contains(&now));
    if let Some(seen) = kept {
        return seen.on_battery;
    }
    let seen = PowerSeen {
        at: now,
        on_battery: ask().filter(|p| p.on_battery).map(|p| p.percent),
    };
    // Not kept: the next look asks again.
    if let Ok(b) = serde_json::to_vec(&seen) {
        let _ = file
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(file, b));
    }
    seen.on_battery
}

fn power_now() -> Option<u8> {
    // A test's queue is never held by the battery of the machine it runs on.
    if cfg!(test) {
        return None;
    }
    let dirs = directories::BaseDirs::new()?;
    let file = dirs.cache_dir().join("agent-fleet").join("power.json");
    on_battery(&file, Utc::now().timestamp(), crate::platform::power)
}

/// The machine read for one admission check (`crate::stats::machine_usage`).
pub fn measure() -> Measure {
    let m = crate::stats::machine_usage();
    Measure {
        cores: m.cores,
        load_per_core: match m.cores {
            0 => f64::MAX,
            c => m.load1 / c as f64,
        },
        memory_free: (m.memory_total > 0).then(|| m.memory_total.saturating_sub(m.memory_used)),
        memory_total: m.memory_total,
        swap_used: m.swap_used,
        swap_total: m.swap_total,
        swap_counts: crate::platform::full_swap_is_a_shortage(),
        pressed: crate::platform::memory_pressed(),
        on_battery: power_now(),
    }
}

/// The one queue dir every fleet instance on the machine shares: `<data root>/heavy`, next to
/// `instances/`.
pub fn dir(root: &Path) -> PathBuf {
    root.join(HEAVY)
}

/// The data root an instance's data dir sits in: the default instance's dir IS the root, a
/// named instance's is `root/instances/<name>` — an `AGENT_FLEET_HOME` layout is its own root.
pub fn data_root(dir: &Path, instance: &str) -> PathBuf {
    if instance != crate::client::DEFAULT_INSTANCE
        && dir.file_name().is_some_and(|n| n == instance)
        && dir
            .parent()
            .is_some_and(|p| p.file_name().is_some_and(|n| n == "instances"))
        && let Some(root) = dir.parent().and_then(|p| p.parent())
    {
        return root.to_path_buf();
    }
    dir.to_path_buf()
}

/// The ticket's scope line: the command line on one line, cut to 200 chars.
pub fn scope(cmd: &[String]) -> String {
    cmd.join(" ")
        .replace('\n', " ")
        .chars()
        .take(SCOPE_MAX)
        .collect()
}

fn waiting_dir(root: &Path) -> PathBuf {
    dir(root).with_file_name(format!("{HEAVY}.waiting"))
}

/// Stands while the last admission was a merge gate.
fn after_gate_path(root: &Path) -> PathBuf {
    dir(root).with_file_name(format!("{HEAVY}.after-gate"))
}

fn flock_path(root: &Path) -> PathBuf {
    dir(root).with_file_name(format!("{HEAVY}.flock"))
}

/// The waiting process `take` acts for: its ticket's pid, scope and cwd lines.
pub(crate) struct Waiter<'a> {
    pub pid: u32,
    pub scope: &'a str,
    pub cwd: &'a str,
    /// The agent that waits, as the CLI knows itself; empty for a person or a host.
    pub who: &'a str,
    /// The admitted job's `AGENT_FLEET_HEAVY` value, kept on its running mark: a `run --heavy`
    /// started inside the job carries it and runs at once (`inside`).
    pub token: &'a str,
    /// Since when this waiter, the oldest, has had room and seen another picked ahead of it,
    /// and the last admission then: a new one starts the count anew.
    pub passed: std::cell::Cell<Option<(i64, Option<i64>)>>,
    /// A host's build whose update is long due: it may start beside one running job (#2374).
    pub overdue: bool,
}

/// What a waiter has said of its wait: once, and once more when the battery comes to hold it.
#[derive(Default)]
struct Said {
    any: bool,
    battery: bool,
}

impl Said {
    fn again(&mut self, battery: bool) -> bool {
        let new = !self.any || (battery && !self.battery);
        self.any = true;
        self.battery |= battery;
        new
    }
}

/// What a job says of itself to `admit`: `Waiter` holds the rest.
pub struct Asking<'a> {
    pub scope: &'a str,
    pub cwd: &'a str,
    pub who: &'a str,
    pub token: &'a str,
}

/// Wait for the machine's heavy queue to admit this process, then let `register` start the
/// job and name its pid — inside the same locked pass, so the grant and the seat cannot come
/// apart. Returns the running pid `register` gave; `heavy/running/` and the `heavy` resource
/// name it. Callers only reach here when the machine's fleet.toml sets `[heavy]`.
pub fn admit(
    root: &Path,
    rule: &Rule,
    asking: &Asking,
    measure: &dyn Fn() -> Measure,
    register: &mut dyn FnMut() -> Result<u32>,
) -> Result<u32> {
    let scope = asking.scope;
    let me = Waiter {
        pid: std::process::id(),
        scope,
        cwd: asking.cwd,
        who: asking.who,
        token: asking.token,
        passed: Default::default(),
        overdue: false,
    };
    let mut told = Said::default();
    // What the last pass read: the line below says no more than that pass saw.
    let seen = std::cell::Cell::new(None);
    let read = || {
        let m = measure();
        seen.set(Some(m));
        m
    };
    loop {
        if let Some(job) = take(root, rule, &me, &read, register, &Utc::now)? {
            return Ok(job);
        }
        if told.again(seen.get().is_some_and(|m| m.battery_low(rule).is_some())) {
            eprintln!(
                "agent-fleet: {scope} queues for machine room: {}. Run this in the background: a \
                 foreground command may be cut off while it waits (its place is kept {} minutes \
                 for the same command from the same tree)",
                seen.get().unwrap_or_else(measure).why(rule),
                PLACE_KEPT_S / 60
            );
        }
        std::thread::sleep(POLL);
    }
}

/// One admission pass under the queue lock — the whole rule every waiter re-runs: dead
/// tickets and dead running marks go, `me`'s ticket is made to stand, and `me` is admitted
/// when it is the oldest live waiter and the machine has room for one more job (or it has
/// waited `RELEASE_AFTER_S` with no job running). `register`
/// runs inside the lock and names the job's pid. `Some(pid)` means `me` may run.
pub(crate) fn take(
    root: &Path,
    rule: &Rule,
    me: &Waiter,
    measure: &dyn Fn() -> Measure,
    register: &mut dyn FnMut() -> Result<u32>,
    clock: &dyn Fn() -> DateTime<Utc>,
) -> Result<Option<u32>> {
    let _lock = crate::lock::lock_blocking(&flock_path(root))?;
    // The clock is read under the lock, not before it: a pass that queued on the flock must
    // not have its wait counted into the spacing check and the ticket it writes.
    let now = clock();
    prune(root, now.timestamp());
    // A pruned mark may be the one `owner` names: re-seat before anyone reads a stale holder.
    reseat(root)?;
    // A build that goes last files no ticket: waiting, it stands in front of nobody.
    if me.scope == BUILD_SCOPE && rule.builds_last() {
        let m = measure();
        let quiet = running(root).is_empty()
            && tickets(root).iter().all(Ticket::is_build)
            && m.battery_low(rule).is_none()
            && !m.under_floor(rule)
            && rule.build_fits(&m);
        if !quiet {
            return Ok(None);
        }
        return seat_job(root, me, now, register).map(Some);
    }
    let mut waiting = tickets(root);
    if !waiting.iter().any(|t| t.pid == me.pid) {
        let since = kept_place(root, me.scope, me.cwd).unwrap_or(now);
        enqueue(root, me.pid, me.scope, me.cwd, me.who, since)?;
        waiting = tickets(root);
    }
    let m = measure();
    // No release by waiting here: a job that started could end with the battery.
    if m.battery_low(rule).is_some() {
        me.passed.set(None);
        return Ok(None);
    }
    let low = m.under_floor(rule);
    let run = running(root);
    // The machine as it will read once the jobs just started show (#2224).
    let then = m.with(fresh(&run, now.timestamp()));
    // A build with too little memory for itself has no turn, so it holds no job behind it.
    let held = !rule.build_fits(&then);
    let jobs_wait = waiting.iter().any(|t| !t.is_build());
    let passed_by = |t: &Ticket| t.is_build() && (held || (rule.builds_last() && jobs_wait));
    // Under the floor the oldest goes, gate or not: the release after 15 minutes is its own.
    let (head, ceiling) = if low {
        let first = waiting.iter().find(|t| !passed_by(t));
        (first, rule.max_load_per_core)
    } else {
        next(
            root,
            rule,
            then.load_per_core,
            &waiting,
            now.timestamp(),
            held,
        )
    };
    let picked = head.is_some_and(|t| t.pid == me.pid);
    let oldest = waiting
        .iter()
        .find(|t| !passed_by(t))
        .filter(|t| t.pid == me.pid);
    let Some(mine) = waiting.iter().find(|t| t.pid == me.pid) else {
        return Ok(None);
    };
    // The waiter was there at this look: its kept place counts from the last one.
    stamp(
        &waiting_dir(root).join(format!("{}.{}", mine.at, mine.pid)),
        now.timestamp(),
    );
    let build = me.scope == BUILD_SCOPE;
    let only_builds = run.iter().all(Job::is_build);
    // A build's own memory is what `build_fits` asks; a job beside others counts itself.
    let room = !low
        && if build {
            !then.under_floor(rule)
        } else {
            room_for_one(rule, &m, &run, now.timestamp())
        };
    // A `last` in the future — the clock stepped back — reads as spaced, never as a wall
    // the queue sits behind until real time catches up.
    let spaced = || {
        last_admission(root)
            .is_none_or(|t| t > now.timestamp() || now.timestamp() - t >= QUEUE_GAP_S)
    };
    // #2374: a build long due goes beside one job, ahead of its place and past the ceiling;
    // never past the memory floor, ahead of a waiting gate, or beside a second build.
    let beside = me.overdue
        && !held
        && !rule.builds_last()
        && room
        && matches!(&run[..], [one] if !one.is_build()
            && (!one.scope.as_deref().is_some_and(is_gate)
                || then.load_per_core < rule.max_load_per_core))
        && then.load_per_core < BESIDE_LOAD
        && !waiting.iter().any(|t| t.gate)
        && spaced();
    if !beside {
        if !picked && oldest.is_none() {
            return Ok(None);
        }
        let admit = if run.is_empty() {
            !low || now.timestamp() - mine.at >= RELEASE_AFTER_S
        } else if only_builds && !build {
            // #1370: a running build is no seat another job waits for.
            room && spaced()
        } else {
            // The gate's ceiling is for the gate whose turn it is, not for one that only
            // waited longest.
            let ceiling = if picked {
                ceiling
            } else {
                rule.max_load_per_core
            };
            room && then.load_per_core < ceiling && spaced()
        };
        if !admit {
            me.passed.set(None);
            return Ok(None);
        }
        // The one picked may run a binary that goes by age alone, or be stopped: it would
        // never take the turn, and this one, the oldest, would yield to it for good.
        if !picked {
            let last = last_admission(root);
            let since = match me.passed.get() {
                Some((since, then)) if then == last => since,
                _ => now.timestamp(),
            };
            me.passed.set(Some((since, last)));
            if now.timestamp() - since < PASSED_OVER_S {
                return Ok(None);
            }
        }
    }
    if low {
        eprintln!(
            "agent-fleet: memory is still under the floor after 15 minutes and no heavy job \
             runs: {} goes through",
            me.scope
        );
    }
    seat_job(root, me, now, register).map(Some)
}

/// Start `me`'s job and record its seat, under the lock `take` holds.
fn seat_job(
    root: &Path,
    me: &Waiter,
    now: DateTime<Utc>,
    register: &mut dyn FnMut() -> Result<u32>,
) -> Result<u32> {
    let build = me.scope == BUILD_SCOPE;
    let hdir = dir(root);
    std::fs::create_dir_all(hdir.join("running"))?;
    let job = match register() {
        Ok(p) => p,
        Err(e) => {
            unticket(root, me.pid);
            return Err(e);
        }
    };
    // From here a job runs — a write that fails must not leave it unrecorded and seatless:
    // `last` ahead of the mark (a crash between them reads as an admission too recent to
    // space, never as an old one), then the mark, then the owner. Any of them failing stops
    // the job's group and drops the seat before the error goes up.
    let seated = write(&hdir.join("last"), &format!("{}\n", now.timestamp()))
        .and_then(|()| {
            write(
                &hdir.join("running").join(job.to_string()),
                &mark(job, me.scope, me.cwd, now, me.token),
            )
        })
        .and_then(|()| reseat(root));
    if let Err(e) = seated {
        stop_job(job);
        let _ = std::fs::remove_file(hdir.join("running").join(job.to_string()));
        let _ = reseat(root);
        unticket(root, me.pid);
        return Err(e);
    }
    unticket(root, me.pid);
    // Beside the lock dir, which goes with its last job. Lost, the next gate goes first once more.
    let turn = after_gate_path(root);
    if is_gate(me.scope) {
        let _ = std::fs::write(turn, "");
    } else if !build {
        let _ = std::fs::remove_file(turn);
    }
    Ok(job)
}

/// Whether a build that runs is to be ended: it goes last on this machine, and a job waits
/// that finds no memory beside it, or memory is short beside a job that runs.
pub(crate) fn gives_way(root: &Path, rule: &Rule, m: &Measure, now: i64) -> Result<bool> {
    if !rule.builds_last() {
        return Ok(false);
    }
    let _lock = crate::lock::lock_blocking(&flock_path(root))?;
    prune(root, now);
    let run = running(root);
    let waits = tickets(root).iter().any(|t| !t.is_build());
    Ok((waits && !room_for_one(rule, m, &run, now))
        || (m.under_floor(rule) && run.iter().any(|r| !r.is_build())))
}

/// Whether there is memory for one more job beside `run`: the jobs just started and this one
/// counted (#2224). One function for a job's admission and for a build giving way to it, so
/// that they cannot differ.
fn room_for_one(rule: &Rule, m: &Measure, run: &[Job], now: i64) -> bool {
    !m.with(fresh(run, now) + 1).under_floor(rule)
}

/// How many of the running jobs were admitted too short ago to show in a measure.
fn fresh(run: &[Job], now: i64) -> u32 {
    // A mark from the future, the clock stepped back, counts as shown.
    let young = |j: &&Job| (0..FRESH_S).contains(&(now - j.admitted));
    run.iter().filter(young).count() as u32
}

/// The scope of a host's build of itself in the queue.
pub(crate) const BUILD_SCOPE: &str = "agent-fleet self-update build";

/// A place in the queue for a job this process runs as a child and outlives: the host, for its
/// self-update's build (#2374). The rule is every waiter's. Dropped once admitted, it gives the
/// seat back; dropped while it waits, its place is kept as a stopped waiter's is. Only a path
/// that takes no updates may exec under this pid: a live ticket would stay at the head.
pub(crate) struct Seat {
    root: PathBuf,
    rule: Rule,
    cwd: String,
    token: String,
    passed: Option<(i64, Option<i64>)>,
    admitted: bool,
}

impl Seat {
    pub fn new(root: &Path, rule: Rule, cwd: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            rule,
            cwd: cwd.to_string_lossy().into_owned(),
            token: ulid::Ulid::new().to_string(),
            passed: None,
            admitted: false,
        }
    }

    /// What the job's processes carry as `ENV`.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Whether the job that got this seat is to be ended (`gives_way`).
    pub fn gives_way(&self, measure: &dyn Fn() -> Measure) -> Result<bool> {
        gives_way(&self.root, &self.rule, &measure(), Utc::now().timestamp())
    }

    /// One look at the queue (`take`): whether the job may run now.
    /// `overdue`: the update is due long enough to go beside one job.
    pub fn try_take(&mut self, measure: &dyn Fn() -> Measure, overdue: bool) -> Result<bool> {
        let me = Waiter {
            pid: std::process::id(),
            scope: BUILD_SCOPE,
            cwd: &self.cwd,
            who: "",
            token: &self.token,
            passed: std::cell::Cell::new(self.passed),
            overdue,
        };
        let pid = me.pid;
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("create {}", self.root.display()))?;
        let job = take(
            &self.root,
            &self.rule,
            &me,
            measure,
            &mut || Ok(pid),
            &Utc::now,
        )?;
        self.passed = me.passed.get();
        self.admitted = job.is_some();
        Ok(self.admitted)
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let pid = std::process::id();
        let given = if self.admitted {
            release(&self.root, pid)
        } else {
            crate::lock::lock_blocking(&flock_path(&self.root)).map(|_lock| {
                let now = Utc::now().timestamp();
                for t in tickets(&self.root).iter().filter(|t| t.pid == pid) {
                    let name = format!("{}.{}", t.at, t.pid);
                    set_aside(&self.root, &waiting_dir(&self.root).join(name), now, now);
                }
                unticket(&self.root, pid);
            })
        };
        if let Err(e) = given {
            eprintln!("agent-fleet: the heavy queue's seat was not given back: {e:#}");
        }
    }
}

/// Whether a ticket or a mark is the merge gate, by its command: `agent-fleet merge …`.
fn is_gate(scope: &str) -> bool {
    let mut words = scope.split_whitespace();
    let program = words.next().unwrap_or_default();
    Path::new(program)
        .file_name()
        .is_some_and(|n| n == "agent-fleet")
        && words.next() == Some("merge")
}

/// The waiter whose turn it is while there is room, and the load per core it starts under: the
/// oldest, but the oldest merge gate goes ahead of the others, one at a time (#2224). Right after
/// a gate was admitted the oldest other waiter goes, if it asked before every waiting gate: gates
/// back to back starve no older job, and no younger one has their turn (#2979). While the load
/// holds that one the next gate goes instead, up to its own higher ceiling; once it has waited
/// `RELEASE_AFTER_S` the gates wait for it.
fn next<'a>(
    root: &Path,
    rule: &Rule,
    load: f64,
    waiting: &'a [Ticket],
    now: i64,
    held: bool,
) -> (Option<&'a Ticket>, f64) {
    let usual = rule.max_load_per_core;
    // A second build's turn holds nobody while one runs: it goes by the usual rule, as the
    // oldest.
    let build_runs = running(root).iter().any(Job::is_build);
    // Where builds go last, a build's ticket (an older binary's) waits behind every job.
    let yields =
        held || build_runs || (rule.builds_last() && waiting.iter().any(|t| !t.is_build()));
    let turn = |t: &&Ticket| !(yields && t.is_build());
    // Read by age, before the order: it has no place for work on no goal.
    let oldest_other = waiting
        .iter()
        .filter(turn)
        .filter(|t| !t.gate)
        .min_by_key(|t| (t.at, t.pid));
    let oldest_gate = waiting
        .iter()
        .filter(|t| t.gate)
        .map(|t| (t.at, t.pid))
        .min();
    // In the one order; with no ranks on disk it is the age the slice already has.
    let gate_runs = running(root)
        .iter()
        .any(|r| r.scope.as_deref().is_some_and(is_gate));
    let waiting = ordered(waiting, &priority::load(root), now, gate_runs);
    let gate = waiting.iter().copied().find(|t| t.gate);
    let first = if after_gate_path(root).exists() {
        // The mark stays when a gate goes in this turn, so an older job has the next one. While
        // a gate runs the waiting one goes by the order, as below.
        oldest_other
            .filter(|t| oldest_gate.is_none_or(|g| (t.at, t.pid) < g))
            .filter(|t| load < usual || now - t.at >= RELEASE_AFTER_S)
            .or(gate.filter(|_| !gate_runs))
    } else if gate_runs {
        None
    } else {
        gate
    };
    let first = first.or_else(|| waiting.iter().copied().find(turn));
    // No ceiling (0) is one job at a time, for the gate too.
    let raised = usual > 0.0 && !gate_runs && first.is_some_and(|t| t.gate);
    let ceiling = if raised {
        usual + GATE_OVER_LOAD
    } else {
        usual
    };
    (first, ceiling)
}

/// `waiting` in the one order (`priority::key`). While a gate runs (`gate_runs`) a waiting one
/// is not ahead for being a gate: gates run one at a time.
fn ordered<'a>(waiting: &'a [Ticket], ranks: &Ranks, now: i64, gate_runs: bool) -> Vec<&'a Ticket> {
    let rank = |t: &Ticket| {
        let mut rank = t.rank(ranks);
        if gate_runs && rank.class == Class::Gate {
            rank.class = Class::Work;
        }
        rank
    };
    let mut out: Vec<&Ticket> = waiting.iter().collect();
    out.sort_by_key(|t| (priority::key(rank(t), t.at, now), t.pid));
    out
}

/// Stop a job whose seat could not be written. The detached child is its own session's
/// group, so the group goes with it. A foreground mark is this process's own pid — the
/// `Err` return ends it, and its process group is the caller's shell: not a thing to kill.
fn stop_job(pid: u32) {
    if pid != std::process::id() {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
            libc::kill(pid as i32, libc::SIGKILL);
        }
    }
}

/// The queue as `run --heavy --list` prints it: the running jobs, the waiters oldest first,
/// and what holds the next one.
pub fn list(root: &Path, rule: &Rule, m: &Measure, now: i64) -> Result<Vec<String>> {
    let _lock = crate::lock::lock_blocking(&flock_path(root))?;
    prune(root, now);
    let age = |since: i64| {
        let s = (now - since).max(0);
        format!("{}m{:02}s", s / 60, s % 60)
    };
    let mut run = running(root);
    run.sort_by_key(|r| (r.admitted, r.pid));
    let waiting = tickets(root);
    let ranks = priority::load(root);
    let mut out: Vec<String> = run
        .iter()
        .map(|r| {
            let scope = r.scope.as_deref().unwrap_or("?");
            format!("running {} pid {}: {scope}", age(r.admitted), r.pid)
        })
        .collect();
    let gate_runs = run.iter().any(|r| r.scope.as_deref().is_some_and(is_gate));
    for t in ordered(&waiting, &ranks, now, gate_runs) {
        let scope = t.scope.as_deref().unwrap_or("?");
        out.push(format!("waiting {} pid {}: {scope}", age(t.at), t.pid));
    }
    out.push(if waiting.is_empty() {
        format!("{} running, nothing waits", run.len())
    } else {
        held(root, rule, m, &run, &waiting, now)
    });
    Ok(out)
}

/// Why the oldest waiter does not start: memory, the load ceiling or the gap between starts.
fn held(
    root: &Path,
    rule: &Rule,
    m: &Measure,
    run: &[Job],
    waiting: &[Ticket],
    now: i64,
) -> String {
    let gap = last_admission(root)
        .filter(|t| *t <= now)
        .map_or(0, |t| QUEUE_GAP_S - (now - t));
    let fresh = fresh(run, now);
    let then = m.with(fresh);
    let counted = match fresh {
        0 => String::new(),
        n => format!(", {n} just started counted in"),
    };
    let (_, ceiling) = next(
        root,
        rule,
        then.load_per_core,
        waiting,
        now,
        !rule.build_fits(&then),
    );
    if m.under_floor(rule) {
        let gib = |bytes: u64| format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64);
        let free = m.memory_free.map_or("an unknown amount".into(), gib);
        let why = if m.memory_free.is_some_and(|f| f < rule.min_memory_free) {
            format!("{} or more needed", gib(rule.min_memory_free))
        } else if m.pressed {
            "and the system says memory is short".into()
        } else {
            let full = (m.swap_used * 100).checked_div(m.swap_total).unwrap_or(0);
            format!("swap {full}% full")
        };
        format!("The next one starts when more memory is free: {free} free now, {why}.")
    } else if !run.iter().all(Job::is_build) && then.load_per_core >= ceiling {
        let whose = if ceiling > rule.max_load_per_core {
            " (the merge gate's higher limit)"
        } else {
            ""
        };
        format!(
            "The next one starts when the machine is less busy: load {:.2} a core now{counted}, \
             under {ceiling:.2} needed{whose}.",
            then.load_per_core
        )
    } else if !run.is_empty() && !room_for_one(rule, m, run, now) {
        format!("The next one starts when more memory is free{counted}.")
    } else if !run.is_empty() && gap > 0 {
        format!("The next one starts in {gap} s: jobs start some seconds apart.")
    } else {
        "The next one starts within seconds.".to_string()
    }
}

/// How many running jobs a report names, as it goes into the log every minute; the count is
/// `HostHealth.heavy_running`.
const REPORTED_RUNNING: usize = 20;

/// The queue for the host's report (#2598): the oldest running jobs and, when any waits, what
/// holds the next one. It only reads. `None` when a file of it cannot be read: a part would be a
/// wrong count. `measure` is asked only when a job waits.
pub fn queue(
    root: &Path,
    rule: &Rule,
    measure: impl FnOnce() -> Measure,
    now: i64,
) -> Option<HeavyQueue> {
    readable(&dir(root).join("running"))?;
    let tickets_read = readable(&waiting_dir(root))?;
    let mut run = jobs(root);
    run.sort_by_key(|j| (j.admitted, j.pid));
    let running = run
        .iter()
        .take(REPORTED_RUNNING)
        .map(|j| HeavyJob {
            agent: None,
            pid: j.pid,
            since: DateTime::from_timestamp(j.admitted, 0).unwrap_or_default(),
            cwd: j.cwd.clone(),
            scope: j.scope.as_deref().map(ShortCmd::of),
        })
        .collect::<Vec<_>>();
    // A dead waiter's ticket stays until the next prune.
    let dead: Vec<u32> = tickets_read
        .iter()
        .filter_map(|p| seat(p))
        .filter(|(pid, started, id)| crate::scan::gone(*pid, *started, id.as_deref()))
        .map(|(pid, ..)| pid)
        .collect();
    let mut waiting = tickets(root);
    waiting.retain(|t| !dead.contains(&t.pid));
    let next = (!waiting.is_empty()).then(|| held(root, rule, &measure(), &run, &waiting, now));
    Some(HeavyQueue { running, next })
}

/// The files of `d`, when every one can be read; `None` says a count of them would be wrong. A
/// missing dir or file is no job: the dir goes with its last one.
fn readable(d: &Path) -> Option<Vec<PathBuf>> {
    let listed = match std::fs::read_dir(d) {
        Ok(listed) => listed,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut out = Vec::new();
    for file in listed {
        let path = file.ok()?.path();
        match std::fs::read(&path) {
            Ok(_) => out.push(path),
            // It ended between the listing and here.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    Some(out)
}

/// Whether `token` — this process's `AGENT_FLEET_HEAVY` — names a live running job: then
/// this process runs inside an admitted job, and a `run --heavy` here runs at once. Queuing
/// would wait for the job it is part of, which waits for it in turn.
pub fn inside(root: &Path, token: &str) -> Result<bool> {
    if token.is_empty() {
        return Ok(false);
    }
    let _lock = crate::lock::lock_blocking(&flock_path(root))?;
    prune(root, Utc::now().timestamp());
    Ok(entries(&dir(root).join("running"))
        .iter()
        .any(|p| line(p, 5).as_deref() == Some(token)))
}

/// Drop a running mark early — a `--detach` job that could not be recorded is stopped, and
/// its seat goes with it.
pub fn release(root: &Path, pid: u32) -> Result<()> {
    let _lock = crate::lock::lock_blocking(&flock_path(root))?;
    prune(root, Utc::now().timestamp());
    let _ = std::fs::remove_file(dir(root).join("running").join(pid.to_string()));
    reseat(root)
}

/// `heavy/owner` names the oldest running job, with its scope and cwd beside it for the
/// host's read; with no job running the lock dir goes.
fn reseat(root: &Path) -> Result<()> {
    let hdir = dir(root);
    let mut run = running(root);
    if run.is_empty() {
        match std::fs::remove_dir_all(&hdir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("remove {}", hdir.display())),
        }
        return Ok(());
    }
    run.sort_by_key(|r| (r.admitted, r.pid));
    let first = &run[0];
    write_if_changed(&hdir.join("owner"), &format!("{}\n", first.pid))?;
    put(&hdir.join("scope"), first.scope.as_deref())?;
    put(&hdir.join("cwd"), first.cwd.as_deref())?;
    Ok(())
}

/// Move a ticket to `heavy.left/`, where its place is kept for `PLACE_KEPT_S` from `seen`.
fn set_aside(root: &Path, ticket: &Path, seen: i64, now: i64) {
    if now - seen < PLACE_KEPT_S
        && let Some(name) = ticket.file_name().and_then(|n| n.to_str())
    {
        let left = left_dir(root);
        let _ = std::fs::create_dir_all(&left)
            .and_then(|()| std::fs::rename(ticket, left.join(format!("{seen}.{name}"))));
    }
}

/// Dead tickets and dead running marks go; the lock dir goes once no live job runs. A dead
/// ticket is set aside for `PLACE_KEPT_S`, where nothing reads it as waiting.
fn prune(root: &Path, now: i64) {
    let left = left_dir(root);
    for p in entries(&left) {
        let kept = match line(&p, 1).as_deref() {
            Some(BUILD_SCOPE) => BUILD_PLACE_KEPT_S,
            _ => PLACE_KEPT_S,
        };
        if left_at(&p).is_none_or(|t| now - t >= kept) {
            let _ = std::fs::remove_file(&p);
        }
    }
    for p in entries(&waiting_dir(root)) {
        if seat(&p).is_none_or(|(pid, started, id)| crate::scan::gone(pid, started, id.as_deref()))
        {
            // Counted from the waiter's last look, not from this pass: with nobody else
            // queued, this pass may come hours after it ended.
            let seen = mtime_secs(&p).filter(|t| now - t < PLACE_KEPT_S);
            if let Some(seen) = seen {
                set_aside(root, &p, seen, now);
            }
            let _ = std::fs::remove_file(&p);
        }
    }
    let rdir = dir(root).join("running");
    for p in entries(&rdir) {
        if seat(&p).is_none_or(|(pid, started, id)| crate::scan::gone(pid, started, id.as_deref()))
        {
            let _ = std::fs::remove_file(&p);
        }
    }
    if entries(&rdir).is_empty() && dir(root).is_dir() {
        let _ = std::fs::remove_dir_all(dir(root));
    }
}

fn left_dir(root: &Path) -> PathBuf {
    dir(root).with_file_name(format!("{HEAVY}.left"))
}

/// A set-aside ticket is named `<last look>.<queued at>.<pid>`.
fn left_at(p: &Path) -> Option<i64> {
    p.file_name()?.to_str()?.split('.').next()?.parse().ok()
}

/// Since when the same command from the same tree was waiting when it was stopped; its place is
/// taken once.
fn kept_place(root: &Path, scope: &str, cwd: &str) -> Option<DateTime<Utc>> {
    let (at, p) = entries(&left_dir(root))
        .into_iter()
        .filter(|p| {
            line(p, 1).as_deref() == Some(one_line(scope).trim())
                && line(p, 2).as_deref() == Some(one_line(cwd).trim())
        })
        .filter_map(|p| {
            let at = p.file_name()?.to_str()?.split('.').nth(1)?.parse().ok()?;
            Some((at, p))
        })
        .min_by_key(|(at, _)| *at)?;
    let _ = std::fs::remove_file(p);
    DateTime::from_timestamp(at, 0)
}

/// A ticket's or running mark's (pid, recorded process start, boot identity) — lines 1, 4 and
/// 7. A file of an older binary has no seventh line.
fn seat(p: &Path) -> Option<(u32, Option<i64>, Option<String>)> {
    let pid = line(p, 0)?.parse().ok()?;
    let started = line(p, 3).and_then(|s| s.parse().ok());
    Some((pid, started, line(p, 6).filter(|s| !s.is_empty())))
}

struct Ticket {
    pid: u32,
    at: i64,
    gate: bool,
    scope: Option<String>,
    /// The agent that waits, where the ticket names one.
    who: Option<String>,
}

/// How many wait for the machine.
pub(crate) fn waiting(root: &Path) -> usize {
    tickets(root).len()
}

impl Ticket {
    fn is_build(&self) -> bool {
        self.scope.as_deref() == Some(BUILD_SCOPE)
    }

    /// A gate by its command, ranked as the pull request it merges; else as its agent.
    fn rank(&self, ranks: &Ranks) -> Rank {
        let of = |key: &str| ranks.get(key).copied().unwrap_or_default();
        if !self.gate {
            return self.who.as_deref().map(of).unwrap_or_default();
        }
        let target = self.scope.as_deref().and_then(|s| {
            let pr = s.split_whitespace().find(|w| w.contains('#'))?;
            Some(of(&pr.to_ascii_lowercase()))
        });
        Rank {
            class: Class::Gate,
            ..target.unwrap_or_default()
        }
    }
}

/// The tickets as the queue reads them, oldest first: the file's `<unix>.<pid>` name gives
/// the queue time (its mtime says when the name cannot).
fn tickets(root: &Path) -> Vec<Ticket> {
    let mut out: Vec<Ticket> = entries(&waiting_dir(root))
        .into_iter()
        .filter_map(|p| {
            let (pid, ..) = seat(&p)?;
            let at = p
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.split('.').next()?.parse::<i64>().ok())
                .or_else(|| mtime_secs(&p))?;
            let scope = line(&p, 1);
            let gate = scope.as_deref().is_some_and(is_gate);
            Some(Ticket {
                pid,
                at,
                gate,
                scope,
                who: line(&p, 7).filter(|w| !w.is_empty()),
            })
        })
        .collect();
    out.sort_by_key(|t| (t.at, t.pid));
    out
}

/// A job with a running mark.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub pid: u32,
    pub admitted: i64,
    pub scope: Option<String>,
    pub cwd: Option<String>,
}

impl Job {
    fn is_build(&self) -> bool {
        self.scope.as_deref() == Some(BUILD_SCOPE)
    }
}

/// The running marks — post-prune, every one a live job — with the admission stamp the oldest
/// is picked by (its mtime stands in when it cannot say).
fn running(root: &Path) -> Vec<Job> {
    entries(&dir(root).join("running"))
        .into_iter()
        .filter_map(|p| {
            let (pid, ..) = seat(&p)?;
            Some(Job {
                pid,
                admitted: line(&p, 4)
                    .and_then(|s| s.parse().ok())
                    .or_else(|| mtime_secs(&p))
                    .unwrap_or(0),
                scope: line(&p, 1),
                cwd: line(&p, 2),
            })
        })
        .collect()
}

/// How many jobs run now, for the host's report (#1646): the marks whose process is alive with
/// the recorded start, the proof `prune` goes by. It only reads. `None` when the marks cannot be
/// read, which is not the same as none running.
pub fn running_count(root: &Path) -> Option<u32> {
    let alive = readable(&dir(root).join("running"))?
        .iter()
        .filter_map(|p| seat(p))
        .filter(|(pid, started, id)| !crate::scan::gone(*pid, *started, id.as_deref()))
        .count();
    Some(alive as u32)
}

/// The jobs that run now, by the proof `running_count` goes by. It only reads.
pub fn jobs(root: &Path) -> Vec<Job> {
    let alive = |pid: &u32| {
        let mark = dir(root).join("running").join(pid.to_string());
        seat(&mark)
            .is_some_and(|(pid, started, id)| !crate::scan::gone(pid, started, id.as_deref()))
    };
    running(root)
        .into_iter()
        .filter(|j| alive(&j.pid))
        .collect()
}

/// `me`'s ticket in the standard waiter format: pid, scope, cwd on the first three lines —
/// the host's `resource.waiting` read — and the process start on the fourth for the prune.
fn enqueue(
    root: &Path,
    pid: u32,
    scope: &str,
    cwd: &str,
    who: &str,
    at: DateTime<Utc>,
) -> Result<PathBuf> {
    let w = waiting_dir(root);
    std::fs::create_dir_all(&w)?;
    let t = w.join(format!("{}.{pid}", at.timestamp()));
    write(
        &t,
        &format!(
            "{pid}\n{}\n{}\n{}\n\n\n{}\n{}\n",
            one_line(scope),
            one_line(cwd),
            started(pid),
            crate::scan::boot_identity(pid).unwrap_or_default(),
            one_line(who)
        ),
    )?;
    stamp(&t, at.timestamp());
    Ok(t)
}

/// Set a ticket's modification time: when its waiter last looked. Lost, the place is not kept.
fn stamp(p: &Path, at: i64) {
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(at.max(0) as u64);
    let _ = std::fs::File::options()
        .write(true)
        .open(p)
        .and_then(|f| f.set_modified(at));
}

/// A running mark: the ticket's three lines plus the job's start, when it was admitted and
/// the token its processes carry in `AGENT_FLEET_HEAVY`.
fn mark(pid: u32, scope: &str, cwd: &str, admitted: DateTime<Utc>, token: &str) -> String {
    format!(
        "{pid}\n{}\n{}\n{}\n{}\n{}\n{}\n",
        one_line(scope),
        one_line(cwd),
        started(pid),
        admitted.timestamp(),
        one_line(token),
        crate::scan::boot_identity(pid).unwrap_or_default()
    )
}

fn started(pid: u32) -> String {
    crate::scan::started_of(pid)
        .map(|s| s.timestamp().to_string())
        .unwrap_or_default()
}

fn one_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn unticket(root: &Path, pid: u32) {
    for p in entries(&waiting_dir(root)) {
        if seat(&p).is_some_and(|(q, ..)| q == pid) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

fn last_admission(root: &Path) -> Option<i64> {
    line(&dir(root).join("last"), 0)?.parse().ok()
}

fn entries(d: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(d)
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

fn line(p: &Path, n: usize) -> Option<String> {
    let s = std::fs::read_to_string(p).ok()?;
    let l = s.lines().nth(n)?.trim();
    (!l.is_empty()).then(|| l.to_string())
}

fn mtime_secs(p: &Path) -> Option<i64> {
    Some(
        std::fs::metadata(p)
            .ok()?
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs() as i64,
    )
}

fn write(p: &Path, s: &str) -> Result<()> {
    std::fs::write(p, s).with_context(|| format!("write {}", p.display()))
}

fn write_if_changed(p: &Path, s: &str) -> Result<()> {
    if std::fs::read_to_string(p).ok().as_deref() == Some(s) {
        return Ok(());
    }
    write(p, s)
}

/// Write `v` to `p`, or take `p` away: a stale `scope`/`cwd` must not outlive its holder.
fn put(p: &Path, v: Option<&str>) -> Result<()> {
    match v {
        Some(v) => write_if_changed(p, &format!("{v}\n")),
        None => match std::fs::remove_file(p) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("remove {}", p.display())),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// A live pid a test can give a ticket or a running mark, and kill to free the seat.
    struct Sleeper(std::process::Child);

    impl Sleeper {
        fn new() -> Self {
            Self(Command::new("sleep").arg("30").spawn().unwrap())
        }
        fn pid(&self) -> u32 {
            self.0.id()
        }
        fn stop(&mut self) {
            self.0.kill().unwrap();
            self.0.wait().unwrap();
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn at(s: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(s, 0).unwrap()
    }

    /// #2598: the host's report of the queue: every running job, its command line cut, what
    /// holds the oldest waiter, and no field at all when a file cannot be read.
    #[test]
    fn the_report_names_every_job_and_says_nothing_when_a_file_cannot_be_read() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let unasked = || -> Measure { panic!("nothing waits: the machine is not measured") };
        let empty = queue(root, &rule(), unasked, 100).unwrap();
        assert_eq!(empty, HeavyQueue::default());

        let marks = dir(root).join("running");
        std::fs::create_dir_all(&marks).unwrap();
        let jobs: Vec<Sleeper> = (0..7).map(|_| Sleeper::new()).collect();
        let long = "cargo test --token=s3cret /home/u/x";
        let cwd = "/home/u/.herdr/worktrees/agent-fleet/s-1234";
        for (n, job) in jobs.iter().enumerate() {
            let m = mark(job.pid(), long, cwd, at(50 - n as i64), "t");
            std::fs::write(marks.join(job.pid().to_string()), m).unwrap();
        }
        let q = queue(root, &rule(), unasked, 100).unwrap();
        assert_eq!(q.running.len(), 7);
        assert_eq!(q.running[0].pid, jobs[6].pid(), "oldest first");
        assert_eq!(
            q.running[0].scope.as_ref().map(ShortCmd::as_str),
            Some("cargo test")
        );
        let said = serde_json::to_string(&q).unwrap();
        assert!(!said.contains("s3cret"), "{said}");
        // What a report grows by with seven jobs: said in #2598's PR.
        let bytes = serde_json::to_string(&q).unwrap().len();
        assert!(bytes < 2000, "{bytes} bytes");

        let waiter = Sleeper::new();
        enqueue(root, waiter.pid(), "cargo test", cwd, "", at(60)).unwrap();
        let floor = Rule {
            min_memory_free: 1,
            ..rule()
        };
        let q = queue(root, &floor, short_of_memory, 100).unwrap();
        let next = q.next.unwrap();
        assert!(next.contains("when more memory is free"), "{next}");

        // A mark that cannot be read: a directory in its place.
        std::fs::create_dir(marks.join("1")).unwrap();
        assert_eq!(queue(root, &rule(), unasked, 100), None);
    }

    #[test]
    fn a_report_names_the_twenty_oldest_jobs_of_more() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let marks = dir(root).join("running");
        std::fs::create_dir_all(&marks).unwrap();
        let jobs: Vec<Sleeper> = (0..21).map(|_| Sleeper::new()).collect();
        for (n, job) in jobs.iter().enumerate() {
            let m = mark(job.pid(), "cargo test", "/w", at(50 - n as i64), "t");
            std::fs::write(marks.join(job.pid().to_string()), m).unwrap();
        }
        let q = queue(root, &rule(), calm, 100).unwrap();
        assert_eq!(q.running.len(), 20);
        assert_eq!(q.running[0].pid, jobs[20].pid(), "oldest first");
        assert!(q.running.iter().all(|j| j.pid != jobs[0].pid()), "youngest");
        assert_eq!(running_count(root), Some(21));
    }

    #[test]
    fn running_count_counts_live_marks_only_and_removes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert_eq!(running_count(root), Some(0), "no queue dir: no job");
        let marks = dir(root).join("running");
        std::fs::create_dir_all(&marks).unwrap();
        let me = std::process::id();
        let mut exited = std::process::Command::new("true").spawn().unwrap();
        exited.wait().unwrap();
        let live = mark(me, "s", "c", Utc::now(), "t");
        // The same live pid, recorded with another process's start.
        let reused = format!("{me}\ns\nc\n1\n1\nt\nanother-boot 1\n");
        let dead = mark(exited.id(), "s", "c", Utc::now(), "t");
        for (name, text) in [("live", live), ("reused", reused), ("dead", dead)] {
            std::fs::write(marks.join(name), text).unwrap();
        }
        assert_eq!(running_count(root), Some(1));
        assert_eq!(
            std::fs::read_dir(&marks).unwrap().count(),
            3,
            "nothing pruned"
        );
    }

    #[test]
    fn running_count_says_nothing_for_marks_it_cannot_read() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir(tmp.path())).unwrap();
        // Not a directory: listing it fails, and not with "not found".
        std::fs::write(dir(tmp.path()).join("running"), "x").unwrap();
        assert_eq!(running_count(tmp.path()), None);
    }

    fn rule() -> Rule {
        Rule {
            update_last: false,
            max_load_per_core: 2.0,
            min_memory_free: 0,
            min_battery: 30,
        }
    }

    fn busy() -> Measure {
        Measure {
            cores: 16,
            load_per_core: 99.0,
            memory_free: Some(u64::MAX),
            memory_total: 0,
            swap_used: 0,
            swap_total: 0,
            swap_counts: true,
            pressed: false,
            on_battery: None,
        }
    }

    fn calm() -> Measure {
        Measure {
            cores: 16,
            load_per_core: 0.1,
            memory_free: Some(u64::MAX),
            memory_total: 0,
            swap_used: 0,
            swap_total: 0,
            swap_counts: true,
            pressed: false,
            on_battery: None,
        }
    }

    fn not_now() -> impl FnMut() -> Result<u32> {
        || anyhow::bail!("no admission expected")
    }

    fn waiter(pid: u32, scope: &'static str, cwd: &'static str) -> Waiter<'static> {
        Waiter {
            pid,
            scope,
            cwd,
            who: "",
            token: "t",
            passed: Default::default(),
            overdue: false,
        }
    }

    /// Admits `w` if it is its turn; its job is `job`.
    fn pass(
        root: &Path,
        w: &Sleeper,
        scope: &'static str,
        job: &Sleeper,
        m: Measure,
        s: i64,
    ) -> bool {
        let pid = job.pid();
        take(
            root,
            &rule(),
            &waiter(w.pid(), scope, "/w"),
            &move || m,
            &mut || Ok(pid),
            &|| at(s),
        )
        .unwrap()
        .is_some()
    }

    const ONE_AT_A_TIME: Rule = Rule {
        update_last: false,
        max_load_per_core: 0.0,
        min_memory_free: 1,
        min_battery: 30,
    };

    /// A machine where jobs overlap, so a build waits by age and may go beside one.
    const OVERLAPPING: Rule = Rule {
        max_load_per_core: 0.5,
        min_memory_free: 1,
        min_battery: 30,
        update_last: false,
    };

    /// One look of `scope` under `OVERLAPPING`, at second `s`.
    fn looks_overlapping(
        root: &Path,
        w: &Sleeper,
        scope: &'static str,
        overdue: bool,
        m: Measure,
        s: i64,
    ) -> bool {
        look_under(&OVERLAPPING, root, w, scope, overdue, m, s)
    }

    /// One look of `scope` under `ONE_AT_A_TIME`, at second `s`.
    fn looks(
        root: &Path,
        w: &Sleeper,
        scope: &'static str,
        overdue: bool,
        m: Measure,
        s: i64,
    ) -> bool {
        look_under(&ONE_AT_A_TIME, root, w, scope, overdue, m, s)
    }

    fn look_under(
        rule: &Rule,
        root: &Path,
        w: &Sleeper,
        scope: &'static str,
        overdue: bool,
        m: Measure,
        s: i64,
    ) -> bool {
        let me = Waiter {
            overdue,
            ..waiter(w.pid(), scope, "/w")
        };
        let pid = w.pid();
        take(root, rule, &me, &move || m, &mut || Ok(pid), &|| at(s))
            .unwrap()
            .is_some()
    }

    fn short_of_memory() -> Measure {
        Measure {
            memory_free: Some(0),
            ..calm()
        }
    }

    /// #1370: one job starts beside a running build, after the gap, and only one. Under the
    /// memory floor the build counts as the running job it is.
    #[test]
    fn a_running_build_is_no_seat_for_one_other_job() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (build, a, b) = (Sleeper::new(), Sleeper::new(), Sleeper::new());
        assert!(looks(root, &build, BUILD_SCOPE, false, calm(), 100));
        assert!(!looks(root, &a, "a", false, calm(), 102), "the gap stands");
        let tight = Measure {
            memory_free: Some(1 << 30),
            ..calm()
        };
        assert!(
            !looks(root, &a, "a", false, tight, 130),
            "the build just started is not in the figures yet"
        );
        let late = 110 + RELEASE_AFTER_S + 300;
        assert!(!looks(root, &a, "a", false, short_of_memory(), late));
        assert!(looks(root, &a, "a", false, calm(), late));
        assert!(!looks(root, &b, "b", false, calm(), late + 100));
    }

    /// A second host's build waits for the first, and its turn holds no job up.
    #[test]
    fn a_waiting_second_build_holds_nobody_behind_a_running_one() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (first, second, job) = (Sleeper::new(), Sleeper::new(), Sleeper::new());
        assert!(looks(root, &first, BUILD_SCOPE, false, calm(), 100));
        assert!(!looks(root, &second, BUILD_SCOPE, true, calm(), 200));
        assert!(looks(root, &job, "a", false, calm(), 300));
    }

    /// The operator's rule for a machine of one job at a time: an update's build waits behind
    /// every job, however long it has waited, and holds no place.
    #[test]
    fn a_build_that_goes_last_waits_behind_every_job_and_holds_no_place() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (job, next, build, other) = (
            Sleeper::new(),
            Sleeper::new(),
            Sleeper::new(),
            Sleeper::new(),
        );
        assert!(looks(root, &job, "a", false, calm(), 100));
        // Waited an hour, long due: still no seat and no ticket.
        assert!(!looks(root, &build, BUILD_SCOPE, true, calm(), 3700));
        assert!(!looks(root, &other, BUILD_SCOPE, true, calm(), 3700));
        assert!(tickets(root).is_empty(), "no place in front of anybody");
        // A job that comes after the builds goes first, then one build.
        enqueue(root, next.pid(), "b", "/w", "", at(3800)).unwrap();
        release(root, job.pid()).unwrap();
        assert!(!looks(root, &build, BUILD_SCOPE, true, calm(), 3900));
        assert!(looks(root, &next, "b", false, calm(), 3900));
        release(root, next.pid()).unwrap();
        assert!(looks(root, &build, BUILD_SCOPE, true, calm(), 4000));
        assert!(!looks(root, &other, BUILD_SCOPE, true, calm(), 4100));
    }

    /// Where builds go last a job that finds no memory beside the build does not wait for it:
    /// the build is ended and the job goes at once, as the first on an empty queue.
    #[test]
    fn a_build_gives_way_to_a_job_that_has_no_memory_beside_it() {
        const GB: u64 = 1 << 30;
        let rule = Rule {
            min_memory_free: 2 * GB,
            ..ONE_AT_A_TIME
        };
        let free = |gib: u64| Measure {
            memory_total: 16 * GB,
            memory_free: Some(gib * GB),
            ..calm()
        };
        // At second 300 the build's memory is in the figures; at 110 it is not yet.
        for (at_s, gib, beside) in [
            (300, 5, false),
            (300, 8, true),
            (110, 8, false),
            (110, 12, true),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let (build, job) = (Sleeper::new(), Sleeper::new());
            assert!(look_under(
                &rule,
                root,
                &build,
                BUILD_SCOPE,
                false,
                free(14),
                100
            ));
            let look = || look_under(&rule, root, &job, "a", false, free(gib), at_s);
            assert_eq!(look(), beside, "{gib} GB at {at_s}");
            let gives = gives_way(root, &rule, &free(gib), at_s).unwrap();
            assert_eq!(gives, !beside, "{gib} GB at {at_s}");
            if gives {
                release(root, build.pid()).unwrap();
                assert!(look(), "its place at once");
            }
        }
    }

    /// A build's own rustc takes memory no floor of 2 GB covers: it starts with the floor and
    /// 5 GB, or half of a small machine.
    #[test]
    fn a_build_starts_only_with_memory_for_itself() {
        const GB: u64 = 1 << 30;
        for rule in [ONE_AT_A_TIME, OVERLAPPING] {
            let rule = Rule {
                min_memory_free: 2 * GB,
                ..rule
            };
            for (total, free, goes) in [
                (64, Some(4), false),
                (64, Some(8), true),
                (8, Some(3), false),
                (8, Some(4), true),
                (64, None, true),
            ] {
                let tmp = tempfile::tempdir().unwrap();
                let root = tmp.path();
                let build = Sleeper::new();
                let m = Measure {
                    memory_total: total * GB,
                    memory_free: free.map(|f| f * GB),
                    ..calm()
                };
                let got = look_under(&rule, root, &build, BUILD_SCOPE, false, m, 100);
                assert_eq!(got, goes, "{free:?} of {total} GB");
                // A job behind a build that has no room is not held by it.
                if !goes {
                    let job = Sleeper::new();
                    assert!(look_under(&rule, root, &job, "a", false, m, 110));
                }
            }
        }
    }

    /// Where builds go last, the ticket of an older binary's build is passed by.
    #[test]
    fn a_job_goes_before_an_older_binarys_waiting_build() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (build, job) = (Sleeper::new(), Sleeper::new());
        enqueue(root, build.pid(), BUILD_SCOPE, "/w", "", at(100)).unwrap();
        assert!(looks(root, &job, "a", false, calm(), 200));
    }

    /// A build gives way only when memory is short and another job runs or waits.
    #[test]
    fn a_build_gives_way_to_a_job_when_memory_is_short() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (build, job) = (Sleeper::new(), Sleeper::new());
        assert!(looks(root, &build, BUILD_SCOPE, false, calm(), 100));
        let gives = |m: Measure| gives_way(root, &ONE_AT_A_TIME, &m, 250).unwrap();
        assert!(!gives(short_of_memory()), "no other job");
        let second = Sleeper::new();
        assert!(!looks(root, &second, BUILD_SCOPE, false, calm(), 150));
        assert!(!gives(short_of_memory()), "a second build is no job");
        assert!(!looks(root, &job, "a", false, short_of_memory(), 200));
        assert!(!gives(calm()));
        let unread = Measure {
            memory_free: None,
            ..calm()
        };
        assert!(!gives(unread), "what cannot be read is not short");
        assert!(gives(short_of_memory()));
        assert!(!gives_way(root, &OVERLAPPING, &short_of_memory(), 250).unwrap());
        // Ended, the build's seat goes, and the job starts.
        release(root, build.pid()).unwrap();
        assert!(looks(root, &job, "a", false, calm(), 300));
    }

    /// #2374: an update long due starts beside one job, ahead of ordinary waiters, under a
    /// load of 1.0 a core and over the memory floor.
    #[test]
    fn an_overdue_build_starts_beside_one_job_and_nothing_more() {
        const GATE: &str = "agent-fleet merge x";
        let load = |load_per_core| Measure {
            load_per_core,
            ..calm()
        };
        for running in ["a", GATE] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let (job, older, build, second) = (
                Sleeper::new(),
                Sleeper::new(),
                Sleeper::new(),
                Sleeper::new(),
            );
            assert!(looks_overlapping(root, &job, running, false, calm(), 100));
            enqueue(root, older.pid(), "b", "/w", "", at(101)).unwrap();
            let look = |overdue, m, s| looks_overlapping(root, &build, BUILD_SCOPE, overdue, m, s);
            if running == GATE {
                assert!(
                    !look(true, load(0.6), 200),
                    "beside a gate over the ceiling"
                );
                continue;
            }
            assert!(!look(false, load(0.6), 200), "not due long enough");
            assert!(!look(true, load(0.6), 102), "the gap stands");
            assert!(!look(true, load(1.0), 200));
            assert!(!look(true, short_of_memory(), 200));
            assert!(look(true, load(0.6), 200));
            assert!(!looks_overlapping(
                root,
                &second,
                BUILD_SCOPE,
                true,
                load(0.6),
                300
            ));
        }
    }

    #[test]
    fn an_overdue_build_does_not_pass_a_waiting_gate() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (job, gate, build) = (Sleeper::new(), Sleeper::new(), Sleeper::new());
        assert!(looks_overlapping(root, &job, "a", false, calm(), 100));
        enqueue(root, gate.pid(), "agent-fleet merge x", "/w", "", at(101)).unwrap();
        assert!(!looks_overlapping(
            root,
            &build,
            BUILD_SCOPE,
            true,
            calm(),
            200
        ));
    }

    #[test]
    fn the_merge_gate_goes_first_one_at_a_time_and_every_second_turn_at_most() {
        const GATE: &str = "/bin/agent-fleet merge o/r#1 abc";
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let w: Vec<Sleeper> = (0..5).map(|_| Sleeper::new()).collect();
        let jobs: Vec<Sleeper> = (0..5).map(|_| Sleeper::new()).collect();
        for (i, scope) in ["a", "b", GATE, GATE, "c"].into_iter().enumerate() {
            enqueue(root, w[i].pid(), scope, "/w", "", at(100 + i as i64)).unwrap();
        }
        // The gate passes the two older ordinary waiters.
        assert!(!pass(root, &w[0], "a", &jobs[0], calm(), 1000));
        assert!(pass(root, &w[2], GATE, &jobs[2], calm(), 1000));
        // The next turn is the oldest other waiter's, not the second gate's.
        assert!(!pass(root, &w[3], GATE, &jobs[3], calm(), 1100));
        assert!(pass(root, &w[0], "a", &jobs[0], calm(), 1100));
        // While one gate runs, the other waits its turn by age.
        assert!(!pass(root, &w[3], GATE, &jobs[3], calm(), 1200));
        assert!(pass(root, &w[1], "b", &jobs[1], calm(), 1200));
    }

    fn ticket(pid: u32, at: i64, scope: &str) -> Ticket {
        Ticket {
            pid,
            at,
            gate: is_gate(scope),
            scope: Some(scope.into()),
            who: Some(format!("w{pid}")),
        }
    }

    /// #2979: the turn after a gate is for a job that asked before every waiting gate.
    #[test]
    fn after_a_gate_a_younger_job_does_not_pass_a_waiting_gate_and_an_older_one_does() {
        const GATE: &str = "agent-fleet merge x";
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(dir(root)).unwrap();
        std::fs::write(after_gate_path(root), "").unwrap();
        let goes = |waiting: &[Ticket]| {
            let (first, ceiling) = next(root, &rule(), 0.0, waiting, 900, false);
            (first.unwrap().pid, ceiling)
        };
        let raised = rule().max_load_per_core + GATE_OVER_LOAD;
        let usual = rule().max_load_per_core;
        assert_eq!(
            goes(&[ticket(1, 100, GATE), ticket(2, 101, "a")]),
            (1, raised)
        );
        assert_eq!(
            goes(&[ticket(2, 99, "a"), ticket(1, 100, GATE)]),
            (2, usual)
        );
        // Asked in the same second, the pid says who was first.
        assert_eq!(
            goes(&[ticket(1, 100, GATE), ticket(2, 100, "a")]),
            (1, raised)
        );
        assert_eq!(
            goes(&[ticket(1, 100, "a"), ticket(2, 100, GATE)]),
            (1, usual)
        );
        // Older than one waiting gate is not enough.
        let between = [
            ticket(1, 100, GATE),
            ticket(2, 101, "a"),
            ticket(3, 102, GATE),
        ];
        assert_eq!(goes(&between), (1, raised));
        // With no gate waiting the oldest goes.
        assert_eq!(
            goes(&[ticket(1, 100, "a"), ticket(2, 101, "b")]),
            (1, usual)
        );
    }

    /// Each round one job runs and ends, and another gate asks: a job waits for the gates that
    /// asked before it and for one of those after it at most.
    #[test]
    fn gates_back_to_back_starve_no_older_job_over_many_rounds() {
        const GATE: &str = "agent-fleet merge x";
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let w: Vec<Sleeper> = (0..12).map(|_| Sleeper::new()).collect();
        let job = Sleeper::new();
        let scope = |i: usize| match i {
            2 => "a",
            5 => "b",
            _ => GATE,
        };
        let ask = |i: usize| {
            enqueue(root, w[i].pid(), scope(i), "/w", "", at(100 + i as i64)).unwrap();
        };
        (0..6).for_each(ask);
        let mut left: Vec<usize> = (0..6).collect();
        let mut went = Vec::new();
        for round in 0..8 {
            let s = 200 + 10 * round as i64;
            let i = *left
                .iter()
                .find(|i| pass(root, &w[**i], scope(**i), &job, calm(), s))
                .unwrap();
            assert_eq!(after_gate_path(root).exists(), scope(i) == GATE, "{i}");
            std::fs::remove_file(dir(root).join("running").join(job.pid().to_string())).unwrap();
            left.retain(|l| *l != i);
            went.push(i);
            if round < 6 {
                ask(6 + round);
                left.push(6 + round);
            }
        }
        assert_eq!(went, [0, 1, 2, 3, 4, 5, 6, 7]);
    }

    /// While a gate runs, the one that waits has no turn for being a gate, only the order's.
    #[test]
    fn beside_a_running_gate_the_turn_after_it_goes_by_the_order() {
        const GATE: &str = "agent-fleet merge x";
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (w, job) = (Sleeper::new(), Sleeper::new());
        assert!(pass(root, &w, GATE, &job, calm(), 100));
        assert!(after_gate_path(root).exists());
        let waiting = [ticket(1, 100, GATE), ticket(2, 101, "a")];
        let goes = || {
            let (first, ceiling) = next(root, &rule(), 0.0, &waiting, 200, false);
            (first.unwrap().pid, ceiling)
        };
        let usual = rule().max_load_per_core;
        assert_eq!(goes(), (1, usual));
        let placed = Rank {
            class: Class::Work,
            place: Some(0),
        };
        priority::store(root, "i", &Ranks::from([("w2".into(), placed)])).unwrap();
        assert_eq!(goes(), (2, usual));
    }

    #[test]
    fn after_a_gate_a_builds_ticket_goes_by_its_age_and_last_where_builds_go_last() {
        const GATE: &str = "agent-fleet merge x";
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(dir(root)).unwrap();
        std::fs::write(after_gate_path(root), "").unwrap();
        let last = Rule {
            update_last: true,
            ..ONE_AT_A_TIME
        };
        assert!(last.builds_last());
        let goes = |rule: &Rule, build_at, held| {
            let waiting = [ticket(1, build_at, BUILD_SCOPE), ticket(2, 100, GATE)];
            let now = 100 + RELEASE_AFTER_S;
            next(root, rule, 0.0, &waiting, now, held).0.unwrap().pid
        };
        assert_eq!(goes(&rule(), 99, false), 1);
        assert_eq!(goes(&rule(), 101, false), 2);
        // With no memory for itself, or where builds go last, it has no turn at any age.
        assert_eq!(goes(&rule(), 99, true), 2);
        assert_eq!(goes(&last, 99, false), 2);
    }

    /// A waiter of an older binary takes its turn only as the oldest, so here it never asks:
    /// the oldest, which knows the gate goes first, must not yield to it for good.
    #[test]
    fn the_oldest_waiter_stops_yielding_to_one_that_does_not_take_its_turn() {
        const GATE: &str = "agent-fleet merge x";
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (old, older_binary, job) = (Sleeper::new(), Sleeper::new(), Sleeper::new());
        enqueue(root, old.pid(), "a", "/w", "", at(100)).unwrap();
        enqueue(root, older_binary.pid(), GATE, "/w", "", at(200)).unwrap();
        let me = waiter(old.pid(), "a", "/w");
        let pid = job.pid();
        let look = |s: i64| {
            take(root, &rule(), &me, &calm, &mut || Ok(pid), &|| at(s))
                .unwrap()
                .is_some()
        };
        assert!(!look(1000));
        assert!(!look(999 + PASSED_OVER_S));
        assert!(look(1000 + PASSED_OVER_S));
    }

    #[test]
    fn an_admission_starts_the_count_of_the_passed_over_waiter_anew() {
        const GATE: &str = "agent-fleet merge x";
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (old, gate, other, job) = (
            Sleeper::new(),
            Sleeper::new(),
            Sleeper::new(),
            Sleeper::new(),
        );
        enqueue(root, old.pid(), "a", "/w", "", at(100)).unwrap();
        enqueue(root, gate.pid(), GATE, "/w", "", at(200)).unwrap();
        // A job runs, so `last` stands.
        std::fs::create_dir_all(dir(root).join("running")).unwrap();
        let text = mark(other.pid(), "s", "/w", at(1), "t");
        std::fs::write(dir(root).join("running").join("1"), text).unwrap();
        let me = waiter(old.pid(), "a", "/w");
        let pid = job.pid();
        let look = |s: i64| {
            take(root, &rule(), &me, &calm, &mut || Ok(pid), &|| at(s))
                .unwrap()
                .is_some()
        };
        assert!(!look(1000));
        // Another job was admitted between two looks.
        std::fs::write(dir(root).join("last"), "900\n").unwrap();
        assert!(!look(1000 + PASSED_OVER_S));
        assert!(look(1000 + 2 * PASSED_OVER_S));
    }

    /// One job runs beside, and the load is over the usual ceiling (2.0) but under the gate's.
    #[test]
    fn the_merge_gate_starts_over_the_ceiling_and_back_to_back_gates_starve_nobody() {
        const GATE: &str = "agent-fleet merge x";
        let load = |load_per_core| Measure {
            cores: 16,
            load_per_core,
            ..calm()
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let w: Vec<Sleeper> = (0..5).map(|_| Sleeper::new()).collect();
        let jobs: Vec<Sleeper> = (0..5).map(|_| Sleeper::new()).collect();
        std::fs::create_dir_all(dir(root).join("running")).unwrap();
        let text = mark(w[4].pid(), "s", "/w", at(1), "t");
        std::fs::write(dir(root).join("running").join("1"), text).unwrap();
        enqueue(root, w[0].pid(), "a", "/w", "", at(1000)).unwrap();
        for (i, gate) in (1..).zip(&w[1..4]) {
            enqueue(root, gate.pid(), GATE, "/w", "", at(1000 + i)).unwrap();
        }
        let ends = |i: usize| {
            std::fs::remove_file(dir(root).join("running").join(jobs[i].pid().to_string())).unwrap()
        };
        let said = |l: f64, s: i64| list(root, &rule(), &load(l), s).unwrap().pop().unwrap();
        assert!(said(3.0, 1100).contains("under 3.00 needed (the merge gate's higher limit)"));
        assert!(!pass(root, &w[1], GATE, &jobs[1], load(3.0), 1100));
        assert!(!pass(root, &w[0], "a", &jobs[0], load(2.5), 1100));
        assert!(pass(root, &w[1], GATE, &jobs[1], load(2.5), 1100));
        // A second gate does not use the higher ceiling while the first runs.
        assert!(!pass(root, &w[2], GATE, &jobs[2], load(2.5), 1200));
        ends(1);
        // After a gate, the load holds the other waiter: the next gate goes, not nobody.
        assert!(pass(root, &w[2], GATE, &jobs[2], load(2.5), 1300));
        ends(2);
        // Fifteen minutes in the queue: now the gates wait for it, and it for the load.
        let late = 1000 + RELEASE_AFTER_S;
        let held = said(2.5, late);
        assert!(held.ends_with("under 2.00 needed."), "{held}");
        assert!(!pass(root, &w[3], GATE, &jobs[3], load(2.5), late));
        assert!(!pass(root, &w[0], "a", &jobs[0], load(2.5), late));
        assert!(!pass(
            root,
            &w[3],
            GATE,
            &jobs[3],
            load(2.5),
            late + 2 * PASSED_OVER_S
        ));
        assert!(pass(root, &w[0], "a", &jobs[0], load(1.5), late + 200));
        assert!(pass(root, &w[3], GATE, &jobs[3], load(2.5), late + 300));
    }

    #[test]
    fn the_list_says_what_runs_who_waits_and_what_holds_the_next() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (a, b, job) = (Sleeper::new(), Sleeper::new(), Sleeper::new());
        enqueue(root, a.pid(), "cargo test", "/w", "", at(100)).unwrap();
        enqueue(root, b.pid(), "cargo clippy", "/w", "", at(160)).unwrap();
        assert!(pass(root, &a, "cargo test", &job, calm(), 200));
        let said = |m: Measure| list(root, &rule(), &m, 230).unwrap();
        let lines = said(calm());
        assert_eq!(
            lines[0],
            format!("running 0m30s pid {}: cargo test", job.pid())
        );
        assert_eq!(
            lines[1],
            format!("waiting 1m10s pid {}: cargo clippy", b.pid())
        );
        assert!(
            lines[2].starts_with("The next one starts within"),
            "{lines:?}"
        );
        let soon = list(root, &rule(), &calm(), 201).unwrap();
        assert!(soon[2].contains("starts in 2 s:"), "{soon:?}");
        assert!(said(busy())[2].contains("less busy"));
        let low = Measure {
            pressed: true,
            on_battery: None,
            ..calm()
        };
        assert!(said(low)[2].contains("more memory is free"));
    }

    /// #2374: the host's next try may stand behind a merge gate for long.
    #[test]
    fn a_builds_place_is_kept_longer_than_another_waiters() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (build, test) = (Sleeper::new(), Sleeper::new());
        for (scope, pid) in [(BUILD_SCOPE, build.pid()), ("cargo test", test.pid())] {
            let ticket = enqueue(root, pid, scope, "/w", "", at(100)).unwrap();
            set_aside(root, &ticket, 200, 200);
        }
        prune(root, 200 + BUILD_PLACE_KEPT_S - 1);
        assert_eq!(kept_place(root, "cargo test", "/w"), None);
        assert_eq!(kept_place(root, BUILD_SCOPE, "/w"), Some(at(100)));
    }

    #[test]
    fn a_stopped_waiter_keeps_its_place_for_the_same_command_for_a_few_minutes() {
        for (back, scope, cwd, kept) in [
            (200 + PLACE_KEPT_S - 1, "cargo test", "/w", true),
            (200 + PLACE_KEPT_S, "cargo test", "/w", false),
            (210, "cargo test", "/other", false),
            (210, "cargo build", "/w", false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let (mut cut, younger) = (Sleeper::new(), Sleeper::new());
            let (again, job) = (Sleeper::new(), Sleeper::new());
            enqueue(root, cut.pid(), "cargo test", "/w", "", at(100)).unwrap();
            enqueue(root, younger.pid(), "b", "/w", "", at(150)).unwrap();
            let low = Measure {
                pressed: true,
                on_battery: None,
                ..calm()
            };
            // Its last look, long after it queued: the five minutes count from here.
            let last = waiter(cut.pid(), "cargo test", "/w");
            take(root, &rule(), &last, &move || low, &mut not_now(), &|| {
                at(200)
            })
            .unwrap();
            cut.stop();
            // Set aside, it blocks nobody.
            let me = waiter(younger.pid(), "b", "/w");
            let pid = job.pid();
            take(root, &rule(), &me, &move || low, &mut not_now(), &|| {
                at(200)
            })
            .unwrap();
            assert_eq!(tickets(root).len(), 1);
            take(
                root,
                &rule(),
                &waiter(again.pid(), scope, cwd),
                &move || low,
                &mut || Ok(pid),
                &|| at(back),
            )
            .unwrap();
            let first = tickets(root)[0].pid;
            assert_eq!(first == again.pid(), kept, "{back} {scope} {cwd}");
        }
    }

    /// With nobody else queued, the retry's own pass is the first to find the dead ticket.
    #[test]
    fn a_lone_waiters_place_is_gone_an_hour_after_it_ended() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (mut cut, again, job) = (Sleeper::new(), Sleeper::new(), Sleeper::new());
        enqueue(root, cut.pid(), "cargo test", "/w", "", at(100)).unwrap();
        cut.stop();
        let low = Measure {
            pressed: true,
            on_battery: None,
            ..calm()
        };
        let pid = job.pid();
        let me = waiter(again.pid(), "cargo test", "/w");
        // Past the 15 minutes of the old place, so keeping it would pass the memory floor.
        let ran = take(root, &rule(), &me, &move || low, &mut || Ok(pid), &|| {
            at(3700)
        });
        assert_eq!(ran.unwrap(), None);
        assert_eq!(tickets(root)[0].at, 3700);
    }

    #[test]
    fn the_merge_gate_keeps_the_memory_floor() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (old, gate, job) = (Sleeper::new(), Sleeper::new(), Sleeper::new());
        enqueue(root, old.pid(), "a", "/w", "", at(100)).unwrap();
        enqueue(root, gate.pid(), "agent-fleet merge x", "/w", "", at(200)).unwrap();
        let low = Measure {
            pressed: true,
            on_battery: None,
            ..calm()
        };
        assert!(!pass(root, &gate, "agent-fleet merge x", &job, low, 300));
        // After 15 minutes the oldest goes, as without a gate.
        assert!(pass(root, &old, "a", &job, low, 100 + RELEASE_AFTER_S));
    }

    /// Ten waiters on an idle machine whose figures do not move, one look each, 3 s apart, and
    /// one more look once the first jobs have had a minute to show: how many got in of each.
    fn burst(cores: u32, total_gib: u64, free_gib: u64) -> (usize, bool) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let rule = Rule {
            min_battery: 30,
            update_last: false,
            max_load_per_core: 1.5,
            min_memory_free: crate::fleet_config::disk_floor_bytes(
                crate::fleet_config::DEFAULT_MIN_MEMORY_FREE_GB,
            ),
        };
        let m = Measure {
            cores,
            load_per_core: 0.0,
            memory_total: total_gib << 30,
            memory_free: Some(free_gib << 30),
            ..calm()
        };
        let waiters: Vec<Sleeper> = (0..10).map(|_| Sleeper::new()).collect();
        for (i, w) in waiters.iter().enumerate() {
            enqueue(root, w.pid(), "a", "/w", "", at(950 + i as i64)).unwrap();
        }
        let look = |w: &Sleeper, s: i64| {
            let pid = w.pid();
            let me = waiter(pid, "a", "/w");
            take(root, &rule, &me, &move || m, &mut || Ok(pid), &|| at(s))
                .unwrap()
                .is_some()
        };
        let mut next = waiters.iter();
        let mut in_at_once = 0;
        let mut held = None;
        for (i, w) in next.by_ref().enumerate() {
            if !look(w, 1000 + 3 * i as i64) {
                held = Some(w);
                break;
            }
            in_at_once += 1;
        }
        let later = held.is_some_and(|w| look(w, 1100));
        (in_at_once, later)
    }

    /// #2224: what a job just admitted has not shown yet is counted, in place of a fixed gap.
    #[test]
    fn a_burst_of_waiters_gets_in_as_far_as_the_jobs_just_started_leave_room() {
        // 16 cores at 1.5: 24 of load, 3 for each fresh job. Memory is plenty.
        assert_eq!(burst(16, 62, 55), (8, true));
        // 8 cores, 16 GB, 14 free: two, under what the 20 s gap let in in a minute (4).
        let (small, later) = burst(8, 16, 14);
        assert!((2..=4).contains(&small) && later, "{small}");
        // Memory: 5 GB for each fresh job and for the one about to start; the first on an
        // empty queue goes by the floor alone.
        assert_eq!(burst(64, 62, 30).0, 5);
        assert_eq!(burst(64, 62, 11).0, 1);
        // Under the floor: none.
        assert_eq!(burst(16, 62, 1).0, 0);
    }

    #[test]
    fn two_admissions_are_three_seconds_apart() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (a, b) = (Sleeper::new(), Sleeper::new());
        assert!(pass(root, &a, "a", &a, calm(), 1000));
        assert!(!pass(root, &b, "b", &b, calm(), 999 + QUEUE_GAP_S));
        assert!(pass(root, &b, "b", &b, calm(), 1000 + QUEUE_GAP_S));
    }

    #[test]
    fn waiters_run_one_after_another_while_the_machine_is_busy() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (w1, w2, w3) = (Sleeper::new(), Sleeper::new(), Sleeper::new());
        enqueue(root, w1.pid(), "a", "/w", "", at(100)).unwrap();
        enqueue(root, w2.pid(), "b", "/w", "", at(200)).unwrap();
        enqueue(root, w3.pid(), "c", "/w", "", at(300)).unwrap();
        // A younger waiter is never admitted over an older one.
        assert_eq!(
            take(
                root,
                &rule(),
                &waiter(w3.pid(), "c", "/w"),
                &busy,
                &mut not_now(),
                &|| at(400)
            )
            .unwrap(),
            None
        );
        // The oldest is admitted at once onto an idle machine, however busy it reads.
        let mut j1 = Sleeper::new();
        assert_eq!(
            take(
                root,
                &rule(),
                &waiter(w1.pid(), "a", "/w"),
                &busy,
                &mut || Ok(j1.pid()),
                &|| at(400)
            )
            .unwrap(),
            Some(j1.pid())
        );
        // While that job runs and the load is over the ceiling, nobody else goes.
        for (w, s) in [(w2.pid(), "b"), (w3.pid(), "c")] {
            assert_eq!(
                take(
                    root,
                    &rule(),
                    &waiter(w, s, "/w"),
                    &busy,
                    &mut not_now(),
                    &|| at(500)
                )
                .unwrap(),
                None
            );
        }
        // Its end frees the next place, oldest first.
        j1.stop();
        let mut j2 = Sleeper::new();
        assert_eq!(
            take(
                root,
                &rule(),
                &waiter(w2.pid(), "b", "/w"),
                &busy,
                &mut || Ok(j2.pid()),
                &|| at(600)
            )
            .unwrap(),
            Some(j2.pid())
        );
        assert_eq!(
            take(
                root,
                &rule(),
                &waiter(w3.pid(), "c", "/w"),
                &busy,
                &mut not_now(),
                &|| at(700)
            )
            .unwrap(),
            None
        );
        j2.stop();
        let mut j3 = Sleeper::new();
        assert_eq!(
            take(
                root,
                &rule(),
                &waiter(w3.pid(), "c", "/w"),
                &busy,
                &mut || Ok(j3.pid()),
                &|| at(800)
            )
            .unwrap(),
            Some(j3.pid())
        );
        j3.stop();
    }

    #[test]
    fn the_first_job_waits_for_memory_and_one_goes_after_15_minutes() {
        let floor = Rule {
            update_last: false,
            max_load_per_core: 2.0,
            min_memory_free: 100,
            min_battery: 30,
        };
        let short = || Measure {
            memory_free: Some(99),
            ..calm()
        };
        let swapped = || Measure {
            swap_used: 90,
            swap_total: 100,
            ..calm()
        };
        for low in [&short as &dyn Fn() -> Measure, &swapped] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let (w1, w2) = (Sleeper::new(), Sleeper::new());
            let (one, two) = (waiter(w1.pid(), "a", "/w"), waiter(w2.pid(), "b", "/w"));
            enqueue(root, one.pid, "a", "/w", "", at(100)).unwrap();
            enqueue(root, two.pid, "b", "/w", "", at(100)).unwrap();
            // Equal ages: the lower pid heads the queue.
            let (one, two) = if one.pid < two.pid {
                (one, two)
            } else {
                (two, one)
            };
            let none = take(root, &floor, &one, low, &mut not_now(), &|| at(999));
            assert_eq!(none.unwrap(), None);
            let mut job = Sleeper::new();
            let got = take(root, &floor, &one, low, &mut || Ok(job.pid()), &|| at(1000));
            assert_eq!(got.unwrap(), Some(job.pid()));
            // One only: the next one, as old, waits while that job runs.
            let none = take(root, &floor, &two, low, &mut not_now(), &|| at(2000));
            assert_eq!(none.unwrap(), None);
            job.stop();
            let next = Sleeper::new();
            let got = take(root, &floor, &two, low, &mut || Ok(next.pid()), &|| {
                at(2000)
            });
            assert_eq!(got.unwrap(), Some(next.pid()));
        }
    }

    #[test]
    fn full_swap_counts_only_while_little_memory_is_available() {
        let floor = Rule {
            update_last: false,
            max_load_per_core: 2.0,
            min_memory_free: 10,
            min_battery: 30,
        };
        let full = |free| Measure {
            memory_free: Some(free),
            memory_total: 100,
            swap_used: 90,
            swap_total: 100,
            ..calm()
        };
        // Much available: admitted at once.
        let tmp = tempfile::tempdir().unwrap();
        let (w, job) = (Sleeper::new(), Sleeper::new());
        let me = waiter(w.pid(), "a", "/w");
        let roomy = || full(80);
        let got = take(
            tmp.path(),
            &floor,
            &me,
            &roomy,
            &mut || Ok(job.pid()),
            &|| at(1000),
        );
        assert_eq!(got.unwrap(), Some(job.pid()));
        assert!(!full(25).under_floor(&floor), "a quarter is enough");
        // macOS: full swap says nothing, the floor of available memory still holds.
        let mac = |free| Measure {
            swap_counts: false,
            ..full(free)
        };
        assert!(!mac(24).under_floor(&floor));
        assert!(mac(9).under_floor(&floor));
        // The system's own word counts whatever is free.
        let pressed = Measure {
            pressed: true,
            on_battery: None,
            ..mac(80)
        };
        assert!(pressed.under_floor(&floor));
        assert!(
            pressed
                .why(&floor)
                .contains("the system says memory is short")
        );
        // Little available: it waits, its 15 minutes at most, and says why.
        let tmp = tempfile::tempdir().unwrap();
        let (w, job) = (Sleeper::new(), Sleeper::new());
        let me = waiter(w.pid(), "a", "/w");
        let short = || full(24);
        enqueue(tmp.path(), me.pid, "a", "/w", "", at(100)).unwrap();
        let none = take(tmp.path(), &floor, &me, &short, &mut not_now(), &|| at(999));
        assert_eq!(none.unwrap(), None);
        let why = full(24).why(&floor);
        assert!(
            why.contains("swap 90% full") && why.contains("after 15 minutes"),
            "{why}"
        );
        let got = take(
            tmp.path(),
            &floor,
            &me,
            &short,
            &mut || Ok(job.pid()),
            &|| at(1000),
        );
        assert_eq!(got.unwrap(), Some(job.pid()));
    }

    #[test]
    fn swap_under_nearly_full_is_not_under_the_floor() {
        let m = Measure {
            swap_used: 89,
            swap_total: 100,
            ..calm()
        };
        assert!(!m.under_floor(&rule()));
    }

    /// A gate goes by the pull request it merges, another waiter by its agent.
    #[test]
    fn waiters_go_in_the_one_order_and_by_age_without_ranks() {
        let ticket = |pid, at, scope: &str, who: &str| Ticket {
            pid,
            at,
            gate: is_gate(scope),
            scope: Some(scope.to_string()),
            who: Some(who.to_string()),
        };
        let waiting = [
            ticket(1, 100, "cargo test", "agent:h/s/a"),
            ticket(2, 110, "cargo test", "agent:h/s/b"),
            ticket(3, 120, "agent-fleet merge o/r#1", "agent:h/s/m"),
            ticket(4, 130, "agent-fleet merge O/R#2", "agent:h/s/m"),
        ];
        let order = |ranks: &Ranks| {
            let out = ordered(&waiting, ranks, 140, false);
            out.iter().map(|t| t.pid).collect::<Vec<_>>()
        };
        assert_eq!(order(&Ranks::new()), [3, 4, 1, 2]);
        let at = |place| Rank {
            class: Class::Work,
            place: Some(place),
        };
        let ranks = Ranks::from([
            ("agent:h/s/b".to_string(), at(0)),
            ("o/r#2".to_string(), at(5)),
        ]);
        assert_eq!(order(&ranks), [4, 3, 2, 1]);
    }

    /// An old job with no place behind younger ones with a place is not kept behind the gates:
    /// after a gate it is the oldest that goes, and its age is the one asked.
    #[test]
    fn after_a_gate_the_oldest_job_goes_also_with_no_place_in_the_order() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ticket = |pid, at, gate: bool, who: &str| Ticket {
            pid,
            at,
            gate,
            scope: Some(
                if gate {
                    "agent-fleet merge o/r#1"
                } else {
                    "cargo test"
                }
                .into(),
            ),
            who: Some(who.into()),
        };
        let waiting = [
            ticket(1, 100, false, "old"),
            ticket(2, 800, false, "placed"),
            ticket(3, 810, true, "m"),
        ];
        let placed = Rank {
            class: Class::Work,
            place: Some(0),
        };
        priority::store(root, "i", &Ranks::from([("placed".into(), placed)])).unwrap();
        std::fs::write(after_gate_path(root), "").unwrap();
        let goes = |load, now| {
            next(root, &rule(), load, &waiting, now, false)
                .0
                .unwrap()
                .pid
        };
        assert_eq!(goes(0.0, 900), 1);
        // Over the load the gate goes, until the oldest has waited long enough.
        assert_eq!(goes(2.5, 99 + RELEASE_AFTER_S), 3);
        assert_eq!(goes(2.5, 100 + RELEASE_AFTER_S), 1);
    }

    #[test]
    fn the_oldest_ticket_goes_first_not_the_first_to_check() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (w1, w2) = (Sleeper::new(), Sleeper::new());
        enqueue(root, w1.pid(), "a", "/w", "", at(300)).unwrap();
        enqueue(root, w2.pid(), "b", "/w", "", at(100)).unwrap();
        // w1 checks first, but w2's ticket is older.
        assert_eq!(
            take(
                root,
                &rule(),
                &waiter(w1.pid(), "a", "/w"),
                &calm,
                &mut not_now(),
                &|| at(400)
            )
            .unwrap(),
            None
        );
        let j = Sleeper::new();
        assert_eq!(
            take(
                root,
                &rule(),
                &waiter(w2.pid(), "b", "/w"),
                &calm,
                &mut || Ok(j.pid()),
                &|| at(400)
            )
            .unwrap(),
            Some(j.pid())
        );
    }

    /// #1225: a stepped clock moves the start as a time of day; the boot identity does not.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_stepped_clock_does_not_take_a_live_job_for_dead() {
        let job = Sleeper::new();
        let id = crate::scan::boot_identity(job.pid()).unwrap();
        assert!(!crate::scan::gone(job.pid(), Some(1), Some(&id)));
        assert!(crate::scan::gone(
            job.pid(),
            Some(1),
            Some("another-boot 1")
        ));
        assert!(
            crate::scan::gone(job.pid(), Some(1), None),
            "an older mark has only the time"
        );
    }

    #[test]
    fn a_dead_or_reused_ticket_is_pruned_and_the_dir_goes_with_the_last_job() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (w, other, reused) = (Sleeper::new(), Sleeper::new(), Sleeper::new());
        let wdir = waiting_dir(root);
        std::fs::create_dir_all(&wdir).unwrap();
        // A pid nothing runs, and an older ticket for another live pid claiming another
        // process start: unpruned, it would head the queue.
        let dead = wdir.join("100.222222222");
        std::fs::write(&dead, "222222222\nx\n/w\n\n").unwrap();
        let stale = wdir.join(format!("200.{}", other.pid()));
        std::fs::write(&stale, format!("{}\nx\n/w\n1\n", other.pid())).unwrap();
        // A running mark for a live pid that started after its admission: unpruned, it would
        // be a job running, and this rule admits nothing beyond the first.
        let rdir = dir(root).join("running");
        std::fs::create_dir_all(&rdir).unwrap();
        let ghost = rdir.join(reused.pid().to_string());
        std::fs::write(&ghost, format!("{}\nx\n/w\n1\n150\n", reused.pid())).unwrap();
        enqueue(root, w.pid(), "a", "/w", "", at(400)).unwrap();
        let mut j = Sleeper::new();
        let one_at_a_time = Rule {
            update_last: false,
            max_load_per_core: 0.0,
            min_memory_free: 0,
            min_battery: 30,
        };
        assert_eq!(
            take(
                root,
                &one_at_a_time,
                &waiter(w.pid(), "a", "/w"),
                &calm,
                &mut || Ok(j.pid()),
                &|| at(500),
            )
            .unwrap(),
            Some(j.pid()),
            "neither the reused ticket nor the reused mark holds the queue"
        );
        assert!(!dead.exists(), "a gone pid's ticket is pruned");
        assert!(!stale.exists(), "a reused pid's ticket is pruned");
        assert!(!ghost.exists(), "a reused pid's running mark is pruned");
        assert_eq!(tickets(root).len(), 0, "the admitted waiter's ticket went");
        // The dir lives while the job does; when it dies the next pass takes it down.
        assert!(dir(root).is_dir());
        j.stop();
        prune(root, Utc::now().timestamp());
        assert!(!dir(root).exists(), "no live job: the lock dir goes");
    }

    #[test]
    fn critical_memory_admits_nothing_beyond_the_first_job() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let rule = Rule {
            update_last: false,
            max_load_per_core: 2.0,
            min_memory_free: 1_000_000_000,
            min_battery: 30,
        };
        let (w1, w2) = (Sleeper::new(), Sleeper::new());
        let j1 = Sleeper::new();
        enqueue(root, w1.pid(), "a", "/w", "", at(100)).unwrap();
        enqueue(root, w2.pid(), "b", "/w", "", at(200)).unwrap();
        let tight = || Measure {
            memory_free: Some(1),
            ..calm()
        };
        assert_eq!(
            take(
                root,
                &rule,
                &waiter(w1.pid(), "a", "/w"),
                &calm,
                &mut || Ok(j1.pid()),
                &|| at(1000)
            )
            .unwrap(),
            Some(j1.pid())
        );
        // A calm machine with critical memory takes no second job.
        assert_eq!(
            take(
                root,
                &rule,
                &waiter(w2.pid(), "b", "/w"),
                &tight,
                &mut not_now(),
                &|| at(2000)
            )
            .unwrap(),
            None
        );
        // A machine that cannot say is not condemned: the load and spacing still decide.
        let mut j2 = Sleeper::new();
        let unknown = || Measure {
            memory_free: None,
            ..calm()
        };
        assert_eq!(
            take(
                root,
                &rule,
                &waiter(w2.pid(), "b", "/w"),
                &unknown,
                &mut || Ok(j2.pid()),
                &|| at(2000)
            )
            .unwrap(),
            Some(j2.pid())
        );
        j2.stop();
    }

    #[test]
    fn the_host_reports_the_dir_as_a_resource() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (w, j) = (Sleeper::new(), Sleeper::new());
        take(
            root,
            &rule(),
            &waiter(w.pid(), "cargo test", "/w/a"),
            &calm,
            &mut || Ok(j.pid()),
            &|| at(100),
        )
        .unwrap();
        let w2 = Sleeper::new();
        enqueue(root, w2.pid(), "ui-shots", "/w/b", "", at(200)).unwrap();
        let lock = crate::scan::read_lock(&dir(root));
        let holder = lock.holder.as_ref().unwrap();
        assert_eq!(holder.pid(), j.pid());
        assert_eq!(holder.scope(), Some("cargo test"));
        assert_eq!(lock.waiting.len(), 1);
        assert_eq!(lock.waiting[0].pid(), w2.pid());
        assert_eq!(lock.waiting[0].scope(), Some("ui-shots"));
        // Diffed into the wire shape: a take and a wait.
        let changes = crate::scan::lock_changes(None, &lock);
        assert!(matches!(changes[0], crate::scan::LockChange::ReleasedAll));
        assert!(matches!(changes[1], crate::scan::LockChange::Taken(_)));
        assert!(matches!(changes[2], crate::scan::LockChange::Waiting(_)));
    }

    /// A pass re-seats `owner` before it decides, so a pass that admits nobody still moves
    /// the holder off a job that died.
    #[test]
    fn a_pass_that_admits_nobody_still_reseats_the_owner_off_a_dead_job() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (w1, w2, w3) = (Sleeper::new(), Sleeper::new(), Sleeper::new());
        let (mut a, b) = (Sleeper::new(), Sleeper::new());
        let take1 = take(
            root,
            &rule(),
            &waiter(w1.pid(), "a", "/w"),
            &calm,
            &mut || Ok(a.pid()),
            &|| at(100),
        );
        assert_eq!(take1.unwrap(), Some(a.pid()));
        let take2 = take(
            root,
            &rule(),
            &waiter(w2.pid(), "b", "/w"),
            &calm,
            &mut || Ok(b.pid()),
            &|| at(200),
        );
        assert_eq!(take2.unwrap(), Some(b.pid()));
        let owner = || std::fs::read_to_string(dir(root).join("owner")).unwrap();
        assert_eq!(owner().trim(), a.pid().to_string());
        a.stop();
        let take3 = take(
            root,
            &rule(),
            &waiter(w3.pid(), "c", "/w"),
            &busy,
            &mut not_now(),
            &|| at(300),
        );
        assert_eq!(take3.unwrap(), None);
        assert_eq!(owner().trim(), b.pid().to_string(), "the live job holds");
    }

    /// `run --heavy --detach`: the spawn runs inside the admission, the mark names the
    /// detached session leader, and `release` — a failed `proc.detached` record — drops it.
    #[test]
    fn a_detached_job_is_seated_under_its_own_pid_and_release_drops_it() {
        use std::os::unix::process::CommandExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let w = Sleeper::new();
        let mut c = Command::new("sleep");
        c.arg("30");
        // SAFETY: setsid is async-signal-safe and touches no memory of this process.
        unsafe {
            c.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = None;
        let mut spawn_it = || {
            let ch = c.spawn()?;
            let pid = ch.id();
            child = Some(ch);
            Ok(pid)
        };
        let r = take(
            root,
            &rule(),
            &waiter(w.pid(), "d", "/w"),
            &calm,
            &mut spawn_it,
            &|| at(100),
        );
        let mut child = child.expect("spawned inside the admission");
        let pid = child.id();
        assert_eq!(r.unwrap(), Some(pid));
        assert_eq!(
            unsafe { libc::getsid(pid as i32) },
            pid as i32,
            "its own session"
        );
        assert!(dir(root).join("running").join(pid.to_string()).is_file());
        assert_eq!(
            std::fs::read_to_string(dir(root).join("owner"))
                .unwrap()
                .trim(),
            pid.to_string()
        );
        assert_eq!(tickets(root).len(), 0, "the waiter's ticket went");
        release(root, pid).unwrap();
        assert!(
            !dir(root).exists(),
            "its seat was the last: the lock dir goes"
        );
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn release_drops_a_running_mark_and_reseats_the_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (w, j1) = (Sleeper::new(), Sleeper::new());
        take(
            root,
            &rule(),
            &waiter(w.pid(), "a", "/w"),
            &calm,
            &mut || Ok(j1.pid()),
            &|| at(100),
        )
        .unwrap();
        let j2 = Sleeper::new();
        let w2 = Sleeper::new();
        take(
            root,
            &rule(),
            &waiter(w2.pid(), "b", "/w"),
            &calm,
            &mut || Ok(j2.pid()),
            &|| at(200),
        )
        .unwrap();
        assert_eq!(
            line(&dir(root).join("owner"), 0)
                .unwrap()
                .parse::<u32>()
                .ok(),
            Some(j1.pid()),
            "the oldest running job holds the lock"
        );
        release(root, j1.pid()).unwrap();
        assert_eq!(
            line(&dir(root).join("owner"), 0)
                .unwrap()
                .parse::<u32>()
                .ok(),
            Some(j2.pid()),
            "the seat moves to the next-oldest"
        );
        release(root, j2.pid()).unwrap();
        assert!(!dir(root).exists(), "no job running: the lock dir goes");
    }

    /// A flock that did nothing would let a second pass read the queue while the first is
    /// inside `register`: its older ticket heads the queue and `running/` is still empty, so
    /// both would go. The first pass waits in `register` for the second to finish; under the
    /// lock the second cannot, so the first gives up waiting and the second finds a job running.
    #[test]
    fn a_pass_admitting_a_job_holds_off_every_other_pass() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // No load is under this ceiling: a job beyond the first is never admitted.
        let rule = &Rule {
            update_last: false,
            max_load_per_core: 0.0,
            min_memory_free: 0,
            min_battery: 30,
        };
        let (a, b) = (Sleeper::new(), Sleeper::new());
        let (pa, pb) = (a.pid(), b.pid());
        let (in_register, entered) = std::sync::mpsc::channel();
        let (b_done, b_finished) = std::sync::mpsc::channel();
        let (ra, rb) = std::thread::scope(|s| {
            let ha = s.spawn(move || {
                let mut register = || {
                    in_register.send(()).unwrap();
                    let _ = b_finished.recv_timeout(std::time::Duration::from_millis(500));
                    Ok(pa)
                };
                take(
                    root,
                    rule,
                    &waiter(pa, "a", "/w"),
                    &calm,
                    &mut register,
                    &|| at(200),
                )
            });
            entered.recv().unwrap();
            let hb = s.spawn(move || {
                // An older ticket than a's: heads the queue the moment it is written.
                let r = take(
                    root,
                    rule,
                    &waiter(pb, "b", "/w"),
                    &calm,
                    &mut || Ok(pb),
                    &|| at(100),
                );
                let _ = b_done.send(());
                r
            });
            (ha.join().unwrap(), hb.join().unwrap())
        });
        assert_eq!(ra.unwrap(), Some(pa));
        assert_eq!(
            rb.unwrap(),
            None,
            "b ran after a's pass and found a job running"
        );
        assert_eq!(running(root).len(), 1, "one job seated");
    }

    /// A seat that cannot be written stops the job it was for: no mark, no ticket, no
    /// stray process left running unrecorded.
    #[test]
    fn a_seat_write_that_fails_stops_the_job_and_leaves_no_mark_or_ticket() {
        use std::os::unix::process::ExitStatusExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let w = Sleeper::new();
        let mut job = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = job.id();
        let rdir = dir(root).join("running");
        let mut register = || {
            // The job runs; then its mark's dir turns into a file, so the mark write fails.
            std::fs::remove_dir_all(&rdir).unwrap();
            std::fs::write(&rdir, "").unwrap();
            Ok(pid)
        };
        let r = take(
            root,
            &rule(),
            &waiter(w.pid(), "a", "/w"),
            &calm,
            &mut register,
            &|| at(100),
        );
        assert!(r.is_err(), "{r:?}");
        assert_eq!(
            job.wait().unwrap().signal(),
            Some(libc::SIGKILL),
            "job stopped"
        );
        assert!(!rdir.join(pid.to_string()).exists(), "no mark");
        assert_eq!(tickets(root).len(), 0, "the ticket went");
    }

    /// A clock stepped back puts `last` ahead of now: that reads as spaced, not as a wall the
    /// queue sits behind until real time catches up.
    #[test]
    fn a_last_admission_ahead_of_the_clock_reads_as_spaced() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (w1, w2) = (Sleeper::new(), Sleeper::new());
        let (j1, j2) = (Sleeper::new(), Sleeper::new());
        enqueue(root, w1.pid(), "a", "/w", "", at(400)).unwrap();
        enqueue(root, w2.pid(), "b", "/w", "", at(450)).unwrap();
        let w1_ = waiter(w1.pid(), "a", "/w");
        let take1 = take(root, &rule(), &w1_, &calm, &mut || Ok(j1.pid()), &|| {
            at(500)
        });
        assert_eq!(take1.unwrap(), Some(j1.pid()));
        // Now the clock reads 100: `last` (500) is in the future, and j1 still runs.
        let w2_ = waiter(w2.pid(), "b", "/w");
        let take2 = take(root, &rule(), &w2_, &calm, &mut || Ok(j2.pid()), &|| {
            at(100)
        });
        assert_eq!(take2.unwrap(), Some(j2.pid()));
    }

    /// A `run --heavy` inside an admitted job runs at once: its token names a live mark.
    /// Queued, it would wait for the job it is part of, which waits for it.
    #[test]
    fn a_token_inside_a_live_job_is_inside_and_no_other_is() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let w = Sleeper::new();
        let mut j = Sleeper::new();
        let me = Waiter {
            pid: w.pid(),
            scope: "gate",
            cwd: "/w",
            who: "",
            token: "01JOB",
            passed: Default::default(),
            overdue: false,
        };
        let r = take(root, &rule(), &me, &calm, &mut || Ok(j.pid()), &|| at(100));
        assert_eq!(r.unwrap(), Some(j.pid()));
        assert!(inside(root, "01JOB").unwrap(), "the job's own token");
        assert!(!inside(root, "01OTHER").unwrap(), "another token");
        assert!(!inside(root, "").unwrap(), "no token");
        j.stop();
        assert!(
            !inside(root, "01JOB").unwrap(),
            "a dead job's token holds nothing"
        );
    }

    #[test]
    fn data_root_answers_the_machine_root_for_every_layout() {
        assert_eq!(data_root(Path::new("/d"), "default"), PathBuf::from("/d"));
        assert_eq!(
            data_root(Path::new("/d/instances/inst"), "inst"),
            PathBuf::from("/d")
        );
        assert_eq!(
            data_root(Path::new("/custom"), "inst"),
            PathBuf::from("/custom")
        );
    }

    #[test]
    fn scope_is_one_line_and_cut_to_200_chars() {
        let cmd = vec!["a".to_string(), "b".to_string()];
        assert_eq!(scope(&cmd), "a b");
        let long = vec!["x".repeat(300)];
        assert_eq!(scope(&long).chars().count(), 200);
        assert_eq!(scope(&["a\nb".into()]), "a b");
    }

    /// #2472: on a low battery nothing starts, also not by waiting long or as a self-update's
    /// build; on AC, unread, or charged enough, the queue is as it was.
    #[test]
    fn a_low_battery_holds_every_job_and_nothing_else_does() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let job = Sleeper::new();
        let at_charge = |on_battery| Measure {
            on_battery,
            ..calm()
        };
        let low = at_charge(Some(29));
        assert!(!looks(root, &job, "cargo test", false, low, 100));
        assert!(!looks(
            root,
            &job,
            "cargo test",
            false,
            low,
            100 + RELEASE_AFTER_S
        ));
        assert!(low.why(&rule()).contains("min_battery_percent = 0"));
        // Only the queue asks the battery: an agent's return after a crash does not.
        assert!(room(&rule(), &at_charge(Some(5))).is_ok());
        for fine in [None, Some(30), Some(80)] {
            assert!(at_charge(fine).battery_low(&rule()).is_none(), "{fine:?}");
        }
        let off = Rule {
            min_battery: 0,
            ..rule()
        };
        assert!(at_charge(Some(1)).battery_low(&off).is_none());
        let build = Sleeper::new();
        let other = tempfile::tempdir().unwrap();
        assert!(ONE_AT_A_TIME.builds_last());
        assert!(!looks(other.path(), &build, BUILD_SCOPE, false, low, 100));
        assert!(looks(other.path(), &build, BUILD_SCOPE, false, calm(), 200));
    }

    #[test]
    fn the_battery_is_asked_once_for_all_in_half_a_minute() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("fleet/power.json");
        let asked = std::cell::Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            Some(crate::platform::Power {
                on_battery: true,
                percent: 12,
            })
        };
        for now in [100, 110, 129] {
            assert_eq!(on_battery(&file, now, ask), Some(12));
        }
        assert_eq!(asked.get(), 1);
        assert_eq!(on_battery(&file, 130, ask), Some(12));
        assert_eq!(asked.get(), 2);
        // One that cannot be read is on AC, and is not asked again at once either.
        assert_eq!(on_battery(&file, 200, || None), None);
        assert_eq!(on_battery(&file, 201, ask), None);
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn a_waiter_speaks_again_only_when_the_battery_comes_to_hold_it() {
        let mut said = Said::default();
        let spoke = [false, false, true, true, false, true].map(|b| said.again(b));
        assert_eq!(spoke, [true, false, true, false, false, false]);
    }
}
