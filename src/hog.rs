//! Process-group CPU hogs no agent or lock owns: pure sampling and the three-sample watch.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};

use crate::scan::Procs;

/// A group at or over this share of one core is hot.
pub const CPU_PCT: u32 = 50;
/// Hot samples needed before a report.
pub const SAMPLES: u32 = 3;
/// The first hot sample must also be this old: three samples alone are only two scan intervals.
pub const MIN: Duration = Duration::minutes(15);
/// Members a `proc.hog` event names; the full local list is what the stop path uses.
pub const MAX_PIDS: usize = 1024;
/// Characters of one process name a parent chain carries.
pub const MAX_NAME: usize = 80;

/// One hot process group in one sample.
#[derive(Debug, Clone, PartialEq)]
pub struct Hot {
    pub pgid: u32,
    pub pids: Vec<u32>,
    pub cpu_pct: u32,
    /// Root-first parent chain of the member that used the most CPU, `name(pid)` entries.
    pub chain: Vec<String>,
    /// The oldest start time in the group: part of its identity against pgid reuse.
    pub started: Option<DateTime<Utc>>,
}

/// A group hot long enough to report.
#[derive(Debug, Clone, PartialEq)]
pub struct Hog {
    pub pgid: u32,
    pub pids: Vec<u32>,
    pub cpu_pct: u32,
    pub chain: Vec<String>,
    pub started: Option<DateTime<Utc>>,
    pub since: DateTime<Utc>,
    pub samples: u32,
}

#[derive(Debug, Clone, PartialEq)]
struct Tracked {
    started: Option<DateTime<Utc>>,
    since: DateTime<Utc>,
    samples: u32,
}

/// The hot groups seen scan by scan. A cool scan or a changed group identity resets the count.
#[derive(Debug, Default)]
pub struct Watch {
    hot: HashMap<u32, Tracked>,
    /// Groups whose live owner was already told, by identity (`started`), so one hog is told once.
    told: HashMap<u32, Option<DateTime<Utc>>>,
}

impl Watch {
    /// One scan's hot groups, at `now`. Returns the ones that have been hot for at least
    /// `SAMPLES` consecutive scans and `MIN` since the first of them.
    pub fn scan(&mut self, hot: &[Hot], now: DateTime<Utc>) -> Vec<Hog> {
        let current: HashSet<u32> = hot.iter().map(|h| h.pgid).collect();
        self.hot.retain(|pgid, _| current.contains(pgid));
        self.told.retain(|pgid, _| current.contains(pgid));
        let mut out = Vec::new();
        for h in hot {
            let tracked = match self.hot.get_mut(&h.pgid) {
                Some(t) if t.started == h.started => {
                    t.samples += 1;
                    t
                }
                _ => {
                    self.hot.insert(
                        h.pgid,
                        Tracked {
                            started: h.started,
                            since: now,
                            samples: 1,
                        },
                    );
                    self.hot.get_mut(&h.pgid).expect("just inserted")
                }
            };
            if tracked.samples >= SAMPLES && now - tracked.since >= MIN {
                out.push(Hog {
                    pgid: h.pgid,
                    pids: h.pids.clone(),
                    cpu_pct: h.cpu_pct,
                    chain: h.chain.clone(),
                    started: h.started,
                    since: tracked.since,
                    samples: tracked.samples,
                });
            }
        }
        out
    }
}

impl Watch {
    /// Whether `hog`'s live owner is yet to be told: true once per group identity.
    pub fn first_tell(&mut self, hog: &Hog) -> bool {
        self.told.insert(hog.pgid, hog.started) != Some(hog.started)
    }
}

/// The one live agent a hot group is all strays of: every member carries a `LIVE_WHY` proof and
/// a cwd inside a worktree `homes` (agent, path) assigns to that agent. Anything else — a member
/// unproved, outside every home, or in two agents' homes — is nobody's to tell.
pub fn live_owner<'a>(
    hog: &Hog,
    procs: &Procs,
    proved: &HashMap<u32, String>,
    homes: &'a [(String, String)],
) -> Option<&'a str> {
    let mut owner = None;
    for pid in &hog.pids {
        if proved.get(pid).map(String::as_str) != Some(crate::scan::LIVE_WHY) {
            return None;
        }
        let cwd = procs.0.get(pid)?.cwd.as_deref()?;
        let of = homes
            .iter()
            .filter(|(_, path)| crate::scan::inside(cwd, path));
        let (agent, home) = of.clone().max_by_key(|(_, path)| path.len())?;
        if of.clone().any(|(a, p)| p.len() == home.len() && a != agent) {
            return None;
        }
        if *owner.get_or_insert(agent.as_str()) != agent.as_str() {
            return None;
        }
    }
    owner
}

/// The processes a hog scan must never blame: every pane-tree pid the host already collected,
/// the tree of every live lock holder, and the tree of every `agent-fleet` process. The last is
/// ownership by fact, not a command-name exclusion: the fleet process is what holds a merge
/// gate's flock while the gate runs under it.
pub fn owned_pids(procs: &Procs, pane_trees: &HashSet<u32>, lock_holders: &[u32]) -> HashSet<u32> {
    let mut out = pane_trees.clone();
    for (&pid, p) in &procs.0 {
        if p.name == "agent-fleet" {
            out.extend(procs.tree(pid));
        }
    }
    for &pid in lock_holders {
        out.extend(procs.tree(pid));
    }
    out
}

/// The member list a report carries, bounded so one runaway group cannot outgrow the event
/// size limit. Detection and stopping still use the full local list.
pub fn report_pids(pids: &[u32]) -> Vec<u32> {
    pids.iter().take(MAX_PIDS).copied().collect()
}

fn short_name(name: &str) -> String {
    if name.chars().count() <= MAX_NAME {
        return name.to_string();
    }
    let mut out: String = name.chars().take(MAX_NAME).collect();
    out.push_str("...");
    out
}

/// Groups whose summed CPU since `before` is at least `CPU_PCT`. A group with any owned member
/// is the owner's job (a pipeline can put several of its processes in one group) and is out.
pub fn hot_groups(procs: &Procs, before: &Procs, gap_ms: u64, owned: &HashSet<u32>) -> Vec<Hot> {
    let mut groups: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (&pid, p) in &procs.0 {
        if p.zombie {
            continue;
        }
        if let Some(pgid) = p.pgid {
            groups.entry(pgid).or_default().push(pid);
        }
    }
    let mut out = Vec::new();
    for (pgid, mut pids) in groups {
        if pgid == 0 {
            continue; // kernel threads are no user process group
        }
        pids.sort_unstable();
        if pids.iter().any(|p| owned.contains(p)) {
            continue;
        }
        let cpu_pct = procs.cpu_pct(before, &pids, gap_ms);
        if cpu_pct < CPU_PCT {
            continue;
        }
        let used = |pid: u32| {
            procs.0.get(&pid).map_or(0, |p| {
                p.cpu_ms
                    .saturating_sub(before.0.get(&pid).map_or(0, |b| b.cpu_ms))
            })
        };
        let hottest = pids.iter().copied().max_by_key(|&pid| used(pid));
        let started = pids
            .iter()
            .filter_map(|pid| procs.0.get(pid)?.started)
            .min();
        out.push(Hot {
            pgid,
            chain: hottest.map_or_else(Vec::new, |pid| chain(procs, pid)),
            pids,
            cpu_pct,
            started,
        });
    }
    out
}

/// pid → uid from `ps -axo pid=,uid=` (the same on Linux and macOS). Empty when `ps` fails, so
/// nothing is dismissed as another user's.
pub fn uids() -> HashMap<u32, u32> {
    std::process::Command::new("ps")
        .args(["-axo", "pid=,uid="])
        .output()
        .map(|o| parse_uids(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

fn parse_uids(s: &str) -> HashMap<u32, u32> {
    s.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?))
        })
        .collect()
}

/// Whether every member runs as a uid other than `own`, or from an OS path (`/System`,
/// `/usr/libexec`, read off argv[0]): an OS daemon or another user's job is not the fleet's to
/// stop, only to mention (#263). A member with neither proof keeps the group a hog.
pub fn foreign_group(hot: &Hot, procs: &Procs, uids: &HashMap<u32, u32>, own: u32) -> bool {
    hot.pids.iter().all(|p| {
        uids.get(p).is_some_and(|&u| u != own)
            || procs
                .0
                .get(p)
                .and_then(|p| p.args.as_deref())
                .is_some_and(|a| a.starts_with("/System/") || a.starts_with("/usr/libexec/"))
    })
}

/// The root-first parent chain of `pid`, as `name(pid)` entries. Stops at a missing parent or
/// a cycle rather than inventing ancestry.
pub fn chain(procs: &Procs, pid: u32) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut at = Some(pid);
    for _ in 0..64 {
        let Some(pid) = at else { break };
        if !seen.insert(pid) {
            break;
        }
        let Some(p) = procs.0.get(&pid) else {
            break;
        };
        out.push(format!("{}({pid})", short_name(&p.name)));
        if p.ppid == 0 || p.ppid == pid {
            break;
        }
        at = Some(p.ppid);
    }
    out.reverse();
    out
}

/// Whether every member of a hot group carries a `proc.orphaned` proof: only then may the host
/// stop it. One unproved member keeps the whole group report-only.
pub fn orphan_group(hog: &Hog, proved: &HashMap<u32, String>) -> bool {
    !hog.pids.is_empty()
        && hog.pids.iter().all(|pid| {
            proved
                .get(pid)
                .is_some_and(|why| !crate::scan::report_only(why))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Proc;

    fn at(min: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000 + min * 60, 0).unwrap()
    }

    fn proc(pid: u32, ppid: u32, pgid: u32, name: &str, cpu_ms: u64) -> (u32, Proc) {
        (
            pid,
            Proc {
                start: None,
                ppid,
                cpu_ms,
                rss_kb: 0,
                name: name.into(),
                cwd: None,
                deleted: false,
                args: Some(format!("{name} --run")),
                started: Some(at(0)),
                pgid: Some(pgid),
                sid: None,
                zombie: false,
                service: None,
            },
        )
    }

    fn table(list: &[(u32, Proc)]) -> Procs {
        Procs(list.iter().cloned().collect())
    }

    #[test]
    fn a_hog_of_live_strays_has_one_owner_and_is_told_once() {
        let mut list = vec![proc(100, 1, 100, "python", 0), proc(101, 1, 100, "sh", 0)];
        for (_, p) in &mut list {
            p.cwd = Some("/w/a/sub".into());
        }
        let procs = table(&list);
        let hog = Hog {
            pgid: 100,
            pids: vec![100, 101],
            cpu_pct: 90,
            chain: vec![],
            started: Some(at(0)),
            since: at(0),
            samples: 3,
        };
        let live = |pids: &[u32]| -> HashMap<u32, String> {
            pids.iter()
                .map(|p| (*p, crate::scan::LIVE_WHY.to_string()))
                .collect()
        };
        let homes = vec![("agent:a".to_string(), "/w/a".to_string())];
        assert_eq!(
            live_owner(&hog, &procs, &live(&[100, 101]), &homes),
            Some("agent:a")
        );
        // one member unproved, or not a live-tree stray: nobody's to tell
        assert_eq!(live_owner(&hog, &procs, &live(&[100]), &homes), None);
        let mut dead = live(&[100, 101]);
        dead.insert(101, "orphan".into());
        assert_eq!(live_owner(&hog, &procs, &dead, &homes), None);
        // two agents' homes
        let mut two = homes.clone();
        two.push(("agent:b".into(), "/w/a/sub".into()));
        assert_eq!(
            live_owner(&hog, &procs, &live(&[100, 101]), &two),
            Some("agent:b")
        );
        // two agents in one home: nobody's to tell, in either order (#3083)
        let mut shared = homes.clone();
        shared.push(("agent:b".into(), "/w/a".into()));
        assert_eq!(live_owner(&hog, &procs, &live(&[100, 101]), &shared), None);
        shared.reverse();
        assert_eq!(live_owner(&hog, &procs, &live(&[100, 101]), &shared), None);
        assert_eq!(live_owner(&hog, &procs, &live(&[100, 101]), &[]), None);

        let mut w = Watch::default();
        assert!(w.first_tell(&hog));
        assert!(!w.first_tell(&hog));
    }

    #[test]
    fn cpu_is_summed_per_process_group_and_an_owned_member_skips_it() {
        let before = table(&[
            proc(1, 0, 1, "launchd", 0),
            proc(100, 1, 100, "bash", 1_000),
            proc(101, 100, 100, "python", 2_000),
            proc(200, 1, 200, "node", 3_000),
            proc(2, 0, 0, "kernel_task", 4_000),
        ]);
        let now = table(&[
            proc(1, 0, 1, "launchd", 0),
            proc(100, 1, 100, "bash", 1_200),
            proc(101, 100, 100, "python", 2_400),
            proc(200, 1, 200, "node", 3_100),
            proc(2, 0, 0, "kernel_task", 5_000),
        ]);
        let hot = hot_groups(&now, &before, 1_000, &HashSet::new());
        assert_eq!(hot.len(), 1, "kernel group 0 is not a user process group");
        assert_eq!(hot[0].pgid, 100);
        assert_eq!(hot[0].cpu_pct, 60, "200 ms + 400 ms over one second");
        assert_eq!(hot[0].pids, vec![100, 101]);
        assert_eq!(
            hot[0].chain,
            vec!["launchd(1)", "bash(100)", "python(101)"],
            "the parent chain of the member that used the most CPU"
        );
        assert_eq!(hot[0].started, Some(at(0)));
        let owned = HashSet::from([101]);
        assert!(
            hot_groups(&now, &before, 1_000, &owned).is_empty(),
            "one owned member makes the whole group the owner's job"
        );
    }

    #[test]
    fn a_group_wholly_another_uids_or_the_os_is_foreign() {
        let uids = parse_uids("  1     0\n 100     0\n 101 1000\n 200     0\n 300 1000\n");
        let mut os = proc(300, 1, 300, "mds", 0);
        os.1.args = Some("/System/Library/mds -x".into());
        let procs = table(&[os, proc(101, 1, 101, "mine", 0)]);
        let mut h = hot(200);
        assert!(
            foreign_group(&h, &procs, &uids, 1000),
            "a uid-0 group is the OS's"
        );
        h.pids = vec![100, 101];
        assert!(
            !foreign_group(&h, &procs, &uids, 1000),
            "one member of ours keeps it"
        );
        h.pids = vec![300];
        assert!(
            foreign_group(&h, &procs, &uids, 1000),
            "an OS path counts at our own uid"
        );
        h.pids = vec![400];
        assert!(
            !foreign_group(&h, &procs, &uids, 1000),
            "an unknown uid keeps it"
        );
        assert!(
            !foreign_group(&hot(200), &procs, &uids, 0),
            "root's own groups stay"
        );
    }

    fn hot(pgid: u32) -> Hot {
        Hot {
            pgid,
            pids: vec![pgid],
            cpu_pct: 80,
            chain: vec!["init(1)".into(), format!("hog({pgid})")],
            started: Some(at(0)),
        }
    }

    #[test]
    fn a_report_needs_three_hot_samples_spanning_fifteen_minutes() {
        let mut watch = Watch::default();
        assert!(watch.scan(&[hot(100)], at(0)).is_empty());
        assert!(watch.scan(&[hot(100)], at(5)).is_empty());
        assert!(
            watch.scan(&[hot(100)], at(10)).is_empty(),
            "the third sample alone is only ten minutes of scans"
        );
        let got = watch.scan(&[hot(100)], at(15));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].since, at(0));
        assert_eq!(got[0].samples, 4);
    }

    #[test]
    fn a_cool_scan_or_a_reused_pgid_resets_the_count() {
        let mut watch = Watch::default();
        assert!(watch.scan(&[hot(100)], at(0)).is_empty());
        assert!(watch.scan(&[], at(5)).is_empty());
        assert!(watch.scan(&[hot(100)], at(10)).is_empty());
        assert!(watch.scan(&[hot(100)], at(25)).is_empty());

        let mut watch = Watch::default();
        assert!(watch.scan(&[hot(100)], at(0)).is_empty());
        assert!(watch.scan(&[hot(100)], at(5)).is_empty());
        let mut reused = hot(100);
        reused.started = Some(at(8));
        assert!(watch.scan(&[reused.clone()], at(10)).is_empty());
        assert!(watch.scan(&[reused.clone()], at(15)).is_empty());
        assert!(
            watch.scan(&[reused.clone()], at(20)).is_empty(),
            "three samples count from the reused group's first hot sample"
        );
        assert_eq!(watch.scan(&[reused], at(25)).len(), 1);
    }

    #[test]
    fn a_report_bounds_its_pid_list_and_chain_names() {
        let pids: Vec<u32> = (1..=2_000).collect();
        let got = report_pids(&pids);
        assert_eq!(got.len(), MAX_PIDS);
        assert_eq!(got[0], 1);
        assert_eq!(got[MAX_PIDS - 1], MAX_PIDS as u32);

        let long = "x".repeat(300);
        let procs = table(&[proc(1, 0, 1, "launchd", 0), proc(100, 1, 100, &long, 0)]);
        let chain = chain(&procs, 100);
        assert_eq!(chain.len(), 2);
        assert!(chain[1].len() <= MAX_NAME + 10, "{}", chain[1].len());
    }

    #[test]
    fn ownership_covers_panes_lock_holder_trees_and_fleet_processes() {
        let procs = table(&[
            proc(1, 0, 1, "launchd", 0),
            proc(50, 1, 50, "zsh", 0),
            proc(200, 1, 200, "bash", 0),
            proc(201, 200, 201, "xcodebuild", 0),
            proc(300, 1, 300, "agent-fleet", 0),
            proc(301, 300, 301, "gate", 0),
            proc(400, 1, 400, "python", 0),
        ]);
        let owned = owned_pids(&procs, &HashSet::from([50]), &[200]);
        for pid in [50, 200, 201, 300, 301] {
            assert!(owned.contains(&pid), "pid {pid} is owned");
        }
        assert!(!owned.contains(&400), "an unrelated process stays unowned");
    }

    #[test]
    fn a_group_is_stoppable_only_when_every_member_is_a_proved_orphan() {
        let hog = Hog {
            pgid: 100,
            pids: vec![100, 101],
            cpu_pct: 80,
            chain: Vec::new(),
            started: Some(at(0)),
            since: at(0),
            samples: 4,
        };
        let proved = HashMap::from([(100, "worktree gone".to_string())]);
        assert!(!orphan_group(&hog, &proved));
        let proved = HashMap::from([
            (100, "worktree gone".to_string()),
            (101, "worktree gone".to_string()),
        ]);
        assert!(orphan_group(&hog, &proved));

        let proved = HashMap::from([
            (100, crate::scan::LIVE_WHY.to_string()),
            (101, crate::scan::LIVE_WHY.to_string()),
        ]);
        assert!(
            !orphan_group(&hog, &proved),
            "a stray in a live worktree is reported, never a kill proof"
        );
    }
}
