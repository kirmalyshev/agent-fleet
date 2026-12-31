//! How long the last start of a host took, and in which part (#3019). The host writes it into its
//! data dir as it goes; `doctor` on the same machine reads it. The running host asks its own
//! `Start` how long it was silent (`update::hold`, #3081).

use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

const FILE: &str = "start-last.json";
/// A start this long is a slow one, and its reason is said.
const SLOW: Duration = Duration::from_secs(60);

/// Seconds from the start to the end of each part; `None` while it is not reached.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Times {
    at: DateTime<Utc>,
    /// Why the whole log was folded; `None` when a saved state was used.
    whole: Option<String>,
    events: u64,
    /// Until the log was open.
    open: f64,
    fold: Option<f64>,
    panes: Option<f64>,
    trees: Option<f64>,
}

static BEGUN: OnceLock<Instant> = OnceLock::new();

/// Called first of all in a host: what is done before its log is open counts too.
pub(crate) fn clock() {
    BEGUN.get_or_init(Instant::now);
}

/// The parts after the fold, each told once.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum First {
    Panes,
    Trees,
}

pub(crate) struct Start {
    begun: Instant,
    /// `None` until the first look at the log.
    times: Mutex<Option<Times>>,
}

impl Default for Start {
    fn default() -> Self {
        Self {
            begun: BEGUN.get().copied().unwrap_or_else(Instant::now),
            times: Mutex::default(),
        }
    }
}

impl Start {
    /// Runs `load` once in the life of a host, at its first look at the log.
    pub(crate) fn begin(&self, load: impl FnOnce() -> Result<()>) {
        let mut times = self.times.lock().unwrap();
        if times.is_some() {
            return;
        }
        let open = self.begun.elapsed();
        let whole = load().err().map(|e| format!("{e:#}"));
        match &whole {
            Some(why) => eprintln!("agent-fleet host: folds the whole log: {why}"),
            None => eprintln!("agent-fleet host: starts from the saved state"),
        }
        *times = Some(Times {
            at: Utc::now() - open,
            open: open.as_secs_f64(),
            whole,
            ..Times::default()
        });
    }

    /// The state at hand is dropped and the whole log folded, for `why`: the start's own reason
    /// too while its first look is not done.
    pub(crate) fn again(&self, why: &str) {
        eprintln!("agent-fleet host: folds the whole log: {why}");
        if let Some(t) = &mut *self.times.lock().unwrap()
            && t.fold.is_none()
        {
            t.whole = Some(why.into());
        }
    }

    /// The first look is done and folded `events`.
    pub(crate) fn folded(&self, data_dir: &Path, events: u64) {
        self.write(data_dir, |t, now| {
            t.events = events;
            t.fold.get_or_insert(now);
        });
    }

    /// Seconds from the process start until this start had folded the log; `None` while it has
    /// not.
    pub(crate) fn fold(&self) -> Option<f64> {
        self.times.lock().unwrap().as_ref()?.fold
    }

    /// The first pass over the panes or the worktrees is done.
    pub(crate) fn first(&self, data_dir: &Path, what: First) {
        let told = |t: &Times| match what {
            First::Panes => t.panes.is_some(),
            First::Trees => t.trees.is_some(),
        };
        if self.times.lock().unwrap().as_ref().is_none_or(told) {
            return;
        }
        self.write(data_dir, |t, now| match what {
            First::Panes => t.panes = Some(now),
            First::Trees => t.trees = Some(now),
        });
    }

    fn write(&self, data_dir: &Path, set: impl FnOnce(&mut Times, f64)) {
        let mut times = self.times.lock().unwrap();
        let t = times.get_or_insert_default();
        set(t, self.begun.elapsed().as_secs_f64());
        if let Some(said) = says(t) {
            eprintln!("agent-fleet host: {said}");
        }
        let wrote = serde_json::to_vec(t)
            .map_err(std::io::Error::from)
            .and_then(|json| crate::files::write_private(data_dir, FILE, &json));
        if let Err(e) = wrote {
            eprintln!("agent-fleet host: how long the start took is not kept: {e}");
        }
    }
}

/// `doctor`'s line, of a slow start only: the host's log has the times of each. `None` also where
/// no host wrote them, or the file cannot be read.
pub(crate) fn slow(data_dir: &Path) -> Option<String> {
    let json = std::fs::read(data_dir.join(FILE)).ok()?;
    let t: Times = serde_json::from_slice(&json).ok()?;
    (t.took() >= SLOW.as_secs_f64()).then(|| says(&t)).flatten()
}

impl Times {
    fn took(&self) -> f64 {
        let ends = [self.fold, self.panes, self.trees];
        ends.into_iter().flatten().fold(0.0, f64::max)
    }
}

fn says(t: &Times) -> Option<String> {
    let fold = t.fold?;
    let took = |s: f64| match s.round() as u64 {
        s @ 0..=119 => format!("{s} s"),
        s => format!("{} min {} s", s / 60, s % 60),
    };
    let after = |s: Option<f64>| s.map(|s| (s - fold).max(0.0));
    let mut parts = Vec::new();
    // Said only where it counts.
    let open = if t.open < 5.0 { 0.0 } else { t.open };
    if open > 0.0 {
        parts.push(format!("{} until the log was open", took(open)));
    }
    parts.push(format!("{} reading the log", took(fold - open)));
    parts.extend(after(t.panes).map(|s| format!("{} to the first look at the panes", took(s))));
    parts.extend(after(t.trees).map(|s| format!("{} to the first look at the worktrees", took(s))));
    let whole = t.took();
    let why = (whole >= SLOW.as_secs_f64())
        .then_some(t.whole.as_deref())
        .flatten()
        .map(|w| format!(". It read all of the log: {w}"))
        .unwrap_or_default();
    Some(format!(
        "the host's last start, {} UTC, took {}: {}{why}",
        t.at.format("%d %b %H:%M"),
        took(whole),
        parts.join(", then ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_is_said_only_of_a_slow_start_and_each_part_by_its_own_time() {
        let mut t = Times {
            at: "2026-01-02T03:04:00Z".parse().unwrap(),
            whole: Some("another build saved the state".into()),
            events: 9,
            open: 0.2,
            fold: Some(2.0),
            panes: Some(3.0),
            trees: Some(15.0),
        };
        assert_eq!(
            says(&t).unwrap(),
            "the host's last start, 02 Jan 03:04 UTC, took 15 s: 2 s reading the log, then 1 s to \
             the first look at the panes, then 13 s to the first look at the worktrees"
        );
        (t.fold, t.panes, t.trees) = (Some(215.0), None, None);
        assert_eq!(
            says(&t).unwrap(),
            "the host's last start, 02 Jan 03:04 UTC, took 3 min 35 s: 3 min 35 s reading the \
             log. It read all of the log: another build saved the state"
        );
        t.open = 85.0;
        assert!(
            says(&t)
                .unwrap()
                .contains("took 3 min 35 s: 85 s until the log was open, then 2 min 10 s reading")
        );
        t.fold = None;
        assert_eq!(says(&t), None);
    }

    #[test]
    fn each_part_is_written_once_and_the_saved_state_is_asked_for_once() {
        let dir = tempfile::tempdir().unwrap();
        let start = Start::default();
        start.first(dir.path(), First::Panes);
        assert!(
            !dir.path().join(FILE).exists(),
            "nothing before the log is read"
        );
        let asked = std::cell::Cell::new(0);
        for _ in 0..2 {
            start.begin(|| {
                asked.set(asked.get() + 1);
                Ok(())
            });
        }
        assert_eq!(asked.get(), 1);
        start.folded(dir.path(), 7);
        start.first(dir.path(), First::Panes);
        let read = || std::fs::read(dir.path().join(FILE)).unwrap();
        let once = read();
        start.first(dir.path(), First::Panes);
        assert_eq!(read(), once);
        let t: Times = serde_json::from_slice(&once).unwrap();
        assert!(t.events == 7 && t.whole.is_none() && t.panes.is_some() && t.trees.is_none());
        start.again("late");
        assert_eq!(slow(dir.path()), None, "a quick one is no finding");
        let long = Times {
            fold: Some(60.0),
            ..t
        };
        std::fs::write(dir.path().join(FILE), serde_json::to_vec(&long).unwrap()).unwrap();
        assert!(slow(dir.path()).unwrap().contains("took 60 s"));
        std::fs::write(dir.path().join(FILE), "{").unwrap();
        assert_eq!(slow(dir.path()), None);
    }
}
