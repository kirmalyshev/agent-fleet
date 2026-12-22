//! Standing leads (#1265): each repository's lead is declared in the fleet.toml of the machine
//! it runs on (`[leads."owner/repo"]`), not remembered by a coordinator session. The host
//! declares its set to the hub (`lead.declared`) and starts a lead of its own that is missing,
//! ahead of the queue and within its spawn limits; when it cannot, the root is told once per
//! episode and `doctor` names it until the lead is up.
//!
//! What a declared lead is now is derived, never stored: `status` reads the agents, the
//! spawns and their handoffs, so no flag can disagree with them.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};

use crate::event::{COORDINATOR, DeclaredLead, Envelope, Known, LeadDeclared, Level, MsgSent};
use crate::fleet_config::LeadDecl;
use crate::host::Host;
use crate::state::{StandingLead, State};

/// How often the host reads its declarations and acts on them.
const EVERY: Duration = Duration::seconds(60);
/// A lead the host could not start, or whose start failed, is tried again after this.
pub const RETRY: Duration = Duration::minutes(10);
/// After an ok `spawn.result` the agent's `agent.up` may still be on its way: not missing yet.
const START_GRACE: Duration = Duration::minutes(3);

/// What a declared lead is now. One value per lead, derived by `status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Its holder is up: the declared agent, or the agent a handoff replaced it with.
    Up { agent: String },
    /// Up, and a handoff to its replacement is in flight.
    HandingOver { agent: String },
    /// A spawn of it is pending, or answered ok moments ago.
    Starting,
    /// Not up and not starting; `why` says what is known.
    Missing { why: String },
}

/// The agent that holds the lead now: the declared id, or the newest proved replacement of it
/// along its handoffs.
pub fn holder(s: &State, agent: &str) -> String {
    let mut cur = agent.to_string();
    // A chain of handoffs is short; the bound only stops a cycle in a damaged log.
    for _ in 0..32 {
        match s.successful_replacement_of(&cur) {
            Some(next) if next != cur => cur = next.to_string(),
            _ => break,
        }
    }
    cur
}

pub fn status(s: &State, agent: &str, now: DateTime<Utc>) -> Status {
    let cur = holder(s, agent);
    if s.agents.contains_key(&cur) {
        let handing = s.spawns.values().any(|sp| {
            sp.request.replaces.as_deref() == Some(cur.as_str()) && sp.result().is_none()
        });
        return if handing {
            Status::HandingOver { agent: cur }
        } else {
            Status::Up { agent: cur }
        };
    }
    match s.spawn_entry_of(&cur).map(|(_, sp)| sp) {
        None => Status::Missing {
            why: "never started".into(),
        },
        Some(sp) => match (sp.result(), sp.answered()) {
            (None, _) => Status::Starting,
            (Some(r), Some(at)) if r.ok && now - at < START_GRACE => Status::Starting,
            (Some(r), at) if !r.ok => Status::Missing {
                why: format!(
                    "its last start failed{}: {}",
                    at.map(|t| format!(" {} ago", ago(now, t)))
                        .unwrap_or_default(),
                    r.error.as_deref().unwrap_or("no reason given")
                ),
            },
            _ => Status::Missing {
                why: "it went down".into(),
            },
        },
    }
}

fn ago(now: DateTime<Utc>, t: DateTime<Utc>) -> String {
    let m = (now - t).num_minutes().max(0);
    if m < 60 {
        format!("{m}m")
    } else {
        format!("{}h{:02}m", m / 60, m % 60)
    }
}

/// The agent id a declaration names on `host`.
pub fn agent_id(host: &str, session: &str, name: &str) -> String {
    format!("agent:{host}/{session}/{name}")
}

/// What the host remembers between passes: when it last acted, its last try per lead, and
/// the leads whose trouble the root was already told of in this episode.
#[derive(Debug, Default)]
pub struct Seen {
    last: Option<DateTime<Utc>>,
    tried: BTreeMap<String, DateTime<Utc>>,
    told: BTreeMap<String, ()>,
}

/// One thing a pass does.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// The hub's set for this host differs from the fleet.toml: declare it.
    Declare(Vec<DeclaredLead>),
    /// Start the missing lead.
    Start(Box<crate::event::SpawnRequested>),
    /// Tell the root, once per episode, why a lead stays missing.
    Tell { repo: String, text: String },
}

/// What this host is, for a pass.
pub struct Me<'a> {
    pub host: &'a str,
    pub session: &'a str,
    /// Why this host may not spawn now (`spawn::host_pressure`); empty when it may.
    pub pressure: &'a [String],
}

/// One pass over this machine's `[leads]`: pure, so the tests drive it.
pub fn plan(
    s: &State,
    decls: &BTreeMap<String, LeadDecl>,
    me: &Me,
    brief_of: &dyn Fn(&str) -> Result<String, String>,
    seen: &mut Seen,
    now: DateTime<Utc>,
) -> Vec<Act> {
    let mut acts = Vec::new();
    let own: Vec<(&String, &LeadDecl)> = decls
        .iter()
        .filter(|(_, d)| d.host.eq_ignore_ascii_case(me.host))
        .collect();
    let declared: Vec<DeclaredLead> = own
        .iter()
        .map(|(repo, d)| DeclaredLead {
            repo: (*repo).clone(),
            agent: agent_id(me.host, me.session, &d.name),
            profile: d.profile.clone(),
            brief: d.brief.clone(),
        })
        .collect();
    if declared != hub_set(s, me.host) {
        acts.push(Act::Declare(declared.clone()));
    }
    for (l, (repo, d)) in declared.iter().zip(&own) {
        let key = repo.to_ascii_lowercase();
        let why = match status(s, &l.agent, now) {
            Status::Up { .. } => {
                // A new episode starts the next time it goes missing.
                seen.tried.remove(&key);
                seen.told.remove(&key);
                continue;
            }
            Status::HandingOver { .. } | Status::Starting => continue,
            Status::Missing { why } => why,
        };
        if seen.tried.get(&key).is_some_and(|t| now - *t < RETRY) {
            continue;
        }
        seen.tried.insert(key.clone(), now);
        let cannot = if !me.pressure.is_empty() {
            Some(format!(
                "host {} is over its spawn limits: {}",
                me.host,
                me.pressure.join("; ")
            ))
        } else {
            match brief_of(&d.brief) {
                Err(e) => Some(format!("its brief {} cannot be read: {e}", d.brief)),
                Ok(brief) => {
                    acts.push(Act::Start(Box::new(request(s, l, d, me, brief, &why))));
                    // A start that failed before is still news for the root, once.
                    why.starts_with("its last start failed")
                        .then(|| why.clone())
                }
            }
        };
        if let Some(cannot) = cannot
            && seen.told.insert(key, ()).is_none()
        {
            acts.push(Act::Tell {
                repo: repo.to_string(),
                text: format!(
                    "standing lead {} of {repo} is missing ({why}) and {} cannot start it: {cannot}. It tries again every {} min; `agent-fleet doctor` shows it until it is up.",
                    l.agent,
                    me.host,
                    RETRY.num_minutes()
                ),
            });
        }
    }
    acts
}

/// The hub's set for `host`, in the order a fleet.toml lists it (by repository).
fn hub_set(s: &State, host: &str) -> Vec<DeclaredLead> {
    s.standing_leads
        .values()
        .filter(|l| l.host == host)
        .map(|l| DeclaredLead {
            repo: l.repo.clone(),
            agent: l.agent.clone(),
            profile: l.profile.clone(),
            brief: l.brief.clone(),
        })
        .collect()
}

/// The spawn of a missing lead: a domain lead under the root, in the host's own checkout, as
/// `spawn --level domain-lead` would run it.
fn request(
    s: &State,
    l: &DeclaredLead,
    d: &LeadDecl,
    me: &Me,
    brief: String,
    why: &str,
) -> crate::event::SpawnRequested {
    let root = s.root_coordinator_holder().unwrap_or(COORDINATOR);
    crate::event::SpawnRequested {
        name: d.name.clone(),
        agent: l.agent.clone(),
        host: me.host.to_string(),
        session: me.session.to_string(),
        repo: l.repo.clone(),
        issue: None,
        branch: d.name.clone(),
        profile: d.profile.clone(),
        brief,
        level: Some(Level::DomainLead),
        lead: Some(root.to_string()),
        worktree: None,
        in_place: true,
        replaces: None,
        handoff: None,
        expect: None,
        why: format!(
            "standing lead of {} is missing ({why}); declared in {}'s fleet.toml [leads]",
            l.repo, me.host
        ),
    }
}

fn expand(p: &str) -> std::path::PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => directories::BaseDirs::new()
            .map(|d| d.home_dir().join(rest))
            .unwrap_or_else(|| std::path::PathBuf::from(p)),
        None => std::path::PathBuf::from(p),
    }
}

/// The host's pass: read the machine's fleet.toml, then declare, start and tell as `plan` says.
pub async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
    let now = Utc::now();
    if seen.last.is_some_and(|t| now - t < EVERY) {
        return;
    }
    seen.last = Some(now);
    let Some(dir) = host.cfg.config_dir.as_deref() else {
        return;
    };
    let src = match std::fs::read_to_string(dir.join("fleet.toml")) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            eprintln!("agent-fleet host: leads: read fleet.toml: {e}");
            return;
        }
    };
    let cfg = match crate::fleet_config::FleetConfig::parse(&src) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("agent-fleet host: leads: fleet.toml: {e:#}");
            return;
        }
    };
    let pressure = crate::spawn::host_pressure(&cfg, s, &host.cfg.host);
    let me = Me {
        host: &host.cfg.host,
        session: &host.cfg.session,
        pressure: &pressure,
    };
    let brief_of = |p: &str| std::fs::read_to_string(expand(p)).map_err(|e| e.to_string());
    for act in plan(s, &cfg.leads, &me, &brief_of, seen, now) {
        match act {
            Act::Declare(leads) => {
                let body = Known::LeadDeclared(LeadDeclared {
                    host: host.cfg.host.clone(),
                    leads,
                });
                if !host.publish(host.presence(body)).await {
                    eprintln!(
                        "agent-fleet host: leads: the declaration was not written; next pass"
                    );
                }
            }
            Act::Start(req) => {
                let (repo, why) = (req.repo.clone(), req.why.clone());
                let project = crate::spawn::task_project(&repo).to_string();
                let e = Envelope::new(host.actor(), project, Known::SpawnRequested(req));
                if host.publish(e).await {
                    eprintln!("agent-fleet host: leads: {why}");
                } else {
                    // Not written: the next pass tries again, not in ten minutes.
                    seen.tried.remove(&repo.to_ascii_lowercase());
                }
            }
            Act::Tell { repo, text } => {
                let m = Known::MsgSent(MsgSent {
                    to: COORDINATOR.into(),
                    kind: "BLOCKED".into(),
                    reference: repo.clone(),
                    text,
                    closes: Vec::new(),
                    group: None,
                });
                if !host.publish(host.presence(m)).await {
                    seen.told.remove(&repo.to_ascii_lowercase());
                }
            }
        }
    }
}

/// `doctor`'s `lead` findings: each declared lead that is missing, and why.
pub fn findings(s: &State, now: DateTime<Utc>) -> Vec<(String, String)> {
    s.standing_leads
        .values()
        .filter_map(|l: &StandingLead| match status(s, &l.agent, now) {
            Status::Missing { why } => Some((
                l.agent.clone(),
                format!(
                    "standing lead of {} is not up ({why}); host {} starts it (fleet.toml [leads])",
                    l.repo, l.host
                ),
            )),
            _ => None,
        })
        .collect()
}

/// The repository an up agent works in: its latest spawn's.
fn repo_of<'a>(s: &'a State, agent: &str) -> Option<&'a str> {
    s.spawn_entry_of(agent)
        .map(|(_, sp)| sp.request.repo.as_str())
}

/// Repositories with agents up and no declared standing lead, with those agents (#1265): what
/// today's incident was. The root itself is no repository's worker.
pub fn unled(s: &State) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, _) in s.agents.iter() {
        if s.is_root(id) {
            continue;
        }
        let Some(repo) = repo_of(s, id) else {
            continue;
        };
        if !s.standing_leads.contains_key(&repo.to_ascii_lowercase()) {
            out.entry(repo.to_string()).or_default().push(id.clone());
        }
    }
    out
}

fn status_word(st: &Status) -> String {
    match st {
        Status::Up { agent } => format!("up as {agent}"),
        Status::HandingOver { agent } => format!("up as {agent}, handing over"),
        Status::Starting => "starting".into(),
        Status::Missing { why } => format!("MISSING: {why}"),
    }
}

/// The part of a coordinator's handover the hub knows (#1265, point 4): `coordinator rotate`
/// appends it, so a rotation cannot lose or skip it. Facts only, from the state.
pub fn handover_facts(s: &State, now: DateTime<Utc>) -> String {
    let mut o = String::from(
        "## What the hub knows (written by `coordinator rotate`, not by hand)\n\n### Standing leads\n",
    );
    if s.standing_leads.is_empty() {
        o.push_str("- none declared (fleet.toml `[leads]`)\n");
    }
    for l in s.standing_leads.values() {
        o.push_str(&format!(
            "- {}: {} on {}, {}\n",
            l.repo,
            l.agent,
            l.host,
            status_word(&status(s, &l.agent, now))
        ));
    }
    for (repo, agents) in unled(s) {
        o.push_str(&format!(
            "- {repo}: NO declared lead, while {} work there: route through a lead, declare one\n",
            agents.join(", ")
        ));
    }
    o.push_str("\n### Agents up\n");
    for (id, a) in s.agents.iter() {
        let role = s.roles.get(id);
        o.push_str(&format!(
            "- {id}: {:?}{}{}{}\n",
            a.state,
            role.map(|r| format!(", {:?}", r.level)).unwrap_or_default(),
            role.and_then(|r| r.lead.as_deref())
                .map(|l| format!(", lead {l}"))
                .unwrap_or_default(),
            repo_of(s, id).map(|r| format!(", {r}")).unwrap_or_default(),
        ));
    }
    o.push_str("\n### Queue (spawns not yet answered)\n");
    let mut pending: Vec<_> = s
        .spawns
        .values()
        .filter(|sp| sp.result().is_none())
        .collect();
    pending.sort_by_key(|sp| sp.since);
    if pending.is_empty() {
        o.push_str("- empty\n");
    }
    for sp in pending {
        o.push_str(&format!(
            "- {} in {} on {}, asked {} ago\n",
            sp.request.agent,
            sp.request.repo,
            sp.request.host,
            ago(now, sp.since)
        ));
    }
    o.push_str("\n### Open asks on the board\n");
    let open: Vec<_> = s
        .asks
        .iter()
        .filter_map(|(id, a)| match a {
            crate::state::AskState::Open(ask) => Some((id, ask)),
            _ => None,
        })
        .collect();
    if open.is_empty() {
        o.push_str("- none\n");
    }
    for (id, ask) in open {
        let q: String = ask.question.chars().take(120).collect();
        o.push_str(&format!("- {id} by {}: {q}\n", ask.by));
    }
    o.push_str("\n### Held: agents waiting on an answer\n");
    if s.waiting.is_empty() {
        o.push_str("- none\n");
    }
    for (agent, w) in &s.waiting {
        let t: String = w.text.chars().take(120).collect();
        o.push_str(&format!(
            "- {agent}: {} to {} {} ago: {t}\n",
            w.kind,
            w.to,
            ago(now, w.since)
        ));
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, AgentDown, AgentState, AgentUp, SpawnResult};

    const ME: &str = "agent:h/s/lead-x";

    fn host_ev(body: Known) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "s",
            body,
        )
    }

    /// Folds `e` as written at `at`.
    fn fold(s: &mut State, e: Envelope<Known>, at: DateTime<Utc>) {
        let mut e = e.into_event();
        e.ts = at;
        s.apply(&e);
    }

    fn decls() -> BTreeMap<String, LeadDecl> {
        BTreeMap::from([(
            "o/r".to_string(),
            LeadDecl {
                name: "lead-x".into(),
                profile: "claude".into(),
                host: "h".into(),
                brief: "~/briefs/lead-x.md".into(),
            },
        )])
    }

    fn me(pressure: &[String]) -> Me<'_> {
        Me {
            host: "h",
            session: "s",
            pressure,
        }
    }

    fn brief_ok(_: &str) -> Result<String, String> {
        Ok("you lead o/r".into())
    }

    fn starts(acts: &[Act]) -> Vec<&crate::event::SpawnRequested> {
        acts.iter()
            .filter_map(|a| match a {
                Act::Start(r) => Some(&**r),
                _ => None,
            })
            .collect()
    }

    fn tells(acts: &[Act]) -> Vec<&str> {
        acts.iter()
            .filter_map(|a| match a {
                Act::Tell { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The host's own pass at `now`, with the hub folding what it wrote.
    fn pass(s: &mut State, seen: &mut Seen, pressure: &[String], now: DateTime<Utc>) -> Vec<Act> {
        let acts = plan(s, &decls(), &me(pressure), &brief_ok, seen, now);
        for a in &acts {
            match a {
                Act::Declare(leads) => {
                    let body = Known::LeadDeclared(LeadDeclared {
                        host: "h".into(),
                        leads: leads.clone(),
                    });
                    fold(s, host_ev(body), now);
                }
                Act::Start(r) => fold(s, host_ev(Known::SpawnRequested(r.clone())), now),
                Act::Tell { .. } => {}
            }
        }
        acts
    }

    fn answer(s: &mut State, ok: bool, error: Option<&str>, at: DateTime<Utc>) {
        let (id, _) = s.spawn_entry_of(ME).expect("a spawn of the lead");
        let mut e = host_ev(Known::SpawnResult(SpawnResult {
            agent: ME.into(),
            ok,
            pane: None,
            worktree: None,
            error: error.map(str::to_string),
            branch: None,
        }));
        e.re = Some(id.clone());
        fold(s, e, at);
    }

    fn up(s: &mut State, at: DateTime<Utc>) {
        let body = Known::AgentUp(AgentUp {
            agent: ME.into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: None,
        });
        fold(s, host_ev(body), at);
    }

    fn down(s: &mut State, at: DateTime<Utc>) {
        let body = Known::AgentDown(AgentDown {
            agent: ME.into(),
            reason: None,
            session: None,
        });
        fold(s, host_ev(body), at);
    }

    fn declared(host: &str) -> Known {
        Known::LeadDeclared(LeadDeclared {
            host: host.into(),
            leads: vec![DeclaredLead {
                repo: "o/r".into(),
                agent: ME.into(),
                profile: "claude".into(),
                brief: "b".into(),
            }],
        })
    }

    #[test]
    fn a_missing_lead_is_declared_and_started_once_as_a_domain_lead_under_the_root() {
        let mut s = State::default();
        let mut seen = Seen::default();
        let t0 = Utc::now();
        let acts = pass(&mut s, &mut seen, &[], t0);
        assert!(
            matches!(&acts[0], Act::Declare(l) if l.len() == 1 && l[0].agent == ME),
            "{acts:?}"
        );
        let started = starts(&acts);
        assert_eq!(started.len(), 1, "{acts:?}");
        let r = started[0];
        assert_eq!(r.level, Some(Level::DomainLead));
        assert_eq!(r.lead.as_deref(), Some(COORDINATOR));
        assert!(
            r.in_place && r.repo == "o/r" && r.profile == "claude",
            "{r:?}"
        );
        assert_eq!(r.brief, "you lead o/r");
        assert_eq!(s.standing_leads["o/r"].agent, ME);
        // Declared once; the spawn is pending, so nothing more.
        assert_eq!(status(&s, ME, t0), Status::Starting);
        assert!(pass(&mut s, &mut seen, &[], t0 + EVERY).is_empty());
        answer(&mut s, true, None, t0 + EVERY);
        up(&mut s, t0 + EVERY);
        assert_eq!(status(&s, ME, t0 + EVERY), Status::Up { agent: ME.into() });
        assert!(pass(&mut s, &mut seen, &[], t0 + EVERY * 2).is_empty());
    }

    #[test]
    fn a_lead_that_died_comes_back_once_and_not_twice() {
        let mut s = State::default();
        let mut seen = Seen::default();
        let t0 = Utc::now();
        pass(&mut s, &mut seen, &[], t0);
        answer(&mut s, true, None, t0);
        up(&mut s, t0);
        pass(&mut s, &mut seen, &[], t0 + EVERY);
        let t1 = t0 + Duration::hours(1);
        down(&mut s, t1);
        let gone = Status::Missing {
            why: "it went down".into(),
        };
        assert_eq!(status(&s, ME, t1), gone);
        assert_eq!(starts(&pass(&mut s, &mut seen, &[], t1)).len(), 1);
        // Pending past the retry window: still starting, no second spawn.
        let t2 = t1 + RETRY + EVERY;
        assert_eq!(status(&s, ME, t2), Status::Starting);
        assert!(starts(&pass(&mut s, &mut seen, &[], t2)).is_empty());
        // Answered ok, its agent.up not folded yet: still starting within the grace.
        answer(&mut s, true, None, t2);
        let t3 = t2 + Duration::minutes(1);
        assert_eq!(status(&s, ME, t3), Status::Starting);
        assert!(starts(&pass(&mut s, &mut seen, &[], t3)).is_empty());
        up(&mut s, t3);
        assert!(starts(&pass(&mut s, &mut seen, &[], t3 + EVERY)).is_empty());
        // An ok answer whose agent never came up is missing once the grace is over.
        let mut s = State::default();
        let mut seen = Seen::default();
        pass(&mut s, &mut seen, &[], t0);
        answer(&mut s, true, None, t0);
        assert_eq!(status(&s, ME, t0 + START_GRACE), gone);
    }

    #[test]
    fn a_lead_the_host_cannot_start_tells_the_root_once_and_retries_every_ten_minutes() {
        let mut s = State::default();
        let mut seen = Seen::default();
        let t0 = Utc::now();
        let over = vec!["5-minute load 20 on 8 cores".to_string()];
        let acts = pass(&mut s, &mut seen, &over, t0);
        assert!(starts(&acts).is_empty(), "{acts:?}");
        let t = tells(&acts);
        assert_eq!(t.len(), 1, "{acts:?}");
        assert!(
            t[0].contains("over its spawn limits") && t[0].contains("o/r"),
            "{t:?}"
        );
        // Within the retry window nothing; after it a retry, but no second tell.
        assert!(pass(&mut s, &mut seen, &over, t0 + EVERY).is_empty());
        let acts = pass(&mut s, &mut seen, &over, t0 + RETRY);
        assert!(acts.is_empty(), "{acts:?}");
        // Under the limits again: it starts.
        assert_eq!(
            starts(&pass(&mut s, &mut seen, &[], t0 + RETRY * 2)).len(),
            1
        );
        // A brief that cannot be read is told too.
        let mut s = State::default();
        let mut seen = Seen::default();
        let gone = |_: &str| -> Result<String, String> { Err("No such file".into()) };
        let acts = plan(&s, &decls(), &me(&[]), &gone, &mut seen, t0);
        assert!(starts(&acts).is_empty(), "{acts:?}");
        assert!(tells(&acts)[0].contains("No such file"), "{acts:?}");
        // doctor names a declared lead while it is missing.
        fold(&mut s, host_ev(declared("h")), t0);
        let f = findings(&s, t0);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].0, ME);
        assert!(
            f[0].1.contains("never started") && f[0].1.contains("o/r"),
            "{f:?}"
        );
        up(&mut s, t0);
        assert!(findings(&s, t0).is_empty());
    }

    #[test]
    fn a_failed_start_is_told_with_its_error_and_tried_again_after_the_window() {
        let mut s = State::default();
        let mut seen = Seen::default();
        let t0 = Utc::now();
        pass(&mut s, &mut seen, &[], t0);
        answer(&mut s, false, Some("unknown profile claude"), t0);
        assert!(pass(&mut s, &mut seen, &[], t0 + EVERY).is_empty());
        let acts = pass(&mut s, &mut seen, &[], t0 + RETRY);
        assert_eq!(starts(&acts).len(), 1, "{acts:?}");
        let t = tells(&acts);
        assert_eq!(t.len(), 1, "{acts:?}");
        assert!(t[0].contains("unknown profile claude"), "{t:?}");
    }

    #[test]
    fn only_the_declaring_host_declares_and_starts_its_leads() {
        let mut s = State::default();
        let mut seen = Seen::default();
        let t0 = Utc::now();
        let mut d = decls();
        d.get_mut("o/r").unwrap().host = "other".into();
        // Not this host's: nothing to declare (its empty set is the hub's), nothing to start.
        let acts = plan(&s, &d, &me(&[]), &brief_ok, &mut seen, t0);
        assert!(acts.is_empty(), "{acts:?}");
        // host:h cannot declare for host other.
        fold(&mut s, host_ev(declared("other")), t0);
        assert!(s.standing_leads.is_empty());
        // A host's new set replaces its old one: an emptied fleet.toml removes the lead.
        fold(&mut s, host_ev(declared("h")), t0);
        assert_eq!(s.standing_leads.len(), 1);
        let since = s.standing_leads["o/r"].since;
        fold(&mut s, host_ev(declared("h")), t0 + EVERY);
        assert_eq!(
            s.standing_leads["o/r"].since, since,
            "unchanged keeps its since"
        );
        let empty = Known::LeadDeclared(LeadDeclared {
            host: "h".into(),
            leads: vec![],
        });
        fold(&mut s, host_ev(empty), t0 + EVERY);
        assert!(s.standing_leads.is_empty());
    }

    #[test]
    fn a_lead_handing_over_is_not_missing_and_is_not_started_again() {
        let mut s = State::default();
        let mut seen = Seen::default();
        let t0 = Utc::now();
        pass(&mut s, &mut seen, &[], t0);
        answer(&mut s, true, None, t0);
        up(&mut s, t0);
        let mut r = request(
            &s,
            &DeclaredLead {
                repo: "o/r".into(),
                agent: format!("{ME}-2"),
                profile: "claude".into(),
                brief: "b".into(),
            },
            &decls()["o/r"],
            &me(&[]),
            "b".into(),
            "handoff",
        );
        r.replaces = Some(ME.into());
        fold(
            &mut s,
            host_ev(Known::SpawnRequested(Box::new(r))),
            t0 + EVERY,
        );
        let t1 = t0 + EVERY * 2;
        assert_eq!(status(&s, ME, t1), Status::HandingOver { agent: ME.into() });
        assert!(pass(&mut s, &mut seen, &[], t1).is_empty());
    }

    /// A worker in another repository, spawned and up.
    fn worker(s: &mut State, agent: &str, repo: &str, at: DateTime<Utc>) {
        let mut r = request(
            s,
            &DeclaredLead {
                repo: repo.into(),
                agent: agent.into(),
                profile: "claude".into(),
                brief: "b".into(),
            },
            &decls()["o/r"],
            &me(&[]),
            "b".into(),
            "work",
        );
        r.level = Some(Level::Implementer);
        r.name = agent.rsplit('/').next().unwrap().into();
        fold(s, host_ev(Known::SpawnRequested(Box::new(r))), at);
        let body = Known::AgentUp(AgentUp {
            agent: agent.into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Working,
            pane: None,
        });
        fold(s, host_ev(body), at);
    }

    #[test]
    fn the_handover_names_each_declared_lead_and_each_repository_worked_in_with_none() {
        let mut s = State::default();
        let t0 = Utc::now();
        fold(&mut s, host_ev(declared("h")), t0);
        worker(&mut s, "agent:h/s/w-1", "o/unled", t0);
        let text = handover_facts(&s, t0);
        assert!(
            text.contains("- o/r: agent:h/s/lead-x on h, MISSING: never started"),
            "{text}"
        );
        assert!(
            text.contains("- o/unled: NO declared lead, while agent:h/s/w-1 work there"),
            "{text}"
        );
        assert!(
            text.contains("### Agents up\n- agent:h/s/w-1: Working"),
            "{text}"
        );
        assert!(
            text.contains("### Open asks on the board\n- none"),
            "{text}"
        );
        up(&mut s, t0);
        let text = handover_facts(&s, t0);
        assert!(
            text.contains("- o/r: agent:h/s/lead-x on h, up as agent:h/s/lead-x"),
            "{text}"
        );
    }

    #[test]
    fn the_tick_wakes_on_a_missing_lead_and_a_new_root_session_hears_it_again() {
        use crate::tick::{Change, Snapshot};
        let mut s = State::default();
        let t0 = Utc::now();
        fold(&mut s, host_ev(declared("h")), t0);
        worker(&mut s, "agent:h/s/w-1", "o/unled", t0);
        let mut snap = Snapshot::default();
        snap.add_leads(&s, t0);
        assert_eq!(snap.entries["lead.o/r"], "missing=agent:h/s/lead-x");
        assert_eq!(snap.entries["unled.o/unled"], "lead=none-declared");
        // The same root session: nothing new.
        let mut before = snap.clone();
        before.entries.insert("root.session".into(), "s1".into());
        let mut now = snap.clone();
        now.entries.insert("root.session".into(), "s1".into());
        now.new_root_session(&mut before);
        assert!(now.diff(&before).is_empty());
        // A rotation: the new session's first tick reports both again.
        now.entries.insert("root.session".into(), "s2".into());
        now.new_root_session(&mut before);
        let added: Vec<_> = now
            .diff(&before)
            .into_iter()
            .filter_map(|c| match c {
                Change::Added { key, .. } => Some(key),
                _ => None,
            })
            .collect();
        assert_eq!(added, vec!["lead.o/r", "unled.o/unled"]);
        // Up again: the entry goes.
        up(&mut s, t0);
        let mut snap = Snapshot::default();
        snap.add_leads(&s, t0);
        assert!(!snap.entries.contains_key("lead.o/r"), "{:?}", snap.entries);
    }
}
