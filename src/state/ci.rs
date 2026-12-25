//! #2012: how long each repository's checks take, from the `ci` of its `pr.state`s, and whether
//! they got slower: the median of the last 10 heads against that of the 100 before them. The
//! baseline stands still while it is slow, and no slow run ever enters it.

use super::*;
use crate::event::CiTimes;

/// The heads a median is taken over, now.
const RECENT: usize = 10;
/// The heads before them that they are compared with, and the fewest that say anything.
const BASE: usize = 100;
const MIN_BASE: usize = 30;
/// Slower by half, and by at least this many seconds.
const MIN_MORE: u64 = 30;
/// After this long a slow time is the usual one, and the baseline starts anew.
pub const SLOW_FOR: chrono::Duration = chrono::Duration::days(2);

/// One head's checks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CiRun {
    pub head: String,
    pub times: CiTimes,
}

/// When the checks were first seen to be slow, and the first slow head among the ten.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CiSlow {
    pub since: DateTime<Utc>,
    pub head: String,
}

/// One repository's: `base` then `recent`, oldest first, one entry per head.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CiHistory {
    #[serde(default)]
    pub base: Vec<CiRun>,
    #[serde(default)]
    pub recent: Vec<CiRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow: Option<CiSlow>,
}

/// The middle of `n`, the mean of the two middle ones of an even count; `None` of none.
fn median(mut n: Vec<u64>) -> Option<u64> {
    n.sort_unstable();
    let high = *n.get(n.len() / 2)?;
    Some((n[(n.len() - 1) / 2] + high) / 2)
}

fn total(runs: &[CiRun]) -> Option<u64> {
    median(runs.iter().map(|r| r.times.secs).collect())
}

/// What a slow repository's checks take and took.
#[derive(Debug, PartialEq)]
pub struct Slower<'a> {
    pub now: u64,
    pub before: u64,
    /// The job whose median grew most, and by how many seconds.
    pub job: Option<(&'a str, u64)>,
    pub slow: &'a CiSlow,
}

impl CiHistory {
    /// A head seen again replaces its entry and never adds one.
    fn add(&mut self, run: CiRun) {
        let slow = self.slow.is_some();
        if let Some(had) = self.recent.iter_mut().find(|r| r.head == run.head) {
            *had = run;
        } else if let Some(had) = self.base.iter_mut().find(|r| r.head == run.head) {
            if !slow {
                *had = run;
            }
        } else {
            self.recent.push(run);
        }
    }

    fn observe(&mut self, run: CiRun, at: DateTime<Utc>) {
        self.add(run);
        while self.recent.len() > RECENT {
            let old = self.recent.remove(0);
            if self.slow.is_none() {
                self.base.push(old);
            }
        }
        let over = self.base.len().saturating_sub(BASE);
        self.base.drain(..over);
        if self.recent.len() < RECENT || self.base.len() < MIN_BASE {
            return;
        }
        let (Some(now), Some(before)) = (total(&self.recent), total(&self.base)) else {
            return;
        };
        match &self.slow {
            None if now * 2 >= before * 3 && now >= before + MIN_MORE => {
                let first = self.recent.iter().find(|r| r.times.secs * 2 >= before * 3);
                self.slow = Some(CiSlow {
                    since: at,
                    head: first.unwrap_or(&self.recent[0]).head.clone(),
                });
            }
            None => {}
            // Back under 1.2 times: the slow heads are forgotten.
            Some(_) if now * 5 < before * 6 => {
                self.slow = None;
                self.recent.clear();
            }
            Some(s) if at - s.since > SLOW_FOR => *self = Self::default(),
            Some(_) => {}
        }
    }

    /// While the checks are slow at `at`. A slow time nobody observed for `SLOW_FOR` says nothing.
    pub fn slower(&self, at: DateTime<Utc>) -> Option<Slower<'_>> {
        let slow = self.slow.as_ref().filter(|s| at - s.since <= SLOW_FOR)?;
        let of = |runs: &[CiRun], job: &str| {
            median(
                runs.iter()
                    .filter_map(|r| r.times.jobs.get(job).copied())
                    .collect(),
            )
        };
        let job = self
            .recent
            .iter()
            .flat_map(|r| r.times.jobs.keys())
            .filter_map(|j| {
                let grew = of(&self.recent, j)?.checked_sub(of(&self.base, j)?)?;
                (grew > 0).then_some((&**j, grew))
            })
            .max_by_key(|(_, grew)| *grew);
        Some(Slower {
            now: total(&self.recent)?,
            before: total(&self.base)?,
            job,
            slow,
        })
    }
}

impl State {
    pub(super) fn ci_observed(&mut self, d: &crate::event::PrState, at: DateTime<Utc>) {
        let (Some(head), Some(times)) = (&d.head, &d.ci) else {
            return;
        };
        let run = CiRun {
            head: head.clone(),
            times: times.clone(),
        };
        self.ci.entry(d.repo.clone()).or_default().observe(run, at);
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;

    fn at(min: i64) -> DateTime<Utc> {
        DateTime::<Utc>::UNIX_EPOCH + Duration::minutes(min)
    }

    fn run(head: impl ToString, secs: u64) -> CiRun {
        let jobs = BTreeMap::from([("test".into(), secs - 10), ("lint".into(), 10)]);
        CiRun {
            head: head.to_string(),
            times: CiTimes { secs, jobs },
        }
    }

    /// `n` heads of `secs` each, a minute apart from `from`.
    fn feed(h: &mut CiHistory, from: i64, n: i64, secs: u64) {
        for i in from..from + n {
            h.observe(run(i, secs), at(i));
        }
    }

    #[test]
    fn slower_by_half_speaks_and_only_under_1_2_times_ends() {
        let mut h = CiHistory::default();
        feed(&mut h, 0, 39, 100);
        assert_eq!(h.base.len(), 29);
        feed(&mut h, 100, 10, 200);
        assert!(h.slower(at(110)).is_some(), "{h:?}");

        let mut h = CiHistory::default();
        feed(&mut h, 0, 60, 100);
        feed(&mut h, 100, 10, 149);
        assert_eq!(h.slow, None, "not by half");
        feed(&mut h, 200, 10, 150);
        let said = h.slower(at(210)).unwrap();
        assert_eq!((said.now, said.before), (150, 100));
        assert_eq!(said.job, Some(("test", 50)));
        assert_eq!(said.slow.head, "200", "the first slow one");
        // Between 1.2 and 1.5 times it is still slow: no flapping.
        feed(&mut h, 300, 20, 125);
        assert!(h.slow.is_some());
        feed(&mut h, 400, 10, 110);
        assert_eq!(h.slow, None);
    }

    #[test]
    fn a_slow_time_never_enters_the_baseline() {
        let mut h = CiHistory::default();
        feed(&mut h, 0, 60, 100);
        feed(&mut h, 100, 200, 200);
        assert!(h.base.iter().all(|r| r.times.secs == 100), "{h:?}");
        // A base head run again while it is slow does not move it.
        h.observe(run(0, 900), at(300));
        assert!(h.base.iter().all(|r| r.times.secs == 100));
        feed(&mut h, 400, 30, 100);
        assert_eq!(h.slow, None);
        assert!(h.base.iter().all(|r| r.times.secs == 100), "{h:?}");
    }

    #[test]
    fn after_two_days_the_baseline_starts_anew_from_the_runs_since() {
        let mut h = CiHistory::default();
        feed(&mut h, 0, 60, 100);
        feed(&mut h, 100, 10, 200);
        let since = h.slow.as_ref().unwrap().since;
        assert!(h.slower(since + SLOW_FOR + Duration::minutes(1)).is_none());
        let later = 2 * 24 * 60 + 200;
        h.observe(run("later", 200), at(later));
        assert_eq!(h, CiHistory::default());
        feed(&mut h, later + 1, 60, 200);
        assert_eq!(h.slow, None, "the new usual");
        assert!(h.base.iter().all(|r| r.times.secs == 200));
    }

    #[test]
    fn a_head_has_one_entry() {
        let mut h = CiHistory::default();
        feed(&mut h, 0, 20, 100);
        h.observe(run(19, 300), at(30));
        h.observe(run(0, 70), at(31));
        assert_eq!(h.base.len() + h.recent.len(), 20);
        assert_eq!(h.recent[9].times.secs, 300);
        assert_eq!(h.base[0].times.secs, 70);
    }
}
