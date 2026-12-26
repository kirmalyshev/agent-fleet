//! #2367: the HIGH LOAD warning. While a heavy job runs, a machine that stays overloaded and deep
//! in swap for a minute is told to the job's owner and the root coordinator, once per job, with
//! the job's processes. Nothing is stopped.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};

use crate::heavy::Job;
use crate::host::Host;
use crate::scan::Procs;
use crate::state::State;

/// The 1-minute load per core over which the machine is overloaded.
const LOAD_PER_CORE: f64 = 3.0;
/// The swap in use over which it is also short of memory.
const SWAP: u64 = 10 << 30;
/// How long both must hold.
const HELD: Duration = Duration::seconds(60);
/// The most processes of a job's tree a warning names.
const NAMED: usize = 20;

pub(crate) fn over(load1: f64, cores: u32, swap_used: u64) -> bool {
    cores > 0 && load1 > LOAD_PER_CORE * f64::from(cores) && swap_used > SWAP
}

/// Since when the machine has been over, and the jobs already told of.
#[derive(Debug, Default)]
pub(crate) struct Watch {
    since: Option<DateTime<Utc>>,
    told: HashSet<(u32, i64)>,
}

impl Watch {
    /// One look at `now`: the jobs to tell of. A job counts as told only once [`Watch::told`].
    pub(crate) fn look<'a>(
        &mut self,
        over: bool,
        jobs: &'a [Job],
        now: DateTime<Utc>,
    ) -> Vec<&'a Job> {
        self.told
            .retain(|k| jobs.iter().any(|j| (j.pid, j.admitted) == *k));
        if !over || jobs.is_empty() {
            self.since = None;
            return Vec::new();
        }
        if now - *self.since.get_or_insert(now) < HELD {
            return Vec::new();
        }
        jobs.iter()
            .filter(|j| !self.told.contains(&(j.pid, j.admitted)))
            .collect()
    }

    pub(crate) fn told(&mut self, job: &Job) {
        self.told.insert((job.pid, job.admitted));
    }
}

/// The agent whose tree the job was started in: the innermost of `homes` (agent, path).
fn owner<'a>(cwd: &str, homes: &'a [(String, String)]) -> Option<&'a str> {
    homes
        .iter()
        .filter(|(_, path)| crate::scan::inside(cwd, path))
        .max_by_key(|(_, path)| path.len())
        .map(|(agent, _)| agent.as_str())
}

/// The job's processes, the largest first: names only, as an argv may hold a secret.
fn tree(procs: &Procs, root: u32) -> String {
    let mut pids = procs.tree(root);
    let rss = |pid: &u32| procs.0.get(pid).map_or(0, |p| p.rss_kb);
    pids.sort_by_key(|p| (std::cmp::Reverse(rss(p)), *p));
    let mut out: Vec<String> = pids
        .iter()
        .take(NAMED)
        .filter_map(|pid| {
            let p = procs.0.get(pid)?;
            Some(format!(
                "{pid} (parent {}) {} {:.1} GB",
                p.ppid,
                p.name,
                p.rss_kb as f64 / f64::from(1 << 20)
            ))
        })
        .collect();
    if pids.len() > NAMED {
        out.push(format!("and {} more", pids.len() - NAMED));
    }
    out.join("; ")
}

pub(crate) async fn serve(host: &Arc<Host>, state: &State, watch: &mut Watch) {
    let Some(root) = host.cfg.heavy_root.as_deref() else {
        return;
    };
    let jobs = crate::heavy::jobs(root);
    // The machine is measured only while a heavy job runs.
    let machine = (!jobs.is_empty()).then(crate::stats::machine_usage);
    let over = machine
        .as_ref()
        .is_some_and(|m| over(m.load1, m.cores, m.swap_used));
    let due = watch.look(over, &jobs, Utc::now());
    let Some(m) = machine.filter(|_| !due.is_empty()) else {
        return;
    };
    let homes: Vec<(String, String)> = state
        .assigned_worktrees(&host.cfg.host)
        .into_iter()
        .filter_map(|(a, t)| Some((a, crate::scan::real(&t?))))
        .collect();
    let procs = Procs::read();
    let mut told: HashMap<u32, bool> = HashMap::new();
    for job in due {
        let owner = job.cwd.as_deref().and_then(|c| {
            let real = crate::scan::real(c);
            owner(&real, &homes).map(str::to_string)
        });
        let text = format!(
            "HIGH LOAD on {}: load {:.0} on {} cores, swap {:.1} GB, for a minute while this \
             heavy job runs: `{}` (pid {}, in {}, of {}). Its processes: {}. Nothing was stopped.",
            host.cfg.host,
            m.load1,
            m.cores,
            m.swap_used as f64 / f64::from(1 << 30),
            job.scope.as_deref().unwrap_or("?"),
            job.pid,
            job.cwd.as_deref().unwrap_or("?"),
            owner.as_deref().unwrap_or("no agent the fleet knows"),
            tree(&procs, job.pid),
        );
        let reference = format!("heavy:{}", job.pid);
        let mut to = vec![crate::event::COORDINATOR.to_string()];
        to.extend(owner.filter(|a| state.coordinator() != Some(a.as_str())));
        for to in to {
            let sent = host
                .tell_ref(
                    to,
                    crate::event::TellKind::HighLoad.wire(),
                    &reference,
                    text.clone(),
                )
                .await;
            *told.entry(job.pid).or_insert(true) &= sent;
        }
        if told.get(&job.pid) == Some(&true) {
            watch.told(job);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(pid: u32) -> Job {
        Job {
            pid,
            admitted: 0,
            scope: None,
            cwd: None,
        }
    }

    fn at(s: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_000_000 + s, 0).unwrap()
    }

    #[test]
    fn both_thresholds_must_be_passed() {
        let swap = 11 << 30;
        assert!(over(37.0, 12, swap));
        assert!(!over(36.0, 12, swap), "load at three a core");
        assert!(!over(37.0, 12, 10 << 30), "swap at ten GB");
        assert!(!over(37.0, 0, swap), "cores unknown");
    }

    #[test]
    fn a_job_is_told_once_after_a_minute_over() {
        let jobs = [job(7)];
        let mut w = Watch::default();
        assert!(w.look(true, &jobs, at(0)).is_empty());
        assert!(w.look(true, &jobs, at(59)).is_empty());
        let due = w.look(true, &jobs, at(60));
        assert_eq!(due, [&jobs[0]]);
        w.told(due[0]);
        assert!(w.look(true, &jobs, at(65)).is_empty());
        // A calm look between does not make the same job news again.
        w.look(false, &jobs, at(70));
        w.look(true, &jobs, at(75));
        assert!(w.look(true, &jobs, at(200)).is_empty());
        // The next job is its own.
        let next = [job(8)];
        assert_eq!(w.look(true, &next, at(205)), [&next[0]]);
    }

    #[test]
    fn a_dip_or_no_job_starts_the_minute_again() {
        let jobs = [job(7)];
        let mut w = Watch::default();
        w.look(true, &jobs, at(0));
        w.look(false, &jobs, at(50));
        assert!(w.look(true, &jobs, at(70)).is_empty());
        w.look(true, &[], at(100));
        assert!(w.look(true, &jobs, at(140)).is_empty());
    }

    #[test]
    fn the_owner_is_the_innermost_tree() {
        let homes = [
            ("lead".to_string(), "/w".to_string()),
            ("worker".to_string(), "/w/one".to_string()),
        ];
        assert_eq!(owner("/w/one/src", &homes), Some("worker"));
        assert_eq!(owner("/w/two", &homes), Some("lead"));
        assert_eq!(owner("/elsewhere", &homes), None);
    }
}
