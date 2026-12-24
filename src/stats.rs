//! Numbers about the fleet itself, read off the log: how fast doorbells land, how many are lost,
//! how far events lag, how steady and how heavy the host agents are. Pure, like the reducer.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::event::{
    ActorKind, AgentState, Body, DiskEntry, Event, HostStats, Known, MachineStats, MsgSent,
};
use crate::state::{State, TELL_DIGEST};
use crate::tell::MailState;

/// A doorbell still undelivered after this long counts as lost.
pub const LOST_AFTER_S: i64 = 600;
/// How often a host agent reports `host.health`.
pub const HEALTH_EVERY_S: i64 = 60;

/// Percentiles of a sample, in its unit.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Dist {
    pub n: usize,
    pub p50: u64,
    pub p90: u64,
    pub p99: u64,
    pub max: u64,
}

impl Dist {
    pub fn of(mut v: Vec<u64>) -> Self {
        if v.is_empty() {
            return Self::default();
        }
        v.sort_unstable();
        let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        Self {
            n: v.len(),
            p50: at(0.5),
            p90: at(0.9),
            p99: at(0.99),
            max: v[v.len() - 1],
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LogStats {
    pub window_s: i64,
    pub events: usize,
    pub by_type: BTreeMap<String, usize>,
    /// Hub arrival minus the writer's `ts`, in ms. Spooled events show up as the long tail.
    pub ingest_lag_ms: Dist,
    pub doorbells: Doorbells,
    pub presence: Presence,
    pub hosts: BTreeMap<String, HostReport>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Doorbells {
    pub sent: usize,
    pub delivered: usize,
    /// Read before its ring, so never delivered.
    #[serde(default)]
    pub read_unrung: usize,
    /// Undelivered, younger than `LOST_AFTER_S`.
    pub pending: usize,
    /// Undelivered for longer than `LOST_AFTER_S`.
    pub lost: usize,
    /// Not delivered, and the recipient is down now: not counted as lost.
    #[serde(default)]
    pub closed: usize,
    /// The `lost` tells, the oldest first.
    #[serde(default)]
    pub lost_tells: Vec<LostTell>,
    /// Delivered, but not on the first ring.
    pub retried: usize,
    /// `msg.sent` to `msg.delivered`, ms. This and the next two time rings: a tell delivered in a
    /// digest adds no sample.
    pub total_ms: Dist,
    /// `msg.sent` to the ring that worked: time spent waiting for the agent to be free, ms.
    pub wait_ms: Dist,
    /// That ring to the agent turning `working`, ms.
    pub react_ms: Dist,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LostTell {
    /// The id of the `msg.sent`.
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: String,
    pub text: String,
    pub since: DateTime<Utc>,
    pub why: String,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Presence {
    pub agents: usize,
    pub ups: usize,
    pub downs: usize,
    pub state_changes: usize,
    /// Changes into `unknown`: herdr could not tell what the agent is doing.
    pub unknown_states: usize,
    /// States that lasted under 5 s before the next change: flapping.
    pub flaps: usize,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HostReport {
    pub reports: usize,
    /// Reports expected over the part of the window since the host's first report.
    pub expected: usize,
    /// Longest silence between two reports (or since the last one), s.
    pub max_gap_s: i64,
    /// Times `uptime_s` went down between two reports.
    pub restarts: usize,
    pub last: Option<HostStats>,
}

/// One host's `host.health` reports: when, and the vitals if it sent them.
type Reports<'a> = Vec<(DateTime<Utc>, Option<&'a HostStats>)>;

fn ms(d: Duration) -> u64 {
    d.num_milliseconds().max(0) as u64
}

/// Why the tell the fold holds in `mail` has not reached `to`.
fn why_lost(state: &State, mail: &MailState, to: &str) -> String {
    match mail {
        MailState::Sent => match state.recipient(to) {
            None => format!("never rung: no agent holds the role {to}"),
            Some(id) => match state.agents.get(id) {
                None => "never rung: the hub has no such agent".into(),
                Some(a) => format!("never rung: the recipient is {:?}", a.state).to_lowercase(),
            },
        },
        MailState::Digested { .. } => "in a digest that has not been delivered".into(),
        MailState::DeadLettered { .. } => "handed to the coordinator as a dead letter".into(),
        _ => "closed without a delivery".into(),
    }
}

/// Stats over the events whose `ts` falls in the last `window` before `now`. `rows` are the log
/// in arrival order, each with its hub arrival time (unix ms). `state` is the fold of that log:
/// it says which tells it refused, and why one is still undelivered.
pub fn compute(
    rows: &[(Event, Option<i64>)],
    state: &State,
    now: DateTime<Utc>,
    window: Duration,
) -> LogStats {
    let from = now - window;
    let mut s = LogStats {
        window_s: window.num_seconds(),
        ..Default::default()
    };
    let mut lag = Vec::new();
    let mut sent: BTreeMap<&str, (&Event, &MsgSent)> = BTreeMap::new();
    // The tells each host digest stands for: they are delivered and read with it.
    let mut digests: BTreeMap<&str, &[String]> = BTreeMap::new();
    let mut down = BTreeSet::new();
    let (mut total, mut wait, mut react) = (Vec::new(), Vec::new(), Vec::new());
    let mut last_change: BTreeMap<&str, DateTime<Utc>> = BTreeMap::new();
    let mut agents = BTreeSet::new();
    let mut health: BTreeMap<&str, Reports> = BTreeMap::new();
    for (e, at) in rows {
        // Who is down now, whenever they went.
        match &e.body {
            Body::Known(Known::AgentUp(a)) => {
                down.remove(a.agent.as_str());
            }
            Body::Known(Known::AgentDown(a)) => {
                down.insert(a.agent.as_str());
            }
            _ => {}
        }
        if e.ts < from {
            continue;
        }
        s.events += 1;
        if let Some(at) = at {
            lag.push((*at - e.ts.timestamp_millis()).max(0) as u64);
        }
        let Body::Known(k) = &e.body else {
            *s.by_type.entry("unknown".into()).or_default() += 1;
            continue;
        };
        *s.by_type.entry(k.type_name().into()).or_default() += 1;
        match k {
            Known::MsgSent(m) => {
                s.doorbells.sent += 1;
                sent.insert(&e.id, (e, m));
                if m.kind == TELL_DIGEST && e.actor.kind == ActorKind::Host {
                    digests.insert(&e.id, &m.closes);
                }
            }
            Known::MsgDelivered(d) => {
                let Some(re) = e.re.as_deref() else {
                    continue;
                };
                // Closed unrung (a stale status report): no ring happened to time.
                if d.attempts == Some(0) {
                    sent.remove(re);
                    continue;
                }
                let batched = digests.get(re).copied().unwrap_or_default();
                for id in std::iter::once(re).chain(batched.iter().map(String::as_str)) {
                    let Some((tell, _)) = sent.remove(id) else {
                        continue;
                    };
                    s.doorbells.delivered += 1;
                    // Latency is of rings: a tell in a digest waited for its batch on purpose.
                    if id != re {
                        continue;
                    }
                    total.push(ms(e.ts - tell.ts));
                    if let Some(rung) = d.rung {
                        wait.push(ms(rung - tell.ts));
                        react.push(ms(e.ts - rung));
                    }
                    s.doorbells.retried += usize::from(d.attempts.is_some_and(|a| a > 1));
                }
            }
            Known::MsgRead(_) => {
                let Some(re) = e.re.as_deref() else {
                    continue;
                };
                let batched = digests.get(re).copied().unwrap_or_default();
                for id in std::iter::once(re).chain(batched.iter().map(String::as_str)) {
                    if sent.remove(id).is_some() {
                        s.doorbells.read_unrung += 1;
                    }
                }
            }
            Known::AgentUp(a) => {
                s.presence.ups += 1;
                agents.insert(a.agent.as_str());
                last_change.insert(&a.agent, e.ts);
            }
            Known::AgentDown(_) => s.presence.downs += 1,
            Known::AgentState(a) => {
                s.presence.state_changes += 1;
                agents.insert(a.agent.as_str());
                s.presence.unknown_states += usize::from(a.state == AgentState::Unknown);
                if let Some(prev) = last_change.insert(&a.agent, e.ts) {
                    s.presence.flaps += usize::from(e.ts - prev < Duration::seconds(5));
                }
            }
            Known::HostHealth(h) => health
                .entry(h.host.as_str())
                .or_default()
                .push((e.ts, h.stats.as_ref())),
            _ => {}
        }
    }
    for (id, (e, m)) in &sent {
        // The fold refuses a late `agent.down` of an older session, so an agent it holds is up.
        if state
            .recipient(&m.to)
            .is_some_and(|to| down.contains(to) && state.agents.get(to).is_none())
        {
            s.doorbells.closed += 1;
        } else if now - e.ts <= Duration::seconds(LOST_AFTER_S) {
            s.doorbells.pending += 1;
        } else if let Some(mail) = state.mail.get(*id) {
            // A digest still on its way is listed as the tells in it.
            if digests
                .get(id)
                .is_some_and(|held| held.iter().any(|t| sent.contains_key(t.as_str())))
            {
                s.doorbells.sent -= 1;
                continue;
            }
            s.doorbells.lost_tells.push(LostTell {
                id: (*id).into(),
                from: e.actor.id.clone(),
                to: m.to.clone(),
                kind: m.kind.clone(),
                text: m.text.clone(),
                since: e.ts,
                why: why_lost(state, mail.state(), &m.to),
            });
        } else {
            // The fold refused it (a host's notice about a tell already read): no doorbell.
            // One that ended and was pruned since was removed above, by the event that ended it.
            s.doorbells.sent -= 1;
        }
    }
    s.doorbells.lost_tells.sort_by_key(|t| t.since);
    s.doorbells.lost = s.doorbells.lost_tells.len();
    s.ingest_lag_ms = Dist::of(lag);
    s.doorbells.total_ms = Dist::of(total);
    s.doorbells.wait_ms = Dist::of(wait);
    s.doorbells.react_ms = Dist::of(react);
    s.presence.agents = agents.len();
    for (host, reports) in health {
        let first = reports[0].0;
        let mut r = HostReport {
            reports: reports.len(),
            expected: ((now - first).num_seconds() / HEALTH_EVERY_S) as usize + 1,
            max_gap_s: (now - reports[reports.len() - 1].0).num_seconds(),
            last: reports[reports.len() - 1].1.cloned(),
            ..Default::default()
        };
        for pair in reports.windows(2) {
            r.max_gap_s = r.max_gap_s.max((pair[1].0 - pair[0].0).num_seconds());
            if let (Some(a), Some(b)) = (pair[0].1, pair[1].1) {
                r.restarts += usize::from(b.uptime_s < a.uptime_s);
            }
        }
        s.hosts.insert(host.into(), r);
    }
    s
}

/// The machine's load average, online core count and memory use. Linux reads `/proc/meminfo`;
/// macOS uses `sysctl` for total memory and `vm_stat` for the working set. A counter the
/// platform cannot read is zero rather than a failed heartbeat.
pub fn machine_usage() -> MachineStats {
    let mut loads = [0.0; 3];
    // SAFETY: getloadavg writes at most the array length it is given.
    let n = unsafe { libc::getloadavg(loads.as_mut_ptr(), loads.len() as i32) };
    if n < 0 {
        loads = [0.0; 3];
    }
    // SAFETY: sysconf only reads configuration.
    let cores = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as u32;
    let (memory_used, memory_total, swap_used, swap_total) = memory_usage();
    MachineStats {
        load1: loads[0],
        load5: loads[1],
        load15: loads[2],
        cores,
        memory_used,
        memory_total,
        swap_used,
        swap_total,
    }
}

/// (Memory used, memory total, swap used, swap total) in bytes; a counter the platform
/// cannot read is zero.
#[cfg(target_os = "linux")]
fn memory_usage() -> (u64, u64, u64, u64) {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| parse_meminfo(&s))
        .unwrap_or((0, 0, 0, 0))
}

/// `/proc/meminfo` as (memory used, memory total, swap used, swap total) bytes.
/// `MemAvailable` is the free measure that matters; without it fall back to the older
/// free+buffers+cached approximation.
#[cfg(any(target_os = "linux", test))]
fn parse_meminfo(s: &str) -> Option<(u64, u64, u64, u64)> {
    let (mut total, mut available) = (None, None);
    let (mut free, mut buffers, mut cached) = (0, 0, 0);
    let (mut swap_total, mut swap_free) = (None, None);
    for line in s.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next().map(|k| k.trim_end_matches(':')) else {
            continue;
        };
        let Some(kb) = parts.next().and_then(|n| n.parse::<u64>().ok()) else {
            continue;
        };
        let bytes = kb * 1024;
        match key {
            "MemTotal" => total = Some(bytes),
            "MemAvailable" => available = Some(bytes),
            "MemFree" => free = bytes,
            "Buffers" => buffers = bytes,
            "Cached" => cached = bytes,
            "SwapTotal" => swap_total = Some(bytes),
            "SwapFree" => swap_free = Some(bytes),
            _ => {}
        }
    }
    let total = total?;
    let avail = available.unwrap_or(free + buffers + cached);
    let swap_total = swap_total.unwrap_or(0);
    let swap_used = swap_total.saturating_sub(swap_free.unwrap_or(0));
    Some((total.saturating_sub(avail), total, swap_used, swap_total))
}

#[cfg(target_os = "macos")]
fn memory_usage() -> (u64, u64, u64, u64) {
    let total = sysctl_u64("hw.memsize").unwrap_or(0);
    let used = std::process::Command::new("vm_stat")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_vm_stat(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(0);
    let (swap_used, swap_total) = std::process::Command::new("sysctl")
        .args(["-n", "vm.swapusage"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_swapusage(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or((0, 0));
    (used, total, swap_used, swap_total)
}

#[cfg(target_os = "macos")]
fn sysctl_u64(name: &str) -> Option<u64> {
    let c = std::ffi::CString::new(name).ok()?;
    // SAFETY: sysctlbyname writes the value and length of the type passed here.
    unsafe {
        let mut value: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        (libc::sysctlbyname(
            c.as_ptr(),
            &mut value as *mut u64 as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        ) == 0)
            .then_some(value)
    }
}

/// `vm_stat` as bytes in use: active + wired + compressed pages. Free, inactive and speculative
/// pages are cheaply reclaimable and do not count as used here.
#[cfg(any(target_os = "macos", test))]
fn parse_vm_stat(s: &str) -> Option<u64> {
    let page = s.lines().next().and_then(|l| {
        let start = l.find("page size of ")? + "page size of ".len();
        l[start..].split_whitespace().next()?.parse::<u64>().ok()
    })?;
    let mut pages = std::collections::BTreeMap::new();
    for line in s.lines().skip(1) {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if let Ok(n) = value.trim().trim_end_matches('.').parse::<u64>() {
            pages.insert(key.trim().to_string(), n);
        }
    }
    let get = |k: &str| pages.get(k).copied().unwrap_or(0);
    Some(
        (get("Pages active") + get("Pages wired down") + get("Pages occupied by compressor"))
            * page,
    )
}

/// `sysctl -n vm.swapusage` as (used, total) bytes: `total = 2048.00M  used = 512.25M  free =
/// 1535.75M  (encrypted)`. A line without the two numbers proves nothing.
#[cfg(any(target_os = "macos", test))]
fn parse_swapusage(s: &str) -> Option<(u64, u64)> {
    let get = |name: &str| -> Option<u64> {
        let v = s.split(&format!("{name} = ")).nth(1)?;
        let token = v.split_whitespace().next()?;
        let (n, unit) = token.split_at(token.len().checked_sub(1)?);
        let n: f64 = n.parse().ok()?;
        let mult: f64 = match unit {
            "K" => 1e3,
            "M" => 1e6,
            "G" => 1e9,
            "T" => 1e12,
            _ => return None,
        };
        Some((n * mult) as u64)
    };
    Some((get("used")?, get("total")?))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn memory_usage() -> (u64, u64, u64, u64) {
    (0, 0, 0, 0)
}

/// The direct children in one `dust -j -o b -d 1` report, as byte entries labelled with the
/// scan root (`worktrees` or `cache`). `dust` prints sizes like `8192B` with `-o b`.
pub(crate) fn parse_dust_json(root: &str, s: &str) -> Vec<DiskEntry> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(s) else {
        return Vec::new();
    };
    v.get("children")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let bytes = c
                .get("size")?
                .as_str()?
                .strip_suffix('B')?
                .parse::<u64>()
                .ok()?;
            Some(DiskEntry {
                root: root.into(),
                path: c.get("name")?.as_str()?.to_string(),
                bytes,
                agent: None,
            })
        })
        .collect()
}

/// The root's own entry in a `dust -j -o b` report on a single root: dust drops the `(total)`
/// wrapper and the root itself is the top node. Any `children` are the caller's to read. A
/// `(total)` report and anything unparseable read as empty.
pub(crate) fn parse_dust_self(root: &str, s: &str) -> Vec<DiskEntry> {
    let entry = serde_json::from_str::<serde_json::Value>(s)
        .ok()
        .and_then(|v| {
            let name = v.get("name")?.as_str()?.to_string();
            let bytes = v.get("size")?.as_str()?.strip_suffix('B')?.parse().ok()?;
            (name != "(total)").then_some(DiskEntry {
                root: root.into(),
                path: name,
                bytes,
                agent: None,
            })
        });
    entry.into_iter().collect()
}

/// Keep a cached disk-use breakdown small enough that its `host.health` stays far below the
/// event-size limit, however long the paths are. The first entry is kept even when it alone fills
/// the budget: the largest directory is exactly what a low-disk refusal needs.
pub(crate) fn fit_disk_entries(mut entries: Vec<DiskEntry>, budget: usize) -> Vec<DiskEntry> {
    entries.sort_by_key(|e| std::cmp::Reverse(e.bytes));
    let mut out = Vec::new();
    let mut used = 0;
    for e in entries {
        // root, path, punctuation and the decimal byte count; a conservative JSON-size proxy.
        let cost = e.root.len()
            + e.path.len()
            + e.agent.as_deref().unwrap_or_default().len()
            + e.bytes.to_string().len()
            + 40;
        if !out.is_empty() && used + cost > budget {
            break;
        }
        used += cost;
        out.push(e);
    }
    out
}

/// Peak resident memory (KiB) and user + system CPU time (ms) of this process.
pub fn self_usage() -> (u64, u64) {
    // SAFETY: getrusage only writes the struct it is given.
    let u = unsafe {
        let mut u = std::mem::zeroed::<libc::rusage>();
        libc::getrusage(libc::RUSAGE_SELF, &mut u);
        u
    };
    let cpu = |t: libc::timeval| t.tv_sec as u64 * 1000 + t.tv_usec as u64 / 1000;
    // Linux reports `ru_maxrss` in KiB, macOS in bytes.
    let rss = if cfg!(target_os = "macos") {
        u.ru_maxrss as u64 / 1024
    } else {
        u.ru_maxrss as u64
    };
    (rss, cpu(u.ru_utime) + cpu(u.ru_stime))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;

    fn at(e: Envelope<Known>, ts: DateTime<Utc>) -> Event {
        let mut e = e.into_event();
        e.ts = ts;
        e
    }

    fn host(body: Known) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "s",
            body,
        )
    }

    fn health(uptime_s: u64) -> Known {
        Known::HostHealth(Box::new(HostHealth {
            host: "h".into(),
            disk_free: 1,
            disk_total: 2,
            agents: 1,
            machine: None,
            disk: None,
            repos: Vec::new(),
            claude_untrusted: None,
            stats: Some(HostStats {
                uptime_s,
                ..Default::default()
            }),
            commit: None,
            behind_since: None,
            renames: None,
            succeeds: None,
            scanned_at: None,
            heavy_running: None,
            homebrew: None,
        }))
    }

    #[test]
    fn dist_percentiles() {
        let d = Dist::of((1..=100).collect());
        assert_eq!((d.n, d.p50, d.p90, d.p99, d.max), (100, 51, 90, 99, 100));
        assert_eq!(Dist::of(vec![]), Dist::default());
    }

    #[test]
    fn doorbells_latency_loss_and_hosts() {
        let t0 = Utc::now() - Duration::minutes(30);
        let s = |sec: i64| t0 + Duration::seconds(sec);
        let send = |to: &str| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/a".into(),
                },
                "p",
                Known::MsgSent(MsgSent {
                    to: to.into(),
                    kind: "FYI".into(),
                    reference: "x".into(),
                    text: "t".into(),
                    closes: Vec::new(),
                    group: None,
                }),
            )
        };
        let (m1, m2) = (at(send("agent:h/s/b"), s(0)), at(send("agent:h/s/c"), s(1)));
        let delivered = at(
            host(Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/b".into(),
                observed: AgentState::Working,
                rung: Some(s(8)),
                attempts: Some(2),
                ack: false,
                session: None,
                taken: false,
            }))
            .re(&m1.id),
            s(10),
        );
        let rows = vec![
            (
                at(host(health(100)), s(0)),
                Some(s(0).timestamp_millis() + 40),
            ),
            (m1, Some(s(0).timestamp_millis() + 5)),
            (m2, None),
            (delivered, None),
            (at(host(health(160)), s(60)), None),
            (at(host(health(5)), s(400)), None), // restarted, after a 340 s silence
        ];
        let st = compute(&rows, &folded(&rows), Utc::now(), Duration::hours(1));
        let d = &st.doorbells;
        assert_eq!(
            (d.sent, d.delivered, d.pending, d.lost, d.retried),
            (2, 1, 0, 1, 1)
        );
        assert_eq!(
            (d.total_ms.p50, d.wait_ms.p50, d.react_ms.p50),
            (10_000, 8_000, 2_000)
        );
        assert_eq!((st.ingest_lag_ms.n, st.ingest_lag_ms.max), (2, 40));
        let h = &st.hosts["h"];
        assert_eq!((h.reports, h.restarts), (3, 1));
        assert!(
            h.max_gap_s >= 1400,
            "silence since the last report counts: {}",
            h.max_gap_s
        );
        assert_eq!(h.last.as_ref().unwrap().uptime_s, 5);
        let narrow = compute(&rows, &folded(&rows), Utc::now(), Duration::minutes(5));
        assert_eq!(narrow.events, 0);
    }

    fn folded(rows: &[(Event, Option<i64>)]) -> State {
        let mut s = State::default();
        rows.iter().for_each(|(e, _)| s.apply(e));
        s
    }

    fn tell(from: &str, to: &str, kind: &str, closes: &[&Event], sec: i64) -> Event {
        let kind_of = if from.starts_with("host:") {
            ActorKind::Host
        } else {
            ActorKind::Agent
        };
        let e = Envelope::new(
            Actor {
                kind: kind_of,
                id: from.into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: to.into(),
                kind: kind.into(),
                reference: "x".into(),
                text: "t".into(),
                closes: closes.iter().map(|e| e.id.clone()).collect(),
                group: None,
            }),
        );
        at(
            e,
            Utc::now() - Duration::minutes(30) + Duration::seconds(sec),
        )
    }

    fn ring(of: &Event, to: &str) -> Event {
        let e = host(Known::MsgDelivered(MsgDelivered {
            to: to.into(),
            observed: AgentState::Working,
            rung: Some(of.ts),
            attempts: Some(1),
            ack: true,
            session: None,
            taken: false,
        }));
        at(e.re(&of.id), of.ts + Duration::seconds(5))
    }

    fn count(events: Vec<Event>) -> Doorbells {
        let rows: Vec<_> = events.into_iter().map(|e| (e, None)).collect();
        compute(&rows, &folded(&rows), Utc::now(), Duration::hours(1)).doorbells
    }

    #[test]
    fn a_tell_in_a_delivered_digest_is_delivered_with_it() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let (t1, t2) = (tell(a, b, "REPORT", &[], 0), tell(a, b, "DONE", &[], 1));
        let g = tell("host:h", b, TELL_DIGEST, &[&t1, &t2], 2);
        let d = count(vec![t1.clone(), t2.clone(), g.clone(), ring(&g, b)]);
        assert_eq!((d.sent, d.delivered, d.lost), (3, 3, 0));
        assert_eq!(d.total_ms.n, 1, "the digest's ring is the one latency");

        // An undelivered digest is listed as the tells in it, not a second time.
        let d = count(vec![t1, t2, g]);
        assert_eq!((d.sent, d.delivered, d.lost), (2, 0, 2));
        assert_eq!(
            d.lost_tells[0].why,
            "in a digest that has not been delivered"
        );
    }

    #[test]
    fn a_closed_recipient_is_not_lost_and_a_refused_notice_is_no_doorbell() {
        let (a, b, c) = ("agent:h/s/a", "agent:h/s/b", "agent:h/s/c");
        let down = host(Known::AgentDown(crate::event::AgentDown {
            agent: b.into(),
            reason: None,
            session: None,
        }));
        let gone = tell(a, b, "GO", &[], 0);
        let read = tell(a, c, "ANSWER", &[], 1);
        let ack = at(
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: c.into(),
                },
                "p",
                Known::MsgRead(MsgRead {}),
            )
            .re(&read.id),
            read.ts + Duration::seconds(5),
        );
        let mut late = tell("host:h", a, crate::state::UNREAD, &[], 60);
        late.re = Some(read.id.clone());
        let lost = tell(a, c, "INFO", &[], 2);
        let d = count(vec![
            gone,
            at(down, Utc::now()),
            read,
            ack,
            late,
            lost.clone(),
        ]);
        assert_eq!((d.sent, d.closed, d.read_unrung, d.lost), (3, 1, 1, 1));
        assert_eq!(
            (d.lost_tells[0].id.as_str(), d.lost_tells[0].to.as_str()),
            (lost.id.as_str(), c)
        );
    }

    #[test]
    fn a_late_down_of_an_older_session_does_not_close_the_recipient() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let up = host(Known::AgentUp(crate::event::AgentUp {
            agent: b.into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: None,
        }));
        let down = host(Known::AgentDown(crate::event::AgentDown {
            agent: b.into(),
            reason: None,
            session: Some("older".into()),
        }));
        let start = Utc::now() - Duration::minutes(40);
        let d = count(vec![
            at(up, start),
            tell(a, b, "GO", &[], 0),
            at(down, Utc::now()),
        ]);
        assert_eq!((d.closed, d.lost), (0, 1));
    }

    #[test]
    fn a_digest_read_before_its_ring_reads_its_tells() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let (t1, t2) = (tell(a, b, "REPORT", &[], 0), tell(a, b, "DONE", &[], 1));
        let g = tell("host:h", b, TELL_DIGEST, &[&t1, &t2], 2);
        let read = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: b.into(),
            },
            "p",
            Known::MsgRead(MsgRead {}),
        )
        .re(&g.id);
        let read = at(read, g.ts + Duration::seconds(5));
        let d = count(vec![t1, t2, g, read]);
        assert_eq!((d.sent, d.read_unrung, d.lost), (3, 3, 0));
    }

    #[test]
    fn a_tell_read_before_its_ring_is_not_lost() {
        let t0 = Utc::now() - Duration::minutes(30);
        let send = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/b".into(),
                kind: "FYI".into(),
                reference: "x".into(),
                text: "t".into(),
                closes: Vec::new(),
                group: None,
            }),
        );
        let send = at(send, t0);
        let read = at(
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/b".into(),
                },
                "p",
                Known::MsgRead(MsgRead {}),
            )
            .re(&send.id),
            t0 + Duration::seconds(5),
        );
        let rows = vec![(send, None), (read, None)];
        let d = compute(&rows, &folded(&rows), Utc::now(), Duration::hours(1)).doorbells;
        assert_eq!((d.sent, d.delivered, d.pending, d.lost), (1, 0, 0, 0));
        assert_eq!(d.read_unrung, 1);
    }

    #[test]
    fn flapping_and_unknown_states() {
        let t0 = Utc::now() - Duration::minutes(5);
        let change = |state, sec| {
            let e = host(Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: "agent:h/s/a".into(),
                state,
                session: None,
            }));
            (at(e, t0 + Duration::seconds(sec)), None)
        };
        let rows = vec![
            change(AgentState::Working, 0),
            change(AgentState::Idle, 2),
            change(AgentState::Unknown, 60),
        ];
        let p = compute(&rows, &folded(&rows), Utc::now(), Duration::hours(1)).presence;
        assert_eq!(
            (p.agents, p.state_changes, p.flaps, p.unknown_states),
            (1, 3, 1, 1)
        );
    }
    #[test]
    fn meminfo_and_vm_stat_parse_memory_used() {
        let meminfo = "MemTotal:       16384 kB
MemFree:         1024 kB
MemAvailable:    4096 kB
Buffers:          512 kB
Cached:          1024 kB
SwapTotal:       2048 kB
SwapFree:         512 kB
";
        assert_eq!(
            parse_meminfo(meminfo),
            Some((12 * 1024 * 1024, 16 * 1024 * 1024, 1536 * 1024, 2048 * 1024))
        );
        let swap = "total = 2048.00M  used = 512.25M  free = 1535.75M  (encrypted)";
        assert_eq!(parse_swapusage(swap), Some((512_250_000, 2_048_000_000)));
        let vm = "Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free: 10.
Pages active: 20.
Pages inactive: 30.
Pages wired down: 40.
Pages occupied by compressor: 50.
";
        assert_eq!(parse_vm_stat(vm), Some(110 * 16384));
    }

    #[test]
    fn machine_usage_and_dust_json_are_readable() {
        let m = machine_usage();
        assert!(m.cores >= 1 && m.load5 >= 0.0, "{m:?}");
        let j = r#"{"size":"3B","name":"/h","children":[{"size":"2B","name":"/h/a","children":[]},{"size":"1B","name":"/h/b","children":[]}]}"#;
        let d = parse_dust_json("home", j);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].root.as_str(), d[0].bytes), ("home", 2));
        let fit = fit_disk_entries(d.clone(), 1);
        assert_eq!(
            (fit.len(), fit[0].path.as_str()),
            (1, "/h/a"),
            "the largest stays"
        );
        assert_eq!(fit_disk_entries(d, 10_000).len(), 2);
    }

    #[test]
    fn dust_self_json_names_the_lone_depth0_root() {
        // One root at `-d 0`: dust drops the "(total)" wrapper, the root is the top node.
        let j = r#"{"size":"4096B","name":"/h/code","children":[]}"#;
        let d = parse_dust_self("home", j);
        assert_eq!(
            d.iter()
                .map(|e| (e.path.as_str(), e.bytes))
                .collect::<Vec<_>>(),
            vec![("/h/code", 4096)]
        );
        assert!(parse_dust_self("home", "not json").is_empty());
        // A multi-root "(total)" report is never mistaken for a self report.
        let j = r#"{"size":"3B","name":"(total)","children":[]}"#;
        assert!(parse_dust_self("home", j).is_empty());
    }
}
