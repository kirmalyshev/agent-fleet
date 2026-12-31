use super::*;
use crate::event::Event;
use crate::release_wait::tests::{ID, LEAD, TASK, blocked, ev, fold, log, tell, up};
use serde_json::json;

const ROOT: &str = "agent:h/s/root";
const OWN: &str = "task:r/9-own";

fn sha() -> String {
    "0123456789abcdef".repeat(3)[..40].to_string()
}

fn verdict(min: i64, word: &str) -> Event {
    let data = json!({ "repo": "o/r", "pr": 7, "sha": sha(), "verdict": word });
    ev(min, LEAD, None, "review.verdict", data)
}

/// `s` with every agent at rest since now.
fn rests(mut s: State) -> State {
    for a in s.agents.values_mut() {
        (a.since, a.worked) = (Utc::now(), None);
    }
    s
}

/// `ID` handed o/r#7 in and got its yes, and nothing keeps it but the time.
fn waits() -> State {
    let mut log = log(&sha());
    log.push(verdict(30, "ready"));
    rests(fold(up(), &log))
}

fn after(s: &State, min: i64, ledger: &mut Ledger) -> Vec<Ring> {
    let now = Utc::now() + Duration::minutes(min);
    let (rings, left) = let_go(s, &|_| true, ledger.clone(), now);
    *ledger = left;
    // The titles in the log are "last steps" and "own words".
    for r in &rings {
        assert!(
            !r.text.contains("last steps") && !r.text.contains("own words"),
            "{r:?}"
        );
    }
    rings
}

/// The one line due after 12 hours.
fn line(s: &State) -> String {
    let mut rings = after(s, 12 * 60, &mut Ledger::default());
    assert_eq!(rings.len(), 1, "{rings:?}");
    rings.remove(0).text
}

fn silent(s: &State) -> bool {
    after(s, 12 * 60, &mut Ledger::default()).is_empty()
}

#[test]
fn a_lead_hears_once_after_twelve_hours_that_its_agent_may_go() {
    let s = waits();
    let mut ledger = Ledger::default();
    assert!(after(&s, 12 * 60 - 1, &mut ledger).is_empty());
    let rings = after(&s, 12 * 60, &mut ledger);
    assert_eq!(rings.len(), 1, "{rings:?}");
    assert_eq!(
        (rings[0].to.as_str(), rings[0].reference.as_str()),
        (LEAD, "rest:lead")
    );
    let text = &rings[0].text;
    assert!(
        text.contains("READY for o/r#7 has its yes: nothing on record"),
        "{text}"
    );
    assert!(
        text.contains("it may go: `agent-fleet retire t-1`"),
        "{text}"
    );
    // Not again: the next pass, a day later, a restart, a new rest.
    assert!(after(&s, 12 * 60 + 5, &mut ledger).is_empty());
    let kept = serde_json::to_string(&ledger).unwrap();
    let mut ledger: Ledger = serde_json::from_str(&kept).unwrap();
    assert!(after(&s, 36 * 60, &mut ledger).is_empty());
    // Another pull request is another line; the old one is forgotten once it is over.
    let mut next = s.clone();
    let pr = next.prs.remove("o/r#7").unwrap();
    assert!(after(&next, 36 * 60, &mut ledger).is_empty());
    assert!(ledger.let_go.is_empty());
    next.prs.insert("o/r#8".into(), pr);
    assert_eq!(after(&next, 36 * 60, &mut ledger).len(), 1);
}

#[test]
fn a_file_of_before_loads() {
    let old = json!({ "leads": {}, "started": {}, "all": null });
    let ledger: Ledger = serde_json::from_value(old).unwrap();
    assert_eq!(ledger, Ledger::default());
}

#[test]
fn what_is_missing_is_named_with_what_meets_it() {
    let mut log = log(&sha());
    log.retain(|e| e.task.as_deref() != Some(TASK));
    log.push(verdict(30, "ready"));
    let text = line(&rests(fold(up(), &log)));
    assert!(text.contains("this is missing:"), "{text}");
    assert!(
        text.contains("no open task links o/r#7: agent-fleet task add"),
        "{text}"
    );
    assert!(!text.contains("may go"), "{text}");
}

/// The cleanup takes such an agent by itself, so one that still stands is often one its host
/// refused: "may go" would send the lead into the same refusal.
#[test]
fn a_refusal_of_its_host_is_said_in_place_of_may_go() {
    let refused = |s: State, why: &str| {
        let data = json!({ "agent": ID, "host": "h", "rule": "idle.task_ended" });
        let mut ask = ev(0, "host:h", None, "retire.requested", data);
        ask.ts = Utc::now() + Duration::minutes(6);
        let data = json!({ "agent": ID, "ok": false, "outcome": "refused", "text": why });
        let mut said = ev(0, "host:h", None, "retire.result", data);
        (said.ts, said.re) = (ask.ts, Some(ask.id.clone()));
        fold(s, &[ask, said])
    };
    let text = line(&refused(waits(), "2 files are\nnot committed"));
    assert!(
        text.contains("and was refused: 2 files are not committed"),
        "{text}"
    );
    assert!(!text.contains("may go"), "{text}");
    let text = line(&refused(waits(), &"x".repeat(900)));
    assert!(text.ends_with('…') && text.len() < 450, "{text}");
}

/// What keeps it is said first, and nobody is told to give the task up.
#[test]
fn an_agent_kept_on_purpose_gets_its_one_line() {
    let own = json!({ "title": "own words" });
    let held = |blocker: Event| {
        let given = json!({ "agent": ID });
        let log = [
            ev(31, LEAD, Some(OWN), "task.created", own.clone()),
            ev(32, LEAD, Some(OWN), "task.assigned", given),
            blocker,
        ];
        rests(fold(waits(), &log))
    };
    let dep = json!({ "on": TASK });
    for (blocker, what) in [
        (blocked(33, OWN), "held: every host runs 0.1.14"),
        (
            ev(33, LEAD, Some(OWN), "task.dep.added", dep),
            "held: waits for task:r/7-release",
        ),
    ] {
        let s = held(blocker);
        let text = line(&s);
        let first = format!("({what}). If that is meant, nothing is to do; if not, to let it go");
        assert!(text.contains(&first), "{text}");
        assert!(text.contains("1 open task(s)"), "{text}");
        // The blocker is two hours old, the rest is not: the agent's own stop counts.
        assert!(after(&s, 11 * 60, &mut Ledger::default()).is_empty());
    }
}

/// Every other rest says itself who has to act, also when the agent is held beside it.
#[test]
fn nothing_is_said_while_somebody_has_to_act() {
    let hold = |s: State| {
        let mut s = fold(
            s,
            &[
                ev(
                    40,
                    LEAD,
                    Some(OWN),
                    "task.created",
                    json!({ "title": "own words" }),
                ),
                ev(41, LEAD, Some(OWN), "task.assigned", json!({ "agent": ID })),
                blocked(42, OWN),
            ],
        );
        s = rests(s);
        s
    };
    let unjudged = || rests(fold(up(), &log(&sha())));
    let changes = || rests(fold(waits(), &[verdict(31, "changes")]));
    let asked = || rests(fold(waits(), &[tell(31, LEAD, ID, "CHANGES", "this")]));
    for (what, s) in [
        ("no verdict", unjudged()),
        ("CHANGES", changes()),
        ("told", asked()),
    ] {
        assert!(silent(&s), "{what}");
        assert!(silent(&hold(s)), "{what}, and held");
    }
    assert!(!silent(&hold(waits())));
    let mut works = waits();
    works.agents.get_mut(ID).unwrap().state = AgentState::Working;
    assert!(silent(&works), "it works");
    let mut stopped = waits();
    stopped.agents.get_mut(ID).unwrap().state = AgentState::Blocked;
    assert!(silent(&stopped), "a question of its program");
    let mut no_ready = waits();
    for pr in no_ready.prs.values_mut() {
        if let PrLifecycle::Open(o) = pr {
            o.ready = None;
        }
    }
    assert!(silent(&no_ready), "no READY");
    let data = json!({ "agent": ID, "host": "h" });
    let leaves = fold(waits(), &[ev(50, LEAD, None, "retire.requested", data)]);
    assert!(silent(&leaves), "its retire runs");
    // Its lead keeps it at rest itself (#2576): nothing to ask until that is over.
    let word = |hours: i64| {
        let until = Utc::now() + Duration::hours(hours);
        let data = json!({ "agent": ID, "what": "a trial", "wake_at": until });
        rests(fold(waits(), &[ev(50, LEAD, None, "blocker.raised", data)]))
    };
    assert!(silent(&word(13)));
    assert!(!silent(&word(11)), "the word is over");
}

#[test]
fn two_agents_of_one_lead_are_one_tell_and_a_lead_that_is_gone_is_the_coordinator() {
    let mut s = waits();
    let other = "agent:h/s/t-2";
    let (a, role) = (s.agents[ID].clone(), s.roles[ID].clone());
    s.agents.insert(other.into(), a);
    s.roles.insert(other.into(), role);
    let mut pr = s.prs["o/r#7"].clone();
    if let PrLifecycle::Open(o) = &mut pr {
        o.implementer = Some(other.into());
    }
    s.prs.insert("o/r#8".into(), pr);
    let text = line(&s);
    assert!(
        text.contains("t-1 has rested") && text.contains(". t-2 has rested"),
        "{text}"
    );
    // A host tells only its own leads.
    let (none, ledger) = let_go(
        &s,
        &|_| false,
        Ledger::default(),
        Utc::now() + Duration::hours(13),
    );
    assert!(none.is_empty() && ledger.let_go.is_empty());
    s.agents.remove(LEAD);
    let rings = after(&s, 12 * 60, &mut Ledger::default());
    assert_eq!((rings.len(), rings[0].to.as_str()), (1, ROOT), "{rings:?}");
}
