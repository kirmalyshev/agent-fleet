use super::*;
use crate::event::Event;
use chrono::TimeZone;
use serde_json::{Value, json};

const LEAD: &str = "agent:h/s/lead";
const DV: &str = "agent:h/s/dv";

fn at(min: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap() + Duration::minutes(min)
}

/// Folds one event of `type`, written by `by` at minute `min`; its id is returned.
fn put(s: &mut State, min: i64, by: &str, kind: &str, data: Value) -> String {
    put_re(s, min, by, kind, data, None)
}

fn put_re(s: &mut State, min: i64, by: &str, kind: &str, data: Value, re: Option<&str>) -> String {
    let id = crate::event::new_id();
    let actor = by.split(':').next().unwrap();
    let mut e = json!({"id": id, "v": 1, "ts": at(min), "actor": {"kind": actor, "id": by},
        "project": "p", "type": kind, "data": data});
    if let Some(re) = re {
        e["re"] = json!(re);
    }
    let e: Event = serde_json::from_value(e).unwrap();
    assert!(
        matches!(e.body, crate::event::Body::Known(_)),
        "{kind}: not a known shape"
    );
    s.apply(&e);
    id
}

fn up(s: &mut State, min: i64, agent: &str, level: &str, lead: Option<&str>) {
    let data = json!({"agent": agent, "host": "h", "kind": "claude", "state": "idle"});
    put(s, min, "host:h", "agent.up", data);
    let data = json!({"agent": agent, "level": level, "lead": lead});
    put(s, min, "host:h", "agent.role", data);
}

fn team() -> State {
    let mut s = State::default();
    up(&mut s, 0, LEAD, "domain-lead", None);
    up(&mut s, 0, DV, "implementer", Some(LEAD));
    s
}

fn tell(s: &mut State, min: i64, from: &str, to: &str, kind: &str) {
    let data = json!({"to": to, "kind": kind, "ref": "o/r#1", "text": "t"});
    put(s, min, from, "msg.sent", data);
}

fn state(s: &mut State, min: i64, agent: &str, to: &str) {
    put(
        s,
        min,
        "host:h",
        "agent.state",
        json!({"agent": agent, "state": to}),
    );
}

fn waiting(s: &State, min: i64) -> Vec<String> {
    load(s, LEAD, at(min))
        .waiting
        .into_iter()
        .map(|w| w.0)
        .collect()
}

fn limits() -> LeadLimits {
    LeadLimits {
        reports: 1,
        waited_hours: 1.0,
        ..Default::default()
    }
}

#[test]
fn an_ack_does_not_end_a_wait_and_a_settling_reply_does() {
    for kind in ["ACK", "INFO", "FYI", "HOLD"] {
        let mut s = team();
        tell(&mut s, 1, DV, LEAD, "READY");
        tell(&mut s, 2, LEAD, DV, kind);
        assert_eq!(waiting(&s, 10), ["READY"], "{kind}");
    }
    for kind in ["GO", "CHANGES", "ANSWER", "MERGED"] {
        let mut s = team();
        tell(&mut s, 1, DV, LEAD, "PLAN");
        tell(&mut s, 5, LEAD, DV, kind);
        assert!(waiting(&s, 10).is_empty(), "{kind}");
        assert_eq!(answers(&s, LEAD, at(10)), Some((Duration::minutes(4), 1)));
    }
}

#[test]
fn a_report_of_status_is_no_wait_and_a_second_ready_keeps_the_first_age() {
    let mut s = team();
    tell(&mut s, 1, DV, LEAD, "DONE");
    tell(&mut s, 2, DV, LEAD, "REPORT");
    assert!(waiting(&s, 3).is_empty());
    tell(&mut s, 10, DV, LEAD, "READY");
    tell(&mut s, 40, DV, LEAD, "READY");
    let l = load(&s, LEAD, at(70));
    assert_eq!((l.waiting.len(), l.oldest()), (1, Duration::minutes(60)));
}

#[test]
fn only_the_time_the_waiter_does_not_work_is_waited() {
    let mut s = team();
    state(&mut s, 0, DV, "working");
    tell(&mut s, 0, DV, LEAD, "READY");
    state(&mut s, 30, DV, "idle");
    state(&mut s, 60, DV, "working");
    state(&mut s, 90, DV, "done");
    // Idle 30..60 and 90..120.
    assert_eq!(load(&s, LEAD, at(120)).waited_hours, 1.0);
}

#[test]
fn what_waits_for_the_operator_is_not_the_leads() {
    let card = |s: &mut State, addressee: Option<&str>| {
        let data = json!({"question": "q?", "options": [], "addressee": addressee});
        put(s, 1, DV, "ask.raised", data)
    };
    let mut s = team();
    card(&mut s, None);
    assert!(waiting(&s, 9).is_empty(), "a card for the operator");

    // The lead passes the report's card on.
    let mut s = team();
    let id = card(&mut s, Some(LEAD));
    assert_eq!(waiting(&s, 9), [CARD]);
    let data = json!({"question": "q?", "options": [], "passes": [id]});
    put(&mut s, 2, LEAD, "ask.raised", data);
    assert!(waiting(&s, 9).is_empty());
    assert_eq!(
        answers(&s, LEAD, at(9)),
        None,
        "not an answer of the lead's"
    );

    // A report that raises its own card for the operator waits on the operator.
    let mut s = team();
    tell(&mut s, 1, DV, LEAD, "BLOCKED");
    card(&mut s, None);
    assert!(waiting(&s, 9).is_empty());
}

#[test]
fn a_card_to_the_lead_waits_until_it_is_answered() {
    let mut s = team();
    let data = json!({"question": "q?", "options": [], "addressee": LEAD});
    let id = put(&mut s, 1, DV, "ask.raised", data);
    tell(&mut s, 2, LEAD, DV, "ACK");
    assert_eq!(waiting(&s, 5), [CARD]);
    put_re(
        &mut s,
        6,
        LEAD,
        "ask.answered",
        json!({"answer": "yes", "msg": "m"}),
        Some(&id),
    );
    assert!(waiting(&s, 9).is_empty());
}

#[test]
fn a_waiter_that_goes_down_waits_no_more() {
    let mut s = team();
    tell(&mut s, 1, DV, LEAD, "QUESTION");
    put(&mut s, 2, "host:h", "agent.down", json!({"agent": DV}));
    assert!(waiting(&s, 3).is_empty());
}

#[test]
fn overloaded_takes_the_floor_and_the_whole_of_hold_min() {
    let mut s = team();
    tell(&mut s, 0, DV, LEAD, "READY");
    // Over one waited hour from minute 61, and held 30 minutes from 91.
    assert!(load(&s, LEAD, at(70)).over(&limits()));
    assert!(!overloaded(&s, LEAD, &limits(), at(70)));
    assert!(overloaded(&s, LEAD, &limits(), at(100)));
    let floor = LeadLimits {
        reports: 2,
        ..limits()
    };
    assert!(!overloaded(&s, LEAD, &floor, at(100)));
}

#[test]
fn three_waiting_and_an_old_one_are_over_without_the_hours() {
    let mut s = team();
    for n in ["a", "b", "c"] {
        let id = format!("agent:h/s/{n}");
        up(&mut s, 0, &id, "implementer", Some(LEAD));
        tell(&mut s, 0, &id, LEAD, "READY");
    }
    let many = LeadLimits {
        waited_hours: 100.0,
        ..limits()
    };
    assert!(!load(&s, LEAD, at(30)).over(&many));
    assert!(load(&s, LEAD, at(31)).over(&many));
}

/// `dv`, spawned for `o/r`, changes `files` in its tree.
fn tree(s: &mut State, name: &str, files: &[&str]) {
    let agent = format!("agent:h/s/{name}");
    let data = json!({"name": name, "agent": agent, "host": "h", "session": "s", "repo": "o/r",
        "branch": name, "profile": "claude", "brief": "b", "lead": LEAD, "why": "w"});
    put(s, 0, LEAD, "spawn.requested", data);
    let data = json!({"host": "h", "path": format!("/w/{name}"), "repo": "/r", "head": "abc",
        "unpushed": 0, "dirty": 0, "files": files, "last_commit": at(0)});
    put(s, 1, "host:h", "worktree.state", data);
}

#[test]
fn new_work_goes_to_the_domain_first_then_to_the_areas() {
    let other = "agent:h/s/other";
    let mut s = team();
    up(&mut s, 0, other, "domain-lead", None);
    tree(
        &mut s,
        "dv",
        &["src/sweep.rs", "src/sweep/tests.rs", "docs/GUIDE.md"],
    );
    let all = |s: &State| leads(s, None, &|_| limits(), at(5));
    assert_eq!(all(&s)[0].areas, [("src/sweep".into(), 1)]);
    let found = |s: &State, text: &str| {
        let m = for_work(s, &all(s), None, text);
        m.into_iter().map(|m| m.lead).collect::<Vec<_>>()
    };
    assert_eq!(found(&s, "the sweep keeps a tree"), [LEAD]);
    assert!(found(&s, "a colour on the board").is_empty());
    let data = json!({"agent": other, "level": "domain-lead", "domain": "releases"});
    put(&mut s, 2, "host:h", "agent.role", data);
    assert_eq!(found(&s, "releases: the sweep of them"), [other]);
}

#[test]
fn a_lead_with_no_report_and_no_task_for_a_day_is_not_needed() {
    let mut s = team();
    put(&mut s, 10, "host:h", "agent.down", json!({"agent": DV}));
    assert_eq!(idle_since(&s, LEAD, at(60)), None);
    let since = idle_since(&s, LEAD, at(2 * 24 * 60)).unwrap();
    assert!(since <= at(10));
    let out = render(
        &leads(&s, None, &|_| limits(), at(2 * 24 * 60)),
        at(2 * 24 * 60),
    );
    assert!(
        out.contains("lead: free") && out.contains("not needed"),
        "{out}"
    );
}

#[test]
fn a_verdict_of_the_leads_and_a_merge_end_the_wait() {
    let verdict = json!({"repo": "o/r", "pr": 1, "sha": "a".repeat(40), "verdict": "ready"});
    let merged = json!({"repo": "o/r", "pr": 1, "sha": "a".repeat(40)});
    for (kind, data) in [("review.verdict", verdict), ("merge.done", merged)] {
        let mut s = team();
        tell(&mut s, 1, DV, LEAD, "READY");
        assert_eq!(s.implementer_of("o/r", 1), Some(DV));
        put(&mut s, 2, LEAD, kind, data);
        assert!(waiting(&s, 3).is_empty(), "{kind}");
    }
}

#[test]
fn an_area_is_a_directory_or_a_module_of_src() {
    let area = crate::state::area;
    assert_eq!(area("src/sweep.rs").as_deref(), Some("src/sweep"));
    assert_eq!(area("src/sweep/tests.rs").as_deref(), Some("src/sweep"));
    assert_eq!(area("web/src/a.ts").as_deref(), Some("web/src"));
    assert_eq!(area("scripts/gate.sh").as_deref(), Some("scripts"));
    assert_eq!(area("README.md"), None);
    assert_eq!(area("docs/GUIDE.md"), None);
}
