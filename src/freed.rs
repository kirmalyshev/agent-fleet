//! How much disk space the fleet cleared (#1715), read off the log: the answers to retires and
//! the sweeps' one-line notices, which give their sizes as text. Pure, like the reducer: no I/O,
//! no clock. A `Tally` only grows, so a reader adds what the log got since it last looked.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{ActorKind, Body, Event, FreedKinds, Known};

/// Follows a freed size that leaves out files a hard link outside what was removed still holds
/// (#1343). A record without it was measured with those files counted.
pub const UNSHARED: &str = "unshared";

/// Before a size, `measured=<bytes>` after it: that many bytes were counted as the disk blocks
/// that came free, on a filesystem where no clone shares them (#2102).
pub const MEASURED: &str = "measured=";

/// An answer to a retire from before `MEASURED` counted its tree's blocks too, off a Mac: it is
/// measured until this day. From it on only a marked record is.
fn unmarked_until() -> DateTime<Utc> {
    NaiveDate::from_ymd_opt(2027, 1, 1)
        .unwrap_or_default()
        .and_time(chrono::NaiveTime::MIN)
        .and_utc()
}

/// The event types a `Tally` reads: a reader of the log asks for these and no others.
pub const TYPES: [&str; 3] = ["retire.result", "msg.sent", "disk.freed"];

/// What one record says it freed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Said {
    pub bytes: u64,
    /// False for a record from before files held by a hard link elsewhere were left out: its
    /// number counts them too, and less space was really freed.
    pub unshared: bool,
    /// How far `bytes` may be from what was measured, by the digits the sizes are written with.
    pub rounding: u64,
    /// The bytes it says were measured, exactly; `None` for a record that says nothing of it.
    pub measured: Option<u64>,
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
    let mut rounding = 0;
    let mut found = false;
    let mut measured = None;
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
        let decimals = n.split_once('.').map_or(0, |(_, d)| d.len() as i32);
        let Ok(n) = n.parse::<f64>() else { continue };
        rounding += (unit * 10f64.powi(-decimals) / 2.0).round() as u64;
        bytes += (n * unit).round() as u64;
        found = true;
        // It follows the size and `UNSHARED`.
        if let Some(b) = words
            .take(2)
            .find_map(|w| w.strip_prefix(MEASURED)?.parse::<u64>().ok())
        {
            *measured.get_or_insert(0) += b;
        }
    }
    found.then(|| Said {
        bytes,
        unshared: text.contains(UNSHARED),
        rounding,
        measured,
    })
}

/// The first size of a retire's answer when it is the removed tree's, the one size an answer
/// from before `MEASURED` gave in blocks.
fn tree_of(text: &str) -> Option<Said> {
    let (before, after) = text.split_once("freed ")?;
    if before.ends_with("cache ")
        || before.ends_with("transcripts ")
        || before.contains("worktrees taken: ")
    {
        return None;
    }
    let size = after.split([')', ';']).next()?;
    said(&format!("freed {size}"), false)
}

/// What a sweep's notice says it freed; `None` for any other text.
pub fn said_by_notice(text: &str) -> Option<u64> {
    said(text, true).map(|s| s.bytes)
}

/// What a retire's answer says it freed.
pub fn said_by_answer(text: &str) -> Option<u64> {
    said(text, false).map(|s| s.bytes)
}

/// What a retire's answer says was measured, exactly; `None` where nothing was, as on a Mac.
pub fn measured_by_answer(text: &str) -> Option<u64> {
    said(text, false)?.measured.filter(|bytes| *bytes > 0)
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
    /// The records that freed something; 0 from a hub from before.
    #[serde(default)]
    pub cleanups: u64,
    /// Of `cleanups`, those counted with shared files. A count the cuts do not give: a cleanup
    /// of two repositories is in two of them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub high_cleanups: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// What a `disk.freed` says the bytes were.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    WorktreeFiles,
    BuildOutput,
    Packages,
    Caches,
    Temporary,
    Transcripts,
}

fn by_kind(k: FreedKinds) -> [(Kind, u64); 6] {
    [
        (Kind::WorktreeFiles, k.worktree_files),
        (Kind::BuildOutput, k.build_output),
        (Kind::Packages, k.packages),
        (Kind::Caches, k.caches),
        (Kind::Temporary, k.temporary),
        (Kind::Transcripts, k.transcripts),
    ]
}

/// Bytes, how many cleanups they came from and the largest of them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sum {
    pub bytes: u64,
    pub cleanups: u64,
    pub largest: u64,
}

impl Sum {
    fn add(&mut self, bytes: u64) {
        self.bytes += bytes;
        self.cleanups += 1;
        self.largest = self.largest.max(bytes);
    }
}

/// What the cleanups of one day freed, for one machine, repository and way of cleaning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cut {
    pub day: NaiveDate,
    /// The host that wrote the records.
    pub host: String,
    /// The one a `disk.freed` names, else the one read off the path a retire's answer names;
    /// absent where neither names one.
    pub repo: Option<String>,
    /// True for a disk sweep's notice, false for a retire.
    pub swept: bool,
    /// True for what was counted with files a hard link elsewhere still held (no `unshared` in
    /// the record): less was really freed. A cut of its own, so the exact ones add up alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub high: bool,
    // lint-allow(wire): `Report` is read without `deny_unknown_fields`, and the three fields
    // flattened here are the same names a hub from before wrote on the cut itself.
    #[serde(flatten)]
    pub sum: Sum,
    /// `sum.bytes` by kind, as far as `disk.freed` records name it: the rest is in none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kinds: BTreeMap<Kind, Sum>,
    /// Of `sum.bytes`, what no `disk.freed` accounts for. What `kinds` leaves of a detailed
    /// record within the rounding of its written size is not in it. Absent from a hub from before.
    #[serde(default)]
    pub unrecorded: Option<u64>,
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

/// One record that freed something.
#[derive(Debug, Clone, PartialEq)]
struct Record {
    id: String,
    at: DateTime<Utc>,
    host: String,
    /// Off its own text.
    repo: Option<String>,
    swept: bool,
    said: Said,
    /// `tree_of` the answer.
    tree: Option<Said>,
}

/// What one record freed in one repository.
#[derive(Debug, Default)]
struct Part {
    bytes: u64,
    kinds: BTreeMap<Kind, u64>,
    unrecorded: u64,
}

type Parts = BTreeMap<Option<String>, Part>;

/// One `disk.freed`.
#[derive(Debug, Clone, PartialEq)]
struct Detail {
    host: String,
    repo: Option<String>,
    bytes: FreedKinds,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Tally {
    records: Vec<Record>,
    /// By the id of the record they detail; put together with it at each report, so the order
    /// the two arrived in does not matter.
    details: HashMap<String, Vec<Detail>>,
    /// The hosts whose retires name a path under `/Users/`.
    macs: BTreeSet<String>,
}

impl Tally {
    pub fn add(&mut self, e: &Event) {
        if let Body::Known(Known::DiskFreed(d)) = &e.body {
            // Only the host it names details what it freed.
            if e.actor.kind == ActorKind::Host
                && e.actor.id == format!("host:{}", d.host)
                && let Some(re) = &e.re
            {
                self.details.entry(re.clone()).or_default().push(Detail {
                    host: d.host.clone(),
                    repo: d.repo.clone(),
                    bytes: d.bytes,
                });
            }
            return;
        }
        let host = e.actor.id.strip_prefix("host:").unwrap_or(&e.actor.id);
        if e.actor.kind == ActorKind::Host
            && let Body::Known(Known::RetireResult(r)) = &e.body
            && r.text.contains(" /Users/")
        {
            self.macs.insert(host.to_string());
        }
        let Some((said, swept)) = record(e) else {
            return;
        };
        // A cleanup is one that freed something.
        if said.bytes == 0 {
            return;
        }
        let (repo, tree) = match &e.body {
            Body::Known(Known::RetireResult(r)) => {
                (repo_of(&r.text).map(String::from), tree_of(&r.text))
            }
            _ => (None, None),
        };
        self.records.push(Record {
            id: e.id.clone(),
            at: e.ts,
            host: host.to_string(),
            repo,
            swept,
            said,
            tree,
        });
    }

    /// What `record` freed, by repository and kind. Its details never say more than the record
    /// did; what they leave is the record's own repository and no kind.
    fn parts(&self, record: &Record) -> Parts {
        let mut left = record.said.bytes;
        let mut parts = Parts::new();
        let details = self.details.get(&record.id).into_iter().flatten();
        for detail in details.filter(|d| d.host == record.host) {
            let repo = detail.repo.clone().or_else(|| record.repo.clone());
            for (kind, bytes) in by_kind(detail.bytes) {
                let bytes = bytes.min(left);
                if bytes == 0 {
                    continue;
                }
                left -= bytes;
                let part = parts.entry(repo.clone()).or_default();
                part.bytes += bytes;
                *part.kinds.entry(kind).or_default() += bytes;
            }
        }
        if left > 0 {
            let rounded = !parts.is_empty() && left <= record.said.rounding;
            let part = parts.entry(record.repo.clone()).or_default();
            part.bytes += left;
            if !rounded {
                part.unrecorded += left;
            }
        }
        parts
    }

    /// `record` with only what of it was measured; `None` when nothing was.
    fn measured(&self, record: &Record) -> Option<Record> {
        let said = match record.said.measured {
            Some(bytes) => Said {
                bytes,
                ..record.said
            },
            None if record.swept
                || record.at >= unmarked_until()
                || self.macs.contains(&record.host) =>
            {
                return None;
            }
            None => record.tree.filter(|t| t.unshared)?,
        };
        (said.bytes > 0).then(|| Record {
            said,
            ..record.clone()
        })
    }

    pub fn report(&self, now: DateTime<Utc>) -> Report {
        let measured: Vec<Record> = self
            .records
            .iter()
            .filter_map(|r| self.measured(r))
            .collect();
        let mut mac_cleanups = BTreeMap::new();
        for r in &self.records {
            if self.macs.contains(&r.host) && self.measured(r).is_none() {
                *mac_cleanups.entry(r.at.date_naive()).or_default() += 1;
            }
        }
        Report {
            measured: Some(Box::new(self.report_of(&measured, now))),
            mac_cleanups,
            ..self.report_of(&self.records, now)
        }
    }

    fn report_of(&self, records: &[Record], now: DateTime<Utc>) -> Report {
        let mut by_day: BTreeMap<NaiveDate, Day> = BTreeMap::new();
        let mut cuts: BTreeMap<_, Cut> = BTreeMap::new();
        let mut high = 0;
        for record in records {
            let day = record.at.date_naive();
            let total = by_day.entry(day).or_default();
            *(if record.swept {
                &mut total.swept
            } else {
                &mut total.retired
            }) += record.said.bytes;
            total.cleanups += 1;
            let shared = !record.said.unshared;
            if shared {
                high += record.said.bytes;
                total.high_cleanups += 1;
            }
            for (repo, part) in self.parts(record) {
                let key = (day, record.host.clone(), repo.clone(), record.swept, shared);
                let cut = cuts.entry(key).or_insert_with(|| Cut {
                    day,
                    host: record.host.clone(),
                    repo,
                    swept: record.swept,
                    high: shared,
                    sum: Sum::default(),
                    kinds: BTreeMap::new(),
                    unrecorded: Some(0),
                });
                cut.sum.add(part.bytes);
                *cut.unrecorded.get_or_insert(0) += part.unrecorded;
                for (kind, bytes) in part.kinds {
                    cut.kinds.entry(kind).or_default().add(bytes);
                }
            }
        }
        let since = records.iter().map(|r| r.at).min();
        let cleanups = records.len() as u64;
        let retired: u64 = by_day.values().map(|d| d.retired).sum();
        let swept: u64 = by_day.values().map(|d| d.swept).sum();
        let total = retired + swept;
        // Both ends count: what began today is one day.
        let days = since.map_or(0, |s| {
            (now.date_naive() - s.date_naive()).num_days().max(0) as u64 + 1
        });
        Report {
            since,
            total,
            retired,
            swept,
            high,
            cleanups,
            per_cleanup: total.checked_div(cleanups).unwrap_or(0),
            days,
            per_day: total.checked_div(days).unwrap_or(0),
            by_day,
            cuts: cuts.into_values().collect(),
            measured: None,
            mac_cleanups: BTreeMap::new(),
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
    /// Of `total`: counted with files a hard link elsewhere still held: the space really freed is lower.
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
    /// The same report of only the measured bytes (#2102), which is what a reader shows: every
    /// field above takes each size as written. Absent from a hub from before, and inside itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured: Option<Box<Report>>,
    /// The cleanups of Macs that nothing measured, by day.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mac_cleanups: BTreeMap<NaiveDate, u64>,
}

/// Bytes as the card writes them: whole from 10 GB on, since each record is rounded.
fn size(bytes: u64) -> String {
    if bytes >= 10_000_000_000 {
        format!("{:.0} GB", bytes as f64 / 1e9)
    } else {
        crate::scan::bytes(bytes)
    }
}

/// One period of the measured report, as the board's card has it (#1995).
#[derive(Debug, Default)]
struct Span {
    retired: u64,
    swept: u64,
    cleanups: u64,
    days: u64,
}

/// The last `last` UTC days of `r` with today, or all of them.
fn span(r: &Report, since: NaiveDate, last: Option<u64>) -> Span {
    let today = since + chrono::Days::new(r.days.saturating_sub(1));
    let start = last.map_or(since, |n| since.max(today - chrono::Days::new(n - 1)));
    let mut out = Span::default();
    for (_, d) in r.by_day.range(start..) {
        out.retired += d.retired;
        out.swept += d.swept;
        out.cleanups += d.cleanups;
    }
    out.days = (today - start).num_days().max(-1).saturating_add(1) as u64;
    out
}

/// The three periods side by side.
fn periods(r: &Report, since: NaiveDate) -> String {
    let spans = [
        ("7 days", Some(7)),
        ("30 days", Some(30)),
        ("all time", None),
    ]
    .map(|(name, last)| (name, span(r, since, last)));
    let mut out = format!("measured, by UTC days, since {since}\n");
    for (name, s) in &spans {
        out.push_str(&format!("  {name:<8}  {}\n", size(s.retired + s.swept)));
    }
    out.push_str("\n                      7 days   30 days  all time\n");
    let mut row = |name: &str, of: &dyn Fn(&Span) -> String| {
        out.push_str(&format!("{name:<19}"));
        for (_, s) in &spans {
            out.push_str(&format!("{:>10}", of(s)));
        }
        out.push('\n');
    };
    row("removed worktrees", &|s| size(s.retired));
    row("disk sweeps", &|s| size(s.swept));
    row("cleanups", &|s| s.cleanups.to_string());
    row("per cleanup", &|s| {
        size((s.retired + s.swept).checked_div(s.cleanups).unwrap_or(0))
    });
    row("days", &|s| s.days.to_string());
    row("per day", &|s| {
        size((s.retired + s.swept).checked_div(s.days).unwrap_or(0))
    });
    out.push_str("\nday         worktrees     sweeps\n");
    for (day, d) in &r.by_day {
        out.push_str(&format!(
            "{day}  {:>9}  {:>9}\n",
            size(d.retired),
            size(d.swept)
        ));
    }
    out
}

/// The cleanups by whether their size is in the measured sum, of all time; `None` when all are.
fn not_counted(r: &Report, since: NaiveDate) -> Option<String> {
    let counted = r.measured.as_ref().map_or(0, |m| m.cleanups);
    let macs: u64 = r.mac_cleanups.values().sum();
    let rest = r.cleanups.saturating_sub(counted + macs);
    if macs + rest == 0 {
        return None;
    }
    let parts: Vec<String> = [
        (counted, "with a measured size"),
        (macs, "on a Mac, where sizes cannot be measured yet"),
        (rest, "not measured exactly"),
    ]
    .iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, said)| format!("{n} {said}"))
    .collect();
    let counts = if counted > 0 {
        "Only the first are counted here."
    } else {
        "None are counted here."
    };
    Some(format!(
        "{} cleanups since {since}: {}. {counts}",
        r.cleanups,
        parts.join(", ")
    ))
}

pub fn render(r: &Report) -> String {
    let Some(since) = r.since.map(|s| s.date_naive()) else {
        return "nothing on record: no retire or disk sweep has freed space yet\n".into();
    };
    let Some(measured) = &r.measured else {
        return "this hub is from before it said which sizes were measured: update it\n".into();
    };
    let from = measured.since.map(|s| s.date_naive());
    let mut out = match from {
        Some(from) => periods(measured, from),
        None => "no size was measured yet\n".into(),
    };
    if let Some(line) = not_counted(r, since) {
        out.push_str(&format!("\n{line}\n"));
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

    /// The details name the repository and kind of what the record says was freed, and no more.
    #[test]
    fn disk_freed_splits_its_record_and_never_adds_to_it() {
        let detail = |host: &str, repo: Option<&str>, kinds: serde_json::Value, re: &str| {
            let mut e = event(
                &format!("host:{host}"),
                "2026-03-02T23:00:01Z",
                serde_json::json!({ "type": "disk.freed",
                    "data": { "host": host, "repo": repo, "bytes": kinds } }),
            );
            e.re = Some(re.into());
            e
        };
        let mut record = event(
            "host:h",
            "2026-03-02T23:00:00Z",
            answer(true, "retired /w/.herdr/worktrees/shop/s-1 (freed 10.0 GB)"),
        );
        record.id = "r1".into();
        let mut t = Tally::default();
        // Before its record, from another host, and of another record.
        t.add(&detail(
            "h",
            None,
            serde_json::json!({"build_output": 6_000_000_000u64}),
            "r1",
        ));
        t.add(&detail(
            "g",
            None,
            serde_json::json!({"caches": 1_000_000_000u64}),
            "r1",
        ));
        t.add(&detail(
            "h",
            None,
            serde_json::json!({"caches": 1_000_000_000u64}),
            "r2",
        ));
        t.add(&record);
        t.add(&detail(
            "h",
            Some("docs"),
            serde_json::json!({"packages": 9_000_000_000u64}),
            "r1",
        ));
        let r = t.report("2026-03-02T23:30:00Z".parse().unwrap());
        assert_eq!((r.total, r.cleanups), (10_000_000_000, 1));
        let cuts: Vec<_> = r
            .cuts
            .iter()
            .map(|c| {
                let kinds: Vec<_> = c.kinds.iter().map(|(k, s)| (*k, s.bytes)).collect();
                (c.repo.as_deref(), c.sum.bytes, kinds)
            })
            .collect();
        assert_eq!(
            cuts,
            [
                (
                    Some("docs"),
                    4_000_000_000,
                    vec![(Kind::Packages, 4_000_000_000)]
                ),
                (
                    Some("shop"),
                    6_000_000_000,
                    vec![(Kind::BuildOutput, 6_000_000_000)]
                ),
            ]
        );
        assert_eq!(r.by_day.values().next().unwrap().cleanups, 1);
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
            .map(|c| {
                (
                    c.host.as_str(),
                    c.swept,
                    c.sum.bytes,
                    c.sum.cleanups,
                    c.sum.largest,
                )
            })
            .collect();
        assert_eq!(
            cuts,
            [
                ("h", false, 2_000_000_000, 1, 2_000_000_000),
                ("h", true, 1_000_000_000, 1, 1_000_000_000),
            ]
        );
        // Its one answer from before counted shared files, and a sweep needs the marker.
        let text = render(&r);
        assert_eq!(
            text,
            "no size was measured yet\n\n2 cleanups since 2026-03-02: 2 not measured exactly. None are counted here.\n"
        );
        // A hub from before says nothing of what was measured.
        let mut old = r.clone();
        old.measured = None;
        assert!(render(&old).starts_with("this hub is from before"));
        assert_eq!(
            render(&Tally::default().report(Utc::now())),
            "nothing on record: no retire or disk sweep has freed space yet\n"
        );
    }

    /// What this binary writes is read back: the measured bytes are the sweep's own, not its
    /// total, and a retire's are the sum of its parts'.
    #[test]
    fn the_marker_this_binary_writes_is_read() {
        let rep = crate::sweep::Report {
            freed: 3_000_000_000,
            measured: 1_234_567_891,
            ..Default::default()
        };
        for text in [rep.notice("daily"), rep.text("daily")] {
            assert_eq!(
                said(&text, true).and_then(|s| s.measured),
                Some(1_234_567_891),
                "{text}"
            );
        }
        let clean = crate::retire::Clean {
            freed: Some(14_200_000_000),
            measured: 14_213_456_789,
            cache_freed: 2_000_000,
            cache_measured: 0,
            transcripts_freed: 5_000,
            transcripts_measured: 4_096,
            ..Default::default()
        };
        let text = format!("retired /w ({})", clean.text());
        assert_eq!(
            said(&text, false).and_then(|s| s.measured),
            Some(14_213_460_885),
            "{text}"
        );
    }

    /// #2102: measured is a marked record's own number, or the tree of an answer from before the
    /// last day, off a Mac; every other size is left out, and a Mac's cleanups are counted apart.
    #[test]
    fn only_a_measured_size_counts() {
        let mut t = Tally::default();
        let tree = "retired /home/u/w (stopped 1 TERM; freed 14.2 GB unshared; cache freed 1.0 GB unshared)";
        for (host, at, body) in [
            ("host:h", "2026-12-24T10:00:00Z", answer(true, tree)),
            (
                "host:h",
                "2026-12-25T10:00:00Z",
                answer(
                    true,
                    "retired /home/u/x (cache freed 3.0 GB unshared; worktrees taken: /w (freed 2.0 GB unshared))",
                ),
            ),
            (
                "host:h",
                "2026-12-25T11:00:00Z",
                notice("disk sweep (daily): freed 1.1 GB unshared"),
            ),
            (
                "host:h",
                "2026-12-26T10:00:00Z",
                notice("disk sweep (daily): freed 1.1 GB unshared measured=900000123"),
            ),
            (
                "host:m",
                "2026-12-24T09:00:00Z",
                answer(true, "retired /Users/u/w (freed 5.0 GB unshared)"),
            ),
            (
                "host:m",
                "2026-12-24T12:00:00Z",
                notice("disk sweep (daily): freed 4.0 GB unshared measured=0"),
            ),
            // From the last day on, the answer must say so.
            (
                "host:h",
                "2027-01-01T00:00:00Z",
                answer(true, "retired /home/u/y (freed 7.0 GB unshared)"),
            ),
            (
                "host:h",
                "2027-01-01T00:00:01Z",
                answer(
                    true,
                    "retired /home/u/z (freed 6.0 GB unshared measured=6000000001; cache freed 1.0 GB unshared measured=1000000002)",
                ),
            ),
        ] {
            t.add(&event(host, at, body));
        }
        let r = t.report("2027-01-02T00:00:00Z".parse().unwrap());
        assert_eq!(r.cleanups, 8);
        let m = r.measured.as_deref().unwrap();
        assert_eq!(m.total, 14_200_000_000 + 900_000_123 + 7_000_000_003);
        assert_eq!(
            (m.cleanups, m.since),
            (3, Some("2026-12-24T10:00:00Z".parse().unwrap()))
        );
        assert!(
            m.cuts.iter().all(|c| c.host == "h" && !c.high),
            "{:?}",
            m.cuts
        );
        assert_eq!(r.mac_cleanups.values().sum::<u64>(), 2);
        assert!(m.measured.is_none() && m.mac_cleanups.is_empty());
        let text = render(&r);
        assert!(text.contains("  all time  22 GB\n"), "{text}");
        // The unmarked sweep of the 25th is after the first measured day, in the last part.
        assert!(
            text.ends_with("\n8 cleanups since 2026-12-24: 3 with a measured size, 2 on a Mac, where sizes cannot be measured yet, 3 not measured exactly. Only the first are counted here.\n"),
            "{text}"
        );
        assert!(!text.contains("up to"), "{text}");
    }

    /// One day with a cut of each kind, exact and counted with shared files, by a retire and a
    /// sweep: the exact cuts add up to the total less `high`, by day and by repository too, and a
    /// cleanup of two repositories is left out once.
    #[test]
    fn what_was_counted_with_shared_files_is_in_cuts_of_its_own() {
        let mut t = Tally::default();
        for (id, body) in [
            ("a", answer(true, "retired /w/a (freed 7.0 GB)")),
            ("b", answer(true, "retired /w/a (freed 2.0 GB unshared)")),
            ("c", notice("disk sweep (interval): freed 4.0 GB")),
            ("d", notice("disk sweep (interval): freed 1.0 GB unshared")),
        ] {
            let mut e = event("host:h", "2026-03-02T10:00:00Z", body);
            e.id = id.into();
            t.add(&e);
        }
        // The first record freed in two repositories: two cuts, one cleanup.
        let mut detail = event(
            "host:h",
            "2026-03-02T10:00:01Z",
            serde_json::json!({ "type": "disk.freed",
                "data": { "host": "h", "repo": "docs", "bytes": {"caches": 3_000_000_000u64} } }),
        );
        detail.re = Some("a".into());
        t.add(&detail);
        let r = t.report("2026-03-02T23:00:00Z".parse().unwrap());
        let of = |high: bool, swept: bool| -> u64 {
            r.cuts
                .iter()
                .filter(|c| c.high == high && c.swept == swept)
                .map(|c| c.sum.bytes)
                .sum()
        };
        assert_eq!(
            [
                of(false, false),
                of(false, true),
                of(true, false),
                of(true, true)
            ],
            [2_000_000_000, 1_000_000_000, 7_000_000_000, 4_000_000_000]
        );
        assert_eq!(of(false, false) + of(false, true), r.total - r.high);
        let day = r.by_day.values().next().unwrap();
        assert_eq!((day.cleanups, day.high_cleanups), (4, 2));
        // Only the unshared tree of `b` counts as measured: no sweep does without the marker.
        let measured = r.measured.unwrap();
        assert_eq!((measured.total, measured.cleanups), (2_000_000_000, 1));
    }

    /// A detailed notice's rounding is not bytes without a record; what no detail covers is.
    #[test]
    fn unrecorded_leaves_out_the_rounding_of_a_detailed_notice() {
        let notice = said("disk sweep (daily): freed 0.3 GB unshared", true).unwrap();
        assert_eq!((notice.bytes, notice.rounding), (300_000_000, 50_000_000));
        let answer = said("retired /w (freed 12 MB unshared)", false).unwrap();
        assert_eq!(answer.rounding, 500_000);
        let record = |id: &str, bytes| Record {
            id: id.into(),
            at: DateTime::UNIX_EPOCH,
            host: "h".into(),
            repo: None,
            swept: true,
            said: Said {
                bytes,
                unshared: true,
                rounding: 50_000_000,
                measured: None,
            },
            tree: None,
        };
        let detail = Detail {
            host: "h".into(),
            repo: None,
            bytes: FreedKinds {
                build_output: 260_000_000,
                ..Default::default()
            },
        };
        let tally = Tally {
            records: vec![record("a", 300_000_000), record("b", 200_000_000)],
            details: HashMap::from([("a".to_string(), vec![detail])]),
            macs: BTreeSet::new(),
        };
        let cuts = tally.report(DateTime::UNIX_EPOCH).cuts;
        assert_eq!(cuts[0].unrecorded, Some(200_000_000), "{cuts:?}");
    }
}
