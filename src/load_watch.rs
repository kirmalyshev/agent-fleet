//! #2367: the HIGH LOAD warning. While a heavy job runs, a machine that stays overloaded for a
//! minute, with memory short or far overloaded, is told to the job's owner and the root
//! coordinator, once per job, with the job's processes. Nothing is stopped.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};

use crate::heavy::{Job, Measure, Rule};
use crate::host::Host;
use crate::scan::Procs;
use crate::state::State;

/// The 1-minute load per core over which the machine is overloaded, when memory is short too.
const LOAD_PER_CORE: f64 = 3.0;
/// The load per core that warns by itself, whatever the memory.
const LOAD_ALONE_PER_CORE: f64 = 8.0;
/// How long it must hold.
const HELD: Duration = Duration::seconds(60);
/// The most processes of a job's tree a warning names.
const NAMED: usize = 20;

/// Which way the machine is over.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Way {
    MemoryShort,
    LoadAlone,
}

impl Way {
    fn said(self) -> String {
        match self {
            Way::MemoryShort => format!(
                "load over {LOAD_PER_CORE} a core and memory short by the queue's own floor"
            ),
            Way::LoadAlone => format!("load over {LOAD_ALONE_PER_CORE} a core"),
        }
    }
}

/// Memory is short by the queue's own rule (`Measure::under_floor`): no number of its own.
pub(crate) fn over(m: &Measure, rule: &Rule) -> Option<Way> {
    // `measure` says `MAX` where the cores are not known.
    if m.load_per_core >= f64::MAX {
        return None;
    }
    if m.load_per_core > LOAD_PER_CORE && m.under_floor(rule) {
        return Some(Way::MemoryShort);
    }
    (m.load_per_core > LOAD_ALONE_PER_CORE).then_some(Way::LoadAlone)
}

/// Since when the machine has been over, and who was told of which job.
#[derive(Debug, Default)]
pub(crate) struct Watch {
    since: Option<DateTime<Utc>>,
    told: HashSet<(u32, i64, String)>,
}

impl Watch {
    /// One look at `now`: the jobs a warning is due for. Who has had it is [`Watch::untold`].
    pub(crate) fn look<'a>(
        &mut self,
        over: bool,
        jobs: &'a [Job],
        now: DateTime<Utc>,
    ) -> &'a [Job] {
        self.told.retain(|(pid, admitted, _)| {
            jobs.iter()
                .any(|j| (j.pid, j.admitted) == (*pid, *admitted))
        });
        if !over || jobs.is_empty() {
            self.since = None;
            return &[];
        }
        match now - *self.since.get_or_insert(now) < HELD {
            true => &[],
            false => jobs,
        }
    }

    /// Of `to`, those not yet told of `job`: one whose tell failed is tried again, alone.
    pub(crate) fn untold(&self, job: &Job, to: Vec<String>) -> Vec<String> {
        to.into_iter()
            .filter(|to| !self.told.contains(&(job.pid, job.admitted, to.clone())))
            .collect()
    }

    pub(crate) fn told(&mut self, job: &Job, to: String) {
        self.told.insert((job.pid, job.admitted, to));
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
    // The machine is measured only while a heavy job runs, and by the queue's own rule.
    let measured = (!jobs.is_empty())
        .then(|| {
            let config = crate::fleet_config::machine_dir(crate::client::DEFAULT_INSTANCE)?;
            let rule = crate::fleet_config::heavy_config(&config).ok()??;
            let m = crate::heavy::measure();
            over(&m, &rule).map(|way| (way, m))
        })
        .flatten();
    let due = watch.look(measured.is_some(), &jobs, Utc::now());
    let Some((way, m)) = measured.filter(|_| !due.is_empty()) else {
        return;
    };
    let homes: Vec<(String, String)> = state
        .assigned_worktrees(&host.cfg.host)
        .into_iter()
        .filter_map(|(a, t)| Some((a, crate::scan::real(&t?))))
        .collect();
    let mut procs = None;
    for job in due {
        let owner = job.cwd.as_deref().and_then(|c| {
            let real = crate::scan::real(c);
            owner(&real, &homes).map(str::to_string)
        });
        let mut to = vec![crate::event::COORDINATOR.to_string()];
        to.extend(
            owner
                .clone()
                .filter(|a| state.coordinator() != Some(a.as_str())),
        );
        let to = watch.untold(job, to);
        if to.is_empty() {
            continue;
        }
        let procs = procs.get_or_insert_with(Procs::read);
        let text = format!(
            "HIGH LOAD on {}: for a minute while this heavy job runs, {}. Measured: load {:.1} a \
             core, {} memory available, swap {}. The job: `{}` (pid {}, in {}, of {}). Its \
             processes: {}. Nothing was stopped.",
            host.cfg.host,
            way.said(),
            m.load_per_core,
            m.memory_free.map_or("unknown".into(), gb),
            match m.swap_total {
                0 => "none".to_string(),
                total => format!("{} of {} in use", gb(m.swap_used), gb(total)),
            },
            job.scope.as_deref().unwrap_or("?"),
            job.pid,
            job.cwd.as_deref().unwrap_or("?"),
            owner.as_deref().unwrap_or("no agent the fleet knows"),
            tree(procs, job.pid),
        );
        let reference = format!("heavy:{}", job.pid);
        for to in to {
            let kind = crate::event::TellKind::HighLoad.wire();
            if host
                .tell_ref(to.clone(), kind, &reference, text.clone())
                .await
            {
                watch.told(job, to);
            }
        }
    }
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / f64::from(1 << 30))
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

    const GB: u64 = 1 << 30;
    const RULE: Rule = Rule {
        max_load_per_core: 2.0,
        min_memory_free: 8 * GB,
    };

    fn machine(load_per_core: f64, free: u64, swap_used: u64) -> Measure {
        Measure {
            load_per_core,
            memory_free: Some(free),
            memory_total: 64 * GB,
            swap_used,
            swap_total: 8 * GB,
            swap_counts: true,
            pressed: false,
        }
    }

    #[test]
    fn high_load_needs_memory_short_unless_it_is_very_high() {
        let of = |m: Measure| over(&m, &RULE);
        assert_eq!(of(machine(3.1, 4 * GB, 0)), Some(Way::MemoryShort));
        // Full swap with much memory available is no shortage.
        assert_eq!(of(machine(3.1, 42 * GB, 8 * GB)), None);
        // Full swap with little available is, by the queue's rule.
        assert_eq!(of(machine(3.1, 12 * GB, 8 * GB)), Some(Way::MemoryShort));
        // The system's own word of pressure.
        let pressed = Measure {
            pressed: true,
            ..machine(3.1, 42 * GB, 0)
        };
        assert_eq!(of(pressed), Some(Way::MemoryShort));
        // Load alone, or memory alone, is silent.
        assert_eq!(of(machine(8.0, 42 * GB, 0)), None);
        assert_eq!(of(machine(3.0, GB, 8 * GB)), None);
        // Far over, whatever the memory; unknown cores are no load.
        assert_eq!(of(machine(8.1, 42 * GB, 0)), Some(Way::LoadAlone));
        assert_eq!(of(machine(f64::MAX, GB, 0)), None);
    }

    #[test]
    fn a_job_is_told_once_after_a_minute_over() {
        let jobs = [job(7)];
        let mut w = Watch::default();
        let to = || vec!["coordinator".to_string(), "owner".to_string()];
        assert!(w.look(true, &jobs, at(0)).is_empty());
        assert!(w.look(true, &jobs, at(59)).is_empty());
        assert_eq!(w.look(true, &jobs, at(60)), jobs);
        assert_eq!(w.untold(&jobs[0], to()), to());
        // The owner's tell failed: it alone is tried again.
        w.told(&jobs[0], "coordinator".into());
        assert_eq!(w.untold(&jobs[0], to()), ["owner"]);
        w.told(&jobs[0], "owner".into());
        // A calm look between does not make the same job news again.
        w.look(false, &jobs, at(70));
        w.look(true, &jobs, at(75));
        assert_eq!(w.look(true, &jobs, at(200)), jobs);
        assert!(w.untold(&jobs[0], to()).is_empty());
        // The next job is its own.
        let next = [job(8)];
        assert_eq!(w.look(true, &next, at(205)), next);
        assert_eq!(w.untold(&next[0], to()), to());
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
