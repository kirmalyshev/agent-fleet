//! What a gone agent left running (#1371): a reparented process the fleet started, whatever it
//! runs and wherever it stands, that no live agent owns. The other proofs need a tool name, a
//! lock, a fleet worktree around the cwd or a spawn record; this one reads the process's own
//! environment and folders, and the deleted files it keeps open.
//!
//! Its `why` is the whole report: who started it and how that is known, what is gone, the
//! command, the CPU and the disk held. A proof the fleet may stop on its own starts with
//! [`LEFT`]; one only a person may stop starts with [`LEFT_REPORT`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use super::{LIVE_WHY, Proc, Procs, UNHELD_MIN, bytes, inside, nosignal_pids, reparented};

/// The `why` prefix of a leftover the fleet may stop.
pub const LEFT: &str = "left behind: ";
/// The `why` prefix of a leftover the fleet reports and never stops.
pub const LEFT_REPORT: &str = "left behind (report only): ";

/// Whether a proof's `why` is one the fleet never signals on its own.
pub fn report_only(why: &str) -> bool {
    why == LIVE_WHY || why.starts_with(LEFT_REPORT)
}

/// What a process's environment says about who started it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FleetEnv {
    /// `AGENT_FLEET_JOB`: only `run --detach` sets it.
    pub job: Option<String>,
    /// `AGENT_FLEET_AGENT`: spawn sets it in a pane, and anyone may export it.
    pub agent: Option<String>,
    /// `TMPDIR`: spawn points it at the agent's scratch.
    pub tmpdir: Option<String>,
}

/// The [`FleetEnv`] in a NUL-separated `KEY=VALUE` blob.
pub fn fleet_env_of(blob: &[u8]) -> FleetEnv {
    let mut env = FleetEnv::default();
    for e in blob.split(|&b| b == 0) {
        match std::str::from_utf8(e).ok().and_then(|e| e.split_once('=')) {
            Some(("AGENT_FLEET_JOB", v)) => env.job = Some(v.to_string()),
            Some(("AGENT_FLEET_AGENT", v)) => env.agent = Some(v.to_string()),
            Some(("TMPDIR", v)) => env.tmpdir = Some(v.trim_end_matches('/').to_string()),
            _ => {}
        }
    }
    env
}

/// How a process is known to be an agent's, strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Job,
    Spawn,
    Scratch,
    Tree,
    /// `AGENT_FLEET_AGENT` alone: reported, never stopped.
    Identity,
}

impl Origin {
    fn says(self) -> &'static str {
        match self {
            Origin::Job => "its run --detach mark",
            Origin::Spawn => "its spawn environment",
            Origin::Scratch => "its cwd in the agent's scratch",
            Origin::Tree => "its cwd in the agent's worktree",
            Origin::Identity => "AGENT_FLEET_AGENT alone",
        }
    }
}

/// What the rule reads beside the process table.
pub struct Fleet<'a> {
    /// `agent:<host>/<session>/`: another host's or instance's agent is not judged here.
    pub prefix: String,
    /// The agents up, returning or being spawned.
    pub live: HashSet<String>,
    /// Worktrees a spawn made, with its agent, kept past the spawn record (`remember_trees`).
    pub trees: &'a [(String, String)],
    /// Where every agent's scratch lives (`tmpdir::cache_base`).
    pub scratch: Option<PathBuf>,
}

impl Fleet<'_> {
    pub fn of<'a>(
        s: &crate::state::State,
        host: &str,
        session: &str,
        trees: &'a [(String, String)],
    ) -> Fleet<'a> {
        // One whose program left its pane may return: not gone yet.
        let mut live: HashSet<String> = s.agents.keys().cloned().collect();
        live.extend(
            s.spawns
                .values()
                .filter(|sp| sp.result().is_none())
                .map(|sp| sp.request.agent.clone()),
        );
        live.extend(
            s.agents
                .not_up_ids()
                .filter(|a| s.agents.returning(a))
                .cloned(),
        );
        Fleet {
            prefix: format!("agent:{host}/{session}/"),
            live,
            trees,
            scratch: crate::tmpdir::cache_base(),
        }
    }

    /// The agent whose scratch holds `path`.
    fn scratch_of(&self, path: &str) -> Option<String> {
        let base = self.scratch.as_ref()?.to_str()?;
        let mut parts = path.strip_prefix(base)?.strip_prefix('/')?.split('/');
        let (session, name) = (parts.next()?, parts.next()?);
        let host = self.prefix.strip_prefix("agent:")?.split('/').next()?;
        Some(format!("agent:{host}/{session}/{name}"))
    }

    /// The gone agent that started `p`, and how that is known. `None` when nothing names one,
    /// or anything names a live one.
    fn gone_owner(&self, p: &Proc, env: Option<FleetEnv>) -> Option<(String, Origin)> {
        let env = env.unwrap_or_default();
        let cwd = p.cwd.as_deref();
        let spawned = env.agent.clone().filter(|a| {
            env.tmpdir
                .as_deref()
                .and_then(|t| self.scratch_of(t))
                .as_ref()
                == Some(a)
        });
        let tree = cwd.and_then(|c| {
            self.trees
                .iter()
                .filter(|(t, _)| inside(c, t))
                .max_by_key(|(t, _)| t.len())
                .map(|(_, a)| a.clone())
        });
        let named: Vec<(String, Origin)> = [
            (env.job, Origin::Job),
            (spawned, Origin::Spawn),
            (cwd.and_then(|c| self.scratch_of(c)), Origin::Scratch),
            (tree, Origin::Tree),
            (env.agent, Origin::Identity),
        ]
        .into_iter()
        .filter_map(|(a, o)| Some((a?, o)))
        .collect();
        if named.iter().any(|(a, _)| self.live.contains(a)) {
            return None;
        }
        named.into_iter().find(|(a, _)| a.starts_with(&self.prefix))
    }
}

/// A leftover before its open files are read.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub pid: u32,
    agent: String,
    origin: Origin,
}

/// The reparented processes, `UNHELD_MIN` old, that a gone agent started.
pub fn candidates(
    procs: &Procs,
    fleet: &Fleet<'_>,
    env: &dyn Fn(u32) -> Option<FleetEnv>,
    exclude: &HashSet<u32>,
    now: DateTime<Utc>,
) -> Vec<Candidate> {
    let guarded = nosignal_pids(procs);
    let mut out: Vec<Candidate> = procs
        .0
        .iter()
        .filter(|&(&pid, p)| {
            !p.zombie
                && p.service.is_none()
                && !exclude.contains(&pid)
                && !guarded.contains(&pid)
                && !procs.under_any(pid, &guarded)
                && reparented(procs, pid)
                && p.started.is_some_and(|t| now - t >= UNHELD_MIN)
        })
        .filter_map(|(&pid, p)| {
            let (agent, origin) = fleet.gone_owner(p, env(pid))?;
            Some(Candidate { pid, agent, origin })
        })
        .collect();
    out.sort_by_key(|c| c.pid);
    out
}

/// A deleted file a process keeps open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Deleted {
    /// The path it had, when the platform still reports one.
    pub path: String,
    pub size: u64,
    pub writes: bool,
}

/// `size` cut to its leading digit, so a growing file is not a new notice every scan.
fn rough(size: u64) -> u64 {
    let unit = 10u64.pow(size.checked_ilog10().unwrap_or(0));
    size / unit * unit
}

fn rough_cpu(p: &Proc, now: DateTime<Utc>) -> &'static str {
    let age = p.started.map_or(0, |t| (now - t).num_milliseconds().max(1));
    match p.cpu_ms.saturating_mul(100) / age.max(1) as u64 {
        0 => "under 1%",
        1..10 => "1-10%",
        10..50 => "10-50%",
        _ => "over 50%",
    }
}

/// The `why` of every candidate. The fleet may stop one ([`LEFT`]) when more than
/// `AGENT_FLEET_AGENT` says it was an agent's and what it stands in or writes to is gone;
/// any other is reported ([`LEFT_REPORT`]). `exists` answers `None` when it cannot tell.
pub fn judge(
    procs: &Procs,
    found: &[Candidate],
    deleted: &HashMap<u32, Vec<Deleted>>,
    exists: &dyn Fn(&Path) -> Option<bool>,
    now: DateTime<Utc>,
) -> HashMap<u32, String> {
    let gone = |p: &Path| p.is_absolute() && exists(p) == Some(false);
    found
        .iter()
        .filter_map(|c| {
            let p = procs.0.get(&c.pid)?;
            let files = deleted.get(&c.pid).map(Vec::as_slice).unwrap_or_default();
            let cwd_gone = p.cwd.as_deref().is_some_and(|d| gone(Path::new(d)));
            let writes = files.iter().any(|f| f.writes);
            let folder_gone = files
                .iter()
                .any(|f| f.writes && Path::new(&f.path).parent().is_some_and(gone));
            let mut rules = Vec::new();
            if cwd_gone {
                rules.push("its cwd is gone");
            }
            if folder_gone {
                rules.push("it writes to a deleted file in a removed folder");
            } else if writes {
                rules.push("it writes to a deleted file");
            }
            let mut what = format!(
                "agent {} gone, known by {}",
                crate::spawn::short(&c.agent),
                c.origin.says()
            );
            for r in rules {
                what += "; ";
                what += r;
            }
            what += &format!("; {}, CPU {}", p.name, rough_cpu(p, now));
            let held: u64 = files.iter().map(|f| f.size).sum();
            if held > 0 {
                what += &format!(", holds {} of deleted files", bytes(rough(held)));
            }
            let why = if c.origin == Origin::Identity {
                format!(
                    "{LEFT_REPORT}{what}; the fleet will not stop it: anyone may export that \
                     variable"
                )
            } else if cwd_gone || folder_gone {
                format!("{LEFT}{what}")
            } else {
                format!("{LEFT_REPORT}{what}; the fleet will not stop it: its folders still exist")
            };
            Some((c.pid, why))
        })
        .collect()
}

/// Adds what [`judge`] found to the scan's proofs. A stoppable one replaces another rule's
/// shorter proof of the same pid. A report-only one never takes a stoppable proof away, and a
/// lock's proof keeps its own words: either stays, with who started it, the CPU and the held
/// disk added.
pub fn merge(proved: &mut HashMap<u32, String>, found: HashMap<u32, String>) {
    for (pid, why) in found {
        let Some(old) = proved.get_mut(&pid) else {
            proved.insert(pid, why);
            continue;
        };
        let lock = old.ends_with("lock owner dead");
        if !report_only(old) && (report_only(&why) || lock) {
            let what = why.strip_prefix(LEFT_REPORT).or(why.strip_prefix(LEFT));
            let what = what.unwrap_or(&why);
            let what = what.split("; the fleet will not stop it").next();
            old.push_str("; ");
            old.push_str(what.unwrap_or_default());
        } else if !report_only(&why) {
            *old = why;
        }
    }
}

/// Adds the spawn-made worktrees in `seen` to the data dir's `fleet-trees.json` and returns
/// them all: a tree's agent stays known after its spawn record is pruned and the tree removed.
pub fn remember_trees(data_dir: &Path, seen: &[(String, String)]) -> Vec<(String, String)> {
    const MAX: usize = 1000;
    let file = data_dir.join("fleet-trees.json");
    let mut all: Vec<(String, String)> = std::fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let before = all.clone();
    for (tree, agent) in seen {
        if !all.iter().any(|(t, a)| t == tree && a == agent) {
            all.retain(|(t, _)| t != tree);
            all.push((tree.clone(), agent.clone()));
        }
    }
    all.drain(..all.len().saturating_sub(MAX));
    if all != before
        && let Err(e) = serde_json::to_vec(&all)
            .map_err(std::io::Error::other)
            .and_then(|b| std::fs::write(&file, b))
    {
        eprintln!("agent-fleet host: {} not written: {e}", file.display());
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    const GONE: &str = "agent:h/s/h-1";
    const PROOF: &str = "/scratch/s/h-1/proof";

    /// The #1371 process: an `idevicesyslog` with no parent, 60 h old, its cwd a proof folder.
    fn syslog(now: DateTime<Utc>) -> Procs {
        Procs(HashMap::from([(
            500,
            Proc {
                ppid: 1,
                pgid: Some(500),
                name: "idevicesyslog".into(),
                cwd: Some(PROOF.into()),
                started: Some(now - chrono::Duration::hours(60)),
                ..Proc::default()
            },
        )]))
    }

    fn spawn_env(_: u32) -> Option<FleetEnv> {
        Some(fleet_env_of(
            b"AGENT_FLEET_AGENT=agent:h/s/h-1\0TMPDIR=/scratch/s/h-1/\0",
        ))
    }

    fn fleet<'a>(s: &crate::state::State, trees: &'a [(String, String)]) -> Fleet<'a> {
        Fleet {
            scratch: Some("/scratch".into()),
            ..Fleet::of(s, "h", "s", trees)
        }
    }

    fn held() -> HashMap<u32, Vec<Deleted>> {
        HashMap::from([(
            500,
            vec![Deleted {
                path: format!("{PROOF}/syslog.txt"),
                size: 3_200_000_000,
                writes: true,
            }],
        )])
    }

    fn removed(_: &Path) -> Option<bool> {
        Some(false)
    }

    fn scan(env: &dyn Fn(u32) -> Option<FleetEnv>, now: DateTime<Utc>) -> HashMap<u32, String> {
        let s = crate::state::State::default();
        let procs = syslog(now);
        let found = candidates(&procs, &fleet(&s, &[]), env, &HashSet::new(), now);
        judge(&procs, &found, &held(), &removed, now)
    }

    #[test]
    fn a_gone_agents_leftover_is_reported_with_its_held_disk_and_kill_line() {
        let now = Utc::now();
        let why = scan(&spawn_env, now).remove(&500).unwrap();
        assert!(why.starts_with(LEFT), "{why}");
        for part in [
            "agent h-1 gone",
            "idevicesyslog",
            "its cwd is gone",
            "deleted file in a removed folder",
            "holds 3.0 GB",
        ] {
            assert!(why.contains(part), "{part}: {why}");
        }
        let mut s = crate::state::State::default();
        s.insert_test_orphan(crate::state::Orphan {
            host: "h".into(),
            pid: 500,
            cwd: Some(PROOF.into()),
            why,
            since: now,
            started: now - chrono::Duration::hours(60),
        });
        let found = crate::doctor::findings(&s, now);
        let line = found.iter().find(|f| f.subject == "h:500").unwrap();
        assert!(line.detail.contains("holds 3.0 GB"), "{}", line.detail);
        assert!(
            line.detail.ends_with("kill: agent-fleet kill 500"),
            "{}",
            line.detail
        );
        assert!(crate::doctor::killable(&s, now, "h").contains_key(&500));
    }

    #[test]
    fn a_persons_own_process_of_the_same_shape_is_not_flagged() {
        let now = Utc::now();
        let s = crate::state::State::default();
        // The same shape, in a removed folder of their own.
        let mut procs = syslog(now);
        procs.0.get_mut(&500).unwrap().cwd = Some("/home/proof".into());
        let found = |env: &dyn Fn(u32) -> Option<FleetEnv>| {
            candidates(&procs, &fleet(&s, &[]), env, &HashSet::new(), now)
        };
        assert!(found(&|_| Some(FleetEnv::default())).is_empty());
        // Another instance's agent is that instance's to judge.
        let other = |_: u32| Some(fleet_env_of(b"AGENT_FLEET_JOB=agent:h/t/h-1\0"));
        assert!(found(&other).is_empty());
    }

    #[test]
    fn a_live_agents_leftover_is_no_candidate() {
        use crate::event::{Actor, ActorKind, AgentDown, AgentState, AgentUp, Envelope, Known};
        let now = Utc::now();
        let apply = |s: &mut crate::state::State, body: Known| {
            let actor = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            s.apply(&Envelope::new(actor, "p", body).into_event());
        };
        let found = |s: &crate::state::State| {
            candidates(
                &syslog(now),
                &fleet(s, &[]),
                &spawn_env,
                &HashSet::new(),
                now,
            )
        };
        let up = Known::AgentUp(AgentUp {
            agent: GONE.into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: None,
        });
        let down = |reason: Option<&str>| {
            Known::AgentDown(AgentDown {
                agent: GONE.into(),
                reason: reason.map(str::to_string),
                session: None,
            })
        };

        let mut s = crate::state::State::default();
        assert_eq!(found(&s).len(), 1, "no such agent: gone");
        apply(&mut s, up.clone());
        assert!(found(&s).is_empty(), "up");
        apply(&mut s, down(Some("agent left the pane")));
        assert!(s.agents.returning(GONE));
        assert!(found(&s).is_empty(), "returning");

        let mut s = crate::state::State::default();
        apply(&mut s, up);
        apply(&mut s, down(None));
        assert_eq!(found(&s).len(), 1, "down for good");

        let mut s = crate::state::State::default();
        let request = serde_json::from_value(serde_json::json!({
            "name": "h-1", "agent": GONE, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "", "why": "",
        }))
        .unwrap();
        apply(&mut s, Known::SpawnRequested(request));
        assert_eq!(s.spawns.len(), 1);
        assert!(found(&s).is_empty(), "being spawned");
    }

    #[test]
    fn a_kept_leftover_is_not_flagged() {
        let now = Utc::now();
        let started = now - chrono::Duration::hours(60);
        let mut s = crate::state::State::default();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 500,
            agent: GONE.into(),
            by: GONE.into(),
            why: "device log".into(),
            until: Some(now + chrono::Duration::hours(1)),
            started,
            cwd: Some(PROOF.into()),
            since: started,
        });
        let mut proved = HashMap::new();
        merge(&mut proved, scan(&spawn_env, now));
        crate::scan::finalize_orphan_proofs(&s, &syslog(now), "h", &mut proved, now);
        assert!(proved.is_empty(), "{proved:?}");
    }

    #[test]
    fn the_variable_alone_is_reported_and_never_stopped() {
        let now = Utc::now();
        let bare = |_: u32| Some(fleet_env_of(b"AGENT_FLEET_AGENT=agent:h/s/h-1\0"));
        let s = crate::state::State::default();
        let mut procs = syslog(now);
        procs.0.get_mut(&500).unwrap().cwd = Some("/gone".into());
        let found = candidates(&procs, &fleet(&s, &[]), &bare, &HashSet::new(), now);
        let why = judge(&procs, &found, &held(), &removed, now)
            .remove(&500)
            .unwrap();
        assert!(report_only(&why), "{why}");
        // It never takes a stoppable proof away, and still says whose it is and what it holds.
        let mut proved = HashMap::from([(500, "group leader dead".to_string())]);
        merge(&mut proved, HashMap::from([(500, why)]));
        let why = &proved[&500];
        assert!(!report_only(why), "{why}");
        for part in [
            "group leader dead; agent h-1 gone",
            "idevicesyslog",
            "holds 3.0 GB",
        ] {
            assert!(why.contains(part), "{part}: {why}");
        }
        assert!(!why.contains("will not stop"), "{why}");
    }

    #[test]
    fn a_remembered_worktree_names_its_agent_without_an_environment() {
        let dir = tempfile::tempdir().unwrap();
        let seen = [("/wt/a".to_string(), GONE.to_string())];
        remember_trees(dir.path(), &seen);
        let trees = remember_trees(dir.path(), &[]);
        assert_eq!(trees, seen);
        let now = Utc::now();
        let s = crate::state::State::default();
        let mut procs = syslog(now);
        procs.0.get_mut(&500).unwrap().cwd = Some("/wt/a/sub".into());
        let found = candidates(&procs, &fleet(&s, &trees), &|_| None, &HashSet::new(), now);
        let why = judge(&procs, &found, &HashMap::new(), &removed, now)
            .remove(&500)
            .unwrap();
        assert!(why.starts_with(LEFT), "{why}");
    }
}
