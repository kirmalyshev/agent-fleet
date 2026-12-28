//! `agent-fleet stats --per-pr` (#2823 part 17): tells and tokens per merged pull request, per
//! whole UTC day. Pure over the log and the state.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use serde::Serialize;

use crate::event::{Body, COORDINATOR, Event, Known, Level, TellKind, TellRing};
use crate::state::{State, TOKEN_DAYS};
use crate::{did, tokens};

/// One whole UTC day of `stats --per-pr`, or their sum.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct PerPr {
    /// PRs merged, as `stats --did` counts them.
    pub merged: u64,
    /// Every `msg.sent`.
    pub tells: u64,
    /// The tells for information only: `INFO`, `FYI`, `NOTE`, `ACK`.
    pub quiet: u64,
    /// The tells to a lead or the coordinator.
    pub to_leads: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl PerPr {
    fn add(&mut self, o: &PerPr) {
        self.merged += o.merged;
        self.tells += o.tells;
        self.quiet += o.quiet;
        self.to_leads += o.to_leads;
        self.cache_read = self.cache_read.saturating_add(o.cache_read);
        self.output = self.output.saturating_add(o.output);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PerPrReport {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub days: BTreeMap<NaiveDate, PerPr>,
    pub total: PerPr,
    /// Some agent's tokens are not counted whole, so the true numbers are higher.
    pub tokens_partial: bool,
}

/// The `days` whole UTC days before `today`: tells and merged PRs off the whole log, tokens off
/// `state`, which keeps `TOKEN_DAYS` days of them.
pub fn per_pr(events: &[Event], state: &State, today: NaiveDate, days: u64) -> PerPrReport {
    let days = days.clamp(1, TOKEN_DAYS as u64);
    let to = today - chrono::Days::new(1);
    let from = today - chrono::Days::new(days);
    let mut by_day: BTreeMap<NaiveDate, PerPr> = from
        .iter_days()
        .take_while(|d| *d <= to)
        .map(|d| (d, PerPr::default()))
        .collect();
    let mut tally = did::Tally::default();
    let mut leads = BTreeSet::from([COORDINATOR.to_string()]);
    for e in events {
        tally.add(e);
        match &e.body {
            Body::Known(Known::AgentRole(r)) => match r.level {
                Some(Level::Implementer) => {
                    leads.remove(&r.agent);
                }
                Some(_) => {
                    leads.insert(r.agent.clone());
                }
                None => {}
            },
            Body::Known(Known::MsgSent(m)) => {
                if let Some(day) = by_day.get_mut(&e.ts.date_naive()) {
                    day.tells += 1;
                    day.quiet += u64::from(TellKind::parse(&m.kind).ring() == TellRing::Waits);
                    day.to_leads += u64::from(leads.contains(&m.to));
                }
            }
            _ => {}
        }
    }
    let merged = tally
        .report(today.and_time(Default::default()).and_utc())
        .prs;
    for day in merged.iter().filter_map(|p| p.merged) {
        if let Some(day) = by_day.get_mut(&day) {
            day.merged += 1;
        }
    }
    let mut tokens_partial = false;
    for row in tokens::report::report(state, to, days, None).days {
        if let Some(day) = by_day.get_mut(&row.day) {
            day.cache_read = day.cache_read.saturating_add(row.sum.cache_read);
            day.output = day.output.saturating_add(row.sum.output);
            tokens_partial |= !row.sum.partial.is_empty();
        }
    }
    let mut total = PerPr::default();
    by_day.values().for_each(|d| total.add(d));
    PerPrReport {
        from,
        to,
        days: by_day,
        total,
        tokens_partial,
    }
}

pub fn render(r: &PerPrReport) -> String {
    let each = |n: u64, merged: u64| match merged {
        0 => "-".to_string(),
        m => tokens::report::count((n + m / 2) / m),
    };
    let share = |n: u64, of: u64| match of {
        0 => "-".to_string(),
        of => format!("{}%", (n * 100 + of / 2) / of),
    };
    let row = |name: String, d: &PerPr| {
        format!(
            "{name:<10} {:>7} {:>7} {:>8} {:>6} {:>8} {:>13} {:>10}\n",
            d.merged,
            d.tells,
            each(d.tells, d.merged),
            share(d.quiet, d.tells),
            share(d.to_leads, d.tells),
            each(d.cache_read, d.merged),
            each(d.output, d.merged),
        )
    };
    let mut out = format!(
        "per merged pull request, {} to {} (whole UTC days)\n\
         {:<10} {:>7} {:>7} {:>8} {:>6} {:>8} {:>13} {:>10}\n",
        r.from,
        r.to,
        "day",
        "merged",
        "tells",
        "tells/PR",
        "quiet",
        "to leads",
        "cache read/PR",
        "output/PR",
    );
    for (day, d) in &r.days {
        out += &row(day.to_string(), d);
    }
    out += &row("all".to_string(), &r.total);
    out += "quiet: INFO, FYI, NOTE and ACK, as a share of the tells\n";
    if r.tokens_partial {
        out += "tokens are partial, the true number is higher\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope};
    use chrono::{DateTime, Utc};

    fn at(e: Envelope<Known>, ts: DateTime<Utc>) -> Event {
        let mut e = e.into_event();
        e.ts = ts;
        e
    }

    #[test]
    fn per_pr_counts_whole_days_before_today() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        let t = |day: u32| {
            NaiveDate::from_ymd_opt(2026, 12, day)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap()
                .and_utc()
        };
        let agent = |body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/a".into(),
                },
                "p",
                body,
            )
        };
        let tell = |to: &str, kind: &str| {
            agent(Known::MsgSent(
                serde_json::from_value(serde_json::json!({
                    "to": to, "kind": kind, "text": "x", "ref": "o/r#1",
                }))
                .unwrap(),
            ))
        };
        let role = |agent: &str, level: &str| {
            Known::AgentRole(
                serde_json::from_value(serde_json::json!({ "agent": agent, "level": level }))
                    .unwrap(),
            )
        };
        let merged = |pr: u64| {
            agent(Known::MergeDone(
                serde_json::from_value(serde_json::json!({
                    "repo": "o/r", "pr": pr, "sha": "s", "commit": "c",
                }))
                .unwrap(),
            ))
        };
        let events = [
            at(agent(role("agent:h/s/lead", "domain-lead")), t(20)),
            // A name used again by an implementer is no lead any more.
            at(agent(role("agent:h/s/b", "domain-lead")), t(20)),
            at(agent(role("agent:h/s/b", "implementer")), t(21)),
            at(tell("agent:h/s/lead", "INFO"), t(27)),
            at(tell("coordinator", "READY"), t(27)),
            at(tell("agent:h/s/b", "REPORT"), t(27)),
            at(merged(1), t(27)),
            // Today is not a whole day yet.
            at(tell("coordinator", "READY"), t(28)),
            at(merged(2), t(28)),
        ];
        let r = per_pr(&events, &State::default(), today, 2);
        assert_eq!(r.from.to_string(), "2026-12-26");
        assert_eq!(r.to.to_string(), "2026-12-27");
        let want = PerPr {
            merged: 1,
            tells: 3,
            quiet: 1,
            to_leads: 2,
            ..Default::default()
        };
        assert_eq!(r.total, want);
        assert_eq!(r.days[&r.from], PerPr::default());
        let shown = render(&r);
        assert!(
            shown.contains("2026-12-26       0       0        -"),
            "{shown}"
        );
    }
}
