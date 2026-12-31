use super::*;
use crate::event::Event;
use serde_json::{Value, json};

const REPO: &str = "o/r";
const ROOT: &str = "agent:h/s/root";
const LEAD: &str = "agent:h/s/lead";
const W: &str = "agent:h/s/w";
const T: &str = "task:r/7";

/// 27 Dec, midnight, and `h` hours.
fn at(h: i64) -> DateTime<Utc> {
    "2030-12-27T00:00:00Z".parse::<DateTime<Utc>>().unwrap() + Duration::hours(h)
}

fn ev(h: i64, by: &str, kind: &str, task: Option<&str>, data: Value) -> Event {
    let actor = by.split(':').next().unwrap();
    let id = ulid::Ulid::from_parts(at(h).timestamp_millis() as u64, rand_bits());
    let mut e = json!({"id": id.to_string(), "v": 1, "ts": at(h),
        "actor": {"kind": actor, "id": by}, "project": "r", "type": kind, "data": data});
    if let Some(task) = task {
        e["task"] = json!(task);
    }
    let e: Event = serde_json::from_value(e).unwrap();
    assert!(matches!(e.body, crate::event::Body::Known(_)), "{kind}");
    e
}

fn rand_bits() -> u128 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::SeqCst).into()
}

/// A coordinator, a lead and its agent, which was given the task of issue 7 at 10:00.
fn fleet() -> State {
    let mut s = State::default();
    let h = json!({"disk_free": 1, "disk_total": 2, "agents": 1, "ts": at(0), "repos": [REPO]});
    s.hosts
        .insert("h".into(), serde_json::from_value(h).unwrap());
    for (id, level, lead) in [
        (ROOT, "root-coordinator", None),
        (LEAD, "domain-lead", Some(ROOT)),
        (W, "implementer", Some(LEAD)),
    ] {
        let up = json!({"agent": id, "host": "h", "state": "idle"});
        s.apply(&ev(0, "host:h", "agent.up", None, up));
        let role = json!({"agent": id, "level": level, "lead": lead});
        s.apply(&ev(0, "host:h", "agent.role", None, role));
    }
    let title = json!({"title": "STRANGER'S WORDS", "url": "https://github.com/o/r/issues/7"});
    s.apply(&ev(9, LEAD, "task.created", Some(T), title));
    s.apply(&ev(10, LEAD, "task.assigned", Some(T), json!({"agent": W})));
    s
}

fn end(mut s: State, h: i64, reason: Option<&str>) -> State {
    let data = json!({"state": "completed", "reason": reason});
    s.apply(&ev(h, W, "task.state", Some(T), data));
    s
}

/// The list of `o/r` as read at `h`: `issues` and `pulls` are open, `ended` are pull requests
/// about issue 7 that ended, when, and whether merged.
fn list(h: i64, issues: &[u64], pulls: &[(u64, u64)], ended: &[(u64, i64, bool)]) -> List {
    let open: serde_json::Map<String, Value> = (issues.iter())
        .map(|n| {
            (
                n.to_string(),
                json!({"title": "t", "created": at(0), "touched": at(0)}),
            )
        })
        .collect();
    let pulls: serde_json::Map<String, Value> = pulls
        .iter()
        .map(|(n, about)| (n.to_string(), json!([about])))
        .collect();
    let ended: serde_json::Map<String, Value> = (ended.iter())
        .map(|(n, h, m)| {
            (
                n.to_string(),
                json!({"about": [7], "at": at(*h), "merged": m}),
            )
        })
        .collect();
    serde_json::from_value(
        json!({"repos": {REPO: {"read": at(h), "noted": at(0), "open": open,
        "pulls": pulls, "ended": ended}}}),
    )
    .unwrap()
}

fn look(s: &State, l: &List, ledger: &mut Ledger, h: i64) -> Vec<Ring> {
    let (rings, after) = due(s, l, REPO, &|_| false, ledger.clone(), at(h));
    *ledger = after;
    for r in &rings {
        assert!(!r.text.contains("STRANGER"), "{r:?}");
    }
    rings
}

/// A ledger whose first look was at midnight.
fn begun() -> Ledger {
    let mut l = Ledger::default();
    look(&State::default(), &List::default(), &mut l, 0);
    l
}

/// What the lead hears at `h`, on the first look after the end; empty for nothing.
fn heard(s: &State, h: i64, l: List) -> String {
    let rings = look(s, &l, &mut begun(), h);
    assert!(rings.len() < 2, "{rings:?}");
    rings.into_iter().next().map_or(String::new(), |r| r.text)
}

/// The case of the issue: on 27 Dec the hub's half was merged, the task ended at 16:57 with a
/// plain `task done`, and nobody had the page. A day later the lead hears it, the coordinator
/// another day later, and then nobody.
#[test]
fn a_task_that_ends_in_silence_is_named_a_day_later_to_its_lead_then_the_coordinator() {
    let s = end(fleet(), 17, None);
    let l = |h| list(h, &[7], &[], &[(8, 16, true)]);
    let mut ledger = begun();
    assert!(look(&s, &l(40), &mut ledger, 40).is_empty(), "23 hours");
    let rings = look(&s, &l(41), &mut ledger, 41);
    assert_eq!(rings.len(), 1, "{rings:?}");
    assert_eq!(
        (rings[0].to.as_str(), rings[0].reference.as_str()),
        (LEAD, "path:lead")
    );
    let text = &rings[0].text;
    assert!(
        text.contains("task:r/7 ended with no word of what is left, and o/r#7 is open"),
        "{text}"
    );
    assert!(text.contains("--rest \"<what>\" --due <time>"), "{text}");
    // A restart, and every look until the next day.
    let mut ledger: Ledger =
        serde_json::from_str(&serde_json::to_string(&ledger).unwrap()).unwrap();
    for h in 42..65 {
        assert!(look(&s, &l(h), &mut ledger, h).is_empty(), "{h}");
    }
    let rings = look(&s, &l(65), &mut ledger, 65);
    assert_eq!(rings.len(), 1);
    assert_eq!(rings[0].to, ROOT);
    assert!(rings[0].text.contains("(its lead heard a day ago)"));
    for h in 66..200 {
        assert!(look(&s, &l(h), &mut ledger, h).is_empty(), "{h}");
    }
}

/// The same case with `task done --rest`: the rest is a task of its own with a time, the hub
/// rings that one, and the look says nothing. When that task is not there, it says the rest.
#[test]
fn a_rest_with_a_task_is_silent_and_one_without_is_said_in_its_own_words() {
    let s = end(fleet(), 17, Some("rest: the page; due 2030-12-28T21:00Z"));
    let l = || list(48, &[7], &[], &[(8, 16, true)]);
    let text = heard(&s, 48, l());
    assert!(
        text.contains("a rest that no task has (rest: the page; due"),
        "{text}"
    );
    let mut s = s;
    let rest = json!({"title": "the page", "url": "https://github.com/o/r/issues/7"});
    s.apply(&ev(17, W, "task.created", Some("task:r/7-rest"), rest));
    assert_eq!(heard(&s, 48, l()), "");
}

/// The day counts from the end of the pull request, merged or not, when that is later.
#[test]
fn the_day_counts_from_the_end_of_the_pull_request() {
    let s = end(fleet(), 17, None);
    for merged in [true, false] {
        let l = |h| list(h, &[7], &[], &[(8, 30, merged)]);
        assert_eq!(heard(&s, 53, l(53)), "");
        assert_ne!(heard(&s, 54, l(54)), "");
    }
}

/// The list forgets the end of a pull request after a month; what was said stays said.
#[test]
fn an_end_the_list_forgot_is_not_told_anew() {
    let s = end(fleet(), 17, None);
    let mut ledger = begun();
    assert_eq!(
        look(&s, &list(54, &[7], &[], &[(8, 30, true)]), &mut ledger, 54).len(),
        1
    );
    assert_eq!(
        look(&s, &list(78, &[7], &[], &[(8, 30, true)]), &mut ledger, 78).len(),
        1
    );
    assert!(look(&s, &list(800, &[7], &[], &[]), &mut ledger, 800).is_empty());
}

/// `--all` is a claim: with nothing merged it is named, with the issue closed too.
#[test]
fn all_with_nothing_on_main_is_named_and_with_a_merge_it_is_over() {
    let s = end(fleet(), 17, Some("all"));
    let text = heard(&s, 48, list(48, &[], &[], &[]));
    assert!(
        text.contains("said to be all of o/r#7, and no merged pull request about it is known"),
        "{text}"
    );
    let text = heard(&s, 48, list(48, &[], &[], &[(8, 16, false)]));
    assert!(
        text.contains("no merged pull request about it is known"),
        "closed, not merged: {text}"
    );
    assert_eq!(heard(&s, 48, list(48, &[], &[], &[(8, 16, true)])), "");
    let text = heard(&s, 48, list(48, &[7], &[], &[(8, 16, true)]));
    assert!(
        text.contains("it was merged, and the issue is open"),
        "{text}"
    );
    // What was merged before ends were noted is not known: no accusation.
    let mut l = list(48, &[], &[], &[]);
    l.repos.get_mut(REPO).unwrap().noted = Some(at(11));
    assert_eq!(heard(&s, 48, l), "");
}

#[test]
fn nothing_is_said_while_somebody_has_it_or_it_is_over() {
    let open = || list(48, &[7], &[], &[]);
    let ended = || end(fleet(), 17, None);
    assert_ne!(heard(&ended(), 48, open()), "", "the case itself");
    assert_eq!(
        heard(&ended(), 48, list(48, &[], &[], &[])),
        "",
        "the issue is closed"
    );
    assert_eq!(
        heard(&ended(), 48, list(48, &[7], &[(9, 7)], &[])),
        "",
        "a pull request"
    );
    let mut other = ended();
    let url = json!({"title": "t", "url": "https://github.com/o/r/issues/7"});
    other.apply(&ev(18, LEAD, "task.created", Some("task:r/7-b"), url));
    assert_eq!(heard(&other, 48, open()), "", "another task");
    for word in ["given up: no use", "all, no code: a trial"] {
        assert_eq!(
            heard(&end(fleet(), 17, Some(word)), 48, open()),
            "",
            "{word}"
        );
    }
    let mut asked = ended();
    let card = json!({"question": "q", "options": [], "reference": "o/r#7"});
    asked.apply(&ev(18, LEAD, "ask.raised", None, card));
    assert_eq!(heard(&asked, 48, open()), "", "a card");
    // A task still open is the hub's to ring by its due time.
    assert_eq!(heard(&fleet(), 48, open()), "");
}

/// What ended before the first look, another repository, and a list that was not read just now.
#[test]
fn only_what_can_be_known_is_named() {
    let s = end(fleet(), 17, None);
    let l = || list(48, &[7], &[], &[]);
    let mut late = Ledger::default();
    look(&State::default(), &List::default(), &mut late, 18);
    assert!(
        look(&s, &l(), &mut late, 48).is_empty(),
        "before the first look"
    );
    let other = due(&s, &l(), "o/other", &|_| false, begun(), at(48));
    assert!(other.0.is_empty());
    let mut ledger = begun();
    let mut unread = l();
    unread.repos.get_mut(REPO).unwrap().refused = Some("403".into());
    assert!(look(&s, &unread, &mut ledger, 48).is_empty(), "refused");
    assert!(
        look(&s, &list(47, &[7], &[], &[]), &mut ledger, 48).is_empty(),
        "an hour old"
    );
    assert_eq!(look(&s, &l(), &mut ledger, 48).len(), 1);
    // A list that fails later forgets nothing.
    assert!(look(&s, &unread, &mut ledger, 49).is_empty());
    assert!(look(&s, &list(50, &[7], &[], &[]), &mut ledger, 50).is_empty());
}

/// One message a day for a lead, whatever comes up in between; a new stage is named again.
#[test]
fn a_lead_gets_one_message_a_day() {
    let mut s = end(fleet(), 17, None);
    let two = "task:r/9";
    let url = json!({"title": "t", "url": "https://github.com/o/r/issues/9"});
    s.apply(&ev(11, LEAD, "task.created", Some(two), url));
    s.apply(&ev(
        11,
        LEAD,
        "task.assigned",
        Some(two),
        json!({"agent": W}),
    ));
    s.apply(&ev(
        20,
        W,
        "task.state",
        Some(two),
        json!({"state": "completed"}),
    ));
    let mut ledger = begun();
    let l = |h| list(h, &[7, 9], &[], &[]);
    assert_eq!(look(&s, &l(41), &mut ledger, 41).len(), 1);
    assert!(
        look(&s, &l(45), &mut ledger, 45).is_empty(),
        "the second waits"
    );
    let to = |r: &Vec<Ring>| r.iter().map(|r| r.to.clone()).collect::<Vec<_>>();
    let rings = look(&s, &l(65), &mut ledger, 65);
    assert_eq!(to(&rings), [LEAD, ROOT], "{rings:?}");
    let own = &rings[0].text;
    assert!(
        own.contains("task:r/9 ended") && !own.contains("task:r/7 ended"),
        "{own}"
    );
    let mut many = fleet();
    for n in 100..125u64 {
        let id = format!("task:r/{n}");
        many.apply(&ev(
            11,
            LEAD,
            "task.created",
            Some(&id),
            json!({"title": "t"}),
        ));
        many.apply(&ev(
            11,
            LEAD,
            "task.assigned",
            Some(&id),
            json!({"agent": W}),
        ));
        many.apply(&ev(
            12,
            W,
            "task.state",
            Some(&id),
            json!({"state": "completed"}),
        ));
    }
    let all: Vec<u64> = (100..125).collect();
    let mut ledger = begun();
    let text = look(&many, &list(48, &all, &[], &[]), &mut ledger, 48)
        .remove(0)
        .text;
    assert!(
        text.starts_with("25 pieces of work") && text.contains("and 5 more"),
        "{text}"
    );
    let next = look(&many, &list(72, &all, &[], &[]), &mut ledger, 72);
    let lead = next.iter().find(|r| r.to == LEAD).unwrap();
    assert!(lead.text.starts_with("5 pieces"), "{lead:?}");
}

#[test]
fn a_lead_that_is_gone_is_the_one_above() {
    let mut s = end(fleet(), 17, None);
    s.agents.remove(LEAD);
    let rings = look(&s, &list(48, &[7], &[], &[]), &mut begun(), 48);
    assert_eq!(rings[0].to, ROOT);
}

fn handed_in(mut s: State, h: i64) -> State {
    let text = format!("Head {}.", "a".repeat(40));
    let tell = json!({"to": LEAD, "kind": "READY", "ref": "o/r#8", "text": text});
    s.apply(&ev(h, W, "msg.sent", None, tell));
    s
}

/// 12 hours after a READY its lead hears once what it waits for, in the words of its task.
#[test]
fn a_ready_nobody_merged_is_named_after_twelve_hours_with_what_it_waits_for() {
    let s = handed_in(fleet(), 12);
    let l = |h| list(h, &[7], &[(8, 7)], &[]);
    let mut ledger = begun();
    assert!(look(&s, &l(23), &mut ledger, 23).is_empty());
    let text = look(&s, &l(24), &mut ledger, 24).remove(0).text;
    assert!(
        text.contains("o/r#8, READY since 27 Dec 12:00Z, has no verdict"),
        "{text}"
    );
    assert!(
        text.contains("nothing on record says what it waits for"),
        "{text}"
    );
    assert!(!text.contains("task done"), "{text}");
    assert!(look(&s, &l(40), &mut ledger, 40).is_empty(), "once");
    let mut waits = s.clone();
    let what = json!({"what": "every host runs 0.1.14"});
    waits.apply(&ev(13, W, "blocker.raised", Some(T), what));
    let text = heard(&waits, 24, l(24));
    assert!(
        text.contains("task:r/7 says it waits for: every host runs 0.1.14"),
        "{text}"
    );
}

/// A second READY of the same pull request is another piece: its lead hears of it first, whether
/// or not the coordinator had heard of the first one.
#[test]
fn a_newer_ready_is_told_to_the_lead_anew() {
    let l = |h| list(h, &[7], &[(8, 7)], &[]);
    let to = |r: &[Ring]| r.iter().map(|r| r.to.clone()).collect::<Vec<_>>();
    for root_heard in [false, true] {
        let s = handed_in(fleet(), 12);
        let mut ledger = begun();
        assert_eq!(to(&look(&s, &l(24), &mut ledger, 24)), [LEAD]);
        if root_heard {
            assert_eq!(to(&look(&s, &l(48), &mut ledger, 48)), [ROOT]);
        }
        // While the new one is under 12 hours old nobody hears, and it is not the old one.
        let s = handed_in(s, 60);
        assert!(look(&s, &l(71), &mut ledger, 71).is_empty());
        let rings = look(&s, &l(72), &mut ledger, 72);
        assert_eq!(to(&rings), [LEAD], "root heard of the first: {root_heard}");
        assert!(
            rings[0].text.contains("READY since 29 Dec 12:00Z"),
            "{rings:?}"
        );
        assert!(look(&s, &l(95), &mut ledger, 95).is_empty());
        assert_eq!(to(&look(&s, &l(96), &mut ledger, 96)), [ROOT]);
        assert!(look(&s, &l(200), &mut ledger, 200).is_empty());
    }
}

#[test]
fn a_ready_that_somebody_has_in_hand_or_another_pass_named_is_silent() {
    let l = || list(24, &[7], &[(8, 7)], &[]);
    let with = |kind: &str, by: &str, data: Value| {
        let mut s = handed_in(fleet(), 12);
        s.apply(&ev(13, by, kind, None, data));
        heard(&s, 24, l())
    };
    let sha = "a".repeat(40);
    let yes = json!({"repo": REPO, "pr": 8, "sha": sha, "verdict": "ready"});
    assert!(with("review.verdict", LEAD, yes).contains("is not merged"));
    let no = json!({"repo": REPO, "pr": 8, "sha": sha, "verdict": "changes"});
    assert_eq!(with("review.verdict", LEAD, no), "");
    let fix = json!({"to": W, "kind": "FIX", "ref": "o/r#8", "text": "this"});
    let text = with("msg.sent", LEAD, fix);
    let says = "told CHANGES, FIX or REVIEW on 27 Dec 13:00Z, of this or another one";
    assert!(text.contains(says), "a tell may mean another one: {text}");
    let draft = json!({"repo": REPO, "pr": 8, "state": "draft", "head": sha});
    let text = with("pr.state", "host:h", draft);
    assert!(text.contains("still a draft, has no verdict"), "{text}");
    let s = handed_in(fleet(), 12);
    assert_eq!(
        heard(&s, 24, list(24, &[7], &[], &[])),
        "",
        "not open on the forge"
    );
    // One voice: named by the pass of #2576 and #3185 in the last day, the pull request or the
    // task that links it.
    let named = |what: &str| due(&s, &l(), REPO, &|w| w == what, begun(), at(24)).0;
    assert!(named("o/r#8").is_empty());
    assert_eq!(named("o/r#1").len(), 1);
    let mut linked = s.clone();
    let url = json!({"title": "t", "url": "https://github.com/o/r/pull/8"});
    linked.apply(&ev(13, LEAD, "task.created", Some("task:r/after"), url));
    let by_task = due(
        &linked,
        &l(),
        REPO,
        &|w| w == "task:r/after",
        begun(),
        at(24),
    )
    .0;
    assert!(by_task.is_empty());
    let mut merges = s.clone();
    if let Some(PrLifecycle::Open(o)) = merges.prs.get_mut("o/r#8") {
        o.merge = MergeState::Requested {
            id: "m".into(),
            sha,
            host: "h".into(),
            by: LEAD.into(),
            since: at(13),
        };
    }
    assert_eq!(heard(&merges, 24, l()), "", "its merge runs");
}

/// Every set of facts has the stage the words of the plan give it.
#[test]
fn every_set_of_facts_has_its_stage() {
    let mut seen = std::collections::BTreeSet::new();
    for held in [false, true] {
        for word in [
            Word::None,
            Word::All,
            Word::NoCode,
            Word::Rest,
            Word::GivenUp,
        ] {
            for issue_open in [false, true] {
                for merged in [false, true] {
                    let f = Facts {
                        held,
                        word,
                        issue_open,
                        merged,
                    };
                    let stage = f.stage();
                    seen.insert(stage);
                    let want = if held {
                        Stage::InWork
                    } else if word == Word::All && !merged {
                        Stage::NotOnMain
                    } else if !issue_open || matches!(word, Word::NoCode | Word::GivenUp) {
                        Stage::Over
                    } else {
                        match word {
                            Word::All => Stage::LeftOpen,
                            Word::Rest => Stage::RestLost,
                            _ => Stage::Unsaid,
                        }
                    };
                    assert_eq!(stage, want, "{f:?}");
                }
            }
        }
    }
    assert_eq!(seen.len(), 6);
}

/// What `doctor` says of it.
#[test]
fn doctor_names_what_stands_and_counts_the_ends_without_a_word() {
    let s = end(fleet(), 17, None);
    let l = || list(48, &[7], &[], &[]);
    let mut ledger = begun();
    assert!(
        findings(&s, &l(), REPO, &Ledger::default(), at(48)).is_empty(),
        "no look yet"
    );
    look(&s, &l(), &mut ledger, 48);
    let said = findings(&s, &l(), REPO, &ledger, at(48));
    assert_eq!(said.len(), 1);
    let detail = &said[0].detail;
    assert!(
        detail.contains("task:r/7 ended") && detail.contains("1 of 1 ends"),
        "{detail}"
    );
    let old = list(40, &[7], &[], &[]);
    assert!(
        findings(&s, &old, REPO, &ledger, at(48)).is_empty(),
        "an old list"
    );
}
