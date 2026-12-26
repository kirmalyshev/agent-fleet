use chrono::DateTime;
use serde_json::{Value, json};

use super::*;
use crate::event::ActorKind;

const DEV: &str = "agent:h/s/dev";

fn at(min: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + min * 60, 0).unwrap()
}

fn ev(min: i64, task: Option<&str>, kind: &str, data: Value) -> Event {
    let v = json!({ "id": format!("e{min}{kind}"), "v": 1, "ts": at(min), "project": "p",
        "actor": { "kind": "agent", "id": DEV }, "task": task, "type": kind, "data": data });
    let e: Event = serde_json::from_value(v).unwrap();
    assert!(matches!(e.body, Body::Known(_)), "{kind}");
    assert!(TYPES.contains(&kind), "the hub does not read {kind}");
    e
}

/// A task of `o/r` started at `start`, ended at `end`.
fn record(issue: u64, title: &str, start: i64, end: i64) -> Record {
    Record {
        task: format!("task:p/{issue}"),
        title: title.into(),
        scope: "o/r".into(),
        start: at(start),
        end: at(end),
        expect_s: None,
        prs: vec![],
        issue: Some(issue),
        kind: None,
        kind_by: None,
        kept: None,
    }
}

fn sweeps() -> [Record; 4] {
    [
        record(1, "sweep: tmp leftovers stay behind", 0, 10),
        record(2, "sweep: tmp leftovers are counted", 0, 20),
        record(3, "sweep: tmp leftovers of a retired agent", 0, 90),
        record(4, "board: a button", 0, 5),
    ]
}

#[test]
fn a_record_takes_its_pull_request_from_the_tells_and_ends_at_the_merge() {
    let t = Some("task:p/1");
    let ready = json!({"to": "agent:h/s/lead", "kind": "READY", "ref": "O/R#7", "text": "x"});
    let merged = json!({"repo": "o/r", "pr": 7, "sha": "a".repeat(40)});
    let events = [
        ev(0, t, "task.created", json!({"title": "docs: a guide"})),
        ev(1, t, "task.assigned", json!({"agent": DEV})),
        ev(5, None, "msg.sent", ready),
        ev(9, None, "merge.done", merged),
        ev(30, t, "task.state", json!({"state": "completed"})),
    ];
    let r = &records(&events)[0];
    assert_eq!(r.prs, [7]);
    assert_eq!(r.took_s(), 8 * 60);
}

#[test]
fn the_repository_is_said_first_and_alike_only_with_three() {
    let rules = Rules::shipped();
    let records = sweeps();
    let title = "sweep: tmp leftovers never go";
    let a = advise(&rules, &records, title, "O/R", None);
    let repo = a.repo_times.unwrap();
    assert_eq!((repo.n, repo.usual_s, repo.slow_s), (4, 10 * 60, 90 * 60));
    assert_eq!(a.alike_times.unwrap().usual_s, 20 * 60);
    let out = render(&a);
    assert!(out.starts_with("a task in o/r: usually 10 min"), "{out}");
    assert!(
        out.contains("#1") && out.contains("#3") && !out.contains("#4"),
        "{out}"
    );

    // Its own earlier run is not alike itself: two are left, too few.
    let a = advise(&rules, &records, title, "o/r", Some(1));
    assert_eq!(a.alike_times, None);
    assert!(render(&a).contains("no history for this"));
    // Another repository's titles are never compared.
    let a = advise(&rules, &records, title, "o/other", None);
    assert!(a.repo_times.is_none() && a.alike.is_empty(), "{a:?}");
}

#[test]
fn a_task_is_judged_only_by_what_had_ended_before_it_began() {
    let rules = Rules::shipped();
    let mut records = sweeps().to_vec();
    records.push(record(5, "sweep: tmp leftovers again", 50, 60));
    let s = score(&rules, &records, 1, &BTreeMap::new());
    // Three had ended by minute 50; the one that ran to 90 had not.
    assert_eq!((s.judged, s.every.repo.n, s.with_alike.repo.n), (1, 1, 0));
    assert_eq!(s.with_expect.repo.n, 0);
    records[4].expect_s = Some(600);
    let s = score(&rules, &records, 1, &BTreeMap::new());
    assert_eq!((s.with_expect.repo.n, s.with_expect.expect.n), (1, 1));
}

#[test]
fn a_kind_is_said_only_by_a_rule_that_is_sure_enough_and_a_fix_has_its_own_time() {
    let rules = Rules::shipped();
    let records = [
        record(1, "sweep: the tmp dir is never emptied", 0, 10),
        record(2, "sweep: a stale lock is never freed", 0, 20),
        record(3, "board: the count fails", 0, 30),
        record(4, "a new tab", 0, 90),
    ];
    let say = |title: &str| render(&advise(&rules, &records, title, "o/r", None));
    let out = say("sweep: tmp leftovers never go");
    assert!(out.contains("kind: fix, right about 3 times in 4"), "{out}");
    assert!(
        out.contains("tasks of this kind here") || records.len() < 3,
        "{out}"
    );
    let out = say("Review the hub");
    assert!(
        out.contains("perhaps research") && !out.contains("of this kind"),
        "{out}"
    );
    // A feature, data and an operation are found by a rule and not said.
    for title in ["a new tab", "schema of the log", "deploy the hub"] {
        assert!(
            say(title).contains("kind: not clear from the title"),
            "{title}"
        );
    }
    let out = say("remove the token file");
    assert!(out.contains("names a secret and a deletion"), "{out}");
}

#[test]
fn the_score_sets_the_said_kinds_against_a_sorted_sample() {
    let rules = Rules::shipped();
    let sorted = [("task:p/1", "fix"), ("task:p/4", "text-look")];
    let sorted = sorted.map(|(t, k)| (t.to_string(), k.to_string())).into();
    let s = score(&rules, &sweeps(), 1, &sorted);
    // "board: a button" is text or look; "tmp leftovers stay behind" has no fix word.
    let look = Sorted {
        there: 1,
        found: 1,
        said: 1,
        right: 1,
    };
    assert_eq!(s.sorted["text-look"], look);
    assert_eq!((s.sorted["fix"].there, s.sorted["fix"].found), (1, 0));
}

#[test]
fn a_record_has_the_kind_last_given_also_one_given_before_the_task() {
    let t = Some("task:p/1");
    let events = [
        ev(
            0,
            t,
            "task.assessed",
            json!({"kind": "fix", "rule_kind": "research"}),
        ),
        ev(1, t, "task.created", json!({"title": "a title"})),
        ev(2, t, "task.assigned", json!({"agent": DEV})),
        // The advice alone gives no kind.
        ev(
            3,
            t,
            "task.assessed",
            json!({"rule_kind": "data", "alike": ["#1"]}),
        ),
        ev(4, t, "task.assessed", json!({"kind": "feature"})),
        ev(5, t, "task.assessed", json!({"rule_kind": "fix"})),
        ev(9, t, "task.state", json!({"state": "completed"})),
    ];
    assert_eq!(records(&events)[0].kind.as_deref(), Some("feature"));
    assert_eq!(records(&events[..4]).len(), 0, "not finished yet");
}

#[test]
fn a_spawn_is_shown_two_lines_and_a_proposal_only_without_an_expect() {
    let rules = Rules::shipped();
    let a = advise(&rules, &sweeps(), "remove the tmp leftovers", "o/r", None);
    let out = render_spawn(&a, false);
    assert_eq!(out.lines().count(), 2, "{out}");
    assert!(out.contains("usually takes 10 min"), "{out}");
    assert!(out.contains("names a deletion"), "{out}");
    assert!(out.ends_with("proposed: --expect 10m\n"), "{out}");
    assert_eq!(render_spawn(&a, true).lines().count(), 1);
    let none = advise(&rules, &[], "a new tab", "o/r", None);
    assert_eq!(render_spawn(&none, false), "assess: no history for o/r\n");
    let shipped: Vec<_> = rules.kind.iter().map(|k| k.name.as_str()).collect();
    assert!(shipped.iter().all(|k| KINDS.contains(k)), "{shipped:?}");
}

#[test]
fn the_score_takes_the_kept_advice_and_the_given_kinds() {
    let rules = Rules::shipped();
    let t = Some("task:p/1");
    let events = [
        ev(0, t, "task.created", json!({"title": "a title"})),
        ev(
            1,
            t,
            "task.assessed",
            json!({"kind": "fix", "rule_kind": "fix",
                "repo_times": {"n": 3, "usual_s": 60, "slow_s": 90}}),
        ),
        ev(2, t, "task.assigned", json!({"agent": DEV})),
        ev(9, t, "task.state", json!({"state": "completed"})),
    ];
    let records = records(&events);
    assert_eq!(records[0].kind_by, Some(ActorKind::Agent));
    let s = score(&rules, &records, 1, &BTreeMap::new());
    // No task had ended before it: only the kept advice can have guessed.
    assert_eq!((s.kept, s.every.repo.n), (1, 1));
    assert_eq!((s.by_agents["fix"].found, s.by_agents["fix"].right), (1, 1));
    assert!(s.by_people.is_empty() && s.sorted.is_empty());
}
