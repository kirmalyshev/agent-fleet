//! #2367: the HIGH LOAD warning. While a heavy job runs, a machine that stays overloaded for a
//! minute, with memory short or far overloaded, is told to the job's owner, once per job, with
//! the job's processes. Nothing is stopped. The machine itself is `machine_watch`'s.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};

use crate::heavy::{Job, Measure, Rule};
use crate::host::Host;
use crate::scan::Procs;

/// The 1-minute load per core over which the machine is overloaded, when memory is short too.
pub(crate) const LOAD_PER_CORE: f64 = 3.0;
/// The load per core that warns by itself, whatever the memory.
const LOAD_ALONE_PER_CORE: f64 = 8.0;
/// How long it must hold.
const HELD: Duration = Duration::seconds(60);
/// The most processes of a job's tree a warning names.
const NAMED: usize = 20;
/// The time between two looks. A look that takes long delays only the next.
const LOOK: std::time::Duration = std::time::Duration::from_secs(5);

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

/// Since when the machine has been over, and what was told of each job.
#[derive(Debug, Default)]
pub(crate) struct Watch {
    since: Option<DateTime<Utc>>,
    jobs: HashMap<(u32, i64), Told>,
}

/// What became of a job's warning; a job that is not there was not told of yet.
#[derive(Debug)]
enum Told {
    /// A tell failed: `had` got theirs, the others are tried again from `again` on. What fails
    /// is mostly a refusal (an unreachable hub spools), which does not get better in seconds.
    Partly {
        had: HashSet<String>,
        again: DateTime<Utc>,
    },
    All,
}

fn key(job: &Job) -> (u32, i64) {
    (job.pid, job.admitted)
}

impl Watch {
    /// One look at `now`: the jobs somebody is to be told of. Who is [`Watch::untold`].
    pub(crate) fn look<'a>(
        &mut self,
        over: bool,
        jobs: &'a [Job],
        now: DateTime<Utc>,
    ) -> Vec<&'a Job> {
        self.jobs.retain(|k, _| jobs.iter().any(|j| key(j) == *k));
        if !over || jobs.is_empty() {
            self.since = None;
            return Vec::new();
        }
        if now - *self.since.get_or_insert(now) < HELD {
            return Vec::new();
        }
        jobs.iter()
            .filter(|j| match self.jobs.get(&key(j)) {
                None => true,
                Some(Told::Partly { again, .. }) => now >= *again,
                Some(Told::All) => false,
            })
            .collect()
    }

    /// Of `to`, those not yet told of `job`.
    pub(crate) fn untold(&self, job: &Job, to: Vec<String>) -> Vec<String> {
        match self.jobs.get(&key(job)) {
            None => to,
            Some(Told::Partly { had, .. }) => to.into_iter().filter(|t| !had.contains(t)).collect(),
            Some(Told::All) => Vec::new(),
        }
    }

    /// The tells of one look at `job`: who `got` it, and whether any `failed`.
    pub(crate) fn settle(&mut self, job: &Job, got: Vec<String>, failed: bool, now: DateTime<Utc>) {
        let mut had = match self.jobs.remove(&key(job)) {
            None => HashSet::new(),
            Some(Told::Partly { had, .. }) => had,
            // Told stays told.
            Some(Told::All) => return drop(self.jobs.insert(key(job), Told::All)),
        };
        had.extend(got);
        let told = match failed {
            true => Told::Partly {
                had,
                again: now + HELD,
            },
            false => Told::All,
        };
        self.jobs.insert(key(job), told);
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

/// The job's command line without the arguments.
pub(crate) fn command(job: &Job) -> String {
    let scope = job.scope.as_deref().map(crate::short_cmd::ShortCmd::of);
    format!("`{}`", scope.as_ref().map_or("?", |s| s.as_str()))
}

/// The job as the message names it, which goes into the log: its command line without the
/// arguments, and its folder only outside `home` (#2663).
fn said(job: &Job, owner: Option<&str>, home: Option<&Path>) -> String {
    let folder = (job.cwd.as_deref())
        .filter(|c| !home.is_some_and(|h| Path::new(c).starts_with(h)))
        .map(|c| format!("in {c}, "))
        .unwrap_or_default();
    format!(
        "{} (pid {}, {folder}of {})",
        command(job),
        job.pid,
        owner.unwrap_or("no agent the fleet knows")
    )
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

/// Who hears of a job: its owner. The coordinator hears of the machine itself
/// (`machine_watch`), and of a job only where it is nobody's or its own.
fn receivers(owner: Option<&str>, coordinator: Option<&str>) -> Vec<String> {
    vec![match owner {
        Some(a) if coordinator != Some(a) => a.to_string(),
        _ => crate::event::COORDINATOR.to_string(),
    }]
}

/// The host's loop of this watch, its own: a look runs when the machine is overloaded, and must
/// hold neither the spawns and merges nor the watchdog.
pub(crate) async fn watch_loop(host: Arc<Host>) {
    let Some(root) = host.cfg.heavy_root.clone() else {
        return std::future::pending().await;
    };
    let mut watch = Watch::default();
    let mut every = tokio::time::interval(LOOK);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        serve(&host, &root, &mut watch).await;
    }
}

/// The running jobs, and the machine when it is over: read from files, processes and, on macOS,
/// another program. Blocks.
fn measure(root: &Path) -> (Vec<Job>, Option<(Way, Measure)>) {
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
    (jobs, measured)
}

async fn serve(host: &Arc<Host>, root: &Path, watch: &mut Watch) {
    let at = root.to_path_buf();
    let Ok((jobs, measured)) = tokio::task::spawn_blocking(move || measure(&at)).await else {
        return;
    };
    let now = Utc::now();
    let due = watch.look(measured.is_some(), &jobs, now);
    let Some((way, m)) = measured.filter(|_| !due.is_empty()) else {
        return;
    };
    let Ok(view) = host.view() else {
        return;
    };
    // Only now that somebody is to be told: whose tree is whose, and every process.
    let host_name = host.cfg.host.clone();
    let seen = view.clone();
    let looked = tokio::task::spawn_blocking(move || {
        let homes: Vec<(String, String)> = seen
            .state
            .assigned_worktrees(&host_name)
            .into_iter()
            .filter_map(|(a, t)| Some((a, crate::scan::real(&t?))))
            .collect();
        (homes, Procs::read())
    });
    let Ok((homes, procs)) = looked.await else {
        return;
    };
    for job in due {
        let owner = job.cwd.as_deref().and_then(|c| {
            let real = crate::scan::real(c);
            owner(&real, &homes).map(str::to_string)
        });
        let to = receivers(owner.as_deref(), view.state.coordinator());
        let to = watch.untold(job, to);
        let text = format!(
            "HIGH LOAD on {}: for a minute while this heavy job runs, {}. Measured: load {:.1} a \
             core, {} memory available, swap {}. The job: {}. Its \
             processes: {}. Nothing was stopped.",
            host.cfg.host,
            way.said(),
            m.load_per_core,
            m.memory_free.map_or("unknown".into(), gb),
            match m.swap_total {
                0 => "none".to_string(),
                total => format!("{} of {} in use", gb(m.swap_used), gb(total)),
            },
            said(job, owner.as_deref(), crate::tmpdir::home().as_deref()),
            tree(&procs, job.pid),
        );
        let reference = format!("heavy:{}", job.pid);
        let (mut got, mut failed) = (Vec::new(), false);
        for to in to {
            let kind = crate::event::TellKind::HighLoad.wire();
            match host
                .tell_ref(to.clone(), kind, &reference, text.clone())
                .await
            {
                true => got.push(to),
                false => failed = true,
            }
        }
        watch.settle(job, got, failed, now);
    }
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / f64::from(1 << 30))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2663: the message is logged, so it carries no argument and no folder under a home.
    #[test]
    fn the_job_is_named_without_its_arguments_or_a_home_folder() {
        let mut job = Job {
            pid: 5,
            admitted: 0,
            scope: Some("cargo test --token=s3cret".into()),
            cwd: Some("/home/u/repo".into()),
        };
        let home = Some(Path::new("/home/u"));
        assert_eq!(
            said(&job, Some("agent:h/s/a"), home),
            "`cargo test` (pid 5, of agent:h/s/a)"
        );
        job.cwd = Some("/srv/repo".into());
        assert_eq!(
            said(&job, None, home),
            "`cargo test` (pid 5, in /srv/repo, of no agent the fleet knows)"
        );
    }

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
        update_last: false,
        max_load_per_core: 2.0,
        min_memory_free: 8 * GB,
        min_battery: 30,
    };

    fn machine(load_per_core: f64, free: u64, swap_used: u64) -> Measure {
        Measure {
            cores: 16,
            load_per_core,
            memory_free: Some(free),
            memory_total: 64 * GB,
            swap_used,
            swap_total: 8 * GB,
            swap_counts: true,
            pressed: false,
            on_battery: None,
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
            on_battery: None,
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
        assert_eq!(w.look(true, &jobs, at(60)), [&jobs[0]]);
        assert_eq!(w.untold(&jobs[0], to()), to());
        w.settle(&jobs[0], to(), false, at(60));
        // A calm look between does not make the same job news again.
        w.look(false, &jobs, at(70));
        w.look(true, &jobs, at(75));
        assert!(w.look(true, &jobs, at(200)).is_empty());
        // The next job is its own.
        let next = [job(8)];
        assert_eq!(w.look(true, &next, at(205)), [&next[0]]);
        assert_eq!(w.untold(&next[0], to()), to());
    }

    #[test]
    fn a_failed_tell_waits_a_minute_and_goes_to_that_one_alone() {
        let jobs = [job(7)];
        let mut w = Watch::default();
        let to = || vec!["coordinator".to_string(), "owner".to_string()];
        w.look(true, &jobs, at(0));
        assert_eq!(w.look(true, &jobs, at(60)), [&jobs[0]]);
        w.settle(&jobs[0], vec!["coordinator".into()], true, at(60));
        assert!(w.look(true, &jobs, at(65)).is_empty());
        assert!(w.look(true, &jobs, at(119)).is_empty());
        assert_eq!(w.look(true, &jobs, at(120)), [&jobs[0]]);
        assert_eq!(w.untold(&jobs[0], to()), ["owner"]);
        // Refused again: another minute.
        w.settle(&jobs[0], Vec::new(), true, at(120));
        assert!(w.look(true, &jobs, at(179)).is_empty());
        assert_eq!(w.untold(&jobs[0], to()), ["owner"]);
        w.settle(&jobs[0], vec!["owner".into()], false, at(180));
        assert!(w.look(true, &jobs, at(400)).is_empty());
        assert!(w.untold(&jobs[0], to()).is_empty());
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
    fn a_job_is_told_to_its_owner_and_to_the_coordinator_only_where_there_is_none() {
        assert_eq!(receivers(Some("a"), Some("root")), ["a"]);
        assert_eq!(receivers(Some("a"), None), ["a"]);
        assert_eq!(receivers(Some("root"), Some("root")), ["coordinator"]);
        assert_eq!(receivers(None, Some("root")), ["coordinator"]);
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
