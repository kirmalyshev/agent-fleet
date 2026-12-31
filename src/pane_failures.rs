//! The calls that failed while somebody typed into a pane (#2879), counted for the hub's and the
//! host's log: which step, how it failed and how often. Never what was typed.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::mux::view::{Broke, Fault};

/// The step of a write that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Step {
    /// The question before it, whether the agent is still in the pane.
    Check,
    Write,
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Step::Check => "the check before it",
            Step::Write => "typing",
        })
    }
}

/// A call is tried again every 50 ms, so only the first failure has a line at once.
const EVERY: Duration = Duration::from_secs(60);

/// Of one view. What is not said yet is said when the view ends.
pub(crate) struct Failures {
    whose: String,
    counts: Mutex<Counts>,
}

#[derive(Default)]
struct Counts {
    said: Option<Instant>,
    new: BTreeMap<(Step, Broke), u32>,
}

impl Counts {
    /// The line that is due at `now`, if one is.
    fn add(&mut self, step: Step, broke: Broke, now: Instant) -> Option<String> {
        *self.new.entry((step, broke)).or_default() += 1;
        if self.said.is_some_and(|at| now < at + EVERY) {
            return None;
        }
        self.said = Some(now);
        self.take()
    }

    fn take(&mut self) -> Option<String> {
        let new = std::mem::take(&mut self.new);
        let each: Vec<String> = (new.iter())
            .map(|((step, broke), n)| format!("{n} x {step}: {broke}"))
            .collect();
        (!each.is_empty()).then(|| each.join("; "))
    }
}

impl Failures {
    /// `daemon`: `hub` or `host`, whose log it is.
    pub(crate) fn new(daemon: &str, agent: &str) -> Failures {
        Failures {
            whose: format!("agent-fleet {daemon}: calls failed while somebody typed to {agent}"),
            counts: Mutex::default(),
        }
    }

    /// A plain no, as of an agent that left, is no failed call.
    pub(crate) fn note(&self, step: Step, fault: &Fault) {
        let Some(broke) = fault.broke else { return };
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        self.say(counts.add(step, broke, Instant::now()));
    }

    fn say(&self, line: Option<String>) {
        if let Some(line) = line {
            eprintln!("{}: {line}", self.whose);
        }
    }
}

impl Drop for Failures {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        self.say(counts.take());
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;

    #[test]
    fn the_first_failure_has_a_line_at_once_and_the_rest_one_a_minute() {
        let (mut counts, start) = (Counts::default(), Instant::now());
        let away = Broke::NothingSent(ErrorKind::ConnectionRefused);
        let mut at = |step, broke, ms| counts.add(step, broke, start + Duration::from_millis(ms));
        assert_eq!(
            at(Step::Check, away, 0).unwrap(),
            "1 x the check before it: nothing was sent (connection refused)"
        );
        for i in 1..20 {
            assert_eq!(at(Step::Check, away, i * 50), None);
        }
        assert_eq!(at(Step::Write, Broke::NoAnswer, 59_999), None);
        assert_eq!(
            at(Step::Write, Broke::Ended(None), 60_000).unwrap(),
            "19 x the check before it: nothing was sent (connection refused); \
             1 x typing: no answer in time; 1 x typing: ended before its answer"
        );
        assert_eq!(counts.take(), None, "said once");
    }
}
