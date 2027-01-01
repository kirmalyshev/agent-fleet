//! The host's pass over its `[leads]`, driven with folded events at explicit times. Each case
//! of the #1266 review has its test here.

use super::*;
use crate::event::{
    Actor, ActorKind, AgentDown, AgentRenamed, AgentRole, AgentState, AgentUp, RetireOutcome,
    RetireRequested, RetireResult, SpawnRequested, SpawnResult,
};

const ME: &str = "agent:h/s/lead-x";
const NEXT: &str = "agent:h/s/lead-x-2";

fn ev_as(actor: &str, body: Known) -> Envelope<Known> {
    let kind = if actor.starts_with("host:") {
        ActorKind::Host
    } else {
        ActorKind::Agent
    };
    Envelope::new(
        Actor {
            kind,
            id: actor.into(),
        },
        "s",
        body,
    )
}

/// Folds `e` as written at `at`; returns its id.
fn fold(s: &mut State, e: Envelope<Known>, at: DateTime<Utc>) -> String {
    let mut e = e.into_event();
    e.ts = at;
    s.apply(&e);
    e.id
}

fn decl(name: &str, host: &str, brief: &str) -> LeadDecl {
    LeadDecl {
        name: name.into(),
        profile: "claude".into(),
        host: host.into(),
        brief: brief.into(),
    }
}

fn decls() -> BTreeMap<String, LeadDecl> {
    BTreeMap::from([("o/r".to_string(), decl("lead-x", "h", "~/b/lead-x.md"))])
}

fn free(_: &LeadDecl) -> Option<(Cause, String)> {
    None
}

fn me<'a>(blocked: &'a dyn Fn(&LeadDecl) -> Option<(Cause, String)>) -> Me<'a> {
    Me {
        host: "h",
        session: "s",
        blocked,
    }
}

fn brief_ok(_: &str) -> Result<String, String> {
    Ok("you lead o/r".into())
}

fn starts(acts: &[Act]) -> usize {
    acts.iter().filter(|a| matches!(a, Act::Start(_))).count()
}

fn tells(acts: &[Act]) -> Vec<&str> {
    acts.iter()
        .filter_map(|a| match a {
            Act::Tell { text, .. } | Act::Stop { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// The host's pass at `now` over `d`, with the hub folding what it writes.
fn pass_with(
    s: &mut State,
    d: &BTreeMap<String, LeadDecl>,
    seen: &mut Seen,
    blocked: &dyn Fn(&LeadDecl) -> Option<(Cause, String)>,
    now: DateTime<Utc>,
) -> Vec<Act> {
    let acts = plan(s, d, &me(blocked), &brief_ok, seen, now);
    for a in &acts {
        match a {
            Act::Declare(leads) => {
                let body = Known::LeadDeclared(LeadDeclared {
                    host: "h".into(),
                    leads: leads.clone(),
                });
                fold(s, ev_as("host:h", body), now);
            }
            Act::Start(r) => {
                fold(s, ev_as("host:h", Known::SpawnRequested(r.clone())), now);
            }
            Act::Stop { repo, why, .. } => {
                let body = Known::LeadStopped(LeadStopped {
                    host: "h".into(),
                    repo: repo.clone(),
                    why: why.clone(),
                });
                fold(s, ev_as("host:h", body), now);
            }
            Act::Tell { .. } => {}
        }
    }
    acts
}

fn pass(s: &mut State, seen: &mut Seen, now: DateTime<Utc>) -> Vec<Act> {
    pass_with(s, &decls(), seen, &free, now)
}

fn slot(s: &State) -> &LeadSlot {
    &s.standing_leads["o/r"]
}

/// The answer to the slot's pending start.
fn answer(s: &mut State, ok: bool, error: Option<&str>, at: DateTime<Utc>) {
    let LeadPhase::Starting { request, .. } = slot(s).phase().clone() else {
        panic!("not starting: {:?}", slot(s).phase());
    };
    let agent = slot(s).holder.clone();
    let mut e = ev_as(
        "host:h",
        Known::SpawnResult(SpawnResult {
            agent,
            ok,
            pane: None,
            worktree: None,
            error: error.map(str::to_string),
            branch: None,
            model: None,
        }),
    );
    e.re = Some(request);
    fold(s, e, at);
}

fn up(s: &mut State, agent: &str, at: DateTime<Utc>) {
    let body = Known::AgentUp(AgentUp {
        agent: agent.into(),
        host: "h".into(),
        kind: None,
        state: AgentState::Idle,
        pane: None,
    });
    fold(s, ev_as("host:h", body), at);
}

fn down(s: &mut State, agent: &str, at: DateTime<Utc>) {
    let body = Known::AgentDown(AgentDown {
        agent: agent.into(),
        reason: None,
        session: None,
    });
    fold(s, ev_as("host:h", body), at);
}

/// Declared, started after the wait and up: the usual start. Returns the start's time.
fn started_and_up(s: &mut State, seen: &mut Seen, t0: DateTime<Utc>) -> DateTime<Utc> {
    pass(s, seen, t0);
    let t = t0 + DOWN_WAIT;
    assert_eq!(starts(&pass(s, seen, t)), 1);
    answer(s, true, None, t);
    up(s, ME, t);
    assert!(matches!(slot(s).phase(), LeadPhase::Up { .. }));
    t
}

#[test]
fn a_missing_lead_is_declared_then_started_once_as_a_domain_lead_under_the_root() {
    let mut s = State::default();
    let mut seen = Seen::default();
    let t0 = Utc::now();
    let acts = pass(&mut s, &mut seen, t0);
    assert!(
        matches!(&acts[..], [Act::Declare(l)] if l.len() == 1 && l[0].agent == ME),
        "{acts:?}"
    );
    // Missing since the declaration: nothing before DOWN_WAIT.
    assert!(pass(&mut s, &mut seen, t0 + EVERY).is_empty());
    let acts = pass(&mut s, &mut seen, t0 + DOWN_WAIT);
    let Some(Act::Start(r)) = acts.first() else {
        panic!("{acts:?}");
    };
    assert_eq!(r.level, Some(Level::DomainLead));
    assert_eq!(r.lead.as_deref(), Some(COORDINATOR));
    assert!(r.in_place && r.repo == "o/r" && r.profile == "claude" && r.agent == ME);
    assert_eq!(r.brief, "you lead o/r");
    // Pending: nothing; answered ok, not up yet: still nothing within the grace.
    let t = t0 + DOWN_WAIT + RETRY + EVERY;
    assert!(pass(&mut s, &mut seen, t).is_empty());
    answer(&mut s, true, None, t);
    assert!(pass(&mut s, &mut seen, t + EVERY).is_empty());
    up(&mut s, ME, t + EVERY);
    assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
    assert!(findings(&s, t + EVERY).is_empty());
}

#[test]
fn after_a_handoff_the_replacement_holds_the_lead_and_no_second_one_starts_a_day_later() {
    // #1266 review 1: the holder is stored, not derived from spawn records that expire.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t0 = Utc::now();
    let t = started_and_up(&mut s, &mut seen, t0);
    let th = t + Duration::hours(30);
    // The handoff names the replaced agent by its start's spawn id (#640's next phase).
    let start = slot(&s).starts[0].request.clone();
    let mut r: SpawnRequested = serde_json::from_value(serde_json::json!({
        "name": "lead-x-2", "agent": NEXT, "host": "h", "session": "s", "repo": "o/r",
        "branch": "lead-x-2", "profile": "claude", "brief": "b", "why": "handoff"
    }))
    .unwrap();
    r.replaces = Some(start);
    let id = fold(
        &mut s,
        ev_as("host:h", Known::SpawnRequested(Box::new(r))),
        th,
    );
    assert!(
        matches!(slot(&s).phase(), LeadPhase::HandingOver { to, .. } if to == NEXT),
        "{:?}",
        slot(&s).phase()
    );
    let mut e = ev_as(
        "host:h",
        Known::SpawnResult(SpawnResult {
            agent: NEXT.into(),
            ok: true,
            pane: None,
            worktree: None,
            error: None,
            branch: None,
            model: None,
        }),
    );
    e.re = Some(id);
    fold(&mut s, e, th);
    up(&mut s, NEXT, th);
    down(&mut s, ME, th + EVERY);
    assert_eq!(slot(&s).holder, NEXT);
    assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
    for h in [1, 25, 60] {
        let later = th + Duration::hours(h);
        assert_eq!(starts(&pass(&mut s, &mut seen, later)), 0, "{h} h later");
    }
    // The replacement going down is the lead going down: its id is started, not the old one.
    let td = th + Duration::hours(61);
    down(&mut s, NEXT, td);
    let acts = pass(&mut s, &mut seen, td + DOWN_WAIT);
    let Some(Act::Start(r)) = acts.first() else {
        panic!("{acts:?}");
    };
    assert_eq!(r.agent, NEXT);
}

#[test]
fn a_lead_that_keeps_dying_is_stopped_after_three_starts_and_the_root_is_told_once() {
    // #1266 review 2 and 3: a cap on starts, stored in the log, so a host restart (a fresh
    // `Seen` on every pass here) cannot lift it.
    let mut s = State::default();
    let t0 = Utc::now();
    let mut seen = Seen::default();
    let mut t = started_and_up(&mut s, &mut seen, t0);
    let (mut n, mut stops, mut told) = (1, 0, 0);
    for _ in 0..180 {
        if matches!(slot(&s).phase(), LeadPhase::Up { .. }) {
            down(&mut s, ME, t);
        }
        t += EVERY;
        let acts = pass(&mut s, &mut Seen::default(), t);
        n += starts(&acts);
        stops += acts
            .iter()
            .filter(|a| matches!(a, Act::Stop { .. }))
            .count();
        told += tells(&acts).len();
        if starts(&acts) == 1 {
            answer(&mut s, true, None, t);
            up(&mut s, ME, t);
        }
    }
    assert_eq!(n, START_CAP, "starts in three hours");
    assert_eq!((stops, told), (1, 1));
    assert!(matches!(slot(&s).phase(), LeadPhase::Stopped { .. }));
    let f = findings(&s, t);
    assert!(f.len() == 1 && f[0].1.contains("STOPPED"), "{f:?}");
    // Up by hand: it leaves Stopped.
    up(&mut s, ME, t);
    assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
}

#[test]
fn failed_starts_are_one_per_retry_window_even_across_host_restarts() {
    let mut s = State::default();
    let t0 = Utc::now();
    pass(&mut s, &mut Seen::default(), t0);
    let mut n = 0;
    for m in 1..=60 {
        let t = t0 + Duration::minutes(m);
        let acts = pass(&mut s, &mut Seen::default(), t);
        if starts(&acts) == 1 {
            n += 1;
            answer(&mut s, false, Some("unknown profile"), t);
        }
    }
    assert!(n <= START_CAP, "{n} starts in an hour");
    assert!(
        matches!(slot(&s).phase(), LeadPhase::Stopped { why, .. } if why.contains("unknown profile"))
    );
}

/// `retire --replace-lead` of the lead, asked at `at`; returns the request's id.
fn ask_retire(s: &mut State, at: DateTime<Utc>) -> String {
    let body = Known::RetireRequested(RetireRequested {
        agent: ME.into(),
        host: "h".into(),
        decide: None,
        rule: None,
        replace_lead: Some("moving the work".into()),
    });
    fold(s, ev_as("agent:h/s/coordinator", body), at)
}

fn answer_retire(s: &mut State, re: &str, outcome: RetireOutcome, at: DateTime<Utc>) {
    let r = RetireResult::new(ME.into(), outcome, "t".into());
    let mut e = ev_as("host:h", Known::RetireResult(r));
    e.re = Some(re.into());
    fold(s, e, at);
}

#[test]
fn a_retire_with_replace_lead_stops_the_lead_until_its_declaration_changes() {
    // #1266 review 4.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now());
    let re = ask_retire(&mut s, t);
    down(&mut s, ME, t);
    answer_retire(&mut s, &re, RetireOutcome::Retired, t);
    assert!(matches!(slot(&s).phase(), LeadPhase::Stopped { .. }));
    assert_eq!(starts(&pass(&mut s, &mut seen, t + Duration::hours(2))), 0);
    // A changed declaration (another brief) starts afresh.
    let mut d = decls();
    d.get_mut("o/r").unwrap().brief = "~/b/new.md".into();
    let t2 = t + Duration::hours(3);
    pass_with(&mut s, &d, &mut seen, &free, t2);
    assert!(matches!(slot(&s).phase(), LeadPhase::Missing { .. }));
    assert_eq!(
        starts(&pass_with(&mut s, &d, &mut seen, &free, t2 + DOWN_WAIT)),
        1
    );
}

#[test]
fn a_refused_retire_leaves_the_lead_up_and_started_again_when_it_dies_later() {
    // Second review of #1266, point 5: the result stops the slot, not the request.
    for outcome in [
        RetireOutcome::Refused,
        RetireOutcome::Kept,
        RetireOutcome::Expired,
    ] {
        let mut s = State::default();
        let mut seen = Seen::default();
        let t = started_and_up(&mut s, &mut seen, Utc::now());
        let re = ask_retire(&mut s, t);
        assert!(
            matches!(slot(&s).phase(), LeadPhase::Retiring { .. }),
            "asked is not stopped: {:?}",
            slot(&s).phase()
        );
        answer_retire(&mut s, &re, outcome, t + EVERY);
        assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
        assert!(findings(&s, t + Duration::hours(1)).is_empty());
        let td = t + Duration::hours(5);
        down(&mut s, ME, td);
        assert_eq!(starts(&pass(&mut s, &mut seen, td + DOWN_WAIT)), 1);
    }
}

#[test]
fn a_lead_being_retired_is_not_started_whatever_goes_up_or_down_before_the_result() {
    // Point 5: a host restart re-ups the agent between the request and its down.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now());
    let re = ask_retire(&mut s, t);
    up(&mut s, ME, t + EVERY);
    down(&mut s, ME, t + EVERY);
    for m in 2..18 {
        assert!(pass(&mut s, &mut seen, t + Duration::minutes(m)).is_empty());
    }
    // No answer: doctor says so.
    let late = t + RETIRE_WAIT;
    let f = findings(&s, late);
    assert!(f.len() == 1 && f[0].1.contains("being retired"), "{f:?}");
    answer_retire(&mut s, &re, RetireOutcome::Retired, late);
    assert!(matches!(slot(&s).phase(), LeadPhase::Stopped { .. }));
    assert_eq!(
        starts(&pass(&mut s, &mut seen, late + Duration::hours(9))),
        0
    );
    // The same answer again, after a person started it by hand, stops nothing.
    up(&mut s, ME, late + Duration::hours(10));
    answer_retire(
        &mut s,
        &re,
        RetireOutcome::Retired,
        late + Duration::hours(10),
    );
    assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
}

#[test]
fn a_renamed_lead_is_followed_and_not_started_again_under_its_old_name() {
    // #1266 review 5.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now());
    let body = Known::AgentRenamed(AgentRenamed {
        agent: "agent:h/s/af-lead".into(),
        pane: "p1".into(),
        from: Some(ME.into()),
        rule: "pane-name-memory".into(),
        prev: None,
    });
    fold(&mut s, ev_as("host:h", body), t);
    assert_eq!(slot(&s).holder, "agent:h/s/af-lead");
    let acts = pass(&mut s, &mut seen, t + Duration::hours(30));
    assert!(acts.is_empty(), "{acts:?}");
}

#[test]
fn a_lead_renamed_by_command_keeps_its_declared_name_and_no_second_one_starts() {
    // Second review of #1266, point 1: `agent-fleet rename` moves the id in the whole state.
    let new = "agent:h/s/af-lead";
    let mut s = State::default();
    s.follows_renames("h");
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now());
    let rename = |from: &str, to: &str| {
        let body = Known::AgentRenamed(AgentRenamed {
            agent: to.into(),
            pane: "p1".into(),
            from: Some(from.into()),
            rule: "rename".into(),
            prev: None,
        });
        ev_as(from, body)
    };
    fold(&mut s, up_in_pane(ME), t);
    let e = rename(ME, new);
    assert_eq!(s.refuses_rename(&e.clone().into_event()), None);
    fold(&mut s, e, t);
    assert_eq!(
        (slot(&s).agent.as_str(), slot(&s).holder.as_str()),
        (ME, new)
    );
    for m in 1..60 {
        let acts = pass(&mut s, &mut seen, t + Duration::minutes(m));
        assert!(acts.is_empty(), "minute {m}: {acts:?}");
    }
    // The declared name is no record of an agent: the lead may take it back.
    let back = rename(new, ME);
    assert_eq!(s.refuses_rename(&back.clone().into_event()), None);
    fold(&mut s, back, t + Duration::hours(1));
    assert_eq!(slot(&s).holder, ME);
    // A refused rename moves nothing.
    fold(
        &mut s,
        rename(ME, "agent:h/other/x"),
        t + Duration::hours(1),
    );
    assert_eq!(slot(&s).holder, ME);
}

fn up_in_pane(agent: &str) -> Envelope<Known> {
    ev_as(
        "host:h",
        Known::AgentUp(AgentUp {
            agent: agent.into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: Some("p1".into()),
        }),
    )
}

/// A handoff of `ME` to `NEXT`, answered ok at `at`; the replacement is not up yet.
fn hand_over(s: &mut State, at: DateTime<Utc>) {
    hand_over_answered(s, true, at);
}

fn hand_over_answered(s: &mut State, ok: bool, at: DateTime<Utc>) {
    let mut r: SpawnRequested = serde_json::from_value(serde_json::json!({
        "name": "lead-x-2", "agent": NEXT, "host": "h", "session": "s", "repo": "o/r",
        "branch": "lead-x-2", "profile": "claude", "brief": "b", "why": "handoff"
    }))
    .unwrap();
    r.replaces = slot(s).starts.last().map(|l| l.request.clone());
    let id = fold(s, ev_as("host:h", Known::SpawnRequested(Box::new(r))), at);
    let mut e = ev_as(
        "host:h",
        Known::SpawnResult(SpawnResult {
            agent: NEXT.into(),
            ok,
            pane: None,
            worktree: None,
            error: None,
            branch: None,
            model: None,
        }),
    );
    e.re = Some(id);
    fold(s, e, at);
}

#[test]
fn a_fleet_toml_missing_for_a_moment_after_a_handoff_starts_no_second_lead() {
    // Second review of #1266, point 2.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now());
    hand_over(&mut s, t);
    up(&mut s, NEXT, t);
    down(&mut s, ME, t);
    let none = BTreeMap::new();
    assert!(pass_with(&mut s, &none, &mut seen, &free, t + EVERY).is_empty());
    assert_eq!(slot(&s).holder, NEXT);
    for m in 2..60 {
        let acts = pass(&mut s, &mut seen, t + Duration::minutes(m));
        assert!(acts.is_empty(), "minute {m}: {acts:?}");
    }
    // The next gap is counted anew.
    let t = t + Duration::hours(1);
    assert!(pass_with(&mut s, &none, &mut seen, &free, t).is_empty());
}

fn role(s: &mut State, agent: &str, domain: Option<&str>, at: DateTime<Utc>) {
    let body = Known::AgentRole(AgentRole {
        agent: agent.into(),
        level: Some(Level::DomainLead),
        lead: None,
        domain: domain.map(str::to_string),
    });
    fold(s, ev_as("agent:h/s/coordinator", body), at);
}

#[test]
fn a_new_slot_takes_the_lead_its_host_spawned_for_the_repository_before() {
    // Point 2, at the first rollout: a lead runs under another name.
    let old = "agent:h/s/earlier-lead";
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = Utc::now();
    let r: SpawnRequested = serde_json::from_value(serde_json::json!({
        "name": "earlier-lead", "agent": old, "host": "h", "session": "s", "repo": "O/r",
        "branch": "earlier-lead", "profile": "claude", "brief": "b", "why": "w",
        "level": "domain-lead"
    }))
    .unwrap();
    fold(
        &mut s,
        ev_as("agent:h/s/coordinator", Known::SpawnRequested(Box::new(r))),
        t,
    );
    role(&mut s, old, None, t);
    up(&mut s, old, t);
    for m in 0..60 {
        let acts = pass(&mut s, &mut seen, t + Duration::minutes(m));
        assert_eq!(starts(&acts), 0, "minute {m}: {acts:?}");
        assert!(tells(&acts).is_empty(), "minute {m}: {acts:?}");
    }
    assert_eq!(slot(&s).holder, old);
    assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
}

#[test]
fn a_new_slot_starts_nothing_while_a_lead_that_may_be_its_own_is_up_and_the_root_hears_once() {
    // Point 2: the running lead's spawn record is gone. Its domain names the repository, or
    // nothing tells what it leads.
    let other = "agent:h/s/earlier-lead";
    for domain in [Some("o/r"), None] {
        let mut s = State::default();
        let mut seen = Seen::default();
        let t = Utc::now();
        role(&mut s, other, domain, t);
        up(&mut s, other, t);
        let mut told = 0;
        for m in 0..60 {
            let acts = pass(&mut s, &mut seen, t + Duration::minutes(m));
            assert_eq!(starts(&acts), 0, "minute {m}: {acts:?}");
            assert!(tells(&acts).iter().all(|x| x.contains(other)));
            told += tells(&acts).len();
        }
        assert_eq!(told, 1);
        // Named in the file, it holds the lead.
        let mut d = decls();
        d.get_mut("o/r").unwrap().name = "earlier-lead".into();
        pass_with(&mut s, &d, &mut seen, &free, t + Duration::hours(1));
        assert_eq!(slot(&s).holder, other);
        assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
    }
}

#[test]
fn a_domain_lead_of_another_repository_holds_no_start_back() {
    let other = "agent:h/s/other-lead";
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = Utc::now();
    role(&mut s, other, None, t);
    up(&mut s, other, t);
    let usage: Known = serde_json::from_value(serde_json::json!({
        "type": "agent.usage", "data": { "agent": other, "cwd": "/w/elsewhere" }
    }))
    .unwrap();
    fold(&mut s, ev_as("host:h", usage), t);
    pass(&mut s, &mut seen, t);
    assert_eq!(starts(&pass(&mut s, &mut seen, t + DOWN_WAIT)), 1);
}

const NAMED: &str = "agent:h/s/lead-y";

/// The lead is up as `ME` and the entry's name becomes `lead-y`. Returns the entry and the time.
fn renamed_entry(s: &mut State, seen: &mut Seen) -> (BTreeMap<String, LeadDecl>, DateTime<Utc>) {
    let t = started_and_up(s, seen, Utc::now());
    let mut d = decls();
    d.get_mut("o/r").unwrap().name = "lead-y".into();
    for m in 1..60 {
        let acts = pass_with(s, &d, seen, &free, t + Duration::minutes(m));
        assert_eq!(starts(&acts), 0, "minute {m}: {acts:?}");
    }
    assert_eq!(slot(s).holder, ME, "it keeps the lead while it runs");
    (d, t + Duration::hours(1))
}

#[test]
fn a_changed_name_takes_the_lead_when_the_old_one_dies_and_the_old_is_not_started_again() {
    // Third review of #1266, a minor point.
    let mut s = State::default();
    let mut seen = Seen::default();
    let (d, t) = renamed_entry(&mut s, &mut seen);
    down(&mut s, ME, t);
    // Its old session offered back within the wait keeps the lead.
    assert_eq!(
        starts(&pass_with(&mut s, &d, &mut seen, &free, t + EVERY)),
        0
    );
    up(&mut s, ME, t + EVERY);
    assert_eq!(slot(&s).holder, ME);
    let t = t + Duration::hours(1);
    down(&mut s, ME, t);
    let mut asked = Vec::new();
    for m in 0..60 {
        let at = t + Duration::minutes(m);
        for a in pass_with(&mut s, &d, &mut seen, &free, at) {
            let Act::Start(r) = a else {
                panic!("minute {m}: {a:?}");
            };
            asked.push(r.agent.clone());
            answer(&mut s, true, None, at);
            up(&mut s, NAMED, at);
        }
    }
    assert_eq!(asked, [NAMED]);
    assert_eq!(slot(&s).holder, NAMED);
    assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
}

#[test]
fn a_retired_lead_gives_way_to_the_name_its_entry_already_has() {
    let mut s = State::default();
    let mut seen = Seen::default();
    let (d, t) = renamed_entry(&mut s, &mut seen);
    let re = ask_retire(&mut s, t);
    down(&mut s, ME, t);
    answer_retire(&mut s, &re, RetireOutcome::Retired, t);
    let acts = pass_with(&mut s, &d, &mut seen, &free, t + DOWN_WAIT);
    let Some(Act::Start(r)) = acts.first() else {
        panic!("{acts:?}");
    };
    assert_eq!(r.agent, NAMED);
}

#[test]
fn a_new_name_already_up_by_hand_takes_the_lead_when_the_old_one_goes() {
    // Up before the old one goes, or just after.
    for before in [true, false] {
        let mut s = State::default();
        let mut seen = Seen::default();
        let (d, t) = renamed_entry(&mut s, &mut seen);
        if before {
            up(&mut s, NAMED, t);
            assert_eq!(slot(&s).holder, ME);
        }
        down(&mut s, ME, t);
        if !before {
            up(&mut s, NAMED, t);
        }
        assert_eq!(slot(&s).holder, NAMED);
        for m in 0..30 {
            let acts = pass_with(&mut s, &d, &mut seen, &free, t + Duration::minutes(m));
            assert!(acts.is_empty(), "minute {m}: {acts:?}");
        }
    }
}

#[test]
fn a_held_start_is_told_once_per_cause_however_its_figures_move() {
    // Second review of #1266, point 3.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t0 = Utc::now();
    pass(&mut s, &mut seen, t0);
    let mut told = Vec::new();
    for m in 2..=61 {
        // Load and quota take turns, the load figure moves each minute.
        let held = |_: &LeadDecl| {
            Some(if m % 7 == 0 {
                (Cause::Quota, "the window is used up".to_string())
            } else {
                (Cause::Limits, format!("5-minute load {m}.3 on 10 cores"))
            })
        };
        let at = t0 + Duration::minutes(m);
        let acts = pass_with(&mut s, &decls(), &mut seen, &held, at);
        assert_eq!(starts(&acts), 0);
        told.extend(tells(&acts).iter().map(|t| t.to_string()));
    }
    assert_eq!(told.len(), 2, "{told:?}");
    // Up again, then missing again: a new episode is told.
    up(&mut s, ME, t0 + Duration::minutes(62));
    pass(&mut s, &mut seen, t0 + Duration::minutes(63));
    down(&mut s, ME, t0 + Duration::minutes(64));
    let held = |_: &LeadDecl| Some((Cause::Limits, "load".to_string()));
    let at = t0 + Duration::minutes(66);
    let acts = pass_with(&mut s, &decls(), &mut seen, &held, at);
    assert_eq!(tells(&acts).len(), 1);
}

#[test]
fn a_start_answered_ok_that_never_came_up_is_told_once_while_held() {
    // Point 3: the reason itself says how long ago.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t0 = Utc::now();
    pass(&mut s, &mut seen, t0);
    assert_eq!(starts(&pass(&mut s, &mut seen, t0 + DOWN_WAIT)), 1);
    answer(&mut s, true, None, t0 + DOWN_WAIT);
    let held = |_: &LeadDecl| Some((Cause::Quota, "the window is used up".to_string()));
    let mut told = 0;
    for m in 3..63 {
        let at = t0 + Duration::minutes(m);
        told += tells(&pass_with(&mut s, &decls(), &mut seen, &held, at)).len();
    }
    assert_eq!(told, 1);
}

#[test]
fn a_lead_that_dies_slowly_is_stopped_within_a_day_and_the_root_is_told_once() {
    // Second review of #1266, point 4: lives of 21, 30 and 60 minutes.
    for life in [21, 30, 60] {
        let mut s = State::default();
        let mut seen = Seen::default();
        let t0 = Utc::now();
        let (mut n, mut told, mut died) = (0, 0, t0);
        for m in 0..24 * 60 {
            let t = t0 + Duration::minutes(m);
            if matches!(slot_phase(&s), Some(LeadPhase::Up { since }) if t - *since >= Duration::minutes(life))
            {
                down(&mut s, ME, t);
                died = t;
            }
            let acts = pass(&mut s, &mut seen, t);
            told += tells(&acts).len();
            if starts(&acts) == 1 {
                n += 1;
                answer(&mut s, true, None, t);
                up(&mut s, ME, t);
            }
        }
        assert_eq!((n, told), (DAY_CAP, 1), "a life of {life} min");
        let LeadPhase::Stopped { why, .. } = slot(&s).phase() else {
            panic!("{:?}", slot(&s).phase());
        };
        assert!(why.contains("in the last 24 h"), "{why}");
        // Up by hand: a person looked, and its next death is a start again.
        up(&mut s, ME, died + Duration::hours(1));
        down(&mut s, ME, died + Duration::hours(2));
        let at = died + Duration::hours(2) + DOWN_WAIT;
        assert_eq!(starts(&pass(&mut s, &mut seen, at)), 1);
    }
}

fn slot_phase(s: &State) -> Option<&LeadPhase> {
    s.standing_leads.get("o/r").map(LeadSlot::phase)
}

#[test]
fn a_handoff_whose_replacement_never_came_up_is_a_finding_and_a_lead_that_is_down_starts() {
    // Second review of #1266, a minor point.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now()) + Duration::hours(1);
    hand_over(&mut s, t);
    assert!(findings(&s, t + EVERY).is_empty());
    // The old lead still runs: a finding, no start.
    let late = t + Duration::minutes(30);
    assert_eq!(starts(&pass(&mut s, &mut seen, late)), 0);
    let f = findings(&s, late);
    assert!(f.len() == 1 && f[0].1.contains("never came up"), "{f:?}");
    down(&mut s, ME, late);
    assert_eq!(starts(&pass(&mut s, &mut seen, late + EVERY)), 0);
    assert_eq!(starts(&pass(&mut s, &mut seen, late + START_GRACE)), 1);
    assert!(matches!(slot(&s).phase(), LeadPhase::Starting { .. }));
}

#[test]
fn a_lead_handed_off_while_down_and_held_is_not_started_beside_its_replacement() {
    // Host review of #1266 at 8f3053e6.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now()) + Duration::hours(1);
    down(&mut s, ME, t);
    let held = |_: &LeadDecl| Some((Cause::Limits, "load".to_string()));
    for m in 1..20 {
        let at = t + Duration::minutes(m);
        assert_eq!(
            starts(&pass_with(&mut s, &decls(), &mut seen, &held, at)),
            0
        );
    }
    let t = t + Duration::minutes(20);
    hand_over(&mut s, t);
    up(&mut s, NEXT, t + EVERY);
    assert_eq!(slot(&s).holder, NEXT);
    // The hold is lifted.
    for m in 1..60 {
        let acts = pass(&mut s, &mut seen, t + Duration::minutes(m));
        assert!(acts.is_empty(), "minute {m}: {acts:?}");
    }
}

/// A handoff of `ME` to `NEXT`, not answered. Returns its id.
fn ask_handoff(s: &mut State, at: DateTime<Utc>) -> String {
    let mut r: SpawnRequested = serde_json::from_value(serde_json::json!({
        "name": "lead-x-2", "agent": NEXT, "host": "h", "session": "s", "repo": "o/r",
        "branch": "lead-x-2", "profile": "claude", "brief": "b", "why": "handoff",
        "level": "domain-lead"
    }))
    .unwrap();
    r.replaces = slot(s).starts.last().map(|l| l.request.clone());
    fold(s, ev_as("host:h", Known::SpawnRequested(Box::new(r))), at)
}

#[test]
fn a_replacement_that_comes_up_and_then_fails_its_spawn_leaves_the_lead_with_the_old_one() {
    // Host review of #1266 at f87d0d09: a startup screen, or a brief that is not taken.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now()) + Duration::hours(1);
    let id = ask_handoff(&mut s, t);
    up(&mut s, NEXT, t + EVERY);
    assert_eq!(slot(&s).holder, ME, "up, not answered");
    down(&mut s, NEXT, t + EVERY * 2);
    let mut e = ev_as(
        "host:h",
        Known::SpawnResult(SpawnResult {
            agent: NEXT.into(),
            ok: false,
            pane: None,
            worktree: None,
            error: Some("the brief was not taken".into()),
            branch: None,
            model: None,
        }),
    );
    e.re = Some(id);
    fold(&mut s, e, t + EVERY * 2);
    for m in 2..60 {
        let at = t + Duration::minutes(m);
        let acts = pass(&mut s, &mut seen, at);
        assert!(acts.is_empty(), "minute {m}: {acts:?}");
        assert!(findings(&s, at).is_empty(), "minute {m}");
    }
    assert_eq!(slot(&s).holder, ME);
    assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
}

#[test]
fn a_replacement_up_before_its_ok_answer_takes_the_lead_at_the_answer() {
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now()) + Duration::hours(1);
    let id = ask_handoff(&mut s, t);
    up(&mut s, NEXT, t);
    assert_eq!(slot(&s).holder, ME);
    spawn_answer(&mut s, &id, NEXT, t + EVERY);
    assert_eq!(slot(&s).holder, NEXT);
    assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
}

/// Every phase by name; a new one does not compile until it is listed here.
fn phase_name(p: &LeadPhase) -> &'static str {
    match p {
        LeadPhase::Missing { .. } => "missing",
        LeadPhase::Starting { .. } => "starting",
        LeadPhase::Up { .. } => "up",
        LeadPhase::HandingOver { .. } => "handing over",
        LeadPhase::Retiring { .. } => "retiring",
        LeadPhase::Stopped { .. } => "stopped",
    }
}

#[test]
fn in_no_phase_is_a_lead_started_while_another_up_lead_of_the_repository_is_known() {
    // The invariant, asked of each phase and not of each order of events.
    type Setup = fn(&mut State, &mut Seen, DateTime<Utc>);
    let up_first: Setup = |s, seen, t| {
        started_and_up(s, seen, t);
    };
    // Each phase: whether the host starts a lead when it is alone, and how it comes about by
    // an hour after `t`.
    let cases: [(&str, bool, Setup); 10] = [
        ("missing", true, |s, seen, t| {
            started_and_up(s, seen, t);
            down(s, ME, t + Duration::hours(1));
        }),
        // Never up yet.
        ("missing", true, |s, seen, t| {
            pass(s, seen, t);
        }),
        // The entry names another agent now.
        ("missing", true, |s, seen, t| {
            started_and_up(s, seen, t);
            let mut l = declared_of(slot(s));
            l.agent = NAMED.into();
            let body = Known::LeadDeclared(LeadDeclared {
                host: "h".into(),
                leads: vec![l],
            });
            fold(s, ev_as("host:h", body), t + EVERY * 3);
            down(s, ME, t + Duration::hours(1));
        }),
        ("starting", false, |s, seen, t| {
            pass(s, seen, t);
            assert_eq!(starts(&pass(s, seen, t + DOWN_WAIT)), 1);
        }),
        ("starting", true, |s, seen, t| {
            pass(s, seen, t);
            assert_eq!(starts(&pass(s, seen, t + DOWN_WAIT)), 1);
            answer(s, true, None, t + DOWN_WAIT);
        }),
        ("up", false, up_first),
        ("handing over", false, |s, seen, t| {
            started_and_up(s, seen, t);
            ask_handoff(s, t + Duration::hours(1));
            down(s, ME, t + Duration::hours(1));
        }),
        // Lost: answered ok, the replacement never up, the old lead down.
        ("handing over", true, |s, seen, t| {
            started_and_up(s, seen, t);
            hand_over(s, t + Duration::minutes(50));
            down(s, ME, t + Duration::minutes(50));
        }),
        ("retiring", false, |s, seen, t| {
            started_and_up(s, seen, t);
            ask_retire(s, t + Duration::hours(1));
            down(s, ME, t + Duration::hours(1));
        }),
        ("stopped", false, |s, seen, t| {
            started_and_up(s, seen, t);
            let re = ask_retire(s, t + Duration::hours(1));
            down(s, ME, t + Duration::hours(1));
            answer_retire(s, &re, RetireOutcome::Retired, t + Duration::hours(1));
        }),
    ];
    let mut covered = std::collections::BTreeSet::new();
    for (i, (phase, starts_alone, setup)) in cases.iter().enumerate() {
        for other in [false, true] {
            let mut s = State::default();
            let mut seen = Seen::default();
            let t0 = Utc::now();
            setup(&mut s, &mut seen, t0);
            let t = t0 + Duration::hours(1);
            assert_eq!(phase_name(slot(&s).phase()), *phase, "case {i}");
            covered.insert(*phase);
            if other {
                role(&mut s, "agent:h/s/other-lead", Some("o/r"), t);
                up(&mut s, "agent:h/s/other-lead", t);
            }
            let mut d = decls();
            d.get_mut("o/r").unwrap().name = crate::agent_id::short(&slot(&s).agent).into();
            let n: usize = (0..30)
                .map(|m| {
                    let at = t + Duration::minutes(m);
                    starts(&pass_with(&mut s, &d, &mut seen, &free, at))
                })
                .sum();
            let want = usize::from(*starts_alone && !other);
            assert_eq!(n, want, "case {i}, {phase}, another lead up: {other}");
        }
    }
    assert_eq!(covered.len(), 6, "every phase: {covered:?}");
}

/// A person spawns `ME` by hand and it comes up. Returns the spawn's id.
fn spawned_by_hand(s: &mut State, at: DateTime<Utc>) -> String {
    let r: SpawnRequested = serde_json::from_value(serde_json::json!({
        "name": "lead-x", "agent": ME, "host": "h", "session": "s", "repo": "o/r",
        "branch": "lead-x", "profile": "claude", "brief": "b", "why": "by hand",
        "level": "domain-lead"
    }))
    .unwrap();
    let e = ev_as("agent:h/s/coordinator", Known::SpawnRequested(Box::new(r)));
    let id = fold(s, e, at);
    spawn_answer(s, &id, ME, at);
    up(s, ME, at);
    id
}

fn spawn_answer(s: &mut State, re: &str, agent: &str, at: DateTime<Utc>) {
    let mut e = ev_as(
        "host:h",
        Known::SpawnResult(SpawnResult {
            agent: agent.into(),
            ok: true,
            pane: None,
            worktree: None,
            error: None,
            branch: None,
            model: None,
        }),
    );
    e.re = Some(re.into());
    fold(s, e, at);
}

/// The lead is handed to `NEXT`, answered ok, and goes down; `NEXT` never comes up. After
/// `wait` a person spawns the old lead by hand. Returns that spawn's id and its time.
fn back_after_a_lost_handoff(
    s: &mut State,
    seen: &mut Seen,
    wait: Duration,
) -> (String, DateTime<Utc>) {
    let t = started_and_up(s, seen, Utc::now()) + Duration::hours(1);
    hand_over(s, t);
    down(s, ME, t);
    let held = |_: &LeadDecl| Some((Cause::Limits, "load".to_string()));
    let mut at = t;
    while at < t + wait {
        assert_eq!(starts(&pass_with(s, &decls(), seen, &held, at)), 0);
        at += EVERY;
    }
    (spawned_by_hand(s, at), at)
}

#[test]
fn a_lead_back_after_a_lost_handoff_and_handed_off_again_is_not_started_beside_the_new_one() {
    // Host review of #1266 at 6d80d783. Back after the handoff was lost, or while it may
    // still land.
    let third = "agent:h/s/lead-x-3";
    for wait in [Duration::minutes(20), EVERY] {
        let mut s = State::default();
        let mut seen = Seen::default();
        let (spawn, t) = back_after_a_lost_handoff(&mut s, &mut seen, wait);
        if wait > START_GRACE {
            assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
            assert!(findings(&s, t + Duration::hours(1)).is_empty());
        }
        let t = t + Duration::hours(2);
        let mut r: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "lead-x-3", "agent": third, "host": "h", "session": "s", "repo": "o/r",
            "branch": "lead-x-3", "profile": "claude", "brief": "b", "why": "handoff"
        }))
        .unwrap();
        r.replaces = Some(spawn);
        let id = fold(
            &mut s,
            ev_as("host:h", Known::SpawnRequested(Box::new(r))),
            t,
        );
        assert!(
            matches!(slot(&s).phase(), LeadPhase::HandingOver { to, .. } if to == third),
            "{:?}",
            slot(&s).phase()
        );
        spawn_answer(&mut s, &id, third, t);
        up(&mut s, third, t);
        down(&mut s, ME, t + EVERY);
        assert_eq!(slot(&s).holder, third);
        for m in 1..60 {
            let acts = pass(&mut s, &mut seen, t + Duration::minutes(m));
            assert!(acts.is_empty(), "minute {m}: {acts:?}");
        }
    }
}

#[test]
fn a_lead_back_after_a_lost_handoff_and_then_retired_is_not_started() {
    for wait in [Duration::minutes(20), EVERY] {
        let mut s = State::default();
        let mut seen = Seen::default();
        let (_, t) = back_after_a_lost_handoff(&mut s, &mut seen, wait);
        let t = t + Duration::hours(2);
        let re = ask_retire(&mut s, t);
        down(&mut s, ME, t);
        // The answer takes longer than a handoff's grace.
        for m in 0..10 {
            let acts = pass(&mut s, &mut seen, t + Duration::minutes(m));
            assert_eq!(starts(&acts), 0, "minute {m}: {acts:?}");
        }
        answer_retire(
            &mut s,
            &re,
            RetireOutcome::Retired,
            t + Duration::minutes(10),
        );
        assert!(matches!(slot(&s).phase(), LeadPhase::Stopped { .. }));
        for m in 11..90 {
            let acts = pass(&mut s, &mut seen, t + Duration::minutes(m));
            assert!(acts.is_empty(), "minute {m}: {acts:?}");
        }
    }
}

#[test]
fn a_live_handoff_survives_a_re_up_a_refused_second_handoff_and_a_retire_of_the_old_lead() {
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now()) + Duration::hours(1);
    hand_over(&mut s, t);
    let awaits_next =
        |s: &State| matches!(slot(s).phase(), LeadPhase::HandingOver { to, .. } if to == NEXT);
    // A host restart.
    up(&mut s, ME, t + EVERY);
    assert!(awaits_next(&s));
    // The spawn already has its handoff: another one for it is refused.
    let mut r: SpawnRequested = serde_json::from_value(serde_json::json!({
        "name": "lead-x-3", "agent": "agent:h/s/lead-x-3", "host": "h", "session": "s",
        "repo": "o/r", "branch": "lead-x-3", "profile": "claude", "brief": "b", "why": "handoff"
    }))
    .unwrap();
    r.replaces = slot(&s).starts.last().map(|l| l.request.clone());
    fold(
        &mut s,
        ev_as("host:h", Known::SpawnRequested(Box::new(r))),
        t + EVERY,
    );
    assert!(awaits_next(&s));
    let re = ask_retire(&mut s, t + EVERY);
    down(&mut s, ME, t + EVERY);
    answer_retire(&mut s, &re, RetireOutcome::Retired, t + EVERY);
    assert!(awaits_next(&s));
    // Not up within the grace: the retired one is not started for it.
    for m in 1..30 {
        assert_eq!(
            starts(&pass(&mut s, &mut seen, t + Duration::minutes(m))),
            0
        );
    }
    assert_eq!(findings(&s, t + Duration::minutes(30)).len(), 1);
    up(&mut s, NEXT, t + Duration::minutes(30));
    assert_eq!(slot(&s).holder, NEXT);
    assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
}

#[test]
fn a_stopped_lead_is_handed_off_and_a_handoff_that_fails_leaves_it_stopped() {
    for ok in [true, false] {
        let mut s = State::default();
        let mut seen = Seen::default();
        let t = started_and_up(&mut s, &mut seen, Utc::now());
        let re = ask_retire(&mut s, t);
        down(&mut s, ME, t);
        answer_retire(&mut s, &re, RetireOutcome::Retired, t);
        let t = t + Duration::hours(1);
        hand_over_answered(&mut s, ok, t);
        // Answered ok but not up yet: the old one is still not started.
        for m in 0..30 {
            assert_eq!(
                starts(&pass(&mut s, &mut seen, t + Duration::minutes(m))),
                0
            );
        }
        if ok {
            up(&mut s, NEXT, t + Duration::minutes(30));
            assert_eq!(slot(&s).holder, NEXT);
            assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
        } else {
            assert!(
                matches!(slot(&s).phase(), LeadPhase::Stopped { why, .. } if why.contains("moving the work"))
            );
        }
    }
}

#[test]
fn a_lead_at_its_cap_that_is_lost_in_a_handoff_is_stopped_and_told_once() {
    let mut s = State::default();
    let mut seen = Seen::default();
    let mut t = started_and_up(&mut s, &mut seen, Utc::now());
    for _ in 1..START_CAP {
        down(&mut s, ME, t);
        t += RETRY;
        assert_eq!(starts(&pass(&mut s, &mut seen, t)), 1);
        answer(&mut s, true, None, t);
        up(&mut s, ME, t);
    }
    hand_over(&mut s, t);
    down(&mut s, ME, t);
    let mut told = 0;
    for m in 0..30 {
        let acts = pass(&mut s, &mut seen, t + Duration::minutes(m));
        assert_eq!(starts(&acts), 0);
        told += tells(&acts).len();
    }
    assert_eq!(told, 1);
    assert!(matches!(slot(&s).phase(), LeadPhase::Stopped { .. }));
}

#[test]
fn a_replacement_renamed_before_it_comes_up_still_takes_the_lead() {
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now());
    hand_over(&mut s, t);
    let new = "agent:h/s/af-lead";
    let body = Known::AgentRenamed(AgentRenamed {
        agent: new.into(),
        pane: "p2".into(),
        from: Some(NEXT.into()),
        rule: "pane-name-memory".into(),
        prev: None,
    });
    fold(&mut s, ev_as("host:h", body), t);
    assert_eq!(slot(&s).holder, ME);
    up(&mut s, new, t);
    down(&mut s, ME, t);
    assert_eq!(slot(&s).holder, new);
    assert!(matches!(slot(&s).phase(), LeadPhase::Up { .. }));
}

#[test]
fn the_claim_of_a_host_silent_for_a_day_lapses_and_another_host_may_declare() {
    // Second review of #1266, a minor point.
    let mut s = State::default();
    let t0 = Utc::now();
    let theirs = Known::LeadDeclared(LeadDeclared {
        host: "k".into(),
        leads: vec![DeclaredLead {
            repo: "o/r".into(),
            agent: "agent:k/s/lead-x".into(),
            profile: "claude".into(),
            brief: "b".into(),
        }],
    });
    fold(&mut s, ev_as("host:k", theirs), t0);
    s.follows_renames("k");
    let heard = t0 + Duration::hours(30);
    s.hosts.get_mut("k").unwrap().ts = heard;
    let mut seen = Seen::default();
    // Declared 30 h ago and heard just now: it stands.
    assert_eq!(tells(&pass(&mut s, &mut seen, heard)).len(), 1);
    assert_eq!(slot(&s).host, "k");
    let t = heard + crate::state::CLAIM_LAPSE + EVERY;
    pass(&mut s, &mut seen, t);
    assert_eq!(slot(&s).host, "h");
    assert_eq!(starts(&pass(&mut s, &mut seen, t + DOWN_WAIT)), 1);
}

#[test]
fn of_two_hosts_declaring_one_repository_the_first_claim_stands_and_the_second_starts_none() {
    // #1266 review 6.
    let mut s = State::default();
    let t0 = Utc::now();
    let theirs = Known::LeadDeclared(LeadDeclared {
        host: "k".into(),
        leads: vec![DeclaredLead {
            repo: "o/r".into(),
            agent: "agent:k/s/lead-x".into(),
            profile: "claude".into(),
            brief: "b".into(),
        }],
    });
    fold(&mut s, ev_as("host:k", theirs), t0);
    let mut seen = Seen::default();
    let mut declares = 0;
    for m in 0..10 {
        let acts = pass(&mut s, &mut seen, t0 + Duration::minutes(m));
        declares += acts.iter().filter(|a| matches!(a, Act::Declare(_))).count();
        assert_eq!(starts(&acts), 0);
        if m == 0 {
            let t = tells(&acts);
            assert!(t.len() == 1 && t[0].contains("so does k"), "{acts:?}");
        } else {
            assert!(tells(&acts).is_empty(), "told once: {acts:?}");
        }
    }
    assert_eq!(declares, 0);
    assert_eq!(slot(&s).host, "k");
    // Even a host's own event cannot take another's repository.
    let mine = Known::LeadDeclared(LeadDeclared {
        host: "h".into(),
        leads: vec![DeclaredLead {
            repo: "O/R".into(),
            agent: ME.into(),
            profile: "claude".into(),
            brief: "b".into(),
        }],
    });
    fold(&mut s, ev_as("host:h", mine), t0);
    assert_eq!(slot(&s).host, "k");
}

#[test]
fn a_host_out_of_quota_or_over_its_limits_holds_the_start_and_tells_once() {
    // #1266 review 7.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t0 = Utc::now();
    let quota = |_: &LeadDecl| {
        Some((
            Cause::Quota,
            "claude's 5-hour window is used up until 18:00".to_string(),
        ))
    };
    pass_with(&mut s, &decls(), &mut seen, &quota, t0);
    let t = t0 + DOWN_WAIT;
    let acts = pass_with(&mut s, &decls(), &mut seen, &quota, t);
    assert_eq!(starts(&acts), 0);
    assert!(tells(&acts)[0].contains("used up"), "{acts:?}");
    assert!(pass_with(&mut s, &decls(), &mut seen, &quota, t + EVERY).is_empty());
    assert_eq!(starts(&pass(&mut s, &mut seen, t + EVERY * 2)), 1);
}

#[test]
fn an_empty_or_unreadable_brief_starts_nothing_and_is_told() {
    let mut s = State::default();
    let mut seen = Seen::default();
    let t0 = Utc::now();
    pass(&mut s, &mut seen, t0);
    let t = t0 + DOWN_WAIT;
    let empty = |_: &str| -> Result<String, String> { Ok(" \n".into()) };
    let acts = plan(&s, &decls(), &me(&free), &empty, &mut seen, t);
    assert_eq!(starts(&acts), 0);
    assert!(tells(&acts)[0].contains("is empty"), "{acts:?}");
    let gone = |_: &str| -> Result<String, String> { Err("No such file".into()) };
    let acts = plan(&s, &decls(), &me(&free), &gone, &mut Seen::default(), t);
    assert_eq!(starts(&acts), 0);
    assert!(tells(&acts)[0].contains("No such file"), "{acts:?}");
}

#[test]
fn the_declared_set_compares_by_repository_whatever_its_spelling() {
    let mut s = State::default();
    let mut seen = Seen::default();
    let t0 = Utc::now();
    let d = BTreeMap::from([
        ("Zed/r".to_string(), decl("lead-z", "h", "b")),
        ("abc/r".to_string(), decl("lead-a", "h", "b")),
    ]);
    let declares = |acts: &[Act]| acts.iter().filter(|a| matches!(a, Act::Declare(_))).count();
    assert_eq!(declares(&pass_with(&mut s, &d, &mut seen, &free, t0)), 1);
    for m in 1..10 {
        let acts = pass_with(&mut s, &d, &mut seen, &free, t0 + Duration::minutes(m));
        assert_eq!(declares(&acts), 0, "minute {m}: {acts:?}");
    }
    // An emptied or removed fleet.toml declares the empty set once, when it stays so.
    let none = BTreeMap::new();
    let mut sets = Vec::new();
    for m in 11..30 {
        let at = t0 + Duration::minutes(m);
        for a in pass_with(&mut s, &none, &mut seen, &free, at) {
            assert!(
                matches!(&a, Act::Declare(l) if l.is_empty()),
                "minute {m}: {a:?}"
            );
            sets.push(at - t0 - Duration::minutes(11));
        }
    }
    assert_eq!(sets, [GONE_WAIT]);
    assert!(s.standing_leads.is_empty());
}

#[test]
fn a_lead_down_for_less_than_the_wait_is_not_replaced() {
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now()) + Duration::hours(1);
    down(&mut s, ME, t);
    assert_eq!(starts(&pass(&mut s, &mut seen, t + EVERY)), 0);
    // Its old session came back (a herdr resume): nothing to do.
    up(&mut s, ME, t + EVERY);
    assert_eq!(starts(&pass(&mut s, &mut seen, t + DOWN_WAIT * 2)), 0);
}

/// #1456: a machine file that only sets machine things names no leads and is no error; one that
/// declares a lead and does not parse says why, once naming the file.
#[test]
fn a_machine_file_without_leads_is_not_read_as_a_project_config() {
    let dir = tempfile::tempdir().unwrap();
    let read = |src: &str| {
        std::fs::write(dir.path().join("fleet.toml"), src).unwrap();
        leads_config(dir.path())
    };
    assert!(leads_config(dir.path()).unwrap().is_none(), "no file");
    for src in ["", "mux = \"tmux\"\n", "[repos]\n\"o/r\" = \"/co\"\n"] {
        assert!(read(src).unwrap().is_none(), "{src:?}");
    }
    let lead = "[leads.\"o/r\"]\nname = \"l\"\nhost = \"h\"\nprofile = \"p\"\nbrief = \"b.md\"\n";
    let why = format!("{:#}", read(lead).unwrap_err());
    assert!(why.contains("missing field `brief`"), "{why}");
    assert_eq!(why.matches("fleet.toml:").count(), 1, "{why}");
    let whole = format!(
        "brief = \"b.md\"\n{lead}[profiles.p]\nkind = \"devin\"\nprefix = \"p-\"\n[[rules]]\nprofile = \"p\"\n"
    );
    assert_eq!(read(&whole).unwrap().unwrap().leads.len(), 1);
    assert!(
        read("mux = ").is_err(),
        "unreadable: nothing is known of its leads"
    );
}

#[test]
fn a_standing_leads_start_carries_the_project_leads_text() {
    let dir = tempfile::tempdir().unwrap();
    let mut req = crate::spawn::tests::req(None);
    req.brief = "as declared".into();
    super::briefed(&mut req, dir.path(), None);
    let start = "as declared\n\n## Your role: project lead";
    assert!(req.brief.starts_with(start), "{}", req.brief);
}
