use chrono::DateTime;
use serde_json::{Value, json};

use super::*;
const DEV: &str = "agent:h/s/dev";

fn at(min: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + min * 60, 0).unwrap()
}

fn ev(min: i64, actor: &str, task: Option<&str>, kind: &str, data: Value) -> Event {
    let v = json!({ "id": format!("e{min}{kind}"), "v": 1, "ts": at(min), "project": "p",
        "actor": { "kind": "agent", "id": actor }, "task": task, "type": kind, "data": data });
    let e: Event = serde_json::from_value(v).unwrap();
    assert!(matches!(e.body, Body::Known(_)), "{kind}");
    e
}

/// A task started at `start`, ended at `end`.
fn record(task: &str, title: &str, start: i64, end: i64) -> Record {
    Record {
        task: task.into(),
        title: title.into(),
        scope: "o/r".into(),
        start: at(start),
        end: at(end),
        expect_s: None,
        prs: vec![],
        issue: None,
        verdicts: 0,
        changes: 0,
        merged: false,
    }
}

#[test]
fn a_record_takes_its_pull_request_from_the_tells_and_ends_at_the_merge() {
    let sha = "a".repeat(40);
    let t = Some("task:p/1");
    let ready = json!({"to": "agent:h/s/lead", "kind": "READY", "ref": "O/R#7", "text": "x"});
    let events = [
        ev(0, DEV, t, "task.created", json!({"title": "docs: a guide"})),
        ev(1, DEV, t, "task.assigned", json!({"agent": DEV})),
        ev(5, DEV, None, "msg.sent", ready),
        ev(
            6,
            DEV,
            None,
            "review.verdict",
            json!({"repo": "o/r", "pr": 7, "sha": sha, "verdict": "changes"}),
        ),
        ev(
            8,
            DEV,
            None,
            "review.verdict",
            json!({"repo": "o/r", "pr": 7, "sha": sha, "verdict": "ready"}),
        ),
        ev(
            9,
            DEV,
            None,
            "merge.done",
            json!({"repo": "o/r", "pr": 7, "sha": sha}),
        ),
        ev(30, DEV, t, "task.state", json!({"state": "completed"})),
    ];
    let r = &records(&events)[0];
    assert_eq!((r.prs.clone(), r.verdicts, r.changes), (vec![7], 2, 1));
    assert!(r.merged);
    assert_eq!(r.took_s(), 8 * 60);
}

#[test]
fn a_task_is_judged_by_alike_ones_of_its_repository_and_says_when_there_are_too_few() {
    let rules = Rules::shipped();
    let mut past = [
        record("a", "sweep: tmp leftovers stay behind", 0, 10),
        record("b", "sweep: tmp leftovers are counted", 0, 20),
        record("c", "sweep: tmp leftovers of a retired agent", 0, 90),
        record("d", "board: a button", 0, 5),
    ];
    let title = "sweep: tmp leftovers never go";
    let refs: Vec<&Record> = past.iter().collect();
    let j = judge(&rules, title, "o/r", &refs);
    assert_eq!((j.kind.as_str(), j.took_s), ("fix", Some(20 * 60)));
    assert_eq!(j.alike.len(), 3);
    assert!(j.careful.iter().any(|c| c.starts_with("deletion")), "{j:?}");

    past[0].scope = "o/other".into();
    let refs: Vec<&Record> = past.iter().collect();
    let j = judge(&rules, title, "o/r", &refs);
    assert_eq!(j.took_s, None, "two alike are no history");
    assert!(
        !j.alike.contains(&"a".to_string()),
        "another repository's title"
    );
}

#[test]
fn a_task_is_judged_only_by_what_had_ended_before_it_began() {
    let rules = Rules::shipped();
    let records = [
        record("a", "sweep: tmp leftovers one", 0, 10),
        record("b", "sweep: tmp leftovers two", 1, 11),
        record("c", "sweep: tmp leftovers three", 2, 500),
        record("d", "sweep: tmp leftovers four", 100, 110),
    ];
    let s = score(&rules, &records, 1, &BTreeMap::new());
    assert_eq!((s.judged, s.with_history), (1, 0), "c had not ended");
}

#[test]
fn the_kind_is_the_first_rule_the_title_matches() {
    let rules = Rules::shipped();
    for (title, kind) in [
        ("Review PR 894", "research"),
        ("Merge main into PR 7 and get CI green", "operation"),
        ("merge: a green head does not compile on main", "fix"),
        ("Add the schema of a new event", "data"),
        ("Docs: how filing works", "text-look"),
        ("A button for reminders", "text-look"),
        ("stats: per-project flow", "feature"),
    ] {
        assert_eq!(rules.kind(title), kind, "{title}");
    }
}
