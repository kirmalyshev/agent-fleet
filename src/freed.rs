//! How much disk space the fleet cleared (#1715), read off the log: the answers to retires and
//! the sweeps' one-line notices, which give their sizes as text. Pure, like the reducer: no I/O,
//! no clock. A `Tally` only grows, so a reader adds what the log got since it last looked.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{ActorKind, Body, Event, Known};
use crate::retire::UNSHARED;

/// The event types a `Tally` reads: a reader of the log asks for these and no others.
pub const TYPES: [&str; 2] = ["retire.result", "msg.sent"];

/// What one record says it freed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Said {
    pub bytes: u64,
    /// False for a record from before files held by a hard link elsewhere were left out: its
    /// number is a little too high.
    pub unshared: bool,
}

/// The one reader of the freed sizes written as text. A retire's answer names one size for each
/// kind of thing it removed, all of them counted; a sweep's notice gives its total first, and
/// what follows is already in it.
fn said(text: &str, sweep: bool) -> Option<Said> {
    let text = if sweep {
        let after = text.strip_prefix("disk sweep (")?.split_once("): ")?.1;
        after.split(['\n', ';']).next()?
    } else {
        text
    };
    let mut bytes = 0;
    let mut found = false;
    for after in text.split("freed ").skip(1) {
        let mut words = after.split([' ', ')', ';', ',', '\n']);
        let (Some(n), Some(unit)) = (words.next(), words.next()) else {
            continue;
        };
        let unit = match unit {
            "B" => 1.0,
            "KB" => 1e3,
            "MB" => 1e6,
            "GB" => 1e9,
            _ => continue,
        };
        let Ok(n) = n.parse::<f64>() else { continue };
        bytes += (n * unit).round() as u64;
        found = true;
    }
    found.then(|| Said {
        bytes,
        unshared: text.contains(UNSHARED),
    })
}

/// The record `e` carries, and whether it is a sweep's. Only a host's own words count: a tell
/// that quotes a notice, and a notice relayed late (it starts with `[`), do not.
fn record(e: &Event) -> Option<(Said, bool)> {
    if e.actor.kind != ActorKind::Host {
        return None;
    }
    match &e.body {
        Body::Known(Known::RetireResult(r)) if r.ok => said(&r.text, false).map(|s| (s, false)),
        Body::Known(Known::MsgSent(m)) => said(&m.text, true).map(|s| (s, true)),
        _ => None,
    }
}

/// One UTC day.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Day {
    /// Bytes of the trees retires removed.
    pub retired: u64,
    /// Bytes the disk sweeps removed.
    pub swept: u64,
}

/// What the cleanups of one day freed, for one machine, repository and way of cleaning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cut {
    pub day: NaiveDate,
    /// The host that wrote the records.
    pub host: String,
    /// Read off the path a retire's answer names; absent where the record names none.
    pub repo: Option<String>,
    /// True for a disk sweep's notice, false for a retire.
    pub swept: bool,
    pub bytes: u64,
    pub cleanups: u64,
    /// The largest one cleanup among them.
    pub largest: u64,
}

/// The repository of the tree a retire's answer says it removed, by where the tree stood:
/// `.herdr/worktrees/<repo>/<tree>`, `<repo>/.claude/worktrees/<tree>` or
/// `<repo>/.worktrees/<tree>`. Another place names none: nothing is guessed.
fn repo_of(text: &str) -> Option<&str> {
    let path = text.split_once("retired ")?.1;
    let path = path.split([' ', ';', '\n']).next()?;
    let parts: Vec<&str> = path.split('/').collect();
    (1..parts.len().saturating_sub(1))
        .find_map(|i| match (parts[i - 1], parts[i]) {
            (".herdr", "worktrees") if i + 2 < parts.len() => Some(parts[i + 1]),
            (repo, ".worktrees") => Some(repo),
            (".claude", "worktrees") => i.checked_sub(2).map(|r| parts[r]),
            _ => None,
        })
        .filter(|repo| !repo.is_empty())
}

type CutKey = (NaiveDate, String, Option<String>, bool);

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Tally {
    /// Bytes, cleanups and the largest one, by cut.
    cuts: BTreeMap<CutKey, (u64, u64, u64)>,
    since: Option<DateTime<Utc>>,
    cleanups: u64,
    high: u64,
}

impl Tally {
    pub fn add(&mut self, e: &Event) {
        let Some((said, sweep)) = record(e) else {
            return;
        };
        // A cleanup is one that freed something.
        if said.bytes == 0 {
            return;
        }
        self.since = Some(self.since.map_or(e.ts, |s| s.min(e.ts)));
        self.cleanups += 1;
        if !said.unshared {
            self.high += said.bytes;
        }
        let repo = match &e.body {
            Body::Known(Known::RetireResult(r)) => repo_of(&r.text).map(String::from),
            _ => None,
        };
        let host = e
            .actor
            .id
            .strip_prefix("host:")
            .unwrap_or(&e.actor.id)
            .to_string();
        let key = (e.ts.date_naive(), host, repo, sweep);
        let cut = self.cuts.entry(key).or_default();
        cut.0 += said.bytes;
        cut.1 += 1;
        cut.2 = cut.2.max(said.bytes);
    }

    pub fn report(&self, now: DateTime<Utc>) -> Report {
        let mut by_day: BTreeMap<NaiveDate, Day> = BTreeMap::new();
        let cuts: Vec<Cut> = self
            .cuts
            .iter()
            .map(|((day, host, repo, swept), &(bytes, cleanups, largest))| {
                let d = by_day.entry(*day).or_default();
                *(if *swept { &mut d.swept } else { &mut d.retired }) += bytes;
                Cut {
                    day: *day,
                    host: host.clone(),
                    repo: repo.clone(),
                    swept: *swept,
                    bytes,
                    cleanups,
                    largest,
                }
            })
            .collect();
        let retired: u64 = by_day.values().map(|d| d.retired).sum();
        let swept: u64 = by_day.values().map(|d| d.swept).sum();
        let total = retired + swept;
        // Both ends count: what began today is one day.
        let days = self.since.map_or(0, |s| {
            (now.date_naive() - s.date_naive()).num_days().max(0) as u64 + 1
        });
        Report {
            since: self.since,
            total,
            retired,
            swept,
            high: self.high,
            cleanups: self.cleanups,
            per_cleanup: total.checked_div(self.cleanups).unwrap_or(0),
            days,
            per_day: total.checked_div(days).unwrap_or(0),
            by_day,
            cuts,
        }
    }
}

/// `GET /disk` and `agent-fleet stats --disk`. Sizes are bytes; 1 GB is 10^9.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// The first record with a size; absent when the log has none.
    pub since: Option<DateTime<Utc>>,
    pub total: u64,
    /// Of `total`: worktrees removed by retire.
    pub retired: u64,
    /// Of `total`: removed by disk sweeps.
    pub swept: u64,
    /// Of `total`: counted with files a hard link elsewhere still held, so a little too high.
    pub high: u64,
    pub cleanups: u64,
    pub per_cleanup: u64,
    /// UTC days from `since` to now, both counted.
    pub days: u64,
    pub per_day: u64,
    /// The days something was freed.
    pub by_day: BTreeMap<NaiveDate, Day>,
    /// The same bytes by day, machine, repository and way; empty from a hub from before.
    #[serde(default)]
    pub cuts: Vec<Cut>,
}

pub fn render(r: &Report) -> String {
    let size = crate::scan::bytes;
    let Some(since) = r.since else {
        return "nothing on record: no retire or disk sweep has freed space yet\n".into();
    };
    let mut out = format!(
        "freed {} since {}\n  removed worktrees {}\n  disk sweeps {}\n{} cleanups, {} each; {} days, {} a day\n",
        size(r.total),
        since.format("%Y-%m-%d"),
        size(r.retired),
        size(r.swept),
        r.cleanups,
        size(r.per_cleanup),
        r.days,
        size(r.per_day),
    );
    if r.high > 0 {
        out.push_str(&format!(
            "{} of it was counted with files a package cache still held: a little too high\n",
            size(r.high)
        ));
    }
    out.push_str("\nday         worktrees  sweeps\n");
    for (day, d) in &r.by_day {
        out.push_str(&format!(
            "{day}  {:>9}  {}\n",
            size(d.retired),
            size(d.swept)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every form the log holds, and the forms this binary writes.
    #[test]
    fn said_reads_each_real_form() {
        let retire = |t| said(t, false).map(|s| (s.bytes, s.unshared));
        assert_eq!(
            retire("retired /w/a (freed 2.1 GB)"),
            Some((2_100_000_000, false))
        );
        assert_eq!(
            retire("retired /w/a (stopped 12 TERM, 34 KILL; freed 218.6 MB)"),
            Some((218_600_000, false))
        );
        assert_eq!(
            retire("retired /w/a (freed 1.8 GB unshared)"),
            Some((1_800_000_000, true))
        );
        assert_eq!(
            retire(
                "retired /w/a (freed 1.0 GB unshared; cache freed 3.0 MB unshared; worktrees taken: /w/b (freed 2.0 KB unshared); transcripts freed 120 B unshared)"
            ),
            Some((1_003_002_120, true))
        );
        assert_eq!(retire("retired /w/a"), None);
        assert_eq!(
            retire("tree still on disk after its removal: /w/a (4.6 GB)"),
            None
        );

        let sweep = |t| said(t, true).map(|s| (s.bytes, s.unshared));
        assert_eq!(
            sweep("disk sweep (interval): freed 4.5 GB"),
            Some((4_500_000_000, false))
        );
        assert_eq!(
            sweep(
                "disk sweep (disk pressure): freed 3.5 GB unshared; top items: kept /w/a (4.7 GB): unpushed"
            ),
            Some((3_500_000_000, true))
        );
        assert_eq!(
            sweep("disk sweep (interval): freed 0.0 GB\nremoved /w/r (0.0 GB) (freed 9.1 MB)"),
            Some((0, false))
        );
        assert_eq!(
            sweep("disk sweep (agent:h/s/dv-1 retired): freed 1.3 GB"),
            Some((1_300_000_000, false))
        );
        assert_eq!(
            sweep("[expired, queued 89h ago] disk sweep (interval): freed 4.5 GB"),
            None
        );
        assert_eq!(sweep("disk sweep problem at uv cache: freed 1.0 GB"), None);
        assert_eq!(sweep("retired /w/a (freed 1.8 GB)"), None);
    }

    fn event(actor: &str, at: &str, body: serde_json::Value) -> Event {
        let kind = actor.split(':').next().unwrap();
        let mut e = body;
        e["id"] = "01J0000000000000000000000A".into();
        e["v"] = 1.into();
        e["ts"] = at.into();
        e["actor"] = serde_json::json!({ "kind": kind, "id": actor });
        e["project"] = "p".into();
        serde_json::from_value(e).unwrap()
    }

    fn answer(ok: bool, text: &str) -> serde_json::Value {
        serde_json::json!({ "type": "retire.result",
            "data": { "agent": "agent:h/s/a", "ok": ok, "text": text } })
    }

    fn notice(text: &str) -> serde_json::Value {
        serde_json::json!({ "type": "msg.sent",
            "data": { "to": "coordinator", "kind": "INFO", "ref": "disk-sweep",
                      "text": text } })
    }

    #[test]
    fn a_retired_trees_repository_is_read_off_its_path_or_not_at_all() {
        assert_eq!(
            repo_of("retired /w/.herdr/worktrees/shop/s-1 (freed 1 B)"),
            Some("shop")
        );
        assert_eq!(
            repo_of("retired /w/shop/.claude/worktrees/a1"),
            Some("shop")
        );
        assert_eq!(
            repo_of("retired /w/shop/.worktrees/a1; worktrees taken: x"),
            Some("shop")
        );
        assert_eq!(repo_of("retired /w/.herdr/worktrees/s-1 (freed 1 B)"), None);
        assert_eq!(repo_of("retired /w/trees/a1 (freed 1 B)"), None);
        assert_eq!(repo_of("disk sweep (interval): freed 1.0 GB"), None);
    }

    #[test]
    fn a_tally_counts_hosts_records_by_day_and_kind() {
        let mut t = Tally::default();
        for e in [
            event(
                "host:h",
                "2026-03-02T23:00:00Z",
                answer(true, "retired /w/a (freed 2.0 GB)"),
            ),
            event(
                "host:h",
                "2026-03-04T01:00:00Z",
                notice("disk sweep (interval): freed 1.0 GB unshared"),
            ),
            // Not counted: a refusal, an agent quoting a notice, and a sweep that freed nothing.
            event(
                "host:h",
                "2026-03-04T02:00:00Z",
                answer(false, "refused (freed 9.0 GB)"),
            ),
            event(
                "agent:h/s/a",
                "2026-03-04T02:00:00Z",
                notice("disk sweep (interval): freed 9.0 GB"),
            ),
            event(
                "host:h",
                "2026-03-04T03:00:00Z",
                notice("disk sweep (interval): freed 0.0 GB"),
            ),
        ] {
            t.add(&e);
        }
        let r = t.report("2026-03-05T12:00:00Z".parse().unwrap());
        assert_eq!(
            (r.total, r.retired, r.swept),
            (3_000_000_000, 2_000_000_000, 1_000_000_000)
        );
        assert_eq!(r.high, 2_000_000_000);
        assert_eq!((r.cleanups, r.per_cleanup), (2, 1_500_000_000));
        assert_eq!((r.days, r.per_day), (4, 750_000_000));
        assert_eq!(r.by_day.len(), 2);
        let cuts: Vec<_> = r
            .cuts
            .iter()
            .map(|c| (c.host.as_str(), c.swept, c.bytes, c.cleanups, c.largest))
            .collect();
        assert_eq!(
            cuts,
            [
                ("h", false, 2_000_000_000, 1, 2_000_000_000),
                ("h", true, 1_000_000_000, 1, 1_000_000_000),
            ]
        );
        let text = render(&r);
        assert!(
            text.starts_with("freed 3.0 GB since 2026-03-02\n"),
            "{text}"
        );
        assert!(text.contains("2.0 GB of it was counted"), "{text}");
        assert_eq!(
            render(&Tally::default().report(Utc::now())),
            "nothing on record: no retire or disk sweep has freed space yet\n"
        );
    }
}
