//! #2012: how long each repository's checks take, from the `ci` of its `pr.state`s, and whether
//! they got slower: the median of the last 10 heads against that of the 100 before them. The
//! baseline stands still while it is slow, and no slow run ever enters it.

use std::collections::VecDeque;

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
/// The heads remembered as counted, so that one that left `recent` while slow is not new again.
const SEEN: usize = 400;
/// The end of the reference of the tell that says checks are slow: `<repo>@ci-time`.
pub const CI_TELL: &str = "@ci-time";

/// A red notice dismissed by hand: up to this run, this workflow of this repository is quiet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Dismissed {
    pub run: u64,
    pub by: String,
    pub reason: String,
}

/// One entry for each repository and workflow: a later dismissal replaces it.
fn dismissed_key(repo: &str, workflow: &str) -> String {
    format!("{} {workflow}", repo.to_lowercase())
}

impl State {
    /// The dismissal of `workflow`'s red in `repo`, if one was made.
    pub fn dismissal(&self, repo: &str, workflow: &str) -> Option<&Dismissed> {
        self.dismissed.get(&dismissed_key(repo, workflow))
    }

    /// Who may dismiss a red of `repo`: those who are told of a red branch, and nobody else.
    pub fn may_dismiss(&self, who: &str, repo: &str) -> bool {
        self.coordinator() == Some(who)
            || self.roles.get(who).is_some_and(|r| {
                matches!(r.level, Level::DomainLead | Level::ImplementationLead)
                    && self.leads_repo(who, repo) != Some(false)
            })
    }

    /// The fold of the events only the watch of CI reads.
    // `match`, not `if let`: the fold's own test reads an arm for each variant.
    #[allow(clippy::single_match)]
    pub(super) fn fold_ci(&mut self, e: &Event, k: &Known) {
        match k {
            Known::RedDismissed(d) => {
                let who = e.actor.id.as_str();
                if !self.may_dismiss(who, &d.repo) || d.reason.trim().is_empty() {
                    return;
                }
                let key = dismissed_key(&d.repo, &d.workflow);
                // An older run's dismissal that arrives late changes nothing.
                if self.dismissed.get(&key).is_none_or(|was| was.run <= d.run) {
                    let dismissed = Dismissed {
                        run: d.run,
                        by: who.to_string(),
                        reason: d.reason.clone(),
                    };
                    self.dismissed.insert(key, dismissed);
                }
            }
            _ => {}
        }
    }
}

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
    /// The seconds last told to a lead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told: Option<u64>,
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
    /// The heads counted, oldest first.
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    pub seen: VecDeque<String>,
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
    pub why: Option<Why<'a>>,
    pub slow: &'a CiSlow,
}

/// Where the growth is, as far as the runs say. Only a job on more than half of the ten heads and
/// of those before counts: a rare one has no median to compare. Its run counts where it is no
/// longer than the head's checks, as a longer one is nothing they waited for. A required job is
/// not marked, so an optional one on most heads and shorter than the checks counts too.
///
/// A job explains the growth only if it takes longer now than the longest job of a head did
/// before: a shorter one ends before the checks of before would have, whatever it grew by. One
/// that runs on some heads and is skipped on others jumps between two times and is such a one.
#[derive(Debug, PartialEq)]
pub enum Why<'a> {
    /// The job whose median grew most, by half of the growth or more.
    Job { name: &'a str, more: u64, on: usize },
    /// On more than half of the ten and not of those before (new, or renamed), and its time is
    /// half of the growth or more.
    New { name: &'a str, secs: u64, on: usize },
    /// No job does: what the longest of those from before grew by. The rest is waiting, unless
    /// there is a `new` job, the longest one: then nothing says where the rest is.
    Other {
        jobs_more: u64,
        new: Option<(&'a str, u64, usize)>,
    },
}

impl std::fmt::Display for Why<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Why::Job { name, more, on } => {
                write!(f, "{name} grew most (+{more} s, on {on} of {RECENT})")
            }
            Why::New { name, secs, on } => {
                write!(f, "{name} is new, {secs} s, on {on} of {RECENT}")
            }
            Why::Other { jobs_more, new } => {
                write!(f, "the jobs themselves +{jobs_more} s; ")?;
                match new {
                    Some((name, secs, on)) => {
                        write!(f, "{name} is new, {secs} s, on {on} of {RECENT}")
                    }
                    None => f.write_str("the rest is waiting, for a machine or for another job"),
                }
            }
        }
    }
}

/// The runs of `job` that the checks of their head waited for, at most.
fn inside(runs: &[CiRun], job: &str) -> Vec<u64> {
    runs.iter()
        .filter_map(|r| r.times.jobs.get(job).filter(|s| **s <= r.times.secs))
        .copied()
        .collect()
}

fn why<'a>(recent: &'a [CiRun], base: &[CiRun], growth: u64) -> Option<Why<'a>> {
    let usual = |runs: &[CiRun], job: &str| {
        let on = inside(runs, job);
        (on.len() * 2 > runs.len()).then_some(on)
    };
    let (jobs, new): (std::collections::BTreeSet<&'a str>, _) = recent
        .iter()
        .flat_map(|r| r.times.jobs.keys().map(|j| &**j))
        .filter(|j| usual(recent, j).is_some())
        .partition(|j| usual(base, j).is_some());
    let new: std::collections::BTreeSet<&'a str> = new;
    // The median of the longest run each head waited for, of the jobs `counts` takes.
    let longest = |runs: &[CiRun], counts: &dyn Fn(&str) -> bool| {
        median(
            runs.iter()
                .filter_map(|r| {
                    let taken = r.times.jobs.iter().filter(|(j, _)| counts(j.as_str()));
                    taken.map(|(_, s)| *s).filter(|s| *s <= r.times.secs).max()
                })
                .collect(),
        )
    };
    // Any name: a longest job since renamed or removed still says how long the checks ran.
    let ends = longest(base, &|_| true)?;
    let grew = jobs
        .iter()
        .filter_map(|j| {
            let now = usual(recent, j)?;
            let on = now.len();
            let now = median(now)?;
            let more = now.checked_sub(median(usual(base, j)?)?)?;
            (now > ends).then_some((*j, more, on))
        })
        .max_by_key(|(_, more, _)| *more);
    let new = new
        .iter()
        .filter_map(|j| {
            let now = usual(recent, j)?;
            let on = now.len();
            Some((*j, median(now)?, on))
        })
        .max_by_key(|(_, secs, _)| *secs);
    let explains = |more: u64| more * 2 >= growth;
    let grew = grew.filter(|(_, more, _)| explains(*more));
    match (grew, new) {
        (grew, Some((name, secs, on)))
            if explains(secs) && secs > ends && grew.is_none_or(|(_, more, _)| secs > more) =>
        {
            return Some(Why::New { name, secs, on });
        }
        (Some((name, more, on)), _) => return Some(Why::Job { name, more, on }),
        _ => {}
    }
    let common = |j: &str| jobs.contains(j);
    let jobs_more = longest(recent, &common)?.saturating_sub(longest(base, &common)?);
    Some(Why::Other { jobs_more, new })
}

impl Slower<'_> {
    /// Never told, or a quarter and `MIN_MORE` worse than when last told.
    pub fn to_tell(&self) -> bool {
        self.slow
            .told
            .is_none_or(|t| self.now * 4 >= t * 5 && self.now >= t + MIN_MORE)
    }
}

impl CiHistory {
    /// `recent` and `base` too: a state from a hub older than `seen` has them only.
    pub fn counted(&self, head: &str) -> bool {
        self.seen.iter().any(|h| h == head)
            || self.recent.iter().chain(&self.base).any(|r| r.head == head)
    }

    /// A head seen again replaces its entry and never adds one.
    fn add(&mut self, run: CiRun) {
        let slow = self.slow.is_some();
        if let Some(had) = self.recent.iter_mut().find(|r| r.head == run.head) {
            *had = run;
        } else if let Some(had) = self.base.iter_mut().find(|r| r.head == run.head) {
            if !slow {
                *had = run;
            }
        } else if !self.counted(&run.head) {
            self.seen.push_back(run.head.clone());
            if self.seen.len() > SEEN {
                self.seen.pop_front();
            }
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
                    told: None,
                });
            }
            None => {}
            // Back under 1.2 times: the slow heads are forgotten.
            Some(_) if now * 5 < before * 6 => {
                self.slow = None;
                self.recent.clear();
            }
            Some(s) if at - s.since > SLOW_FOR => {
                *self = Self {
                    seen: std::mem::take(&mut self.seen),
                    ..Self::default()
                }
            }
            Some(_) => {}
        }
    }

    /// While the checks are slow at `at`. A slow time nobody observed for `SLOW_FOR` says nothing.
    pub fn slower(&self, at: DateTime<Utc>) -> Option<Slower<'_>> {
        let slow = self.slow.as_ref().filter(|s| at - s.since <= SLOW_FOR)?;
        let (now, before) = (total(&self.recent)?, total(&self.base)?);
        Some(Slower {
            now,
            before,
            why: why(&self.recent, &self.base, now.saturating_sub(before)),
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
        let repo = d.repo.to_ascii_lowercase();
        self.ci.entry(repo).or_default().observe(run, at);
    }

    /// A host's tell that the checks are slow: what they take now is what was told.
    pub(super) fn ci_told(&mut self, e: &Event, k: &Known) {
        if e.actor.kind == crate::event::ActorKind::Host
            && let Known::MsgSent(m) = k
            && let Some(repo) = m.reference.strip_suffix(CI_TELL)
            && let Some(h) = self.ci.get_mut(repo)
            && let Some(now) = total(&h.recent)
            && let Some(slow) = &mut h.slow
        {
            slow.told = Some(now);
        }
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
        let test = Why::Job {
            name: "test",
            more: 50,
            on: 10,
        };
        assert_eq!(said.why, Some(test));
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
        assert!(h.base.is_empty() && h.recent.is_empty() && h.slow.is_none());
        feed(&mut h, later + 1, 60, 200);
        assert_eq!(h.slow, None, "the new usual");
        assert!(h.base.iter().all(|r| r.times.secs == 200));
    }

    #[test]
    fn a_slow_head_that_left_the_ten_is_not_counted_again() {
        let mut h = CiHistory::default();
        feed(&mut h, 0, 60, 100);
        feed(&mut h, 100, 30, 200);
        let had = h.clone();
        h.observe(run(100, 200), at(200));
        assert_eq!(h, had);
    }

    #[test]
    fn a_state_without_seen_still_counts_a_head_it_holds() {
        let mut h = CiHistory::default();
        feed(&mut h, 0, 20, 100);
        h.seen.clear();
        assert!(h.counted("0") && h.counted("19"));
        assert!(!h.counted("20"));
    }

    /// `n` heads of `secs` from `from`, each with `jobs`.
    fn feed_jobs(h: &mut CiHistory, from: i64, n: i64, secs: u64, jobs: &[(&str, u64)]) {
        for i in from..from + n {
            let jobs = jobs.iter().map(|(j, s)| (j.to_string(), *s)).collect();
            let times = CiTimes { secs, jobs };
            let head = i.to_string();
            h.observe(CiRun { head, times }, at(i));
        }
    }

    fn said(h: &CiHistory) -> String {
        h.slower(at(200)).unwrap().why.unwrap().to_string()
    }

    /// The first tell this repository's checks rang: a job on one head of the ten was named for
    /// waits for a machine.
    #[test]
    fn growth_no_job_explains_is_said_to_be_waiting() {
        let mut h = CiHistory::default();
        let before = [("test", 161), ("clippy", 84)];
        feed_jobs(&mut h, 0, 60, 196, &before);
        feed_jobs(&mut h, 100, 9, 301, &[("test", 175), ("clippy", 122)]);
        let rare = [("test", 175), ("clippy", 122), ("services", 300)];
        feed_jobs(&mut h, 109, 1, 301, &rare);
        assert_eq!(
            said(&h),
            "the jobs themselves +14 s; the rest is waiting, for a machine or for another job"
        );
    }

    /// The second tell: a job that is skipped or runs in full, by what a PR touches, grew most
    /// by its median and still ended well before `test`.
    #[test]
    fn a_job_shorter_than_the_longest_was_is_not_why_the_checks_end_later() {
        let mut h = CiHistory::default();
        let skipped = [("test", 164), ("clippy", 86), ("web", 6)];
        feed_jobs(&mut h, 0, 60, 193, &skipped);
        let full = [("test", 153), ("clippy", 94), ("web", 102)];
        feed_jobs(&mut h, 100, 9, 297, &full);
        feed_jobs(&mut h, 109, 1, 297, &skipped);
        assert_eq!(
            said(&h),
            "the jobs themselves +0 s; the rest is waiting, for a machine or for another job"
        );
    }

    #[test]
    fn a_renamed_longest_job_leaves_the_time_to_beat_as_it_was() {
        let mut h = CiHistory::default();
        feed_jobs(&mut h, 0, 60, 196, &[("test", 161), ("clippy", 87)]);
        feed_jobs(&mut h, 100, 10, 297, &[("unit", 150), ("clippy", 140)]);
        assert_eq!(
            said(&h),
            "the jobs themselves +53 s; unit is new, 150 s, on 10 of 10"
        );
    }

    #[test]
    fn a_job_that_grew_the_checks_is_named_with_the_heads_it_ran_on() {
        let mut h = CiHistory::default();
        feed_jobs(&mut h, 0, 60, 100, &[("test", 90)]);
        feed_jobs(&mut h, 100, 8, 200, &[("test", 190)]);
        // It ran past the end of two heads' checks, so those did not wait for it.
        feed_jobs(&mut h, 108, 2, 200, &[("test", 900)]);
        assert_eq!(said(&h), "test grew most (+100 s, on 8 of 10)");
    }

    #[test]
    fn a_job_on_one_head_of_the_ten_is_never_named() {
        let mut h = CiHistory::default();
        feed_jobs(&mut h, 0, 60, 100, &[("test", 90), ("services", 10)]);
        feed_jobs(&mut h, 100, 9, 200, &[("test", 95)]);
        feed_jobs(&mut h, 109, 1, 200, &[("test", 95), ("services", 200)]);
        assert!(
            said(&h).starts_with("the jobs themselves +5 s"),
            "{}",
            said(&h)
        );
    }

    #[test]
    fn a_new_job_is_named_and_the_rest_is_not_called_waiting() {
        let mut h = CiHistory::default();
        feed_jobs(&mut h, 0, 60, 100, &[("test", 90)]);
        feed_jobs(&mut h, 100, 10, 200, &[("test", 90), ("e2e", 180)]);
        assert_eq!(said(&h), "e2e is new, 180 s, on 10 of 10");

        // Too short to be the growth: said, and nothing about the rest.
        let mut h = CiHistory::default();
        feed_jobs(&mut h, 0, 60, 100, &[("test", 90)]);
        feed_jobs(&mut h, 100, 10, 200, &[("test", 90), ("lint", 20)]);
        assert_eq!(
            said(&h),
            "the jobs themselves +0 s; lint is new, 20 s, on 10 of 10"
        );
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
