//! `api fold` and `api replay` (#1052): fold a hub's event log with this binary, and diff that
//! fold against another build's. The merge gate runs it on the merging host with main's binary
//! as `--against`. The log is opened read-only; output holds state shapes (map keys as `*`) and
//! counts, never values or names from the log.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use chrono::{Duration, Utc};
use serde_json::Value;

use crate::event::api_schema;
use crate::state::State;
use crate::store::Store;

/// The state folded from the events with a ULID id of `since_ms` (unix ms) or later, as JSON.
/// One index range of the log is read, not the whole table.
pub fn fold(db: &Path, since_ms: u64) -> Result<Value> {
    let min_id = ulid::Ulid::from_parts(since_ms, 0).to_string();
    let events = Store::open_readonly(db)?.since_id(&min_id)?;
    Ok(serde_json::to_value(State::fold(&events))?)
}

type Schemas = Vec<Value>;

/// The schemas a node may be, `$ref`s followed and `anyOf`/`oneOf`/`allOf` flattened.
fn resolve(root: &Value, s: &Value, out: &mut Schemas) {
    if let Some(r) = s["$ref"].as_str()
        && let Some(t) = r.strip_prefix('#').and_then(|p| root.pointer(p))
    {
        resolve(root, t, out);
    }
    for k in ["anyOf", "oneOf", "allOf"] {
        for v in s[k].as_array().into_iter().flatten() {
            resolve(root, v, out);
        }
    }
    out.push(s.clone());
}

/// A key of a state struct stays; a key of a map (agent ids, task ids, slugs: names from the
/// log) and any key the schema does not know becomes `*`.
fn child(root: &Value, cands: &Schemas, key: &str) -> (String, Schemas) {
    let (mut next, mut named, mut mapped) = (Vec::new(), false, false);
    for c in cands {
        if let Some(p) = c["properties"].get(key) {
            named = true;
            resolve(root, p, &mut next);
        } else if c["additionalProperties"].is_object() {
            mapped = true;
            resolve(root, &c["additionalProperties"], &mut next);
        }
    }
    (if named && !mapped { key } else { "*" }.into(), next)
}

fn items(root: &Value, cands: &Schemas) -> Schemas {
    let mut next = Vec::new();
    for c in cands {
        resolve(root, &c["items"], &mut next);
    }
    next
}

/// The paths where `a` and `b` differ (a leaf that changed, or a slot only one has), with map
/// keys as `*`, and how many places differ at each shape.
pub fn diff(a: &Value, b: &Value) -> BTreeMap<String, usize> {
    let schema = api_schema();
    let root = &schema["schemas"]["state"];
    let mut start = Vec::new();
    resolve(root, root, &mut start);
    let mut out = BTreeMap::new();
    walk(root, a, b, &start, String::new(), &mut out);
    out
}

fn walk(
    root: &Value,
    a: &Value,
    b: &Value,
    cands: &Schemas,
    path: String,
    out: &mut BTreeMap<String, usize>,
) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                let (name, next) = child(root, cands, k);
                let p = format!("{path}/{name}");
                match (x.get(k), y.get(k)) {
                    (Some(l), Some(r)) => walk(root, l, r, &next, p, out),
                    _ => *out.entry(p).or_default() += 1,
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            let next = items(root, cands);
            for i in 0..x.len().max(y.len()) {
                let p = format!("{path}/[]");
                match (x.get(i), y.get(i)) {
                    (Some(l), Some(r)) => walk(root, l, r, &next, p, out),
                    _ => *out.entry(p).or_default() += 1,
                }
            }
        }
        _ if a != b => *out.entry(path).or_default() += 1,
        _ => {}
    }
}

/// Folds one snapshot of the log with this binary and with `against` over the same window
/// (`since_ms`, fixed once by the caller), prints the differing shapes and returns how many places differ.
pub fn replay(db: &Path, since_ms: u64, against: &Path) -> Result<usize> {
    // A live hub keeps appending: both folds read one consistent copy (#1100). The copy is
    // removed with `scratch` when this returns.
    let scratch = tempfile::tempdir().context("make a scratch dir for the log copy")?;
    let copy = scratch.path().join("log.db");
    Store::open_readonly(db)?
        .snapshot_into(&copy)
        .context("copy the log")?;
    // The two folds take as long as each other and share nothing: they run side by side.
    let (mine, out) = std::thread::scope(|s| {
        let theirs = s.spawn(|| {
            Command::new(against)
                .args(["api", "fold", "--since-ms", &since_ms.to_string()])
                .arg(&copy)
                .output()
        });
        (fold(&copy, since_ms), theirs.join())
    });
    let mine = mine?;
    let out = out
        .map_err(|_| anyhow::anyhow!("the thread running {} panicked", against.display()))?
        .with_context(|| format!("run {}", against.display()))?;
    ensure!(
        out.status.success(),
        "{} api fold failed: {}",
        against.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let theirs: Value = serde_json::from_slice(&out.stdout).context("read the other fold")?;
    let shapes = diff(&theirs, &mine);
    let total: usize = shapes.values().sum();
    if total == 0 {
        println!("replay: no difference");
    } else {
        println!("replay: {total} places differ in {} shapes", shapes.len());
        for (p, n) in &shapes {
            println!("  {n} x {p}");
        }
    }
    Ok(total)
}

/// For `agent-fleet api replay`: a difference is an error, so the gate refuses on the exit code.
pub fn run_replay(db: &Path, days: u32, against: &Path) -> Result<()> {
    let since = Utc::now() - Duration::days(days.into());
    if replay(db, since.timestamp_millis().max(0) as u64, against)? > 0 {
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

    fn now_ms() -> u64 {
        Utc::now().timestamp_millis() as u64
    }

    #[test]
    fn diff_masks_map_keys_and_counts_shapes() {
        let name = "agent:private-host/s/secret";
        let a = json!({"agents": {name: {"state": "up"}, "agent:h2/s/b": {"state": "up"}}, "unknown": 1});
        let b = json!({"agents": {name: {"state": "down"}, "agent:h2/s/b": {"state": "down"}}, "unknown": 2});
        let d = diff(&a, &b);
        assert_eq!(d["/agents/*/state"], 2);
        assert!(
            d.keys()
                .all(|p| !p.contains("private-host") && !p.contains("h2"))
        );
        assert!(diff(&a, &a).is_empty());
    }

    #[test]
    fn fold_reads_the_window_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = log(dir.path());
        let all = fold(&db, 0).unwrap();
        assert_eq!(all["tasks"].as_object().unwrap().len(), 3);
        assert!(
            fold(&db, now_ms() + 60_000).unwrap()["tasks"]
                .as_object()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn replay_catches_a_changed_fold_and_passes_an_unchanged_one() {
        let dir = tempfile::tempdir().unwrap();
        let db = log(dir.path());
        let mine = fold(&db, 0).unwrap();
        // A stand-in for main's binary: it prints a fold JSON it is given.
        let against = |name: &str, state: &Value| {
            let p = dir.path().join(name);
            let json = dir.path().join(format!("{name}.json"));
            std::fs::write(&json, state.to_string()).unwrap();
            crate::write_script(&p, &format!("#!/bin/sh\ncat '{}'\n", json.display()));
            p
        };
        let same = against("same", &mine);
        assert_eq!(replay(&db, 0, &same).unwrap(), 0);
        let mut changed = mine.clone();
        changed["tasks"].as_object_mut().unwrap().remove("task:p/0");
        let other = against("other", &changed);
        assert_eq!(replay(&db, 0, &other).unwrap(), 1);
        assert!(run_replay(&db, 1, &other).is_err());
        assert!(run_replay(&db, 1, &same).is_ok());
    }

    #[test]
    fn the_other_binary_gets_the_same_window() {
        let dir = tempfile::tempdir().unwrap();
        let db = log(dir.path());
        let args = dir.path().join("args");
        let p = dir.path().join("fake");
        crate::write_script(
            &p,
            &format!(
                "#!/bin/sh\necho \"$@\" > '{}'\necho '{{}}'\n",
                args.display()
            ),
        );
        replay(&db, 1234, &p).unwrap();
        let got = std::fs::read_to_string(&args).unwrap();
        assert!(got.starts_with("api fold --since-ms 1234 "), "{got}");
    }

    #[test]
    fn both_folds_read_one_copy_that_later_appends_miss_and_that_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let db = log(dir.path());
        let seen = dir.path().join("seen");
        let p = dir.path().join("fake");
        crate::write_script(
            &p,
            &format!(
                "#!/bin/sh\necho \"$5\" > '{}'\necho '{{}}'\n",
                seen.display()
            ),
        );
        replay(&db, 0, &p).unwrap();
        let copy = std::path::PathBuf::from(std::fs::read_to_string(&seen).unwrap().trim());
        assert_ne!(copy, db);
        assert!(!copy.exists(), "the copy is removed afterwards");
        // The copy is a snapshot: an append to the live log after it is not in it.
        let snap = dir.path().join("snap.db");
        Store::open_readonly(&db)
            .unwrap()
            .snapshot_into(&snap)
            .unwrap();
        let e = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::TaskCreated(TaskCreated {
                title: "late".into(),
                url: None,
            }),
        )
        .task("task:p/late")
        .into_event();
        Store::open(&db).unwrap().append(&e).unwrap();
        assert_eq!(
            fold(&snap, 0).unwrap()["tasks"].as_object().unwrap().len(),
            3
        );
        assert_eq!(fold(&db, 0).unwrap()["tasks"].as_object().unwrap().len(), 4);
    }
}
