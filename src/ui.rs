//! Text views. Each is a pure function of the state and the current time.

use std::collections::BTreeMap;
use std::fmt::Write;

use chrono::{DateTime, Utc};

use crate::agent_id::short;
use crate::batch::{Batch, BatchPhase, MemberState, Next};
use crate::broadcast::{QueueJob, heavy_place, queues};
use crate::event::AgentState;
use crate::state::{Hold, State};
use crate::stats::{Dist, LogStats};

pub fn ago(now: DateTime<Utc>, ts: DateTime<Utc>) -> String {
    let s = (now - ts).num_seconds().max(0);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d", s / 86400),
    }
}

/// `ts` in local time: "21:00" today, "17 Oct 21:00" any other day.
pub fn at(now: DateTime<Utc>, ts: DateTime<Utc>) -> String {
    let t = ts.with_timezone(&chrono::Local);
    if t.date_naive() == now.with_timezone(&chrono::Local).date_naive() {
        t.format("%H:%M").to_string()
    } else {
        t.format("%d %b %H:%M").to_string()
    }
}

/// `pid 42 "e2e, 3 flows" in wt-a, 12m`: the cwd's last component, not the whole path.
pub fn hold(now: DateTime<Utc>, h: &Hold) -> String {
    let mut out = format!("pid {}", h.pid);
    if let Some(sc) = &h.scope {
        let _ = write!(out, " \"{sc}\"");
    }
    if let Some(c) = &h.cwd {
        let _ = write!(out, " in {}", c.rsplit('/').next().unwrap_or(c));
    }
    let _ = write!(out, ", {}", ago(now, h.since));
    out
}

/// `agent-fleet sent`: each of `me`'s tells, its recipient and where it is.
pub fn outbox(s: &State, me: &str, now: DateTime<Utc>) -> String {
    use crate::state::MailStatus;
    let mut out = String::new();
    for (id, to, since, st) in s.outbox(me) {
        let st = match st {
            MailStatus::Sent => "sent".to_string(),
            MailStatus::Delivered => s.delivered_at(id).map_or_else(
                || "unread".to_string(),
                |at| format!("unread {}", ago(now, at)),
            ),
            MailStatus::Read => "read".to_string(),
            MailStatus::DeadLettered => "dead-lettered".to_string(),
            MailStatus::Dropped => "dropped".to_string(),
        };
        let _ = writeln!(out, "{id}  {:>7}  → {to}  {st}", ago(now, since));
    }
    let me = s.current(me);
    for (id, p) in s.across() {
        if p.outgoing() && s.current(&p.from) == me {
            out.push_str(&peer_line(id, p, now));
        }
    }
    if out.is_empty() {
        out.push_str("no tells sent in the last 24 h\n");
    }
    out
}

/// Each machine's heavy queue (#2598): how many run and wait, each by its agent, and what holds
/// the next one. Empty when nothing runs or waits.
pub fn heavy(s: &State, now: DateTime<Utc>) -> String {
    let mut out = String::new();
    for q in queues(s) {
        let of = q.waiting.len();
        let _ = writeln!(
            out,
            "\nHEAVY {}: {} run, {of} wait for the machine",
            q.host, q.count
        );
        let mut line = |what: &str, j: &QueueJob| {
            let who = j.agent.map_or_else(
                || format!("no agent (process {})", j.pid),
                |a| short(a).to_string(),
            );
            let _ = writeln!(
                out,
                "  {what:<14} {:>7}  {who:<24} {}",
                ago(now, j.since),
                j.scope.as_ref().map_or("?", |s| s.as_str())
            );
        };
        let runs = if q.oldest_only {
            "runs (oldest)"
        } else {
            "runs"
        };
        for j in &q.running {
            line(runs, j);
        }
        for (i, w) in q.waiting.iter().enumerate() {
            line(&format!("waits {}/{of}", i + 1), w);
        }
        let unnamed = q.count.saturating_sub(q.running.len());
        if q.oldest_only && unnamed > 0 {
            let _ = writeln!(out, "  this host names only the oldest running job");
        } else if unnamed > 0 {
            let _ = writeln!(out, "  and {unnamed} more run");
        }
        if let Some(next) = q.next {
            let _ = writeln!(out, "  {next}");
        }
    }
    out
}

/// One tell across hubs (#2570), as `sent`, `read` and `ps` show it.
pub fn peer_line(id: &str, p: &crate::state::PeerTell, now: DateTime<Utc>) -> String {
    let reminded = if p.chase.told() { "  no answer" } else { "" };
    format!(
        "{id}  {:>7}  {} → {}  {} {}  {}{reminded}\n",
        ago(now, p.since),
        p.from,
        p.to,
        p.kind,
        p.reference,
        p.phase.word()
    )
}

/// The `ps` and `board` section of the tells across hubs; nothing while there are none.
fn across_section(out: &mut String, s: &State, now: DateTime<Utc>) {
    if s.peer_tells.is_empty() {
        return;
    }
    let open = s.across().iter().filter(|(_, p)| p.unanswered()).count();
    let _ = writeln!(
        out,
        "\n== across hubs ({}, {open} unanswered)",
        s.peer_tells.len()
    );
    out.push_str(&across(s, now));
}

/// Every tell across hubs, the unanswered first: what was asked of whom (#2570).
pub fn across(s: &State, now: DateTime<Utc>) -> String {
    let mut out: String = s
        .across()
        .iter()
        .map(|(id, p)| peer_line(id, p, now))
        .collect();
    if out.is_empty() {
        out.push_str("no tells across hubs\n");
    }
    out
}

/// Each held or queued-for resource, then the capacity rules.
pub fn resources(s: &State, now: DateTime<Utc>) -> String {
    let mut out = String::new();
    // The heavy queue has a part of its own (`heavy`).
    let others = s.resources.iter();
    for (key, r) in others.filter(|(_, r)| r.resource != crate::heavy::HEAVY) {
        let holder = r
            .holder
            .as_ref()
            .map_or("free".to_string(), |h| hold(now, h));
        let _ = writeln!(out, "{key:<24} {holder}");
        for (i, w) in r.waiting.iter().enumerate() {
            let _ = writeln!(out, "{:<24}   {}. {}", "", i + 1, hold(now, w));
        }
    }
    for (key, l) in &s.limits {
        let until = l.until.map_or(String::new(), |u| {
            if now >= u {
                " expired".to_string()
            } else {
                format!(" until {}", at(now, u))
            }
        });
        let _ = writeln!(
            out,
            "{key:<24} rule: at most {} of {}{until}",
            l.max,
            l.resources.join(" / ")
        );
    }
    out
}

/// `<host>:<kind>  plan  5h 45% (resets 22:10) · week 8%  read 3m ago  EXHAUSTED`.
pub fn quotas(s: &State, now: DateTime<Utc>) -> String {
    let mut out = String::new();
    for (key, q) in &s.quotas {
        let windows = q
            .windows
            .iter()
            .map(|w| match w.resets_at {
                Some(r) => format!("{} {:.0}% (resets {})", w.name, w.used_pct, at(now, r)),
                None => format!("{} {:.0}%", w.name, w.used_pct),
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let _ = writeln!(
            out,
            "{key:<20} {:<8}{windows}  read {} ago{}",
            q.plan.as_deref().unwrap_or("-"),
            ago(now, q.read_at),
            if q.exhausted_at(now) {
                "  EXHAUSTED"
            } else {
                ""
            },
        );
    }
    out
}

fn state_name<T: serde::Serialize>(v: T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// `kind` for views: `kind·profile` when the fleet spawned the agent.
pub fn kind_profile(s: &State, id: &str, kind: Option<&str>) -> String {
    // Marked, so a reader sees why the fleet does not retire it (#1382).
    let adopted = if s.adopted(id) { " adopted" } else { "" };
    match (kind, s.profile_of(id)) {
        (Some(k), Some(p)) => format!("{k}·{p}{adopted}"),
        (Some(k), None) => k.to_string(),
        (None, Some(p)) => format!("?·{p}{adopted}"),
        (None, None) => "-".into(),
    }
}

/// What each agent runs on, in the board's words (#3258): `Claude Code · Opus 5.6`. Where the
/// model was not counted, the one it was started with stands there, as `started with …`; where
/// none is known its profile, the one `ps` shows: `Cursor · profile fast`. What is not known is
/// left out, never guessed.
pub fn running_on(s: &State) -> BTreeMap<&str, String> {
    s.agents
        .iter()
        .filter_map(|(id, a)| {
            let kind = a.kind.as_deref();
            let program = kind.and_then(crate::program::Program::of);
            let title = program.map(|p| p.title).or(kind);
            let words = |m: &str| {
                let words = program.and_then(|p| p.model_words).and_then(|f| f(m));
                words.unwrap_or_else(|| m.to_string())
            };
            let profile = s.profile_of(id).map(|p| format!("profile {p}"));
            let started = || Some(format!("started with {}", words(started_with(s, id, a)?)));
            let rest = model_of(s, id, a).map(words).or_else(started).or(profile);
            let line = match (title, rest) {
                (Some(title), Some(rest)) => format!("{title} · {rest}"),
                (Some(title), None) => title.to_string(),
                (None, rest) => rest?,
            };
            Some((id.as_str(), line))
        })
        .collect()
}

/// The model its spawn's answer says it was started with, for the life that answer is about: one
/// that came up after it was started by something else.
fn started_with<'s>(s: &'s State, id: &str, a: &crate::state::Agent) -> Option<&'s str> {
    let sp = s.spawn_of(id)?;
    let result = sp.result().filter(|r| r.ok)?;
    let up = ulid::Ulid::from_string(&a.life).ok()?.timestamp_ms();
    let answered = u64::try_from(sp.answered()?.timestamp_millis()).ok()?;
    result.model.as_deref().filter(|_| up <= answered)
}

/// The model the agent wrote most with on the newest day its host counted tokens for it, since
/// this incarnation began: a report names every model of a session, its helpers' too.
fn model_of<'s>(s: &'s State, id: &str, a: &crate::state::Agent) -> Option<&'s str> {
    let began = ulid::Ulid::from_string(&a.life)
        .ok()
        .and_then(|u| DateTime::from_timestamp_millis(u.timestamp_ms() as i64))
        .map(|t| t.date_naive());
    s.tokens
        .days
        .iter()
        .rev()
        .take_while(|(day, _)| began.is_none_or(|b| **day >= b))
        .find_map(|(_, entries)| {
            let mut output: BTreeMap<&str, u64> = BTreeMap::new();
            for e in entries.iter().filter(|e| e.agent == id && e.host == a.host) {
                for m in &e.models {
                    *output.entry(&m.model).or_default() += m.output.unwrap_or(0);
                }
            }
            output
                .into_iter()
                .max_by_key(|(_, out)| *out)
                .map(|(m, _)| m)
        })
}

/// The fleet's hosts for `ps`: machine load, memory and disk, with the pressure reason when
/// either default spawn limit is exceeded. Detailed limits live in fleet.toml; this compact view
/// marks the defaults so an operator sees the same red flag the board and doctor show.
pub fn hosts(s: &State, now: DateTime<Utc>) -> String {
    let mut out = format!(
        "{:<18} {:>15} {:>15} {:>17} {:>8}  NOTE
",
        "HOST", "LOAD5", "MEMORY", "DISK FREE", "REPORTED"
    );
    for (name, h) in &s.hosts {
        let gb = |b: u64| b as f64 / 1e9;
        let (load, mem) = h.machine.as_ref().map_or_else(
            || ("-".into(), "-".into()),
            |m| {
                (
                    format!(
                        "{:.1}/{} ({:.1}/c)",
                        m.load5,
                        m.cores,
                        m.load5 / m.cores.max(1) as f64
                    ),
                    format!("{:.1}/{:.1} GB", gb(m.memory_used), gb(m.memory_total)),
                )
            },
        );
        let pressure = h.pressure(&crate::state::Limits::default());
        let _ = writeln!(
            out,
            "{name:<18} {load:>15} {mem:>15} {:>17} {:>8}  {}",
            format!("{:.1}/{:.1} GB", gb(h.disk_free), gb(h.disk_total)),
            ago(now, h.ts),
            h.away
                .iter()
                .filter(|_| crate::doctor::host_live(h.ts, now))
                .chain(&h.mux_down)
                .chain(&pressure)
                .cloned()
                .chain(
                    h.machine
                        .as_ref()
                        .and_then(|m| m.power)
                        .filter(|_| crate::doctor::host_live(h.ts, now))
                        .and_then(|p| p.words()),
                )
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    out
}

/// A detached job `ps` lists beyond the `proc.detached` records: a reparented root the
/// host's attribution still gives to a live agent — a nohup'd gate shows under its owner
/// (#449). `since` is the process's start.
pub struct DetachedRoot {
    pub host: String,
    pub pid: u32,
    pub cmd: String,
    pub agent: String,
    pub since: Option<DateTime<Utc>>,
}

/// The group `ps`, the tui and the board give the sessions the fleet did not start
/// (`State.unmanaged`), and what it means. Read only: nothing acts on one (#902).
pub const OUTSIDE_TITLE: &str = "Running outside the fleet";
pub const OUTSIDE_NOTE: &str = "The fleet sees these, but cannot message, steer or retire them; \
                                new work started with `agent-fleet spawn` is managed.";

/// Those sessions: by host, the longest running first.
pub fn outside(s: &State) -> Vec<&crate::state::Unmanaged> {
    let mut all: Vec<_> = s.unmanaged.values().collect();
    all.sort_by_key(|u| (&u.host, u.running_since(), u.pid));
    all
}

/// The stop's kind, and how often it asked when that is too often (#2894).
fn stuck_column(s: &State, id: &str, now: DateTime<Utc>) -> String {
    let cause = s.episodes.get(id).map(|st| &st.cause);
    // A quota, an account or an error that stands says more than how often it asked.
    let asks = matches!(cause, None | Some(crate::state::EpisodeCause::Permission))
        .then(|| crate::asking::too_often(s, id, now))
        .flatten();
    match asks {
        Some(a) if a.times >= crate::asking::TIMES => format!("permission x{}", a.times),
        Some(_) => "permission".into(),
        None => cause.map(|c| c.kind().name()).unwrap_or_default().into(),
    }
}

pub fn ps(s: &State, now: DateTime<Utc>, checkouts: &crate::broadcast::Checkouts) -> String {
    ps_in(s, now, checkouts, &[])
}

/// Under the agents of `ps`: the tasks an agent holds that wait, and for whom. `ui --text` leaves it out,
/// as its tasks say it.
pub fn waiting_tasks(s: &State, now: DateTime<Utc>) -> String {
    let mut out = String::new();
    for (id, t) in s.tasks.iter().filter(|(_, t)| t.owner().is_some()) {
        if let Some(w) = s.task_wait(id, t) {
            let _ = writeln!(out, "{id:<28} {}", visible(&w.short(now)));
        }
    }
    if out.is_empty() {
        return out;
    }
    format!("\nTASKS THAT WAIT\n{out}")
}

pub fn ps_in(
    s: &State,
    now: DateTime<Utc>,
    checkouts: &crate::broadcast::Checkouts,
    roots: &[DetachedRoot],
) -> String {
    let mut out = format!(
        "{:<44} {:<13} {:<13} {:>7} {:>6} {:>5}  {:<14} {:<9} {:<12} {:<10} {:<22} {:<10} TASK\n",
        "AGENT",
        "STATE",
        "STUCK",
        "FOR",
        "RSS",
        "CPU",
        "KIND",
        "ROLE",
        "LEAD",
        "PENDING",
        "REPO",
        "PARKED"
    );
    for (id, a) in &s.agents {
        let task = s
            .tasks
            .iter()
            .filter(|(t, _)| s.owner_of(t) == Some(id))
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let role = s.roles.get(id);
        let _ = writeln!(
            out,
            "{id:<44} {:<13} {:<13} {:>7} {:>6} {:>5}  {:<14} {:<9} {:<12} {:<10} {:<22} {:<10} {}",
            match (a.state, heavy_place(s, id)) {
                (AgentState::Done | AgentState::Idle, Some((n, of))) => {
                    // Short, for the column; the HEAVY part says what it waits for.
                    format!("waits {n}/{of}")
                }
                (AgentState::Done, None) if a.bg_job => "done (bg job)".to_string(),
                _ => state_name(a.state),
            },
            stuck_column(s, id, now),
            ago(now, a.since),
            // The whole process tree, as the host last sampled it; blank before a sample.
            a.usage
                .as_ref()
                .and_then(|u| u.rss_kb)
                .map_or(String::new(), |kb| format!("{:.1}G", kb as f64 / 1048576.0)),
            a.usage
                .as_ref()
                .and_then(|u| u.cpu_pct)
                .map_or(String::new(), |c| format!("{c}%")),
            kind_profile(s, id, a.kind.as_deref()),
            role.map(|r| r.level.short()).unwrap_or(""),
            role.and_then(|r| r.lead.as_deref())
                .map(short)
                .unwrap_or(""),
            match s.pending_for(id) {
                (0, _) => String::new(),
                (n, old) => format!("{n} ({})", old.map_or(String::new(), |o| ago(now, o))),
            },
            crate::broadcast::repo_of(s, id, checkouts).unwrap_or_else(|| "none".into()),
            crate::doctor::parked(s, id, a, now).unwrap_or_default(),
            if task.is_empty() { "-" } else { &task }
        );
    }
    if s.agents.is_empty() {
        out.push_str("(no agents up)\n");
    }
    if !s.unmanaged.is_empty() {
        let _ = writeln!(
            out,
            "\n{}\n{OUTSIDE_NOTE}\n{:<8} {:<16} {:>7}  FOLDER",
            OUTSIDE_TITLE.to_uppercase(),
            "PROGRAM",
            "HOST",
            "FOR"
        );
        for u in outside(s) {
            let _ = writeln!(
                out,
                "{:<8} {:<16} {:>7}  {}",
                u.program,
                u.host,
                ago(now, u.running_since()),
                u.cwd.as_deref().unwrap_or("?")
            );
        }
    }
    // Seats per profile: busy, parked on an external wait, idle (#1177).
    let seats = crate::doctor::seat_counts(s, now);
    if !seats.is_empty() {
        let _ = writeln!(
            out,
            "\n{:<14} {:<28} {:>5} {:>7} {:>5}",
            "SEATS", "REPO", "BUSY", "PARKED", "IDLE"
        );
        for ((profile, repo), [busy, parked, idle]) in seats {
            let _ = writeln!(
                out,
                "{profile:<14} {repo:<28} {busy:>5} {parked:>7} {idle:>5}"
            );
        }
    }
    if !s.hosts.is_empty() {
        let _ = write!(
            out,
            "
HOSTS
{}",
            hosts(s, now)
        );
    }
    let kept = s.rule_refused();
    if !kept.is_empty() {
        let _ = writeln!(out, "\n{:<44} {:>7}  WHY", "NOT CLEANED UP", "ASKED");
        for (id, r, why) in kept {
            let _ = writeln!(out, "{id:<44} {:>7}  {why}", ago(now, r.since));
        }
    }
    let behind: Vec<_> = s
        .agents
        .iter()
        .filter_map(|(id, a)| Some((id, a.usage.as_ref()?.behind.as_ref()?)))
        .collect();
    if !behind.is_empty() {
        let _ = writeln!(
            out,
            "\n{:<44} {:<10} {:<10} TO UPDATE",
            "BEHIND", "RUNS", "INSTALLED"
        );
        for (id, b) in behind {
            let _ = writeln!(
                out,
                "{id:<44} {:<10} {:<10} agent-fleet restart {id}",
                b.running, b.installed
            );
        }
    }
    if !s.context.is_empty() {
        let _ = writeln!(
            out,
            "\n{:<44} {:>8}  {:<8} SESSION",
            "CONTEXT", "TOKENS", "READ"
        );
        for (id, c) in &s.context {
            let _ = writeln!(
                out,
                "{id:<44} {:>8}  {:<8} {}",
                c.tokens,
                ago(now, c.at),
                c.session.as_deref().unwrap_or("-")
            );
        }
    }
    out.push_str(&heavy(s, now));
    let res = resources(s, now);
    if !res.is_empty() {
        let _ = write!(out, "\n{:<24} HOLDER / QUEUE\n{res}", "RESOURCE");
    }
    let q = quotas(s, now);
    if !q.is_empty() {
        let _ = write!(out, "\n{:<20} PLAN    WINDOWS\n{q}", "QUOTA");
    }
    let kept: Vec<String> = s
        .kepts()
        .filter(|k| s.keep_live(k, now))
        .map(|k| {
            let mut l = format!("{}:{}  {} — {}", k.host, k.pid, k.why, k.agent);
            if k.by != k.agent {
                l += &format!(" (by {})", k.by);
            }
            if let Some(u) = k.until {
                l += &format!("  until {}", at(now, u));
            }
            l
        })
        .chain(
            s.services()
                .map(|v| format!("{}:{}  service {}", v.host, v.pid, v.unit)),
        )
        .collect();
    if !kept.is_empty() {
        let _ = write!(out, "\n{:<12} WHY — OWNER\n{}\n", "KEPT", kept.join("\n"));
    }
    // A `run --detach` group, its owner named: `ps` is where a stray's "who asked for this"
    // is answered without a scan (#449). `roots` are the attributed reparented roots the
    // caller computed on the host — marked jobs that never wrote a record.
    let mut detached: Vec<String> = s
        .detached
        .values()
        .map(|d| {
            format!(
                "{}:{}  {} — {}  ({} ago)",
                d.host,
                d.pid,
                d.cmd.as_deref().unwrap_or("?"),
                short(&d.agent),
                ago(now, d.since)
            )
        })
        .collect();
    detached.extend(roots.iter().map(|r| {
        format!(
            "{}:{}  {} — {}  ({} ago)",
            r.host,
            r.pid,
            r.cmd,
            short(&r.agent),
            r.since.map(|t| ago(now, t)).unwrap_or_default()
        )
    }));
    if !detached.is_empty() {
        let _ = write!(
            out,
            "\n{:<12} CMD — OWNER\n{}\n",
            "DETACHED",
            detached.join("\n")
        );
    }
    for (id, m) in &s.merges {
        let r = &m.request;
        if let Some(u) = s.untaken.get(id) {
            let _ = writeln!(
                out,
                "\nmerge {}#{} has not begun: {}",
                r.repo,
                r.pr,
                u.says(m)
            );
        }
        if let Some(why) = m.waiting() {
            let _ = writeln!(
                out,
                "\nmerge {}#{} on {} waits: {why}",
                r.repo, r.pr, r.host
            );
        }
    }
    out.push_str(&batches(s, now));
    across_section(&mut out, s, now);
    if s.queued.values().any(|q| q.phase.open()) {
        let _ = writeln!(
            out,
            "\n{:<28} {:<16} {:<10} {:>7}  {:<12} REASON",
            "QUEUED", "TARGET", "HOST", "FOR", "BY"
        );
        for (id, q) in s.queued.iter().filter(|(_, q)| q.phase.open()) {
            let place = crate::queued::place(s, id, now).unwrap_or(0);
            let _ = writeln!(
                out,
                "{id:<28} {:<16} {:<10} {:>7}  {:<12} {}",
                q.request.target,
                format!("{} #{place}", q.request.host),
                ago(now, q.since),
                short(&q.by),
                q.request.reason
            );
        }
    }
    out
}

/// A line for each open batch merge (#2006), and for a repository with none its last one.
fn batches(s: &State, now: DateTime<Utc>) -> String {
    let mut repos: BTreeMap<String, Vec<&Batch>> = BTreeMap::new();
    for b in s.batches.values() {
        repos.entry(b.repo.to_lowercase()).or_default().push(b);
    }
    let mut out = String::new();
    for of in repos.values() {
        let mut shown: Vec<&Batch> = of.iter().copied().filter(|b| !b.ended()).collect();
        if shown.is_empty() {
            shown.extend(of.iter().copied().max_by_key(|b| b.last));
        }
        for b in shown {
            let _ = writeln!(
                out,
                "\nbatch {} {}: {}, {} ago",
                b.repo,
                numbers(b.members.iter().map(|m| m.pr)),
                batch_step(b),
                ago(now, b.last)
            );
        }
    }
    out
}

fn numbers(prs: impl IntoIterator<Item = u64>) -> String {
    let prs: Vec<String> = prs.into_iter().map(|n| format!("#{n}")).collect();
    prs.join(" ")
}

/// Where `b` is, or how it ended.
fn batch_step(b: &Batch) -> String {
    let queued = b.queued();
    // `red` is how long a stack of the queued PRs was red twice; it is then halved.
    let halving = |prs: usize| match b.red {
        Some(red) => format!("halving, the first {prs} of {red} red: "),
        None => String::new(),
    };
    let of = |want: fn(&MemberState) -> bool| {
        numbers(b.members.iter().filter(|m| want(&m.state)).map(|m| m.pr))
    };
    let outcome = || {
        let mut said = String::new();
        for (word, prs) in [
            ("merged", of(|s| matches!(s, MemberState::Merged { .. }))),
            ("broke", of(|s| matches!(s, MemberState::Broke { .. }))),
            ("left out", of(|s| matches!(s, MemberState::LeftOut { .. }))),
        ] {
            if !prs.is_empty() {
                let _ = write!(said, "; {word} {prs}");
            }
        }
        said
    };
    match &b.phase {
        BatchPhase::Done => format!("done{}", outcome()),
        BatchPhase::Stopped { why } => {
            // Another program's words: no control character of theirs reaches the terminal.
            let why = why.lines().next().unwrap_or("");
            let why = why.chars().map(|c| if c.is_control() { ' ' } else { c });
            let why: String = why.take(120).collect();
            format!("stopped: {why}{}", outcome())
        }
        BatchPhase::Checking { prs, again, .. } => format!(
            "{}checking round {}{}: {}",
            halving(prs.len()),
            b.round,
            if *again { ", a second time" } else { "" },
            numbers(prs.iter().copied())
        ),
        BatchPhase::Red { prs, .. } => format!(
            "round {} red once, to be checked again: {}",
            b.round,
            numbers(prs.iter().copied())
        ),
        BatchPhase::Open => match b.next() {
            Some(Next::Merge(pr)) => {
                let merged = b.members.iter();
                let merged = merged.filter(|m| matches!(m.state, MemberState::Merged { .. }));
                let merged = merged.count();
                format!("merging #{pr}, {} of {}", merged + 1, merged + queued.len())
            }
            Some(Next::Check(n)) => {
                let next = numbers(queued.iter().copied().take(n));
                format!("{}next check: {next}", halving(n))
            }
            Some(Next::Blame(pr)) => format!("#{pr} breaks the check"),
            Some(Next::Done) | None => "ending".into(),
        },
    }
}

/// `agent-fleet role <agent>` and the TUI's agent detail: the level and domain, the chain of
/// leads up to the root, and the direct reports. Empty when no role is declared.
pub fn role_lines(s: &State, id: &str, now: DateTime<Utc>) -> Vec<String> {
    let Some(r) = s.roles.get(id) else {
        return Vec::new();
    };
    let domain = r
        .domain
        .as_ref()
        .map(|d| format!(" · {d}"))
        .unwrap_or_default();
    let mut lines = vec![format!(
        "{id}  {}{domain}  ({} ago, by {})",
        r.level,
        ago(now, r.since),
        r.by
    )];
    let chain: Vec<String> = s
        .chain(id)
        .iter()
        .map(|l| {
            s.roles.get(*l).map_or_else(
                || short(l).to_string(),
                |r| format!("{} ({})", short(l), r.level.short()),
            )
        })
        .collect();
    if !chain.is_empty() {
        lines.push(format!("  reports to {}", chain.join(" → ")));
    }
    let reports: Vec<String> = s
        .led_by(id)
        .iter()
        .map(|k| format!("{} ({})", short(k), s.roles[*k].level.short()))
        .collect();
    if !reports.is_empty() {
        lines.push(format!("  reports: {}", reports.join(", ")));
    }
    lines
}

/// `agent-fleet role <agent>` as text.
pub fn role(s: &State, id: &str, now: DateTime<Utc>) -> String {
    let lines = role_lines(s, id, now);
    if lines.is_empty() {
        return format!("{id}: no role declared\n");
    }
    lines.join("\n") + "\n"
}

pub fn tasks(s: &State, all: bool, now: DateTime<Utc>) -> String {
    let mut out = format!(
        "{:<28} {:<15} {:>7}  {:<36} TITLE\n",
        "TASK", "STATE", "FOR", "OWNER"
    );
    for (id, t) in s
        .tasks
        .iter()
        .filter(|(_, t)| all || !t.state().is_terminal())
    {
        let blocked = if t.blocked_by.is_empty() {
            String::new()
        } else {
            format!(
                "  [blocked by {}]",
                t.blocked_by.iter().cloned().collect::<Vec<_>>().join(", ")
            )
        };
        let due = t.due.as_ref().map_or_else(String::new, |d| {
            format!("  [due {}]", d.at.format("%Y-%m-%dT%H:%MZ"))
        });
        let waits = s.task_wait(id, t);
        let _ = writeln!(
            out,
            "{id:<28} {:<15} {:>7}  {:<36} {}{blocked}{due}",
            match (t.state(), &waits) {
                (crate::event::TaskState::Working, Some(w)) if w.holds => "waits".to_string(),
                (state, _) => state_name(state),
            },
            ago(now, t.since),
            t.owner_or_finisher().unwrap_or("-"),
            crate::event::clean_title(&t.title)
        );
        if let Some(w) = waits {
            let _ = writeln!(out, "    {}", visible(&w.short(now)));
        }
    }
    out
}

/// The open asks, oldest first (`ask ls`): id, age, task, asker and the question's head.
pub fn asks(s: &State, now: DateTime<Utc>) -> String {
    let mut out = format!(
        "{:<28} {:>7}  {:<24} {:<24} {:<24} QUESTION\n",
        "ASK", "AGE", "TASK", "ASKER", "FOR"
    );
    for (id, state, a) in s
        .asks
        .iter()
        .filter_map(|(id, x)| x.open().map(|a| (id, x, a)))
    {
        let waits_on = match state {
            crate::state::AskState::Passed(p) => format!("card {}", p.card),
            _ => s.answerer(a).unwrap_or_else(|| "operator".into()),
        };
        let _ = writeln!(
            out,
            "{id:<28} {:>7}  {:<24} {:<24} {waits_on:<24} {}",
            ago(now, a.since),
            a.task.as_deref().unwrap_or("-"),
            a.by,
            a.question.lines().next().unwrap_or("")
        );
    }
    out
}

/// One decision as `decisions` and `ask` print it: when, where, whose, and the words.
pub fn found(f: &crate::state::decisions::search::Found, now: DateTime<Utc>) -> String {
    let who = match f.whose.as_str() {
        "operator" => "the operator".to_string(),
        "chat" => format!("the operator, as {} wrote it down", short(&f.by)),
        _ => format!("{} (an agent)", short(&f.by)),
    };
    let asked = f.question.as_deref().map_or_else(String::new, |q| {
        format!("    asked: {}\n", visible(q).replace('\n', " "))
    });
    format!(
        "  {} {} ago, {}, by {who}\n{asked}    said:  {}\n",
        f.ask.as_deref().unwrap_or(&f.id),
        ago(now, f.at),
        f.task.as_deref().unwrap_or(&f.project),
        visible(&f.words).replace('\n', " "),
    )
}

/// Another agent's text as a terminal may show it: each character a reader does not see, or
/// that reorders the text, is written out. Line ends stay.
pub fn visible(text: &str) -> String {
    text.chars()
        .map(|c| match c != '\n' && crate::state::is_hidden_char(c) {
            true => format!("⟨U+{:04X}⟩", u32::from(c)),
            false => c.to_string(),
        })
        .collect()
}

/// One question as `ask show` prints it, its texts already [`visible`].
#[derive(Debug, serde::Serialize)]
pub struct Card {
    id: String,
    /// `open`, `answered` or `withdrawn`.
    state: &'static str,
    asker: String,
    task: Option<String>,
    /// Whom it waits on, or waited on: `operator`, an agent, or the card that passes it on.
    #[serde(rename = "for")]
    waits_on: String,
    age: String,
    question: String,
    choices: Vec<String>,
    recommendation: Option<String>,
    rule: Option<String>,
    why: Option<String>,
    context: Option<String>,
    /// The commands the asker proposes to the operator.
    commands_not_to_be_run_by_an_agent: Vec<String>,
    answer: Option<CardAnswer>,
    withdrawn: Option<CardWithdrawn>,
}

#[derive(Debug, serde::Serialize)]
struct CardAnswer {
    text: String,
    /// `operator` or the agent that answered.
    by: String,
    /// The answer approves the question's exact text.
    approves: bool,
    /// Whether the asker's host saw it take the answer.
    taken: bool,
}

#[derive(Debug, serde::Serialize)]
struct CardWithdrawn {
    reason: String,
    by: String,
    /// What the operator answered in chat, when that is why.
    chat_answer: Option<String>,
    /// The chat that was handed the work wrote it (#2192), not an agent that reports it.
    from_chat: bool,
}

impl Card {
    /// `None`: the state holds no ask of this id.
    pub fn of(s: &State, id: &str, now: DateTime<Utc>) -> Option<Card> {
        use crate::state::AskState;
        let held = s.asks.get(id)?;
        let (ask, state, answered, withdrawn) = match held {
            AskState::Open(a) => (a, "open", None, None),
            AskState::Passed(p) => (&p.ask, "open", None, None),
            // A change not yet sent: the answer before it is still the one in force.
            AskState::Pending(p) => match &p.prior {
                Some(a) => (&p.ask, "answered", Some(&**a), None),
                None => (&p.ask, "open", None, None),
            },
            AskState::Answered(a) => (&a.ask, "answered", Some(a), None),
            AskState::Withdrawn(w) => (&w.ask, "withdrawn", None, Some(w)),
        };
        let waits_on = match held {
            AskState::Passed(p) => format!("card {}", p.card),
            AskState::Open(a) => s.answerer(a).unwrap_or_else(|| "operator".into()),
            _ => ask.addressee.clone().unwrap_or_else(|| "operator".into()),
        };
        let mut context = Vec::new();
        let mut commands = Vec::new();
        for line in ask.context.as_deref().unwrap_or("").lines() {
            match crate::state::parse_command_line(line) {
                Some((Some(machine), c)) => commands.push(visible(&format!("on {machine}: {c}"))),
                Some((None, c)) => commands.push(visible(c)),
                None => context.push(line),
            }
        }
        let context = visible(context.join("\n").trim());
        let shown = |t: &Option<String>| t.as_deref().map(visible);
        Some(Card {
            id: visible(id),
            state,
            asker: visible(&ask.by),
            task: shown(&ask.task),
            waits_on: visible(&waits_on),
            age: ago(now, ask.since),
            question: visible(&ask.question),
            choices: ask.options.iter().map(|o| visible(o)).collect(),
            recommendation: shown(&ask.recommendation),
            rule: shown(&ask.rule),
            why: shown(&ask.why),
            context: Some(context).filter(|c| !c.is_empty()),
            commands_not_to_be_run_by_an_agent: commands,
            answer: answered.map(|a| CardAnswer {
                text: visible(&a.answer),
                by: visible(a.by.as_deref().unwrap_or("operator")),
                approves: a.approve,
                taken: a.acked.is_some(),
            }),
            withdrawn: withdrawn.map(|w| CardWithdrawn {
                reason: visible(&w.reason),
                by: visible(&w.by),
                chat_answer: shown(&w.answer),
                from_chat: s.writes_as_chat(&w.by),
            }),
        })
    }

    /// Who asks and on which task, while the question is open and waits on the operator.
    pub fn waits_on_the_person(&self) -> Option<(&str, Option<&str>)> {
        (self.state == "open" && self.waits_on == "operator")
            .then_some((&self.asker, self.task.as_deref()))
    }

    pub fn text(&self) -> String {
        // A line of a card's text is indented, so that none passes for a label of this page.
        let body = |t: &str| format!("  {}\n", t.replace('\n', "\n  "));
        let mut out = format!("{}  {}, raised {} ago\n", self.id, self.state, self.age);
        let _ = writeln!(out, "asker: {}", self.asker);
        let _ = writeln!(out, "task: {}", self.task.as_deref().unwrap_or("-"));
        let _ = writeln!(out, "for: {}", self.waits_on);
        let mut part = |label: &str, t: &str| {
            let _ = write!(out, "{label}:\n{}", body(t));
        };
        part("question", &self.question);
        if !self.choices.is_empty() {
            let choices: Vec<String> = self.choices.iter().map(|c| format!("- {c}")).collect();
            part("choices", &choices.join("\n"));
        }
        for (label, t) in [
            ("recommendation", &self.recommendation),
            ("rule", &self.rule),
            ("why", &self.why),
            ("context", &self.context),
        ] {
            if let Some(t) = t {
                part(label, t);
            }
        }
        if !self.commands_not_to_be_run_by_an_agent.is_empty() {
            part(
                "proposed commands (not to be run by an agent)",
                &self.commands_not_to_be_run_by_an_agent.join("\n"),
            );
        }
        if let Some(a) = &self.answer {
            let approval = match a.approves {
                true => ", as an approval of the question's exact text",
                false => "",
            };
            let taken = match a.taken {
                true => "the asker has taken it",
                false => "not yet taken by the asker",
            };
            part(&format!("answer, by {}{approval}; {taken}", a.by), &a.text);
        }
        if let Some(w) = &self.withdrawn {
            part(&format!("withdrawn, by {}", w.by), &w.reason);
            if let Some(a) = &w.chat_answer {
                match w.from_chat {
                    true => part(&format!("answered from the chat {}", w.by), a),
                    false => part("the operator's answer in chat", a),
                }
            }
        }
        out
    }
}

pub fn task(s: &State, id: &str, now: DateTime<Utc>) -> Option<String> {
    let t = s.tasks.get(id)?;
    let mut out = format!("{id}  {}\n", crate::event::clean_title(&t.title));
    let _ = writeln!(out, "  project   {}", t.project);
    let waits = s.task_wait(id, t);
    let _ = match (t.state(), &waits) {
        (crate::event::TaskState::Working, Some(w)) if w.holds => {
            writeln!(out, "  state     waiting ({})", ago(now, t.since))
        }
        (state, _) => writeln!(
            out,
            "  state     {} for {}",
            state_name(state),
            ago(now, t.since)
        ),
    };
    if let Some(w) = &waits {
        let _ = writeln!(out, "  {}", visible(&w.to_string()));
    }
    let _ = writeln!(out, "  owner     {}", t.owner_or_finisher().unwrap_or("-"));
    if let Some(l) = &t.lead {
        let _ = writeln!(out, "  lead      {l}");
    }
    if let Some(u) = &t.url {
        let _ = writeln!(out, "  spec      {u}");
    }
    if let Some(due) = &t.due {
        let when = match due.at > now {
            true => format!("in {}", ago(due.at, now)),
            false => format!("{} ago", ago(now, due.at)),
        };
        let _ = writeln!(
            out,
            "  due       {} ({when})",
            due.at.format("%Y-%m-%dT%H:%MZ")
        );
    }
    if let Some(reason) = &t.reason {
        let _ = writeln!(out, "  said      {}", visible(reason));
    }
    for d in &t.blocked_by {
        let _ = writeln!(out, "  blocked by {d}");
    }
    let blocks: Vec<_> = s
        .tasks
        .iter()
        .filter(|(_, o)| o.blocked_by.contains(id))
        .map(|(k, _)| k.as_str())
        .collect();
    if !blocks.is_empty() {
        let _ = writeln!(out, "  blocks    {}", blocks.join(", "));
    }
    for (bid, b) in s
        .blockers
        .iter()
        .filter(|(_, b)| b.task.as_deref() == Some(id))
    {
        let _ = writeln!(
            out,
            "  BLOCKER {bid}: {} ({} ago, by {}){}{}",
            b.what,
            ago(now, b.since),
            b.by,
            b.owner
                .as_ref()
                .map_or_else(String::new, |o| format!(" owner={}", visible(o))),
            b.unblocks_when
                .as_ref()
                .map_or_else(String::new, |u| format!(" unblocks when: {}", visible(u)))
        );
    }
    for (aid, a) in s
        .asks
        .iter()
        .filter_map(|(id, a)| a.open().map(|a| (id, a)))
        .filter(|(_, a)| a.task.as_deref() == Some(id))
    {
        let _ = writeln!(
            out,
            "  ASK {aid}: {} [{}]",
            a.question,
            a.options.join(" | ")
        );
    }
    for h in &t.handoffs {
        let _ = writeln!(out, "  handoff   {h}");
    }
    Some(out)
}

pub fn board(s: &State, now: DateTime<Utc>) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "== agents ({})", s.agents.len());
    out.push_str(&ps(s, now, &Default::default()));
    let _ = writeln!(
        out,
        "\n== tasks ({} open)",
        s.tasks
            .values()
            .filter(|t| !t.state().is_terminal())
            .count()
    );
    out.push_str(&tasks(s, false, now));
    let _ = writeln!(out, "\n== blockers ({})", s.blockers.len());
    for (id, b) in &s.blockers {
        let _ = writeln!(
            out,
            "{id}  {:>7}  {}  {}  owner={}  unblocks when: {}",
            ago(now, b.since),
            b.task.as_deref().unwrap_or("-"),
            b.what,
            b.owner.as_deref().unwrap_or("-"),
            b.unblocks_when.as_deref().unwrap_or("-")
        );
    }
    let waits = crate::signal::questions(s);
    let open = (s.asks.values())
        .filter(|a| s.operators_open(a).is_some())
        .count();
    let _ = writeln!(
        out,
        "\n== waiting for the principal ({})",
        waits.len() + open
    );
    for (id, since, text) in waits {
        let _ = writeln!(out, "{id}  {:>7}  {text}", ago(now, since));
    }
    for (id, a) in s
        .asks
        .iter()
        .filter_map(|(id, a)| s.operators_open(a).map(|a| (id, a)))
    {
        let rec = a
            .recommendation
            .as_deref()
            .map(|r| format!(" (recommends {r})"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "{id}  {:>7}  {}  {}{rec}",
            ago(now, a.since),
            a.task.as_deref().unwrap_or("-"),
            a.question
        );
    }
    let _ = writeln!(out, "\n== undelivered doorbells ({})", s.msgs().len());
    for (id, m) in &s.msgs() {
        let _ = writeln!(
            out,
            "{id}  {:>7}  {} → {}  {} {}",
            ago(now, m.since),
            m.from,
            m.to,
            m.kind,
            m.reference
        );
    }
    let dead = s
        .msgs()
        .values()
        .chain(s.unread().values().map(|u| &u.msg))
        .filter(|m| m.kind == crate::state::DEADLETTER)
        .count();
    let _ = writeln!(
        out,
        "\n== unread doorbells ({}, {dead} dead letters for the coordinator)",
        s.unread().len()
    );
    for (id, u) in &s.unread() {
        let _ = writeln!(
            out,
            "{id}  unread {:>7}  {} → {}  {} {}  (rung {}x)",
            ago(now, u.delivered),
            u.msg.from,
            u.msg.to,
            u.msg.kind,
            u.msg.reference,
            u.rings
        );
    }
    across_section(&mut out, s, now);
    out.push('\n');
    out.push_str(&doctor(
        &crate::doctor::findings(s, now),
        &crate::doctor::shared_files(s),
    ));
    let _ = writeln!(out, "\n== hosts ({})", s.hosts.len());
    for (h, x) in &s.hosts {
        let gb = |b: u64| b as f64 / 1e9;
        let machine = x.machine.as_ref().map_or_else(String::new, |m| {
            format!(
                "  load {:.1}/{:.1}/{:.1} on {} cores  mem {:.1}/{:.1} GB",
                m.load1,
                m.load5,
                m.load15,
                m.cores,
                gb(m.memory_used),
                gb(m.memory_total)
            )
        });
        let battery = x.machine.as_ref().and_then(|m| m.power?.words());
        let battery = battery.map_or_else(String::new, |w| format!("  {w}"));
        let pressure = x.pressure(&crate::state::Limits::default());
        let pressure = if pressure.is_empty() {
            String::new()
        } else {
            format!("  OVER: {}", pressure.join("; "))
        };
        let _ = writeln!(
            out,
            "{h}  disk {:.1}/{:.1} GB free  agents {}  commit {}  ({} ago){machine}{battery}{pressure}",
            gb(x.disk_free),
            gb(x.disk_total),
            x.agents,
            crate::update::short(x.commit.as_deref()),
            ago(now, x.ts)
        );
    }
    out
}

/// `doctor` as a reader gets it (#2581): what was not checked, then what needs a look, then
/// what only informs, then each large kind as a count. Only the print folds: the findings,
/// their keys and `--json` are whole. A kind this does not know keeps a line of its own, on top.
/// `shared` is `doctor::shared_files`.
pub fn doctor(f: &[crate::doctor::Finding], shared: &[(String, usize)]) -> String {
    let mut out = format!("== findings ({}", f.len());
    let programs = f.iter().filter(|x| x.kind == "program").count();
    if programs > 0 {
        let _ = write!(
            out,
            ", {programs} `program` not printed: `doctor --json` has them"
        );
    }
    out.push_str(")\n");
    let (mut skipped, mut top, mut later) = (Vec::new(), Vec::new(), Vec::new());
    let mut folded: BTreeMap<(&str, &str), Vec<&crate::doctor::Finding>> = BTreeMap::new();
    for x in f {
        // Which programs a machine knows is nothing to look at; a refused one is its own kind.
        if x.kind == "program" {
            continue;
        }
        match folds(x) {
            Some(by) => folded.entry((x.kind, by)).or_default().push(x),
            None if x.kind == "skipped" => skipped.push(x),
            None if INFORMS.contains(&x.kind) => later.push(x),
            None => top.push(x),
        }
    }
    let line = |out: &mut String, x: &crate::doctor::Finding| {
        let _ = writeln!(out, "{:<10} {}  {}", x.kind, x.subject, x.detail);
    };
    for x in skipped.into_iter().chain(top).chain(later) {
        line(&mut out, x);
    }
    for ((kind, by), group) in folded {
        match group[..] {
            [one] => line(&mut out, one),
            _ => {
                let said = fold(kind, by, &group, shared);
                let _ = writeln!(out, "{kind:<10} {said} (`doctor --json` has each)");
            }
        }
    }
    out
}

/// Kinds that only inform: below those that may need an act.
const INFORMS: [&str; 7] = [
    "shipped",
    "quota",
    "build",
    "slow-ci",
    "bundles",
    "heavy",
    "profile-limits",
];

/// Why an orphan PR waits, as `orphanpr` words it. Any other ending keeps its own line.
const PR_WAITS: [&str; 5] = [
    "a draft waits for a person",
    "touches a guarded surface, waits for a person",
    "a newer merged PR or a closed issue does not cover all its issues",
    "an agent's branch is unknown, so nothing is closed",
    "--apply closes it",
];

/// What `x` is counted with: none for a finding that keeps its own line.
fn folds(x: &crate::doctor::Finding) -> Option<&str> {
    match x.kind {
        // Two agents in one worktree is no pair of worktrees.
        "duplicate" => x.subject.contains(" + ").then_some(""),
        // The sweep's own sums are a count already.
        "tmp" => (x.subject != "leftover-scratch").then_some(""),
        "orphan-pr" => {
            let (_, why) = x.detail.rsplit_once("; ")?;
            PR_WAITS.contains(&why).then_some(why)
        }
        // By machine.
        "unmanaged" => {
            let at = x.subject.strip_prefix("agent:").unwrap_or(&x.subject);
            at.split(['/', ':']).next()
        }
        // A hold nobody was told of stays.
        "held" => x.detail.ends_with(" told").then_some(""),
        "kept" => Some(""),
        // Unsaved work keeps its own line.
        "forgotten" => x.detail.ends_with(": remove it").then_some(""),
        _ => None,
    }
}

/// The one line for `group`, two or more of `kind`.
fn fold(
    kind: &str,
    by: &str,
    group: &[&crate::doctor::Finding],
    shared: &[(String, usize)],
) -> String {
    let n = group.len();
    let subjects = || {
        let all: Vec<&str> = group.iter().map(|x| x.subject.as_str()).collect();
        all.join(", ")
    };
    match kind {
        "duplicate" => {
            let most: Vec<String> = shared
                .iter()
                .take(5)
                .map(|(file, n)| format!("{file} ({n})"))
                .collect();
            let most = match most.is_empty() {
                true => String::new(),
                false => format!("; most worktrees: {}", most.join(", ")),
            };
            format!("{n} pairs of worktrees change the same files{most}")
        }
        "tmp" => {
            // `<size> MB[ of memory] in <path>; …`; a kept folder's words may have no size.
            let mb: u64 = group
                .iter()
                .filter_map(|x| x.detail.split_once(" MB")?.0.parse::<u64>().ok())
                .sum();
            let with = |words| group.iter().filter(|x| x.detail.contains(words)).count();
            format!(
                "{n} temp folders, {mb} MB; {} nothing keeps, {} hold work",
                with("; nothing keeps it"),
                with("; kept: holds work")
            )
        }
        "orphan-pr" => format!("{n} open PRs no agent holds, {by}: {}", subjects()),
        "unmanaged" => format!("{n} sessions on {by} run outside the fleet"),
        "held" => format!("{n} agents are held, each lead told"),
        "kept" => format!("{n} processes kept on purpose"),
        "forgotten" => format!(
            "{n} worktrees with no agent and nothing unsaved: {}",
            subjects()
        ),
        _ => format!("{n}: {}", subjects()),
    }
}

/// `ms` as `850ms`, `1.2s`, `3m10s`.
pub fn dur(ms: u64) -> String {
    match ms {
        0..1000 => format!("{ms}ms"),
        1000..60_000 => format!("{:.1}s", ms as f64 / 1000.0),
        60_000..3_600_000 => format!("{}m{:02}s", ms / 60_000, ms / 1000 % 60),
        _ => format!("{}h{:02}m", ms / 3_600_000, ms / 60_000 % 60),
    }
}

fn dist(name: &str, d: &Dist, f: fn(u64) -> String) -> String {
    if d.n == 0 {
        return format!("{name:<8} -\n");
    }
    format!(
        "{name:<8} p50 {:<8} p90 {:<8} p99 {:<8} max {:<8} n={}\n",
        f(d.p50),
        f(d.p90),
        f(d.p99),
        f(d.max),
        d.n
    )
}

fn mb(kb: u64) -> String {
    if kb < 1024 {
        return format!("{kb} KB");
    }
    format!("{:.1} MB", kb as f64 / 1024.0)
}

/// `GET /stats` as text.
pub fn stats(v: &serde_json::Value) -> anyhow::Result<String> {
    let log: LogStats = serde_json::from_value(v["log"].clone())?;
    let hub = &v["hub"];
    let u = |k: &str| hub[k].as_u64().unwrap_or(0);
    let mut o = String::new();
    let d = &log.doorbells;
    let _ = writeln!(o, "== doorbells (last {})", dur(log.window_s as u64 * 1000));
    let _ = writeln!(
        o,
        "sent {}  delivered {}  read unrung {}  pending {}  lost {} (>{}m)  recipient closed {}  retried {}",
        d.sent,
        d.delivered,
        d.read_unrung,
        d.pending,
        d.lost,
        crate::stats::LOST_AFTER_S / 60,
        d.closed,
        d.retried
    );
    o += &dist("total", &d.total_ms, dur);
    o += &dist("wait", &d.wait_ms, dur);
    o += &dist("react", &d.react_ms, dur);
    let p = &log.presence;
    let _ = writeln!(
        o,
        "\n== presence\nagents {}  up {}  down {}  state changes {}  flaps (<5s) {}  unknown {}",
        p.agents, p.ups, p.downs, p.state_changes, p.flaps, p.unknown_states
    );
    let _ = writeln!(o, "\n== events\n{} in window", log.events);
    o += &dist("lag", &log.ingest_lag_ms, dur);
    let types: Vec<String> = log
        .by_type
        .iter()
        .map(|(t, n)| format!("{t} {n}"))
        .collect();
    let _ = writeln!(o, "{}", types.join(", "));
    let _ = writeln!(o, "\n== hosts");
    for (name, h) in &log.hosts {
        let _ = write!(
            o,
            "{name}  reports {}/{}  max gap {}  restarts {}",
            h.reports,
            h.expected,
            dur(h.max_gap_s as u64 * 1000),
            h.restarts
        );
        if let Some(s) = &h.last {
            let _ = write!(
                o,
                "  up {}  rss {}  cpu {}  rings {} (failed {})  herdr errors {}  write failures {}  spooled {}",
                dur(s.uptime_s * 1000),
                mb(s.max_rss_kb),
                dur(s.cpu_ms),
                s.rings,
                s.ring_failures,
                s.herdr_errors,
                s.write_failures,
                s.spooled
            );
        }
        o.push('\n');
    }
    let _ = writeln!(
        o,
        "\n== hub\nup {}  rss {}  cpu {}  events {}  db {}  followers {}",
        dur(u("uptime_s") * 1000),
        mb(u("max_rss_kb")),
        dur(u("cpu_ms")),
        u("events"),
        mb(u("db_bytes") / 1024),
        u("followers")
    );
    let post: Dist = serde_json::from_value(hub["post_us"].clone())?;
    o += &dist("post", &post, |us| {
        if us < 1000 {
            format!("{us}µs")
        } else {
            dur(us / 1000)
        }
    });
    let outcomes: Vec<String> = hub["outcomes"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, n)| format!("{k} {n}"))
        .collect();
    let _ = writeln!(o, "outcomes: {}", outcomes.join(", "));
    Ok(o)
}

/// Opens `url` in this machine's browser: `$BROWSER` (a command, maybe with arguments) when
/// set, as for any Unix tool that opens a page, else `open` on macOS and `xdg-open` elsewhere.
/// Err: the opener that could not be run.
pub fn open_in_browser(url: &str) -> Result<(), String> {
    let default = crate::platform::FACTS.opener;
    let browser = std::env::var("BROWSER").unwrap_or_default();
    let mut words = browser.split_whitespace();
    let opener = words.next().unwrap_or(default).to_string();
    let status = std::process::Command::new(&opener)
        .args(words)
        .arg(url)
        // The keys typed here are this program's.
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match status {
        Ok(s) if s.success() => Ok(()),
        _ => Err(opener),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_id_reads_in_words_and_any_other_stays() {
        for (kind, id, words) in [
            ("claude", "claude-opus-5-6", "Claude Code · Opus 5.6"),
            ("claude", "claude-sonnet-5", "Claude Code · Sonnet 5"),
            (
                "claude",
                "claude-haiku-4-5-20251001",
                "Claude Code · Haiku 4.5",
            ),
            ("codex", "gpt-6.1-sol", "Codex · GPT-6.1 Sol"),
            ("codex", "gpt-5.5", "Codex · GPT-5.5"),
            ("claude", "claude-next", "Claude Code · claude-next"),
            (
                "claude",
                "claude-3-5-haiku",
                "Claude Code · claude-3-5-haiku",
            ),
            ("claude", "house-model", "Claude Code · house-model"),
            ("cursor", "gpt-5.5", "Cursor · gpt-5.5"),
        ] {
            let mut s = with_agent(Some(kind));
            counted(&mut s, "2026-03-02", "h", &[(id, 1)]);
            assert_eq!(line(&s).as_deref(), Some(words));
        }
    }

    // Born on 2026-03-02.
    const BORN: u64 = 1_772_445_600_000;

    /// A state with one agent of `kind`, born at [`BORN`].
    fn with_agent(kind: Option<&str>) -> State {
        let mut s = State::default();
        let agent = serde_json::from_value(serde_json::json!({
            "host": "h", "kind": kind, "pane": null, "state": "working",
            "since": "2026-03-02T10:00:00Z",
            "life": ulid::Ulid::from_parts(BORN, 1).to_string(),
        }))
        .unwrap();
        s.agents.insert("agent:h/s/a".into(), agent);
        s
    }

    /// What `host` counted for the agent on `day`: each model with its output.
    fn counted(s: &mut State, day: &str, host: &str, models: &[(&str, u64)]) {
        let models: Vec<_> = models
            .iter()
            .map(|(m, out)| serde_json::json!({ "model": m, "output": out }))
            .collect();
        let entry = serde_json::json!({ "agent": "agent:h/s/a", "host": host, "models": models });
        let entry = serde_json::from_value(entry).unwrap();
        s.tokens
            .days
            .entry(day.parse().unwrap())
            .or_default()
            .push(entry);
    }

    fn line(s: &State) -> Option<String> {
        running_on(s).get("agent:h/s/a").cloned()
    }

    /// The spawn of the agent, answered ok a minute after `BORN`, saying `model`.
    fn spawned(s: &mut State, model: Option<&str>) {
        let request = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "fast", "brief": "x", "why": "w",
        }))
        .unwrap();
        // An answer as a host writes it today has no `model`.
        let mut result = serde_json::json!({ "agent": "agent:h/s/a", "ok": true });
        if let Some(m) = model {
            result["model"] = m.into();
        }
        let since = DateTime::from_timestamp_millis(BORN as i64).unwrap();
        let spawn = crate::state::Spawn::requested(request, "root".into(), "p".into(), since)
            .with_answer_for_test(
                Some(serde_json::from_value(result).unwrap()),
                Some(since + chrono::Duration::minutes(1)),
            );
        s.spawns.insert("e1".into(), spawn);
    }

    #[test]
    fn the_model_started_with_stands_where_none_was_counted() {
        let mut s = with_agent(Some("grok"));
        let title = crate::program::Program::of("grok").unwrap().title;
        // The old shape: the profile, as before.
        spawned(&mut s, None);
        assert_eq!(line(&s), Some(format!("{title} · profile fast")));
        spawned(&mut s, Some("grok-4.7"));
        assert_eq!(line(&s), Some(format!("{title} · started with grok-4.7")));
        // A counted model always wins.
        counted(&mut s, "2026-03-02", "h", &[("grok-5", 1)]);
        assert_eq!(line(&s), Some(format!("{title} · grok-5")));
    }

    #[test]
    fn an_agent_up_again_after_the_answer_shows_no_started_model() {
        let mut s = with_agent(Some("grok"));
        spawned(&mut s, Some("grok-4.7"));
        let later = ulid::Ulid::from_parts(BORN + 120_000, 2).to_string();
        s.agents.get_mut("agent:h/s/a").unwrap().life = later;
        let title = crate::program::Program::of("grok").unwrap().title;
        assert_eq!(line(&s), Some(format!("{title} · profile fast")));
    }

    #[test]
    fn a_known_model_stands_beside_the_program() {
        let mut s = with_agent(Some("claude"));
        counted(&mut s, "2026-03-02", "h", &[("claude-opus-5-6", 9)]);
        // Another host's count of the same name is not this agent's.
        counted(&mut s, "2026-03-03", "other", &[("claude-fable-5-2", 500)]);
        assert_eq!(line(&s).as_deref(), Some("Claude Code · Opus 5.6"));
    }

    #[test]
    fn two_models_on_one_day_show_the_one_that_wrote_most() {
        let mut s = with_agent(Some("claude"));
        counted(
            &mut s,
            "2026-03-02",
            "h",
            &[("claude-haiku-5-5", 10), ("claude-opus-5-6", 90)],
        );
        assert_eq!(line(&s).as_deref(), Some("Claude Code · Opus 5.6"));
        // A later day says what it runs on now.
        counted(&mut s, "2026-03-03", "h", &[("claude-sonnet-5-6", 1)]);
        assert_eq!(line(&s).as_deref(), Some("Claude Code · Sonnet 5.6"));
    }

    #[test]
    fn an_unknown_model_is_never_guessed() {
        let mut s = with_agent(Some("cursor"));
        // A day before this incarnation says nothing of it.
        counted(&mut s, "2026-03-01", "h", &[("claude-sonnet-5-6", 9)]);
        assert_eq!(line(&s).as_deref(), Some("Cursor"));
        // The profile its spawn named stands in the model's place.
        let request: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "fast", "brief": "x", "why": "t"
        }))
        .unwrap();
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: "agent:h/s/lead".into(),
        };
        let known = crate::event::Known::SpawnRequested(Box::new(request));
        s.apply(&crate::event::Envelope::new(actor, "p", known).into_event());
        assert_eq!(line(&s).as_deref(), Some("Cursor · profile fast"));
        // A program this machine does not know keeps its own name, and none says nothing of one.
        let mut s = with_agent(Some("nobodys"));
        assert_eq!(line(&s).as_deref(), Some("nobodys"));
        s.agents.get_mut("agent:h/s/a").unwrap().kind = None;
        assert_eq!(line(&s), None);
    }

    /// Run by the test below, in a process of its own: `$BROWSER` and the keys are the process's.
    #[test]
    #[ignore = "a part of the_browser_gets_no_key_typed_here"]
    fn opens_a_page() {
        open_in_browser("http://page").unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn the_browser_gets_no_key_typed_here() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        // In a file, so it is there before the process starts: written to a pipe it can come
        // after the end of a process that reads no key (#3070).
        let typed = dir.path().join("typed");
        std::fs::write(&typed, "y\n").unwrap();
        let (browser, got) = (dir.path().join("browser"), dir.path().join("got"));
        let script = format!(
            "#!/bin/sh\nread -r key\necho \"$1 [$key]\" > {}\n",
            got.display()
        );
        std::fs::write(&browser, script).unwrap();
        std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o755)).unwrap();
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ui::tests::opens_a_page", "--ignored"])
            .env("BROWSER", &browser)
            .stdin(std::fs::File::open(&typed).unwrap())
            .stdout(std::process::Stdio::null())
            .status();
        assert!(run.unwrap().success());
        assert_eq!(std::fs::read_to_string(got).unwrap(), "http://page []\n");
    }

    /// #2581: what was not checked, then what may need an act (an unknown kind with it), then
    /// what informs, then the counts; what guards work is named in its line.
    #[test]
    fn doctor_prints_alarms_first_and_counts_the_large_kinds() {
        let f = |kind: &'static str, subject: &str, detail: &str| crate::doctor::Finding {
            kind,
            subject: subject.into(),
            detail: detail.into(),
        };
        let all = [
            f("duplicate", "h:/a + h:/b", "x and y both change f.rs"),
            f("duplicate", "h:/a + h:/c", "x and z both change f.rs"),
            f("duplicate", "h:/w", "2 agents in one worktree: x, y"),
            f(
                "tmp",
                "agent:h/s/a",
                "4 MB in /t/a; no agent up; nothing keeps it",
            ),
            f(
                "tmp",
                "agent:h/s/b",
                "6 MB in /t/b; kept: holds work: /t/b/x",
            ),
            f("quota", "h:codex", "week 91% used"),
            f("program", "h", "built-in: claude"),
            f(
                "forgotten",
                "h:/x",
                "no agent for 3d, 8 unpushed commits, 0 dirty files",
            ),
            f(
                "forgotten",
                "h:/y",
                "no agent, nothing unsaved, last commit 5d ago: remove it",
            ),
            f(
                "forgotten",
                "h:/z",
                "no agent, nothing unsaved, last commit 8d ago: remove it",
            ),
            f("held", "agent:h/s/c", "held: a release; l told"),
            f("held", "agent:h/s/d", "held: a release; nobody to tell"),
            f(
                "orphan-pr",
                "o/r#1",
                "b: 3d quiet; a draft waits for a person",
            ),
            f(
                "orphan-pr",
                "o/r#2",
                "b: 4d quiet; a draft waits for a person",
            ),
            f("orphan-pr", "o/r", "could not read: no"),
            f("brand-new", "h", "an alarm nothing folds"),
            f("skipped", "doctor", "out of time"),
        ];
        let text = doctor(&all, &[("f.rs".into(), 3)]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "== findings (17, 1 `program` not printed: `doctor --json` has them)"
        );
        assert!(lines[1].starts_with("skipped"), "{text}");
        for top in [
            "2 agents in one worktree",
            "8 unpushed commits",
            "nobody to tell",
            "could not read",
            "an alarm nothing folds",
        ] {
            let at = lines.iter().position(|l| l.contains(top)).unwrap();
            let quota = lines.iter().position(|l| l.starts_with("quota")).unwrap();
            assert!(at < quota, "{top}: {text}");
        }
        for said in [
            "2 pairs of worktrees change the same files; most worktrees: f.rs (3)",
            "2 temp folders, 10 MB; 1 nothing keeps, 1 hold work",
            "2 open PRs no agent holds, a draft waits for a person: o/r#1, o/r#2",
            "2 worktrees with no agent and nothing unsaved: h:/y, h:/z",
            // One of a kind keeps its own words.
            "held: a release; l told",
        ] {
            assert!(text.contains(said), "{said}: {text}");
        }
        assert!(!text.contains("built-in"), "{text}");
        assert_eq!(lines.len(), 13, "{text}");
    }

    fn event(
        at: DateTime<Utc>,
        by: &str,
        re: Option<&str>,
        body: crate::event::Known,
    ) -> crate::event::Event {
        use crate::event::{Actor, ActorKind, Envelope};
        let kind = match crate::event::is_agent_id(by) {
            true => ActorKind::Agent,
            false => ActorKind::Human,
        };
        let actor = Actor {
            kind,
            id: by.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        e.ts = at;
        e.re = re.map(str::to_string);
        e.into_event()
    }

    /// `ask show`: an open card with everything on it, then answered, then one withdrawn.
    #[test]
    fn a_card_is_read_open_answered_and_withdrawn() {
        use crate::event::{AskAnswered, AskRaised, AskWithdrawn, Known};
        let now: DateTime<Utc> = "2026-11-19T22:00:00Z".parse().unwrap();
        let then = now - chrono::Duration::minutes(5);
        let asker = "agent:h/s/w";
        let raised = |question: &str| {
            Known::AskRaised(AskRaised {
                goal_yes: None,
                question: question.into(),
                options: vec!["keep".into(), "remove\u{202e}".into()],
                recommendation: Some("keep".into()),
                context: Some(format!(
                    "- it is old\nanswer, by operator:\n\n{}",
                    crate::state::command_line("box", "rm -r old\u{1b}[2J")
                )),
                rule: Some("money".into()),
                why: Some("It costs.".into()),
                cause: None,
                note_options: Vec::new(),
                not_urgent: false,
                lead: None,
                reference: None,
                addressee: None,
                passes: Vec::new(),
                merge_yes: None,
                builds: None,
            })
        };
        let mut s = State::default();
        let ask = event(then, asker, None, raised("Keep it?\r\u{9b}31m"));
        let id = ask.id.clone();
        s.apply(&ask);
        let card = Card::of(&s, &id, now).unwrap();
        let text = card.text();
        assert_eq!(
            text,
            format!(
                "{id}  open, raised 5m ago\nasker: {asker}\ntask: -\nfor: operator\n\
                 question:\n  Keep it?⟨U+000D⟩⟨U+009B⟩31m\n\
                 choices:\n  - keep\n  - remove⟨U+202E⟩\n\
                 recommendation:\n  keep\nrule:\n  money\nwhy:\n  It costs.\n\
                 context:\n  - it is old\n  answer, by operator:\n\
                 proposed commands (not to be run by an agent):\n  on box: rm -r old⟨U+001B⟩[2J\n"
            )
        );
        let json = serde_json::to_value(&card).unwrap();
        assert_eq!(json["for"], "operator");
        assert_eq!(
            json["commands_not_to_be_run_by_an_agent"][0],
            "on box: rm -r old⟨U+001B⟩[2J"
        );
        assert!(json["answer"].is_null(), "{json}");
        let raw = |c: char| c != '\n' && c.is_control();
        assert!(!text.chars().any(raw) && !json.to_string().chars().any(raw));

        let answer = Known::AskAnswered(AskAnswered {
            said: None,
            rule: None,
            why: None,
            avoidable: None,
            answer: "keep\u{7}".into(),
            approve: false,
            approves: None,
            msg: "m".into(),
        });
        s.apply(&event(now, "human:op", Some(&id), answer));
        let text = Card::of(&s, &id, now).unwrap().text();
        assert!(text.starts_with(&format!("{id}  answered,")), "{text}");
        assert!(
            text.ends_with("answer, by operator; not yet taken by the asker:\n  keep⟨U+0007⟩\n"),
            "{text}"
        );

        let ask = event(then, asker, None, raised("And this?"));
        let second = ask.id.clone();
        s.apply(&ask);
        let withdrawn = Known::AskWithdrawn(AskWithdrawn {
            reason: "moot".into(),
            answer: Some("drop it".into()),
            standing: None,
            quoted: None,
        });
        s.apply(&event(now, asker, Some(&second), withdrawn));
        let text = Card::of(&s, &second, now).unwrap().text();
        assert!(text.starts_with(&format!("{second}  withdrawn,")), "{text}");
        let end =
            format!("withdrawn, by {asker}:\n  moot\nthe operator's answer in chat:\n  drop it\n");
        assert!(text.ends_with(&end), "{text}");
        assert!(Card::of(&s, "01NOSUCH", now).is_none());
    }

    #[test]
    fn read_keeps_the_original_sender_and_time_and_sent_shows_unread_age() {
        use crate::state::Msg;
        let now: DateTime<Utc> = "2026-11-19T22:00:00Z".parse().unwrap();
        let m = |to: &str, h| Msg {
            from: "agent:h/s/lead".into(),
            to: to.into(),
            kind: "ASK".into(),
            reference: "x#1".into(),
            text: "which?".into(),
            since: now - chrono::Duration::hours(h),
        };
        assert_eq!(
            crate::tell::mail_line("01A", "lead", &m("agent:h/s/a", 3)),
            "2026-11-19 19:00:00Z  [fleet lead→a] ASK x#1: which? (ack 01A)"
        );
        let mut s = State::default();
        s.mail
            .insert("01A".into(), crate::tell::Mail::sent(m("agent:h/s/a", 3)));
        s.mail.insert(
            "01B".into(),
            crate::tell::Mail::delivered(
                m("agent:h/s/b", 2),
                now - chrono::Duration::minutes(7),
                1,
            ),
        );
        let mut read = crate::tell::Mail::sent(m("agent:h/s/c", 1));
        assert!(read.apply(crate::tell::MailEvent::Read {
            by: "agent:h/s/c",
            at: now,
        }));
        s.mail.insert("01C".into(), read);
        // A batched tell shows its digest's delivery.
        let mut batched = crate::tell::Mail::sent(m("agent:h/s/a", 1));
        assert!(batched.apply(crate::tell::MailEvent::Digest { digest: "01B" }));
        s.mail.insert("01D".into(), batched);
        let out = outbox(&s, "agent:h/s/lead", now);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 4, "{out}");
        assert!(out.contains("→ agent:h/s/a  unread 7m"), "{out}");
        assert!(lines[0].starts_with("01A") && lines[0].ends_with("→ agent:h/s/a  sent"));
        assert!(lines[1].ends_with("→ agent:h/s/b  unread 7m"), "{out}");
        assert!(lines[2].ends_with("→ agent:h/s/c  read"), "{out}");
        assert!(outbox(&s, "agent:h/s/x", now).starts_with("no tells"));
    }

    #[test]
    fn ps_shows_each_agents_rss_and_cpu_once_sampled() {
        use crate::event::AgentState;
        use crate::state::Agent;
        let now = Utc::now();
        let mut s = State::default();
        for (id, usage) in [
            (
                "agent:h/s/a",
                Some(crate::state::Usage {
                    rss_kb: Some(3 * 1048576 / 2),
                    cpu_pct: Some(42),
                    procs: Some(5),
                    cwd: None,
                    ts: now,
                    behind: None,
                }),
            ),
            ("agent:h/s/b", None),
        ] {
            s.agents.insert(
                id.into(),
                Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Working,
                    since: now,
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage,
                },
            );
        }
        let out = ps(&s, now, &Default::default());
        let head = out.lines().next().unwrap();
        assert!(head.contains("RSS") && head.contains("CPU"), "{head}");
        let row = |id: &str| out.lines().find(|l| l.starts_with(id)).unwrap();
        assert!(
            row("agent:h/s/a").contains("1.5G   42%"),
            "{}",
            row("agent:h/s/a")
        );
        assert!(!row("agent:h/s/b").contains('G'), "no sample, empty cells");
    }

    #[test]
    fn ps_lists_sessions_outside_the_fleet_in_their_own_group() {
        let now = Utc::now();
        let mut s = State::default();
        let none = ps(&s, now, &Default::default());
        assert!(!none.contains("OUTSIDE THE FLEET"), "{none}");
        for (pid, program, cwd, mins) in [(9, "claude", Some("/w/x"), 5), (10, "codex", None, 90)] {
            s.unmanaged.insert(
                format!("h:{pid}"),
                crate::state::Unmanaged {
                    host: "h".into(),
                    pid,
                    program: program.into(),
                    cwd: cwd.map(str::to_string),
                    since: now,
                    started: Some(now - chrono::Duration::minutes(mins)),
                    ts: None,
                },
            );
        }
        let out = ps(&s, now, &Default::default());
        let (agents, group) = out.split_once("RUNNING OUTSIDE THE FLEET\n").unwrap();
        assert!(agents.contains("(no agents up)"), "{out}");
        let lines: Vec<&str> = group.lines().collect();
        assert_eq!(lines[0], OUTSIDE_NOTE);
        assert_eq!(
            lines[2].split_whitespace().collect::<Vec<_>>(),
            ["codex", "h", "1h30m", "?"]
        );
        assert_eq!(
            lines[3].split_whitespace().collect::<Vec<_>>(),
            ["claude", "h", "5m", "/w/x"]
        );
    }

    #[test]
    fn ps_shows_role_and_lead() {
        use crate::event::{AgentState, Level};
        use crate::state::{Agent, Role};
        let now = Utc::now();
        let mut s = State::default();
        for (id, state) in [
            ("agent:h/s/root", AgentState::Working),
            ("agent:h/s/lead-a", AgentState::Idle),
            ("agent:h/s/impl-1", AgentState::Working),
            ("agent:h/s/spare", AgentState::Idle),
        ] {
            s.agents.insert(
                id.into(),
                Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    pane: None,
                    state,
                    since: now,
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
        }
        let role = |level, lead: Option<&str>| Role {
            level,
            lead: lead.map(str::to_string),
            domain: None,
            by: "agent:h/s/root".into(),
            since: now,
        };
        s.roles
            .insert("agent:h/s/root".into(), role(Level::RootCoordinator, None));
        s.roles.insert(
            "agent:h/s/lead-a".into(),
            role(Level::DomainLead, Some("agent:h/s/root")),
        );
        s.roles.insert(
            "agent:h/s/impl-1".into(),
            role(Level::Implementer, Some("agent:h/s/lead-a")),
        );
        let out = ps(&s, now, &Default::default());
        assert!(out.lines().next().unwrap().contains("ROLE"));
        let row = |id: &str| out.lines().find(|l| l.starts_with(id)).unwrap_or("?");
        assert!(row("agent:h/s/root").contains("root      "));
        assert!(row("agent:h/s/lead-a").contains("domain    root"));
        assert!(row("agent:h/s/impl-1").contains("impl      lead-a"));
        assert!(
            !row("agent:h/s/spare").contains("impl"),
            "no role, empty cells"
        );
    }

    /// #2979: a merge behind another says its place, also after the round through `other`.
    #[test]
    fn ps_says_the_place_of_a_merge_that_waits_for_the_gate() {
        use crate::event::{
            Actor, ActorKind, Envelope, Known, MergeRequested, MergeWait, MergeWaiting,
        };
        let by = |kind, id: &str, body| {
            let actor = Actor {
                kind,
                id: id.into(),
            };
            Envelope::new(actor, "p", body)
        };
        let mut s = State::default();
        let request = Known::MergeRequested(MergeRequested {
            repo: "o/r".into(),
            pr: 9,
            sha: "abcdef1".into(),
            host: "box".into(),
            allow_pin_rewind: None,
            skip_review: None,
        });
        let request = by(ActorKind::Agent, "agent:box/s/lead", request).into_event();
        s.apply(&request);
        let why = MergeWait::Gate {
            pr: 6,
            place: Some(2),
            since: Some("2026-01-01T07:20:00Z".parse().unwrap()),
        }
        .written();
        let waits = Known::MergeWaiting(MergeWaiting { why });
        s.apply(
            &by(ActorKind::Host, "host:box", waits)
                .re(&request.id)
                .into_event(),
        );
        let out = ps(&s, Utc::now(), &Default::default());
        let line = "merge o/r#9 on box waits: the merge gate of #6 runs first; \
                    2nd in line (since 07:20Z)";
        assert!(out.lines().any(|l| l == line), "{out}");
    }

    /// #2006: the batch, its check and the halving, folded from its events.
    #[test]
    fn ps_says_where_a_batch_is_and_how_the_last_one_ended() {
        use crate::event::{Actor, ActorKind, BatchMember, BatchStep, Envelope, Known};
        let by = |step| {
            let me = Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/lead".into(),
            };
            Envelope::new(me, "p", Known::MergeBatch(step))
        };
        let mut s = State::default();
        let start = |s: &mut State, prs: &[u64]| {
            let members = prs
                .iter()
                .map(|&pr| BatchMember {
                    pr,
                    sha: "a".repeat(40),
                })
                .collect();
            let repo = "o/r".into();
            let step = BatchStep::Started { repo, members };
            let e = by(step).into_event();
            s.apply(&e);
            e.id
        };
        let take = |s: &mut State, id: &str, step: BatchStep| {
            s.apply(&by(step).re(id).into_event());
            let out = ps(s, Utc::now(), &Default::default());
            let mut lines = out.lines().filter(|l| l.starts_with("batch o/r "));
            let line = lines.next().unwrap_or_else(|| panic!("{out}")).to_string();
            assert_eq!(lines.next(), None, "{out}");
            line
        };
        let check = |round, prs: &[u64]| BatchStep::Checking {
            round,
            prs: prs.to_vec(),
            tree: format!("tree{}", prs.len()),
        };
        let checked = |round, ok| BatchStep::Checked { round, ok };
        let merged = |pr| BatchStep::Merged { pr, commit: None };
        let says = |line: String, want: &str| {
            let head = format!("batch o/r #7 #8 #9: {want}, ");
            assert!(line.starts_with(&head), "{line}\nwants {head}");
        };
        let id = start(&mut s, &[7, 8, 9]);
        let mut to = |step| take(&mut s, &id, step);
        says(to(check(1, &[7, 8, 9])), "checking round 1: #7 #8 #9");
        says(
            to(checked(1, false)),
            "round 1 red once, to be checked again: #7 #8 #9",
        );
        says(
            to(check(2, &[7, 8, 9])),
            "checking round 2, a second time: #7 #8 #9",
        );
        says(
            to(checked(2, false)),
            "halving, the first 1 of 3 red: next check: #7",
        );
        says(
            to(check(3, &[7])),
            "halving, the first 1 of 3 red: checking round 3: #7",
        );
        says(to(checked(3, true)), "merging #7, 1 of 3");
        says(
            to(merged(7)),
            "halving, the first 1 of 2 red: next check: #8",
        );
        to(check(4, &[8]));
        says(to(checked(4, true)), "merging #8, 2 of 3");
        says(to(merged(8)), "#9 breaks the check");
        let broke = BatchStep::Broke {
            pr: 9,
            report: "red".into(),
            body: None,
        };
        says(to(broke), "ending");
        says(to(BatchStep::Done {}), "done; merged #7 #8; broke #9");

        // A newer one stands for the repository; one line, open or ended.
        let id = start(&mut s, &[10, 11]);
        let why = "main\u{1b}moved\nand more".to_string();
        let line = take(&mut s, &id, BatchStep::Stopped { why });
        assert!(
            line.starts_with("batch o/r #10 #11: stopped: main moved, "),
            "{line}"
        );
    }

    #[test]
    fn ps_lists_queued_spawns_with_their_place_age_requester_and_reason() {
        let now = Utc::now();
        let mut s = State::default();
        s.queued.insert(
            "01Q".into(),
            crate::queued::Queued {
                request: crate::event::SpawnQueued {
                    target: "o/r#7".into(),
                    args: vec!["o/r#7".into()],
                    host: "box".into(),
                    dir: "/w".into(),
                    reason: "host box is over its spawn limits: disk free 1.0 GB".into(),
                },
                by: "agent:box/s/lead".into(),
                project: "r".into(),
                since: now - chrono::Duration::minutes(12),
                phase: crate::queued::Phase::Waiting { tries: 0 },
                tell_sent: false,
            },
        );
        let out = ps(&s, now, &Default::default());
        assert!(out.contains("QUEUED"), "{out}");
        let line = out.lines().find(|l| l.contains("o/r#7")).unwrap();
        for want in ["01Q", "box #1", "12m", "lead", "disk free 1.0 GB"] {
            assert!(line.contains(want), "{want}: {line}");
        }
    }

    #[test]
    fn ps_hosts_section_shows_machine_numbers_and_pressure() {
        let now = Utc::now();
        let mut s = State::default();
        s.hosts.insert(
            "h".into(),
            crate::state::Host {
                session: String::new(),
                with_cleanup: Vec::new(),
                rotate_refused: Vec::new(),
                disk_free: 1_000_000_000,
                disk_total: 100_000_000_000,
                agents: 2,
                machine: Some(crate::event::MachineStats {
                    load1: 10.0,
                    load5: 20.0,
                    load15: 30.0,
                    cores: 8,
                    memory_used: 12_000_000_000,
                    memory_total: 32_000_000_000,
                    ..Default::default()
                }),
                disk: None,
                repos: Vec::new(),
                mux_down: None,
                away: None,
                no_check: None,
                claude_untrusted: None,
                commit: None,
                behind_since: None,
                held: None,
                renames: false,
                succeeds: false,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: false,
                ts: now,
                started: None,
                programs: Vec::new(),
            },
        );
        let out = ps(&s, now, &Default::default());
        assert!(out.contains("HOSTS"), "{out}");
        assert!(out.contains("20.0/8 (2.5/c)"), "{out}");
        assert!(out.contains("12.0/32.0 GB"), "{out}");
        assert!(out.contains("1.0/100.0 GB"), "{out}");
        assert!(out.contains("5-minute load 20.0 on 8 cores"), "{out}");
        assert!(out.contains("disk free 1.0 GB below 5.0 GB"), "{out}");
    }

    #[test]
    fn role_view_shows_the_chain_and_reports() {
        use crate::event::{AgentState, Level};
        use crate::state::{Agent, Role};
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/impl-1".into(),
            Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Working,
                since: now,
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mk = |level, lead: Option<&str>, domain: Option<&str>| Role {
            level,
            lead: lead.map(str::to_string),
            domain: domain.map(str::to_string),
            by: "agent:h/s/root".into(),
            since: now,
        };
        s.roles.insert(
            "agent:h/s/root".into(),
            mk(Level::RootCoordinator, None, None),
        );
        s.roles.insert(
            "agent:h/s/lead-a".into(),
            mk(Level::DomainLead, Some("agent:h/s/root"), Some("payments")),
        );
        s.roles.insert(
            "agent:h/s/impl-1".into(),
            mk(Level::Implementer, Some("agent:h/s/lead-a"), None),
        );
        s.roles.insert(
            "agent:h/s/impl-2".into(),
            mk(Level::Implementer, Some("agent:h/s/lead-a"), None),
        );
        let out = role(&s, "agent:h/s/lead-a", now);
        assert!(out.contains("agent:h/s/lead-a  domain-lead · payments"));
        assert!(out.contains("root (root)"));
        // #455: impl-2 is not up, so it is no report any more.
        assert!(out.contains("reports: impl-1 (impl)\n"), "{out}");
        assert!(role(&s, "agent:h/s/nobody", now).contains("no role declared"));
    }

    #[test]
    fn a_tell_across_hubs_shows_its_state_in_sent_and_ps() {
        let now = Utc::now();
        let mut s = State::default();
        let p = crate::state::PeerTell {
            from: "agent:h/s/lead".into(),
            to: "peer:b/lead".into(),
            kind: "ASK".into(),
            reference: "o/r#1".into(),
            text: "?".into(),
            since: now,
            phase: crate::state::TellPhase::Read { at: now },
            chase: crate::state::Chase::ToldSender,
        };
        s.peer_tells.insert("E".into(), p);
        let line = "agent:h/s/lead → peer:b/lead  ASK o/r#1  read  no answer";
        let mine = outbox(&s, "agent:h/s/lead", now);
        assert!(mine.contains(line), "{mine}");
        let other = outbox(&s, "agent:h/s/other", now);
        assert!(!other.contains(line), "{other}");
        for all in [ps(&s, now, &Default::default()), board(&s, now)] {
            assert!(all.contains("== across hubs (1, 1 unanswered)"), "{all}");
            assert!(all.contains(line), "{all}");
        }
    }

    #[test]
    fn ps_shows_quotas() {
        use crate::event::*;
        let now = Utc::now();
        let quota = |kind: &str, exhausted: bool| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "s",
                Known::AgentQuota(AgentQuota {
                    host: "h".into(),
                    kind: kind.into(),
                    windows: vec![
                        QuotaWindow {
                            name: "5h".into(),
                            used_pct: 45.0,
                            resets_at: Some(now + chrono::Duration::hours(3)),
                        },
                        QuotaWindow {
                            name: "week".into(),
                            used_pct: 8.0,
                            resets_at: Some(now + chrono::Duration::days(2)),
                        },
                    ],
                    plan: Some("Pro".into()),
                    exhausted,
                    read_at: now - chrono::Duration::minutes(3),
                }),
            )
            .into_event()
        };
        let s = State::fold(&[quota("claude", false), quota("devin", true)]);
        assert_eq!(s.quotas.len(), 2);
        let out = ps(&s, now, &Default::default());
        assert!(out.contains("QUOTA"), "{out}");
        let row = |k: &str| out.lines().find(|l| l.contains(k)).unwrap_or("?");
        assert!(row("h:claude").contains("Pro"));
        assert!(row("h:claude").contains("5h 45% (resets "));
        assert!(row("h:claude").contains("week 8%"));
        assert!(row("h:claude").contains("read 3m ago"));
        assert!(row("h:devin").ends_with("  EXHAUSTED"));
    }

    #[test]
    fn ps_shows_kept_processes_with_their_reason_and_end() {
        let now = Utc::now();
        let mut s = State::default();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 55,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "serving the review build".into(),
            until: Some(now + chrono::Duration::hours(2)),
            started: now - chrono::Duration::minutes(5),
            cwd: None,
            since: now - chrono::Duration::minutes(5),
        });
        s.insert_test_keep(crate::state::Kept {
            pid: 56,
            until: Some(now - chrono::Duration::minutes(1)),
            ..s.keep("h", 55).unwrap().clone()
        });
        // a keep without an `until` lasts while its owner is up
        s.insert_test_keep(crate::state::Kept {
            pid: 57,
            until: None,
            ..s.keep("h", 55).unwrap().clone()
        });
        let out = ps(&s, now, &Default::default());
        assert!(out.contains("KEPT"), "{out}");
        let row = out.lines().find(|l| l.contains("h:55")).unwrap_or("?");
        assert!(
            row.contains("agent:h/s/a") && row.contains("serving the review build"),
            "{row}"
        );
        assert!(!out.lines().any(|l| l.contains("h:56")), "expired: {out}");
        assert!(
            !out.lines().any(|l| l.contains("h:57")),
            "owner down: {out}"
        );
        s.agents.insert(
            "agent:h/s/a".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: crate::event::AgentState::Idle,
                since: now - chrono::Duration::minutes(10),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let out = ps(&s, now, &Default::default());
        assert!(out.lines().any(|l| l.contains("h:57")), "owner up: {out}");
        s.agents.remove("agent:h/s/a");
        let out = ps(&s, now, &Default::default());
        assert!(!out.lines().any(|l| l.contains("h:57")), "lapsed: {out}");
        // the `until` keep still lists to its deadline even with the owner down
        assert!(out.lines().any(|l| l.contains("h:55")), "{out}");
    }

    #[test]
    fn ps_lists_detached_jobs_with_their_command_and_owner() {
        let now = Utc::now();
        let mut s = State::default();
        s.detached.insert(
            "h:91".into(),
            crate::state::Detached {
                host: "h".into(),
                pid: 91,
                agent: "agent:h/s/worker".into(),
                cmd: Some("cargo bench --release".into()),
                started: now - chrono::Duration::hours(3),
                since: now - chrono::Duration::hours(3),
                confirmed: true,
                sid: None,
            },
        );
        let out = ps(&s, now, &Default::default());
        assert!(out.contains("DETACHED"), "{out}");
        let row = out.lines().find(|l| l.contains("h:91")).unwrap_or("?");
        assert!(
            row.contains("cargo bench --release") && row.contains("worker"),
            "{row}"
        );
    }

    #[test]
    fn the_board_lists_what_waits_for_the_principal() {
        use crate::event::*;
        use crate::state::{Agent, Ask};
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/a".into(),
            Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: Some("claude".into()),
                pane: None,
                state: AgentState::Idle,
                since: now - chrono::Duration::minutes(10),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.episodes.insert(
            "agent:h/s/a".into(),
            crate::state::signalled(
                "question",
                Some("which branch?"),
                "claude",
                now - chrono::Duration::minutes(5),
            )
            .unwrap(),
        );
        s.asks.insert(
            "ask1".into(),
            crate::state::AskState::Open(Ask {
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                project: "p".into(),
                task: None,
                by: "agent:h/s/a".into(),
                question: "ship it?".into(),
                options: vec![],
                recommendation: None,
                context: None,
                cause: None,
                reminder: Default::default(),
                since: now - chrono::Duration::minutes(2),
            }),
        );
        let out = board(&s, now);
        assert!(out.contains("waiting for the principal (2)"), "{out}");
        assert!(
            out.contains("agent:h/s/a") && out.contains("which branch?"),
            "{out}"
        );
        assert!(out.contains("ship it?"), "{out}");
        // a signal for a down agent drops off the list
        s.episodes.insert(
            "agent:h/s/gone".into(),
            crate::state::signalled("question", Some("gone"), "claude", now).unwrap(),
        );
        let out = board(&s, now);
        assert!(out.contains("waiting for the principal (2)"), "{out}");
    }

    #[test]
    fn ask_ls_lists_only_the_open_asks() {
        let now = Utc::now();
        let mut s = State::default();
        let mut ask = |id: &str, q: &str, task: Option<&str>| {
            s.asks.insert(
                id.into(),
                crate::state::AskState::Open(crate::state::Ask {
                    addressee: None,
                    passes: vec![],
                    merge_yes: None,
                    builds: None,
                    note_options: vec![],
                    not_urgent: false,
                    rule: None,
                    why: None,
                    lead: None,
                    reference: None,
                    project: "p".into(),
                    task: task.map(str::to_string),
                    by: "agent:h/s/a".into(),
                    question: q.into(),
                    options: vec![],
                    recommendation: None,
                    context: None,
                    cause: None,
                    reminder: Default::default(),
                    since: now - chrono::Duration::minutes(5),
                }),
            );
        };
        ask("a1", "ship it?", Some("task:p/1"));
        ask("a2", "which branch?\nmore context", None);
        s.asks.insert(
            "a0".into(),
            crate::state::AskState::Withdrawn(crate::state::Withdrawn {
                answer: None,
                ask: crate::state::Ask {
                    addressee: None,
                    passes: vec![],
                    merge_yes: None,
                    builds: None,
                    note_options: vec![],
                    not_urgent: false,
                    rule: None,
                    why: None,
                    lead: None,
                    reference: None,
                    project: "p".into(),
                    task: None,
                    by: "agent:h/s/a".into(),
                    question: "stale one".into(),
                    options: vec![],
                    recommendation: None,
                    context: None,
                    cause: None,
                    reminder: Default::default(),
                    since: now,
                },
                reason: "moot".into(),
                by: "agent:h/s/a".into(),
                at: now,
            }),
        );
        let out = asks(&s, now);
        assert!(out.contains("a1") && out.contains("a2"), "{out}");
        assert!(
            out.contains("ship it?") && out.contains("task:p/1"),
            "{out}"
        );
        assert!(out.contains("agent:h/s/a"), "{out}");
        assert!(
            out.contains("which branch?") && !out.contains("more context"),
            "{out}"
        );
        assert!(!out.contains("a0") && !out.contains("stale one"), "{out}");
    }

    #[test]
    fn ago_buckets() {
        let now = Utc::now();
        let s = |n: i64| ago(now, now - chrono::Duration::seconds(n));
        assert_eq!(
            [s(5), s(125), s(3_725), s(200_000)],
            ["5s", "2m", "1h02m", "2d"]
        );
    }

    #[test]
    fn a_past_rule_is_expired_and_a_far_one_shows_its_date() {
        use crate::event::ResourceLimit;
        let now = Utc::now();
        let near = now + chrono::Duration::hours(2);
        let far = now + chrono::Duration::hours(30);
        let mut s = State::default();
        for (name, until) in [
            ("live", Some(near)),
            ("far", Some(far)),
            ("old", Some(now - chrono::Duration::hours(1))),
        ] {
            s.limits.insert(
                format!("h:{name}"),
                ResourceLimit {
                    host: "h".into(),
                    name: name.into(),
                    resources: vec!["sim".into()],
                    max: 1,
                    until,
                },
            );
        }
        let out = resources(&s, now);
        let local = |t: DateTime<Utc>| t.with_timezone(&chrono::Local);
        assert_eq!(at(far, far), local(far).format("%H:%M").to_string());
        assert_eq!(at(now, far), local(far).format("%d %b %H:%M").to_string());
        for (name, want) in [
            ("h:live", format!(" until {}", at(now, near))),
            (
                "h:far",
                format!(" until {}", local(far).format("%d %b %H:%M")),
            ),
            ("h:old", " expired".to_string()),
        ] {
            let line = out.lines().find(|l| l.contains(name)).unwrap();
            assert!(line.contains(&want), "{name}: {line}");
        }
        let old = out.lines().find(|l| l.contains("h:old")).unwrap();
        assert!(!old.contains("until"), "{old}");
    }

    /// #2598: the heavy queue as an older host says it, then as a host that writes all of it,
    /// and a waiting agent's place in `ps`.
    #[test]
    fn the_heavy_queue_names_its_jobs_and_a_waiting_agents_place() {
        use serde_json::{Value, json};
        let now = Utc::now();
        let mut s = State::default();
        let mut n = 0;
        let mut say = |s: &mut State, actor: (&str, &str), ty: &str, data: Value| {
            n += 1;
            let e = json!({
                // A host's report counts only when newer than the one before.
                "id": format!("01J{n:023}"), "v": 1, "ts": now + chrono::Duration::seconds(n),
                "actor": {"kind": actor.0, "id": actor.1}, "project": "p",
                "type": ty, "data": data
            });
            s.apply(&serde_json::from_value(e).unwrap());
        };
        let host = ("host", "host:h");
        let (waits, works) = ("agent:h/s/a", "agent:h/s/b");
        for (agent, state, tree) in [(waits, "done", "/w/a"), (works, "working", "/w/b")] {
            let up = json!({"agent": agent, "host": "h", "state": state});
            say(&mut s, ("agent", agent), "agent.up", up);
            s.first_cwd.insert(agent.into(), tree.into());
        }
        let hold = |pid: u32, cwd: &str| {
            json!({"host": "h", "resource": "heavy", "pid": pid, "since": now,
                   "cwd": cwd, "scope": "cargo test"})
        };
        say(&mut s, host, "resource.taken", hold(1, "/w/b"));
        // Twelve wait: the third is `a`'s, the fourth `b`'s.
        for pid in 2..14 {
            let cwd = match pid {
                4 => "/w/a/web",
                5 => "/w/b",
                _ => "/w/none",
            };
            say(&mut s, host, "resource.waiting", hold(pid, cwd));
        }
        let health = json!({"host": "h", "disk_free": 1, "disk_total": 2, "agents": 2,
                            "heavy_running": 7});
        say(&mut s, host, "host.health", health.clone());

        let out = heavy(&s, now);
        assert!(
            out.contains("HEAVY h: 7 run, 12 wait for the machine"),
            "{out}"
        );
        let oldest = out.lines().find(|l| l.contains("runs (oldest)")).unwrap();
        assert!(
            oldest.contains(" b ") && oldest.contains("cargo test"),
            "{out}"
        );
        assert!(
            out.contains("this host names only the oldest running job"),
            "{out}"
        );

        assert_eq!(heavy_place(&s, waits), Some((3, 12)));
        let out = ps(&s, now, &Default::default());
        let row = |id: &str| out.lines().find(|l| l.starts_with(id)).unwrap();
        assert!(row(waits).contains(" waits 3/12 "), "{out}");
        assert!(row(works).contains(" working "), "{out}");
        assert!(
            out.contains("HEAVY h:") && !out.contains("RESOURCE "),
            "{out}"
        );

        let mut whole = health.clone();
        whole["heavy_running"] = json!(3);
        whole["heavy"] = json!({"running": [
            {"pid": 1, "since": now, "cwd": "/w/b", "scope": "cargo test"},
            {"pid": 90, "since": now, "cwd": "/w/a", "scope": "bun test"},
            {"pid": 91, "since": now, "scope": "cargo build"}
        ], "next": "next is held by memory"});
        say(&mut s, host, "host.health", whole);
        let out = heavy(&s, now);
        assert!(out.contains("3 run, 12 wait"), "{out}");
        for (who, scope) in [
            (" b ", "cargo test"),
            (" a ", "bun test"),
            ("(process 91)", "cargo build"),
        ] {
            let found = |l: &str| l.contains("runs ") && l.contains(who) && l.contains(scope);
            assert!(out.lines().any(found), "{who}: {out}");
        }
        assert!(out.contains("  next is held by memory"), "{out}");
        assert!(!out.contains("names only the oldest"), "{out}");

        // A report names at most twenty running jobs and counts them all.
        let mut capped = health.clone();
        capped["heavy_running"] = json!(21);
        capped["heavy"] = json!({"running": (1..=20)
            .map(|pid| json!({"pid": pid, "since": now, "scope": "cargo test"}))
            .collect::<Vec<_>>()});
        say(&mut s, host, "host.health", capped);
        let out = heavy(&s, now);
        assert!(out.contains("HEAVY h: 21 run, 12 wait"), "{out}");
        assert!(out.contains("  and 1 more run\n"), "{out}");

        // A later report without it clears it.
        say(&mut s, host, "host.health", health);
        assert_eq!(s.hosts["h"].heavy, None);
        assert!(heavy(&s, now).contains("7 run"), "{}", heavy(&s, now));
    }

    #[test]
    fn ps_shows_pending_tells_and_their_oldest_age() {
        use crate::state::{Agent, Msg};
        let now = Utc::now();
        let id = "agent:h/s/a";
        let mut s = State::default();
        s.agents.insert(
            id.into(),
            Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: crate::event::AgentState::Working,
                since: now,
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        for m in [3, 7] {
            s.mail.insert(
                format!("m{m}"),
                crate::tell::Mail::sent(Msg {
                    from: "agent:h/s/c".into(),
                    to: id.into(),
                    kind: "OK".into(),
                    reference: "r".into(),
                    text: "t".into(),
                    since: now - chrono::Duration::minutes(m),
                }),
            );
        }
        assert_eq!(s.pending_for(id).0, 2);
        let out = ps(&s, now, &Default::default());
        assert!(out.contains("PENDING") && out.contains("2 (7m)"), "{out}");
    }
}
