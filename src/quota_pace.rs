//! How long an account's quota lasts at the pace of the last day, and how many more agents it
//! carries (#2576). The host that rings notes the readings; with too few of them it says that it
//! does not know, never that there is none.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{AgentState, QuotaWindow};
use crate::state::State;

/// From this share used on nobody is told to start more.
const SPENT: f64 = 90.0;
/// The pace is that of this long.
const DAY: Duration = Duration::hours(24);
/// Readings are noted this far apart.
const STEP: Duration = Duration::minutes(30);
/// A pace needs readings over this long, that much used and that many hours of agents at work.
const SPAN: Duration = Duration::hours(3);
const USED: f64 = 1.0;
const HOURS: f64 = 2.0;
/// A pass later than this after the last one says nothing of who worked between.
const GAP: Duration = Duration::minutes(5);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Reading {
    at: DateTime<Utc>,
    used: f64,
    /// Hours agents worked on the account, counted up since the window began to be watched.
    hours: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Account {
    window: String,
    resets: Option<DateTime<Utc>>,
    /// When the numbers were read at the source.
    read: Option<DateTime<Utc>>,
    used: f64,
    hours: f64,
    seen: Option<DateTime<Utc>>,
    notes: Vec<Reading>,
}

/// By `<host>:<kind>`, as `State.quotas`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Pace {
    #[serde(default)]
    accounts: BTreeMap<String, Account>,
}

/// What a page says of a quota that carries no agent more.
#[derive(Debug, Clone, PartialEq)]
pub struct Until {
    pub window: String,
    /// When it ends at the pace of the last day, or its reset when that comes first.
    pub at: DateTime<Utc>,
    /// It lasts until the reset for those at work, and only one more does not fit.
    pub lasts: bool,
}

struct Carries {
    /// How many more agents at work, round the clock until the reset; under 1 it is none.
    more: f64,
    ends: DateTime<Utc>,
}

impl Account {
    fn note(&mut self, w: &QuotaWindow, read: DateTime<Utc>, works: usize, now: DateTime<Utc>) {
        // A reset the program words a few minutes apart is the same one.
        let same = match (self.resets, w.resets_at) {
            (Some(a), Some(b)) => (a - b).abs() < Duration::hours(1),
            (a, b) => a == b,
        };
        if !same || self.window != w.name {
            *self = Self::default();
        }
        self.window.clone_from(&w.name);
        self.resets = w.resets_at;
        self.read = Some(read);
        self.used = w.used_pct;
        if let Some(gone) = self.seen.map(|at| now - at).filter(|d| *d <= GAP) {
            self.hours += works as f64 * hours(gone);
        }
        self.seen = Some(now);
        if self.notes.last().is_none_or(|n| now - n.at >= STEP) {
            self.notes.push(Reading {
                at: now,
                used: self.used,
                hours: self.hours,
            });
        }
        self.notes.retain(|n| now - n.at <= DAY);
    }

    /// Whether its last reading is of today and of a window that still runs.
    fn known(&self, now: DateTime<Utc>) -> bool {
        self.read.is_some_and(|at| now - at <= DAY) && self.resets.is_none_or(|r| r > now)
    }

    fn carries(&self, now: DateTime<Utc>) -> Option<Carries> {
        let (first, resets) = (self.notes.first()?, self.resets?);
        let (span, used, worked) = (
            now - first.at,
            self.used - first.used,
            self.hours - first.hours,
        );
        if span < SPAN || used < USED || worked < HOURS {
            return None;
        }
        let left = 100.0 - self.used;
        let even = left / (used / worked * hours(resets - now));
        let ends = left / (used / hours(span));
        Some(Carries {
            more: even - worked / hours(span),
            ends: now + Duration::minutes((ends * 60.0) as i64),
        })
    }

    fn text(&self, now: DateTime<Utc>) -> String {
        let window = match self.window.as_str() {
            "week" => "the week's quota",
            "day" => "the day's quota",
            _ => "the quota",
        };
        if !self.known(now) {
            return format!("{window} is not known now");
        }
        let day = |at: DateTime<Utc>| at.format("%-d %b %H:%MZ").to_string();
        let resets = self
            .resets
            .map_or(String::new(), |r| format!(", resets {}", day(r)));
        let used = format!("{:.0}% used{resets}", self.used);
        let Some(c) = self.carries(now) else {
            return format!("how many more {window} carries is not known yet ({used})");
        };
        let ends = match self.resets {
            Some(r) if c.ends < r => {
                format!("; at the pace of the last day it ends {}", day(c.ends))
            }
            _ => String::new(),
        };
        match c.more.floor() {
            n if n >= 1.0 => format!("{window} carries {n:.0} more ({used}{ends})"),
            _ => format!("{window} carries none more ({used}{ends})"),
        }
    }
}

fn hours(d: Duration) -> f64 {
    d.num_seconds() as f64 / 3600.0
}

impl Pace {
    /// Notes what `s` says of each account now.
    pub fn note(&mut self, s: &State, now: DateTime<Utc>) {
        self.accounts.retain(|key, _| s.quotas.contains_key(key));
        for (key, q) in &s.quotas {
            // The longest window is the one that carries the work of days.
            let Some(w) = q.windows.iter().max_by_key(|w| w.resets_at) else {
                continue;
            };
            let works = (s.agents.values())
                .filter(|a| a.state == AgentState::Working)
                .filter(|a| (a.kind.as_ref()).is_some_and(|k| format!("{}:{k}", a.host) == *key))
                .count();
            let a = self.accounts.entry(key.clone()).or_default();
            a.note(w, q.read_at, works, now);
        }
    }

    /// Whether nothing can start: each of `keys` that is known is spent, and no other known
    /// account has room. What is not known is neither.
    pub fn spent(&self, keys: &BTreeSet<String>, now: DateTime<Utc>) -> bool {
        let spent = |a: &Account| a.used >= SPENT;
        let own = keys.iter().filter_map(|k| self.accounts.get(k));
        let own: Vec<_> = own.filter(|a| a.known(now)).collect();
        !own.is_empty()
            && own.into_iter().all(spent)
            && self.others(keys, now).all(|(_, a)| spent(a))
    }

    /// Whether the quota is what keeps a new agent from starting: every known account of `keys`
    /// carries none more, and no other known one has room.
    pub fn none_more(&self, keys: &BTreeSet<String>, now: DateTime<Utc>) -> bool {
        let own = keys.iter().filter_map(|k| self.accounts.get(k));
        let own: Vec<_> = own.filter(|a| a.known(now)).collect();
        let none = |a: &&Account| a.carries(now).is_some_and(|c| c.more < 1.0);
        !own.is_empty()
            && own.iter().all(none)
            && self.others(keys, now).all(|(_, a)| a.used >= SPENT)
    }

    /// Until when the quota keeps a new agent from starting: `None` unless `none_more`. Of several
    /// accounts, the one that lasts longest.
    pub fn until(&self, keys: &BTreeSet<String>, now: DateTime<Utc>) -> Option<Until> {
        if !self.none_more(keys, now) {
            return None;
        }
        let own = keys.iter().filter_map(|k| self.accounts.get(k));
        let own = own.filter(|a| a.known(now)).filter_map(|a| {
            let (ends, resets) = (a.carries(now)?.ends, a.resets?);
            Some(Until {
                window: a.window.clone(),
                at: ends.min(resets),
                lasts: ends >= resets,
            })
        });
        own.max_by_key(|u| u.at)
    }

    fn others<'a>(
        &'a self,
        keys: &'a BTreeSet<String>,
        now: DateTime<Utc>,
    ) -> impl Iterator<Item = (&'a String, &'a Account)> {
        (self.accounts.iter()).filter(move |(k, a)| !keys.contains(*k) && a.known(now))
    }

    /// The quota in words for agents on the accounts `keys`, and where else there is room.
    pub fn text(&self, keys: &BTreeSet<String>, now: DateTime<Utc>) -> String {
        let named = |key: &str| {
            let (host, kind) = key.split_once(':').unwrap_or((key, ""));
            format!("{kind} on {host}")
        };
        let mut out: Vec<String> = keys
            .iter()
            .map(|k| {
                let said = self.accounts.get(k).map(|a| a.text(now));
                let said = said.unwrap_or_else(|| "the quota is not known".into());
                match keys.len() {
                    1 => said,
                    _ => format!("{}: {said}", named(k)),
                }
            })
            .collect();
        if out.is_empty() {
            out.push("the quota is not known".into());
        }
        let others = self.others(keys, now).filter(|(_, a)| a.used < SPENT);
        out.extend(others.map(|(k, a)| format!("{} has {:.0}% left", named(k), 100.0 - a.used)));
        out.join("; ")
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn at(min: i64) -> DateTime<Utc> {
        DateTime::<Utc>::UNIX_EPOCH + Duration::days(20_000) + Duration::minutes(min)
    }

    /// An account watched for `hours`, `works` agents at it, used from `from` by `pct` an hour.
    pub(crate) fn watched(hours: i64, works: usize, from: f64, pct: f64) -> (Pace, DateTime<Utc>) {
        let mut a = Account::default();
        for min in 0..=hours * 60 {
            let w = QuotaWindow {
                name: "week".into(),
                used_pct: from + pct * min as f64 / 60.0,
                resets_at: Some(at(hours * 60 + 100 * 60)),
            };
            a.note(&w, at(min), works, at(min));
        }
        let accounts = BTreeMap::from([("h:claude".to_string(), a)]);
        (Pace { accounts }, at(hours * 60))
    }

    fn own() -> BTreeSet<String> {
        BTreeSet::from(["h:claude".to_string()])
    }

    #[test]
    fn a_pace_that_ends_before_the_reset_carries_none_more_and_says_when() {
        // 1% an hour with 3 at work: 50% last 50 hours, the reset is in 100.
        let (p, now) = watched(10, 3, 40.0, 1.0);
        let text = p.text(&own(), now);
        assert!(text.contains("carries none more (50% used"), "{text}");
        assert!(
            text.contains("at the pace of the last day it ends"),
            "{text}"
        );
        assert!(p.none_more(&own(), now));
        assert!(!p.spent(&own(), now));
        let until = p.until(&own(), now).unwrap();
        assert_eq!((until.window.as_str(), until.lasts), ("week", false));
        assert_eq!(hours(until.at - now).round(), 50.0);
    }

    #[test]
    fn a_slow_pace_carries_more() {
        // 0.2% an hour with 2 at work, 0.1% each: 78% over 100 hours carry 7.8.
        let (p, now) = watched(10, 2, 20.0, 0.2);
        let text = p.text(&own(), now);
        assert!(text.contains("carries 5 more (22% used"), "{text}");
        assert!(!p.none_more(&own(), now));
        assert_eq!(p.until(&own(), now), None);
    }

    /// 0.45% an hour with 3 at work, 0.15% each: 55% over 100 hours carry 3.7. They last until the
    /// reset, one more does not.
    #[test]
    fn a_quota_just_enough_for_those_at_work_names_the_reset_and_no_day_after_it() {
        let (p, now) = watched(10, 3, 40.5, 0.45);
        assert!(p.none_more(&own(), now));
        let until = p.until(&own(), now).unwrap();
        assert!(until.lasts);
        assert_eq!(until.at - now, Duration::hours(100));
    }

    #[test]
    fn what_is_not_known_is_said_so_and_is_neither_room_nor_spent() {
        let (p, now) = watched(1, 3, 40.0, 1.0);
        let text = p.text(&own(), now);
        assert!(text.contains("is not known yet (41% used"), "{text}");
        let none = Pace::default();
        assert_eq!(none.text(&own(), now), "the quota is not known");
        assert!(!none.spent(&own(), now) && !none.none_more(&own(), now));
        // A reading of two days ago says nothing, however full it was.
        let (p, now) = watched(10, 3, 90.0, 0.5);
        assert!(p.spent(&own(), now));
        let later = now + Duration::days(2);
        assert!(!p.spent(&own(), later));
        assert!(p.text(&own(), later).contains("is not known now"));
    }

    #[test]
    fn another_account_with_room_is_named_and_ends_the_silence() {
        let (mut p, now) = watched(10, 3, 90.0, 0.5);
        assert!(p.spent(&own(), now));
        let mut other = p.accounts["h:claude"].clone();
        other.used = 30.0;
        p.accounts.insert("h:codex".into(), other);
        assert!(!p.spent(&own(), now));
        let text = p.text(&own(), now);
        assert!(text.contains("codex on h has 70% left"), "{text}");
    }
}
