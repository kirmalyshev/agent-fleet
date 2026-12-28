//! Numbers about the fleet itself, read off the log: how fast doorbells land, how many are lost,
//! how far events lag, how steady and how heavy the host agents are. Pure, like the reducer.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::event::{
    ActorKind, AgentState, Body, COORDINATOR, DiskEntry, Event, HostStats, Known, Level,
    MachineStats, TellKind, TellRing,
};
use crate::state::{State, TELL_DIGEST, TOKEN_DAYS};
use crate::tell::MailState;
use crate::{did, tokens};

pub(crate) use crate::state::LOST_AFTER_S;
/// How often a host agent reports `host.health`.
pub const HEALTH_EVERY_S: i64 = 60;

/// [`HEALTH_EVERY_S`], or the shorter interval a test sets, so that it need not sit through one.
pub(crate) fn health_every() -> std::time::Duration {
    let set = std::env::var("AGENT_FLEET_TEST_HEALTH_S").ok();
    let set = set.and_then(|s| s.parse().ok());
    std::time::Duration::from_secs(set.unwrap_or(HEALTH_EVERY_S as u64))
}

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

/// What a window's read takes from before it: who is down now.
pub const BEFORE_WINDOW: [&str; 2] = ["agent.up", "agent.down"];
/// How long before the window its read begins: an event stamped by a clock that runs ahead by
/// less than this is still read, and `Window::add` keeps it by its `ts`.
pub const CLOCK_MARGIN_S: i64 = 300;

/// One delivered tell's ring times.
struct Timed {
    from: String,
    to: String,
    kind: String,
    total: u64,
    /// `(wait, react)`, where it was rung.
    rung: Option<(u64, u64)>,
    retried: bool,
}

/// A `msg.sent` of the window that nothing has ended.
struct Sent {
    from: String,
    to: String,
    kind: String,
    text: String,
    since: DateTime<Utc>,
}

/// One host's `host.health` reports of the window, folded.
struct Beats {
    first: DateTime<Utc>,
    newest: DateTime<Utc>,
    report: HostReport,
}

/// Stats over the events whose `ts` falls in the last `window` before `now`, folded one event
/// at a time in arrival order. It keeps only what the answer needs.
pub struct Window {
    now: DateTime<Utc>,
    from: DateTime<Utc>,
    s: LogStats,
    lag: Vec<u64>,
    sent: BTreeMap<String, Sent>,
    /// The tells each host digest stands for: they are delivered and read with it.
    digests: BTreeMap<String, Vec<String>>,
    down: BTreeSet<String>,
    total: Vec<u64>,
    wait: Vec<u64>,
    react: Vec<u64>,
    /// `[tells] quiet_to_leads`, of the machine that answers.
    quiet: bool,
    /// The ring times of tells whose kind may wait: they are samples only if the recipient turns
    /// out to be no lead, which the fold of the whole log says.
    maybe: Vec<Timed>,
    last_change: BTreeMap<String, DateTime<Utc>>,
    agents: BTreeSet<String>,
    health: BTreeMap<String, Beats>,
}

impl Window {
    pub fn new(now: DateTime<Utc>, window: Duration) -> Self {
        Self {
            now,
            from: now - window,
            s: LogStats {
                window_s: window.num_seconds(),
                ..Default::default()
            },
            lag: Vec::new(),
            sent: BTreeMap::new(),
            digests: BTreeMap::new(),
            down: BTreeSet::new(),
            total: Vec::new(),
            wait: Vec::new(),
            react: Vec::new(),
            quiet: false,
            maybe: Vec::new(),
            last_change: BTreeMap::new(),
            agents: BTreeSet::new(),
            health: BTreeMap::new(),
        }
    }

    /// With `[tells] quiet_to_leads` on, a tell that waits on purpose is never lost for that
    /// wait and gives no sample to the ring times (#2823).
    pub fn quiet(mut self, on: bool) -> Self {
        self.quiet = on;
        self
    }

    /// Where `Store::arrived_from` starts for this window, unix ms.
    pub fn read_from_ms(&self) -> i64 {
        self.from.timestamp_millis() - CLOCK_MARGIN_S * 1000
    }

    /// One event of the log, with its hub arrival time (unix ms).
    pub fn add(&mut self, e: Event, at: Option<i64>) {
        // Who is down now, whenever they went.
        match &e.body {
            Body::Known(Known::AgentUp(a)) => {
                self.down.remove(a.agent.as_str());
            }
            Body::Known(Known::AgentDown(a)) => {
                self.down.insert(a.agent.clone());
            }
            _ => {}
        }
        if e.ts < self.from {
            return;
        }
        let s = &mut self.s;
        let mut now = Vec::new();
        s.events += 1;
        if let Some(at) = at {
            self.lag.push((at - e.ts.timestamp_millis()).max(0) as u64);
        }
        let Body::Known(k) = e.body else {
            *s.by_type.entry("unknown".into()).or_default() += 1;
            return;
        };
        *s.by_type.entry(k.type_name().into()).or_default() += 1;
        match k {
            Known::MsgSent(m) => {
                s.doorbells.sent += 1;
                if m.kind == TELL_DIGEST && e.actor.kind == ActorKind::Host {
                    self.digests.insert(e.id.clone(), m.closes);
                }
                self.sent.insert(
                    e.id,
                    Sent {
                        from: e.actor.id,
                        to: m.to,
                        kind: m.kind,
                        text: m.text,
                        since: e.ts,
                    },
                );
            }
            Known::MsgDelivered(d) => {
                let Some(re) = e.re.as_deref() else {
                    return;
                };
                // Closed unrung (a stale status report): no ring happened to time.
                if d.attempts == Some(0) {
                    self.sent.remove(re);
                    return;
                }
                let batched = self.digests.get(re).map(Vec::as_slice).unwrap_or_default();
                for id in std::iter::once(re).chain(batched.iter().map(String::as_str)) {
                    let Some(tell) = self.sent.remove(id) else {
                        continue;
                    };
                    s.doorbells.delivered += 1;
                    // Latency is of rings: a tell in a digest waited for its batch on purpose.
                    if id != re {
                        continue;
                    }
                    let timed = Timed {
                        total: ms(e.ts - tell.since),
                        rung: d.rung.map(|r| (ms(r - tell.since), ms(e.ts - r))),
                        retried: d.attempts.is_some_and(|a| a > 1),
                        from: tell.from,
                        to: tell.to,
                        kind: tell.kind,
                    };
                    match self.quiet && TellKind::parse(&timed.kind).ring() == TellRing::Waits {
                        true => self.maybe.push(timed),
                        false => now.push(timed),
                    }
                }
            }
            Known::MsgRead(_) => {
                let Some(re) = e.re.as_deref() else {
                    return;
                };
                let batched = self.digests.get(re).map(Vec::as_slice).unwrap_or_default();
                for id in std::iter::once(re).chain(batched.iter().map(String::as_str)) {
                    if self.sent.remove(id).is_some() {
                        s.doorbells.read_unrung += 1;
                    }
                }
            }
            Known::AgentUp(a) => {
                s.presence.ups += 1;
                self.agents.insert(a.agent.clone());
                self.last_change.insert(a.agent, e.ts);
            }
            Known::AgentDown(_) => s.presence.downs += 1,
            Known::AgentState(a) => {
                s.presence.state_changes += 1;
                self.agents.insert(a.agent.clone());
                s.presence.unknown_states += usize::from(a.state == AgentState::Unknown);
                if let Some(prev) = self.last_change.insert(a.agent, e.ts) {
                    s.presence.flaps += usize::from(e.ts - prev < Duration::seconds(5));
                }
            }
            Known::HostHealth(h) => {
                let beats = self.health.entry(h.host).or_insert_with(|| Beats {
                    first: e.ts,
                    newest: e.ts,
                    report: HostReport::default(),
                });
                let r = &mut beats.report;
                if r.reports > 0 {
                    r.max_gap_s = r.max_gap_s.max((e.ts - beats.newest).num_seconds());
                }
                if let (Some(a), Some(b)) = (&r.last, &h.stats) {
                    r.restarts += usize::from(b.uptime_s < a.uptime_s);
                }
                r.reports += 1;
                r.last = h.stats;
                beats.newest = e.ts;
            }
            _ => {}
        }
        now.into_iter().for_each(|t| self.sample(t));
    }

    fn sample(&mut self, t: Timed) {
        self.total.push(t.total);
        if let Some((wait, react)) = t.rung {
            self.wait.push(wait);
            self.react.push(react);
        }
        self.s.doorbells.retried += usize::from(t.retried);
    }

    /// The answer. `state` is the fold of the whole log: it says which tells it refused, and why
    /// one is still undelivered.
    pub fn finish(mut self, state: &State) -> LogStats {
        for t in std::mem::take(&mut self.maybe) {
            if state.waits_for(&t.from, &t.to, &t.kind, true).is_zero() {
                self.sample(t);
            }
        }
        let quiet = self.quiet;
        let Self {
            now,
            mut s,
            sent,
            digests,
            down,
            ..
        } = self;
        for (id, tell) in &sent {
            // The fold refuses a late `agent.down` of an older session, so an agent it holds is up.
            if state
                .recipient(&tell.to)
                .is_some_and(|to| down.contains(to) && state.agents.get(to).is_none())
            {
                s.doorbells.closed += 1;
            } else if now - tell.since
                <= Duration::seconds(LOST_AFTER_S)
                    + state.waits_for(&tell.from, &tell.to, &tell.kind, quiet)
            {
                s.doorbells.pending += 1;
            } else if let Some(mail) = state.mail.get(id) {
                // A digest still on its way is listed as the tells in it.
                if digests
                    .get(id)
                    .is_some_and(|held| held.iter().any(|t| sent.contains_key(t)))
                {
                    s.doorbells.sent -= 1;
                    continue;
                }
                s.doorbells.lost_tells.push(LostTell {
                    id: id.clone(),
                    from: tell.from.clone(),
                    to: tell.to.clone(),
                    kind: tell.kind.clone(),
                    text: tell.text.clone(),
                    since: tell.since,
                    why: why_lost(state, mail.state(), &tell.to),
                });
            } else {
                // The fold refused it (a host's notice about a tell already read): no doorbell.
                // One that ended and was pruned since was removed above, by the event that ended
                // it.
                s.doorbells.sent -= 1;
            }
        }
        s.doorbells.lost_tells.sort_by_key(|t| t.since);
        s.doorbells.lost = s.doorbells.lost_tells.len();
        s.ingest_lag_ms = Dist::of(self.lag);
        s.doorbells.total_ms = Dist::of(self.total);
        s.doorbells.wait_ms = Dist::of(self.wait);
        s.doorbells.react_ms = Dist::of(self.react);
        s.presence.agents = self.agents.len();
        for (host, beats) in self.health {
            let mut r = beats.report;
            r.expected = ((now - beats.first).num_seconds() / HEALTH_EVERY_S) as usize + 1;
            r.max_gap_s = r.max_gap_s.max((now - beats.newest).num_seconds());
            s.hosts.insert(host, r);
        }
        s
    }
}

/// One whole UTC day of `stats --per-pr`, or their sum.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct PerPr {
    /// PRs merged, as `stats --did` counts them.
    pub merged: u64,
    /// Every `msg.sent`.
    pub tells: u64,
    /// The tells for information only: `INFO`, `FYI`, `NOTE`, `ACK`.
    pub quiet: u64,
    /// The tells to a lead or the coordinator.
    pub to_leads: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl PerPr {
    fn add(&mut self, o: &PerPr) {
        self.merged += o.merged;
        self.tells += o.tells;
        self.quiet += o.quiet;
        self.to_leads += o.to_leads;
        self.cache_read = self.cache_read.saturating_add(o.cache_read);
        self.output = self.output.saturating_add(o.output);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PerPrReport {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub days: BTreeMap<NaiveDate, PerPr>,
    pub total: PerPr,
    /// Some agent's tokens are not counted whole, so the true numbers are higher.
    pub tokens_partial: bool,
}

/// The `days` whole UTC days before `today`: tells and merged PRs off the whole log, tokens off
/// `state`, which keeps `TOKEN_DAYS` days of them.
pub fn per_pr(events: &[Event], state: &State, today: NaiveDate, days: u64) -> PerPrReport {
    let days = days.clamp(1, TOKEN_DAYS as u64);
    let to = today - chrono::Days::new(1);
    let from = today - chrono::Days::new(days);
    let mut by_day: BTreeMap<NaiveDate, PerPr> = from
        .iter_days()
        .take_while(|d| *d <= to)
        .map(|d| (d, PerPr::default()))
        .collect();
    let mut tally = did::Tally::default();
    let mut leads = BTreeSet::from([COORDINATOR.to_string()]);
    for e in events {
        tally.add(e);
        match &e.body {
            Body::Known(Known::AgentRole(r)) => match r.level {
                Some(Level::Implementer) => {
                    leads.remove(&r.agent);
                }
                Some(_) => {
                    leads.insert(r.agent.clone());
                }
                None => {}
            },
            Body::Known(Known::MsgSent(m)) => {
                if let Some(day) = by_day.get_mut(&e.ts.date_naive()) {
                    day.tells += 1;
                    day.quiet += u64::from(TellKind::parse(&m.kind).ring() == TellRing::Waits);
                    day.to_leads += u64::from(leads.contains(&m.to));
                }
            }
            _ => {}
        }
    }
    let merged = tally
        .report(today.and_time(Default::default()).and_utc())
        .prs;
    for day in merged.iter().filter_map(|p| p.merged) {
        if let Some(day) = by_day.get_mut(&day) {
            day.merged += 1;
        }
    }
    let mut tokens_partial = false;
    for row in tokens::report::report(state, to, days, None).days {
        if let Some(day) = by_day.get_mut(&row.day) {
            day.cache_read = day.cache_read.saturating_add(row.sum.cache_read);
            day.output = day.output.saturating_add(row.sum.output);
            tokens_partial |= !row.sum.partial.is_empty();
        }
    }
    let mut total = PerPr::default();
    by_day.values().for_each(|d| total.add(d));
    PerPrReport {
        from,
        to,
        days: by_day,
        total,
        tokens_partial,
    }
}

pub fn render_per_pr(r: &PerPrReport) -> String {
    let each = |n: u64, merged: u64| match merged {
        0 => "-".to_string(),
        m => tokens::report::count((n + m / 2) / m),
    };
    let share = |n: u64, of: u64| match of {
        0 => "-".to_string(),
        of => format!("{}%", (n * 100 + of / 2) / of),
    };
    let row = |name: String, d: &PerPr| {
        format!(
            "{name:<10} {:>7} {:>7} {:>8} {:>6} {:>8} {:>13} {:>10}\n",
            d.merged,
            d.tells,
            each(d.tells, d.merged),
            share(d.quiet, d.tells),
            share(d.to_leads, d.tells),
            each(d.cache_read, d.merged),
            each(d.output, d.merged),
        )
    };
    let mut out = format!(
        "per merged pull request, {} to {} (whole UTC days)\n\
         {:<10} {:>7} {:>7} {:>8} {:>6} {:>8} {:>13} {:>10}\n",
        r.from,
        r.to,
        "day",
        "merged",
        "tells",
        "tells/PR",
        "quiet",
        "to leads",
        "cache read/PR",
        "output/PR",
    );
    for (day, d) in &r.days {
        out += &row(day.to_string(), d);
    }
    out += &row("all".to_string(), &r.total);
    out += "quiet: INFO, FYI, NOTE and ACK, as a share of the tells\n";
    if r.tokens_partial {
        out += "tokens are partial, the true number is higher\n";
    }
    out
}

/// `Window` over rows already in memory.
#[cfg(test)]
pub fn compute(
    rows: &[(Event, Option<i64>)],
    state: &State,
    now: DateTime<Utc>,
    window: Duration,
) -> LogStats {
    let mut w = Window::new(now, window);
    rows.iter().for_each(|(e, at)| w.add(e.clone(), *at));
    w.finish(state)
}

/// The machine's load average, online core count and memory use. A counter the platform cannot
/// read is zero rather than a failed heartbeat.
pub fn machine_usage() -> MachineStats {
    let mut loads = [0.0; 3];
    // SAFETY: getloadavg writes at most the array length it is given.
    let n = unsafe { libc::getloadavg(loads.as_mut_ptr(), loads.len() as i32) };
    if n < 0 {
        loads = [0.0; 3];
    }
    // SAFETY: sysconf only reads configuration.
    let cores = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as u32;
    let memory = crate::platform::memory();
    MachineStats {
        load1: loads[0],
        load5: loads[1],
        load15: loads[2],
        cores,
        memory_used: memory.used,
        memory_total: memory.total,
        swap_used: memory.swap_used,
        swap_total: memory.swap_total,
        // The host adds it from its watch: this is read at every admission look, too often to
        // ask for the battery each time (#2472).
        power: None,
    }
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
    let rss = u.ru_maxrss as u64 * crate::platform::FACTS.maxrss_unit / 1024;
    (rss, cpu(u.ru_utime) + cpu(u.ru_stime))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::MsgSent;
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
            numbers_apart: None,
            held: None,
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
            heavy: None,
            homebrew: None,
            with_cleanup: None,
            programs: None,
        }))
    }

    #[test]
    fn per_pr_counts_whole_days_before_today() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        let t = |day: u32| {
            NaiveDate::from_ymd_opt(2026, 12, day)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap()
                .and_utc()
        };
        let agent = |body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/a".into(),
                },
                "p",
                body,
            )
        };
        let tell = |to: &str, kind: &str| {
            agent(Known::MsgSent(
                serde_json::from_value(serde_json::json!({
                    "to": to, "kind": kind, "text": "x", "ref": "o/r#1",
                }))
                .unwrap(),
            ))
        };
        let role = |agent: &str, level: &str| {
            Known::AgentRole(
                serde_json::from_value(serde_json::json!({ "agent": agent, "level": level }))
                    .unwrap(),
            )
        };
        let merged = |pr: u64| {
            agent(Known::MergeDone(
                serde_json::from_value(serde_json::json!({
                    "repo": "o/r", "pr": pr, "sha": "s", "commit": "c",
                }))
                .unwrap(),
            ))
        };
        let events = [
            at(agent(role("agent:h/s/lead", "domain-lead")), t(20)),
            // A name used again by an implementer is no lead any more.
            at(agent(role("agent:h/s/b", "domain-lead")), t(20)),
            at(agent(role("agent:h/s/b", "implementer")), t(21)),
            at(tell("agent:h/s/lead", "INFO"), t(27)),
            at(tell("coordinator", "READY"), t(27)),
            at(tell("agent:h/s/b", "REPORT"), t(27)),
            at(merged(1), t(27)),
            // Today is not a whole day yet.
            at(tell("coordinator", "READY"), t(28)),
            at(merged(2), t(28)),
        ];
        let r = per_pr(&events, &State::default(), today, 2);
        assert_eq!(r.from.to_string(), "2026-12-26");
        assert_eq!(r.to.to_string(), "2026-12-27");
        let want = PerPr {
            merged: 1,
            tells: 3,
            quiet: 1,
            to_leads: 2,
            ..Default::default()
        };
        assert_eq!(r.total, want);
        assert_eq!(r.days[&r.from], PerPr::default());
        let shown = render_per_pr(&r);
        assert!(
            shown.contains("2026-12-26       0       0        -"),
            "{shown}"
        );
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

    /// #2823: one log, the switch off and on: as many sent, and none lost by the switch.
    #[test]
    fn a_tell_that_waits_on_purpose_is_not_lost_and_times_no_ring() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let lead = at(
            host(Known::AgentRole(AgentRole {
                agent: b.into(),
                level: Some(Level::DomainLead),
                lead: None,
                domain: None,
            })),
            Utc::now() - Duration::minutes(40),
        );
        // 30 minutes old at second 0, so these two are 12 minutes old.
        let waiting = tell(a, b, "INFO", &[], 18 * 60);
        let result = tell(a, b, "DONE", &[], 18 * 60);
        let rung = tell(a, b, "FYI", &[], 0);
        let ringed = ring(&rung, b);
        let rows: Vec<_> = [lead, waiting, result, rung, ringed]
            .into_iter()
            .map(|e| (e, None))
            .collect();
        let state = folded(&rows);
        let read = |quiet: bool| {
            let mut w = Window::new(Utc::now(), Duration::hours(1)).quiet(quiet);
            rows.iter().for_each(|(e, at)| w.add(e.clone(), *at));
            w.finish(&state).doorbells
        };
        let (off, on) = (read(false), read(true));
        assert_eq!((off.sent, on.sent), (3, 3));
        assert_eq!((off.lost, off.pending), (2, 0));
        assert_eq!((on.lost, on.pending), (1, 1), "the DONE is lost either way");
        assert_eq!((off.delivered, on.delivered), (1, 1));
        assert_eq!(off.total_ms, Dist::of(vec![5_000]));
        assert_eq!(on.total_ms, Dist::of(vec![]));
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
    fn warn_and_critical_memory_pressure_are_high_and_the_rest_is_not() {
        use crate::platform::tools::pressure_is_high;
        for (level, high) in [
            (None, false),
            (Some(1), false),
            (Some(2), true),
            (Some(4), true),
        ] {
            assert_eq!(pressure_is_high(level), high, "{level:?}");
        }
    }

    #[test]
    fn meminfo_and_vm_stat_parse_memory_used() {
        use crate::platform::procfs::parse_meminfo;
        use crate::platform::tools::{parse_swapusage, parse_vm_stat};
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
            Some(crate::platform::Memory {
                used: 12 * 1024 * 1024,
                total: 16 * 1024 * 1024,
                swap_used: 1536 * 1024,
                swap_total: 2048 * 1024,
            })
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
