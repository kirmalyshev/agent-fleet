//! `api fold` and `api replay` (#1052): fold a hub's event log with this binary, and diff that
//! fold against another build's. The merge gate runs it on the merging host with main's binary
//! as `--against`. The log is opened read-only; output holds state paths and counts, never values.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use chrono::{Duration, Utc};
use serde_json::Value;

use crate::state::State;
use crate::store::Store;

/// The state folded from the events of the last `days` days of the log at `db`, as JSON.
pub fn fold(db: &Path, days: u32) -> Result<Value> {
    let cutoff = Utc::now() - Duration::days(days.into());
    let events: Vec<_> = Store::open_readonly(db)?
        .all()?
        .into_iter()
        .filter(|e| e.ts >= cutoff)
        .collect();
    Ok(serde_json::to_value(State::fold(&events))?)
}

/// The paths where `a` and `b` differ: a leaf that changed, or a key or array slot only one has.
pub fn diff(a: &Value, b: &Value) -> Vec<String> {
    let mut out = Vec::new();
    walk(a, b, String::new(), &mut out);
    out
}

fn walk(a: &Value, b: &Value, path: String, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                let p = format!("{path}/{k}");
                match (x.get(k), y.get(k)) {
                    (Some(l), Some(r)) => walk(l, r, p, out),
                    _ => out.push(p),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for i in 0..x.len().max(y.len()) {
                let p = format!("{path}/{i}");
                match (x.get(i), y.get(i)) {
                    (Some(l), Some(r)) => walk(l, r, p, out),
                    _ => out.push(p),
                }
            }
        }
        _ if a != b => out.push(path),
        _ => {}
    }
}

/// Folds the log with this binary and with `against`, prints the differing paths and returns
/// how many there are.
pub fn replay(db: &Path, days: u32, against: &Path) -> Result<usize> {
    let mine = fold(db, days)?;
    let out = Command::new(against)
        .args(["api", "fold", "--days", &days.to_string()])
        .arg(db)
        .output()
        .with_context(|| format!("run {}", against.display()))?;
    ensure!(
        out.status.success(),
        "{} api fold failed: {}",
        against.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let theirs: Value = serde_json::from_slice(&out.stdout).context("read the other fold")?;
    let paths = diff(&theirs, &mine);
    if paths.is_empty() {
        println!("replay: no difference");
    } else {
        println!("replay: {} paths differ", paths.len());
        for p in &paths {
            println!("  {p}");
        }
    }
    Ok(paths.len())
}

/// For `agent-fleet api replay`: a difference is an error, so the gate refuses on the exit code.
pub fn run_replay(db: &Path, days: u32, against: &Path) -> Result<()> {
    if replay(db, days, against)? > 0 {
        bail!("the merge result folds the log differently from main");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use serde_json::json;

    fn log(dir: &Path) -> std::path::PathBuf {
        let db = dir.join("hub.db");
        let store = Store::open(&db).unwrap();
        for n in 0..3 {
            let e = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/a".into(),
                },
                "p",
                Known::TaskCreated(TaskCreated {
                    title: format!("t{n}"),
                    url: None,
                }),
            )
            .task(format!("task:p/{n}"))
            .into_event();
            store.append(&e).unwrap();
        }
        db
    }

    #[test]
    fn diff_names_paths_not_values() {
        let a = json!({"x": {"k": 1, "gone": 2}, "l": [1, 2], "same": true});
        let b = json!({"x": {"k": 9, "new": 2}, "l": [1], "same": true});
        let mut d = diff(&a, &b);
        d.sort();
        assert_eq!(d, ["/l/1", "/x/gone", "/x/k", "/x/new"]);
        assert!(diff(&a, &a).is_empty());
    }

    #[test]
    fn fold_reads_the_window_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = log(dir.path());
        let all = fold(&db, 1).unwrap();
        assert_eq!(all["tasks"].as_object().unwrap().len(), 3);
        // The cutoff is in the past of every synthetic event: a zero-day window holds none.
        assert!(
            fold(&db, 0).unwrap()["tasks"]
                .as_object()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn replay_catches_a_changed_fold_and_passes_an_unchanged_one() {
        let dir = tempfile::tempdir().unwrap();
        let db = log(dir.path());
        let mine = fold(&db, 1).unwrap();
        // A stand-in for main's binary: it prints a fold JSON it is given.
        let against = |name: &str, state: &Value| {
            let p = dir.path().join(name);
            let json = dir.path().join(format!("{name}.json"));
            std::fs::write(&json, state.to_string()).unwrap();
            crate::write_script(&p, &format!("#!/bin/sh\ncat '{}'\n", json.display()));
            p
        };
        let same = against("same", &mine);
        assert_eq!(replay(&db, 1, &same).unwrap(), 0);
        let mut changed = mine.clone();
        changed["tasks"].as_object_mut().unwrap().remove("task:p/0");
        let other = against("other", &changed);
        assert_eq!(replay(&db, 1, &other).unwrap(), 1);
        assert!(run_replay(&db, 1, &other).is_err());
        assert!(run_replay(&db, 1, &same).is_ok());
    }
}
