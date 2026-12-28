//! `agent-fleet room` (#1646): how many more agents each host has room for, by section 1 of
//! `docs/design/1539-room.md`. Read-only: it judges the folded state and the agents' recorded
//! memory, and nothing acts on it.

use crate::agent_id::agent_host;
use crate::state::{Host, Limits, State};
use crate::stats::Dist;
use chrono::{DateTime, Duration, Utc};
use std::collections::BTreeMap;
use std::fmt::Write;

/// A host whose last `host.health` is older has no room.
const STALE: i64 = 10;
/// The 1-minute load per core from which no heavy job starts.
const HEAVY_LOAD_PER_CORE: f64 = 1.5;
/// Cores of one heavy job, until measured.
const JOB_CORES: f64 = 3.0;
/// Memory of one agent on a host with no sample.
const AGENT_MEMORY: u64 = 2_000_000_000;
/// Disk of one tree until measured.
const HEAVY_TREE: u64 = 5_000_000_000;
const LIGHT_TREE: u64 = 2_000_000_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Room {
    pub host: String,
    pub heavy: u64,
    pub light: u64,
    /// Why there is no room at all; empty when `heavy + light > 0`.
    pub none: Vec<String>,
    /// Why there is room for light agents only.
    pub no_heavy: Option<String>,
    /// Heavy jobs at once.
    pub slots: u64,
    /// Heavy jobs running, as the host counted them; `None`: the count is not known.
    pub running: Option<u32>,
    /// Memory of one agent, and how many of this host's agents it is the p90 of; 0: assumed.
    pub agent_memory: (u64, usize),
    /// Disk of one tree and the checkout it was measured on; `None`: the defaults.
    pub tree: Option<(u64, String)>,
    /// Agents started in the last minutes, whose share is held back.
    pub reserved: u64,
}

/// Every host's room. `peaks` is each agent's largest memory sample, in bytes.
pub fn room(s: &State, peaks: &BTreeMap<String, u64>, now: DateTime<Utc>) -> Vec<Room> {
    s.hosts
        .iter()
        .map(|(name, h)| of_host(s, name, h, peaks, now))
        .collect()
}

fn of_host(
    s: &State,
    name: &str,
    h: &Host,
    peaks: &BTreeMap<String, u64>,
    now: DateTime<Utc>,
) -> Room {
    let mine: Vec<u64> = peaks
        .iter()
        .filter(|(a, peak)| agent_host(a) == Some(name) && **peak > 0)
        .map(|(_, peak)| *peak)
        .collect();
    let of = Dist::of(mine);
    let agent_memory = match of.n {
        0 => (AGENT_MEMORY, 0),
        n => (of.p90, n),
    };
    let tree = tree(s, name, h);
    let reserved = s.unseen_spawns(name, h.ts, now).count() as u64;
    let mut out = Room {
        host: name.into(),
        heavy: 0,
        light: 0,
        none: Vec::new(),
        no_heavy: None,
        slots: 0,
        running: h.heavy_running,
        agent_memory,
        tree,
        reserved,
    };
    let age = now - h.ts;
    if age > Duration::minutes(STALE) {
        out.none = vec![format!("no report for {}", crate::ui::ago(now, h.ts))];
        return out;
    }
    // Room on a machine no agent can start on is none, whatever its numbers say (#1644).
    if let Some(why) = &h.mux_down {
        out.none = vec![why.clone()];
        return out;
    }
    let Some(m) = h.machine.as_ref().filter(|m| m.cores > 0) else {
        out.none = vec!["its report has no load or memory".into()];
        return out;
    };
    out.slots = ((HEAVY_LOAD_PER_CORE * f64::from(m.cores) / JOB_CORES) as u64).max(1);
    // The floors a spawn holds a host to.
    let limits = Limits::default();
    out.none = h.pressure(&limits);
    if !out.none.is_empty() {
        return out;
    }
    let memory = m
        .memory_total
        .saturating_sub(m.memory_used)
        .saturating_sub(limits.min_memory_free)
        .saturating_sub(reserved * agent_memory.0);
    let (heavy_tree, light_tree) = out
        .tree
        .as_ref()
        .map_or((HEAVY_TREE, LIGHT_TREE), |(d, _)| (*d, *d));
    // A report with no disk total did not sample the disk, so disk limits nothing.
    let disk = if h.disk_total == 0 {
        u64::MAX
    } else {
        h.disk_free
            .saturating_sub(limits.min_disk_free)
            .saturating_sub(reserved * heavy_tree)
    };
    let by_memory = memory / agent_memory.0;
    let resource = s.resources.get(&format!("{name}:{}", crate::heavy::HEAVY));
    // With no count from the host, the state names the oldest running job only, so more than
    // one counts as one.
    let running = out.running.map_or_else(
        || u64::from(resource.is_some_and(|r| r.holder.is_some())),
        u64::from,
    );
    let free_slots = out.slots.saturating_sub(running);
    out.no_heavy = if m.load1 >= HEAVY_LOAD_PER_CORE * f64::from(m.cores) {
        Some(format!("1-minute load over {HEAVY_LOAD_PER_CORE} per core"))
    } else if resource.is_some_and(|r| !r.waiting.is_empty()) {
        Some("a heavy job is waiting".into())
    } else if free_slots == 0 {
        Some("no heavy slot free".into())
    } else {
        None
    };
    if out.no_heavy.is_none() {
        out.heavy = by_memory.min(free_slots).min(disk / heavy_tree);
    }
    let disk_left = disk - out.heavy * heavy_tree;
    out.light = (by_memory - out.heavy).min(disk_left / light_tree);
    if out.heavy + out.light == 0 {
        if by_memory == 0 {
            out.none.push("memory".into());
        }
        if disk < light_tree {
            out.none.push("disk".into());
        }
    }
    out
}

/// Disk of one tree, only where measured: the p90 of each checkout's trees in the host's disk
/// breakdown, and of those the largest, as the next spawn's repository is not known.
fn tree(s: &State, name: &str, h: &Host) -> Option<(u64, String)> {
    let mut by_repo: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    for e in h.disk.iter().flat_map(|d| &d.breakdown) {
        if e.root == "worktrees" && e.bytes > 0 {
            // A tree with no record is named by its place: `<worktrees>/<repository>/<branch>`.
            let record = s.worktrees.get(&format!("{name}:{}", e.path));
            let repo = record
                .map(|w| w.state.repo.as_str())
                .or_else(|| e.path.rsplit('/').nth(1));
            if let Some(repo) = repo.and_then(|r| r.rsplit('/').next()) {
                by_repo.entry(repo).or_default().push(e.bytes);
            }
        }
    }
    by_repo
        .into_iter()
        .map(|(repo, sizes)| (Dist::of(sizes).p90, repo.to_string()))
        .max()
}

/// An id the log holds from before `since`, to read only what came after it: the newest the
/// state names, of a spawn request or of the start of an agent's life. `None`: read the whole log.
pub fn cursor(s: &State, since: DateTime<Utc>) -> Option<&str> {
    s.spawns
        .keys()
        .chain(s.agents.values().map(|a| &a.life))
        .filter(|id| {
            ulid::Ulid::from_string(id)
                .is_ok_and(|u| u.timestamp_ms() < since.timestamp_millis() as u64)
        })
        .max()
        .map(String::as_str)
}

/// One line per host, and under it the numbers the line was judged by.
pub fn render(rooms: &[Room], s: &State) -> String {
    let gb = |b: u64| b as f64 / 1e9;
    let mut out = String::new();
    for r in rooms {
        let n = r.heavy + r.light;
        let line = if n == 0 {
            format!("none: {}", r.none.join(", "))
        } else {
            let mut parts = Vec::new();
            if r.heavy > 0 {
                parts.push(format!("{} heavy", r.heavy));
            }
            if r.light > 0 {
                parts.push(format!("{} light", r.light));
            }
            let why = r.no_heavy.as_ref().filter(|_| r.heavy == 0);
            let why = why.map(|w| format!(" (no heavy: {w})")).unwrap_or_default();
            format!("room for {n} more: {}{why}", parts.join(", "))
        };
        let _ = writeln!(out, "{}: {line}", r.host);
        let Some(h) = s.hosts.get(&r.host) else {
            continue;
        };
        let Some(m) = &h.machine else { continue };
        let (mem, n) = r.agent_memory;
        let of = match n {
            0 => "assumed".into(),
            1 => "of 1 agent".into(),
            n => format!("p90 of {n} agents"),
        };
        let tree = match &r.tree {
            Some((d, repo)) => format!("{:.1} GB ({repo})", gb(*d)),
            None => "not measured (5 GB heavy, 2 GB light)".into(),
        };
        let _ = write!(
            out,
            "  load {:.1} / {:.1} on {} cores · memory {:.1} GB · disk {:.1} GB · \
             one agent {:.1} GB ({of}) · one tree {tree}",
            m.load1,
            m.load5,
            m.cores,
            gb(m.memory_total.saturating_sub(m.memory_used)),
            gb(h.disk_free),
            gb(mem),
        );
        if r.reserved > 0 {
            let _ = write!(out, " · held back for {} just started", r.reserved);
        }
        // A host that was not judged has no slots to set a count against.
        match r.running {
            _ if r.slots == 0 => {}
            Some(n) => {
                let _ = write!(out, " · {n} of {} heavy slots taken", r.slots);
            }
            None => out.push_str(" · running heavy jobs not counted"),
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use serde_json::{Value, json};

    const GB: u64 = 1_000_000_000;

    fn fold(s: &mut State, at: DateTime<Utc>, kind: &str, data: Value) {
        let body: Known = serde_json::from_value(json!({ "type": kind, "data": data })).unwrap();
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let mut e = Envelope::new(host, "p", body);
        e.ts = at;
        s.apply(&e.into_event());
    }

    /// 8 cores, 16 GB, load 2, 40 GB of disk free.
    fn health() -> Value {
        json!({ "host": "h", "disk_free": 40 * GB, "disk_total": 500 * GB, "agents": 0,
            "machine": { "load1": 2.0, "load5": 2.0, "load15": 2.0, "cores": 8,
                "memory_used": 4 * GB, "memory_total": 16 * GB } })
    }

    fn judged(change: impl FnOnce(&mut Value), now: DateTime<Utc>) -> Room {
        let mut h = health();
        change(&mut h);
        let mut s = State::default();
        fold(&mut s, now, "host.health", h);
        room(&s, &peaks(), now).remove(0)
    }

    /// One agent of the host that held 3 GB, so (16 − 4 − 2) / 3 = 3 agents fit by memory.
    fn peaks() -> BTreeMap<String, u64> {
        BTreeMap::from([
            ("agent:h/s/a".into(), 3 * GB),
            ("agent:x/s/b".into(), 60 * GB),
        ])
    }

    #[test]
    fn the_cursor_is_the_newest_id_from_before_the_window() {
        let now = Utc::now();
        let id = |hours: i64| {
            let at = std::time::SystemTime::from(now - Duration::hours(hours));
            ulid::Ulid::from_datetime(at).to_string()
        };
        let mut s = State::default();
        let spawn: SpawnRequested = serde_json::from_value(json!({ "name": "n",
            "agent": "agent:h/s/n", "host": "h", "session": "s", "repo": "o/r", "branch": "b",
            "profile": "p", "brief": "x", "why": "t" }))
        .unwrap();
        let (old, older, young) = (id(30), id(50), id(2));
        for i in [&old, &older, &young] {
            let sp = crate::state::Spawn::requested(spawn.clone(), "c".into(), "p".into(), now);
            s.spawns.insert(i.clone(), sp);
        }
        assert_eq!(cursor(&s, now - Duration::hours(24)), Some(old.as_str()));
        assert_eq!(cursor(&s, now - Duration::hours(72)), None);
    }

    #[test]
    fn a_free_host_has_room_by_memory_and_only_its_own_agents_count() {
        let r = judged(|_| {}, Utc::now());
        assert_eq!((r.heavy, r.light, r.slots), (3, 0, 4));
        assert_eq!(r.agent_memory, (3 * GB, 1));
    }

    #[test]
    fn load_stops_heavy_at_one_and_a_half_per_core_and_everything_at_two() {
        let busy = judged(|h| h["machine"]["load1"] = json!(12.0), Utc::now());
        assert_eq!((busy.heavy, busy.light), (0, 3));
        assert!(busy.no_heavy.unwrap().contains("1-minute load"));
        let full = judged(|h| h["machine"]["load5"] = json!(17.0), Utc::now());
        assert_eq!((full.heavy, full.light), (0, 0));
        assert!(full.none[0].starts_with("5-minute load"), "{:?}", full.none);
    }

    #[test]
    fn short_memory_is_no_room_and_never_below_zero() {
        // Under the floor: the spawn gate's own words.
        let r = judged(|h| h["machine"]["memory_used"] = json!(15 * GB), Utc::now());
        assert_eq!((r.heavy, r.light), (0, 0));
        assert!(r.none[0].starts_with("memory available"), "{:?}", r.none);
        // Over the floor, but no whole agent fits.
        let r = judged(|h| h["machine"]["memory_used"] = json!(12 * GB), Utc::now());
        assert_eq!(
            (r.heavy, r.light, r.none),
            (0, 0, vec!["memory".to_string()])
        );
    }

    #[test]
    fn disk_holds_heavy_trees_first_and_then_light_ones() {
        // 14 − 5 = 9 GB: one heavy tree of 5, then two light ones of 2.
        let r = judged(|h| h["disk_free"] = json!(14 * GB), Utc::now());
        assert_eq!((r.heavy, r.light), (1, 2));
        let r = judged(|h| h["disk_free"] = json!(6 * GB), Utc::now());
        assert_eq!((r.heavy, r.light, r.none), (0, 0, vec!["disk".to_string()]));
        let r = judged(|h| h["disk_free"] = json!(GB), Utc::now());
        assert!(r.none[0].starts_with("disk free"), "{:?}", r.none);
    }

    #[test]
    fn a_host_silent_for_over_ten_minutes_has_no_room() {
        let now = Utc::now();
        let mut s = State::default();
        fold(&mut s, now - Duration::minutes(11), "host.health", health());
        let r = room(&s, &peaks(), now).remove(0);
        assert_eq!((r.heavy, r.light), (0, 0));
        assert_eq!(r.none, ["no report for 11m"]);
        assert!(render(&[r], &s).starts_with("h: none: no report for 11m\n"));
    }

    #[test]
    fn a_host_that_cannot_reach_its_multiplexer_has_no_room_and_says_why() {
        let now = Utc::now();
        let mut h = health();
        h["stats"] = json!({ "uptime_s": 1, "max_rss_kb": 1, "cpu_ms": 1, "rings": 0,
            "ring_failures": 0, "herdr_errors": 1, "write_failures": 0, "spooled": 0,
            "recent": [{ "at": now, "kind": "herdr", "subject": crate::state::MUX_SUBJECT,
                "text": "no agent can start here: the herdr session `s` is not running" }] });
        let mut s = State::default();
        fold(&mut s, now, "host.health", h);
        let r = room(&s, &peaks(), now).remove(0);
        assert_eq!((r.heavy, r.light), (0, 0));
        assert!(
            r.none[0].starts_with(crate::state::NO_START),
            "{:?}",
            r.none
        );
        // The next report without the entry clears it.
        fold(&mut s, now + Duration::seconds(1), "host.health", health());
        assert_eq!(room(&s, &peaks(), now)[0].heavy, 3);
    }

    #[test]
    fn a_start_in_the_last_five_minutes_holds_its_share_back() {
        let now = Utc::now();
        let spawn = json!({ "name": "n", "agent": "agent:h/s/n", "host": "h", "session": "s",
            "repo": "o/r", "branch": "b", "profile": "p", "brief": "x", "why": "t" });
        // One still waiting for its answer holds it however old (#2830); a started one until
        // the report shows it.
        for (minutes, answered, heavy) in [(1, false, 2), (6, false, 2), (1, true, 2), (6, true, 3)]
        {
            let mut s = State::default();
            fold(&mut s, now, "host.health", health());
            let at = now - Duration::minutes(minutes);
            fold(&mut s, at, "spawn.requested", spawn.clone());
            if answered {
                let re = s.spawns.keys().next().unwrap().clone();
                let ok = json!({ "agent": "agent:h/s/n", "ok": true });
                let mut e = Envelope::new(
                    Actor {
                        kind: ActorKind::Host,
                        id: "host:h".into(),
                    },
                    "p",
                    serde_json::from_value::<Known>(json!({ "type": "spawn.result", "data": ok }))
                        .unwrap(),
                )
                .re(&re);
                e.ts = at;
                s.apply(&e.into_event());
            }
            let r = room(&s, &peaks(), now).remove(0);
            assert_eq!(r.heavy, heavy, "{minutes} min ago");
        }
    }

    #[test]
    fn a_waiting_heavy_job_leaves_light_room_only() {
        let now = Utc::now();
        let mut s = State::default();
        fold(&mut s, now, "host.health", health());
        let seat = |pid: u32| json!({ "host": "h", "resource": "heavy", "pid": pid, "since": now });
        fold(&mut s, now, "resource.taken", seat(1));
        let r = room(&s, &peaks(), now).remove(0);
        assert_eq!((r.heavy, r.light), (3, 0), "a slot is left");
        fold(&mut s, now, "resource.waiting", seat(2));
        let r = room(&s, &peaks(), now).remove(0);
        assert_eq!((r.heavy, r.light), (0, 3));
    }

    #[test]
    fn running_heavy_jobs_take_their_slots_and_a_report_without_the_count_clears_it() {
        let now = Utc::now();
        let mut s = State::default();
        let mut counted = health();
        // The fold takes a report only when it is newer.
        let at = |sec: i64| now + Duration::seconds(sec);
        for (sec, count, heavy) in [(0, 2, 2), (1, 4, 0), (2, 9, 0)] {
            counted["heavy_running"] = json!(count);
            fold(&mut s, at(sec), "host.health", counted.clone());
            let r = room(&s, &peaks(), now).remove(0);
            assert_eq!(
                (r.heavy, r.running),
                (heavy, Some(count)),
                "{count} running"
            );
        }
        let line = render(&room(&s, &peaks(), now), &s);
        assert!(
            line.contains("no heavy slot free") && line.contains("9 of 4 heavy slots"),
            "{line}"
        );
        // An older host's report: no count is kept from before.
        fold(&mut s, at(3), "host.health", health());
        let r = room(&s, &peaks(), now).remove(0);
        assert_eq!((r.heavy, r.running), (3, None));
        assert!(render(&[r], &s).contains("running heavy jobs not counted"));
    }

    #[test]
    fn a_tree_is_the_largest_repositorys_p90_and_only_where_measured() {
        let now = Utc::now();
        let entry =
            |path: &str, bytes: u64| json!({ "root": "worktrees", "path": path, "bytes": bytes });
        let mut h = health();
        h["disk"] = json!({ "sampled_at": now, "breakdown": [
            entry("/w/big/a", 8 * GB), entry("/w/small/b", GB), entry("/w/norecord/c", 6 * GB),
        ]});
        let mut s = State::default();
        fold(&mut s, now, "host.health", h);
        for (path, repo) in [("/w/big/a", "/r/big"), ("/w/small/b", "/r/small")] {
            let tree = json!({ "host": "h", "path": path, "repo": repo, "head": "0",
                "unpushed": 0, "dirty": 0, "files": [], "last_commit": now });
            fold(&mut s, now, "worktree.state", tree);
        }
        let r = room(&s, &peaks(), now).remove(0);
        assert_eq!(r.tree, Some((8 * GB, "big".into())));
        s.worktrees.remove("h:/w/big/a");
        s.worktrees.remove("h:/w/small/b");
        let h = &s.hosts["h"];
        assert_eq!(
            tree(&s, "h", h),
            Some((8 * GB, "big".into())),
            "named by path"
        );
        // 40 − 5 = 35 GB: three heavy trees of 8, then no memory left.
        assert_eq!((r.heavy, r.light), (3, 0));
    }
}
