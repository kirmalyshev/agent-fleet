//! The host's pass over its `[leads]`, driven with folded events at explicit times. Each case
//! of the #1266 review has its test here.

use super::*;
use crate::event::{
    Actor, ActorKind, AgentDown, AgentRenamed, AgentState, AgentUp, RetireRequested,
    SpawnRequested, SpawnResult,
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

fn free(_: &LeadDecl) -> Option<String> {
    None
}

fn me<'a>(blocked: &'a dyn Fn(&LeadDecl) -> Option<String>) -> Me<'a> {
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
            Act::Tell { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// The host's pass at `now` over `d`, with the hub folding what it writes.
fn pass_with(
    s: &mut State,
    d: &BTreeMap<String, LeadDecl>,
    seen: &mut Seen,
    blocked: &dyn Fn(&LeadDecl) -> Option<String>,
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
            Act::Stop { repo, why } => {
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

#[test]
fn a_retire_with_replace_lead_stops_the_lead_until_its_declaration_changes() {
    // #1266 review 4.
    let mut s = State::default();
    let mut seen = Seen::default();
    let t = started_and_up(&mut s, &mut seen, Utc::now());
    let body = Known::RetireRequested(RetireRequested {
        agent: ME.into(),
        host: "h".into(),
        decide: None,
        rule: None,
        replace_lead: Some("moving the work".into()),
    });
    fold(&mut s, ev_as("agent:h/s/coordinator", body), t);
    down(&mut s, ME, t);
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
    });
    fold(&mut s, ev_as("host:h", body), t);
    assert_eq!(slot(&s).holder, "agent:h/s/af-lead");
    let acts = pass(&mut s, &mut seen, t + Duration::hours(30));
    assert!(acts.is_empty(), "{acts:?}");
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
    let quota = |_: &LeadDecl| Some("claude's 5-hour window is used up until 18:00".to_string());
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
    // An emptied or removed fleet.toml declares the empty set once.
    let none = BTreeMap::new();
    let acts = pass_with(&mut s, &none, &mut seen, &free, t0 + Duration::minutes(11));
    assert!(
        matches!(&acts[..], [Act::Declare(l)] if l.is_empty()),
        "{acts:?}"
    );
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
