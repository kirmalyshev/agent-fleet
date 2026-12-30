//! Which windows a program's limit reports have (#2876), so that a change of the set is noticed:
//! plans differ and vendors change them. The fold keeps the set without a clock; `change` is the
//! one place that says when a differing set counts, for the fold, the host and `doctor` alike.

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::event::AgentQuota;

/// A differing set is a change once it has stood this long with no report against it. Less is a
/// window that comes and goes.
const SETTLE: Duration = Duration::hours(1);

/// The windows of one quota key (`<host>:<kind>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Windows {
    /// The set the key's reports are taken to have.
    pub settled: BTreeSet<String>,
    /// A later set that is not yet, or no report has settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub differs: Option<Differs>,
    /// The last change a report settled; `settled` is what it changed to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<Changed>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Differs {
    pub names: BTreeSet<String>,
    pub since: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Changed {
    pub from: BTreeSet<String>,
    /// When the new set was first reported.
    pub at: DateTime<Utc>,
}

/// One change of a key's windows.
#[derive(Debug, PartialEq)]
pub struct Change<'a> {
    pub from: &'a BTreeSet<String>,
    pub to: &'a BTreeSet<String>,
    /// When the new set was first reported: the same before and after a report settles it.
    pub at: DateTime<Utc>,
}

impl Differs {
    fn stood(&self, at: DateTime<Utc>) -> bool {
        at - self.since >= SETTLE
    }
}

impl Windows {
    /// The newest change there is at `now`.
    pub fn change(&self, now: DateTime<Utc>) -> Option<Change<'_>> {
        match &self.differs {
            Some(d) if d.stood(now) => Some(Change {
                from: &self.settled,
                to: &d.names,
                at: d.since,
            }),
            _ => self.changed.as_ref().map(|c| Change {
                from: &c.from,
                to: &self.settled,
                at: c.at,
            }),
        }
    }

    /// The row after report `d`. A first report is no change. One with no windows (a sign-out, a
    /// failed read) says nothing about the set: it only takes back one that had not stood.
    pub(super) fn next(prev: Option<&Windows>, d: &AgentQuota) -> Option<Windows> {
        let names: BTreeSet<String> = d.windows.iter().map(|w| w.name.clone()).collect();
        let Some(mut row) = prev.cloned() else {
            return (!names.is_empty()).then_some(Windows {
                settled: names,
                differs: None,
                changed: None,
            });
        };
        if let Some(stood) = row.differs.take_if(|x| x.stood(d.read_at)) {
            row.changed = Some(Changed {
                from: std::mem::replace(&mut row.settled, stood.names),
                at: stood.since,
            });
        }
        if names.is_empty() || names == row.settled {
            row.differs = None;
        } else if row.differs.as_ref().is_none_or(|x| x.names != names) {
            row.differs = Some(Differs {
                names,
                since: d.read_at,
            });
        }
        Some(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, Known, QuotaWindow};
    use crate::state::State;

    fn report(s: &mut State, names: &[&str], at: DateTime<Utc>) {
        let q = AgentQuota {
            host: "h".into(),
            kind: "agy".into(),
            windows: names
                .iter()
                .map(|n| QuotaWindow {
                    name: (*n).into(),
                    used_pct: 1.0,
                    resets_at: None,
                })
                .collect(),
            plan: None,
            exhausted: false,
            read_at: at,
        };
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        s.apply(&Envelope::new(host, "p", Known::AgentQuota(q)).into_event());
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    const WEEK: &[&str] = &["gemini week"];
    const BOTH: &[&str] = &["gemini 5h", "gemini week"];

    #[test]
    fn a_set_that_stands_an_hour_is_a_change_and_one_that_goes_is_none() {
        let t = Utc::now() - Duration::days(1);
        let at = |min| t + Duration::minutes(min);
        let change = |s: &State, min| {
            s.windows["h:agy"]
                .change(at(min))
                .map(|c| (c.from.clone(), c.to.clone(), c.at))
        };
        let became = Some((set(BOTH), set(WEEK), at(10)));

        let mut s = State::default();
        // A first report, after a sign-in read as no window: what an upgrade folds (#2876).
        report(&mut s, &[], at(-20));
        assert!(s.windows.is_empty());
        report(&mut s, BOTH, at(0));
        assert_eq!(change(&s, 600), None);

        // Then silence: most programs report only when a number moves. The clock counts it.
        report(&mut s, WEEK, at(10));
        assert_eq!(change(&s, 69), None);
        assert_eq!(change(&s, 70), became);
        // The next report settles it, and it is the same change.
        report(&mut s, WEEK, at(200));
        assert_eq!(s.windows["h:agy"].differs, None);
        assert_eq!(change(&s, 201), became);

        // A window that comes and goes, a failed read and a sign-out are none.
        report(&mut s, BOTH, at(210));
        report(&mut s, WEEK, at(215));
        report(&mut s, &[], at(220));
        assert_eq!(change(&s, 900), became);
        report(&mut s, BOTH, at(230));
        report(&mut s, &[], at(240));
        assert_eq!(change(&s, 900), became);

        // A report that goes back after the hour does not take back what stood.
        report(&mut s, BOTH, at(300));
        report(&mut s, WEEK, at(400));
        assert_eq!(change(&s, 401), Some((set(WEEK), set(BOTH), at(300))));
    }
}
