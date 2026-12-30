//! `agent-fleet fold-times <db>` (#3019): what the fold of a log costs, by stretch and by event
//! type. It only reads, asks no hub, and prints counts, times and type names, never a text.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::event::Body;
use crate::state::State;
use crate::store::Store;

const PAGE: usize = 10_000;
const STRETCH: usize = 100_000;
/// Types named in the table of the whole log, and in the line of a stretch.
const SHOWN: (usize, usize) = (15, 3);

#[derive(Default, Clone, Copy)]
struct Cost {
    events: usize,
    took: Duration,
}

type ByType = BTreeMap<&'static str, Cost>;

fn dearest(by: &ByType, n: usize) -> Vec<(&'static str, Cost)> {
    let mut all: Vec<_> = by.iter().map(|(t, c)| (*t, *c)).collect();
    all.sort_by_key(|(_, c)| std::cmp::Reverse(c.took));
    all.truncate(n);
    all
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

/// Folds the log at `db` and writes what it cost to `out`, a line as each stretch ends.
pub fn run(db: &Path, out: &mut impl Write) -> Result<()> {
    let store = Store::open_readonly(db)?;
    let begun = Instant::now();
    let mut state = State::default();
    let (mut all, mut part) = (ByType::new(), ByType::new());
    let (mut events, mut in_part) = (0, 0);
    let (mut read, mut read_all) = (Duration::ZERO, Duration::ZERO);
    let mut last: Option<String> = None;
    writeln!(out, "events up to | read s | fold s | dearest types")?;
    loop {
        let t = Instant::now();
        let page = store.after(last.as_deref(), PAGE)?;
        read += t.elapsed();
        for e in &page {
            let name = match &e.body {
                Body::Known(k) => k.type_name(),
                Body::Unknown(_) => "(unknown)",
            };
            let t = Instant::now();
            state.apply(e);
            let c = part.entry(name).or_default();
            c.events += 1;
            c.took += t.elapsed();
        }
        events += page.len();
        in_part += page.len();
        let ended = page.len() < PAGE;
        last = page.last().map(|e| e.id.clone()).or(last);
        if in_part >= STRETCH || (ended && in_part > 0) {
            let fold: Duration = part.values().map(|c| c.took).sum();
            let named: Vec<String> = dearest(&part, SHOWN.1)
                .iter()
                .map(|(t, c)| format!("{t} {:.2} s of {}", secs(c.took), c.events))
                .collect();
            let (r, f) = (secs(read), secs(fold));
            writeln!(
                out,
                "{events:>12} | {r:6.2} | {f:6.2} | {}",
                named.join(", ")
            )?;
            for (t, c) in std::mem::take(&mut part) {
                let sum = all.entry(t).or_default();
                sum.events += c.events;
                sum.took += c.took;
            }
            read_all += std::mem::take(&mut read);
            in_part = 0;
        }
        if ended {
            break;
        }
    }
    let fold: Duration = all.values().map(|c| c.took).sum();
    writeln!(
        out,
        "\n{events} events in {:.1} s: read {:.1} s, fold {:.1} s; at most {} MB of memory\n",
        secs(begun.elapsed()),
        secs(read_all),
        secs(fold),
        crate::stats::self_usage().0 / 1024,
    )?;
    writeln!(out, "type | events | fold s | us each")?;
    for (t, c) in dearest(&all, SHOWN.0) {
        let each = secs(c.took) * 1e6 / c.events as f64;
        writeln!(out, "{t} | {} | {:.2} | {each:.1}", c.events, secs(c.took))?;
    }
    let sizes = serde_json::to_value(&state)?;
    let mut sizes: Vec<(usize, &String)> = (sizes.as_object().into_iter().flatten())
        .filter_map(|(k, v)| {
            let n = v.as_object().map(|m| m.len());
            Some((n.or_else(|| v.as_array().map(Vec::len))?, k))
        })
        .collect();
    sizes.sort_by(|a, b| b.cmp(a));
    let named: Vec<String> = (sizes.iter().take(SHOWN.0))
        .map(|(n, k)| format!("{k} {n}"))
        .collect();
    writeln!(out, "\nlargest parts of the state: {}", named.join(", "))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_counts_each_event_once_writes_nothing_and_prints_no_text() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("replica.db");
        let store = Store::open(&db).unwrap();
        let n = PAGE + 1;
        for i in 0..n {
            let tell = serde_json::json!({ "id": ulid::Ulid::from_parts(i as u64 + 1, 1).to_string(),
                "v": 1, "ts": "2026-01-01T00:00:00Z", "project": "p", "type": "msg.sent",
                "actor": { "kind": "agent", "id": "agent:h/s/a" },
                "data": { "to": "agent:h/s/b", "kind": "GO", "ref": "x", "text": "SECRET" } });
            store
                .append(&serde_json::from_value(tell).unwrap())
                .unwrap();
        }
        let files = || {
            let read = std::fs::read_dir(dir.path()).unwrap().flatten();
            let mut names: Vec<_> = read.map(|e| e.file_name()).collect();
            names.sort();
            names
        };
        let before = files();
        let mut out = Vec::new();
        run(&db, &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains(&format!("msg.sent | {n} | ")), "{out}");
        assert!(!out.contains("SECRET") && !out.contains("agent:h"), "{out}");
        assert_eq!(files(), before);
        assert_eq!(store.len().unwrap(), n as u64);
    }
}
