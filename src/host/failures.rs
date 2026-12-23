//! The last things that failed on this host, reported in `host.health` as `recent` (#1353).
//! What failed is one of the fixed texts below: no message, screen or herdr answer goes in.

use std::collections::VecDeque;

use chrono::{DateTime, Utc};

use crate::event::HostError;

const MAX: usize = 10;

/// One thing that can fail: the counter it is of, and what happened, in plain words.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Failure {
    pub kind: Kind,
    text: &'static str,
}

/// The `HostStats` counter a failure is of.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Ring,
    Herdr,
    Write,
}

const fn of(kind: Kind, text: &'static str) -> Failure {
    Failure { kind, text }
}

pub(crate) const NOT_SEEN: Failure = of(
    Kind::Ring,
    "The doorbell was typed into a busy pane and was not seen in its input.",
);
pub(crate) const NO_TURN: Failure = of(
    Kind::Ring,
    "The doorbell was typed, but the agent started no turn on it.",
);
pub(crate) const NO_WORKING: Failure = of(
    Kind::Ring,
    "The doorbell was typed, but the agent was not seen working.",
);
pub(crate) const NOT_TYPED: Failure = of(Kind::Ring, "The doorbell could not be typed.");
/// What a doorbell that goes through puts right.
pub(crate) const RINGS: [Failure; 4] = [NOT_SEEN, NO_TURN, NO_WORKING, NOT_TYPED];
pub(crate) const PROCESSES: Failure = of(Kind::Herdr, "herdr did not say what runs in the pane.");
pub(crate) const RENAME: Failure = of(Kind::Herdr, "herdr did not rename the pane.");
pub(crate) const AGENT: Failure = of(Kind::Herdr, "herdr did not say which agent is in the pane.");
pub(crate) const SCREEN: Failure = of(Kind::Herdr, "herdr did not give the pane’s screen.");
pub(crate) const WATCH: Failure = of(Kind::Herdr, "The watch on the pane’s state was lost.");
pub(crate) const PRESENCE: Failure = of(
    Kind::Herdr,
    "The link to herdr for agents coming and going was lost.",
);
pub(crate) const REREAD: Failure = of(Kind::Herdr, "The list of agents could not be read again.");
pub(crate) const SCAN: Failure = of(Kind::Herdr, "The scan of the agents’ panes failed.");
pub(crate) const REFUSED: Failure = of(Kind::Write, "The hub refused this event.");
pub(crate) const UNWRITTEN: Failure = of(Kind::Write, "This event could be neither sent nor kept.");

/// At most `MAX` entries, newest last. One failure of one subject is one entry while it has not
/// ended well, so a thing that fails every few seconds does not push the others out.
#[derive(Default)]
pub(crate) struct Recent(VecDeque<HostError>);

impl Recent {
    pub fn failed(&mut self, at: DateTime<Utc>, what: Failure, subject: &str) {
        self.0
            .retain(|e| e.recovered_at.is_some() || !is(e, what, subject));
        if self.0.len() == MAX {
            self.0.pop_front();
        }
        self.0.push_back(HostError {
            at,
            kind: match what.kind {
                Kind::Ring => "ring",
                Kind::Herdr => "herdr",
                Kind::Write => "write",
            }
            .into(),
            subject: subject.into(),
            text: what.text.into(),
            recovered_at: None,
        });
    }

    /// A later try of it ended well.
    pub fn ended_well(&mut self, at: DateTime<Utc>, what: Failure, subject: &str) {
        for e in &mut self.0 {
            if e.recovered_at.is_none() && is(e, what, subject) {
                e.recovered_at = Some(at);
            }
        }
    }

    /// `agent` left its pane: what has not ended well about it never will, and nobody can act.
    pub fn gone(&mut self, agent: &str) {
        self.0
            .retain(|e| e.recovered_at.is_some() || e.kind == "write" || e.subject != agent);
    }

    pub fn list(&self) -> Vec<HostError> {
        self.0.iter().cloned().collect()
    }
}

fn is(e: &HostError, what: Failure, subject: &str) -> bool {
    e.text == what.text && e.subject == subject
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(s, 0).unwrap()
    }

    #[test]
    fn a_repeat_is_one_entry_and_the_list_is_bounded() {
        let mut r = Recent::default();
        r.failed(at(1), NOT_TYPED, "a");
        r.failed(at(2), PROCESSES, "a");
        r.failed(at(3), NOT_TYPED, "a");
        let l = r.list();
        assert_eq!(l.len(), 2);
        assert_eq!((l[1].kind.as_str(), l[1].at), ("ring", at(3)));
        for n in 0..20 {
            r.failed(at(4), NOT_TYPED, &format!("n{n}"));
        }
        assert_eq!(r.list().len(), MAX);
        assert_eq!(r.list()[MAX - 1].subject, "n19");
    }

    #[test]
    fn a_later_success_marks_only_that_failure_of_that_subject() {
        let mut r = Recent::default();
        r.failed(at(1), PROCESSES, "a");
        r.failed(at(1), SCREEN, "a");
        r.failed(at(1), PROCESSES, "b");
        r.ended_well(at(2), PROCESSES, "a");
        let marked: Vec<_> = r.list().iter().map(|e| e.recovered_at).collect();
        assert_eq!(marked, [Some(at(2)), None, None]);
        // Failing again is a new entry; the one that ended well stays.
        r.failed(at(3), PROCESSES, "a");
        assert_eq!(r.list().len(), 4);
    }

    #[test]
    fn a_gone_agent_keeps_only_what_is_still_worth_reading() {
        let mut r = Recent::default();
        r.failed(at(1), NOT_TYPED, "a");
        r.failed(at(1), SCREEN, "a");
        r.ended_well(at(2), SCREEN, "a");
        r.failed(at(3), UNWRITTEN, "a");
        r.failed(at(3), NOT_TYPED, "b");
        r.gone("a");
        let left: Vec<_> = r.list().iter().map(|e| e.subject.clone()).collect();
        assert_eq!(left, ["a", "a", "b"]);
    }
}
